//! `intake.gh_closeout`: settles the GitHub issue of every bead the lifecycle store recorded as
//! landed, superseded or dropped. Pattern P1, stateless; replaces the landing pass's per-pass
//! `gh-intake unlanded-scan`.
//!
//! # Tick
//!
//! Runs on a change under `gh-closeout/` or to `world.halted`, and `SPIRA_RUNTIME_GH_CLOSEOUT_SECS`
//! after a drain answers. `intake.gh_closeout.observe` counts the pending
//! closeouts (`spira-lc gh-closeout pending`); none, or a halted world, ends the tick. Otherwise
//! `intake.gh_closeout.drain` runs `gh_intake::closeout::drain`, which reads the pending rows
//! and points by id, comments on the issue (closing it once no other item on it is in flight),
//! and removes the row; a failed GitHub call leaves the row for the next tick.
//!
//! # Act
//!
//! | Effect | Class | Deadline | Idempotency key |
//! |---|---|---|---|
//! | `intake.gh_closeout.observe` (probe) | store | 30 s | tick id |
//! | `intake.gh_closeout.drain` | forge | 600 s | `gh-closeout/<revision of the pending rows>` |

use std::collections::BTreeMap;

use runtime::event::*;
use serde::{Deserialize, Serialize};

use gh_intake::closeout::{self, Deps};
use gh_intake::ports::Closeouts;
use gh_intake::real::{RealBd, RealCloseouts, RealGh, RealGit, RealLifecycle, RealMail, RealRepo};
use spira_store::lc_call::LcClient;

use super::trigger_groom::{config_input, config_of, halted};
use super::Cycle;

pub const NAME: &str = "intake.gh_closeout";
pub const STREAM: &str = "task.intake.gh_closeout";
pub const TICK: EventKindTag = "intake.gh_closeout.tick";

pub const OBSERVE: &str = "intake.gh_closeout.observe";
pub const DRAIN: &str = "intake.gh_closeout.drain";
pub const EFFECTS: &[&str] = &[OBSERVE, DRAIN];

pub const CADENCE_KEY: &str = "SPIRA_RUNTIME_GH_CLOSEOUT_SECS";
pub const KEYS: &[&str] = &[CADENCE_KEY, "SPIRA_MAIL_BIN", "SPIRA_SKULD_LABEL"];

const OBSERVE_DEADLINE_MS: u64 = 30_000;
const DRAIN_DEADLINE_MS: u64 = 600_000;
const CYCLE: Cycle = Cycle {
    stream: STREAM,
    tick: TICK,
    observe: OBSERVE,
    deadline_ms: OBSERVE_DEADLINE_MS,
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub halted: bool,
    pub pending: Result<u64, String>,
    /// The pending rows with their attempt counts: it moves when a row is added, settled or tried.
    #[serde(default)]
    pub rev: String,
}

/// The idempotency key of a drain over the rows `rev` names.
pub fn drain_key(rev: &str) -> String {
    format!("gh-closeout/{rev}")
}

/// The pending rows as `bead:attempts`, sorted and joined.
pub fn revision(rows: &[gh_intake::ports::Pending]) -> String {
    let mut parts: Vec<String> = rows
        .iter()
        .map(|r| format!("{}:{}", r.bead_id, r.attempts))
        .collect();
    parts.sort();
    parts.join(",")
}

/// The file `world.halted`: a halt ending is the cause that lets a held drain run.
pub fn files(s: &crate::Settings) -> Vec<std::path::PathBuf> {
    vec![s.world.run_dir.join("world.halted")]
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    Skip(String),
    Drain,
}

/// The pure decision over one snapshot: drain only when something is pending.
pub fn decide(snap: &Snapshot) -> Decision {
    if snap.halted {
        return Decision::Skip("halted".into());
    }
    match snap.pending {
        Err(_) => Decision::Skip("unreadable".into()),
        Ok(0) => Decision::Skip("none".into()),
        Ok(_) => Decision::Drain,
    }
}

/// `intake.gh_closeout.observe`: whether the world is halted and how many closeouts are pending.
pub fn run_observe(e: &crate::Effects, _key: &str, _s: &EffectSpec) -> Result<String, String> {
    let lc = LcClient::socket(&e.world.lc_socket)
        .within(std::time::Duration::from_millis(OBSERVE_DEADLINE_MS));
    let rows = RealCloseouts::over(lc).pending();
    let snap = Snapshot {
        halted: halted(e),
        pending: rows.as_ref().map(|r| r.len() as u64).map_err(Clone::clone),
        rev: rows.as_deref().map(revision).unwrap_or_default(),
    };
    serde_json::to_string(&snap).map_err(|e| e.to_string())
}

/// `intake.gh_closeout.drain`: one drain, its log as the answer.
pub fn run_drain(e: &crate::Effects, _key: &str, s: &EffectSpec) -> Result<String, String> {
    let config = config_of(s)?;
    let home = spira_config::resolve::locate_home_for_process()?;
    let (bd, gh) = (
        RealBd {
            lc: Some(LcClient::socket(&e.world.lc_socket)),
        },
        RealGh,
    );
    let repo = RealRepo::new(home.to_string_lossy().into_owned());
    let mail = RealMail::new(
        config
            .get("SPIRA_MAIL_BIN")
            .cloned()
            .filter(|m| !m.is_empty()),
    );
    let lc = RealLifecycle::over(LcClient::socket(&e.world.lc_socket));
    let co = RealCloseouts::over(LcClient::socket(&e.world.lc_socket));
    let d = Deps {
        bd: &bd,
        gh: &gh,
        git: &RealGit,
        repo: &repo,
        mail: &mail,
        lc: &lc,
        co: &co,
    };
    let skuld_label = config
        .get("SPIRA_SKULD_LABEL")
        .cloned()
        .ok_or("SPIRA_SKULD_LABEL is not in the pinned config — refusing")?;
    Ok(closeout::drain(
        &d,
        &closeout::Ctx {
            run: e.world.run_dir.clone(),
            skuld_label,
        },
    )
    .join("\n"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IntakeGhCloseout {
    pub interval_ms: u64,
    pub config: BTreeMap<String, String>,
}

impl IntakeGhCloseout {
    pub fn from_settings(settings: &crate::Settings) -> Result<Self, String> {
        Ok(IntakeGhCloseout {
            interval_ms: super::cadence_ms(settings, CADENCE_KEY)?,
            config: super::pinned(settings, KEYS)?,
        })
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("intake.gh_closeout/boot", STREAM, EventKind::new(TICK, ""))
    }

    pub fn registration(self) -> Registration {
        Registration::new(NAME, self)
    }
}

impl Handler for IntakeGhCloseout {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, EFFECT_SUCCEEDED]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.stream.0 == STREAM
            && ev.kind.tag == EFFECT_SUCCEEDED
            && crate::watchers::answered_effect(view, ev).as_deref() == Some(DRAIN)
        {
            return vec![Command::Due {
                at: ev.at + self.interval_ms,
            }];
        }
        CYCLE.handle(self.interval_ms, view, ev, String::new, |body| {
            let Ok(snap) = serde_json::from_str::<Snapshot>(body) else {
                return vec![];
            };
            match decide(&snap) {
                Decision::Skip(why) => {
                    ctx.event().set("gh_closeout.skip", why.as_str());
                    vec![]
                }
                Decision::Drain => vec![Command::Effect(EffectSpec::keyed(
                    DRAIN,
                    drain_key(&snap.rev),
                    config_input(&self.config),
                    DRAIN_DEADLINE_MS,
                ))],
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::f::{asked, boot, swept, TASKS};

    fn snapshot(rev: &str) -> Snapshot {
        Snapshot {
            halted: false,
            pending: Ok(1),
            rev: rev.into(),
        }
    }

    fn draining(s: &crate::Settings, snap: &Snapshot) -> runtime::taskrig::TaskRig {
        let body = serde_json::to_string(snap).unwrap();
        let rig = swept(NAME, s)
            .double(OBSERVE, move |_| Ok(body.clone()))
            .double(DRAIN, |_| Ok("closed".into()));
        boot(TASKS.iter().find(|t| t.name == NAME).unwrap(), rig)
    }

    #[test_id(tsl7bk1)]
    #[test]
    fn a_drain_that_answers_arms_the_next_look_a_cadence_after_the_answer_and_no_sooner() {
        let s = crate::settings::fixture();
        let cadence = (TASKS.iter().find(|t| t.name == NAME).unwrap().cadence_ms)(&s);
        let mut rig = draining(&s, &snapshot("sp-a:0"));
        assert_eq!((asked(&rig, OBSERVE), asked(&rig, DRAIN)), (1, 1));
        rig.advance(cadence - 1).unwrap();
        assert_eq!(asked(&rig, OBSERVE), 1);
        rig.advance(1).unwrap();
        assert_eq!(
            asked(&rig, OBSERVE),
            2,
            "the rows a drain left are looked at again a cadence on"
        );
    }

    #[test_id(thik33v)]
    #[test]
    fn the_drain_key_is_the_pending_rows_revision() {
        let s = crate::settings::fixture();
        let keys = |rig: &runtime::taskrig::TaskRig| -> Vec<String> {
            rig.requested()
                .iter()
                .filter(|q| q.name == DRAIN)
                .map(|q| q.key.clone())
                .collect()
        };
        assert_eq!(
            keys(&draining(&s, &snapshot("sp-a:0"))),
            [drain_key("sp-a:0")]
        );
        assert_eq!(
            keys(&draining(&s, &snapshot("sp-a:0"))),
            keys(&draining(&s, &snapshot("sp-a:0"))),
            "two passes over one input share a key"
        );
        assert_ne!(
            drain_key("sp-a:0"),
            drain_key("sp-a:1"),
            "a row tried once more is a new key"
        );
        let row = |id: &str, attempts| gh_intake::ports::Pending {
            bead_id: id.into(),
            external_ref: String::new(),
            outcome_state: "LANDED".into(),
            sha: String::new(),
            ask_id: None,
            attempts,
        };
        assert_eq!(
            revision(&[row("sp-b", 1), row("sp-a", 0)]),
            revision(&[row("sp-a", 0), row("sp-b", 1)]),
            "the order the store lists them in is no input"
        );
        assert_ne!(revision(&[row("sp-a", 0)]), revision(&[row("sp-a", 1)]));
    }
}
