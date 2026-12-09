//! The task groups the service composes, and what the host derives from the rows they declare:
//! the registrations, wakes and unions the boot, the sources and the store's projection read.
//! The rows themselves are declared by the groups.

use runtime::units;

use task_kernel::answers::WATCH_PUBLISH;
use task_kernel::topics::topics_for;

use crate::{Effects, Runner, Settings};

/// One row of the service's task table.
pub type Task = task_kernel::Task<Settings, Effects>;

/// Every group's rows, in boot order.
pub static GROUPS: &[&[Task]] = &[
    runtime_watchers::RuntimeWatchers::<Settings, Effects>::TASKS,
    tasks_sentinel::Sentinel::<Settings, Effects>::TASKS,
    tasks_batcher::Batchers::<Settings, Effects>::TASKS,
    tasks_landing::Landing::<Settings, Effects>::TASKS,
    tasks_sweeps::Sweeps::<Settings, Effects>::TASKS,
    tasks_reconcile::Reconcile::<Settings, Effects>::TASKS,
    tasks_watch::Watchers::<Settings, Effects>::TASKS,
    tasks_alert::Alerts::<Settings, Effects>::TASKS,
    tasks_intake::Intake::<Settings, Effects>::TASKS,
    tasks_cockpit::Cockpit::<Settings, Effects>::TASKS,
];

/// Every row of every composed group.
pub fn all() -> impl Iterator<Item = &'static Task> {
    GROUPS.iter().flat_map(|g| g.iter())
}

/// The run-directory entries whose change is said on a topic: a row that watches the directory
/// is not woken by them.
pub fn published_files(s: &Settings) -> Vec<std::path::PathBuf> {
    tasks_cockpit::published_files(s)
}

/// The prefixes every `Only` row declares, each once: what the store's projection must keep current.
pub fn watched_prefixes() -> Vec<&'static str> {
    let mut all: Vec<&'static str> = all()
        .flat_map(|t| t.reads.prefixes().iter().copied())
        .collect();
    all.sort_unstable();
    all.dedup();
    all
}

/// Every file and directory any row declares under `s`, each once: what the files source must watch.
pub fn watched_files(s: &Settings) -> Vec<std::path::PathBuf> {
    let mut all: Vec<std::path::PathBuf> = all().flat_map(|t| (t.files)(s)).collect();
    all.sort_unstable();
    all.dedup();
    all
}

/// Every forge kind any row declares: what the forge source admits.
pub fn forge_kinds(s: &Settings) -> std::collections::BTreeSet<runtime::ForgeKind> {
    all()
        .flat_map(|t| t.forge.iter().copied())
        .chain(crate::row_host::forge_kinds(s))
        .collect()
}

/// Every topic filter any row declares, each once: what the `topic.changed` source subscribes to.
pub fn declared_topics(s: &Settings) -> Vec<String> {
    let mut all: Vec<String> = all().flat_map(|t| topics_for(t, s)).collect();
    all.sort_unstable();
    all.dedup();
    all
}

/// Effects more than one task emits: the watch publish, and the unit manager's verbs
/// (`runtime::units::EFFECTS`), each run on `Effects::units`.
pub static SHARED: &[(&str, Runner)] = &[
    (WATCH_PUBLISH, |e, _, s| e.watch_publish(&s.input)),
    (units::UNIT_START, |e, _, s| e.unit(s)),
    (units::UNIT_STOP, |e, _, s| e.unit(s)),
    (units::UNIT_RESTART, |e, _, s| e.unit(s)),
    (units::UNIT_FACTS, |e, _, s| e.unit(s)),
    (units::UNIT_START_INSTALLED, |e, _, s| e.unit(s)),
];

/// Effects that run through a halt whichever task asks for them: a watch topic is how a stopped
/// world still reaches the Concierge.
pub const SIGNAL_EFFECTS: &[&str] = &[WATCH_PUBLISH];

/// Every runner by effect name. A name owned twice keeps the first; `owners` shows the clash.
pub fn routes() -> std::collections::BTreeMap<&'static str, Runner> {
    let mut out = std::collections::BTreeMap::new();
    for (name, r) in all().flat_map(|t| t.runners.iter()).chain(SHARED) {
        out.entry(*name).or_insert(*r);
    }
    out
}
