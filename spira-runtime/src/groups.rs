//! The task groups the service composes. The rows themselves are declared by the groups; what the
//! host does with them is `runtime_host::Composition`.

use std::sync::OnceLock;

use runtime::units;
use runtime_host::Composition;
use runtime_host::facts::STORE_CALL;
use task_kernel::answers::WATCH_PUBLISH;

use crate::{Effects, Settings};

/// One row of the service's task table.
pub type Task = task_kernel::Task<Settings, Effects>;

include!(concat!(env!("OUT_DIR"), "/declared.rs"));

/// Effects more than one task emits: the watch publish, and the unit manager's verbs
/// (`runtime::units::EFFECTS`), each run on `Effects::units`.
static SHARED: &[(&str, crate::effects::Runner)] = &[
    (WATCH_PUBLISH, |e, _, s| e.watch_publish(&s.input)),
    (STORE_CALL, |e, _, s| {
        runtime_host::facts::store_call(&e.world.lc_socket, runtime_host::facts::FETCH_BOUND, &s.input)
    }),
    (units::UNIT_START, |e, _, s| e.unit(s)),
    (units::UNIT_STOP, |e, _, s| e.unit(s)),
    (units::UNIT_RESTART, |e, _, s| e.unit(s)),
    (units::UNIT_FACTS, |e, _, s| e.unit(s)),
    (units::UNIT_START_INSTALLED, |e, _, s| e.unit(s)),
];

/// Effects that run through a halt whichever task asks for them: a watch topic is how a stopped
/// world still reaches the Concierge.
const SIGNAL_EFFECTS: &[&str] = &[WATCH_PUBLISH];

/// The class of the effects no single group owns.
const SHARED_CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("heartbeat.ping", runtime::pools::EffectClass::Host),
    (WATCH_PUBLISH, runtime::pools::EffectClass::Host),
    (STORE_CALL, runtime::pools::EffectClass::Store),
    (units::UNIT_FACTS, runtime::pools::EffectClass::Unit),
    (
        units::UNIT_START_INSTALLED,
        runtime::pools::EffectClass::Unit,
    ),
    (units::UNIT_RESTART, runtime::pools::EffectClass::Unit),
    (units::UNIT_START, runtime::pools::EffectClass::Unit),
    (units::UNIT_STOP, runtime::pools::EffectClass::Unit),
];

/// The groups and what the host cannot read from their rows.
pub static COMPOSITION: Composition<Settings, Effects> = Composition {
    groups: GROUPS,
    shared: SHARED,
    signal_effects: SIGNAL_EFFECTS,
    classes: GROUP_CLASSES,
    shared_classes: SHARED_CLASSES,
    declared: DECLARED,
    extra_forge_kinds: |s| runtime_watchers::row_host::forge_kinds(&s.reconciler_rows),
    unit_ran: task_kernel::unit_ran::NAME,
    repin_hold: tasks_batcher::repin_hold,
    routes: OnceLock::new(),
};

/// Every row of every composed group.
pub fn all() -> impl Iterator<Item = &'static Task> {
    COMPOSITION.all()
}

/// The rows whose declaration names a module of crate `krate`.
pub fn rows_of(krate: &'static str) -> impl Iterator<Item = &'static Task> {
    all().filter(move |t| ROW_CRATES.iter().any(|(n, c)| *n == t.name && *c == krate))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tgwmzml)]
    #[test]
    fn a_task_that_names_its_own_module_has_its_row_under_its_crate_and_a_class_for_each_effect() {
        assert!(!ROW_CRATES.is_empty());
        let classed = |effect: &str| {
            GROUP_CLASSES
                .iter()
                .flat_map(|c| c.iter())
                .chain(SHARED_CLASSES)
                .any(|(e, _)| *e == effect)
        };
        for (name, krate) in ROW_CRATES {
            let row = rows_of(krate)
                .find(|t| t.name == *name)
                .unwrap_or_else(|| panic!("{name} has no row under {krate}"));
            for effect in row.effects {
                assert!(classed(effect), "{name}: {effect} has no class");
            }
        }
        assert_eq!(rows_of("no_such_crate").count(), 0);
    }

    #[test_id(t4dfol6)]
    #[test]
    fn a_store_call_has_a_runner_and_the_store_class_and_the_store_rows_declare_it() {
        assert!(SHARED.iter().any(|(e, _)| *e == STORE_CALL));
        assert!(SHARED_CLASSES.contains(&(STORE_CALL, runtime::pools::EffectClass::Store)));
        for name in ["junk-row", "hold-lift", "epic-edges"] {
            let row = all().find(|t| t.name == name).unwrap_or_else(|| panic!("no row {name}"));
            assert!(row.effects.contains(&STORE_CALL), "{name}");
        }
    }
}
