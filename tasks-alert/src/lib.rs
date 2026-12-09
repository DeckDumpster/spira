//! Family E: `alert`, `inbox.notify`, `incident.probe` and the backup-age, CI-spill, dwarf-usage,
//! off-box, pass-rate, store-unit, throughput, transitions and unit-usage watchers. Each module
//! is one task, its doc comment the task's contract (`wiki/projects/spira/designs/tasks/<task>.md`);
//! a host lists the rows through [`Alerts::TASKS`], naming its own settings and effects.
//!
//! The `unit.*` effects are served by the host's shared rows, so none appears on a row here.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

use std::marker::PhantomData;

use task_kernel::topics::{HEARS_WORLD, LAND_REF_TOPICS};
use task_kernel::{Duty, Period, Reads, Settings, Task};

pub use task_kernel::activation;
pub mod alert;
pub mod dependency;
pub mod halt;
pub mod inbox_notify;
pub mod incident_probe;
pub mod peers;
pub mod watch_backup_age;
pub mod watch_ci_spill;
pub mod watch_dwarf_usage;
pub mod watch_off_box;
pub mod watch_pass_rate;
pub mod watch_store_unit;
pub mod watch_throughput;
pub mod watch_transitions;
pub mod watch_unit_usage;
pub mod world;

/// What the alert tasks ask of the host's effects.
pub trait Host: 'static {
    fn run_dir(&self) -> &std::path::Path;
    fn repo_map(&self) -> &std::path::Path;
    fn home_repo(&self) -> &str;
    fn metrics_endpoint(&self) -> Option<&str>;
    fn units(&self) -> Option<&dyn runtime::units::Units>;
    /// The mail environment `alert` sends under.
    fn concierge_mail(&self) -> Option<&mail::env::Env>;
    /// The mail environment `incident.probe` sends under.
    fn base_mail(&self) -> Option<&mail::env::Env>;
    /// Records that an observe read the world, for the host's watch topics.
    fn watch_track(&self, input: &str);
    fn ship_head(&self) -> Result<watch_off_box::ShipHead, String>;
    fn throughput_snapshot(&self, input: &str) -> Result<String, String>;
    fn clear_round_records(&self, input: &str) -> Result<String, String>;
    fn transitions_snapshot(&self, input: &str) -> Result<String, String>;
}

/// The class each of this group's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = {
    use runtime::pools::EffectClass::*;
    &[
        ("inbox.notify.ask", Store),
        ("inbox.notify.concierge_note", Store),
        ("inbox.notify.mail_health", Store),
        ("inbox.notify.observe", Host),
        ("inbox.notify.sop_applied", Store),
        ("inbox.notify.sop_match", Store),
        ("incident.probe.observe", Host),
        ("incident.probe.send", Store),
        ("watch.off_box.observe", Store),
        ("watch.backup_age.mail", Store),
        ("watch.backup_age.observe", Host),
        ("watch.ci_spill.observe", Git),
        ("watch.dwarf_usage.sample", Host),
        ("watch.unit_usage.sample", Host),
        ("watch.pass_rate.mail", Store),
        ("watch.pass_rate.observe", Host),
        ("watch.store_unit.mail", Store),
        ("watch.store_unit.observe", Host),
        ("watch.throughput.observe", Host),
        ("watch.throughput.file", Store),
        ("watch.throughput.clear", Host),
        ("watch.throughput.close", Store),
        ("watch.transitions.log_append", Host),
        ("watch.transitions.observe", Host),
    ]
};

/// The alert tasks' rows for a host whose settings are `S` and whose effects are `E`.
pub struct Alerts<S, E>(PhantomData<(S, E)>);

impl<S: Settings + 'static, E: Host> Alerts<S, E> {
    pub const TASKS: &'static [Task<S, E>] = &[
        Task {
            name: inbox_notify::NAME,
            reads: Reads::None,
            plane: runtime::Plane::Work,
            signal: &[inbox_notify::ASK, inbox_notify::CONCIERGE_NOTE],
            boot: inbox_notify::InboxNotify::boot,
            cadence_ms: |_| inbox_notify::CADENCE_MS,
            files: inbox_notify::files,
            units: inbox_notify::units,
            forge: &[],
            topics: HEARS_WORLD,
            period: None,
            effects: inbox_notify::EFFECTS,
            runners: &[
                (inbox_notify::OBSERVE, |e, _, _| {
                    inbox_notify::observe(e.units())
                }),
                (inbox_notify::ASK, |_, _, s| inbox_notify::ask(&s.input)),
                (inbox_notify::SOP_MATCH, |_, _, s| {
                    inbox_notify::sop_match(&s.input)
                }),
                (inbox_notify::SOP_APPLIED, |_, _, s| {
                    inbox_notify::sop_applied(&s.input)
                }),
                (inbox_notify::CONCIERGE_NOTE, |_, _, s| {
                    inbox_notify::concierge_note(&s.input)
                }),
                (inbox_notify::MAIL_HEALTH, |_, _, _| {
                    inbox_notify::mail_health()
                }),
            ],
            keys: &[inbox_notify::KEYS],
            wake: task_kernel::wake::keep,
            build: |_| inbox_notify::InboxNotify::pinned().registration(),
        },
        // incident.probe's whole duty is to send a probe mail every hour: an end-to-end liveness probe, with nothing to wake on.
        Task {
            name: incident_probe::NAME,
            reads: Reads::None,
            plane: runtime::Plane::Signal,
            signal: &[],
            boot: incident_probe::IncidentProbe::boot,
            cadence_ms: |_| incident_probe::CADENCE_MS,
            files: |_| vec![],
            units: |_| vec![],
            forge: &[],
            topics: &[],
            period: Some(Period::new(
                Duty::Probe,
                "an hourly end-to-end probe mail, with nothing to wake on",
                |_| incident_probe::CADENCE_MS,
            )),
            effects: incident_probe::EFFECTS,
            runners: &[
                (incident_probe::OBSERVE, |_, _, _| incident_probe::observe()),
                (incident_probe::SEND, |e, _, s| {
                    incident_probe::send(e, &s.input)
                }),
            ],
            keys: &[incident_probe::KEYS],
            wake: task_kernel::wake::keep,
            build: |_| incident_probe::IncidentProbe::pinned().registration(),
        },
        Task {
            name: watch_backup_age::NAME,
            reads: Reads::None,
            plane: runtime::Plane::Work,
            signal: &[watch_backup_age::MAIL],
            boot: watch_backup_age::WatchBackupAge::boot,
            cadence_ms: |_| watch_backup_age::CADENCE_MS,
            files: watch_backup_age::files,
            units: |_| vec![],
            forge: &[],
            topics: &[],
            period: None,
            effects: watch_backup_age::EFFECTS,
            runners: &[
                (watch_backup_age::OBSERVE, |_, _, _| {
                    watch_backup_age::observe()
                }),
                (watch_backup_age::MAIL, |e, _, s| alert::send(e, &s.input)),
            ],
            keys: &[watch_backup_age::KEYS],
            wake: task_kernel::wake::keep,
            build: |_| watch_backup_age::WatchBackupAge::pinned().registration(),
        },
        Task {
            name: watch_dwarf_usage::NAME,
            reads: Reads::None,
            plane: runtime::Plane::Work,
            signal: &[],
            boot: watch_dwarf_usage::WatchDwarfUsage::boot,
            cadence_ms: |s| task_kernel::cycle::cadence(s, watch_dwarf_usage::CADENCE_KEY),
            files: |_| vec![],
            units: |_| vec![],
            forge: &[],
            topics: &[],
            period: Some(Period::new(
                Duty::Sampler,
                "cgroup counters no event reports",
                |s| task_kernel::cycle::cadence(s, watch_dwarf_usage::CADENCE_KEY),
            )),
            effects: watch_dwarf_usage::EFFECTS,
            runners: &[(watch_dwarf_usage::SAMPLE, watch_dwarf_usage::run_sample)],
            keys: &[watch_dwarf_usage::KEYS],
            wake: task_kernel::wake::keep,
            build: |s| {
                task_kernel::cycle::refuse(
                    watch_dwarf_usage::NAME,
                    watch_dwarf_usage::WatchDwarfUsage::from_settings(s),
                )
                .registration()
            },
        },
        // watch.unit_usage is a cgroup sampler: it reads counters no event reports, so it keeps its period.
        Task {
            name: watch_unit_usage::NAME,
            reads: Reads::None,
            plane: runtime::Plane::Work,
            signal: &[],
            boot: watch_unit_usage::WatchUnitUsage::boot,
            cadence_ms: |_| watch_unit_usage::CADENCE_MS,
            files: |_| vec![],
            units: |_| vec![],
            forge: &[],
            topics: &[],
            period: Some(Period::new(
                Duty::Sampler,
                "cgroup counters no event reports",
                |_| watch_unit_usage::CADENCE_MS,
            )),
            effects: watch_unit_usage::EFFECTS,
            runners: &[(watch_unit_usage::SAMPLE, watch_unit_usage::run_sample)],
            keys: &[watch_unit_usage::KEYS],
            wake: task_kernel::wake::keep,
            build: |_| watch_unit_usage::WatchUnitUsage.registration(),
        },
        Task {
            name: watch_ci_spill::NAME,
            reads: Reads::None,
            plane: runtime::Plane::Work,
            signal: &[],
            boot: watch_ci_spill::WatchCiSpill::boot,
            cadence_ms: |_| watch_ci_spill::CADENCE_MS,
            files: task_kernel::dirs::repo_map_files,
            units: |_| vec![],
            forge: &[],
            topics: &[LAND_REF_TOPICS],
            period: None,
            effects: watch_ci_spill::EFFECTS,
            runners: &[(watch_ci_spill::OBSERVE, |e, _, s| {
                e.watch_track(&s.input);
                watch_ci_spill::observe(e, &s.input)
            })],
            keys: &[watch_ci_spill::KEYS],
            wake: task_kernel::wake::keep,
            build: |_| watch_ci_spill::WatchCiSpill::pinned().registration(),
        },
        Task {
            name: watch_off_box::NAME,
            reads: Reads::Only(&[
                "lifecycle/",
                "planning/",
                "batches/",
                "readiness/",
                "deliveries/",
            ]),
            plane: runtime::Plane::Work,
            signal: &[],
            boot: watch_off_box::WatchOffBox::boot,
            cadence_ms: |_| watch_off_box::CADENCE_MS,
            files: watch_off_box::files,
            units: |_| vec![],
            forge: &[],
            topics: &[],
            period: None,
            effects: watch_off_box::EFFECTS,
            runners: &[(watch_off_box::OBSERVE, |e, _, s| {
                e.watch_track(&s.input);
                watch_off_box::observe(e.run_dir(), || e.ship_head())
            })],
            keys: &[watch_off_box::KEYS],
            wake: task_kernel::wake::keep,
            build: |_| watch_off_box::WatchOffBox::pinned().registration(),
        },
        Task {
            name: watch_pass_rate::NAME,
            reads: Reads::None,
            plane: runtime::Plane::Work,
            signal: &[watch_pass_rate::MAIL],
            boot: watch_pass_rate::WatchPassRate::boot,
            cadence_ms: |_| watch_pass_rate::CADENCE_MS,
            files: watch_pass_rate::files,
            units: |_| vec![],
            forge: &[],
            topics: &[],
            period: None,
            effects: watch_pass_rate::EFFECTS,
            runners: &[
                (watch_pass_rate::OBSERVE, |_, _, _| {
                    watch_pass_rate::observe()
                }),
                (watch_pass_rate::MAIL, |e, _, s| alert::send(e, &s.input)),
            ],
            keys: &[watch_pass_rate::KEYS],
            wake: task_kernel::wake::keep,
            build: |_| watch_pass_rate::WatchPassRate::pinned().registration(),
        },
        Task {
            name: watch_store_unit::NAME,
            reads: Reads::None,
            plane: runtime::Plane::Work,
            signal: &[watch_store_unit::MAIL],
            boot: watch_store_unit::WatchStoreUnit::boot,
            cadence_ms: |_| 0,
            files: |_| vec![],
            units: watch_store_unit::units,
            forge: &[],
            topics: &[],
            period: None,
            effects: watch_store_unit::EFFECTS,
            runners: &[
                (watch_store_unit::OBSERVE, |e, _, s| {
                    e.watch_track(&s.input);
                    watch_store_unit::observe(e.units())
                }),
                (watch_store_unit::MAIL, |e, _, s| alert::send(e, &s.input)),
            ],
            keys: &[watch_store_unit::KEYS],
            wake: task_kernel::wake::keep,
            build: |_| watch_store_unit::WatchStoreUnit::pinned().registration(),
        },
        Task {
            name: watch_throughput::NAME,
            reads: Reads::Looks {
                wakes: &["lifecycle/", "batches/", "deliveries/", "planning/"],
                looks: &["locks/lifecycle/", "readiness/", "incidents/", "history/"],
            },
            plane: runtime::Plane::Work,
            signal: &[],
            boot: watch_throughput::WatchThroughput::boot,
            cadence_ms: |_| watch_throughput::CADENCE_MS,
            files: watch_throughput::files,
            units: |_| vec![],
            forge: &[],
            topics: &[LAND_REF_TOPICS, spira_pub::topics::WORLD_STATE],
            period: None,
            effects: watch_throughput::EFFECTS,
            runners: &[
                (watch_throughput::OBSERVE, |e, _, s| {
                    e.watch_track(&s.input);
                    e.throughput_snapshot(&s.input)
                }),
                (watch_throughput::FILE, |_, _, s| {
                    watch_throughput::file(&s.input)
                }),
                (watch_throughput::CLEAR, |e, _, s| {
                    e.clear_round_records(&s.input)
                }),
                (watch_throughput::CLOSE, |_, _, s| {
                    watch_throughput::close(&s.input)
                }),
            ],
            keys: &[watch_throughput::KEYS],
            wake: task_kernel::wake::keep,
            build: |_| watch_throughput::WatchThroughput::pinned().registration(),
        },
        Task {
            name: watch_transitions::NAME,
            reads: Reads::Only(&["lifecycle/", "batches/", "deliveries/", "planning/"]),
            plane: runtime::Plane::Work,
            signal: &[],
            boot: watch_transitions::WatchTransitions::boot,
            cadence_ms: |_| watch_transitions::cadence_ms(),
            files: watch_transitions::files,
            units: |_| vec![],
            forge: &[],
            topics: &[
                spira_pub::round::FILTER,
                spira_pub::topics::GATE_JOBS,
                LAND_REF_TOPICS,
                spira_pub::topics::WORLD_STATE,
            ],
            period: None,
            effects: watch_transitions::EFFECTS,
            runners: &[
                (watch_transitions::OBSERVE, |e, _, s| {
                    e.watch_track(&s.input);
                    e.transitions_snapshot(&s.input)
                }),
                (watch_transitions::LOG_APPEND, |_, _, s| {
                    watch_transitions::log_append(&watch_transitions::Config::pinned()?, &s.input)
                }),
            ],
            keys: &[watch_transitions::KEYS],
            wake: task_kernel::wake::keep,
            build: |_| watch_transitions::WatchTransitions::pinned().registration(),
        },
    ];
}
