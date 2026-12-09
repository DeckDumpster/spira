//! # roundvm.section
//!
//! Publishes the `VmPool/pool` section from inside the scheduler, in process: the `cert-pass`
//! rows, the pool state file and the store over the scheduler's own `LcClient`, through the
//! `round_vm::section` library. It starts no program.
//!
//! Its files and the deadlines it arms wake it, at least [`CADENCE_MS`] apart. A tick measures
//! the reading (the observe probe, memory only) and publishes it. A reading that differs from
//! the last one published is a journaled effect; an unchanged one is published memory-only, so
//! the store hears the pool is still observed and commits nothing. The share and slot judgement
//! is `round_vm::section::measure`'s.

use runtime::event::{
    Command, Ctx, Event, EventKind, EventKindTag, Handler, Projection, Registration,
};
use serde::{Deserialize, Serialize};

use round_vm::section::Reading;
use task_kernel::kit::{self, Act, Cadence, Cfg, Decision, Input, Spec, Stub};

pub const NAME: &str = "roundvm.section";
pub const STREAM: &str = "task.roundvm.section";
pub const TICK: EventKindTag = "roundvm.section.tick";
pub const STATE: EventKindTag = "roundvm.section.state";

pub const OBSERVE: &str = "roundvm.section.observe";
pub const PUBLISH: &str = "roundvm.section.publish";
pub const EFFECTS: &[&str] = &[OBSERVE, PUBLISH];
pub const KEYS: &[&str] = &[];

/// The shortest time between two of its ticks.
pub const CADENCE_MS: u64 = 300_000;
/// A publish is republished this long before the section's `max_age` lapses for its readers.
pub const REFRESH_MS: u64 = round_vm::section::MAX_AGE_SECS * 1000 - CADENCE_MS;

pub const SPEC: Spec = Spec {
    name: NAME,
    stream: STREAM,
    tick: TICK,
    state: STATE,
    probe: OBSERVE,
    probe_deadline_ms: 10_000,
    cadence_key: "",
    calendar: false,
    effects: EFFECTS,
    keys: KEYS,
    probe_input_key: None,
    jitter_key: None,
};

pub type Snapshot = Reading;

/// The reading last published.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub published: Option<Reading>,
}

pub struct RoundvmSection {
    pub cadence: Cadence,
    pub cfg: Cfg,
}

impl RoundvmSection {
    pub fn new() -> Self {
        RoundvmSection {
            cadence: Cadence::Every(CADENCE_MS),
            cfg: Cfg::new(),
        }
    }
}

impl Default for RoundvmSection {
    fn default() -> Self {
        Self::new()
    }
}

/// Publishes every reading: memory-only when it is the one last published. The carry moves only
/// on a publish that succeeded, so a refused write (a section that moved under `--expect-rev`)
/// is asked again on the next tick.
pub fn decide(cfg: &Cfg, carry: &Carry, input: &Input<Snapshot>, now_ms: u64) -> Decision<Carry> {
    match input {
        Input::Fire => Ok((carry.clone(), vec![])),
        Input::Observed(reading) => {
            let probe = carry.published.as_ref() == Some(reading);
            Ok((
                carry.clone(),
                vec![Act {
                    name: PUBLISH.into(),
                    key: "VmPool/pool".into(),
                    input: String::new(),
                    deadline_ms: 30_000,
                    probe,
                }],
            ))
        }
        Input::Outcome { effect, ok, body } if effect == PUBLISH => {
            if !*ok {
                return Ok((carry.clone(), vec![]));
            }
            let reading: Reading = serde_json::from_str(body)
                .map_err(|e| format!("{NAME}: the publish answered {body:?}: {e}"))?;
            Ok((
                Carry {
                    published: Some(reading),
                },
                vec![],
            ))
        }
        Input::Outcome { effect, .. } => {
            Err(format!("{NAME}: an outcome of {effect} is not expected"))
        }
        Input::Lost(lost) => lost.as_failure(decide, cfg, carry, now_ms),
        Input::Ran(r) => Err(format!("{NAME}: no unit is expected, got {:?}", r.handle)),
    }
}

/// The runner of [`OBSERVE`]: the hour's reading, as JSON.
pub fn observe(now_secs: u64) -> Result<String, String> {
    let reading = round_vm::section::read(&round_vm::config::Config::load()?, now_secs)?;
    serde_json::to_string(&reading).map_err(|e| e.to_string())
}

/// The runner of [`PUBLISH`]: `round_vm::section::publish` over the scheduler's store client;
/// answers with the reading it published.
pub fn publish(lc: spira_store::lc_call::LcClient, now_secs: u64) -> Result<String, String> {
    let reading = round_vm::section::publish(
        &round_vm::config::Config::load()?,
        &round_vm::section::SpiraLc(lc),
        now_secs,
    )?;
    serde_json::to_string(&reading).map_err(|e| e.to_string())
}

const ROW_PARTS: &[runtime::rows::Part] = &[runtime::rows::Part::Field("published")];

impl Stub for RoundvmSection {
    type Snapshot = Snapshot;
    type Carry = Carry;
    const SPEC: Spec = SPEC;
    const ROWS: &'static [runtime::rows::Part] = ROW_PARTS;
    const QUIET: &'static [&'static str] = &[PUBLISH];

    fn from_cfg(_: &dyn Fn(&str) -> Result<String, String>) -> Result<Self, String> {
        Ok(Self::new())
    }

    fn cadence(&self) -> &Cadence {
        &self.cadence
    }

    fn cfg(&self) -> &Cfg {
        &self.cfg
    }

    fn decide(cfg: &Cfg, carry: &Carry, input: &Input<Snapshot>, now_ms: u64) -> Decision<Carry> {
        decide(cfg, carry, input, now_ms)
    }

    fn catch_up(_: &Carry, _: u64, _: &Cadence) -> Option<String> {
        None
    }

    fn due_after(_: &Cfg, _: &Carry, reading: &Reading, now_ms: u64) -> Option<u64> {
        reading.oldest_leaves_in.map(|secs| now_ms + secs * 1000)
    }

    fn due_after_outcome(_: &Cfg, _: &Carry, effect: &str, ok: bool, now_ms: u64) -> Option<u64> {
        (effect == PUBLISH && ok).then_some(now_ms + REFRESH_MS)
    }
}

/// The tsd `cert-pass` family file and the pool's state file the observe reads.
pub fn files<S>(_: &S) -> Vec<std::path::PathBuf> {
    let Ok(cfg) = round_vm::config::Config::load() else {
        return vec![];
    };
    vec![
        tsd::family_path(&cfg.run_dir, tsd::pass::FAMILY),
        round_vm::cli::pool_for(&cfg).state_file(),
    ]
}

impl RoundvmSection {
    pub fn boot() -> (&'static str, &'static str, EventKind) {
        (NAME, STREAM, EventKind::new(TICK, kit::BOOT))
    }

    pub fn registration(self) -> Registration {
        <Self as Stub>::registration(self)
    }
}

impl Handler for RoundvmSection {
    fn interests(&self) -> &[EventKindTag] {
        static INTERESTS: [EventKindTag; 5] = kit::interests(TICK);
        &INTERESTS
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        kit::handle(self, ctx, view, ev)
    }
}

// ---- the task's row ----

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::Looks {
            wakes: &[],
            looks: &["telemetry/sections/"],
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot: RoundvmSection::boot,
        cadence_ms: |_| CADENCE_MS,
        files,
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: None,
        effects: EFFECTS,
        runners: &[
            (OBSERVE, |_, _, _| observe(crate::mail_tidy::wall_secs())),
            (PUBLISH, |e, _, _| {
                publish(crate::lc(e), crate::mail_tidy::wall_secs())
            }),
        ],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |_| RoundvmSection::new().registration(),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("roundvm.section.observe", runtime::pools::EffectClass::Host),
    (
        "roundvm.section.publish",
        runtime::pools::EffectClass::Store,
    ),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn reading(passes: u64, leaves: Option<u64>) -> Reading {
        Reading {
            passes,
            infra_incomplete_share: 0.0,
            over_cap_share: 0.0,
            slots_in_use: vec![],
            oldest_leaves_in: leaves,
        }
    }

    fn decide_in(carry: &Carry, input: Input<Reading>) -> Decision<Carry> {
        decide(&Cfg::new(), carry, &input, 0)
    }

    fn published(r: Reading) -> Carry {
        Carry { published: Some(r) }
    }

    #[test_id(tsr4avj)]
    #[test]
    fn a_reading_unlike_the_published_one_is_published_as_a_journaled_effect() {
        let carry = published(reading(1, None));
        let (c, acts) = decide_in(&carry, Input::Observed(reading(2, None))).unwrap();
        assert_eq!(c, carry);
        assert_eq!(acts.len(), 1);
        let a = &acts[0];
        assert_eq!(
            (a.name.as_str(), a.key.as_str(), a.deadline_ms),
            (PUBLISH, "VmPool/pool", 30_000)
        );
        assert!(!a.probe);
    }

    #[test_id(twsi2e4)]
    #[test]
    fn a_reading_equal_to_the_published_one_is_published_in_memory_only() {
        let carry = published(reading(1, Some(5)));
        let (_, acts) = decide_in(&carry, Input::Observed(reading(1, Some(5)))).unwrap();
        assert_eq!(acts.len(), 1);
        assert!(acts[0].probe);
    }

    #[test_id(tkog79y)]
    #[test]
    fn the_first_reading_after_a_start_is_a_journaled_publish() {
        let (_, acts) = decide_in(&Carry::default(), Input::Observed(reading(0, None))).unwrap();
        assert!(!acts[0].probe);
    }

    #[test_id(tpc668y)]
    #[test]
    fn a_publish_that_succeeded_carries_the_reading_it_answered() {
        let body = serde_json::to_string(&reading(3, Some(9))).unwrap();
        let input = Input::Outcome {
            effect: PUBLISH.into(),
            ok: true,
            body,
        };
        let (c, acts) = decide_in(&Carry::default(), input).unwrap();
        assert_eq!(c.published, Some(reading(3, Some(9))));
        assert!(acts.is_empty());
    }

    #[test_id(tzqb5pc)]
    #[test]
    fn a_publish_that_failed_leaves_the_carry_so_the_next_tick_asks_again() {
        let carry = published(reading(1, None));
        let input = Input::Outcome {
            effect: PUBLISH.into(),
            ok: false,
            body: "refused".into(),
        };
        assert_eq!(decide_in(&carry, input).unwrap(), (carry, vec![]));
    }

    #[test_id(tpdgvf3)]
    #[test]
    fn a_publish_answer_that_is_not_a_reading_is_refused() {
        let input = Input::Outcome {
            effect: PUBLISH.into(),
            ok: true,
            body: "not json".into(),
        };
        assert!(decide_in(&Carry::default(), input)
            .unwrap_err()
            .contains("answered"));
    }

    #[test_id(tnh1f7j)]
    #[test]
    fn an_outcome_of_another_effect_or_a_unit_is_refused() {
        let input = Input::Outcome {
            effect: OBSERVE.into(),
            ok: true,
            body: String::new(),
        };
        assert!(decide_in(&Carry::default(), input)
            .unwrap_err()
            .contains("not expected"));
    }

    #[test_id(tbz5ipz)]
    #[test]
    fn a_publish_lost_at_restart_changes_nothing() {
        let lost = Act {
            name: PUBLISH.into(),
            input: String::new(),
            deadline_ms: 1,
            key: "VmPool/pool".into(),
            probe: false,
        };
        let carry = published(reading(1, None));
        assert_eq!(
            decide_in(&carry, Input::Lost(lost)).unwrap(),
            (carry, vec![])
        );
    }

    #[test_id(tu4lzcx)]
    #[test]
    fn the_next_tick_is_asked_for_when_the_oldest_pass_leaves_the_hour() {
        let at = |leaves| {
            <RoundvmSection as Stub>::due_after(
                &Cfg::new(),
                &Carry::default(),
                &reading(1, leaves),
                10_000,
            )
        };
        assert_eq!(at(Some(60)), Some(70_000));
        assert_eq!(at(None), None);
    }

    #[test_id(tpfgpa7)]
    #[test]
    fn a_publish_that_succeeded_is_refreshed_before_the_section_lapses_and_a_failed_one_is_not() {
        let after = |effect, ok| {
            <RoundvmSection as Stub>::due_after_outcome(
                &Cfg::new(),
                &Carry::default(),
                effect,
                ok,
                1_000,
            )
        };
        assert_eq!(after(PUBLISH, true), Some(1_000 + REFRESH_MS));
        assert_eq!(after(PUBLISH, false), None);
        assert_eq!(after(OBSERVE, true), None);
    }
}
