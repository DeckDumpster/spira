//! `trigger.mimir`: files the Mimir persona's retrospective bead. Replaces `spira-mimir-prod`
//! (ExecStartPre `world guard`; ExecStart a shim that execs `mimir-trigger`).
//! Pattern P1, stateless. Contract: `wiki/projects/spira/designs/tasks/trigger-mimir.md`.
//!
//! # Tick
//!
//! Runs on what its reads and [`files`] name, and at `lastpass + SPIRA_MIMIR_MAX_GAP_SECONDS` while commits wait past the watermark. Single-flight replaces the `flock` on
//! `mimir-trigger.lock`. While the world is halted nothing acts.
//!
//! # Observe
//!
//! `trigger.mimir.observe` returns a [`Snapshot`]: `open_triggers` (`Real::open_trigger_count`
//! as the `content` query plus the `LcClient` list), `lane_admitted`, `lastpass` (when the pass
//! last heard finished on `persona/mimir/pass` ended, carried), `watermark` (the persona's file), `landings_since_watermark` (`engine::parse_landing_ids` over
//! `git log` on the home repo and every `SPIRA_REPO_MAP` repo) and `invalid_closed_raw`
//! (`strand::detectors::detect_invalid_closed`, in-process).
//!
//! # Decide
//!
//! `mimir_trigger::engine` already holds the pure core (`time_trigger`, `landing_trigger`,
//! `invalid_closed_rows`, `trigger_labels`, `reason_text`, `description`). In order: a count error
//! or an open trigger skips; an unadmitted lane skips; fire when `now - lastpass >=
//! SPIRA_MIMIR_MAX_GAP_SECONDS`, or `landings >= SPIRA_MIMIR_LANDING_INTERVAL`, or there is any
//! invalid-closed row. Fixtures: the 17 engine tests, the 5 `main.rs` tests,
//! and `real.rs`'s open-trigger test.
//!
//! # Act
//!
//! | Effect | Class | Deadline | Idempotency key | Refuses |
//! |---|---|---|---|---|
//! | `trigger.mimir.observe` (probe) | store | 120 s | tick id | — |
//! | `trigger.mimir.file` | store | 120 s | `mimir-sweep/<lastpass>` | an open-trigger re-count above 0 ([`may_file`]) |
//!
//! The bead: title `Mimir pass — <reason>` (`<n>s elapsed`, `<n> landings` and
//! `<n> invalid-closed row(s)` joined with `, `), type `task`, priority 3, labels
//! `<scope>,<mimir label>,delivers:note:<SPIRA_RUN>/mimir.log`, the body of
//! `engine::description`; bead and lifecycle row together. No inbox line.
//!
//! # Silence
//!
//! An idle tick (a trigger already open, or no trigger condition) emits only the probe.
//!
//! # Replaces
//!
//! `spira-mimir-prod.service` and `.timer`, the `world guard` and the shim; children `bdq list`,
//! `bdq create`, `git log` per repo, `date`, the `spira-lc` list. The `mimir-trigger repo-lanes |
//! lane-admitted | open-trigger-count` doors retire with `trigger.groom`. Pinned config: [`KEYS`].
//!
//! # Reverse
//!
//! Release rollback restores the unit, the timer and the shim; Observe mode shadows the file.

use crate::Host;
use std::collections::BTreeMap;
use task_kernel::dirs::repo_map_files;
use task_kernel::Settings;

use runtime::event::*;
use serde::{Deserialize, Serialize};

use mimir_trigger::engine;
use mimir_trigger::observe as obs;
use spira_pub::persona;
use spira_store::lc_call::LcClient;

use super::trigger_groom::{
    dedup_labels, file_effect, guard, halted, heard_pass, run_file_with, walk, Look,
};
use super::{Bead, Cycle, Decision, Transition};
use task_kernel::answers::carried;

pub const NAME: &str = "trigger.mimir";
pub const STREAM: &str = "task.trigger.mimir";
pub const TICK: EventKindTag = "trigger.mimir.tick";
pub const STATE: EventKindTag = "trigger.mimir.state";

pub const OBSERVE: &str = "trigger.mimir.observe";
pub const FILE: &str = "trigger.mimir.file";
pub const EFFECTS: &[&str] = &[OBSERVE, FILE];

pub const CADENCE_KEY: &str = "SPIRA_RUNTIME_TRIGGER_MIMIR_SECS";
pub const KEYS: &[&str] = &[
    CADENCE_KEY,
    "SPIRA_RUN",
    "SPIRA_REPO_MAP",
    "SPIRA_PLAN_LABEL",
    "SPIRA_INCIDENT_LABEL",
    "SPIRA_GROOMER_LABEL",
    "SPIRA_MIMIR_LABEL",
    "SPIRA_SPIKE_LABEL",
    "SPIRA_CZAR_LABEL",
    "SPIRA_SCOPE_LABEL",
    "SPIRA_MIMIR_MAX_GAP_SECONDS",
    "SPIRA_MIMIR_LANDING_INTERVAL",
    "SPIRA_MIMIR_MAX_BEADS",
    "SPIRA_METRICS_ENDPOINT",
];

// literal-ok: an idempotency-key prefix, not the sweep label
const KEY_PREFIX: &str = "mimir-sweep";
const DEADLINE_MS: u64 = 120_000;
const CYCLE: Cycle = Cycle {
    stream: STREAM,
    tick: TICK,
    observe: OBSERVE,
    deadline_ms: DEADLINE_MS,
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub halted: bool,
    pub open_triggers: Result<u64, String>,
    pub lane_admitted: bool,
    pub now: i64,
    pub lastpass: i64,
    pub watermark: i64,
    pub landings_since_watermark: u64,
    pub invalid_closed_raw: String,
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
        on: "lane",
        to: Step::Skip,
        effects: &[],
    },
    Transition {
        from: Step::Observe,
        on: "no-trigger",
        to: Step::Skip,
        effects: &[],
    },
    Transition {
        from: Step::Observe,
        on: "recent",
        to: Step::Skip,
        effects: &[],
    },
    Transition {
        from: Step::Observe,
        on: "time",
        to: Step::Filed,
        effects: &[FILE],
    },
    Transition {
        from: Step::Observe,
        on: "landing",
        to: Step::Filed,
        effects: &[FILE],
    },
    Transition {
        from: Step::Observe,
        on: "invalid-closed",
        to: Step::Filed,
        effects: &[FILE],
    },
];

/// The tick's next step on `on`, or a refusal naming the step it is in.
pub fn step(from: Step, on: &str) -> Result<Step, String> {
    walk(TRANSITIONS, from, on)
}

/// The file effect's own guard: the open-trigger count it re-reads before writing.
pub fn may_file(recount: &Result<u64, String>) -> Result<(), String> {
    guard(recount)
}

/// The pure decision over one snapshot, with `config` the pinned [`KEYS`].
pub fn decide(snap: &Snapshot, config: &BTreeMap<String, String>) -> Decision {
    if snap.halted {
        return Decision::Skip("halted".into());
    }
    match snap.open_triggers {
        Err(_) => return Decision::Skip("unreadable".into()),
        Ok(n) if n > 0 => return Decision::Skip("open".into()),
        Ok(_) => {}
    }
    if !snap.lane_admitted {
        return Decision::Skip("lane".into());
    }
    let num = |k: &str| config.get(k).and_then(|v| v.trim().parse::<i64>().ok());
    let (Some(max_gap), Some(interval), Some(max_beads)) = (
        num("SPIRA_MIMIR_MAX_GAP_SECONDS"),
        num("SPIRA_MIMIR_LANDING_INTERVAL"),
        num("SPIRA_MIMIR_MAX_BEADS"),
    ) else {
        return Decision::Skip("unreadable".into());
    };
    let elapsed = snap.now - snap.lastpass;
    let rows = engine::invalid_closed_rows(&snap.invalid_closed_raw);
    let reason = engine::TriggerReason {
        time: engine::time_trigger(elapsed, max_gap),
        landing: engine::landing_trigger(snap.landings_since_watermark, interval.max(0) as u64),
        invalid_closed: !rows.is_empty(),
    };
    if !reason.any() {
        return Decision::Skip("no-trigger".into());
    }
    let text = engine::reason_text(&reason, elapsed, snap.landings_since_watermark, rows.len());
    let joined = rows.join("\n");
    let body = engine::description(
        max_beads.max(0) as u64,
        &text,
        snap.lastpass,
        snap.watermark,
        reason.invalid_closed.then_some(joined.as_str()),
    );
    let run = config.get("SPIRA_RUN").cloned().unwrap_or_default();
    let mut labels: Vec<String> = dedup_labels(config, "SPIRA_MIMIR_LABEL")
        .split(',')
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect();
    labels.push(format!("delivers:note:{run}/mimir.log"));
    Decision::File(Bead {
        title: format!("Mimir pass — {text}"),
        kind: "task".into(),
        priority: 3,
        labels,
        body,
        persona: None,
        repo: None,
    })
}

/// The files a pass is decided from: the watermark and the repository map.
pub fn files(s: &impl Settings) -> Vec<std::path::PathBuf> {
    let mut files = vec![s.run_dir().join("mimir.watermark")];
    files.extend(repo_map_files(s));
    files
}

/// The idempotency key of a filing made from the pass that ended at `lastpass`.
pub fn filing_key(lastpass: i64) -> String {
    format!("{KEY_PREFIX}/{lastpass}")
}

/// When the time condition next holds, on the clock `now_ms` reads: the last pass plus the gap
/// while commits wait past the watermark, and the end of the window a recent filing covers while a filing is what the snapshot asks for.
pub fn due(
    snap: &Snapshot,
    config: &BTreeMap<String, String>,
    filed_at: Option<u64>,
    now_ms: u64,
) -> Option<u64> {
    let gap_s = config
        .get("SPIRA_MIMIR_MAX_GAP_SECONDS")
        .and_then(|g| g.trim().parse::<i64>().ok())?;
    let left_s = snap.lastpass + gap_s - snap.now;
    let by_time =
        (snap.landings_since_watermark > 0 && left_s > 0).then(|| now_ms + left_s as u64 * 1000);
    let by_filing = filed_at
        .filter(|_| {
            recently_filed(filed_at, now_ms, config)
                && matches!(decide(snap, config), Decision::File(_))
        })
        .map(|at| at + gap_s.max(0) as u64 * 1000);
    by_time.into_iter().chain(by_filing).min()
}

/// `trigger.mimir.state`: when the newest `trigger.mimir.file` succeeded.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub filed_at: Option<u64>,
    #[serde(default)]
    pub lastpass: i64,
}

fn gap_ms(config: &BTreeMap<String, String>) -> Option<u64> {
    config
        .get("SPIRA_MIMIR_MAX_GAP_SECONDS")
        .and_then(|g| g.trim().parse::<u64>().ok())
        .map(|s| s * 1000)
}

/// Whether a trigger filed at `filed_at` still covers `now` (both ms): at most one Mimir pass is
/// filed per `SPIRA_MIMIR_MAX_GAP_SECONDS`. The open-trigger count is the dedupe once the store
/// shows the bead; this covers the bead the store does not show yet, or one closed before its
/// pass ran, which the script would have filed again on the next quarter hour.
pub fn recently_filed(filed_at: Option<u64>, now: u64, config: &BTreeMap<String, String>) -> bool {
    let gap_ms = gap_ms(config).unwrap_or(0);
    filed_at.is_some_and(|at| now.saturating_sub(at) < gap_ms)
}

/// `trigger.mimir.observe`: the snapshot `decide` reads.
pub fn run_observe<E: Host>(e: &E, _key: &str, s: &EffectSpec) -> Result<String, String> {
    let Look { config, lastpass } =
        serde_json::from_str(&s.input).map_err(|e| format!("observe input: {e}"))?;
    let lc = LcClient::socket(e.lc_socket());
    let reg = obs::registry(&config)?;
    let labels = obs::lane_labels(&config)?;
    let run = std::path::PathBuf::from(obs::pinned(&config, "SPIRA_RUN")?);
    let watermark = obs::read_epoch(&run.join("mimir.watermark"));
    let map_text =
        std::fs::read_to_string(obs::pinned(&config, "SPIRA_REPO_MAP")?).unwrap_or_default();
    let snap = Snapshot {
        halted: halted(e),
        open_triggers: obs::open_trigger_count_on(&lc, &dedup_labels(&config, "SPIRA_MIMIR_LABEL")),
        lane_admitted: obs::lane_admitted(&reg, &labels.mimir, &labels),
        now: spira_config::vtime::now_epoch() as i64,
        lastpass,
        watermark,
        landings_since_watermark: obs::landings_everywhere(&reg, &map_text, watermark),
        invalid_closed_raw: obs::invalid_closed_raw()?,
    };
    serde_json::to_string(&snap).map_err(|e| e.to_string())
}

/// `trigger.mimir.file`.
pub fn run_file<E: Host>(e: &E, _key: &str, s: &EffectSpec) -> Result<String, String> {
    run_file_with(e, s, may_file)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TriggerMimir {
    pub interval_ms: u64,
    pub config: BTreeMap<String, String>,
}

impl TriggerMimir {
    pub fn from_settings(settings: &impl Settings) -> Result<Self, String> {
        Ok(TriggerMimir {
            interval_ms: super::cadence_ms(settings, CADENCE_KEY)?,
            config: super::pinned(settings, KEYS)?,
        })
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("trigger.mimir/boot", STREAM, EventKind::new(TICK, ""))
    }

    pub fn registration(self) -> Registration {
        Registration::new(NAME, self).with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
    }
}

const ROW_PARTS: &[runtime::rows::Part] = &[
    runtime::rows::Part::Field("filed_at"),
    runtime::rows::Part::Field("lastpass"),
];

impl Handler for TriggerMimir {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, EFFECT_SUCCEEDED]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.stream.0 == STREAM
            && ev.kind.tag == EFFECT_SUCCEEDED
            && task_kernel::answers::answered_effect(view, ev).as_deref() == Some(FILE)
        {
            let carry = carried::<Carry>(view, &ev.stream, STATE);
            let mut out = super::commands(
                &carry,
                &Carry {
                    filed_at: Some(ev.at),
                    ..carry.clone()
                },
                STATE,
                vec![],
            );
            out.extend(gap_ms(&self.config).map(|gap| Command::Due { at: ev.at + gap }));
            return out;
        }
        let carry = carried::<Carry>(view, &ev.stream, STATE);
        let filed_at = carry.filed_at;
        let lastpass = heard_pass(carry.lastpass, persona::MIMIR_TOPIC, ctx.delivered());
        let mut out = CYCLE.handle_due(
            self.interval_ms,
            view,
            ev,
            || {
                let config = self.config.clone();
                serde_json::to_string(&Look { config, lastpass }).unwrap_or_default()
            },
            |body| {
                let Ok(snap) = serde_json::from_str::<Snapshot>(body) else {
                    return vec![];
                };
                match decide(&snap, &self.config) {
                    Decision::Skip(why) => {
                        ctx.event().set("mimir.skip", why.as_str());
                        vec![]
                    }
                    Decision::File(_)
                        if recently_filed(
                            carried::<Carry>(view, &ev.stream, STATE).filed_at,
                            ev.at,
                            &self.config,
                        ) =>
                    {
                        ctx.event().set("mimir.skip", "recent");
                        vec![]
                    }
                    Decision::File(bead) => vec![file_effect(
                        FILE,
                        filing_key(snap.lastpass),
                        bead,
                        dedup_labels(&self.config, "SPIRA_MIMIR_LABEL"),
                        DEADLINE_MS,
                    )],
                }
            },
            |body| {
                serde_json::from_str::<Snapshot>(body)
                    .ok()
                    .and_then(|snap| due(&snap, &self.config, filed_at, ev.at))
            },
        );
        if ev.stream.0 == STREAM && ev.kind.tag == TICK {
            let next = Carry {
                lastpass,
                ..carry.clone()
            };
            out.extend(super::commands(&carry, &next, STATE, vec![]));
        }
        out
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
        boot: TriggerMimir::boot,
        cadence_ms: |s| crate::cadence(s, CADENCE_KEY),
        files: files,
        units: |_| vec![],
        forge: &[],
        topics: &[
            task_kernel::topics::LAND_REF_TOPICS,
            spira_pub::topics::WORLD_STATE,
            spira_pub::persona::MIMIR_TOPIC,
        ],
        period: None,
        effects: EFFECTS,
        runners: &[(OBSERVE, run_observe), (FILE, run_file)],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |s| crate::refuse(NAME, TriggerMimir::from_settings(s)).registration(),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("trigger.mimir.file", runtime::pools::EffectClass::Store),
    ("trigger.mimir.observe", runtime::pools::EffectClass::Store),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> BTreeMap<String, String> {
        [
            ("SPIRA_MIMIR_MAX_GAP_SECONDS", "1000"),
            ("SPIRA_MIMIR_LANDING_INTERVAL", "25"),
            ("SPIRA_MIMIR_MAX_BEADS", "7"),
            ("SPIRA_SCOPE_LABEL", "scope-x"),
            ("SPIRA_MIMIR_LABEL", "mimir-x"),
            ("SPIRA_RUN", "run-x"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .into()
    }

    fn snap() -> Snapshot {
        Snapshot {
            halted: false,
            open_triggers: Ok(0),
            lane_admitted: true,
            now: 10_000,
            lastpass: 9_500,
            watermark: 9_000,
            landings_since_watermark: 3,
            invalid_closed_raw: String::new(),
        }
    }

    fn skip(s: &Snapshot) -> String {
        match decide(s, &config()) {
            Decision::Skip(why) => why,
            Decision::File(_) => "file".into(),
        }
    }

    fn filed(s: &Snapshot) -> Bead {
        match decide(s, &config()) {
            Decision::File(b) => b,
            Decision::Skip(why) => panic!("skipped: {why}"),
        }
    }

    #[test_id(t6n1l36)]
    #[test]
    fn a_halted_world_skips_before_anything_else_is_read() {
        let s = Snapshot {
            halted: true,
            open_triggers: Err("x".into()),
            ..snap()
        };
        assert_eq!(skip(&s), "halted");
    }

    #[test_id(t4vhxkf)]
    #[test]
    fn an_unreadable_or_open_trigger_count_skips() {
        let unreadable = Snapshot {
            open_triggers: Err("down".into()),
            ..snap()
        };
        assert_eq!(skip(&unreadable), "unreadable");
        let open = Snapshot {
            open_triggers: Ok(1),
            ..snap()
        };
        assert_eq!(skip(&open), "open");
    }

    #[test_id(tglyx2t)]
    #[test]
    fn a_lane_that_is_not_admitted_skips() {
        let s = Snapshot {
            lane_admitted: false,
            ..snap()
        };
        assert_eq!(skip(&s), "lane");
    }

    #[test_id(tvdk1bn)]
    #[test]
    fn a_missing_or_garbled_bound_in_the_config_skips_as_unreadable() {
        for key in [
            "SPIRA_MIMIR_MAX_GAP_SECONDS",
            "SPIRA_MIMIR_LANDING_INTERVAL",
            "SPIRA_MIMIR_MAX_BEADS",
        ] {
            let mut c = config();
            c.remove(key);
            assert_eq!(
                decide(&snap(), &c),
                Decision::Skip("unreadable".into()),
                "{key}"
            );
            c.insert(key.into(), "lots".into());
            assert_eq!(
                decide(&snap(), &c),
                Decision::Skip("unreadable".into()),
                "{key}"
            );
        }
    }

    #[test_id(tz5rpyk)]
    #[test]
    fn a_pass_with_no_reason_to_run_skips() {
        assert_eq!(skip(&snap()), "no-trigger");
    }

    #[test_id(tx268ao)]
    #[test]
    fn a_gap_since_the_last_pass_files_naming_the_elapsed_seconds() {
        let s = Snapshot {
            lastpass: 9_000,
            ..snap()
        };
        let bead = filed(&s);
        assert_eq!(bead.title, "Mimir pass — 1000s elapsed");
        assert!(bead.body.contains("cut at most 7 remedy beads"));
        assert!(bead.body.contains("lastpass ts=9000, watermark ts=9000"));
        let just_short = Snapshot {
            lastpass: 9_001,
            ..snap()
        };
        assert_eq!(skip(&just_short), "no-trigger");
    }

    #[test_id(t3uzmoq)]
    #[test]
    fn landings_at_the_interval_file_naming_the_count() {
        let s = Snapshot {
            landings_since_watermark: 25,
            ..snap()
        };
        assert_eq!(filed(&s).title, "Mimir pass — 25 landings");
        let short = Snapshot {
            landings_since_watermark: 24,
            ..snap()
        };
        assert_eq!(skip(&short), "no-trigger");
    }

    #[test_id(trrqq28)]
    #[test]
    fn invalid_closed_rows_file_and_ride_in_the_body_once_each() {
        let s = Snapshot {
            invalid_closed_raw:
                "INVALID-CLOSED sp-b — x\nINVALID-CLOSED sp-b — again\nALLOWED-IC sp-a — q\n".into(),
            ..snap()
        };
        let bead = filed(&s);
        assert_eq!(bead.title, "Mimir pass — 1 invalid-closed row(s)");
        assert!(bead.body.ends_with("INVALID-CLOSED sp-b — x"));
        let allowed_only = Snapshot {
            invalid_closed_raw: "ALLOWED-IC sp-a — q\n".into(),
            ..snap()
        };
        assert_eq!(skip(&allowed_only), "no-trigger");
    }

    #[test_id(t1pa4u3)]
    #[test]
    fn a_filing_carries_the_labels_the_config_names_and_no_persona() {
        let s = Snapshot {
            lastpass: 0,
            ..snap()
        };
        let bead = filed(&s);
        assert_eq!(bead.kind, "task");
        assert_eq!(bead.priority, 3);
        assert_eq!(
            bead.labels,
            ["scope-x", "mimir-x", "delivers:note:run-x/mimir.log"]
        );
        assert_eq!((bead.persona, bead.repo), (None, None));
    }

    #[test_id(th6qtqz)]
    #[test]
    fn the_step_table_files_on_each_reason_and_skips_on_each_hold_back() {
        for on in ["unreadable", "open", "lane", "no-trigger", "recent"] {
            assert_eq!(step(Step::Observe, on), Ok(Step::Skip), "{on}");
        }
        for on in ["time", "landing", "invalid-closed"] {
            assert_eq!(step(Step::Observe, on), Ok(Step::Filed), "{on}");
        }
        assert_eq!(
            step(Step::Observe, "score"),
            Err("no step on score from Observe".into())
        );
        assert_eq!(
            step(Step::Filed, "time"),
            Err("no step on time from Filed".into())
        );
    }

    #[test_id(tosr7v5)]
    #[test]
    fn the_file_guard_passes_only_a_readable_zero() {
        assert_eq!(may_file(&Ok(0)), Ok(()));
        assert!(may_file(&Ok(1)).is_err());
        assert!(may_file(&Err("down".into())).is_err());
    }

    #[test_id(tzbddbh)]
    #[test]
    fn the_idempotency_key_names_the_pass_it_follows() {
        assert_eq!(filing_key(42), "mimir-sweep/42"); // literal-ok: an idempotency-key shape, not the sweep label
    }

    #[test_id(tnue34z)]
    #[test]
    fn a_filing_inside_the_gap_is_recent_and_one_a_gap_ago_or_none_is_not() {
        let c = config();
        assert!(recently_filed(Some(5_000), 5_000 + 999_999, &c));
        assert!(!recently_filed(Some(5_000), 5_000 + 1_000_000, &c));
        assert!(!recently_filed(None, 5_000, &c));
        let mut no_gap = c.clone();
        no_gap.remove("SPIRA_MIMIR_MAX_GAP_SECONDS");
        assert!(!recently_filed(Some(5_000), 5_000, &no_gap));
        assert_eq!(gap_ms(&c), Some(1_000_000));
        assert_eq!(gap_ms(&no_gap), None);
    }

    #[test_id(t61v0kp)]
    #[test]
    fn the_time_condition_is_due_a_gap_after_the_last_pass_only_while_commits_wait() {
        let waiting = Snapshot {
            landings_since_watermark: 1,
            ..snap()
        };
        assert_eq!(due(&waiting, &config(), None, 50), Some(50 + 500 * 1000));
        let idle = Snapshot {
            landings_since_watermark: 0,
            ..snap()
        };
        assert_eq!(due(&idle, &config(), None, 50), None);
        let overdue = Snapshot {
            lastpass: 1_000,
            landings_since_watermark: 1,
            ..snap()
        };
        assert_eq!(due(&overdue, &config(), None, 50), None);
        let mut c = config();
        c.remove("SPIRA_MIMIR_MAX_GAP_SECONDS");
        assert_eq!(due(&waiting, &c, None, 50), None);
    }

    #[test_id(tzrdzh1)]
    #[test]
    fn a_recent_filing_that_the_snapshot_would_repeat_is_due_when_its_window_ends() {
        let wants_filing = Snapshot {
            lastpass: 1_000,
            landings_since_watermark: 25,
            ..snap()
        };
        assert_eq!(
            due(&wants_filing, &config(), Some(100_000), 100_500),
            Some(100_000 + 1_000_000)
        );
        assert_eq!(
            due(&wants_filing, &config(), Some(100_000), 2_000_000),
            None
        );
        let quiet = Snapshot {
            lastpass: 9_900,
            landings_since_watermark: 0,
            ..snap()
        };
        assert_eq!(due(&quiet, &config(), Some(100_000), 100_500), None);
    }
}
