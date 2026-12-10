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
