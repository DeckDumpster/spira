//! # lifecycle.section — contract
//!
//! Family B of the scheduler consolidation, ported. The sections below are the contract page `wiki/projects/spira/designs/tasks/reconcile-section.md`.
//!
//! ## Tick
//!
//! - `Timer`, every 60 s (`OnUnitActiveSec=60s`, `OnBootSec=2min`, `AccuracySec=5s`, unit file).
//!   Boot tick at +120 s.
//! - Nothing else wakes it. Single-flight: one request in flight per tick. A tick that finds the
//!   previous effect still running re-arms and does nothing.
//! - The store's own floor `MIN_GAP_SECS = 50` (`spira-lc/src/control/sections/lifecycle.rs:28`)
//!   keeps a jittered timer from publishing twice. The task keeps the 60 s cadence and does not
//!   add a gate of its own.
//!
//! ## Observe
//!
//! There is no observe probe, because the decision is the store's. The verb reads, server-side:
//!
//! - the section's own record, `read_section(contract, section_key(lifecycle, …))` (`lifecycle.rs:197-201`);
//! - `store.records()` and `store.history(id, "bead")` for LANDED/CERTIFIED dwell (`lifecycle.rs:217-248`);
//! - the run dir's `world.halted` mtime as the only stop (`lifecycle.rs:337-344`);
//! - tsd families `cert-pass` (`tsd::pass::FAMILY`) and `round-attribution` (`lifecycle.rs:350-354`).
//!
//! Re-deriving these in the task would break law-a-watcher-asks-the-component-that-decides. The
//! task does not read them.
//!
//! ## Decide
//!
//! `decide(carry, now) -> Option<Publish>`, which always returns `Some`. The pure function that
//! matters is the store's: `below_floor`, `distance`, `certified_stays` and `round_events`
//! (`lifecycle.rs:144-178,107-121,360-404`) are already pure and covered by
//! `control/sections/lifecycle/tests.rs`. Carry: none.
//!
//! ## Act
//!
//! | Effect | Class | Deadline | Idempotency key | Refuses |
//! |---|---|---|---|---|
//! | `lifecycle.section.publish` → store verb `publish-section lifecycle` | store | 5 s (the socket client's `TIMEOUT`, `spira-lc/src/client.rs:18`) | `section/lifecycle@<tick-minute>`. The store makes the call idempotent by itself: `--expect-rev` on the current revision (`lifecycle.rs:308-310`), the 50 s gap, and the unchanged-within-5 m skip (`lifecycle.rs:304-307`) | a name other than `lifecycle` (`lifecycle.rs:47`); a store path that is unset or unreadable (`served.rs:268-279`); `cannot tell` on an unreadable run dir. An expect-rev conflict is a refusal, and the next tick retries it |
//!
//! Metrics (`spira_goodput_*`, `lifecycle.rs:181-193`) are pushed by lc-serve, not by the task.
//!
//! **Decision for Ryan.** The verb is a self-gated write, and 59 of every 60 answers are
//! `published:false`. Journaling each one as `effect.requested`/`succeeded` puts about 120
//! events an hour on this task alone. The two options:
//!
//! - **(a, default)** Run it as a `Probe` whose answer is discarded unless it reads
//!   `published:true`, in which case one `lifecycle.section.published` Emit is journaled. Under
//!   S4 Observe mode the probe must then be suppressed too: it is a write, so "Probes run" does
//!   not hold for it.
//! - **(b)** Add a read-only `publish-section lifecycle --dry-run` to the store so the task can
//!   decide, then act only on a change.
//!
//! ## Silence
//!
//! On an idle tick the store answers `{"published":false,"reason":…}`. Nothing is journaled,
//! nothing is emitted, and no metric is recorded: the store skips its own `record`
//! (`lifecycle.rs:49`). Under (a), one in-memory Probe and its outcome, neither journaled.
//!
//! ## Replaces
//!
//! - The `spira-lifecycle-section-prod.{service,timer}` units, and
//!   `StandardOutput=append:$SPIRA_RUN/lifecycle-section.log`. No watchd row reads that log.
//! - Children: one `spira-lc` exec per minute. lc-serve's own reads are unchanged.
//! - Config keys pinned, all server-side and unchanged: `SPIRA_LC_STORE_PATH`, `SPIRA_RUN`,
//!   `SPIRA_METRICS_ENDPOINT` (`served.rs:259,279,282`). The task's only own setting is
//!   `tasks.reconcile_section.interval_ms = 60000`.
//!
//! ## Reverse
//!
//! Release rollback restores the unit and timer. The task can also be set to `Observe`, which
//! under (a) means the probe is suppressed. Either way the section goes stale after its
//! `max_age` of 15 min (`lifecycle.rs:26`), and the reconciler's section reading shows that.
//!

use runtime::event::EventKindTag;
use serde::{Deserialize, Serialize};

use task_kernel::kit::{Cadence, Cfg, Decision, Input, Spec};

pub const NAME: &str = "lifecycle.section";
pub const STREAM: &str = "task.lifecycle.section";
pub const TICK: EventKindTag = "lifecycle.section.tick";
pub const STATE: EventKindTag = "lifecycle.section.state";
/// The one journaled fact, on a `published:true` answer (option (a)).
pub const PUBLISHED: EventKindTag = "lifecycle.section.published";

/// The store verb `publish-section lifecycle`, run as the tick's probe (option (a)).
pub const PUBLISH: &str = "lifecycle.section.publish";
pub const EFFECTS: &[&str] = &[PUBLISH];

pub const CADENCE_KEY: &str = "SPIRA_RUNTIME_LIFECYCLE_SECTION_SECS";
pub const KEYS: &[&str] = &[CADENCE_KEY];

pub const SPEC: Spec = Spec {
    name: NAME,
    stream: STREAM,
    tick: TICK,
    state: STATE,
    probe: PUBLISH,
    probe_deadline_ms: 5_000,
    cadence_key: CADENCE_KEY,
    calendar: false,
    effects: EFFECTS,
    keys: KEYS,
    probe_input_key: None,
    jitter_key: None,
};

/// The store's answer to `publish-section lifecycle`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    pub published: bool,
    pub reason: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    #[default]
    Idle,
    Published,
}

/// `state × answer → state`: the only machine is the store's; the task records a publish.
pub const TRANSITIONS: &[(Phase, &str, Phase)] = &[
    (Phase::Idle, "published:true", Phase::Published),
    (Phase::Published, "published:true", Phase::Published),
    (Phase::Published, "published:false", Phase::Published),
];

/// None of its own beyond the last publish it recorded.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub phase: Phase,
    pub published_at: Option<u64>,
}

pub struct ReconcileSection {
    pub cadence: Cadence,
    pub cfg: Cfg,
}

/// Always asks for one publish per tick (the tick's probe); records the first `published:true`
/// and nothing after it, so a steady store journals nothing. The publish time is the store's
/// (the section record carries it); the carry keeps no clock, so a replay records the same state.
pub fn decide(cfg: &Cfg, carry: &Carry, input: &Input<Snapshot>, now_ms: u64) -> Decision<Carry> {
    match input {
        Input::Fire => Ok((carry.clone(), vec![])),
        Input::Observed(s) if s.published && carry.phase == Phase::Idle => Ok((Carry { phase: Phase::Published, published_at: None }, vec![])),
        Input::Observed(_) => Ok((carry.clone(), vec![])),
        Input::Outcome { effect, .. } => Err(format!("{NAME}: in state {} no outcome of {effect} is expected; the publish is the tick's probe", phase_name(carry.phase))),
        Input::Lost(a) => a.as_failure(decide, cfg, carry, now_ms),
        Input::Ran(r) => Err(format!("{NAME}: in state {} no unit is expected, got {r:?}", phase_name(carry.phase))),
    }
}

fn phase_name(p: Phase) -> &'static str {
    match p {
        Phase::Idle => "idle",
        Phase::Published => "published",
    }
}

/// The runner of [`PUBLISH`]: the store verb `publish-section lifecycle` over the socket; its
/// answer is the snapshot.
pub fn publish(lc: &spira_store::lc_call::LcClient) -> Result<String, String> {
    lc.answer(&["publish-section", "lifecycle"])
        .map_err(String::from)
}

const ROW_PARTS: &[runtime::rows::Part] = &[runtime::rows::Part::Field("phase")];

/// A minute inside the store's `max_age` of 15 minutes: the section is republished before it reads stale.
pub const REPUBLISH_MS: u64 = 14 * 60_000;

/// A published or skipped answer that names its age is next due when the section is `REPUBLISH_MS` old.
fn due_on(cfg: &Cfg, _: &Carry, input: &Input<Snapshot>, now_ms: u64) -> Option<u64> {
    let Input::Observed(s) = input else {
        return None;
    };
    let cadence_ms = cfg
        .get(CADENCE_KEY)
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(60)
        .max(1)
        * 1000;
    if s.published {
        return Some(now_ms + REPUBLISH_MS);
    }
    let age_ms = s
        .reason
        .split_whitespace()
        .find_map(|w| w.strip_suffix('s').and_then(|n| n.parse::<u64>().ok()))?
        * 1000;
    Some(now_ms + REPUBLISH_MS.saturating_sub(age_ms).max(cadence_ms))
}

task_kernel::hosted!(
    ReconcileSection,
    extra = {
        const RETRY_PROBE: bool = true;
        fn due_on(cfg: &Cfg, carry: &Carry, input: &Input<Snapshot>, now_ms: u64) -> Option<u64> {
            due_on(cfg, carry, input, now_ms)
        }
    },
    failure = task_kernel::kit::plain_failure
);

// ---- the task's row ----

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::Looks {
            wakes: &["lifecycle/"],
            looks: &["telemetry/sections/"],
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot: ReconcileSection::boot,
        cadence_ms: task_kernel::kit::cadence_ms::<ReconcileSection, S>,
        files: files,
        units: |_| vec![],
        forge: &[],
        topics: task_kernel::topics::HEARS_WORLD,
        period: None,
        effects: EFFECTS,
        runners: &[(PUBLISH, |e, _, _| publish(&crate::lc(e)))],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: task_kernel::kit::build::<ReconcileSection, S>,
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[(
    "lifecycle.section.publish",
    runtime::pools::EffectClass::Store,
)];

/// The tsd families the section row's publish reads in the store.
pub(crate) fn files(s: &impl task_kernel::Settings) -> Vec<std::path::PathBuf> {
    [tsd::pass::FAMILY, "round-attribution"]
        .map(|family| tsd::family_path(s.run_dir(), family))
        .to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;
    use task_kernel::kit::Act;

    fn cfg(secs: &str) -> Cfg {
        Cfg::from([(CADENCE_KEY.to_string(), secs.to_string())])
    }

    fn published() -> Input<Snapshot> {
        Input::Observed(Snapshot {
            published: true,
            reason: String::new(),
        })
    }

    fn skipped(reason: &str) -> Input<Snapshot> {
        Input::Observed(Snapshot {
            published: false,
            reason: reason.into(),
        })
    }

    fn lost(name: &str) -> Act {
        Act {
            name: name.into(),
            input: String::new(),
            deadline_ms: 0,
            key: String::new(),
            probe: false,
        }
    }

    #[test_id(txl8b78)]
    #[test]
    fn a_tick_changes_nothing_and_asks_for_nothing() {
        let c = Carry::default();
        assert_eq!(
            decide(&cfg("60"), &c, &Input::Fire, 5).unwrap(),
            (c, vec![])
        );
    }

    #[test_id(t1skrub)]
    #[test]
    fn the_first_published_answer_is_recorded_without_a_clock_reading() {
        let (next, acts) = decide(&cfg("60"), &Carry::default(), &published(), 99).unwrap();
        assert_eq!(
            next,
            Carry {
                phase: Phase::Published,
                published_at: None
            }
        );
        assert!(acts.is_empty());
    }

    #[test_id(tpo7huo)]
    #[test]
    fn a_steady_store_changes_nothing_after_the_first_publish() {
        let c = Carry {
            phase: Phase::Published,
            published_at: None,
        };
        for input in [published(), skipped("skipped: 3s old")] {
            assert_eq!(
                decide(&cfg("60"), &c, &input, 1).unwrap(),
                (c.clone(), vec![])
            );
        }
    }

    #[test_id(t1km82a)]
    #[test]
    fn an_answer_that_did_not_publish_leaves_an_idle_carry_idle() {
        let c = Carry::default();
        assert_eq!(
            decide(&cfg("60"), &c, &skipped("floor"), 1).unwrap(),
            (c, vec![])
        );
    }

    #[test_id(tgw444v)]
    #[test]
    fn an_effect_outcome_is_refused_because_the_publish_is_the_ticks_probe() {
        let input = Input::Outcome {
            effect: PUBLISH.into(),
            ok: true,
            body: String::new(),
        };
        let err = decide(&cfg("60"), &Carry::default(), &input, 0).unwrap_err();
        assert!(
            err.contains("in state idle no outcome of lifecycle.section.publish"),
            "{err}"
        );
        let c = Carry {
            phase: Phase::Published,
            published_at: None,
        };
        let err = decide(&cfg("60"), &c, &input, 0).unwrap_err();
        assert!(err.contains("in state published"), "{err}");
    }

    #[test_id(tv0kdsl)]
    #[test]
    fn a_lost_effect_is_decided_as_a_failed_outcome_and_so_refused() {
        let lost = Input::Lost(lost(PUBLISH));
        let err = decide(&cfg("60"), &Carry::default(), &lost, 0).unwrap_err();
        assert!(
            err.contains("no outcome of lifecycle.section.publish is expected"),
            "{err}"
        );
    }

    #[test_id(t4d6fl4)]
    #[test]
    fn the_end_of_a_unit_is_refused() {
        let r = runtime::units::UnitRan {
            handle: runtime::units::UnitHandle::of(NAME, "leg").unwrap(),
            exit: runtime::units::Exit::Code(0),
            duration_ms: 1,
        };
        let err = decide(&cfg("60"), &Carry::default(), &Input::Ran(r), 0).unwrap_err();
        assert!(err.contains("no unit is expected"), "{err}");
    }

    #[test_id(tg4t2yi)]
    #[test]
    fn a_publish_is_due_again_a_republish_period_on() {
        assert_eq!(
            due_on(&cfg("60"), &Carry::default(), &published(), 1_000),
            Some(1_000 + REPUBLISH_MS)
        );
    }

    #[test_id(txt7ny9)]
    #[test]
    fn a_skip_naming_its_age_is_due_when_the_section_is_republish_old() {
        let skip = skipped("unchanged, 300s old");
        let at = due_on(&cfg("60"), &Carry::default(), &skip, 1_000);
        assert_eq!(at, Some(1_000 + REPUBLISH_MS - 300_000));
    }

    #[test_id(tuipfo1)]
    #[test]
    fn a_skip_older_than_the_republish_period_is_due_a_cadence_on() {
        let at = due_on(&cfg("45"), &Carry::default(), &skipped("9999s"), 1_000);
        assert_eq!(at, Some(1_000 + 45_000));
    }

    #[test_id(tke2t0e)]
    #[test]
    fn a_skip_that_names_no_age_arms_no_time() {
        let skip = skipped("below floor");
        assert_eq!(due_on(&cfg("60"), &Carry::default(), &skip, 1), None);
    }

    #[test_id(tiztly1)]
    #[test]
    fn a_cadence_the_config_lacks_defaults_to_a_minute_and_is_never_zero() {
        let at = due_on(&Cfg::new(), &Carry::default(), &skipped("99999s"), 0);
        assert_eq!(at, Some(60_000));
        let at = due_on(&cfg("0"), &Carry::default(), &skipped("99999s"), 0);
        assert_eq!(at, Some(1_000));
    }

    #[test_id(two6oz5)]
    #[test]
    fn nothing_but_an_observe_arms_a_due_time() {
        assert_eq!(due_on(&cfg("60"), &Carry::default(), &Input::Fire, 0), None);
    }
}
