//! `trigger.warden`'s row: the decision is the `trigger-warden` decider's, called on the decider
//! contract. Here are the look, which reads the store and the halt file, and the filing's runner
//! body with the warden's own guard.

use std::collections::BTreeMap;

use crate::Host;
use decider::{Decider, Values};
pub use deciders::trigger_warden::*;
use runtime::event::*;
use spira_store::lc_call::LcClient;
use task_kernel::decide::{Decides, Wiring};

use super::trigger_groom::{config_of, dedup_labels, guard, halted, run_file_with};

/// The decider on its own stream: it keeps nothing between turns.
pub fn registration(pinned: &BTreeMap<String, String>) -> Registration {
    let values = Values::of(pinned.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    let config = Decide::configure(&values).unwrap_or_else(|e| panic!("{NAME}: {e}"));
    let wiring = Wiring {
        stream: STREAM,
        wake: TICK,
        state: STATE,
        heard: "trigger.warden.heard",
        source: None,
    };
    Registration::new(NAME, Decides::new(Decide, config, wiring))
}

pub fn boot() -> (&'static str, &'static str, EventKind) {
    ("trigger.warden/boot", STREAM, EventKind::new(TICK, ""))
}

/// The file runner's own guard: the open-sweep count it re-reads before writing.
pub fn may_file(recount: &Result<u64, String>) -> Result<(), String> {
    guard(recount).map_err(|e| format!("a sweep is open or unreadable: {e}"))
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
    };
    serde_json::to_string(&snap).map_err(|e| e.to_string())
}

/// `trigger.warden.file`.
pub fn run_file<E: Host>(e: &E, _key: &str, s: &EffectSpec) -> Result<String, String> {
    run_file_with(e, s, may_file)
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
        files: |_| vec![],
        units: |_| vec![],
        forge: &[],
        topics: task_kernel::topics::HEARS_WORLD,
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
    ("trigger.warden.file", runtime::pools::EffectClass::Store),
    ("trigger.warden.observe", runtime::pools::EffectClass::Store),
];

#[cfg(test)]
mod tests {
    use super::*;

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
