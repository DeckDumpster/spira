//! `trigger.warden`: files the warden's scheduled sweep bead. Replaces `spira-warden-prod`
//! (ExecStartPre `world guard`; ExecStart `spira/warden-trigger.sh`). Pattern P1, stateless.
//! Contract: `wiki/projects/spira/designs/tasks/trigger-warden.md`.
//!
//! # Tick
//!
//! Runs on what its reads and [`files`] name, and `SPIRA_RUNTIME_TRIGGER_WARDEN_SECS` after the last sweep's close.
//! Single-flight replaces the `flock`. While the world is halted nothing acts. The script's retry
//! loop goes: a failed count is a skip and the next tick retries; a failed write is retried by the
//! effect runner with S3 backoff. No effect sleeps.
//!
//! # Observe
//!
//! `trigger.warden.observe` returns a [`Snapshot`]: `open_sweeps`, the counter `trigger.groom`
//! uses over `<SPIRA_SCOPE_LABEL>,<SPIRA_WARDEN_LABEL>` (the `content` query plus the `LcClient`
//! list). No lane check and no threshold.
//!
//! # Decide
//!
//! `decide(snap) -> Decision`, pure and stateless: an unreadable count skips and says why; an open
//! sweep skips; otherwise file one sweep. No fixture suite exists; T5 uses fixtures captured from
//! the script's three exits.
//!
//! # Act
//!
//! | Effect | Class | Deadline | Idempotency key | Refuses |
//! |---|---|---|---|---|
//! | `trigger.warden.observe` (probe) | store | 30 s | tick id | — |
//! | `trigger.warden.file` | store | 600 s | `warden-sweep/<last sweep's close>` | a re-count showing an open sweep ([`may_file`]) |
//!
//! The bead and its lifecycle row are written in one call: title [`TITLE`], type `task`,
//! priority 3, labels `<scope>,<warden label>,delivers:note:<SPIRA_RUN>/warden.log`, description
//! [`DESCRIPTION`]. No inbox line; the script's stdout lines become wide-event fields.
//!
//! # Silence
//!
//! An idle tick, with a sweep already open, emits only the probe. No carried state, no Emit.
//!
//! # Replaces
//!
//! `spira-warden-prod.service` and `.timer` and their `world guard`; children
//! `mimir-trigger open-trigger-count` (up to 4 per tick), `bdq create`, `spira-lc create-bead`,
//! `timeout`, `flock`, the `lib.sh` bootstrap. Pinned config: [`KEYS`]; `SPIRA_WARDEN_ATTEMPTS`,
//! `SPIRA_WARDEN_BACKOFF` and `SPIRA_WARDEN_CALL_TIMEOUT` retire with the retry loop.
//!
//! # Reverse
//!
//! Release rollback restores the unit and timer; Observe mode shadows `trigger.warden.file`.

use std::collections::BTreeMap;

use runtime::event::*;
use serde::{Deserialize, Serialize};

use spira_store::lc_call::LcClient;

use super::trigger_groom::{
    config_input, config_of, dedup_labels, file_effect, guard, halted, run_file_with, walk,
};
use super::{Bead, Cycle, Decision, Transition};

pub const NAME: &str = "trigger.warden";
pub const STREAM: &str = "task.trigger.warden";
pub const TICK: EventKindTag = "trigger.warden.tick";

pub const OBSERVE: &str = "trigger.warden.observe";
pub const FILE: &str = "trigger.warden.file";
pub const EFFECTS: &[&str] = &[OBSERVE, FILE];

pub const CADENCE_KEY: &str = "SPIRA_RUNTIME_TRIGGER_WARDEN_SECS";
pub const KEYS: &[&str] = &[
    CADENCE_KEY,
    "SPIRA_SCOPE_LABEL",
    "SPIRA_WARDEN_LABEL",
    "SPIRA_RUN",
];

pub const TITLE: &str = "Warden sweep — landed work in force, anomalies attributed";
pub const DESCRIPTION: &str = "Scheduled sweep: the warden persona judges whether landed fixes are in force (filing a follow-up for any that are not) and attributes anomalies no probe could. See spira/runes/warden.md.";

const OBSERVE_DEADLINE_MS: u64 = 30_000;
const FILE_DEADLINE_MS: u64 = 600_000;
const CYCLE: Cycle = Cycle {
    stream: STREAM,
    tick: TICK,
    observe: OBSERVE,
    deadline_ms: OBSERVE_DEADLINE_MS,
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub halted: bool,
    pub open_sweeps: Result<u64, String>,
    /// Epoch seconds the newest closed sweep closed at; 0 when none is known.
    #[serde(default)]
    pub last_close: u64,
    /// Epoch seconds when the snapshot was read.
    #[serde(default)]
    pub now: u64,
}

/// The seconds `SPIRA_RUNTIME_TRIGGER_WARDEN_SECS` gives between a sweep's close and the next filing.
fn cooldown_s(config: &BTreeMap<String, String>) -> u64 {
    config
        .get(CADENCE_KEY)
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0)
}

/// The seconds left of the last sweep's cooldown, or `None` when it has ended or no sweep closed.
fn cooldown_left_s(snap: &Snapshot, config: &BTreeMap<String, String>) -> Option<u64> {
    (snap.last_close > 0)
        .then(|| (snap.last_close + cooldown_s(config)).saturating_sub(snap.now))
        .filter(|left| *left > 0)
}

/// The moment the cooldown ends, on the clock `now_ms` reads.
pub fn due(snap: &Snapshot, config: &BTreeMap<String, String>, now_ms: u64) -> Option<u64> {
    cooldown_left_s(snap, config).map(|left| now_ms + left * 1000)
}

/// The idempotency key of a filing made after the sweep that closed at `last_close`.
pub fn filing_key(last_close: u64) -> String {
    format!("warden-sweep/{last_close}")
}

/// The files the decision reads: the halt.
pub fn files(s: &crate::Settings) -> Vec<std::path::PathBuf> {
    vec![s.world.run_dir.join("world.halted")]
}

/// When the newest bead under `labels` closed, from the store's own `closed_at`.
fn last_close(lc: &LcClient, labels: &str) -> u64 {
    let Ok(listed) = lc.call(&[
        "content", "list", "--all", "--limit", "0", "--label", labels, "--json",
    ]) else {
        return 0;
    };
    let text = listed.out.find('[').map_or("", |i| &listed.out[i..]);
    let Ok(serde_json::Value::Array(rows)) = serde_json::from_str::<serde_json::Value>(text) else {
        return 0;
    };
    rows.iter()
        .filter(|_| listed.code == 0)
        .filter_map(|r| r.get("closed_at")?.as_str())
        .filter_map(reconciler_engine::clock::epoch_of_iso)
        .max()
        .unwrap_or(0)
}

pub use super::trigger_groom::Step;

pub const TRANSITIONS: &[Transition<Step>] = &[
    Transition {
        from: Step::Observe,
        on: "unreadable",
        to: Step::Skip,
        effects: &[],
    },
    Transition {
        from: Step::Observe,
        on: "open",
        to: Step::Skip,
        effects: &[],
    },
    Transition {
        from: Step::Observe,
        on: "file",
        to: Step::Filed,
        effects: &[FILE],
    },
];

/// The tick's next step on `on`, or a refusal naming the step it is in.
pub fn step(from: Step, on: &str) -> Result<Step, String> {
    walk(TRANSITIONS, from, on)
}

/// The file effect's own guard: the open-sweep count it re-reads before writing.
pub fn may_file(recount: &Result<u64, String>) -> Result<(), String> {
    guard(recount).map_err(|e| format!("a sweep is open or unreadable: {e}"))
}

/// The pure decision over one snapshot, with `config` the pinned [`KEYS`].
pub fn decide(snap: &Snapshot, config: &BTreeMap<String, String>) -> Decision {
    if snap.halted {
        return Decision::Skip("halted".into());
    }
    match snap.open_sweeps {
        Err(_) => Decision::Skip("unreadable".into()),
        Ok(n) if n > 0 => Decision::Skip("open".into()),
        Ok(_) if cooldown_left_s(snap, config).is_some() => Decision::Skip("cooldown".into()),
        Ok(_) => {
            let run = config.get("SPIRA_RUN").cloned().unwrap_or_default();
            let mut labels: Vec<String> = dedup_labels(config, "SPIRA_WARDEN_LABEL")
                .split(',')
                .filter(|l| !l.is_empty())
                .map(str::to_string)
                .collect();
            labels.push(format!("delivers:note:{run}/warden.log"));
            Decision::File(Bead {
                title: TITLE.into(),
                kind: "task".into(),
                priority: 3,
                labels,
                body: DESCRIPTION.into(),
                persona: None,
                repo: None,
            })
        }
    }
}

/// `trigger.warden.observe`: whether the world is halted and how many sweeps are open.
pub fn run_observe(e: &crate::Effects, _key: &str, s: &EffectSpec) -> Result<String, String> {
    let config = config_of(s)?;
    let lc = LcClient::socket(&e.world.lc_socket)
        .within(std::time::Duration::from_millis(OBSERVE_DEADLINE_MS));
    let labels = dedup_labels(&config, "SPIRA_WARDEN_LABEL");
    let snap = Snapshot {
        halted: halted(e),
        open_sweeps: mimir_trigger::observe::open_trigger_count_on(&lc, &labels),
        last_close: last_close(&lc, &labels),
        now: spira_config::vtime::now_epoch(),
    };
    serde_json::to_string(&snap).map_err(|e| e.to_string())
}

/// `trigger.warden.file`.
pub fn run_file(e: &crate::Effects, _key: &str, s: &EffectSpec) -> Result<String, String> {
    run_file_with(e, s, may_file)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TriggerWarden {
    pub interval_ms: u64,
    pub config: BTreeMap<String, String>,
}

impl TriggerWarden {
    pub fn from_settings(settings: &crate::Settings) -> Result<Self, String> {
        Ok(TriggerWarden {
            interval_ms: super::cadence_ms(settings, CADENCE_KEY)?,
            config: super::pinned(settings, KEYS)?,
        })
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("trigger.warden/boot", STREAM, EventKind::new(TICK, ""))
    }

    pub fn registration(self) -> Registration {
        Registration::new(NAME, self)
    }
}

impl Handler for TriggerWarden {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, EFFECT_SUCCEEDED]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        CYCLE.handle_due(
            self.interval_ms,
            view,
            ev,
            || config_input(&self.config),
            |body| {
                let Ok(snap) = serde_json::from_str::<Snapshot>(body) else {
                    return vec![];
                };
                match decide(&snap, &self.config) {
                    Decision::Skip(why) => {
                        ctx.event().set("warden.skip", why.as_str());
                        vec![]
                    }
                    Decision::File(bead) => vec![file_effect(
                        FILE,
                        filing_key(snap.last_close),
                        bead,
                        dedup_labels(&self.config, "SPIRA_WARDEN_LABEL"),
                        FILE_DEADLINE_MS,
                    )],
                }
            },
            |body| {
                serde_json::from_str::<Snapshot>(body)
                    .ok()
                    .and_then(|snap| due(&snap, &self.config, ev.at))
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::f::{asked, boot, swept, TASKS};

    const NOW: u64 = 1_800_000_000;

    fn snapshot(last_close: u64) -> Snapshot {
        Snapshot {
            halted: false,
            open_sweeps: Ok(0),
            last_close,
            now: NOW,
        }
    }

    fn observing(s: &crate::Settings, snap: &Snapshot) -> runtime::taskrig::TaskRig {
        let body = serde_json::to_string(snap).unwrap();
        let rig = swept(NAME, s)
            .double(OBSERVE, move |_| Ok(body.clone()))
            .double(FILE, |_| Ok(String::new()));
        boot(TASKS.iter().find(|t| t.name == NAME).unwrap(), rig)
    }

    fn cadence_s(s: &crate::Settings) -> u64 {
        s.task_config[CADENCE_KEY].trim().parse().unwrap()
    }

    #[test_id(teyo71l)]
    #[test]
    fn a_sweep_closed_inside_the_cadence_arms_a_due_at_its_close_plus_the_cadence_and_files_nothing_before(
    ) {
        let s = crate::settings::fixture();
        let mut rig = observing(&s, &snapshot(NOW - cadence_s(&s) + 4));
        assert_eq!(asked(&rig, FILE), 0, "the cooldown holds the filing");
        rig.advance(3_999).unwrap();
        assert_eq!(asked(&rig, OBSERVE), 1);
        rig.advance(1).unwrap();
        assert_eq!(
            asked(&rig, OBSERVE),
            2,
            "the observe runs at the close plus the cadence"
        );
    }

    #[test_id(tntluyg)]
    #[test]
    fn no_sweep_ever_closed_files_at_once_and_arms_no_due() {
        let s = crate::settings::fixture();
        let mut rig = observing(&s, &snapshot(0));
        assert_eq!(asked(&rig, FILE), 1);
        rig.advance(3_600_000).unwrap();
        assert_eq!(asked(&rig, OBSERVE), 1);
    }

    #[test_id(tlhe8cj)]
    #[test]
    fn the_filing_key_is_the_close_of_the_sweep_before_it() {
        let s = crate::settings::fixture();
        let past = NOW - cadence_s(&s) - 1;
        let keys = |rig: &runtime::taskrig::TaskRig| -> Vec<String> {
            rig.requested()
                .iter()
                .filter(|q| q.name == FILE)
                .map(|q| q.key.clone())
                .collect()
        };
        assert_eq!(keys(&observing(&s, &snapshot(past))), [filing_key(past)]);
        assert_eq!(
            keys(&observing(&s, &snapshot(past))),
            keys(&observing(&s, &snapshot(past))),
            "two passes over one input share a key"
        );
        assert_eq!(
            keys(&observing(&s, &snapshot(past - 1))),
            [filing_key(past - 1)],
            "a moved input is a new key"
        );
    }
}
