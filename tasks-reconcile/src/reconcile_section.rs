//! `lifecycle.section`'s row: its decision is the `lifecycle.section` decider's, called on the
//! decider contract; here is the runner that asks the store to publish the section.

use std::collections::BTreeMap;

use decider::{Decider, Values};
pub use deciders::lifecycle_section::*;
use runtime::event::*;
use task_kernel::decide::{Decides, Wiring};

/// The decider on its own stream, resuming the carry its earlier handler journaled.
pub fn registration(pinned: &BTreeMap<String, String>) -> Registration {
    let values = Values::of(pinned.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    let config = Decide::configure(&values).unwrap_or_else(|e| panic!("{NAME}: {e}"));
    let wiring = Wiring {
        stream: STREAM,
        wake: TICK,
        state: STATE,
        heard: "lifecycle.section.heard",
        source: None,
    };
    Registration::new(NAME, Decides::new(Decide, config, wiring))
        .with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
}

pub fn boot() -> (&'static str, &'static str, EventKind) {
    ("lifecycle.section/boot", STREAM, EventKind::new(TICK, ""))
}

/// The runner of [`PUBLISH`]: the store verb `publish-section lifecycle` over the socket; its
/// answer is the snapshot.
pub fn publish(lc: &spira_store::lc_call::LcClient) -> Result<String, String> {
    lc.answer(&["publish-section", "lifecycle"])
        .map_err(String::from)
}

const ROW_PARTS: &[runtime::rows::Part] = &[
    runtime::rows::Part::Field("phase"),
    runtime::rows::Part::Field("published_at"),
];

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
        boot,
        cadence_ms: |s| task_kernel::decide::min_gap_ms::<Decide>(NAME, KEYS, s.task_config()),
        files,
        units: |_| vec![],
        forge: &[],
        topics: task_kernel::topics::HEARS_WORLD,
        period: None,
        effects: EFFECTS,
        runners: &[(PUBLISH, |e, _, _| publish(&crate::lc(e)))],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |s| registration(&task_kernel::shape::pin(s, NAME, KEYS)),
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
