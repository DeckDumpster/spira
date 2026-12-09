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

use crate::Host;
use std::collections::BTreeMap;
use task_kernel::Settings;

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
pub fn run_observe<E: Host>(e: &E, _key: &str, s: &EffectSpec) -> Result<String, String> {
    let config = config_of(s)?;
    let lc = LcClient::socket(e.lc_socket())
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
pub fn run_file<E: Host>(e: &E, _key: &str, s: &EffectSpec) -> Result<String, String> {
    run_file_with(e, s, may_file)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TriggerWarden {
    pub interval_ms: u64,
    pub config: BTreeMap<String, String>,
}

impl TriggerWarden {
    pub fn from_settings(settings: &impl Settings) -> Result<Self, String> {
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

// ---- the task's row ----

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::Only(&["planning/", "lifecycle/"]),
        plane: runtime::Plane::Work,
        signal: &[],
        boot: TriggerWarden::boot,
        cadence_ms: |s| crate::cadence(s, CADENCE_KEY),
        files: |_| vec![],
        units: |_| vec![],
        forge: &[],
        topics: task_kernel::topics::HEARS_WORLD,
        period: None,
        effects: EFFECTS,
        runners: &[(OBSERVE, run_observe), (FILE, run_file)],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |s| crate::refuse(NAME, TriggerWarden::from_settings(s)).registration(),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("trigger.warden.file", runtime::pools::EffectClass::Store),
    ("trigger.warden.observe", runtime::pools::EffectClass::Store),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> BTreeMap<String, String> {
        [
            (CADENCE_KEY, "600"),
            ("SPIRA_SCOPE_LABEL", "scope-x"),
            ("SPIRA_WARDEN_LABEL", "warden-x"),
            ("SPIRA_RUN", "run-x"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .into()
    }

    fn snap() -> Snapshot {
        Snapshot {
            halted: false,
            open_sweeps: Ok(0),
            last_close: 0,
            now: 10_000,
        }
    }

    fn skip(s: &Snapshot) -> String {
        match decide(s, &config()) {
            Decision::Skip(why) => why,
            Decision::File(_) => "file".into(),
        }
    }

    #[test_id(te9vqrg)]
    #[test]
    fn a_halted_world_skips_before_the_count_is_read() {
        let s = Snapshot {
            halted: true,
            open_sweeps: Err("x".into()),
            ..snap()
        };
        assert_eq!(skip(&s), "halted");
    }

    #[test_id(tjhh61e)]
    #[test]
    fn an_unreadable_count_and_an_open_sweep_each_skip_saying_why() {
        let unreadable = Snapshot {
            open_sweeps: Err("down".into()),
            ..snap()
        };
        assert_eq!(skip(&unreadable), "unreadable");
        let open = Snapshot {
            open_sweeps: Ok(1),
            ..snap()
        };
        assert_eq!(skip(&open), "open");
    }

    #[test_id(t5qysoo)]
    #[test]
    fn a_sweep_closed_inside_the_cooldown_skips_and_one_a_cooldown_ago_does_not() {
        let inside = Snapshot {
            last_close: 9_500,
            ..snap()
        };
        assert_eq!(skip(&inside), "cooldown");
        let ended = Snapshot {
            last_close: 9_400,
            ..snap()
        };
        assert_eq!(skip(&ended), "file");
    }

    #[test_id(tnqix3p)]
    #[test]
    fn no_known_close_means_no_cooldown() {
        assert_eq!(skip(&snap()), "file");
        assert_eq!(cooldown_left_s(&snap(), &config()), None);
    }

    #[test_id(tjfmbn7)]
    #[test]
    fn a_cadence_the_config_lacks_makes_a_zero_cooldown() {
        let s = Snapshot {
            last_close: 9_999,
            ..snap()
        };
        assert_eq!(cooldown_s(&BTreeMap::new()), 0);
        assert!(matches!(decide(&s, &BTreeMap::new()), Decision::File(_)));
    }

    #[test_id(tkz8am0)]
    #[test]
    fn the_sweep_filed_carries_the_labels_the_config_names() {
        let Decision::File(bead) = decide(&snap(), &config()) else {
            panic!("expected a filing");
        };
        assert_eq!(bead.title, TITLE);
        assert_eq!(bead.body, DESCRIPTION);
        assert_eq!(bead.kind, "task");
        assert_eq!(bead.priority, 3);
        assert_eq!(
            bead.labels,
            ["scope-x", "warden-x", "delivers:note:run-x/warden.log"]
        );
        assert_eq!((bead.persona, bead.repo), (None, None));
    }

    #[test_id(t3qrzj4)]
    #[test]
    fn the_cooldown_ends_in_the_seconds_left_on_the_clock_it_is_asked_on() {
        let s = Snapshot {
            last_close: 9_700,
            ..snap()
        };
        assert_eq!(cooldown_left_s(&s, &config()), Some(300));
        assert_eq!(due(&s, &config(), 4_000), Some(4_000 + 300_000));
        let ended = Snapshot {
            last_close: 9_000,
            ..snap()
        };
        assert_eq!(due(&ended, &config(), 4_000), None);
        assert_eq!(due(&snap(), &config(), 4_000), None);
    }

    #[test_id(t7457my)]
    #[test]
    fn the_idempotency_key_names_the_sweep_it_follows() {
        assert_eq!(filing_key(77), "warden-sweep/77");
    }

    #[test_id(tiwu4j9)]
    #[test]
    fn the_step_table_skips_on_each_hold_back_files_on_file_and_refuses_the_rest() {
        assert_eq!(step(Step::Observe, "unreadable"), Ok(Step::Skip));
        assert_eq!(step(Step::Observe, "open"), Ok(Step::Skip));
        assert_eq!(step(Step::Observe, "file"), Ok(Step::Filed));
        assert_eq!(
            step(Step::Observe, "lane"),
            Err("no step on lane from Observe".into())
        );
        assert_eq!(
            step(Step::Skip, "file"),
            Err("no step on file from Skip".into())
        );
    }

    #[test_id(thec8vk)]
    #[test]
    fn the_file_guard_refuses_an_open_or_unreadable_count_naming_the_sweep() {
        assert_eq!(may_file(&Ok(0)), Ok(()));
        assert!(may_file(&Ok(1))
            .unwrap_err()
            .starts_with("a sweep is open or unreadable: 1 trigger bead(s)"));
        assert!(may_file(&Err("down".into()))
            .unwrap_err()
            .starts_with("a sweep is open or unreadable: cannot count"));
    }
}
