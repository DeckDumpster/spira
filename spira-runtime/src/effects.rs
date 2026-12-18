//! What the service's tasks run their effects on: the environment they share, and the engine's
//! effect runner over the composed routes.

use std::sync::{Arc, OnceLock};

use runtime::host::EffectRunner;
use runtime::EffectSpec;

use crate::tasks::COMPOSITION;

/// Runs the effects the service's workflows ask for. HTTP goes to the forge; the watchers read files and the lifecycle socket, a decider's read of the outside goes to the source program its declaration names, and the operator's mail is delivered in-process.
#[derive(Default)]
pub struct Effects {
    /// How every publisher this runs reaches the broker.
    pub dial: runtime_host::dial::Dial,
    pub world: task_kernel::world::World,
    pub mail: Option<Arc<mail::env::Env>>,
    /// The scheduler's status board, which the fleet check reads the sentinel's last pass from.
    pub board: Option<Arc<runtime::engine::StatusBoard>>,
    /// The `forge.changed` source's handles, which a Funnel-returned cause is given through; none outside the scheduler.
    pub forge_catchup: Option<runtime_host::sources::forge_catchup::Handles>,
    /// The unit manager every `unit.*` effect runs on: `SystemdUnits` on Linux, `ProcessUnits`
    /// elsewhere (chosen in `main.rs`), `ScriptedUnits` in tests.
    pub units: Option<Arc<dyn runtime::units::Units>>,
    /// The publisher of `ref/<repo>/<refname>` for the refs this process moves.
    pub refs: spira_pub::refs::RefBus,
    /// The publishers of `pr/<repo>/<n>`, one per task that reads a pull request.
    pub pr_topics: runtime_host::pr_topics::PrPublishers,
    /// The watch rows' publisher, built at its first use; `None` when the configuration names
    /// no broker.
    pub watch_topics: OnceLock<Option<runtime_host::watch_topics::WatchTopics>>,
    /// The pressure band's publisher, built at the first host section: the band's source lives as
    /// long as this process, whichever program instance runs a turn.
    pub pressure: OnceLock<Result<pressure_topic::Pressure, String>>,
    /// The publisher of `issue/<repo>/<n>`, built at its first use for the same reason.
    pub issues: OnceLock<Option<runtime_host::resident_topics::ResidentTopics>>,
    /// The source programs the scheduler hosts, which a message to one is sent to.
    pub programs: Option<Arc<dyn runtime::programs::Programs>>,
}

impl Effects {
    /// Tells the cockpit's probes that the effect `spec` moved a unit:
    /// a unit verb by the unit it was handed, any other effect of the unit class by its class.
    pub(crate) fn unit_moved(&self, spec: &EffectSpec) {
        if runtime::units::EFFECTS.contains(&spec.name.as_str()) {
            held_inputs::unit_effect(&spec.name);
        } else if self.class(spec) == runtime::pools::EffectClass::Unit {
            held_inputs::units_moved();
        }
    }
}

impl EffectRunner for Effects {
    fn run(&self, key: &str, spec: &EffectSpec) -> Result<String, String> {
        if spec.name == deciders::intake_gh::OBSERVE {
            self.issue_topics();
        }
        if spec.name == deciders::intake_gh::PUBLISH {
            return self.issues_publish(&spec.input);
        }
        let programs = self.programs.as_deref();
        if programs.is_some_and(|p| runtime::programs::route(p, spec, 0).is_some()) {
            // The publisher lives here, so what a row last published is held here too.
            if spec.name == deciders::mail_answers::OBSERVE {
                self.mail_track(&spec.input);
            } else {
                self.watch_track(&spec.input);
            }
            if spec.name == deciders::host_checks_wire::HOST_SECTION {
                self.pressure_band();
            }
            if let Some((task, open)) = runtime_host::pr_topics::tracked_in(spec) {
                self.pr_topics.track(task, open);
            }
            let said = runtime_host::programs::ask(programs, spec);
            if said.is_ok() {
                self.unit_moved(spec);
            }
            return said;
        }
        if let Some(task) = runtime_host::pr_topics::topic_of(spec) {
            return self.pr_topics.publish(task, &spec.input);
        }
        if spec.name == deciders::forge_hook::FUNNEL_RETURNED {
            return self.funnel_returned();
        }
        runtime_watchers::checks::run(self, spec)
            .unwrap_or_else(|| COMPOSITION.run(self, key, spec))
    }

    fn run_for_task(&self, task: &str, key: &str, spec: &EffectSpec) -> Result<String, String> {
        let ask = ports::asker::Ask::new(key);
        let out = ports::asker::within(Some(ask.clone()), || {
            spira_store::lc_call::as_task(task, || self.run(key, spec))
        });
        if let Some(answered) = ask
            .answered()
            .filter(|_| !self.world.run_dir.as_os_str().is_empty())
        {
            let revs: Vec<u64> = answered.revs.into_iter().collect();
            spira_store::askers::append(
                &spira_store::askers::path(&self.world.run_dir, spira_store::askers::SCHEDULER),
                &spira_store::askers::effect_answered(
                    key,
                    runtime::ports::Clock::now_ms(&runtime::ports::WallClock),
                    &revs,
                    answered.seen,
                ),
            );
        }
        out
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

    struct Writes;

    impl Programs for Writes {
        fn names(&self) -> Vec<String> {
            vec!["prog".into()]
        }

        fn ask(&self, _: &Message) -> Reply {
            let ask = ports::asker::current().expect("the effect is asked for");
            ask.hear([9], 9);
            Reply::Answered(ask.because().into())
        }
    }

    #[test_id(tb2n6qd)]
    #[test]
    fn an_effect_is_run_asked_for_by_its_request_and_what_the_store_made_is_kept_for_it() {
        let run = testkit::TempDir::new("effect-asker");
        let mut e = Effects {
            programs: Some(Arc::new(Writes)),
            ..Effects::default()
        };
        e.world.run_dir = run.path().to_path_buf();
        let spec = EffectSpec::keyed("prog.some.fact", "k", "", 1_000);
        assert_eq!(e.run_for_task("t", "req/1", &spec), Ok("req/1".into()));
        let kept = std::fs::read_to_string(run.path().join("scheduler.asks")).unwrap();
        let line: serde_json::Value = serde_json::from_str(kept.trim()).unwrap();
        assert_eq!(
            (&line["of"], &line["revs"], &line["seen"]),
            (&"req/1".into(), &serde_json::json!([9]), &9.into())
        );
        let none = Effects::default();
        assert!(none.run_for_task("t", "req/2", &spec).is_err());
        assert_eq!(
            std::fs::read_dir(run.path()).unwrap().count(),
            1,
            "an effect the store did not answer keeps nothing"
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
    fn a_unit_verb_or_a_unit_start_a_program_ran_is_told_to_the_cockpits_probes() {
        use held_inputs::units_count;
        let e = Effects {
            programs: Some(Arc::new(Runs)),
            ..Effects::default()
        };
        let before = units_count();
        let stop = EffectSpec::keyed(runtime::units::UNIT_STOP, "k", r#"{"name":"x"}"#, 1_000);
        e.run("k", &stop).unwrap();
        assert!(units_count() > before);
        let start = crate::tasks::all()
            .flat_map(|t| t.effects.iter().copied())
            .find(|n| {
                !runtime::units::EFFECTS.contains(n)
                    && e.class(&EffectSpec::keyed(*n, "k", "", 1))
                        == runtime::pools::EffectClass::Unit
            })
            .expect("a task's own effect of the unit class");
        e.run("k", &EffectSpec::keyed(start, "k", "", 1_000))
            .unwrap();
        assert!(
            units_count() > before + 1,
            "a task's unit start is told too"
        );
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

    #[test_id(tk1nfix)]
    #[test]
    fn a_pr_topic_publish_of_either_task_goes_to_the_schedulers_publisher_and_to_no_program() {
        let programs = Arc::new(Hosts(Mutex::new(vec![])));
        let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = asked.clone();
        let e = Effects {
            pr_topics: runtime_host::pr_topics::PrPublishers::dialing(
                runtime_host::dial::Dial::new(move |_| {
                    counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    Err(spira_pub::PubError::Config("no broker".into()))
                }),
            ),
            ..effects(&programs)
        };
        for name in ["queue.step.pr_topic", "publish.pr_topic"] {
            let spec = EffectSpec::keyed(name, "k", "{}", 1_000);
            let said = e.run("k", &spec).expect(name);
            assert!(said.contains("not published"), "{name}: {said}");
        }
        assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(programs.0.lock().unwrap().is_empty());
    }
}
