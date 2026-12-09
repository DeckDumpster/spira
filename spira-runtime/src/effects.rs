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
    pub landrefs: Arc<runtime_watchers::reconcile_host::Landrefs>,
    /// What the reconciler has asked git, by the shas that decided the answer.
    pub memo: Arc<std::sync::Mutex<reconciler::Memo>>,
    /// The programs the reconciler launches and the bus it reads, when not the installed ones.
    pub seams: Option<reconciler::Seams>,
    pub bus: Option<String>,
    /// The scheduler's status board, which the fleet check reads the sentinel's last pass from.
    pub board: Option<Arc<runtime::engine::StatusBoard>>,
    /// The `forge.changed` source's handles, which a Funnel-returned cause is given through; none outside the scheduler.
    pub forge_catchup: Option<runtime_host::sources::forge_catchup::Handles>,
    pub enabled: OnceLock<String>,
    pub reconciling: AtomicBool,
    pub concierge_mail: Option<Arc<mail::env::Env>>,
    /// The mail environment as the process was given it: alarm asks and probes go under it.
    pub base_mail: Option<Arc<mail::env::Env>>,
    /// The unit manager every `unit.*` effect runs on: `SystemdUnits` on Linux, `ProcessUnits`
    /// elsewhere (chosen in `main.rs`), `ScriptedUnits` in tests.
    pub units: Option<Arc<dyn runtime::units::Units>>,
    /// The VM pool the cockpit document's VM rows are read from; none reads as an error row.
    pub vm_pool: Option<Arc<round_vm::pool::Pool>>,
    pub overrides_held: runtime_watchers::wiki_git::Held,
    /// Where the gate worker's moves of the gate queue are said, built at its first use.
    pub gate_say: OnceLock<landing_pass::gateq::Say>,
    /// The publisher of `ref/<repo>/<refname>` for the refs this process moves.
    pub refs: spira_pub::refs::RefBus,
    /// The publishers of `pr/<repo>/<n>`, one per task that reads a pull request.
    pub pr_topics: runtime_host::pr_topics::PrPublishers,
    /// What publish last read from each repo's forge.
    pub publish_kept: tasks_landing::publish::edge::Kept,
    /// intake.gh's `issue/<repo>/<n>` publisher, built at its first use, as each of `pr_topics` is.
    pub issue_topics: OnceLock<Option<runtime_host::resident_topics::ResidentTopics>>,
    /// The broker the ops view reads `cockpit/snapshot` from; `None` is the configured one, as
    /// [`runtime_host::dial::Dial`]'s default is.
    pub snapshot_broker: Option<std::path::PathBuf>,
    /// The `cockpit/snapshot` publisher, built at its first use, as intake.gh's is.
    pub cockpit_topics: OnceLock<Option<runtime_host::resident_topics::ResidentTopics>>,
    /// Asked once: a down broker must not make every observe wait out the connect deadline.
    pub issue_asked_to_connect: AtomicBool,
    /// The watch rows' publisher, built at its first use; `None` when the configuration names
    /// no broker.
    pub watch_topics: OnceLock<Option<runtime_host::watch_topics::WatchTopics>>,
    /// heimdall's `alarm/<key>` publisher, built at its first use, as intake.gh's is.
    pub heimdall_alarms: OnceLock<Option<heimdall::alarm::Announcer>>,
    /// The broker heimdall checks each pass: the configured one.
    pub broker: heimdall::broker::Bus,
    /// The sentinel's tower checks' memory from pass to pass.
    pub tower: sentinel::tower::Carry,
    /// The alert rows' world and the run-volume reads it keeps between passes.
    pub alerted: tasks_alert::world::Alerted,
    /// The source programs the scheduler hosts, which a message to one is sent to.
    pub programs: Option<Arc<dyn runtime::programs::Programs>>,
}

impl EffectRunner for Effects {
    fn run(&self, key: &str, spec: &EffectSpec) -> Result<String, String> {
        let programs = self.programs.as_deref();
        if programs.is_some_and(|p| runtime::programs::route(p, spec, 0).is_some()) {
            return runtime_host::programs::ask(programs, spec);
        }
        COMPOSITION.run(self, key, spec)
    }

    fn run_for_task(&self, task: &str, key: &str, spec: &EffectSpec) -> Result<String, String> {
        spira_store::lc_call::as_task(task, || self.run(key, spec))
    }

    fn class(&self, spec: &EffectSpec) -> runtime::pools::EffectClass {
        COMPOSITION.class(spec)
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
}
