//! Family D, the watcher and alarm tasks: `broker.exec` and the `watch.mend`, `watch.perf`,
//! `watch.refusals`, `watch.runtime`, `watch.skew`, `watch.sop_lint` and `watch.tower` watchers.
//! Each module is one task on [`pattern`]; a host lists the rows through [`Watchers::TASKS`],
//! naming its own settings and effects.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

use std::marker::PhantomData;
use std::path::{Path, PathBuf};

use task_kernel::dirs::repo_map_files;
use task_kernel::topics::{ALL_REF_TOPICS, HEARS_STOPS, HEARS_WORLD};
use task_kernel::{Duty, Period, Reads, Settings, Task};

pub mod broker_exec;
pub use task_kernel::pattern;
pub mod watch_mend;
pub mod watch_perf;
pub mod watch_refusals;
pub mod watch_runtime;
pub mod watch_skew;
pub mod watch_sop_lint;
pub mod watch_tower;

/// What the watchers ask of the host's effects.
pub trait Host: 'static {
    fn run_dir(&self) -> &Path;
    /// The store's socket.
    fn lc_socket(&self) -> &Path;
    fn metrics_endpoint(&self) -> Option<&str>;
    /// A publisher to the broker, named `name`.
    fn publisher(&self, name: &str) -> Result<spira_pub::Publisher, spira_pub::PubError>;
    /// Says a stop a task lifted on its `stop/` topic.
    fn say_stop(&self, stop: (String, Option<serde_json::Value>));
    /// Notes that a watch row's observe was asked with `input`.
    fn watch_track(&self, input: &str);
    /// Runs `act` once per request `key`: a restart re-issues an effect that has no outcome.
    fn once(
        &self,
        key: &str,
        act: impl FnOnce() -> Result<String, String>,
    ) -> Result<String, String>;
    /// Runs the work request `id` to its bound: its exit code and what it printed.
    fn exec_program(&self, id: &str, bound_ms: u64) -> (i32, String);
}

/// What the watchers read of the host's settings beyond the kernel's.
pub trait WatchSettings: Settings {
    fn cockpit_view_dir(&self) -> &Path;
}

/// The class each of this group's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = {
    use runtime::pools::EffectClass::*;
    &[
        ("broker.exec.observe", Store),
        ("broker.exec.run", Broker),
        ("watch.mend.lift_stop", Host),
        ("watch.mend.log_append", Host),
        ("watch.mend.observe", Store),
        ("watch.perf.log", Host),
        ("watch.perf.metrics", Host),
        ("watch.perf.observe", Store),
        ("watch.perf.slow_sample", Host),
        ("watch.refusals.file", Store),
        ("watch.refusals.observe", Store),
        ("watch.runtime.file_bump", Store),
        ("watch.runtime.log", Host),
        ("watch.runtime.metrics", Host),
        ("watch.runtime.observe", Host),
        ("watch.skew.escalate", Store),
        ("watch.skew.log", Host),
        ("watch.skew.observe", Git),
        ("watch.skew.refresh", Git),
        ("watch.sop_lint.close_incident", Store),
        ("watch.sop_lint.file_incident", Store),
        ("watch.sop_lint.observe", Store),
        ("watch.tower.alarm", Store),
        ("watch.tower.clear", Store),
        ("watch.tower.drain_check", Store),
        ("watch.tower.log", Host),
        ("watch.tower.observe", Host),
        ("watch.tower.prompt", Host),
    ]
};

/// The watchers' rows for a host whose settings are `S` and whose effects are `E`.
pub struct Watchers<S, E>(PhantomData<(S, E)>);

impl<S: WatchSettings + 'static, E: Host> Watchers<S, E> {
    pub const TASKS: &'static [Task<S, E>] = &[
        Task {
            name: broker_exec::NAME,
            reads: Reads::Only(&["work-requests/", "work-request-index/"]),
            plane: runtime::Plane::Work,
            signal: &[],
            boot: broker_exec::BrokerExec::boot,
            cadence_ms: |_| broker_exec::CADENCE_MS,
            files: |_| vec![],
            units: |_| vec![],
            forge: &[],
            topics: &[],
            period: None,
            effects: broker_exec::EFFECTS,
            runners: &[
                (broker_exec::OBSERVE, broker_exec::observe),
                (broker_exec::RUN, broker_exec::run),
            ],
            keys: &[broker_exec::KEYS],
            wake: task_kernel::wake::keep,
            build: |_| broker_exec::BrokerExec.registration(),
        },
        Task {
            name: watch_skew::NAME,
            reads: Reads::None,
            plane: runtime::Plane::Work,
            signal: &[],
            boot: watch_skew::WatchSkew::boot,
            cadence_ms: |_| watch_skew::CADENCE_MS,
            files: skew_files::<S>,
            units: |_| vec![],
            forge: &[],
            topics: &[ALL_REF_TOPICS],
            period: None,
            effects: watch_skew::EFFECTS,
            runners: &[
                (watch_skew::OBSERVE, watch_skew::observe),
                (watch_skew::ESCALATE, watch_skew::escalate),
                (watch_skew::LOG, watch_skew::log),
                (watch_skew::REFRESH, watch_skew::refresh),
            ],
            keys: &[watch_skew::KEYS],
            wake: task_kernel::wake::keep,
            build: |_| watch_skew::WatchSkew::pinned().registration(),
        },
        Task {
            name: watch_perf::NAME,
            reads: Reads::Undeclarable(
                "its probes time a builder's CLI start, so the fork is the measurement",
            ),
            plane: runtime::Plane::Work,
            signal: &[],
            boot: watch_perf::WatchPerf::boot,
            cadence_ms: |_| watch_perf::CADENCE_MS,
            files: |_| vec![],
            units: |_| vec![],
            forge: &[],
            topics: &[],
            period: Some(Period::new(
                Duty::Probe,
                "its probes time a builder CLI start",
                |_| watch_perf::CADENCE_MS,
            )),
            effects: watch_perf::EFFECTS,
            runners: &[
                (watch_perf::OBSERVE, watch_perf::observe),
                (watch_perf::LOG, watch_perf::log),
                (watch_perf::SLOW_SAMPLE, watch_perf::slow_sample),
                (watch_perf::METRICS, watch_perf::metrics),
            ],
            keys: &[watch_perf::KEYS],
            wake: task_kernel::wake::keep,
            build: |_| watch_perf::WatchPerf::pinned().registration(),
        },
        Task {
            name: watch_sop_lint::NAME,
            reads: Reads::Looks {
                wakes: &[],
                looks: &[
                    "lifecycle/",
                    "locks/lifecycle/",
                    "planning/",
                    "readiness/",
                    "incidents/",
                ],
            },
            plane: runtime::Plane::Work,
            signal: &[],
            boot: watch_sop_lint::WatchSopLint::boot,
            cadence_ms: |_| watch_sop_lint::CADENCE_MS,
            files: |_| vec![],
            units: |_| vec![],
            forge: &[],
            topics: HEARS_WORLD,
            period: None,
            effects: watch_sop_lint::EFFECTS,
            runners: &[
                (watch_sop_lint::OBSERVE, watch_sop_lint::observe),
                (watch_sop_lint::FILE_INCIDENT, watch_sop_lint::file_incident),
                (
                    watch_sop_lint::CLOSE_INCIDENT,
                    watch_sop_lint::close_incident,
                ),
            ],
            keys: &[watch_sop_lint::KEYS],
            wake: task_kernel::wake::keep,
            build: |_| watch_sop_lint::WatchSopLint::pinned().registration(),
        },
        Task {
            name: watch_mend::NAME,
            reads: Reads::Only(&["mendings/", "mends/", "history/"]),
            plane: runtime::Plane::Work,
            signal: &[],
            boot: watch_mend::WatchMend::boot,
            cadence_ms: |_| watch_mend::CADENCE_MS,
            files: |_| vec![],
            units: |_| vec![],
            forge: &[],
            topics: HEARS_STOPS,
            period: None,
            effects: watch_mend::EFFECTS,
            runners: &[
                (watch_mend::OBSERVE, |_, _, _| watch_mend::run_observe()),
                (watch_mend::LOG_APPEND, |_, _, s| {
                    watch_mend::log_append(&watch_mend::Config::pinned()?, &s.input)
                }),
                (watch_mend::LIFT_STOP, |e, _, s| {
                    watch_mend::lift_stop(
                        &watch_mend::Config::pinned()?,
                        &|stop| e.say_stop(stop),
                        &s.input,
                    )
                }),
            ],
            keys: &[watch_mend::KEYS],
            wake: task_kernel::wake::keep,
            build: |_| watch_mend::WatchMend::pinned().registration(),
        },
        Task {
            name: watch_refusals::NAME,
            reads: Reads::Looks {
                wakes: &["refusals/"],
                looks: &[
                    "lifecycle/",
                    "locks/lifecycle/",
                    "planning/",
                    "readiness/",
                    "incidents/",
                ],
            },
            plane: runtime::Plane::Work,
            signal: &[],
            boot: watch_refusals::WatchRefusals::boot,
            cadence_ms: |_| watch_refusals::CADENCE_MS,
            files: |_| vec![],
            units: |_| vec![],
            forge: &[],
            topics: &[],
            period: None,
            effects: watch_refusals::EFFECTS,
            runners: &[
                (watch_refusals::OBSERVE, |_, _, _| {
                    watch_refusals::observe(&watch_refusals::Config::pinned()?)
                }),
                (watch_refusals::FILE, |_, _, s| {
                    watch_refusals::file(&s.input)
                }),
            ],
            keys: &[watch_refusals::KEYS],
            wake: task_kernel::wake::keep,
            build: |_| watch_refusals::WatchRefusals::pinned().registration(),
        },
        Task {
            name: watch_runtime::NAME,
            reads: Reads::Only(&["lifecycle/"]),
            plane: runtime::Plane::Work,
            signal: &[],
            boot: watch_runtime::WatchRuntime::boot,
            cadence_ms: |_| watch_runtime::CADENCE_MS,
            files: |s| repo_map_files(s),
            units: |_| vec![],
            forge: &[],
            topics: &[ALL_REF_TOPICS],
            period: None,
            effects: watch_runtime::EFFECTS,
            runners: &[
                (watch_runtime::OBSERVE, |_, _, s| {
                    watch_runtime::observe(&s.input)
                }),
                (watch_runtime::FILE_BUMP, |_, _, s| {
                    watch_runtime::file_bump(&s.input)
                }),
                (watch_runtime::METRICS, |e, _, s| {
                    watch_runtime::metrics(e.metrics_endpoint(), &s.input)
                }),
                (watch_runtime::LOG, |_, _, s| {
                    watch_runtime::log(&watch_runtime::Config::pinned()?, &s.input)
                }),
            ],
            keys: &[watch_runtime::KEYS],
            wake: task_kernel::wake::keep,
            build: |_| watch_runtime::WatchRuntime::pinned().registration(),
        },
        Task {
            name: watch_tower::NAME,
            reads: Reads::Looks {
                wakes: &["lifecycle/", "planning/", "readiness/"],
                looks: &["events/", "locks/lifecycle/"],
            },
            plane: runtime::Plane::Work,
            signal: &[],
            boot: watch_tower::WatchTower::boot,
            cadence_ms: |_| watch_tower::CADENCE_MS,
            files: tower_files::<S>,
            units: |_| vec![],
            forge: &[],
            topics: &[
                spira_pub::topics::GATE_JOBS,
                ALL_REF_TOPICS,
                spira_pub::topics::WORLD_STATE,
                spira_pub::topics::GATE_YIELDS,
                spira_pub::topics::NOVERDICTS,
                spira_pub::topics::QUEUE_THROTTLE,
                spira_pub::topics::LAPSES,
                spira_pub::topics::COCKPIT_SNAPSHOT,
            ],
            period: None,
            effects: watch_tower::EFFECTS,
            runners: &[
                (watch_tower::OBSERVE, |_, _, s| {
                    watch_tower::observe(&s.input)
                }),
                (watch_tower::PROMPT, |e, _, s| {
                    watch_tower::prompt(e, &s.input)
                }),
                (watch_tower::ALARM, |_, _, s| watch_tower::alarm(&s.input)),
                (watch_tower::CLEAR, |_, _, s| watch_tower::clear(&s.input)),
                (watch_tower::DRAIN_CHECK, |_, _, _| {
                    watch_tower::drain_check()
                }),
                (watch_tower::LOG, |_, _, s| watch_tower::log(&s.input)),
            ],
            keys: &[watch_tower::KEYS],
            wake: task_kernel::wake::keep,
            build: |_| watch_tower::WatchTower::pinned().registration(),
        },
    ];
}

/// The release directory and the `.tags` directory under it: the `current` link is renamed over there.
fn skew_files<S: Settings>(s: &S) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = s
        .task_config()
        .get("SPIRA_RELEASES")
        .map(PathBuf::from)
        .into_iter()
        .flat_map(|d| [d.join(".tags"), d])
        .collect();
    files.extend(repo_map_files(s));
    files
}

/// The files the sweep gathers from, other than those it writes on every pass.
fn tower_files<S: WatchSettings>(s: &S) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = [
        "gate.log",
        "dwarf-ledger.log",
        "lapsed.swept",
        "incident-alarms.tsv",
    ]
    .iter()
    .map(|f| s.run_dir().join(f))
    .collect();
    files.push(s.cockpit_view_dir().to_path_buf());
    files.extend(repo_map_files(s));
    files.retain(|f| !f.as_os_str().is_empty());
    files
}
