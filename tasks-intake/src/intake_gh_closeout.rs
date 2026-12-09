//! `intake.gh_closeout`: settles the GitHub issue of every bead the lifecycle store recorded as
//! landed, superseded or dropped. Pattern P1, stateless; replaces the landing pass's per-pass
//! `gh-intake unlanded-scan`.
//!
//! # Tick
//!
//! Runs on a change under `gh-closeout/` or a `world/state` message, and `SPIRA_RUNTIME_GH_CLOSEOUT_SECS`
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

use crate::Host;
use std::collections::BTreeMap;
use task_kernel::Settings;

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
pub fn run_observe<E: Host>(e: &E, _key: &str, _s: &EffectSpec) -> Result<String, String> {
    let lc = LcClient::socket(e.lc_socket())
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
pub fn run_drain<E: Host>(e: &E, _key: &str, s: &EffectSpec) -> Result<String, String> {
    let config = config_of(s)?;
    let home = spira_config::resolve::locate_home_for_process()?;
    let (bd, gh) = (
        RealBd {
            lc: Some(LcClient::socket(e.lc_socket())),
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
    let lc = RealLifecycle::over(LcClient::socket(e.lc_socket()));
    let co = RealCloseouts::over(LcClient::socket(e.lc_socket()));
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
            run: e.run_dir().to_path_buf(),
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
    pub fn from_settings(settings: &impl Settings) -> Result<Self, String> {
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
            && task_kernel::answers::answered_effect(view, ev).as_deref() == Some(DRAIN)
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

// ---- the task's row ----

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::Looks {
            wakes: &["gh-closeout/"],
            looks: &[
                "deliveries/",
                "lifecycle/",
                "locks/lifecycle/",
                "readiness/",
            ],
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot: IntakeGhCloseout::boot,
        cadence_ms: |s| crate::cadence(s, CADENCE_KEY),
        files: |_| vec![],
        units: |_| vec![],
        forge: &[],
        topics: task_kernel::topics::HEARS_WORLD,
        period: None,
        effects: EFFECTS,
        runners: &[(OBSERVE, run_observe), (DRAIN, run_drain)],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |s| crate::refuse(NAME, IntakeGhCloseout::from_settings(s)).registration(),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    (
        "intake.gh_closeout.drain",
        runtime::pools::EffectClass::Forge,
    ),
    (
        "intake.gh_closeout.observe",
        runtime::pools::EffectClass::Store,
    ),
];

#[cfg(test)]
mod tests {
    use super::*;
    use gh_intake::ports::Pending;

    fn pending(bead: &str, attempts: u64) -> Pending {
        Pending {
            bead_id: bead.into(),
            external_ref: String::new(),
            outcome_state: "LANDED".into(),
            sha: String::new(),
            ask_id: None,
            attempts,
        }
    }

    fn snap(halted: bool, pending: Result<u64, String>, rev: &str) -> Snapshot {
        Snapshot {
            halted,
            pending,
            rev: rev.into(),
        }
    }

    fn task() -> IntakeGhCloseout {
        IntakeGhCloseout {
            interval_ms: 30_000,
            config: [("SPIRA_SKULD_LABEL".to_string(), "lbl".to_string())].into(),
        }
    }

    fn event(tag: &str, body: &str, at: u64, id: &str, cause: Option<&str>) -> Event {
        Event {
            id: EventId(id.into()),
            stream: StreamKey(STREAM.into()),
            kind: EventKind::new(tag, body),
            at,
            cause: cause.map(|c| EventId(c.into())),
            correlation: CorrelationId("c".into()),
        }
    }

    fn answer(asked: &str, tag: &str, body: &str, at: u64) -> Vec<Command> {
        let spec = EffectSpec::probe(asked, "", 1);
        let req = serde_json::json!({ "stream": STREAM, "spec": spec }).to_string();
        let ev = event(tag, body, at, "ans", Some("req"));
        let mut view = Projection::default();
        view.push(&event(EFFECT_REQUESTED, &req, 1, "req", None));
        view.push(&ev);
        task().handle(&Ctx::new(at, 1), &view, &ev)
    }

    #[test_id(tyb83le)]
    #[test]
    fn a_halted_world_is_skipped_before_anything_is_read_of_the_pending_rows() {
        assert_eq!(
            decide(&snap(true, Ok(4), "")),
            Decision::Skip("halted".into())
        );
        assert_eq!(
            decide(&snap(true, Err("x".into()), "")),
            Decision::Skip("halted".into())
        );
    }

    #[test_id(tq2b8f5)]
    #[test]
    fn only_a_readable_nonzero_count_of_pending_rows_drains() {
        assert_eq!(decide(&snap(false, Ok(1), "")), Decision::Drain);
        assert_eq!(
            decide(&snap(false, Ok(0), "")),
            Decision::Skip("none".into())
        );
        assert_eq!(
            decide(&snap(false, Err("down".into()), "")),
            Decision::Skip("unreadable".into())
        );
    }

    #[test_id(t28qt77)]
    #[test]
    fn the_revision_names_each_row_with_its_attempts_in_sorted_order_and_moves_with_an_attempt() {
        let rows = [pending("b", 1), pending("a", 0)];
        assert_eq!(revision(&rows), "a:0,b:1");
        assert_ne!(
            revision(&rows),
            revision(&[pending("b", 2), pending("a", 0)])
        );
        assert_eq!(revision(&[]), "");
        assert_eq!(drain_key("a:0"), "gh-closeout/a:0");
    }

    #[test_id(taug0t4)]
    #[test]
    fn a_tick_probes_and_rearms_an_interval_on() {
        let ev = event(TICK, "", 1_000, "t", None);
        let mut view = Projection::default();
        view.push(&ev);
        let out = task().handle(&Ctx::new(1_000, 1), &view, &ev);
        let [Command::Probe(p), Command::Timer { at, kind }] = &out[..] else {
            panic!("expected a probe then a timer")
        };
        assert_eq!(
            (p.name.as_str(), p.deadline_ms),
            (OBSERVE, OBSERVE_DEADLINE_MS)
        );
        assert_eq!((*at, kind.tag.as_str()), (31_000, TICK));
    }

    #[test_id(tyv0u5c)]
    #[test]
    fn an_observe_answer_with_rows_pending_asks_for_a_drain_keyed_by_their_revision() {
        let body = serde_json::to_string(&snap(false, Ok(2), "a:0,b:1")).unwrap();
        let out = answer(OBSERVE, EFFECT_SUCCEEDED, &body, 9);
        let [Command::Effect(e)] = &out[..] else {
            panic!("expected one effect")
        };
        assert_eq!(
            (e.name.as_str(), e.key.as_str(), e.deadline_ms),
            (DRAIN, "gh-closeout/a:0,b:1", DRAIN_DEADLINE_MS)
        );
        assert_eq!(config_of(e).unwrap(), task().config);
    }

    #[test_id(tzq97jn)]
    #[test]
    fn an_observe_answer_that_skips_asks_for_nothing() {
        for s in [
            snap(true, Ok(2), ""),
            snap(false, Ok(0), ""),
            snap(false, Err("e".into()), ""),
        ] {
            let out = answer(
                OBSERVE,
                EFFECT_SUCCEEDED,
                &serde_json::to_string(&s).unwrap(),
                9,
            );
            assert!(out.is_empty());
        }
        assert!(answer(OBSERVE, EFFECT_SUCCEEDED, "not json", 9).is_empty());
    }

    #[test_id(t2jgrfs)]
    #[test]
    fn a_finished_drain_wakes_the_task_an_interval_later() {
        let out = answer(DRAIN, EFFECT_SUCCEEDED, "done", 5_000);
        assert!(matches!(&out[..], [Command::Due { at: 35_000 }]));
    }

    #[test_id(tzjtu1q)]
    #[test]
    fn a_rows_cadence_is_read_from_the_settings_it_is_handed_and_a_key_they_lack_refuses_the_build()
    {
        use crate::tests::{pins, Nowhere, Pins};
        let row = Row::<Pins, Nowhere>::TASK;
        let keys = row.keys.concat();
        let s = pins(&keys, &[(CADENCE_KEY, "4242")]);
        assert_eq!((row.cadence_ms)(&s), 4_242_000);
        let mut lacking = pins(&keys, &[]);
        lacking.0.remove(CADENCE_KEY);
        assert!(std::panic::catch_unwind(|| (row.build)(&lacking)).is_err());
    }
}
