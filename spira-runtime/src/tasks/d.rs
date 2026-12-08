//! Family D, watcher and alarm timers, of the scheduler consolidation design
//! (`wiki/projects/spira/designs/scheduler-consolidation-2026-11-03.md`). Its rows join the
//! service through `tasks::FAMILIES`; each task is one module under `d/`, its doc comment the
//! task's contract (`wiki/projects/spira/designs/tasks/<task>.md`).
//!
//! The `unit.*` effects are served by `tasks::SHARED`, so none appears on a row here.
//!
//! A calendar row's `cadence_ms` is its first elapse on a clock that starts at 0, which is when
//! its boot tick arms the next one; the row table has no calendar cadence of its own yet.

use super::{Duty, Period, Reads, Task};
use crate::Settings;
use std::path::PathBuf;

pub mod acceptance;
pub mod broker_exec;
pub mod pattern;
pub mod watch_mend;
pub mod watch_perf;
pub mod watch_refusals;
pub mod watch_runtime;
pub mod watch_skew;
pub mod watch_sop_lint;
pub mod watch_tower;

pub static TASKS: &[Task] = &[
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
        build: |_| broker_exec::BrokerExec.registration(),
    },
    Task {
        name: watch_skew::NAME,
        reads: Reads::None,
        plane: runtime::Plane::Work,
        signal: &[],
        boot: watch_skew::WatchSkew::boot,
        cadence_ms: |_| watch_skew::CADENCE_MS,
        files: skew_files,
        units: |_| vec![],
        forge: &[],
        topics: &[super::ALL_REF_TOPICS],
        period: None,
        effects: watch_skew::EFFECTS,
        runners: &[
            (watch_skew::OBSERVE, watch_skew::observe),
            (watch_skew::ESCALATE, watch_skew::escalate),
            (watch_skew::LOG, watch_skew::log),
            (watch_skew::REFRESH, watch_skew::refresh),
        ],
        keys: &[watch_skew::KEYS],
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
        topics: super::HEARS_WORLD,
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
        topics: super::HEARS_STOPS,
        period: None,
        effects: watch_mend::EFFECTS,
        runners: &[
            (watch_mend::OBSERVE, |_, _, _| watch_mend::run_observe()),
            (watch_mend::LOG_APPEND, |_, _, s| {
                watch_mend::log_append(&watch_mend::Config::pinned()?, &s.input)
            }),
            (watch_mend::LIFT_STOP, |e, _, s| {
                watch_mend::lift_stop(&watch_mend::Config::pinned()?, &e.dial, &s.input)
            }),
        ],
        keys: &[watch_mend::KEYS],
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
        build: |_| watch_refusals::WatchRefusals::pinned().registration(),
    },
    Task {
        name: watch_runtime::NAME,
        reads: Reads::Only(&["lifecycle/"]),
        plane: runtime::Plane::Work,
        signal: &[],
        boot: watch_runtime::WatchRuntime::boot,
        cadence_ms: |_| watch_runtime::CADENCE_MS,
        files: super::repo_map_files,
        units: |_| vec![],
        forge: &[],
        topics: &[super::ALL_REF_TOPICS],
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
                watch_runtime::metrics(e.world.metrics_endpoint.as_deref(), &s.input)
            }),
            (watch_runtime::LOG, |_, _, s| {
                watch_runtime::log(&watch_runtime::Config::pinned()?, &s.input)
            }),
        ],
        keys: &[watch_runtime::KEYS],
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
        files: tower_files,
        units: |_| vec![],
        forge: &[],
        topics: &[
            spira_pub::topics::GATE_JOBS,
            super::ALL_REF_TOPICS,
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
                watch_tower::prompt(&e.dial, &s.input)
            }),
            (watch_tower::ALARM, |_, _, s| watch_tower::alarm(&s.input)),
            (watch_tower::CLEAR, |_, _, s| watch_tower::clear(&s.input)),
            (watch_tower::DRAIN_CHECK, |_, _, _| {
                watch_tower::drain_check()
            }),
            (watch_tower::LOG, |_, _, s| watch_tower::log(&s.input)),
        ],
        keys: &[watch_tower::KEYS],
        build: |_| watch_tower::WatchTower::pinned().registration(),
    },
];

/// The release directory and the `.tags` directory under it: the `current` link is renamed over there.
fn skew_files(s: &Settings) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = s
        .task_config
        .get("SPIRA_RELEASES")
        .map(PathBuf::from)
        .into_iter()
        .flat_map(|d| [d.join(".tags"), d])
        .collect();
    files.extend(super::repo_map_files(s));
    files
}

/// The files the sweep gathers from, other than those it writes on every pass.
fn tower_files(s: &Settings) -> Vec<PathBuf> {
    let run = &s.world.run_dir;
    let mut files: Vec<PathBuf> = [
        "gate.log",
        "dwarf-ledger.log",
        "lapsed.swept",
        "incident-alarms.tsv",
    ]
    .iter()
    .map(|f| run.join(f))
    .collect();
    files.push(s.world.cockpit_view_dir.clone());
    files.extend(super::repo_map_files(s));
    files.retain(|f| !f.as_os_str().is_empty());
    files
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtime::event::{Registration, StoreChanged, STORE_STREAM};
    use runtime::taskrig::TaskRig;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    fn no_period() -> impl Iterator<Item = &'static Task> {
        TASKS.iter().filter(|t| t.period.is_none())
    }

    fn observes(rig: &TaskRig) -> usize {
        rig.requested()
            .iter()
            .filter(|q| q.name.ends_with(".observe"))
            .count()
    }

    /// `reg` as production wakes it, booted at 0, every effect answered empty but the first observe, which answers `first`.
    fn booted(name: &str, reg: Registration, first: Result<String, String>) -> TaskRig {
        let (s, t) = (
            crate::settings::fixture(),
            TASKS.iter().find(|t| t.name == name).expect("a d row"),
        );
        let (_, stream, kind) = (t.boot)();
        let asked = Arc::new(AtomicUsize::new(0));
        let mut rig = TaskRig::new(1, crate::waking(t, &s, reg))
            .unwrap()
            .with_sweep();
        for effect in t.effects {
            let (asked, first) = (asked.clone(), first.clone());
            rig = rig.double(effect, move |_| {
                if effect.ends_with(".observe") && asked.fetch_add(1, Ordering::SeqCst) == 0 {
                    first.clone()
                } else {
                    Ok(String::new())
                }
            });
        }
        rig.tick(stream, kind).unwrap();
        rig
    }

    /// The row's observe runs once at boot, not again until `at_ms`, and then once more.
    fn assert_runs_at(mut rig: TaskRig, at_ms: u64) {
        assert_eq!(observes(&rig), 1, "the boot asks once");
        rig.advance(at_ms - 1).unwrap();
        assert_eq!(observes(&rig), 1, "not before {at_ms} ms");
        rig.advance(1).unwrap();
        assert_eq!(observes(&rig), 2, "at {at_ms} ms");
    }

    #[test_id(texoy5k)]
    #[test]
    fn an_idle_hour_of_family_d_runs_none_of_its_observes() {
        let s = crate::settings::fixture();
        let mut rows = 0;
        for t in no_period() {
            rows += 1;
            let (_, stream, kind) = (t.boot)();
            let mut rig = TaskRig::new(1, crate::waking(t, &s, (t.build)(&s)))
                .unwrap()
                .with_sweep();
            for effect in t.effects {
                rig = rig.double(effect, |_| Ok(String::new()));
            }
            rig.tick(stream, kind).unwrap();
            assert!(
                observes(&rig) > 0,
                "{}: the boot asked for nothing, so the quiet below proves nothing",
                t.name
            );
            let asked = rig.requested().len();
            for _ in 0..61 {
                rig.advance(60_000).unwrap();
            }
            assert_eq!(
                rig.requested().len(),
                asked,
                "{} ran in an idle hour",
                t.name
            );
        }
        assert_eq!(rows, 7, "every family d row but watch.perf has no period");
    }

    #[test_id(tw9qcni)]
    #[test]
    fn every_declared_cause_of_a_family_d_row_wakes_it_once() {
        let s = crate::settings::fixture();
        let mut causes = 0;
        for t in no_period() {
            let (prefixes, files) = (t.reads.prefixes(), (t.files)(&s));
            assert!(
                !prefixes.is_empty() || !files.is_empty() || !t.topics.is_empty(),
                "{} declares no cause",
                t.name
            );
            let wake = |deliver: &dyn Fn(&mut TaskRig)| {
                let (_, stream, kind) = (t.boot)();
                let mut rig = TaskRig::new(1, crate::waking(t, &s, (t.build)(&s)))
                    .unwrap()
                    .with_sweep();
                for effect in t.effects {
                    rig = rig.double(effect, |_| Ok(String::new()));
                }
                rig.tick(stream, kind).unwrap();
                rig.advance((t.cadence_ms)(&s)).unwrap();
                let before = observes(&rig);
                deliver(&mut rig);
                observes(&rig) - before
            };
            for (n, prefix) in prefixes.iter().enumerate() {
                causes += 1;
                let change = StoreChanged {
                    rev: 2 + n as u64,
                    keys: vec![format!("{prefix}k")],
                    reload: false,
                    ..Default::default()
                };
                assert_eq!(
                    wake(&|r| r.deliver(STORE_STREAM, change.kind()).unwrap()),
                    1,
                    "{}: a change under {prefix}",
                    t.name
                );
            }
            for file in &files {
                causes += 1;
                assert_eq!(
                    wake(&|r| r.deliver_files(&[&file.to_string_lossy()]).unwrap()),
                    1,
                    "{}: a change to {}",
                    t.name,
                    file.display()
                );
            }
            for filter in t.topics {
                causes += 1;
                let change = runtime::TopicChanged {
                    topic: filter.replace('#', "k"),
                    payload: "{}".into(),
                };
                assert_eq!(
                    wake(&|r| r.deliver(runtime::TOPIC_STREAM, change.kind()).unwrap()),
                    1,
                    "{}: a message on {filter}",
                    t.name
                );
            }
        }
        assert!(causes >= 20, "{causes} causes declared");
        assert!(
            no_period()
                .any(|t| t.name == watch_mend::NAME && t.reads.prefixes().contains(&"mends/")),
            "watch.mend reads mends/"
        );
    }

    #[test_id(tytot6u)]
    #[test]
    fn broker_exec_runs_at_the_time_a_running_request_goes_stale() {
        let snap = r#"{"queued":[],"stale":[],"next_stale_at":90000}"#;
        assert_runs_at(
            booted(
                broker_exec::NAME,
                broker_exec::BrokerExec.registration(),
                Ok(snap.into()),
            ),
            90_000,
        );
    }

    #[test_id(ty8absu)]
    #[test]
    fn watch_mend_runs_at_the_earliest_of_the_next_deadline_and_the_next_age_out() {
        let at = |deadline: Option<u64>, age_out: Option<u64>| {
            let snap = watch_mend::Snapshot {
                next_deadline: deadline,
                next_age_out: age_out,
                ..Default::default()
            };
            booted(
                watch_mend::NAME,
                watch_mend::WatchMend::new(watch_mend::Config { run: "r".into() }).registration(),
                Ok(serde_json::to_string(&snap).unwrap()),
            )
        };
        assert_runs_at(at(Some(900), Some(600)), 600_000);
        assert_runs_at(at(Some(600), None), 600_000);
        assert_runs_at(at(None, Some(600)), 600_000);
    }

    #[test_id(tcbpg2e)]
    #[test]
    fn watch_refusals_runs_when_a_filed_class_may_be_filed_again() {
        let class = watch_refusals::Class {
            actor: "a".into(),
            event: "e".into(),
            from_state: "s".into(),
            refusal: "r".into(),
            n: watch_refusals::BASELINE + 1,
            ..Default::default()
        };
        let snap = serde_json::to_string(&watch_refusals::Snapshot {
            now: 0,
            classes: vec![class],
        })
        .unwrap();
        let rig = booted(
            watch_refusals::NAME,
            watch_refusals::WatchRefusals::new(watch_refusals::Config::pinned().unwrap())
                .registration(),
            Ok(snap),
        );
        assert!(
            rig.requested()
                .iter()
                .any(|q| q.name == watch_refusals::FILE),
            "the class is filed at boot"
        );
        assert_runs_at(rig, watch_refusals::REPEAT_SECS * 1000);
    }

    #[test_id(t00h6gu)]
    #[test]
    fn watch_refusals_asks_again_a_cadence_after_a_tally_that_is_still_filling() {
        let rig = booted(
            watch_refusals::NAME,
            watch_refusals::WatchRefusals::new(watch_refusals::Config::pinned().unwrap())
                .registration(),
            Err("filling".into()),
        );
        assert_runs_at(rig, watch_refusals::CADENCE_MS);
    }

    #[test_id(tmaqu0z)]
    #[test]
    fn watch_runtime_runs_when_a_pinned_release_line_reaches_its_end_of_life() {
        let repo = watch_runtime::Repo {
            name: "r".into(),
            path: "p".into(),
            ref_: "main".into(),
            files: [(".python-version".to_string(), Some("3.11.4\n".to_string()))].into(),
            naming: Default::default(),
        };
        let python = r#"[{"cycle":"3.11","latest":"3.11.9","eol":"1970-01-03"},{"cycle":"3.12","latest":"3.12.1","eol":"1970-02-01"}]"#;
        let snap = watch_runtime::Snapshot {
            today: "1970-01-01".into(),
            repos: vec![repo],
            rust: Err("none".into()),
            node: Err("none".into()),
            python: Ok(python.into()),
            open_bumps: Default::default(),
        };
        let config = watch_runtime::Config {
            run: "r".into(),
            persona: "builder".into(),
            max_files: 1,
        };
        assert_runs_at(
            booted(
                watch_runtime::NAME,
                watch_runtime::WatchRuntime::new(config).registration(),
                Ok(serde_json::to_string(&snap).unwrap()),
            ),
            2 * 86_400_000,
        );
    }

    fn runtime_snapshot(
        files: &[(&str, &str)],
        node: Result<String, String>,
        python: Result<String, String>,
    ) -> watch_runtime::Snapshot {
        let repo = watch_runtime::Repo {
            name: "r".into(),
            path: "p".into(),
            ref_: "main".into(),
            files: files
                .iter()
                .map(|(f, t)| (f.to_string(), Some(t.to_string())))
                .collect(),
            naming: Default::default(),
        };
        watch_runtime::Snapshot {
            today: "1970-01-01".into(),
            repos: vec![repo],
            rust: Err("none".into()),
            node,
            python,
            open_bumps: Default::default(),
        }
    }

    #[test_id(tgupmo2)]
    #[test]
    fn watch_runtime_runs_when_a_pinned_node_line_reaches_its_end_of_life_and_not_for_a_line_the_schedule_does_not_list(
    ) {
        let texts = watch_runtime::NodeTexts {
            schedule: r#"{"v20":{"end":"1970-01-03"},"v22":{"end":"1970-02-01"}}"#.into(),
            index: r#"[{"version":"v22.1.0","lts":"Jod"}]"#.into(),
        };
        let node = Ok(serde_json::to_string(&texts).unwrap());
        assert_eq!(
            watch_runtime::next_eol(&runtime_snapshot(
                &[(".nvmrc", "20.1.0\n")],
                node.clone(),
                Err("none".into())
            )),
            Some(2 * 86_400_000)
        );
        assert_eq!(
            watch_runtime::next_eol(&runtime_snapshot(
                &[(".nvmrc", "18.0.0\n")],
                node,
                Err("none".into())
            )),
            None,
            "a line the schedule lacks has no end of life to wait for"
        );
        assert_eq!(
            watch_runtime::next_eol(&runtime_snapshot(
                &[(".nvmrc", "20.1.0\n")],
                Err("down".into()),
                Err("down".into())
            )),
            None,
            "an unreadable schedule names no date"
        );
    }

    #[test_id(ti3tixa)]
    #[test]
    fn the_releases_directory_and_the_files_the_sweep_reads_are_among_the_declared_files() {
        let s = crate::settings::fixture();
        let files = |name: &str| (TASKS.iter().find(|t| t.name == name).unwrap().files)(&s);
        let releases = PathBuf::from(&s.task_config["SPIRA_RELEASES"]);
        assert!(
            files(watch_skew::NAME).contains(&releases)
                && files(watch_skew::NAME).contains(&releases.join(".tags"))
        );
        for f in ["gate.log", "dwarf-ledger.log"] {
            assert!(
                files(watch_tower::NAME).contains(&s.world.run_dir.join(f)),
                "{f}"
            );
        }
        assert!(files(watch_sop_lint::NAME).is_empty());
        for name in [watch_tower::NAME, watch_sop_lint::NAME] {
            let row = TASKS.iter().find(|t| t.name == name).unwrap();
            assert!(
                row.topics.contains(&spira_pub::topics::WORLD_STATE),
                "{name}"
            );
        }
    }

    fn skew_config() -> watch_skew::Config {
        let s = |v: &str| v.to_string();
        watch_skew::Config {
            releases: s("rel"),
            release_repo: s("rr"),
            gh_intake_repo: s("gi"),
            gh: s("gh"),
            run: s("run"),
            queue_dir: s("q"),
        }
    }

    #[test_id(t90rcgo)]
    #[test]
    fn watch_skew_runs_when_a_standing_decline_next_alarms() {
        let snap = watch_skew::Snapshot {
            repo: "r".into(),
            mode: watch_skew::Mode::Release,
            activated: Some("rel-1".into()),
            manifest_commit: Some("a".into()),
            base: Some("local/main".into()),
            tip: Some("b".into()),
            queue_lock_held: true,
            ..Default::default()
        };
        let rig = booted(
            watch_skew::NAME,
            watch_skew::WatchSkew::new(skew_config()).registration(),
            Ok(serde_json::to_string(&snap).unwrap()),
        );
        assert_runs_at(rig, 3 * watch_skew::CADENCE_MS);
    }

    fn tower_config() -> watch_tower::Config {
        watch_tower::Config {
            start_timeout_s: 360,
            probe_timeout_s: 30,
            db: "db".into(),
            home_repo: "spira".into(),
            ask_label: "op-ask".into(),
            snap_stale_s: 300,
            noverdict_max: 3,
            queue_throttle_override: String::new(),
        }
    }

    fn tower(snap: watch_tower::Snapshot) -> TaskRig {
        booted(
            watch_tower::NAME,
            watch_tower::WatchTower::new(tower_config()).registration(),
            Ok(serde_json::to_string(&snap).unwrap()),
        )
    }

    #[test_id(tzfmlhz)]
    #[test]
    fn watch_tower_runs_when_a_cockpit_snapshot_is_published() {
        let mut rig = tower(watch_tower::Snapshot {
            snap_age_s: Some(1),
            failed_units: Some(vec![]),
            ..Default::default()
        });
        let wait = |rig: &mut TaskRig| rig.advance(watch_tower::CADENCE_MS).unwrap();
        wait(&mut rig);
        assert_eq!(observes(&rig), 1, "the clock alone asks nothing");
        let published = runtime::TopicChanged {
            topic: spira_pub::topics::COCKPIT_SNAPSHOT.into(),
            payload: "\"SP_AT='1'\"".into(),
        };
        rig.deliver(runtime::TOPIC_STREAM, published.kind())
            .unwrap();
        wait(&mut rig);
        assert_eq!(observes(&rig), 2);
    }

    #[test_id(trqms9k)]
    #[test]
    fn watch_tower_runs_when_a_failed_unit_reaches_its_warn_age() {
        let snap = watch_tower::Snapshot {
            snap_age_s: Some(1),
            failed_units: Some(vec!["u.service".into()]),
            failed_invocations: [("u.service".to_string(), "i1".to_string())].into(),
            ..Default::default()
        };
        assert_runs_at(
            tower(snap),
            watch_tower::FAILED_UNITS_WARN_MINS as u64 * 60_000,
        );
    }

    #[test_id(tjhhj2x)]
    #[test]
    fn watch_tower_runs_when_an_alarms_reminder_window_ends() {
        let finding =
            watchtower::incident::Finding::new("db", "spira", "T", "b").reference("incident:x");
        let snap = watch_tower::Snapshot {
            snap_age_s: Some(1),
            failed_units: Some(vec![]),
            draining: true,
            escalations: vec![finding],
            ..Default::default()
        };
        let rig = tower(snap);
        assert!(
            rig.requested().iter().any(|q| q.name == watch_tower::ALARM),
            "the finding is raised at boot"
        );
        assert_runs_at(rig, watch_tower::REMIND_S * 1000);
    }

    #[test_id(tdwv27k)]
    #[test]
    fn watch_tower_runs_at_each_time_its_probe_says_a_reading_crosses_a_threshold() {
        let snap = |at: Vec<i64>| watch_tower::Snapshot {
            snap_age_s: Some(1),
            failed_units: Some(vec![]),
            due_at: at
                .into_iter()
                .map(|at| watchtower::sweep::dues::Due {
                    at,
                    reading: "gate slow verdict".into(),
                })
                .collect(),
            ..Default::default()
        };
        assert_runs_at(tower(snap(vec![7_200, 4_000, 9_000])), 4_000_000);
    }
}
