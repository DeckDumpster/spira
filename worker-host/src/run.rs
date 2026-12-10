//! One effect, run whole: the runner each task ran in the scheduler, with the store calls and
//! in-runner refusals it made there.

use runtime::units;
use runtime_watchers::wiki_git;
use tasks_alert::watch_store_unit;
use tasks_intake::persona_ops;
use tasks_reconcile::asks_verify;
use tasks_sentinel::sentinel_call;
use tasks_watch::broker_exec;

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
    (units::UNIT_START_INSTALLED, |env, input| {
        unit(env, units::UNIT_START_INSTALLED, input)
    }),
    (sentinel_call::UNIT_START, |env, input| {
        sentinel_call::unit_start(&*env.calling, env.units()?, input)
    }),
    (sentinel_call::PREEMPT, |env, input| {
        sentinel_call::preempt(&env.run_dir, env.units()?, input)
    }),
    (sentinel_call::HOLD_WRITE, |env, input| {
        sentinel_call::hold_write(&env.run_dir, input)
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
    (broker_exec::RUN, |env, input| {
        broker_exec::run(&env.lc_socket, input, &*env.exec)
    }),
    (asks_verify::CHECK, |env, input| {
        asks_verify::check(&*env.proc, input)
    }),
    (runtime_watchers::overrides::APPLY, |env, _input| {
        wiki_git::overrides_apply(&env.overrides_dir, &env.overrides_held)
    }),
    (watch_store_unit::OBSERVE, |env, _input| {
        watch_store_unit::observe(env.units.as_deref())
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
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};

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
    }

    impl Calling for Calls {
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
            calling: Box::new(Calls { run, home }),
            exec: Box::new(|_, _| unreachable!("no work request is run here")),
            overrides_held: Default::default(),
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
            ],
            cwd: None,
        };
        let props = UnitProps {
            exec_stop_post: vec![vec!["rel/bin/testenv".into(), "session-reap".into()]],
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
        let first = run(&e, sentinel_call::HOLD_WRITE, &input).unwrap();
        assert!(first.starts_with("lifted h1"), "{first}");
        let again = run(&e, sentinel_call::HOLD_WRITE, &input).unwrap();
        assert!(again.starts_with("h1 was already lifted"), "{again}");
        assert!(spira_config::holds::standing(&e.run_dir)
            .unwrap()
            .is_empty());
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
        let other = run(&env(root.path(), &units), "asks.verify.close", "").unwrap_err();
        assert!(other.contains("runs no effect"), "{other}");
    }
}
