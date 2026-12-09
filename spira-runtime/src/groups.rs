//! The task groups the service composes. The rows themselves are declared by the groups; what the
//! host does with them is `runtime_host::Composition`.

use std::sync::OnceLock;

use runtime::units;
use runtime_host::Composition;
use task_kernel::answers::WATCH_PUBLISH;

use crate::{Effects, Settings};

/// One row of the service's task table.
pub type Task = task_kernel::Task<Settings, Effects>;

include!(concat!(env!("OUT_DIR"), "/declared.rs"));

/// Effects more than one task emits: the watch publish, and the unit manager's verbs
/// (`runtime::units::EFFECTS`), each run on `Effects::units`.
static SHARED: &[(&str, crate::effects::Runner)] = &[
    (WATCH_PUBLISH, |e, _, s| e.watch_publish(&s.input)),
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
    published_files: |s| tasks_cockpit::published_files(s),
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
