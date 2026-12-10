//! What the service's tasks run their effects on: the environment each group's `Host` is
//! implemented over (in `hosts/`), and the engine's effect runner over the composed routes.

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, OnceLock};

use runtime::host::EffectRunner;
use runtime::EffectSpec;

use crate::groups::COMPOSITION;

/// Runs the effects the service's workflows ask for. HTTP goes to the heartbeat URL and the forge; the watchers read files and the lifecycle socket, a decider's read of the outside goes to the source program its declaration names, and the operator's mail is delivered in-process.
#[derive(Default)]
pub struct Effects {
    pub heartbeat_url: String,
    /// How every publisher this runs reaches the broker.
    pub dial: runtime_host::dial::Dial,
    pub world: task_kernel::world::World,
    pub forge: runtime_watchers::forge::Forge,
    pub mail: Option<Arc<mail::env::Env>>,
    pub reconciler: Option<runtime_watchers::reconciler_config::Reconciler>,
    /// The engine behind `reconciler.rows`; none refuses its pass.
    pub row_host: Option<Arc<runtime_watchers::row_host::RowHost>>,
    /// What the reconciler has asked git, by the shas that decided the answer.
    pub memo: Arc<std::sync::Mutex<reconciler::Memo>>,
    /// The programs the reconciler launches and the bus it reads, when not the installed ones.
    pub seams: Option<reconciler::Seams>,
    /// The scheduler's status board, which the fleet check reads the sentinel's last pass from.
    pub board: Option<Arc<runtime::engine::StatusBoard>>,
    /// The `forge.changed` source's handles, which a Funnel-returned cause is given through; none outside the scheduler.
    pub forge_catchup: Option<runtime_host::sources::forge_catchup::Handles>,
    pub reconciling: AtomicBool,
    pub concierge_mail: Option<Arc<mail::env::Env>>,
    /// The unit manager every `unit.*` effect runs on: `SystemdUnits` on Linux, `ProcessUnits`
    /// elsewhere (chosen in `main.rs`), `ScriptedUnits` in tests.
    pub units: Option<Arc<dyn runtime::units::Units>>,
    /// The VM pool the cockpit document's VM rows are read from; none reads as an error row.
    pub vm_pool: Option<Arc<round_vm::pool::Pool>>,
    /// The publisher of `ref/<repo>/<refname>` for the refs this process moves.
    pub refs: spira_pub::refs::RefBus,
    /// The publishers of `pr/<repo>/<n>`, one per task that reads a pull request.
    pub pr_topics: runtime_host::pr_topics::PrPublishers,
    /// intake.gh's `issue/<repo>/<n>` publisher, built at its first use, as each of `pr_topics` is.
    pub issue_topics: OnceLock<Option<runtime_host::resident_topics::ResidentTopics>>,
    /// Asked once: a down broker must not make every observe wait out the connect deadline.
    pub issue_asked_to_connect: AtomicBool,
    /// The watch rows' publisher, built at its first use; `None` when the configuration names
    /// no broker.
    pub watch_topics: OnceLock<Option<runtime_host::watch_topics::WatchTopics>>,
    /// The alert rows' world and the run-volume reads it keeps between passes.
    pub alerted: tasks_alert::world::Alerted,
    /// The source programs the scheduler hosts, which a message to one is sent to.
    pub programs: Option<Arc<dyn runtime::programs::Programs>>,
}

impl EffectRunner for Effects {
    fn run(&self, key: &str, spec: &EffectSpec) -> Result<String, String> {
        let programs = self.programs.as_deref();
        if programs.is_some_and(|p| runtime::programs::route(p, spec, 0).is_some()) {
            // The publisher lives here, so what a row last published is held here too.
            self.watch_track(&spec.input);
            if spec.name == tasks_intake::intake_gh::OBSERVE {
                self.issue_connect();
            }
            if let Some((task, open)) = runtime_host::pr_topics::tracked_in(spec) {
                self.pr_topics.track(task, open);
            }
            let said = runtime_host::programs::ask(programs, spec);
            if let Ok(answer) = &said {
                self.unit_moved(spec, answer);
            }
            return said;
        }
        runtime_watchers::checks::run(self, spec)
            .unwrap_or_else(|| COMPOSITION.run(self, key, spec))
    }

    fn run_for_task(&self, task: &str, key: &str, spec: &EffectSpec) -> Result<String, String> {
        spira_store::lc_call::as_task(task, || self.run(key, spec))
    }

    fn class(&self, spec: &EffectSpec) -> runtime::pools::EffectClass {
        runtime_watchers::checks::class(&spec.name).unwrap_or_else(|| COMPOSITION.class(spec))
    }
}

/// Runs one named effect: `(effects, idempotency key, spec)`.
pub type Runner = task_kernel::Runner<Effects>;

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use runtime::host::EffectRunner;
    use runtime::programs::{Message, Programs, Reply};
    use runtime::EffectSpec;

    use super::Effects;

    struct Hosts(Mutex<Vec<Message>>);

    impl Programs for Hosts {
        fn names(&self) -> Vec<String> {
            vec!["prog".into()]
        }

        fn ask(&self, message: &Message) -> Reply {
            self.0.lock().unwrap().push(message.clone());
            Reply::Answered("from the program".into())
        }
    }

    fn effects(programs: &Arc<Hosts>) -> Effects {
        Effects {
            programs: Some(programs.clone()),
            ..Effects::default()
        }
    }

    #[test_id(tl8ibfw)]
    #[test]
    fn an_effect_named_for_a_hosted_program_is_sent_to_it_whichever_task_asks() {
        let programs = Arc::new(Hosts(Mutex::new(vec![])));
        let spec = EffectSpec::keyed("prog.some.fact", "k", "", 1_000);
        assert_eq!(
            effects(&programs).run("k", &spec),
            Ok("from the program".into())
        );
        let sent = programs.0.lock().unwrap().clone();
        assert_eq!(
            sent.iter()
                .map(|m| (m.program.as_str(), m.fact.as_str()))
                .collect::<Vec<_>>(),
            [("prog", "some.fact")]
        );
    }

    #[test_id(t0mig5s)]
    #[test]
    fn an_effect_no_hosted_program_publishes_is_left_to_the_composed_runners() {
        let programs = Arc::new(Hosts(Mutex::new(vec![])));
        let spec = EffectSpec::keyed("no-such-effect", "k", "", 1_000);
        let why = effects(&programs).run("k", &spec).unwrap_err();
        assert!(why.contains("no-such-effect"), "{why}");
        assert!(programs.0.lock().unwrap().is_empty());
    }

    struct Github;

    impl Programs for Github {
        fn names(&self) -> Vec<String> {
            vec!["github".into()]
        }

        fn runs(&self, _: &str, _: &str) -> bool {
            true
        }

        fn ask(&self, _: &Message) -> Reply {
            Reply::Answered("{}".into())
        }
    }

    fn intake_observe() -> EffectSpec {
        EffectSpec::keyed(tasks_intake::intake_gh::OBSERVE, "k", "{}", 1_000)
    }

    #[test_id(tqi9c3x)]
    #[test]
    fn an_idle_intake_turn_answered_by_a_program_connects_the_issue_publisher_once() {
        let socket = testkit::TempDir::new("issue-connect");
        let connects = Arc::new(Mutex::new(0usize));
        let dial = {
            let (connects, socket) = (connects.clone(), socket.path().join("no-broker"));
            runtime_host::dial::Dial::new(move |name| {
                let counted = connects.clone();
                let mut options = spira_pub::Options::new(
                    socket.clone(),
                    Arc::new(runtime::ports::VirtualClock::new(0)),
                    Box::new(ports::SeededRng::new(1)),
                );
                options.connect_deadline = std::time::Duration::from_millis(1);
                options.log = Arc::new(move |line| {
                    if line.contains("(connect)") {
                        *counted.lock().unwrap() += 1;
                    }
                });
                spira_pub::Publisher::with(name, options)
            })
        };
        let e = Effects {
            dial,
            programs: Some(Arc::new(Github)),
            ..Effects::default()
        };
        e.run("k", &intake_observe()).unwrap();
        assert_eq!(*connects.lock().unwrap(), 1);
        e.run("k", &intake_observe()).unwrap();
        assert_eq!(*connects.lock().unwrap(), 1);
    }

    #[test_id(t8k2vme)]
    #[test]
    fn an_intake_turn_with_no_broker_configured_still_succeeds() {
        let e = Effects {
            dial: runtime_host::dial::Dial::new(|_| {
                Err(spira_pub::PubError::Config("no broker here".into()))
            }),
            programs: Some(Arc::new(Github)),
            ..Effects::default()
        };
        assert_eq!(e.run("k", &intake_observe()), Ok("{}".into()));
    }

    /// Runs every effect it is asked for by name, answering a dwarf unit's handle.
    struct Runs;

    impl Programs for Runs {
        fn names(&self) -> Vec<String> {
            vec!["runner".into()]
        }

        fn runs(&self, _: &str, _: &str) -> bool {
            true
        }

        fn ask(&self, _: &Message) -> Reply {
            let unit = runtime::units::unit_name(runtime::units::DWARF_TASK, "k").unwrap();
            Reply::Answered(serde_json::json!({ "name": unit }).to_string())
        }
    }

    #[test_id(tfxwd3m)]
    #[test]
    fn a_unit_verb_or_a_dwarf_start_a_program_ran_is_told_to_the_cockpits_probes() {
        use cockpit_collect::probes::inputs::{settle_until, units_count};
        let e = Effects {
            programs: Some(Arc::new(Runs)),
            ..Effects::default()
        };
        let before = units_count();
        let stop = EffectSpec::keyed(runtime::units::UNIT_STOP, "k", r#"{"name":"x"}"#, 1_000);
        e.run("k", &stop).unwrap();
        assert!(units_count() > before);
        let start = crate::groups::all()
            .flat_map(|t| t.effects.iter().copied())
            .find(|n| {
                !runtime::units::EFFECTS.contains(n)
                    && e.class(&EffectSpec::keyed(*n, "k", "", 1))
                        == runtime::pools::EffectClass::Unit
            })
            .expect("a task's own effect of the unit class");
        e.run("k", &EffectSpec::keyed(start, "k", "", 1_000))
            .unwrap();
        assert!(settle_until() > 0, "a dwarf's start begins the settle");
    }

    #[test_id(tl1nl1b)]
    #[test]
    fn an_observe_a_program_runs_has_the_state_it_carries_tracked_and_one_carrying_none_does_not() {
        let carried = r#"{"prefix":"watch/row","published":{"all":"held"}}"#;
        for (input, tracked) in [(carried, true), (r#"{"cfg":{}}"#, false)] {
            let e = Effects {
                programs: Some(Arc::new(Runs)),
                ..Effects::default()
            };
            e.run("k", &EffectSpec::keyed("row.observe", "k", input, 1_000))
                .unwrap();
            assert_eq!(e.watch_topics.get().is_some(), tracked, "{input}");
        }
    }
}
