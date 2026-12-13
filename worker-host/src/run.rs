//! One effect, run whole: the runner each task ran in the scheduler, with the store calls and
//! in-runner refusals it made there.

use deciders::{
    duties, incident_file, intake_filings, trigger_groom, trigger_mimir, trigger_warden,
};
use runtime::ports::Clock;
use runtime::units;

use crate::acts;
use crate::broker_exec;
use crate::persona_ops;
use crate::sentinel_call;

use crate::env::Env;

/// One effect's runner: the environment and the request's input in, the reply out.
pub type Runner = fn(&Env, &str) -> Result<String, String>;

fn unit(env: &Env, name: &str, input: &str) -> Result<String, String> {
    units::effect(env.units()?, name, input)
}

/// Every effect the program runs, by name.
pub const TABLE: &[(&str, Runner)] = &[
    (units::UNIT_START, |env, input| {
        unit(env, units::UNIT_START, input)
    }),
    (units::UNIT_STOP, |env, input| {
        unit(env, units::UNIT_STOP, input)
    }),
    (units::UNIT_RESTART, |env, input| {
        unit(env, units::UNIT_RESTART, input)
    }),
    (units::UNIT_FACTS, |env, input| {
        unit(env, units::UNIT_FACTS, input)
    }),
    (units::UNIT_LIVE_DWARVES, |env, input| {
        unit(env, units::UNIT_LIVE_DWARVES, input)
    }),
    (units::UNIT_LIVE_ROUNDS, |env, input| {
        unit(env, units::UNIT_LIVE_ROUNDS, input)
    }),
    (units::UNIT_START_INSTALLED, |env, input| {
        unit(env, units::UNIT_START_INSTALLED, input)
    }),
    (sentinel_call::UNIT_START, |env, input| {
        sentinel_call::unit_start(&*env.calling, env.units()?, input)
    }),
    (sentinel_call::PREEMPT, |env, input| {
        sentinel_call::preempt(&env.run_dir, env.units()?, env.calling.attempts(), input)
    }),
    (sentinel_call::OBSERVE, |env, input| {
        sentinel_call::observe(env, input)
    }),
    (sentinel_call::PREEMPT_LOG, |env, input| {
        sentinel_call::preempt_log(env, input)
    }),
    (sentinel_call::METRIC, |env, input| {
        sentinel_call::metric(env, input)
    }),
    (sentinel_call::HOLD_LIFT, |env, input| {
        sentinel_call::hold_lift(env, input)
    }),
    (acts::CONTENT_LABEL, |env, input| {
        acts::content_label(&env.site(), input)
    }),
    (acts::RECOMPUTE_BLOCKED, |_env, _input| {
        acts::recompute_blocked()
    }),
    (acts::STOP_HOLDER, |env, input| {
        acts::stop_holder(&env.site(), input)
    }),
    (acts::STOP_DOOMED, |env, input| {
        acts::stop_doomed(&env.site(), input)
    }),
    (acts::LANDING_START, |env, input| {
        acts::landing_start(&env.site(), input)
    }),
    (acts::PILGRIMAGE_CLOSE, |env, input| {
        acts::pilgrimage_close(&env.site(), input)
    }),
    (acts::ASK, |_env, input| acts::ask(input)),
    (acts::INCIDENT_EVENT, |_env, input| {
        acts::incident_event(input)
    }),
    (acts::REFLECT, |env, input| {
        acts::reflect(&env.site(), input)
    }),
    (acts::ALARM, |env, input| acts::alarm(&env.site(), input)),
    (acts::THROTTLE, |env, input| {
        acts::throttle(&env.site(), input)
    }),
    (acts::CONDITION, |env, input| {
        acts::condition(&env.site(), input)
    }),
    (acts::UNIT_RESTART, |env, input| {
        acts::unit_restart(&env.site(), input)
    }),
    (acts::SCCACHE_NOTE, |env, input| {
        acts::sccache_note(&env.site(), input)
    }),
    (acts::DEPLOY, |env, input| acts::deploy(&env.site(), input)),
    (acts::HOST_SECTION, |env, _input| {
        acts::host_section(&env.site())
    }),
    (persona_ops::OBSERVE, |env, input| {
        persona_ops::run_observe(&env.place(), input)
    }),
    (persona_ops::INTAKE_INSTALL, |_env, input| {
        persona_ops::run_intake_install(input)
    }),
    (persona_ops::BRIEF, |env, input| {
        persona_ops::run_brief(&env.place(), input)
    }),
    (persona_ops::LEDGER, |env, input| {
        persona_ops::run_ledger(&env.place(), input)
    }),
    (persona_ops::CLEANUP, |env, input| {
        persona_ops::run_cleanup(&env.place(), input)
    }),
    (deciders::broker_exec::RUN, |env, input| {
        broker_exec::run(&env.lc_socket, input, &*env.exec)
    }),
    (deciders::asks_verify::CHECK, crate::asks_verify::check),
    (deciders::asks_verify::CLOSE, crate::asks_verify::close),
    (
        deciders::asks_verify::WITHDRAW,
        crate::asks_verify::withdraw,
    ),
    (
        deciders::content_close::OBSERVE,
        crate::content_close::observe,
    ),
    (deciders::content_close::CLOSE, crate::content_close::close),
    (deciders::watch_mend::OBSERVE, |env, _| {
        crate::watch_mend::observe(&env.run_dir)
    }),
    (deciders::watch_mend::LOG_APPEND, |env, input| {
        crate::watch_mend::log_append(&env.run_dir, input)
    }),
    (deciders::watch_mend::LIFT_STOP, |env, input| {
        crate::watch_mend::lift_stop(&env.run_dir, &|stop| env.dial.say_stop(stop), input)
    }),
    (deciders::overrides::APPLY, |env, _input| {
        crate::overrides::apply(&env.overrides_dir, &env.overrides_held)
    }),
    (deciders::watch_store_unit::OBSERVE, |env, _input| {
        crate::store_unit::observe(env.units.as_deref())
    }),
    (deciders::watch_off_box::OBSERVE, |env, _input| {
        crate::off_box::observe(&env.run_dir)
    }),
    (deciders::watch_dwarf_usage::SAMPLE, |env, _input| {
        crate::dwarf_usage::sample(&env.usage_roots, env.metrics_endpoint.as_deref())
    }),
    (deciders::watch_unit_usage::SAMPLE, |env, _input| {
        crate::unit_usage::sample(
            &env.usage_roots,
            env.metrics_endpoint.as_deref(),
            &env.unit_usage,
        )
    }),
    (deciders::watch_backup_age::OBSERVE, |_env, _input| {
        crate::backup_age::observe()
    }),
    (deciders::incident_alarms::OBSERVE, |env, _input| {
        crate::incident_alarms::observe(&env.run_dir, crate::ProgramClock.now_ms())
    }),
    (deciders::incident_alarms::ATTEMPT, |env, input| {
        crate::incident_alarms::attempt(&env.run_dir, input)
    }),
    (deciders::incident_settle::OBSERVE, |env, input| {
        crate::incident_settle::observe(env, input)
    }),
    (deciders::incident_settle::LOG, |env, input| {
        crate::incident_settle::log(env, input)
    }),
    (deciders::incident_probe::OBSERVE, |_env, _input| {
        crate::incident_probe::observe()
    }),
    (deciders::design_asks::OBSERVE, |env, input| {
        crate::design_pages::observe(&env.wiki, &env.mail, &env.run_dir, input)
    }),
    (deciders::writer_grants::OBSERVE, |env, _input| {
        crate::writer_grants::activating(&env.run_dir)
    }),
    (deciders::bead_sweep::OBSERVE, |env, _input| {
        crate::bead_sweep::Sweep(&env.sweep_world()?).sweep_files()
    }),
    (deciders::bead_sweep::REPAIR, |env, input| {
        crate::bead_sweep::Sweep(&env.sweep_world()?).sweep_repair(input)
    }),
    (deciders::hold_sweep::OBSERVE, |env, _input| {
        crate::hold_sweep::Hold(&env.world()).hold_sweep_observe()
    }),
    (deciders::hold_sweep::START, |env, input| {
        crate::hold_sweep::Hold(&env.world()).hold_sweep_start(input)
    }),
    (deciders::hold_sweep::CASE, |env, input| {
        crate::hold_sweep::Hold(&env.world()).hold_sweep_case(input)
    }),
    (deciders::hold_sweep::FILE, |env, input| {
        crate::hold_sweep::Hold(&env.world()).hold_sweep_file(input)
    }),
    (deciders::hold_sweep::RECORD, |env, input| {
        crate::hold_sweep::Hold(&env.world()).hold_sweep_record(input)
    }),
    (deciders::flow_watch::OBSERVE, |env, input| {
        crate::flow_watch::Flow(&env.flow_world()?).flow_snapshot(input)
    }),
    (deciders::flow_watch::STATUS, |env, input| {
        crate::flow_watch::Flow(&env.flow_world()?).flow_status(input)
    }),
    (intake_filings::OBSERVE, |env, input| {
        crate::filings::observe(&*env.filings, input)
    }),
    (intake_filings::FILE, |env, input| {
        crate::filings::file(&*env.filings, input)
    }),
    (intake_filings::APPEND, |env, input| {
        crate::filings::append(&*env.filings, input)
    }),
    (intake_filings::ACK, |env, input| {
        crate::filings::ack(&*env.filings, input)
    }),
    (incident_file::OBSERVE, |_env, input| {
        crate::incident_file::observe(input)
    }),
    (incident_file::RUN, |env, input| {
        crate::incident_file::run(&env.lc_socket, input)
    }),
    (duties::RELEASE, |env, input| {
        let ask: duties::ReleaseAsk = serde_json::from_str(input)
            .map_err(|e| format!("{}: bad input: {e}", duties::RELEASE))?;
        let repo = spira_config::repos::root_in_map(&env.repo_map, &env.home_repo)?;
        crate::duties_release::release(
            &ask,
            &crate::duties_release::Disk {
                releases: ask.releases.clone().into(),
                repo: repo.into(),
                git: task_kernel::git_read::git_ok,
            },
        )
    }),
    (trigger_groom::OBSERVE, |env, input| {
        crate::triggers::groom_observe(&env.triggers(), input)
    }),
    (trigger_groom::FILE, |env, input| {
        crate::triggers::file(&env.triggers(), input, crate::triggers::guard)
    }),
    (trigger_mimir::OBSERVE, |env, input| {
        crate::triggers::mimir_observe(&env.triggers(), input)
    }),
    (trigger_mimir::FILE, |env, input| {
        crate::triggers::file(&env.triggers(), input, crate::triggers::guard)
    }),
    (trigger_warden::OBSERVE, |env, input| {
        crate::triggers::warden_observe(&env.triggers(), input)
    }),
    (trigger_warden::FILE, |env, input| {
        crate::triggers::file(&env.triggers(), input, crate::triggers::warden_guard)
    }),
];

/// The effect `name` on `input`; an effect the program does not run is refused by name.
pub fn run(env: &Env, name: &str, input: &str) -> Result<String, String> {
    match TABLE.iter().find(|(n, _)| *n == name) {
        Some((_, runner)) => runner(env, input),
        None => Err(format!("{} runs no effect {name:?}", crate::NAME)),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};

    use crate::attempts::Attempts;
    use runtime::units::{UnitFacts, UnitHandle, UnitProps, UnitSpec, Units};
    use sentinel_call::{Calling, Capacity};

    use super::*;

    /// A unit manager that records each start and answers every other call.
    #[derive(Default)]
    struct Started(Mutex<Vec<(UnitSpec, UnitProps)>>);

    impl Started {
        fn all(&self) -> Vec<(UnitSpec, UnitProps)> {
            self.0.lock().unwrap().clone()
        }
    }

    impl Units for Started {
        fn start(&self, spec: &UnitSpec) -> runtime::Result<UnitHandle> {
            self.start_with(spec, &UnitProps::default())
        }
        fn start_with(&self, spec: &UnitSpec, props: &UnitProps) -> runtime::Result<UnitHandle> {
            self.0.lock().unwrap().push((spec.clone(), props.clone()));
            Ok(UnitHandle::of(&spec.task, &spec.key)?)
        }
        fn stop(&self, _: &UnitHandle) -> runtime::Result<()> {
            Ok(())
        }
        fn restart(&self, _: &UnitHandle) -> runtime::Result<()> {
            Ok(())
        }
        fn facts(&self, h: &UnitHandle) -> runtime::Result<UnitFacts> {
            Err(runtime::RuntimeError::new(format!(
                "no facts for {}",
                h.name
            )))
        }
    }

    struct NoProc;

    impl runtime::ports::Proc for NoProc {
        fn run(
            &self,
            spec: &runtime::ports::ProcSpec,
        ) -> Result<runtime::ports::ProcOutput, String> {
            Err(format!(
                "a unit test starts no program, asked for {}",
                spec.prog
            ))
        }
    }

    /// The process reads of a dwarf's start, with the account's capacity clear.
    struct Calls {
        run: PathBuf,
        home: PathBuf,
        attempts: Reserving,
    }

    /// Attempts held in memory: what a start reserves and marks.
    #[derive(Default)]
    struct Reserving(Mutex<Vec<(String, String)>>);

    impl Attempts for Reserving {
        fn reserve(&self, _: &str, _: &str, slot: &str) -> Result<String, String> {
            let mut held = self.0.lock().unwrap();
            let id = format!("at-{}", held.len() + 1);
            held.push((id.clone(), slot.to_string()));
            Ok(id)
        }
        fn started(&self, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn running(&self, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn cancel(&self, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn settle(&self, _: &str, _: &str, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn awaiting(&self, _: &str, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn open(&self) -> Result<Vec<crate::attempts::Attempt>, String> {
            Ok(vec![])
        }
    }

    impl Calling for Calls {
        fn attempts(&self) -> &dyn Attempts {
            &self.attempts
        }
        fn run_dir(&self) -> &Path {
            &self.run
        }
        fn skew(&self) -> Option<String> {
            None
        }
        fn capacity(&self, _: &str) -> Capacity {
            Capacity::Clear
        }
        fn home(&self) -> Result<PathBuf, String> {
            Ok(self.home.clone())
        }
        fn dwarf(&self) -> Result<String, String> {
            Ok("rel/bin/dwarf".into())
        }
        fn unit_env(&self) -> Result<Vec<(String, String)>, String> {
            Ok(vec![("SPIRA_RELEASE".into(), "rel".into())])
        }
        fn cpu_weight(&self) -> Result<u64, String> {
            Ok(30)
        }
        fn stop_post(&self) -> Result<Vec<String>, String> {
            Ok(vec!["rel/bin/testenv".into(), "session-reap".into()])
        }
        fn recorder(&self) -> Result<String, String> {
            Ok("rel/bin/worker-host".into())
        }
    }

    /// Each host's outbox, by file name and text, and the filings acknowledged so far.
    #[derive(Default)]
    struct Outboxes {
        files: BTreeMap<String, String>,
        acked: Arc<Mutex<Vec<String>>>,
    }

    impl filings_collect::World for Outboxes {
        fn list(&self, _: &filings_collect::Host) -> Result<Vec<String>, String> {
            Ok(self.files.keys().cloned().collect())
        }
        fn read(&self, _: &filings_collect::Host, name: &str) -> Result<String, String> {
            self.files.get(name).cloned().ok_or(format!("no {name}"))
        }
        fn ack(&self, h: &filings_collect::Host, name: &str) -> Result<(), String> {
            self.acked
                .lock()
                .unwrap()
                .push(format!("{}/{name}", h.name));
            Ok(())
        }
        fn file(&self, _: &filings_collect::Filing, _: &str) -> Result<String, String> {
            unreachable!("filing is the scheduler's store write")
        }
        fn append(&self, _: &str, _: &str, _: &str) -> Result<(), String> {
            unreachable!("appending is the scheduler's store write")
        }
    }

    fn env(root: &Path, units: &Arc<Started>) -> Env {
        let (run, home) = (root.join("run"), root.join("home"));
        std::fs::create_dir_all(&run).unwrap();
        std::fs::create_dir_all(home.join("runes")).unwrap();
        std::fs::write(
            home.join("runes/builder.rune"),
            "RUNE_NAME=builder\nRUNE_TIMEOUT_SECONDS=1800\n",
        )
        .unwrap();
        Env {
            run_dir: run.clone(),
            lc_socket: root.join("no-store.sock"),
            overrides_dir: root.join("overrides"),
            units: Some(units.clone()),
            proc: Arc::new(NoProc),
            calling: Box::new(Calls {
                run: run.clone(),
                home,
                attempts: Reserving::default(),
            }),
            exec: Box::new(|_, _| unreachable!("no work request is run here")),
            overrides_held: Default::default(),
            dial: runtime_host::dial::Dial::configured(),
            wiki: root.join("wiki"),
            mail: root.join("mail"),
            ask_label: "ask".into(),
            metrics_endpoint: None,
            usage_roots: runtime::usage::Roots {
                cgroup: root.join("cgroup"),
                proc_dir: root.join("proc"),
                sys: root.join("sys"),
                run_dir: run.clone(),
                bases: vec![],
                tmp: root.join("tmp"),
            },
            unit_usage: Default::default(),
            filings: Box::new(Outboxes::default()),
            repo_map: root.join("registry"),
            home_repo: "home".into(),
        }
    }

    const START: &str = r#"{"rune":"builder","key":"builder-7-1","require_express":true}"#;

    #[test_id(tosuznc)]
    #[test]
    fn a_unit_start_starts_the_unit_it_is_handed_on_the_unit_manager() {
        let root = testkit::TempDir::new("host-unit-start");
        let units = Arc::new(Started::default());
        let spec = r#"{"task":"gate.worker","key":"k1","argv":["leg"],"env":[],"cwd":null}"#;
        let said = run(&env(root.path(), &units), units::UNIT_START, spec).unwrap();
        assert_eq!(
            serde_json::from_str::<UnitHandle>(&said).unwrap(),
            UnitHandle::of("gate.worker", "k1").unwrap()
        );
        let started = units.all();
        assert_eq!(started.len(), 1);
        assert_eq!(started[0].0.argv, ["leg"]);
    }

    #[test_id(tp87wkw)]
    #[test]
    fn a_dwarf_start_in_a_halted_world_is_refused_and_starts_nothing() {
        let root = testkit::TempDir::new("host-halted");
        let units = Arc::new(Started::default());
        let e = env(root.path(), &units);
        std::fs::write(e.run_dir.join("world.halted"), "").unwrap();
        let why = run(&e, sentinel_call::UNIT_START, START).unwrap_err();
        assert!(why.contains("the world is Halted — not calling"), "{why}");
        assert!(units.all().is_empty());
    }

    #[test_id(tarxqgq)]
    #[test]
    fn a_dwarf_start_starts_exactly_one_unit_with_the_spec_the_call_builds() {
        let root = testkit::TempDir::new("host-dwarf-start");
        let units = Arc::new(Started::default());
        let e = env(root.path(), &units);
        run(&e, sentinel_call::UNIT_START, START).unwrap();
        let home = root.path().join("home").to_string_lossy().into_owned();
        let unit = UnitSpec {
            task: sentinel_call::NAME.into(),
            key: "builder-7-1".into(),
            argv: vec![
                "rel/bin/dwarf".into(),
                "--home".into(),
                home,
                "builder".into(),
            ],
            env: vec![
                ("SPIRA_RELEASE".into(), "rel".into()),
                ("SPIRA_REQUIRE_EXPRESS".into(), "1".into()),
                (sentinel_call::ATTEMPT_ENV.into(), "at-1".into()),
            ],
            cwd: None,
        };
        let props = UnitProps {
            exec_stop_post: vec![
                vec![
                    "rel/bin/worker-host".into(),
                    "record-exit".into(),
                    root.path()
                        .join("run/attempt-exits/at-1")
                        .display()
                        .to_string(),
                ],
                vec!["rel/bin/testenv".into(), "session-reap".into()],
            ],
            ..units::dwarf_props("1800", 30).unwrap()
        };
        assert_eq!(units.all(), [(unit, props)]);
    }

    #[test_id(ta05qlt)]
    #[test]
    fn a_hold_lifted_twice_is_written_once_and_the_second_lift_says_it_already_was() {
        let root = testkit::TempDir::new("host-hold");
        let units = Arc::new(Started::default());
        let e = env(root.path(), &units);
        let hold = spira_config::holds::Hold {
            id: "h1".into(),
            placed_by: "t".into(),
            placed_at_ms: 1,
            bead: "b".into(),
            release: spira_config::holds::Release::PressureClear,
        };
        spira_config::holds::place(&e.run_dir, &hold).unwrap();
        let input = serde_json::json!({ "id": "h1", "band": {
            "cpu": 0.1, "io": 0.1, "cpu_over": false, "io_over": false, "at": 5
        }, "at_ms": 5_000 })
        .to_string();
        let first = run(&e, sentinel_call::HOLD_LIFT, &input).unwrap();
        assert!(first.starts_with("lifted h1"), "{first}");
        let again = run(&e, sentinel_call::HOLD_LIFT, &input).unwrap();
        assert!(again.starts_with("h1 was already lifted"), "{again}");
        assert!(spira_config::holds::standing(&e.run_dir)
            .unwrap()
            .is_empty());
    }

    fn filing(class: &str, action: &str) -> String {
        serde_json::json!({
            "class": class, "action": action, "repo": "r", "title": "t", "body": "b"
        })
        .to_string()
    }

    // not a path: a filing host's home on its own machine, never opened here
    const HOSTS: &str = "h=ssh-h:/srv/h";

    #[test_id(tt90822)]
    #[test]
    fn a_filings_observe_answers_each_listed_filing_parsed_and_each_carried_bead_open_or_not() {
        let root = testkit::TempDir::new("host-filings");
        let units = Arc::new(Started::default());
        let mut e = env(root.path(), &units);
        e.filings = Box::new(Outboxes {
            files: [
                ("a.json".to_string(), filing("lint", "open")),
                ("b.json".to_string(), filing("perf", "append")),
            ]
            .into(),
            ..Default::default()
        });
        let input = intake_filings::ObserveInput {
            config: [("SPIRA_FILINGS_HOSTS".to_string(), HOSTS.to_string())].into(),
            skip: Default::default(),
        };
        let said = run(
            &e,
            intake_filings::OBSERVE,
            &serde_json::to_string(&input).unwrap(),
        )
        .unwrap();
        let filed = |class: &str, action: &str| intake_filings::Filing {
            class: class.into(),
            action: action.into(),
            repo: "r".into(),
            title: "t".into(),
            body: "b".into(),
        };
        let snap: intake_filings::Snapshot = serde_json::from_str(&said).unwrap();
        assert_eq!(
            snap,
            intake_filings::Snapshot {
                hosts: vec![intake_filings::Host {
                    name: "h".into(),
                    ssh: "ssh-h".into(),
                    home: HOSTS.rsplit(':').next().unwrap().into(),
                }],
                outbox: [(
                    "h".to_string(),
                    Ok(vec![
                        intake_filings::Outboxed {
                            name: "a.json".into(),
                            filing: Ok(filed("lint", "open")),
                        },
                        intake_filings::Outboxed {
                            name: "b.json".into(),
                            filing: Ok(filed("perf", "append")),
                        },
                    ])
                )]
                .into(),
            }
        );
    }

    #[test_id(t4bqhqe)]
    #[test]
    fn a_filings_ack_moves_the_named_filing_through_the_outbox_port_and_answers_where_it_was() {
        let root = testkit::TempDir::new("host-filings-ack");
        let units = Arc::new(Started::default());
        let mut e = env(root.path(), &units);
        let acked = Arc::new(Mutex::new(vec![]));
        e.filings = Box::new(Outboxes {
            acked: acked.clone(),
            ..Default::default()
        });
        let ack = intake_filings::Ack {
            host: intake_filings::Host {
                name: "h".into(),
                ssh: "ssh-h".into(),
                home: HOSTS.rsplit(':').next().unwrap().into(),
            },
            name: "a.json".into(),
        };
        let said = run(
            &e,
            intake_filings::ACK,
            &serde_json::to_string(&ack).unwrap(),
        )
        .unwrap();
        assert_eq!(said, "h/a.json");
        assert_eq!(*acked.lock().unwrap(), ["h/a.json"]);
    }

    /// The user manager's cgroup under `root`, its CPU counter at `usec`.
    fn manager_at(root: &Path, usec: u64) {
        let manager = root.join("cgroup/user.slice/user@7.service");
        std::fs::create_dir_all(&manager).unwrap();
        std::fs::write(manager.join("cpu.stat"), format!("usage_usec {usec}\n")).unwrap();
        std::fs::create_dir_all(root.join("proc/self")).unwrap();
        std::fs::write(
            root.join("proc/self/cgroup"),
            "0::/user.slice/user@7.service/app.slice/spira.service\n",
        )
        .unwrap();
    }

    #[test_id(tqrjwlo)]
    #[test]
    fn a_second_unit_sample_adds_the_increase_over_the_counters_the_first_left_in_the_program() {
        let root = testkit::TempDir::new("host-unit-usage");
        let units = Arc::new(Started::default());
        let e = env(root.path(), &units);
        manager_at(root.path(), 1_000_000);
        let first = run(&e, deciders::watch_unit_usage::SAMPLE, "").unwrap_err();
        assert!(
            first.contains("metrics endpoint is not configured"),
            "{first}"
        );
        manager_at(root.path(), 4_000_000);
        run(&e, deciders::watch_unit_usage::SAMPLE, "").unwrap_err();
        let series = e
            .unit_usage
            .lock()
            .unwrap()
            .series(std::time::SystemTime::UNIX_EPOCH);
        let total = series
            .iter()
            .find(|s| {
                s.name == crate::unit_usage::CPU_SECONDS
                    && s.labels.iter().any(|(k, v)| k == "class" && v == "_total")
            })
            .unwrap();
        assert_eq!(total.value, 3.0);
    }

    #[test_id(tw6wg5k)]
    #[test]
    fn a_design_asks_observe_reads_the_wiki_the_program_was_given() {
        let root = testkit::TempDir::new("host-design-asks");
        let units = Arc::new(Started::default());
        let e = env(root.path(), &units);
        let said = run(&e, deciders::design_asks::OBSERVE, "").unwrap();
        let snap: deciders::design_asks::Observed = serde_json::from_str(&said).unwrap();
        let why = snap.failure.unwrap();
        let projects = e.wiki.join("wiki/projects");
        assert!(
            why.contains(&format!("{} is not a directory", projects.display())),
            "{why}"
        );
    }

    #[test_id(tm6hq1o)]
    #[test]
    fn the_effects_the_declaration_names_are_the_table_and_any_other_is_refused_by_name() {
        let root = testkit::TempDir::new("host-declared");
        let declared = runtime::programs::declared(&testkit::manifest_dir().join("..")).unwrap();
        let ours = declared.iter().find(|d| d.program == crate::NAME).unwrap();
        let mut named: Vec<&str> = ours.effects.iter().map(String::as_str).collect();
        let mut table: Vec<&str> = TABLE.iter().map(|(n, _)| *n).collect();
        named.sort_unstable();
        table.sort_unstable();
        assert_eq!(named, table);
        let units = Arc::new(Started::default());
        let other = run(&env(root.path(), &units), "lifecycle.section.close", "").unwrap_err();
        assert!(other.contains("runs no effect"), "{other}");
    }
}
