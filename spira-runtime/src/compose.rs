//! The one composition `spira-runtime serve` hosts: the engine's sink, the effect runners and the
//! sources, built from `Settings` and the process's edges. A test builds it from the same
//! function with a double at each edge.

use std::sync::Arc;

use reconciler_engine::table::Incidents;
use runtime::engine::StatusBoard;
use runtime::host::{ServeOpts, TurnHook};
use runtime::ports::Clock;
use runtime::programs::Programs;
use runtime::sources::Sources;
use runtime::units::Backend;
use runtime::{EffectSpec, Engine, Journal, Marker};
use runtime_host::composition::{EngineEdges, Startup};
use runtime_host::dial::Dial;
use runtime_host::sink::OtlpSink;
use runtime_host::sources::forge_catchup::Handles;
use runtime_host::sources::forge_hook::Counts;
use runtime_host::StoreViews;
use spira_otel::logs::LogSink;
use spira_otel::metrics::MetricsSink;

use crate::groups::COMPOSITION;
use crate::{Effects, Settings};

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
    /// The source programs the scheduler hosts; none runs no message.
    pub programs: Option<Arc<dyn Programs>>,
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
    let metrics =
        MetricsSink::for_component(settings.host.metrics_endpoint.as_deref(), "spira-runtime");
    let sink = Arc::new(OtlpSink::production(
        edges.logs,
        edges.log_queue,
        metrics,
        edges.debug,
    ));
    let board = Arc::new(StatusBoard::default());
    let catchup = Handles::default();
    let forge_counts = Arc::new(Counts::pushing_to(MetricsSink::for_component(
        settings.host.metrics_endpoint.as_deref(),
        "spira-runtime",
    )));
    let base_mail = Arc::new(edges.mail.clone());
    let operator_mail = runtime_watchers::effects::operator_env(edges.mail.clone());
    let concierge_mail = runtime_watchers::effects::concierge_env(edges.mail);
    let row_host = runtime_watchers::row_host::RowHost::over(
        settings.reconciler_table,
        settings.reconciler_rows.clone(),
        &settings.host.lc_socket,
        settings.host.metrics_endpoint.as_deref(),
        edges.clock.clone(),
        edges.incidents,
    );
    let effects = Arc::new(Effects {
        heartbeat_url: settings.heartbeat_url.clone(),
        dial: edges.dial.clone(),
        broker: edges.bus,
        refs: refs(edges.dial.clone()),
        pr_topics: runtime_host::pr_topics::PrPublishers::dialing(edges.dial),
        world: settings.world.clone(),
        alerted: tasks_alert::world::Alerted::new(settings.world.clone()),
        forge: settings.watchers.forge.clone(),
        mail: Some(Arc::new(operator_mail)),
        reconciler: Some(settings.watchers.reconciler.clone()),
        row_host: Some(Arc::new(row_host)),
        concierge_mail: Some(Arc::new(concierge_mail)),
        base_mail: Some(base_mail),
        units: Some(edges.units.units()),
        board: Some(board.clone()),
        forge_catchup: Some(catchup.clone()),
        vm_pool: edges.vm_pool,
        programs: edges.programs,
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
        store: Option<StoreViews>,
        repos: std::collections::BTreeSet<String>,
    ) -> Result<Sources, String> {
        let forge = self.forge_admit(settings, repos);
        runtime_host::sources::real(
            cfg,
            self.units.completions(),
            self.clock.clone(),
            store,
            (
                COMPOSITION.watched_files(settings),
                settings.host.topics.clone(),
            ),
            forge,
            (
                COMPOSITION.unit_ran,
                Arc::new(|task| COMPOSITION.stream_of(task)),
            ),
        )
    }

    /// What the `forge.changed` source admits, and where it counts it.
    pub fn forge_admit(
        &self,
        settings: &Settings,
        repos: std::collections::BTreeSet<String>,
    ) -> runtime_host::sources::forge_hook::Admit {
        runtime_host::sources::forge_hook::Admit {
            repos,
            kinds: COMPOSITION.forge_kinds(settings),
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
        startup: &Arc<Startup>,
    ) -> Result<(Engine, Option<StoreViews>), String> {
        COMPOSITION.start_engine(
            settings,
            EngineEdges {
                journal,
                clock: self.clock.clone(),
                marker: self.marker.clone(),
                sink: self.sink.clone(),
            },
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

fn refs(dial: Dial) -> spira_pub::refs::RefBus {
    spira_pub::refs::RefBus::with(move || dial.publisher("ref-moves"))
}
