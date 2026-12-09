//! What every family-A task shares lives in `task_kernel::shape` and `task_kernel::akit`; this adds
//! what only the service knows: the registry and the files its acceptance tests read.

pub use task_kernel::akit::*;
pub use task_kernel::shape::*;
#[cfg(test)]
use runtime::event::*;

// ---------------------------------------------------------------------------------------------
// What the acceptance tests share.

/// The row named `name` among the tasks the service boots.
pub fn registered(name: &str) -> Option<&'static super::super::Task> {
    super::super::all().find(|t| t.name == name)
}

pub use task_kernel::rig::{
    assert_boot_matches_an_unstopped_run, assert_boot_matches_but_for, assert_kept_as_rows,
    assert_read_equals_record, assert_unpoisoned, cycling,
};

/// The lines of `src` that start a process or reach for one: the T4 static scan.
pub fn spawns(src: &str) -> Vec<String> {
    // Spelled in pieces so this module does not name a launcher itself (`tests/it/no_spawn.rs`).
    const MARKS: [&str; 4] = [
        concat!("Command", "::new"),
        concat!("std::", "process"),
        concat!("process::", "Command"),
        concat!("posix", "_spawn"),
    ];
    src.lines()
        .filter(|l| MARKS.iter().any(|m| l.contains(m)))
        .map(|l| l.trim().to_string())
        .collect()
}

/// The source of the family-A task module `file` (a stem under `src/tasks/a/`).
#[cfg(any(test, feature = "integration"))]
pub fn module_source(file: &str) -> String {
    let path = testkit::manifest_dir()
        .join("src/tasks/a")
        .join(format!("{file}.rs"));
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// Each of `keys` that has no registration under `spira/conf.d` in this tree.
#[cfg(any(test, feature = "integration"))]
pub fn unregistered(keys: &[&str]) -> Vec<String> {
    let dir = spira_config::resolve::locate_home_for_process()
        .unwrap()
        .join("conf.d");
    keys.iter()
        .filter(|k| !dir.join(k).exists())
        .map(|k| k.to_string())
        .collect()
}

/// Every effect name the service routes to a runner: the real half of T4.
pub fn real_names() -> Vec<&'static str> {
    super::super::routes().keys().copied().collect()
}

/// The acceptance tests every family-A task instantiates the same way (§6 T1, T2, T4, T6), and
/// the rig they share, expanded into a `tests/task_a_<task>.rs` file. The file adds its own T3
/// and T5 from its contract, over the `rig`, `idle()` and `busy()` this leaves in scope.
///
/// - `module`: the task's module under `tasks::a`; `registration`: its handler, built without
///   config; `tick`: the kind of an ordinary tick; `idle`/`busy`: the contract's idle fixture and
///   a world with work in it.
#[macro_export]
macro_rules! family_a_acceptance {
    (module: $m:ident, registration: $reg:expr, tick: $tick:expr,
        test_ids: [ #[test_id($id1:ident)] #[test_id($id2:ident)] #[test_id($id3:ident)] #[test_id($id4:ident)] #[test_id($id5:ident)] ] $(,)?) => {
        #[allow(unused_imports)]
        use ::runtime::taskrig::{
            assert_silent_tick, effects_runnable, TaskRig, DAY_MS, PLANTED_UNKNOWN,
        };
        #[allow(unused_imports)]
        use $crate::tasks::a::kit::{self, Act};
        #[allow(unused_imports)]
        use $crate::tasks::a::$m::*;

        fn registration() -> ::runtime::event::Registration {
            $reg
        }

        /// A rig whose observe answers through `observe`, every other effect succeeding with
        /// `{}`, after one ordinary tick.
        #[allow(dead_code)]
        fn rig_with(
            seed: u64,
            observe: impl Fn(&str) -> Result<String, String> + Send + Sync + 'static,
        ) -> TaskRig {
            let mut r = TaskRig::new(seed, registration())
                .unwrap()
                .double(OBSERVE, observe);
            for e in EFFECTS.iter().filter(|e| **e != OBSERVE) {
                r = r.double(e, |_| Ok("{}".into()));
            }
            r.tick(STREAM, $tick).unwrap();
            r
        }

        /// `passes` more ticks, each handed to the row as a producer would: the row keeps no timer to wait for.
        #[allow(dead_code)]
        fn again(r: &mut TaskRig, passes: usize) {
            for _ in 0..passes {
                r.deliver(STREAM, $tick).unwrap();
            }
        }

        #[allow(dead_code)]
        fn rig(seed: u64, world: Snapshot) -> TaskRig {
            let world = ::std::sync::Arc::new(::std::sync::Mutex::new(world));
            rig_with(seed, move |_| {
                Ok(::serde_json::to_string(&*world.lock().unwrap()).unwrap())
            })
        }

        #[test_id($id1)]
        #[test]
        fn t1_registered_and_boots_into_its_first_observe_arming_no_timer() {
            let row =
                kit::registered(NAME).unwrap_or_else(|| panic!("{} is not in tasks::all()", NAME));
            let (_, stream, kind) = (row.boot)();
            assert_eq!(stream, STREAM);
            let polls = row
                .period
                .is_some_and(|p| p.duty == $crate::tasks::Duty::Poll);
            assert!(
                row.period.is_none() || polls,
                "{NAME} keeps a period that is not a poll"
            );
            let mut r = TaskRig::new(1, registration()).unwrap();
            r.tick(stream, kind).unwrap();
            assert_eq!(
                r.requested().iter().filter(|q| q.name == OBSERVE).count(),
                1,
                "the boot asks for its first observe"
            );
            assert_eq!(
                r.engine().next_timer_at().is_some(),
                polls,
                "the boot arms a tick of its own only for a poll"
            );
        }

        #[test_id($id2)]
        #[test]
        fn t1_the_row_is_this_contract_and_declares_what_wakes_it() {
            let row =
                kit::registered(NAME).unwrap_or_else(|| panic!("{} is not in tasks::all()", NAME));
            assert_eq!(row.effects, EFFECTS);
            assert_eq!(row.stream(), STREAM);
            assert!(
                row.period
                    .is_none_or(|p| p.duty == $crate::tasks::Duty::Poll),
                "{NAME} keeps a period that is not a poll"
            );
            let s = $crate::fixture::fixture();
            assert!(
                !row.reads.prefixes().is_empty() || !(row.files)(&s).is_empty(),
                "{NAME} declares nothing that wakes it"
            );
            assert_eq!(
                kit::unregistered(KEYS),
                Vec::<String>::new(),
                "every pinned key is registered"
            );
            assert_eq!(
                kit::unregistered(UNREGISTERED).len(),
                UNREGISTERED.len(),
                "a key listed as unregistered has since been registered: move it to KEYS"
            );
            assert!(
                ACTS.iter().all(|(n, _)| EFFECTS.contains(n)
                    || $crate::tasks::SHARED.iter().any(|(s, _)| s == n)),
                "every act is a declared effect"
            );
        }

        #[test_id($id3)]
        #[test]
        fn t2_an_idle_tick_is_the_probe_only() {
            let mut r = rig(1, idle());
            kit::assert_unpoisoned(&r, STREAM);
            assert_silent_tick(&mut r, STREAM);
            kit::assert_unpoisoned(&r, STREAM);
        }

        #[test_id($id4)]
        #[test]
        fn t4_every_effect_has_a_real_runner_and_a_sim_double() {
            let sim = ::sim::doubles::service().names();
            let sim: Vec<&str> = sim.iter().map(String::as_str).collect();
            let real = kit::real_names();
            assert!(!real.contains(&PLANTED_UNKNOWN) && !sim.contains(&PLANTED_UNKNOWN));
            assert_eq!(effects_runnable(EFFECTS, &real, &sim), Ok(()));
        }

        #[test_id($id5)]
        #[test]
        fn t4_a_planted_bogus_effect_is_refused_and_the_module_spawns_nothing() {
            let sim = ::sim::doubles::service().names();
            let sim: Vec<&str> = sim.iter().map(String::as_str).collect();
            let bogus = format!("{}.bogus", NAME);
            assert!(effects_runnable(&[bogus.as_str()], &kit::real_names(), &sim).is_err());
            assert_eq!(
                kit::spawns(&kit::module_source(stringify!($m))),
                Vec::<String>::new()
            );
        }
    };
}

#[cfg(test)]
mod tests {
    #[test_id(tv8d3wn)]
    #[test]
    fn each_hand_off_is_delivered_to_the_streams_the_tasks_it_wakes_name() {
        use crate::tasks::a::{batcher_forge, batcher_local, publish, queue_step, sentinel_call};
        assert_eq!(targets(sentinel_call::CALL_WANTED), [sentinel_call::STREAM]);
        assert_eq!(
            targets(queue_step::CUT_WANTED),
            [batcher_local::STREAM, batcher_forge::STREAM]
        );
        assert_eq!(targets(WORK_SUBMITTED), targets(queue_step::CUT_WANTED));
        assert_eq!(targets(queue_step::PUBLISH_WANTED), [publish::STREAM]);
        assert_eq!(targets(batcher_forge::SETTLE_WANTED), [queue_step::STREAM]);
        assert_eq!(queue_step::WAKES, [batcher_forge::SETTLE_WANTED]);
    }

    use super::*;
    use runtime::event::Command;

    #[test_id(tlygunb)]
    #[test]
    fn the_spawn_scan_sees_a_planted_command_and_passes_a_clean_line() {
        assert_eq!(
            spawns("let x = 1;\nstd::process::Command::new(\"git\")"),
            ["std::process::Command::new(\"git\")"]
        );
        assert!(spawns("let x = 1;").is_empty());
    }

    #[test_id(t8pofqw)]
    #[test]
    fn the_registration_scan_finds_a_registered_key_and_refuses_a_planted_one() {
        assert_eq!(
            unregistered(&["SPIRA_RUN", "SPIRA_PLANTED_NOT_A_KEY"]),
            ["SPIRA_PLANTED_NOT_A_KEY"]
        );
    }

    #[test_id(tfybcxt)]
    #[test]
    fn pinned_refuses_naming_the_first_key_that_does_not_resolve() {
        let get = |k: &str| {
            if k == "A" {
                Ok("1".to_string())
            } else {
                Err(format!("{k} unknown"))
            }
        };
        assert_eq!(pinned(&["A"], &get).unwrap()["A"], "1");
        assert_eq!(pinned(&["A", "B"], &get), Err("B unknown".into()));
    }

    /// Every family-A row builds from the `Settings` it is handed: a planted value there is the
    /// value pinned, with no config door resolved, and a key the settings lack refuses the build.
    #[test_id(t7pi9pe)]
    #[test]
    fn pin_reads_the_settings_it_is_given_not_the_process_config() {
        let mut s = crate::settings::fixture();
        s.task_config
            .insert("SPIRA_RECLAIM_GRACE_SECS".into(), "4242".into());
        assert_eq!(
            pin(&s, "t", &["SPIRA_RECLAIM_GRACE_SECS"])["SPIRA_RECLAIM_GRACE_SECS"],
            "4242"
        );
        let built = super::super::super::sentinel_pass::SentinelPass::from_settings(&s);
        assert_eq!(
            built.pinned["SPIRA_RECLAIM_GRACE_SECS"], "4242",
            "the row pins what the settings hold"
        );
        for t in super::super::super::TASKS {
            let _ = (t.build)(&s);
        }
        assert!(
            std::panic::catch_unwind(|| pin(&s, "t", &["SPIRA_PLANTED_NOT_A_KEY"])).is_err(),
            "a key the settings lack refuses"
        );
    }

    /// A hand-off lands on each target's own stream; one with no target stays on the emitter's.
    #[test_id(thll668)]
    #[test]
    fn a_hand_off_is_delivered_to_the_streams_it_wakes() {
        use super::super::super::{batcher_forge, batcher_local, queue_step, sentinel_call};
        let shape = Shape {
            name: "t",
            stream: "s",
            tick: "t.tick",
            state: "t.state",
            observe: "t.observe",
            observe_deadline_ms: 1,
        };
        let to = |tag: &'static str| -> Vec<String> {
            commands(&shape, &[], &[tag], &0, &0, vec![Act::new(tag, "k")])
                .into_iter()
                .map(|c| match c {
                    Command::EmitTo { stream, kind } if kind.tag == tag => stream.0,
                    Command::Emit(kind) if kind.tag == tag => "<own>".into(),
                    _ => panic!("{tag}: a command other than its hand-off"),
                })
                .collect()
        };
        assert_eq!(to(sentinel_call::CALL_WANTED), [sentinel_call::STREAM]);
        assert_eq!(
            to(WORK_SUBMITTED),
            [batcher_local::STREAM, batcher_forge::STREAM]
        );
        assert_eq!(
            to(queue_step::CUT_WANTED),
            [batcher_local::STREAM, batcher_forge::STREAM]
        );
        assert_eq!(to(batcher_forge::SETTLE_WANTED), [queue_step::STREAM]);
        assert_eq!(
            to("t.planted_local"),
            ["<own>"],
            "a hand-off with no target stays on the emitter's stream"
        );
        for (tag, wakes) in [
            (WORK_SUBMITTED, batcher_local::WAKES),
            (WORK_SUBMITTED, batcher_forge::WAKES),
            (batcher_forge::SETTLE_WANTED, queue_step::WAKES),
            (
                queue_step::PUBLISH_WANTED,
                super::super::super::publish::WAKES,
            ),
        ] {
            assert!(
                wakes.contains(&tag),
                "{tag} is delivered where nobody listens"
            );
        }
    }

    /// The key `decide` gives an act is the key its effect is requested under.
    #[test_id(tq06e9j)]
    #[test]
    fn commands_passes_an_acts_key_through_to_its_effect() {
        let shape = Shape {
            name: "t",
            stream: "s",
            tick: "t.tick",
            state: "t.state",
            observe: "t.observe",
            observe_deadline_ms: 1,
        };
        let out = commands(
            &shape,
            &[("t.do", 5)],
            &[],
            &0,
            &0,
            vec![Act::new("t.do", "t.do/sp-a").with_input("x")],
        );
        let [Command::Effect(e)] = &out[..] else {
            panic!("one effect, and nothing else, was expected")
        };
        assert_eq!(e.key, "t.do/sp-a", "the act's key is the effect's");
    }

    #[test_id(t3wtplm)]
    #[test]
    fn an_act_outside_the_table_is_a_decide_bug_not_a_default_deadline() {
        let shape = Shape {
            name: "t",
            stream: "s",
            tick: "t.tick",
            state: "t.state",
            observe: "t.observe",
            observe_deadline_ms: 1,
        };
        let ok = commands(
            &shape,
            &[("t.do", 5)],
            &[],
            &0,
            &1,
            vec![Act::new("t.do", "k")],
        );
        assert!(matches!(&ok[..], [Command::Emit(_), Command::Effect(e)] if e.deadline_ms == 5));
        assert!(
            commands(&shape, &[], &[], &0, &0, vec![]).is_empty(),
            "an unchanged carry emits nothing"
        );
        assert!(std::panic::catch_unwind(|| commands(
            &shape,
            &[],
            &[],
            &0,
            &0,
            vec![Act::new("t.bogus", "k")]
        ))
        .is_err());
    }
}
