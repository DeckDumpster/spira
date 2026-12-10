//! `trigger.groom`'s row: the decision is the `trigger-groom` decider's, called on the decider
//! contract. Here are the look, which reads the store, the repository map, the halt file and git,
//! and the filing's runner body, which the three triggers share with their own guards.

use crate::Host;
use std::collections::BTreeMap;
use task_kernel::dirs::repo_map_files;
use task_kernel::Settings;

use decider::{Decider, Values};
pub use deciders::trigger_groom::*;
pub use deciders::trigger_groom::Look;
use mimir_trigger::observe as obs;
use runtime::event::*;
use spira_store::lc_call::LcClient;
use task_kernel::decide::{Decides, Wiring};

/// The decider on its own stream, resuming from the last pass its state row carries.
pub fn registration(pinned: &BTreeMap<String, String>) -> Registration {
    let values = Values::of(pinned.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    let config = Decide::configure(&values).unwrap_or_else(|e| panic!("{NAME}: {e}"));
    let wiring = Wiring {
        stream: STREAM,
        wake: TICK,
        state: STATE,
        heard: "trigger.groom.heard",
        source: None,
    };
    Registration::new(NAME, Decides::new(Decide, config, wiring)).with_rows(row_codec::<Decide>(wiring))
}

/// How a trigger's carry is kept as rows on its own stream.
pub fn row_codec<D: Decider>(wiring: Wiring) -> RowCodec {
    RowCodec {
        stream: wiring.stream,
        also: &[],
        tag: wiring.state,
        split: task_kernel::decide::split::<D>,
        join: task_kernel::decide::join::<D>,
    }
}

pub fn boot() -> (&'static str, &'static str, EventKind) {
    ("trigger.groom/boot", STREAM, EventKind::new(TICK, ""))
}

/// A trigger's file guard over a fresh re-count of its open beads: only a readable 0 files.
pub fn guard(recount: &Result<u64, String>) -> Result<(), String> {
    match recount {
        Ok(0) => Ok(()),
        Ok(n) => Err(format!("{n} trigger bead(s) already open — not filing")),
        Err(e) => Err(format!("cannot count open triggers ({e}) — not filing")),
    }
}

/// The files a trigger decides from: the repository map.
pub fn files(s: &impl Settings) -> Vec<std::path::PathBuf> {
    repo_map_files(s)
}

/// The file runner every trigger shares: re-count the open triggers, refuse through `guard`
/// unless none is open, then write the bead and its lifecycle row. Answers the new id.
pub fn run_file_with<E: Host>(
    e: &E,
    s: &EffectSpec,
    guard: fn(&Result<u64, String>) -> Result<(), String>,
) -> Result<String, String> {
    let f: Filing = serde_json::from_str(&s.input).map_err(|e| format!("file input: {e}"))?;
    let lc = LcClient::socket(e.lc_socket());
    guard(&obs::open_trigger_count_on(&lc, &f.dedup))?;
    let b = &f.bead;
    groomer::trigger::file(
        &lc,
        &groomer::trigger::Filing {
            title: &b.title,
            kind: &b.kind,
            priority: b.priority,
            labels: &b.labels,
            body: &b.body,
            persona: b.persona.as_deref(),
            repo: b.repo.as_deref(),
        },
    )
}

/// Whether the world is halted: the one file `world guard` read.
pub fn halted<E: Host>(e: &E) -> bool {
    e.run_dir().join("world.halted").exists()
}

/// The pinned config an observe was handed.
pub fn config_of(s: &EffectSpec) -> Result<BTreeMap<String, String>, String> {
    serde_json::from_str(&s.input).map_err(|e| format!("observe input: {e}"))
}

/// `trigger.groom.observe`: the snapshot the decider decides from.
pub fn run_observe<E: Host>(e: &E, _key: &str, s: &EffectSpec) -> Result<String, String> {
    let Look { config, lastpass } =
        serde_json::from_str(&s.input).map_err(|e| format!("observe input: {e}"))?;
    let lc = LcClient::socket(e.lc_socket());
    let reg = obs::registry(&config)?;
    let labels = obs::lane_labels(&config)?;
    let lane = obs::pinned(&config, "SPIRA_GROOMER_LABEL")?;
    let live_owing = store_view::call_held(&lc, &["list", "--live"])
        .and_then(|r| {
            if r.code == 0 {
                spira_store::lc_state::parse_rows(&r.out)
            } else {
                Err(r.why())
            }
        })
        .map(|rows| {
            rows.iter()
                .filter(|r| matches!(r.state.as_str(), "READY" | "WORKING" | "REWORK"))
                .count() as u64
        });
    let home_repo = reg.home_repo().to_string();
    let snap = Snapshot {
        halted: halted(e),
        open_triggers: obs::open_trigger_count_on(
            &lc,
            &dedup_labels(&config, "SPIRA_GROOMER_LABEL"),
        ),
        lane_admitted: obs::lane_admitted(&reg, lane, &labels),
        lastpass,
        live_owing,
        landings_since_lastpass: obs::landings_since(&reg, &home_repo, lastpass),
        home_repo,
    };
    serde_json::to_string(&snap).map_err(|e| e.to_string())
}

/// `trigger.groom.file`.
pub fn run_file<E: Host>(e: &E, _key: &str, s: &EffectSpec) -> Result<String, String> {
    run_file_with(e, s, guard)
}

// ---- the task's row ----

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::Looks {
            wakes: &["planning/", "lifecycle/"],
            looks: &["readiness/", "locks/lifecycle/"],
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot,
        cadence_ms: |s| crate::cadence(s, CADENCE_KEY),
        files,
        units: |_| vec![],
        forge: &[],
        topics: &[
            task_kernel::topics::LAND_REF_TOPICS,
            spira_pub::topics::WORLD_STATE,
            PASS_TOPIC,
        ],
        period: None,
        effects: EFFECTS,
        runners: &[(OBSERVE, run_observe), (FILE, run_file)],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |s| registration(&task_kernel::shape::pin(s, NAME, KEYS)),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("trigger.groom.file", runtime::pools::EffectClass::Store),
    ("trigger.groom.observe", runtime::pools::EffectClass::Store),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t9yzzv9)]
    #[test]
    fn the_file_guard_passes_only_a_readable_zero() {
        assert_eq!(guard(&Ok(0)), Ok(()));
        assert!(guard(&Ok(2)).unwrap_err().starts_with("2 trigger bead(s)"));
        assert!(guard(&Err("down".into()))
            .unwrap_err()
            .contains("cannot count open triggers (down)"));
    }

    #[test_id(t91ifz6)]
    #[test]
    fn the_pass_topic_the_decider_hears_is_the_one_the_groomer_says_its_pass_on() {
        assert_eq!(PASS_TOPIC, spira_pub::persona::GROOM_TOPIC);
    }

    #[test_id(t9hs78w)]
    #[test]
    fn a_finished_pass_the_persona_says_is_heard_as_the_last_pass_in_the_form_the_scheduler_delivers_it() {
        let payload = serde_json::to_string(&spira_pub::persona::Pass::Finished {
            at: 777,
            session: "s".into(),
        })
        .unwrap();
        let delivery = TopicChanged {
            topic: PASS_TOPIC.into(),
            payload,
        }
        .delivery();
        assert_eq!(heard_pass(0, PASS_TOPIC, &[delivery]), 777);
    }

    #[test_id(tqvxtad)]
    #[test]
    fn a_pass_the_persona_wants_or_calls_nominal_is_not_a_finished_one() {
        for pass in [
            spira_pub::persona::Pass::Wanted {
                at: 900,
                prompt: "p".into(),
            },
            spira_pub::persona::Pass::Nominal { at: 900 },
        ] {
            let delivery = TopicChanged {
                topic: PASS_TOPIC.into(),
                payload: serde_json::to_string(&pass).unwrap(),
            }
            .delivery();
            assert_eq!(heard_pass(5, PASS_TOPIC, &[delivery]), 5, "{pass:?}");
        }
    }
}
