//! Family E, watchd daemons, of the scheduler consolidation design
//! (`wiki/projects/spira/designs/scheduler-consolidation-2026-11-03.md`). Its rows join the
//! service through `tasks::FAMILIES`; each task is one module under `e/`, its doc comment the
//! task's contract (`wiki/projects/spira/designs/tasks/<task>.md`), written in the shapes of
//! `tasks::d::pattern` and tested through `tasks::d::acceptance`.
//!
//! The `unit.*` effects are served by `tasks::SHARED`, so none appears on a row here.

use super::{Duty, Period, Reads, Task};

pub mod alert;
pub mod inbox_notify;
pub mod incident_probe;
pub mod watch_backup_age;
pub mod watch_ci_spill;
pub mod watch_dwarf_usage;
pub mod watch_off_box;
pub mod watch_pass_rate;
pub mod watch_store_unit;
pub mod watch_throughput;
pub mod watch_transitions;
pub mod watch_unit_usage;

pub static TASKS: &[Task] = &[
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
        topics: super::HEARS_WORLD,
        period: None,
        effects: inbox_notify::EFFECTS,
        runners: &[
            (inbox_notify::OBSERVE, |e, _, _| {
                inbox_notify::observe(e.units.as_deref())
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
        build: |_| watch_backup_age::WatchBackupAge::pinned().registration(),
    },
    Task {
        name: watch_dwarf_usage::NAME,
        reads: Reads::None,
        plane: runtime::Plane::Work,
        signal: &[],
        boot: watch_dwarf_usage::WatchDwarfUsage::boot,
        cadence_ms: |s| super::f::cadence(s, watch_dwarf_usage::CADENCE_KEY),
        files: |_| vec![],
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: Some(Period::new(
            Duty::Sampler,
            "cgroup counters no event reports",
            |s| super::f::cadence(s, watch_dwarf_usage::CADENCE_KEY),
        )),
        effects: watch_dwarf_usage::EFFECTS,
        runners: &[(watch_dwarf_usage::SAMPLE, watch_dwarf_usage::run_sample)],
        keys: &[watch_dwarf_usage::KEYS],
        build: |s| {
            super::f::refuse(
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
        build: |_| watch_unit_usage::WatchUnitUsage.registration(),
    },
    Task {
        name: watch_ci_spill::NAME,
        reads: Reads::None,
        plane: runtime::Plane::Work,
        signal: &[],
        boot: watch_ci_spill::WatchCiSpill::boot,
        cadence_ms: |_| watch_ci_spill::CADENCE_MS,
        files: super::repo_map_files,
        units: |_| vec![],
        forge: &[],
        topics: &[super::LAND_REF_TOPICS],
        period: None,
        effects: watch_ci_spill::EFFECTS,
        runners: &[(watch_ci_spill::OBSERVE, |e, _, s| {
            e.watch_track(&s.input);
            watch_ci_spill::observe(e, &s.input)
        })],
        keys: &[watch_ci_spill::KEYS],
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
            watch_off_box::observe(&e.world.run_dir, || e.world.ship_head())
        })],
        keys: &[watch_off_box::KEYS],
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
                watch_store_unit::observe(e.units.as_deref())
            }),
            (watch_store_unit::MAIL, |e, _, s| alert::send(e, &s.input)),
        ],
        keys: &[watch_store_unit::KEYS],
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
        topics: &[super::LAND_REF_TOPICS, spira_pub::topics::WORLD_STATE],
        period: None,
        effects: watch_throughput::EFFECTS,
        runners: &[
            (watch_throughput::OBSERVE, |e, _, s| {
                e.watch_track(&s.input);
                e.world.throughput_snapshot(&s.input)
            }),
            (watch_throughput::FILE, |_, _, s| {
                watch_throughput::file(&s.input)
            }),
            (watch_throughput::CLEAR, |e, _, s| {
                e.world.clear_round_records(&s.input)
            }),
            (watch_throughput::CLOSE, |_, _, s| {
                watch_throughput::close(&s.input)
            }),
        ],
        keys: &[watch_throughput::KEYS],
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
            super::LAND_REF_TOPICS,
            spira_pub::topics::WORLD_STATE,
        ],
        period: None,
        effects: watch_transitions::EFFECTS,
        runners: &[
            (watch_transitions::OBSERVE, |e, _, s| {
                e.watch_track(&s.input);
                e.world.transitions_snapshot(&s.input)
            }),
            (watch_transitions::LOG_APPEND, |_, _, s| {
                watch_transitions::log_append(&watch_transitions::Config::pinned()?, &s.input)
            }),
        ],
        keys: &[watch_transitions::KEYS],
        build: |_| watch_transitions::WatchTransitions::pinned().registration(),
    },
];

/// The rig the per-`Due` tests of the modules share: a row's wake over a registration of the test's own config.
#[cfg(test)]
pub(crate) mod duerig {
    use super::*;
    use runtime::taskrig::TaskRig;

    pub fn row(name: &str) -> &'static Task {
        TASKS
            .iter()
            .find(|t| t.name == name)
            .unwrap_or_else(|| panic!("{name} is not a family e row"))
    }

    pub fn json(v: &impl serde::Serialize) -> String {
        serde_json::to_string(v).unwrap()
    }

    /// `reg` woken as its row wakes, booted at `now_ms`, its observe answering `answers` in turn and then its last for good, every other effect answering empty.
    pub fn booted(
        name: &str,
        reg: runtime::event::Registration,
        now_ms: u64,
        answers: Vec<String>,
    ) -> (&'static Task, TaskRig) {
        crate::fixture::fixture_config_door();
        let (t, s) = (row(name), crate::settings::fixture());
        let mut rig = TaskRig::new(1, crate::waking(t, &s, reg))
            .unwrap()
            .with_sweep();
        for effect in t.effects {
            rig = rig.double(effect, |_| Ok(String::new()));
        }
        let asked = std::sync::atomic::AtomicUsize::new(0);
        rig = rig.double(t.effects[0], move |_| {
            Ok(answers[asked
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                .min(answers.len() - 1)]
            .clone())
        });
        rig.advance(now_ms).unwrap();
        let (_, stream, kind) = (t.boot)();
        rig.tick(stream, kind).unwrap();
        (t, rig)
    }

    pub fn observes(t: &Task, rig: &TaskRig) -> usize {
        rig.requested()
            .iter()
            .filter(|q| q.name == t.effects[0])
            .count()
    }

    pub fn asked(rig: &TaskRig, effect: &str) -> usize {
        rig.requested().iter().filter(|q| q.name == effect).count()
    }

    /// The observe runs once more `at` ms from now, and not a millisecond before.
    pub fn assert_runs_at(t: &Task, rig: &mut TaskRig, at: u64) {
        let before = observes(t, rig);
        rig.advance(at - 1).unwrap();
        assert_eq!(observes(t, rig), before, "{}: ran before its due", t.name);
        rig.advance(1).unwrap();
        assert_eq!(
            observes(t, rig),
            before + 1,
            "{}: did not run at its due",
            t.name
        );
    }

    /// Nothing runs in the next `ms`.
    pub fn assert_quiet_for(t: &Task, rig: &mut TaskRig, ms: u64) {
        let before = observes(t, rig);
        rig.advance(ms).unwrap();
        assert_eq!(
            observes(t, rig),
            before,
            "{}: ran with nothing to arm it",
            t.name
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::Settings;
    use runtime::event::{StoreChanged, STORE_STREAM};
    use runtime::taskrig::TaskRig;

    const MINUTE_MS: u64 = 60_000;

    /// The rows whose observe answer must parse, so the empty double below reads as blindness and retries; their own tests drive them.
    const NOT_THIS_ITEMS: [&str; 2] = [watch_off_box::NAME, watch_dwarf_usage::NAME];

    fn fixture() -> Settings {
        crate::fixture::fixture_config_door();
        crate::settings::fixture()
    }

    fn owned_without_period() -> impl Iterator<Item = &'static Task> {
        TASKS
            .iter()
            .filter(|t| t.period.is_none() && !NOT_THIS_ITEMS.contains(&t.name))
    }

    fn rig_of(t: &Task, s: &Settings) -> TaskRig {
        let mut rig = TaskRig::new(1, crate::waking(t, s, (t.build)(s)))
            .unwrap()
            .with_sweep();
        for effect in t.effects {
            rig = rig.double(effect, |_| Ok(String::new()));
        }
        rig
    }

    fn boot(t: &Task, rig: &mut TaskRig) {
        let (_, stream, kind) = (t.boot)();
        rig.tick(stream, kind).unwrap();
    }

    fn observes(t: &Task, rig: &TaskRig) -> usize {
        rig.requested()
            .iter()
            .filter(|q| q.name == t.effects[0])
            .count()
    }

    #[test_id(tdf0ah2)]
    #[test]
    fn an_idle_hour_of_family_e_runs_none_of_its_observes() {
        let s = fixture();
        let rows: Vec<&Task> = owned_without_period().collect();
        assert!(
            rows.len() >= 7,
            "the owned rows are the ones with no period"
        );
        for t in rows {
            let mut rig = rig_of(t, &s);
            boot(t, &mut rig);
            rig.advance(MINUTE_MS).unwrap();
            let asked = observes(t, &rig);
            assert!(
                asked > 0,
                "{}: the boot asked for nothing, so the quiet below proves nothing",
                t.name
            );
            for _ in 0..61 {
                rig.advance(MINUTE_MS).unwrap();
            }
            assert_eq!(
                observes(t, &rig),
                asked,
                "{}: it ran in an idle hour",
                t.name
            );
        }
    }

    #[test_id(tn1hklv)]
    #[test]
    fn the_rows_that_keep_a_period_say_which_and_the_rest_of_the_family_declares_none() {
        let periods: Vec<&str> = TASKS
            .iter()
            .filter(|t| t.period.is_some())
            .map(|t| t.name)
            .collect();
        assert_eq!(
            periods,
            [
                incident_probe::NAME,
                watch_dwarf_usage::NAME,
                watch_unit_usage::NAME
            ]
        );
        let s = fixture();
        let period = |name: &str| {
            TASKS
                .iter()
                .find(|t| t.name == name)
                .and_then(|t| t.period)
                .map(|p| (p.every)(&s))
        };
        assert_eq!(
            (period(watch_unit_usage::NAME), period(incident_probe::NAME)),
            (Some(60_000), Some(3_600_000))
        );
    }

    #[test_id(t4mbcxx)]
    #[test]
    fn every_declared_cause_of_a_family_e_row_wakes_it_once() {
        let s = fixture();
        let mut causes = 0;
        for t in owned_without_period() {
            let before_row = causes;
            let mut rig = rig_of(t, &s);
            boot(t, &mut rig);
            let gap = (t.cadence_ms)(&s) + MINUTE_MS;
            let mut wake =
                |rig: &mut TaskRig, what: String, cause: &mut dyn FnMut(&mut TaskRig)| {
                    rig.advance(gap).unwrap();
                    let before = observes(t, rig);
                    cause(rig);
                    rig.advance(MINUTE_MS).unwrap();
                    assert_eq!(
                        observes(t, rig),
                        before + 1,
                        "{}: {what} did not wake it once",
                        t.name
                    );
                    causes += 1;
                };
            for (rev, prefix) in (1..).zip(t.reads.prefixes()) {
                wake(&mut rig, format!("a change under {prefix}"), &mut |r| {
                    r.deliver(
                        STORE_STREAM,
                        StoreChanged {
                            rev,
                            keys: vec![format!("{prefix}sp-x")],
                            reload: false,
                            ..Default::default()
                        }
                        .kind(),
                    )
                    .unwrap()
                });
            }
            for file in (t.files)(&s) {
                wake(
                    &mut rig,
                    format!("a change to {}", file.display()),
                    &mut |r| r.deliver_files(&[&file.to_string_lossy()]).unwrap(),
                );
            }
            for unit in (t.units)(&s) {
                let ran = runtime::units::UnitRan {
                    handle: runtime::units::UnitHandle::named(&unit),
                    exit: runtime::units::Exit::Code(0),
                    duration_ms: 1,
                };
                wake(&mut rig, format!("a run of {unit}"), &mut |r| {
                    r.deliver(runtime::sources::UNITS_STREAM, ran.event_kind())
                        .unwrap()
                });
            }
            wake_nothing(t, &mut rig, gap);
            drop(wake);
            assert!(
                causes > before_row,
                "{}: the row declares no cause at all",
                t.name
            );
        }
        assert!(
            causes >= 7,
            "the rows declare too few causes ({causes}) for the check above to prove anything"
        );
    }

    fn wake_nothing(t: &Task, rig: &mut TaskRig, gap: u64) {
        rig.advance(gap).unwrap();
        let before = observes(t, rig);
        rig.deliver_files(&["nowhere/declared/by/no/row"]).unwrap();
        rig.advance(MINUTE_MS).unwrap();
        assert_eq!(
            observes(t, rig),
            before,
            "{}: a file no row declared woke it",
            t.name
        );
    }
}
