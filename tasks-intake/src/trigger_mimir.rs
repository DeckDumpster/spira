//! `trigger.mimir`'s row: the decision is the `trigger-mimir` decider's, called on the decider
//! contract. Here are the look, which reads the store, the halt file, the watermark, git over every
//! registered repository and the strand detector, and the filing's runner body.

use std::collections::BTreeMap;

use crate::Host;
use decider::{Decider, Values};
pub use deciders::trigger_mimir::*;
use mimir_trigger::observe as obs;
use runtime::event::*;
use spira_store::lc_call::LcClient;
use task_kernel::decide::{Decides, Wiring};

use super::trigger_groom::{
    dedup_labels, files, guard, halted, row_codec, run_file_with, Look,
};

/// The decider on its own stream, resuming from what its state row carries.
pub fn registration(pinned: &BTreeMap<String, String>) -> Registration {
    let values = Values::of(pinned.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    let config = Decide::configure(&values).unwrap_or_else(|e| panic!("{NAME}: {e}"));
    let wiring = Wiring {
        stream: STREAM,
        wake: TICK,
        state: STATE,
        heard: "trigger.mimir.heard",
        source: None,
    };
    Registration::new(NAME, Decides::new(Decide, config, wiring))
        .with_rows(row_codec::<Decide>(wiring))
}

pub fn boot() -> (&'static str, &'static str, EventKind) {
    ("trigger.mimir/boot", STREAM, EventKind::new(TICK, ""))
}

/// The file runner's own guard: the open-trigger count it re-reads before writing.
pub fn may_file(recount: &Result<u64, String>) -> Result<(), String> {
    guard(recount)
}

/// `trigger.mimir.observe`: the snapshot the decider decides from.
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

/// The files a pass is decided from: the watermark and the repository map.
pub fn watched(s: &impl task_kernel::Settings) -> Vec<std::path::PathBuf> {
    let mut watched = vec![s.run_dir().join("mimir.watermark")];
    watched.extend(files(s));
    watched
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
        boot,
        cadence_ms: |s| crate::cadence(s, CADENCE_KEY),
        files: watched,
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
    ("trigger.mimir.file", runtime::pools::EffectClass::Store),
    ("trigger.mimir.observe", runtime::pools::EffectClass::Store),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tosr7v5)]
    #[test]
    fn the_file_guard_passes_only_a_readable_zero() {
        assert_eq!(may_file(&Ok(0)), Ok(()));
        assert!(may_file(&Ok(1)).is_err());
        assert!(may_file(&Err("down".into())).is_err());
    }

    #[test_id(t7pjo96)]
    #[test]
    fn the_pass_topic_the_decider_hears_is_the_one_mimir_says_its_pass_on() {
        assert_eq!(PASS_TOPIC, spira_pub::persona::MIMIR_TOPIC);
    }
}
