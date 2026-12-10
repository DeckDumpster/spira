//! The engine-path tests of the deciders: each decider's `tests/it.rs` is a module here, and
//! builds its row from its own `task.toml` as the scheduler does.

#[macro_use]
extern crate spira_test_id;

use std::collections::BTreeMap;

include!(concat!(env!("OUT_DIR"), "/it_modules.rs"));

/// The registration the scheduler composes for the decider `D` declared by `declaration`, its
/// config keys taking the values `config` gives.
pub fn registration<D: decider::Decider + Default + 'static>(
    declaration: &str,
    config: &[(&str, &str)],
) -> (task_declaration::Declaration, runtime::event::Registration) {
    let declared = task_declaration::parse(declaration).expect("the declaration parses");
    let keys: Vec<&str> = declared.keys.iter().map(String::as_str).collect();
    let config: BTreeMap<String, String> = config
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    let reg = task_kernel::decide::registration::<D>(
        &declared.name,
        &keys,
        &declared
            .effects
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        &config,
    );
    let signal: Vec<&'static str> = declared
        .signal
        .iter()
        .map(|s| &*Box::leak(s.clone().into_boxed_str()))
        .collect();
    let reg = reg.with_signal_effects(&signal);
    (declared, reg)
}

/// The prefixes the store recorded `declared`'s task reading, and those of them that start with
/// no prefix its declaration names as a wake or a read, by the wake audit's own rule.
pub fn reads_and_undeclared(
    store: &testkit::lc_store::LcStore,
    declared: &task_declaration::Declaration,
) -> (Vec<String>, Vec<String>) {
    let mut read: BTreeMap<String, Vec<String>> =
        serde_json::from_str(&store.ok(&["task-reads"])).expect("task-reads is json");
    read.retain(|task, _| *task == declared.name);
    let named: Vec<&'static str> = declared
        .wakes
        .iter()
        .chain(&declared.reads)
        .map(|p| &*Box::leak(p.clone().into_boxed_str()))
        .collect();
    let undeclared =
        runtime_watchers::checks::wake_audit::undeclared(&read, |_| Some(named.clone()))
            .into_iter()
            .map(|u| u.prefix)
            .collect();
    (read.remove(&declared.name).unwrap_or_default(), undeclared)
}
