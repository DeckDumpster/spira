//! Family B, reconcilers and alarms, of the scheduler consolidation design
//! (`wiki/projects/spira/designs/scheduler-consolidation-2026-11-03.md`). Its rows join the
//! service through `tasks::FAMILIES`.
//!
//! Each module under `b/` holds its contract (the module doc), its snapshot and carry types,
//! its effect names, its boot tick and registration, and its `decide`.
//!
//! [`kit`] is the shape every family B and C task shares: the tick, the observe probe, the
//! carried state and the acceptance helpers T1–T6 are written against.

use super::{Reads, Task};

pub(crate) use task_kernel::hosted;

pub mod asks_verify;
pub mod incident_alarms;
pub mod incident_settle;
pub mod mail_reconcile;
pub mod reconcile_content;
pub mod reconcile_heimdall;
pub mod reconcile_section;

use asks_verify::AsksVerify;
use incident_alarms::IncidentAlarms;
use incident_settle::IncidentSettle;
use kit::{build, cadence_ms};
use mail_reconcile::MailReconcile;
use reconcile_content::ReconcileContent;
use reconcile_heimdall::ReconcileHeimdall;
use reconcile_section::ReconcileSection;

pub static TASKS: &[Task] = &[
    Task {
        name: reconcile_section::NAME,
        reads: Reads::Looks {
            wakes: &["lifecycle/"],
            looks: &["telemetry/sections/"],
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot: ReconcileSection::boot,
        cadence_ms: cadence_ms::<ReconcileSection>,
        files: section_files,
        units: |_| vec![],
        forge: &[],
        topics: super::HEARS_WORLD,
        period: None,
        effects: reconcile_section::EFFECTS,
        runners: &[(reconcile_section::PUBLISH, |e, _, _| {
            reconcile_section::publish(&lc(e))
        })],
        keys: &[reconcile_section::KEYS],
        build: build::<ReconcileSection>,
    },
    Task {
        name: reconcile_content::NAME,
        reads: Reads::Only(&["lifecycle/", "planning/", "asks/"]),
        plane: runtime::Plane::Work,
        signal: &[],
        boot: ReconcileContent::boot,
        cadence_ms: cadence_ms::<ReconcileContent>,
        files: |_| vec![],
        units: |_| vec![],
        forge: &[],
        topics: super::HEARS_WORLD,
        period: None,
        effects: reconcile_content::EFFECTS,
        runners: &[
            (reconcile_content::OBSERVE, |e, _, s| {
                reconcile_content::observe(&lc(e), &e.world.run_dir, &s.input)
            }),
            (reconcile_content::SKEW_CHECK, |e, _, _| {
                reconcile_content::skew_check(&lc(e))
            }),
            (reconcile_content::CLOSE, |e, _, s| {
                reconcile_content::close(&lc(e), &s.input)
            }),
        ],
        keys: &[reconcile_content::KEYS],
        build: build::<ReconcileContent>,
    },
    Task {
        name: reconcile_heimdall::NAME,
        reads: Reads::Only(&["conditions/", "telemetry/sections/"]),
        plane: runtime::Plane::Work,
        signal: &[],
        boot: ReconcileHeimdall::boot,
        cadence_ms: cadence_ms::<ReconcileHeimdall>,
        files: heimdall_files,
        units: |_| vec![],
        forge: &[],
        topics: super::HEARS_WORLD,
        period: None,
        effects: reconcile_heimdall::EFFECTS,
        runners: &[
            (reconcile_heimdall::OBSERVE, |e, _, s| {
                reconcile_heimdall::observe(&lc(e), &e.world.run_dir, &s.input, &e.broker)
            }),
            (reconcile_heimdall::RAISE, |e, _, s| {
                reconcile_heimdall::raise(&lc(e), &s.input)
            }),
            (reconcile_heimdall::CLEAR, |e, _, s| {
                reconcile_heimdall::clear(&lc(e), &s.input)
            }),
            (reconcile_heimdall::REFRESH, |e, _, s| {
                reconcile_heimdall::raise(&lc(e), &s.input)
            }),
            (reconcile_heimdall::FALLBACK, |e, _, s| {
                reconcile_heimdall::fallback(&e.world.run_dir, &s.input)
            }),
            (reconcile_heimdall::ALARMS, |e, _, s| {
                e.heimdall_alarms(&s.input)
            }),
            (reconcile_heimdall::BROKER, |e, _, s| {
                reconcile_heimdall::broker(
                    &lc(e),
                    e.mail
                        .as_deref()
                        .cloned()
                        .ok_or_else(|| "no mail environment configured".into()),
                    &s.input,
                )
            }),
        ],
        keys: &[reconcile_heimdall::KEYS],
        build: build::<ReconcileHeimdall>,
    },
    Task {
        name: mail_reconcile::NAME,
        reads: Reads::None,
        plane: runtime::Plane::Work,
        signal: &[],
        boot: MailReconcile::boot,
        cadence_ms: cadence_ms::<MailReconcile>,
        files: mail_files,
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: None,
        effects: mail_reconcile::EFFECTS,
        runners: &[
            (mail_reconcile::OBSERVE, |e, _, s| mail_reconcile::run(e, s)),
            (mail_reconcile::NOTE, |e, _, s| mail_reconcile::run(e, s)),
            (mail_reconcile::CLOSE, |e, _, s| mail_reconcile::run(e, s)),
            (mail_reconcile::LIFT, |e, _, s| mail_reconcile::run(e, s)),
            (mail_reconcile::ANSWER, |e, _, s| mail_reconcile::run(e, s)),
            (mail_reconcile::INBOX, |e, _, s| mail_reconcile::run(e, s)),
            (mail_reconcile::MARK, |e, _, s| mail_reconcile::run(e, s)),
            (mail_reconcile::PUBLISH, |e, _, s| mail_reconcile::run(e, s)),
        ],
        keys: &[mail_reconcile::KEYS],
        build: build::<MailReconcile>,
    },
    Task {
        name: asks_verify::NAME,
        reads: Reads::Only(&["planning/", "lifecycle/"]),
        plane: runtime::Plane::Work,
        signal: &[],
        boot: AsksVerify::boot,
        cadence_ms: cadence_ms::<AsksVerify>,
        files: |_| vec![],
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: None,
        effects: asks_verify::EFFECTS,
        runners: &[
            (asks_verify::OBSERVE, |e, _, s| {
                e.watch_track(&s.input);
                asks_verify::observe(e, &e.world.ask_label)
            }),
            (asks_verify::CHECK, |e, _, s| asks_verify::run(e, s)),
            (asks_verify::CLOSE, |e, _, s| asks_verify::run(e, s)),
            (asks_verify::WITHDRAW, |e, _, s| asks_verify::run(e, s)),
        ],
        keys: &[asks_verify::KEYS],
        build: build::<AsksVerify>,
    },
    Task {
        name: incident_settle::NAME,
        reads: Reads::Looks {
            wakes: &[
                "lifecycle/",
                "planning/",
                "incidents/",
                "readiness/",
                "deliveries/",
            ],
            looks: &["locks/lifecycle/"],
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot: IncidentSettle::boot,
        cadence_ms: cadence_ms::<IncidentSettle>,
        files: release_files,
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: None,
        effects: incident_settle::EFFECTS,
        runners: &[
            (incident_settle::OBSERVE, |e, _, _| {
                incident_settle::observe(e)
            }),
            (incident_settle::CLOSE, |e, _, s| incident_settle::run(e, s)),
            (incident_settle::NOTE, |e, _, s| incident_settle::run(e, s)),
            (incident_settle::LABEL, |e, _, s| incident_settle::run(e, s)),
            (incident_settle::LOG, |e, _, s| incident_settle::run(e, s)),
        ],
        keys: &[incident_settle::KEYS],
        build: build::<IncidentSettle>,
    },
    Task {
        name: incident_alarms::NAME,
        reads: Reads::Only(&["telemetry/sections/"]),
        plane: runtime::Plane::Work,
        signal: &[incident_alarms::PAGE, incident_alarms::FLOOR_ASK],
        boot: IncidentAlarms::boot,
        cadence_ms: cadence_ms::<IncidentAlarms>,
        files: alarms_files,
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: None,
        effects: incident_alarms::EFFECTS,
        runners: &[
            (incident_alarms::OBSERVE, |e, _, _| {
                incident_alarms::observe_with(&lc(e), &e.world.run_dir, now_ms())
            }),
            (incident_alarms::PAGE, |e, _, s| {
                incident_alarms::send(&incident_alarms::Delivery::over(e)?, &s.input)
            }),
            (incident_alarms::FLOOR_ASK, |e, _, s| {
                incident_alarms::send(&incident_alarms::Delivery::over(e)?, &s.input)
            }),
            (incident_alarms::ATTEMPT, |e, _, s| {
                incident_alarms::attempt(&e.world.run_dir, &s.input)
            }),
            (incident_alarms::PUBLISH, |e, _, s| {
                incident_alarms::publish(&lc(e), &s.input)
            }),
        ],
        keys: &[incident_alarms::KEYS],
        build: build::<IncidentAlarms>,
    },
];

/// The tsd families the section row's publish reads in the store.
fn section_files(s: &crate::Settings) -> Vec<std::path::PathBuf> {
    [tsd::pass::FAMILY, "round-attribution"]
        .map(|family| tsd::family_path(&s.world.run_dir, family))
        .to_vec()
}

fn heimdall_files(s: &crate::Settings) -> Vec<std::path::PathBuf> {
    vec![s.world.run_dir.join("dwarf")]
}

fn mail_files(s: &crate::Settings) -> Vec<std::path::PathBuf> {
    mail_reconcile::watched(
        &s.world.mail,
        s.task_config
            .get(mail_reconcile::READERS_KEY)
            .map_or("", String::as_str),
    )
}

fn release_files(s: &crate::Settings) -> Vec<std::path::PathBuf> {
    s.task_config
        .get("SPIRA_RELEASES")
        .map(std::path::PathBuf::from)
        .into_iter()
        .collect()
}

fn alarms_files(s: &crate::Settings) -> Vec<std::path::PathBuf> {
    let run = &s.world.run_dir;
    vec![tsd::family_path(run, "alarm-attempt")]
}

/// Wall time in ms, for a runner whose reading is an age (the effect itself runs on the host).
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// The store client every family B runner reaches lc-serve through: the world's socket, with the
/// socket client's 5 s deadline.
pub fn lc(e: &crate::Effects) -> spira_store::lc_call::LcClient {
    spira_store::lc_call::LcClient::socket(e.world.lc_socket.clone())
}

/// The shape every task of a group shares, from `task_kernel`; the rows of `tasks::all()` stand in for the ones its checks are told.
pub mod kit {
    pub use task_kernel::kit::*;

    use crate::Settings;

    /// [`task_kernel::kit::built`] over the service's settings.
    pub fn built<T: Stub>(settings: &Settings) -> T {
        task_kernel::kit::built::<T, Settings>(settings)
    }

    pub fn build<T: Stub>(settings: &Settings) -> runtime::event::Registration {
        task_kernel::kit::build::<T, Settings>(settings)
    }

    pub fn cadence_ms<T: Stub>(settings: &Settings) -> u64 {
        task_kernel::kit::cadence_ms::<T, Settings>(settings)
    }

    /// The acceptance helpers of the kernel, with the checks that name `tasks::all()` or the routes bound to it.
    pub mod testing {
        pub use task_kernel::kit::testing::*;

        use super::Stub;
        use crate::tasks::Task;
        use crate::Settings;
        use runtime::taskrig::TaskRig;

        /// T1 against the row `tasks::all()` holds for `T`.
        pub fn t1_registered_and_boots<T: Stub>(set: &[(&str, &str)], first_ms: u64) {
            let row = crate::tasks::all()
                .find(|t| t.name == T::SPEC.name)
                .unwrap_or_else(|| panic!("{} is not a row of tasks::all()", T::SPEC.name));
            task_kernel::kit::testing::t1_registered_and_boots::<T, Settings, crate::Effects>(
                row, set, first_ms,
            );
        }

        /// T4 against the effects `tasks::routes()` runs.
        pub fn t4_runnable<T: Stub>(src: &str, sim: &[&str]) {
            let real: Vec<&str> = crate::tasks::routes().keys().copied().collect();
            task_kernel::kit::testing::t4_runnable::<T>(src, &real, sim);
        }

        fn reads_of<T: Stub>() -> Vec<&'static str> {
            crate::tasks::all()
                .find(|t| t.name == T::SPEC.name)
                .map(|t| t.reads.prefixes().to_vec())
                .unwrap_or_default()
        }

        /// [`task_kernel::kit::testing::by_wake`] over the prefixes `T`'s row reads.
        pub fn by_wake<T: Stub>(seed: u64, set: &[(&str, &str)]) -> TaskRig {
            task_kernel::kit::testing::by_wake::<T>(&reads_of::<T>(), seed, set)
        }

        pub fn rig_by_wake<T: Stub>(
            set: &[(&str, &str)],
            answer: impl Fn(&str) -> Result<String, String> + Send + Sync + 'static,
        ) -> TaskRig {
            task_kernel::kit::testing::rig_by_wake::<T>(&reads_of::<T>(), set, answer)
        }

        pub fn row_rig(row: &Task, s: &Settings) -> TaskRig {
            task_kernel::kit::testing::row_rig(row, s, crate::waking)
        }

        pub fn row_rig_answering(
            row: &Task,
            s: &Settings,
            answer: impl Fn(&str) -> String + Clone + Send + Sync + 'static,
        ) -> TaskRig {
            task_kernel::kit::testing::row_rig_answering(row, s, crate::waking, answer)
        }
    }

    #[cfg(test)]
    mod tests {
        use runtime::event::*;
        use super::testing::{self, boots_by_period, fired_at, handler, row_rig_answering};
        use super::*;
        use crate::tasks::Task;
        use runtime::taskrig::TaskRig;

        /// `ReconcileSection` with a row's ask for a `Due` planted on it.
        struct Planted(crate::tasks::b::reconcile_section::ReconcileSection);

        impl Handler for Planted {
            fn interests(&self) -> &[EventKindTag] {
                self.0.interests()
            }
            fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
                handle(self, ctx, view, ev)
            }
        }

        impl Stub for Planted {
            type Snapshot =
                <crate::tasks::b::reconcile_section::ReconcileSection as Stub>::Snapshot;
            type Carry = <crate::tasks::b::reconcile_section::ReconcileSection as Stub>::Carry;
            const SPEC: Spec = <crate::tasks::b::reconcile_section::ReconcileSection as Stub>::SPEC;
            const ROWS: &'static [runtime::rows::Part] =
                <crate::tasks::b::reconcile_section::ReconcileSection as Stub>::ROWS;
            fn from_cfg(get: &dyn Fn(&str) -> Result<String, String>) -> Result<Self, String> {
                crate::tasks::b::reconcile_section::ReconcileSection::from_cfg(get).map(Planted)
            }
            fn cadence(&self) -> &Cadence {
                self.0.cadence()
            }
            fn cfg(&self) -> &Cfg {
                self.0.cfg()
            }
            fn decide(
                cfg: &Cfg,
                carry: &Self::Carry,
                input: &Input<Self::Snapshot>,
                now_ms: u64,
            ) -> Decision<Self::Carry> {
                crate::tasks::b::reconcile_section::ReconcileSection::decide(
                    cfg, carry, input, now_ms,
                )
            }
            fn catch_up(_: &Self::Carry, _: u64, _: &Cadence) -> Option<String> {
                None
            }
            fn due_after(_: &Cfg, _: &Self::Carry, _: &Self::Snapshot, now_ms: u64) -> Option<u64> {
                Some(now_ms + 7_000)
            }
        }

        #[test_id(t1n9w88)]
        #[test]
        fn a_row_with_no_period_boots_with_no_tick_because_time_passed() {
            use crate::tasks::b::reconcile_section::{ReconcileSection, CADENCE_KEY};
            let set = [(CADENCE_KEY, "60")];
            let rig = boots_by_period::<ReconcileSection>(false, &set, 60_000);
            assert_eq!(
                rig.requested()
                    .iter()
                    .filter(|q| q.name == ReconcileSection::SPEC.probe)
                    .count(),
                1,
                "the boot observed once and an hour of the clock alone asked for no more"
            );
        }

        #[test_id(t6o7sap)]
        #[test]
        fn a_row_asking_for_a_due_after_an_observe_runs_its_tick_at_that_time() {
            use crate::tasks::b::reconcile_section::CADENCE_KEY;
            let set = [(CADENCE_KEY, "60")];
            let registration = handler::<Planted>(&set)
                .registration()
                .with_wake(runtime::Wake {
                    period_ms: Some(60_000),
                    ..Default::default()
                });
            let mut r = TaskRig::new(1, registration)
                .unwrap()
                .with_sweep()
                .double(Planted::SPEC.probe, |_| {
                    Ok(r#"{"published":false,"reason":"x"}"#.into())
                });
            let (_, stream, kind) = boot::<Planted>();
            r.tick(stream, kind).unwrap();
            assert_eq!(fired_at::<Planted>(&r), [0]);
            r.advance(6_999).unwrap();
            assert_eq!(fired_at::<Planted>(&r), [0], "the due is not early");
            r.advance(1).unwrap();
            assert_eq!(
                fired_at::<Planted>(&r),
                [0, 7_000],
                "the answer's due ran the tick at its time, before the own-tick timer"
            );
        }

        fn b_rows() -> Vec<&'static Task> {
            super::super::TASKS.iter().collect()
        }

        /// Runs by any wake but the clock's.
        fn runs(e: &runtime::Engine) -> u64 {
            e.status()
                .tasks
                .iter()
                .flat_map(|t| {
                    t.runs_by_wake
                        .iter()
                        .filter(|(wake, _)| *wake != "timer")
                        .map(|(_, n)| n)
                })
                .sum()
        }

        /// What each row's observe answers on a quiet host: a snapshot its `decide` reads and acts on nothing.
        fn quiet(effect: &str) -> &'static str {
            use crate::tasks::b::*;
            match effect {
                reconcile_section::PUBLISH => {
                    r#"{"published":false,"reason":"unchanged within 5m"}"#
                }
                reconcile_content::OBSERVE => r#"{"pass":"head","through_seq":null}"#,
                reconcile_heimdall::OBSERVE => r#"{"db_reachable":true,"sentinel":{"armed":true}}"#,
                mail_reconcile::OBSERVE => r#"{"replies":[],"unread":{}}"#,
                asks_verify::OBSERVE => r#"{"asks":[]}"#,
                incident_settle::OBSERVE => r#"{"incidents":[]}"#,
                _ => "",
            }
        }

        #[test_id(ts3cflr)]
        #[test]
        fn every_quiet_answer_is_a_snapshot_its_row_reads() {
            use crate::tasks::b::*;
            fn reads<S: serde::de::DeserializeOwned>(effect: &str) {
                serde_json::from_str::<S>(quiet(effect))
                    .unwrap_or_else(|e| panic!("{effect}: {e}"));
            }
            reads::<reconcile_section::Snapshot>(reconcile_section::PUBLISH);
            reads::<reconcile_content::Snapshot>(reconcile_content::OBSERVE);
            reads::<reconcile_heimdall::Snapshot>(reconcile_heimdall::OBSERVE);
            reads::<mail_reconcile::Snapshot>(mail_reconcile::OBSERVE);
            reads::<asks_verify::Snapshot>(asks_verify::OBSERVE);
            reads::<incident_settle::Snapshot>(incident_settle::OBSERVE);
        }

        #[test_id(twncrnt)]
        #[test]
        fn an_idle_hour_of_family_b_runs_none_of_its_observes() {
            use runtime::Executor;
            let s = crate::settings::fixture();
            // `incident.alarms` owes its section a republish deadline; its own tests cover its idle hour.
            let rows: Vec<&Task> = b_rows()
                .into_iter()
                .filter(|row| row.name != crate::tasks::b::incident_alarms::NAME)
                .collect();
            let regs: Vec<runtime::Registration> = rows
                .iter()
                .map(|row| crate::waking(row, &s, (row.build)(&s)))
                .collect();
            let clock = runtime::ports::VirtualClock::new(0);
            let changes = std::sync::Arc::new(runtime::changes::ScriptedChanges::default());
            let mut e = runtime::Engine::open(
                runtime::MemJournal::new(),
                std::sync::Arc::new(clock.clone()),
                regs,
                1,
            )
            .unwrap()
            .with_sweep(60_000, changes.clone());
            changes.set(1);
            for row in &rows {
                assert!(row.period.is_none(), "{} has a period", row.name);
                let (_, stream, kind) = (row.boot)();
                e.start(stream, kind);
            }
            let mut asked = 0;
            let answer = |e: &mut runtime::Engine, asked: &mut u64| {
                for p in e.pending_effects() {
                    *asked += 1;
                    e.complete(
                        &p.key,
                        runtime::Outcome::Succeeded(quiet(&p.spec.name).into()),
                    )
                    .unwrap();
                }
                e.run_until_idle().unwrap();
            };
            e.run_until_idle().unwrap();
            answer(&mut e, &mut asked);
            assert!(
                asked > 0,
                "the boot ticks asked for nothing, so the quiet below proves nothing"
            );
            let before = runs(&e);
            asked = 0;
            for _ in 0..61 {
                clock.advance(60_000);
                e.run_until_idle().unwrap();
                answer(&mut e, &mut asked);
            }
            assert_eq!(
                (asked, runs(&e)),
                (0, before),
                "a family b row ran in an idle hour"
            );
        }

        #[test_id(txeq55t)]
        #[test]
        fn every_declared_cause_of_a_family_b_row_wakes_it_once() {
            let s = crate::settings::fixture();
            for row in b_rows() {
                let causes: Vec<(String, bool)> = row
                    .reads
                    .prefixes()
                    .iter()
                    .map(|p| (format!("{p}x"), false))
                    .chain(
                        (row.files)(&s)
                            .iter()
                            .map(|f| (f.display().to_string(), true)),
                    )
                    .collect();
                for (cause, is_file) in causes {
                    let mut r = row_rig_answering(row, &s, |effect| quiet(effect).into());
                    let before = runs(r.engine());
                    if is_file {
                        r.deliver_files(&[&cause]).unwrap();
                    } else {
                        testing::store_moved(&mut r, 5, &cause);
                    }
                    r.advance((row.cadence_ms)(&s) * 2).unwrap();
                    assert_eq!(
                        runs(r.engine()) - before,
                        1,
                        "{}: {cause} must wake the row exactly once",
                        row.name
                    );
                }
            }
        }

        /// Every family-B and family-C row (both build through this kit) builds from the
        /// `Settings` it is handed, with no config door resolved: a planted value there is the
        /// value pinned, and a key the settings lack refuses the build.
        #[test_id(t08phlq)]
        #[test]
        fn built_reads_the_settings_it_is_given_not_the_process_config() {
            use crate::tasks::b::reconcile_section::{ReconcileSection, CADENCE_KEY};
            let mut s = crate::settings::fixture();
            s.task_config.insert(CADENCE_KEY.into(), "4242".into());
            let t = built::<ReconcileSection>(&s);
            assert_eq!(
                t.cfg()[CADENCE_KEY],
                "4242",
                "the row pins what the settings hold"
            );
            assert_eq!(cadence_ms::<ReconcileSection>(&s), 4_242_000);
            for row in crate::tasks::b::TASKS.iter().chain(crate::tasks::c::TASKS) {
                let _ = (row.build)(&s);
                let _ = (row.cadence_ms)(&s);
            }
            s.task_config.remove(CADENCE_KEY);
            assert!(
                std::panic::catch_unwind(|| built::<ReconcileSection>(&s)).is_err(),
                "a key the settings lack refuses"
            );
        }
    }
}
