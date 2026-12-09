//! The one composition `spira-runtime serve` hosts: the engine's sink, the effect runners and the
//! sources, built from `Settings` and the process's edges. A test builds it from the same
//! function with a double at each edge, and each component that writes to an edge declares what
//! it delivers there, so the test reads what to assert from the components themselves.

use std::sync::Arc;

use reconciler_engine::table::Incidents;
use runtime::engine::StatusBoard;
use runtime::host::{ServeOpts, TurnHook};
use runtime::ports::Clock;
use runtime::sources::Sources;
use runtime::units::Backend;
use runtime::{EffectSpec, Engine, Journal, Marker};
use spira_otel::logs::LogSink;
use spira_otel::metrics::MetricsSink;
use spira_pub::{PubError, Publisher};

use crate::sink::OtlpSink;
use crate::sources::forge_catchup::Handles;
use crate::sources::forge_hook::Counts;
use crate::{Effects, Settings};

/// How a publisher reaches the broker: the one place a publisher is made, so what a test hands
/// the composition is what every component publishes through.
type Dialer = Arc<dyn Fn(&str) -> Result<Publisher, PubError> + Send + Sync>;

#[derive(Clone)]
pub struct Dial(Dialer);

impl Dial {
    pub fn new(dial: impl Fn(&str) -> Result<Publisher, PubError> + Send + Sync + 'static) -> Dial {
        Dial(Arc::new(dial))
    }

    /// The broker the process's configuration names.
    pub fn configured() -> Dial {
        Dial::new(Publisher::new)
    }

    pub fn publisher(&self, name: &str) -> Result<Publisher, PubError> {
        (self.0)(name)
    }
}

impl Dial {
    /// A stop a task lifted, on its `stop/` topic. The file is already changed and stays the
    /// truth, so a publish that fails is only logged.
    pub fn say_stop(&self, (topic, value): (String, Option<serde_json::Value>)) {
        let said = self
            .publisher("spira-runtime-stops")
            .and_then(|p| spira_pub::report::retain_on(&p, &topic, value.as_ref()));
        if let Err(e) = said {
            eprintln!("spira-runtime: {topic} not delivered: {e}");
        }
    }
}

impl Default for Dial {
    fn default() -> Dial {
        Dial::configured()
    }
}

/// What the composition reaches outside `Settings`: the broker, mail, the unit backend, the log
/// directory, the in-flight marker and the VM pool. The lifecycle store socket and the metrics endpoint are `Settings`'.
pub struct Edges {
    pub dial: Dial,
    /// The broker heimdall checks each pass.
    pub bus: heimdall::broker::Bus,
    pub mail: mail::env::Env,
    pub units: Backend,
    pub logs: LogSink,
    pub log_queue: usize,
    pub debug: bool,
    pub incidents: Box<dyn Incidents>,
    pub vm_pool: Option<Arc<round_vm::pool::Pool>>,
    /// Where the engine marks the handler call in progress.
    pub marker: Arc<dyn Marker>,
    pub clock: Arc<dyn Clock>,
}

/// Everything `serve` hosts.
pub struct Hosted {
    pub sink: Arc<OtlpSink>,
    pub effects: Arc<Effects>,
    pub board: Arc<StatusBoard>,
    pub catchup: Handles,
    /// The `forge.changed` source's counters.
    pub forge_counts: Arc<Counts>,
    pub units: Backend,
    pub marker: Arc<dyn Marker>,
    pub clock: Arc<dyn Clock>,
}

pub fn compose(settings: &Settings, edges: Edges) -> Hosted {
    let metrics = MetricsSink::for_component(settings.metrics_endpoint.as_deref(), "spira-runtime");
    let sink = Arc::new(OtlpSink::production(
        edges.logs,
        edges.log_queue,
        metrics,
        edges.debug,
    ));
    let board = Arc::new(StatusBoard::default());
    let catchup = Handles::default();
    let forge_counts = Arc::new(Counts::pushing_to(MetricsSink::for_component(
        settings.metrics_endpoint.as_deref(),
        "spira-runtime",
    )));
    let base_mail = Arc::new(edges.mail.clone());
    let operator_mail = crate::operator_mail(edges.mail.clone());
    let concierge_mail = crate::concierge_mail(edges.mail);
    let row_host =
        crate::row_host::RowHost::from_settings(settings, edges.clock.clone(), edges.incidents);
    let effects = Arc::new(Effects {
        heartbeat_url: settings.heartbeat_url.clone(),
        dial: edges.dial.clone(),
        broker: edges.bus,
        refs: refs(edges.dial.clone()),
        pr_topics: crate::pr_topics::PrPublishers::dialing(edges.dial),
        world: settings.world.clone(),
        forge: settings.forge.clone(),
        mail: Some(Arc::new(operator_mail)),
        reconciler: Some(settings.reconciler.clone()),
        row_host: Some(Arc::new(row_host)),
        concierge_mail: Some(Arc::new(concierge_mail)),
        base_mail: Some(base_mail),
        units: Some(edges.units.units()),
        board: Some(board.clone()),
        forge_catchup: Some(catchup.clone()),
        vm_pool: edges.vm_pool,
        ..Effects::default()
    });
    Hosted {
        sink,
        effects,
        board,
        catchup,
        forge_counts,
        units: edges.units,
        marker: edges.marker,
        clock: edges.clock,
    }
}

impl Hosted {
    /// The sources, not yet started: the unit manager the effects run on is the one `unit.ran` reads.
    pub fn sources(
        &self,
        settings: &Settings,
        cfg: &dyn Fn(&str) -> Result<String, String>,
        store: Option<crate::StoreViews>,
        repos: std::collections::BTreeSet<String>,
    ) -> Result<Sources, String> {
        let forge = self.forge_admit(settings, repos);
        crate::sources::real(
            cfg,
            self.units.completions(),
            self.clock.clone(),
            store,
            (
                crate::groups::watched_files(settings),
                settings.topics.clone(),
            ),
            forge,
        )
    }

    /// What the `forge.changed` source admits, and where it counts it.
    pub fn forge_admit(
        &self,
        settings: &Settings,
        repos: std::collections::BTreeSet<String>,
    ) -> crate::sources::forge_hook::Admit {
        crate::sources::forge_hook::Admit {
            repos,
            kinds: crate::groups::forge_kinds(settings),
            catchup: self.catchup.clone(),
            counts: self.forge_counts.clone(),
        }
    }

    /// Runs `effect` through the effect runner the engine runs, as the task that owns it would.
    pub fn run(&self, effect: &str, input: &str) -> Result<String, String> {
        use runtime::host::EffectRunner;
        self.effects
            .run(effect, &EffectSpec::keyed(effect, effect, input, 10_000))
    }

    /// The engine over `journal`, writing to this composition's sink and status board, and the
    /// store views its sources read.
    pub fn boot(
        &self,
        settings: &Settings,
        journal: Arc<dyn Journal>,
        startup: &Arc<crate::Startup>,
    ) -> Result<(Engine, Option<crate::StoreViews>), String> {
        crate::start_engine(
            settings,
            journal,
            self.clock.clone(),
            self.marker.clone(),
            self.sink.clone(),
            self.board.clone(),
            startup,
        )
    }

    /// The dispatch loop's options: its own records go to the same sink as the engine's.
    pub fn serve_opts(
        &self,
        kick: Arc<dyn Fn() + Send + Sync>,
        max_sleep_ms: Option<u64>,
        before_turn: TurnHook,
    ) -> ServeOpts {
        ServeOpts {
            kick: Some(kick),
            max_sleep_ms,
            sink: Some(self.sink.clone()),
            pool: None,
            before_turn: Some(before_turn),
            turn_budget: None,
        }
    }
}

/// What a component delivers outside the process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Delivery {
    /// A series pushed to the metrics endpoint.
    Metric(&'static str),
    /// A topic family published to the broker; `sample` is the one topic the drive publishes.
    Topic {
        family: &'static str,
        sample: &'static str,
    },
    /// A message delivered to a mailbox under the mail root.
    Mail { mailbox: &'static str },
    /// A call the unit backend takes, as `<verb> <unit>`.
    Unit(&'static str),
    /// A time-series row of `family` at the metrics endpoint; `mark` is a value only the drive's row holds.
    Row {
        family: &'static str,
        mark: &'static str,
    },
    /// A write to the lifecycle store: the answer to `read` holds `holds` once it has happened.
    Store {
        write: &'static str,
        read: &'static [&'static str],
        holds: &'static str,
    },
    /// An alert whose subject holds `subject`, in a mailbox under the mail root.
    Alert {
        mailbox: &'static str,
        subject: &'static str,
    },
    /// A handler call marked in progress and then cleared.
    Mark,
}

/// What a drive may do to the world it runs in.
pub struct Drive<'a> {
    pub settings: &'a Settings,
    pub advance_ms: &'a dyn Fn(u64),
    /// Boots the engine from the composition and runs it for a while on its clock.
    pub turns: &'a dyn Fn(&Hosted) -> Result<(), String>,
}

/// One effect a component declares, and how to make the component deliver it.
pub struct Declared {
    pub delivers: Delivery,
    pub drive: fn(&Hosted, &Drive) -> Result<(), String>,
}

/// A component the composition hosts. One that writes to no edge declares nothing.
pub struct Component {
    pub name: &'static str,
    pub declared: Vec<Declared>,
}

fn component(name: &'static str, declared: Vec<Declared>) -> Component {
    Component { name, declared }
}

/// Every component the composition hosts.
pub fn components() -> Vec<Component> {
    vec![
        component("engine sink", crate::sink::declared()),
        component("reconciler rows (row host)", crate::row_host::declared()),
        component("ref topic publisher", refs_declared()),
        component("review topic publisher", reviews_declared()),
        component("pr topic publishers", crate::pr_topics::declared()),
        component(
            "issue topic publisher",
            crate::hosts::intake::declared_issue_topic(),
        ),
        component("watch topic publisher", crate::watch_topics::declared()),
        component("cockpit snapshot publisher", crate::hosts::cockpit::declared()),
        component(
            "heimdall alarm publisher",
            crate::hosts::reconcile::declared::reconcile_heimdall(),
        ),
        component("operator mail", crate::watcher_declared::deploy_verdict()),
        component(
            "concierge mail",
            crate::watcher_declared::reconciler_flow(),
        ),
        component("unit manager", unit_declared()),
        component("engine marker", marker_declared()),
        component("forge", crate::api_budget::declared()),
        component(
            "topic feed condition",
            crate::watcher_declared::topic_feed(),
        ),
        component("sources", crate::sources::forge_hook::declared()),
        component("archive sweep", crate::hosts::sweeps::archive_declared()),
        component("watch.runtime", crate::hosts::watch::declared::watch_runtime()),
        component("watch.perf", crate::hosts::watch::declared::watch_perf()),
        component("watch.tower", crate::hosts::watch::declared::watch_tower()),
        component(
            "watch.dwarf_usage",
            crate::hosts::alert::dwarf_usage_declared(),
        ),
        component(
            "watch.unit_usage",
            crate::hosts::alert::unit_usage_declared(),
        ),
        component(
            "watch.transitions",
            crate::hosts::alert::transitions_declared(),
        ),
        component("gate.worker", crate::hosts::sentinel::gate_worker_declared()),
        component("sentinel.call", crate::hosts::sentinel::sentinel_call_declared()),
        component("sentinel.pass", crate::hosts::sentinel::sentinel_pass_declared()),
        component(
            "flow.watch status",
            crate::watcher_declared::reconciler_flow_status(),
        ),
        component("duties", crate::hosts::intake::declared_duties()),
        component(
            "batcher.local pause ask",
            crate::hosts::batcher::batcher_local_declared(),
        ),
        component(
            "incident.alarms",
            crate::hosts::reconcile::declared::incident_alarms(),
        ),
        component(
            "incident.probe",
            crate::hosts::alert::incident_probe_declared(),
        ),
        component("status board", vec![]),
        component("vm pool", vec![]),
    ]
}

fn refs(dial: Dial) -> spira_pub::refs::RefBus {
    spira_pub::refs::RefBus::with(move || dial.publisher("ref-moves"))
}

/// A ref this process moved reaches the broker.
fn refs_declared() -> Vec<Declared> {
    let drive = |hosted: &Hosted, _: &Drive| {
        hosted
            .effects
            .refs
            .moved("probe", "refs/heads/probe", None, "probe");
        Ok(())
    };
    vec![Declared {
        delivers: Delivery::Topic {
            family: "ref/+/#",
            sample: "ref/probe/refs/heads/probe",
        },
        drive,
    }]
}

/// A comment the Margin source read reaches the broker.
fn reviews_declared() -> Vec<Declared> {
    let drive = |hosted: &Hosted, _: &Drive| {
        crate::review_topics::say(
            &hosted.effects.dial,
            "review/probe",
            &serde_json::json!({ "kind": "comment" }),
        )
    };
    vec![Declared {
        delivers: Delivery::Topic {
            family: "review/+",
            sample: "review/probe",
        },
        drive,
    }]
}

/// The engine's turns mark each handler call at the marker the composition was given.
fn marker_declared() -> Vec<Declared> {
    vec![Declared {
        delivers: Delivery::Mark,
        drive: |hosted, drive| (drive.turns)(hosted),
    }]
}

/// Runs `effect` with `input` as the engine would, for a drive.
pub fn run_with(
    hosted: &Hosted,
    effect: &str,
    input: &impl serde::Serialize,
) -> Result<(), String> {
    hosted
        .run(
            effect,
            &serde_json::to_string(input).map_err(|e| e.to_string())?,
        )
        .map(|_| ())
}

/// Runs `effect` with one topic to publish, as the tasks that publish retained topics ask.
pub fn publish_topic(hosted: &Hosted, effect: &str, topic: &str) -> Result<(), String> {
    let topics: crate::resident_topics::Topics =
        [(topic.to_string(), serde_json::json!({ "state": "probe" }))].into();
    hosted
        .run(
            effect,
            &serde_json::to_string(&topics).map_err(|e| e.to_string())?,
        )
        .map(|_| ())
}

/// A `unit.*` effect reaches the unit backend the composition was given.
fn unit_declared() -> Vec<Declared> {
    let drive = |hosted: &Hosted, _: &Drive| {
        let handle = runtime::units::UnitHandle::named("probe.service");
        hosted
            .run(
                runtime::units::UNIT_RESTART,
                &serde_json::to_string(&handle).map_err(|e| e.to_string())?,
            )
            .map(|_| ())
    };
    vec![Declared {
        delivers: Delivery::Unit("restart probe.service"),
        drive,
    }]
}
