//! The one composition `spira-lc serve` hosts: every component the server starts, built from the
//! edges it is given and from nothing else. A test builds it from this function with each edge at
//! a throwaway instance.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use runtime::ports::{Clock, VirtualClock, WallClock};
use spira_otel::metrics::MetricsSink;

use super::{record, Deadlines, Ledger, CODE, DEADLINES, LEDGER, SPANS, SWEEP_EVERY};
use crate::control::served::{Host, Served, StoreEdge};
use crate::control::store::Store;
use crate::durability::OffBox;

#[cfg(test)]
pub(crate) const PUBLISHES_STATE: &str = "publishes bead/<id>/state retained";
#[cfg(test)]
pub(crate) const PUBLISHES_SESSIONS: &str = "publishes bead/<id>/sessions retained";

/// What a hosted component declares it writes outside the process.
#[cfg(test)]
pub(crate) struct Component {
    pub name: &'static str,
    pub effects: &'static [&'static str],
}

/// Every component `compose` starts, in the order it starts them.
#[cfg(test)]
pub(crate) const COMPONENTS: &[Component] = &[
    Component {
        name: "request-span sink",
        effects: &["posts a request span to the OTLP collector"],
    },
    Component {
        name: "request ledger",
        effects: &["keeps an answer in the memory record handed to the descriptor store"],
    },
    Component {
        name: "metrics handoff",
        effects: &["delivers a queued metric push to the metrics endpoint"],
    },
    Component {
        name: "metrics thread",
        effects: &["pushes spira_lc_rss_bytes to the metrics endpoint"],
    },
    Component {
        name: "control store",
        effects: &[],
    },
    Component {
        name: "shipper",
        effects: &[
            "stages a snapshot in the ship directory",
            "pushes the oldest-unshipped gauge to the metrics endpoint",
        ],
    },
    Component {
        name: "lease holder",
        effects: &[
            "extends the lease object at lease_url",
            "writes what it refuses to lease.log in the run directory",
            "publishes alarm/lease while a running installation does not hold the lease",
        ],
    },
    Component {
        name: "store bridge",
        effects: &[PUBLISHES_STATE, PUBLISHES_SESSIONS],
    },
    Component {
        name: "filing publisher",
        effects: &[
            "publishes bead/<id>/filed as a create commits",
            "publishes bead/<id>/content as a close or a reopen commits",
        ],
    },
    Component {
        name: "topic tap",
        effects: &[
            "clears retained publisher/<name> of a gone non-resident name",
            "records topic family pr/spira/+ with resident spira-runtime alone in the control store",
        ],
    },
    Component {
        name: "settler",
        effects: &["applies a claim input write to the beads database"],
    },
    Component {
        name: "plan mirror",
        effects: &["advances the bd kv planning watermark in the beads database"],
    },
    Component {
        name: "content committer",
        effects: &["commits content writes to the beads database"],
    },
    Component {
        name: "store gc",
        effects: &[],
    },
    Component {
        name: "sweep",
        effects: &["writes latency alarm lines to lc-latency.log in the run directory"],
    },
];

/// Where a periodic pass waits between two runs: production sleeps, a test steps.
pub(crate) trait Pace: Send + Sync {
    fn wait(&self, pass: &'static str, every: Duration);
    /// The topic tap has recorded one message heard on `topic`.
    fn heard(&self, _topic: &str) {}
}

pub(crate) struct Sleeps;

impl Pace for Sleeps {
    fn wait(&self, _pass: &'static str, every: Duration) {
        std::thread::sleep(every); // waits-on: nothing; the least time between two passes
    }
}

/// The broker the publishers and the topic tap reach.
pub(crate) struct BrokerEdge {
    pub socket: PathBuf,
    pub seed: u64,
    pub connect_deadline: Result<Duration, String>,
    pub clock: Arc<dyn Clock>,
}

/// Everything the composition reaches, resolved by the caller: the control store, the broker, the
/// metrics endpoint, the OTLP collector, the off-box target, the run directory and the clock.
pub(crate) struct Edges {
    /// The topic tap's least time between two tries, and how long a gone record is held.
    pub tap: (Duration, Duration),
    pub collector: String,
    pub ledger_ttl: Duration,
    pub limits: crate::slow::Limits,
    pub deadlines: Deadlines,
    pub metrics_endpoint: Option<String>,
    pub run_dir: Result<PathBuf, String>,
    pub store: Option<StoreEdge>,
    pub off_box: Option<Result<OffBox, String>>,
    pub lease: Option<crate::lease::served::Edge>,
    pub broker: Result<BrokerEdge, String>,
    pub clock: Arc<dyn Clock>,
    pub pace: Arc<dyn Pace>,
    /// The service manager's descriptor store, when this process was started with one.
    pub fdstore: Option<record::FdStore>,
}

impl Edges {
    /// The edges the process's configuration declares; the first one it cannot resolve is the error.
    pub(crate) fn from_process() -> Result<Edges, String> {
        let cfg = spira_config::process::cfg;
        let collector = super::collector_endpoint(cfg)?;
        let ledger_ttl = super::ledger_ttl()?;
        let limits = crate::slow::answer_limits_from(cfg)?;
        let deadlines = super::deadlines_from(cfg)?;
        let metrics_endpoint = cfg("SPIRA_METRICS_ENDPOINT").ok();
        let run_dir = crate::lifecycle_run_dir();
        let store = crate::control::served::configured_edge(true)
            .transpose()
            .map_err(|e| format!("the control store: {e}"))?;
        let off_box = run_dir
            .as_ref()
            .map_err(Clone::clone)
            .map(|run| OffBox::from_process(run));
        let off_box = match (&store, off_box) {
            (None, _) => None,
            (Some(_), Ok(found)) => found,
            (Some(_), Err(e)) => Some(Err(e)),
        };
        let broker = spira_pub::configured_socket(&cfg)
            .and_then(|socket| Ok((socket, spira_pub::configured_seed(&cfg, &ports::os_seed)?)))
            .map(|(socket, seed)| BrokerEdge {
                socket: socket.into(),
                seed,
                connect_deadline: spira_pub::configured_connect_deadline(&cfg)
                    .map_err(|e| e.to_string()),
                clock: match spira_config::vtime::override_epoch() {
                    Some(secs) => Arc::new(VirtualClock::new(secs.saturating_mul(1000))),
                    None => Arc::new(WallClock),
                },
            })
            .map_err(|e| e.to_string());
        Ok(Edges {
            collector,
            ledger_ttl,
            limits,
            deadlines,
            metrics_endpoint,
            fdstore: record::FdStore::of_service(run_dir.as_deref().ok()),
            run_dir,
            store,
            off_box,
            lease: crate::lease::served::Edge::from_process()?,
            broker,
            tap: (
                crate::control::topic_tap::FLUSH,
                crate::control::topic_tap::FLUSH,
            ),
            clock: Arc::new(WallClock),
            pace: Arc::new(Sleeps),
        })
    }
}

impl Edges {
    fn metrics(&self, deadline: Duration) -> MetricsSink {
        MetricsSink::new(self.metrics_endpoint.as_deref(), "spira-lc", deadline)
    }

    fn publisher(&self, name: &str) -> Result<spira_pub::Publisher, String> {
        let broker = self.broker.as_ref().map_err(Clone::clone)?;
        let mut options = spira_pub::Options::new(
            broker.socket.clone(),
            broker.clock.clone(),
            Box::new(ports::SeededRng::new(broker.seed)),
        );
        options.connect_deadline = broker.connect_deadline.clone()?;
        options.metrics = Some(MetricsSink::for_component(
            self.metrics_endpoint.as_deref(),
            "spira-pub",
        ));
        spira_pub::Publisher::with(name, options).map_err(|e| e.to_string())
    }
}

/// Starts everything the server hosts, announcing each start-up phase through `mark`, and returns
/// the control store the request path reads. A failure is the line `serve` stops with.
pub(crate) fn compose(
    mut edges: Edges,
    host: &Host,
    mark: &mut dyn FnMut(&'static str),
) -> Result<Option<Arc<Store<Served>>>, String> {
    crate::disk::install(crate::disk::LogWriter::new(
        Arc::new(ports::RealFs),
        runtime::offload::Pool::global(),
    ));
    let once = |set: bool, what: &str| {
        set.then_some(()).ok_or_else(|| {
            format!("{what} is already set: the server is composed once per process")
        })
    };
    once(
        SPANS
            .set(spira_otel::Sink::buffered(&edges.collector, "spira-lc"))
            .is_ok(),
        "the request-span sink",
    )?;
    let fdstore = edges.fdstore.take();
    let ledger = match edges
        .run_dir
        .clone()
        .and_then(|run| record::open(edges.ledger_ttl, &run, fdstore))
    {
        Ok((kept, start)) => {
            eprintln!("{}", start.line());
            Ledger::keeping(edges.ledger_ttl, kept)
        }
        Err(e) => {
            eprintln!("spira-lc serve: answers are not kept across a restart: {e}");
            Ledger::new(edges.ledger_ttl)
        }
    };
    once(LEDGER.set(ledger).is_ok(), "the request ledger")?;
    crate::slow::pin_limits(edges.limits.clone());
    once(
        DEADLINES.set(edges.deadlines.clone()).is_ok(),
        "the request deadlines",
    )?;
    mark("config");
    let code = ports::code_hold::hold_process();
    eprintln!("spira-lc serve: code {}", code.line());
    once(CODE.set(code).is_ok(), "the code-hold record")?;

    // Before the store opens: this process's writes stamp in-process, and its drains run off its commits.
    crate::plan::serve_here();
    // Nobody waits on a queued push, so it outlasts the longest request deadline.
    once(
        spira_lc::metrics_handoff::install(edges.metrics(Duration::from_secs(5))),
        "the metrics handoff",
    )?;

    // This thread opens the store and runs startup's store work: its writer holds are named.
    let _holder = state_store::phases::holder_scoped("serve-main", crate::slow::SERVER_CALLER);

    let control = match &edges.store {
        None => None,
        Some(edge) => Some(
            crate::control::served::install(edge).map_err(|e| format!("the control store: {e}"))?,
        ),
    };
    if let Some(store) = &control {
        let req = state_store::Request::new(
            "serve/forget-unpublished-records",
            "spira-lc",
            "lc.git-fact",
        );
        match store.forget_unpublished_records(&req) {
            Ok(0) => {}
            Ok(n) => {
                eprintln!("spira-lc serve: deleted {n} unpublished record(s), which nothing reads")
            }
            Err(e) => eprintln!("spira-lc serve: the unpublished records stay: {e}"),
        }
    }
    // Before the socket is bound: nothing can claim from a restored store until its stops are back.
    if let Some(store) = &control {
        let now = u64::try_from(host.now()).unwrap_or(0);
        crate::restored_stops::apply_pending(
            store.contract(),
            edges.run_dir.as_deref().map_err(Clone::clone),
            now,
            &mut |line| eprintln!("spira-lc serve: {line}"),
        )
        .map_err(|e| format!("a restored store's stops are not back: {e}"))?;
    }
    mark("control-store");

    // lc-serve is the store's only opener, so it is the one process that can ship it off-box.
    let shipping = match (&control, &edges.off_box) {
        (None, _) => None,
        (Some(store), None) => {
            eprintln!("spira-lc serve: SPIRA_LC_BACKUP_URL is empty: the control store is not shipped off-box");
            store
                .contract()
                .backend()
                .drop_outbox()
                .map_err(|e| format!("the control store's outbox: {e}"))?;
            None
        }
        (Some(store), Some(off_box)) => Some(
            off_box
                .clone()
                .and_then(|o| {
                    crate::durability::configured(
                        store.contract().backend().clone(),
                        &o,
                        edges.clock.clone(),
                    )
                })
                .map_err(|e| format!("the control store's shipper: {e}"))?,
        ),
    };
    mark("shipper");
    if let Some(edge) = &edges.lease {
        // Serving without it would let every change through.
        let alarm = edges.publisher("lc-lease");
        edges
            .run_dir
            .clone()
            .and_then(|run| {
                crate::lease::served::install(edge, &run, host, edges.pace.clone(), alarm)
            })
            .map_err(|e| format!("the lease is not enforced, so nothing is served: {e}"))?;
    }
    if let Some(store) = &control {
        crate::control::bridge::serve(
            store,
            edges.publisher(crate::control::bridge::PUBLISHER),
            edges.metrics(Duration::from_millis(250)),
        );
        crate::control::topic_tap::serve(
            store,
            edges
                .broker
                .as_ref()
                .map(|b| (b.socket.clone(), b.seed))
                .map_err(Clone::clone),
            crate::control::topic_tap::Beat {
                every: edges.tap.0,
                hold: edges.tap.1,
                pace: edges.pace.clone(),
            },
        );
    }

    crate::filings::serve(edges.publisher(crate::filings::PUBLISHER));
    crate::settle::install();
    mark("plan");
    match crate::plan::read_watermark(host) {
        Ok(w) => crate::plan::install_mirror(w),
        Err(e) => {
            eprintln!("spira-lc serve: planning watermark unread, bd kv is mirrored from the next stamp: {e}");
            crate::plan::install_mirror(0);
        }
    }
    mark("watermark");
    if let Err(e) = crate::content_sql::check_at_startup() {
        eprintln!("spira-lc serve: content reads are refused until this is fixed: {e}");
    }
    mark("content-check");
    crate::admin_writer::record_check();
    mark("writer-grants");
    // A content write's guard gives each load one step of its deadline: a cold one may not fit.
    let content = crate::composed::LiveContent::request(host.clone());
    crate::composed::Content::registry(&content);
    if let Err(e) = crate::composed::Content::policy(&content) {
        eprintln!(
            "spira-lc serve: the filing policy is unloaded until a content write loads it: {e}"
        );
    }
    mark("policy");
    if control.is_none() {
        eprintln!("spira-lc serve: SPIRA_LC_STORE_PATH is unset: every lifecycle verb answers cannot-tell");
    }
    start_threads(&edges, host, &control, shipping);
    Ok(control)
}

fn start_threads(
    edges: &Edges,
    host: &Host,
    control: &Option<Arc<Store<Served>>>,
    shipping: Option<crate::durability::Shipping>,
) {
    if let Some(shipping) = shipping {
        let snapshotter = shipping.snapshotter.clone();
        let every = shipping.every;
        let shipping = crate::durability::serve_shipping(shipping);
        let pace = edges.pace.clone();
        std::thread::spawn(move || {
            let _holder =
                state_store::phases::holder_scoped("snapshot", crate::slow::SERVER_CALLER);
            loop {
                if let Err(e) = snapshotter.step() {
                    eprintln!("spira-lc serve: snapshot: {e}");
                }
                pace.wait("snapshot", every);
            }
        });
        let metrics = edges.metrics(Duration::from_millis(250));
        let pace = edges.pace.clone();
        let (stops, run) = (control.clone(), edges.run_dir.clone());
        std::thread::spawn(move || {
            let _holder =
                state_store::phases::holder_scoped("durability", crate::slow::SERVER_CALLER);
            let mut mirror = crate::restored_stops::Mirror::default();
            loop {
                pace.wait("durability", every);
                if let (Some(store), Ok(run)) = (&stops, &run) {
                    if let Err(e) = mirror.tick(store.contract(), run) {
                        eprintln!("spira-lc serve: the backup's copy of the stops is behind: {e}");
                    }
                }
                crate::durability::tick(
                    &mut shipping.lock().unwrap_or_else(|p| p.into_inner()),
                    &metrics,
                );
            }
        });
    }
    let (metrics, pace, store) = (
        edges.metrics(Duration::from_millis(250)),
        edges.pace.clone(),
        control.clone(),
    );
    std::thread::spawn(move || {
        let mut pushed = super::MetricsPushed::default();
        loop {
            pace.wait("metrics", crate::slow::METRICS_EVERY);
            super::metrics_pass(&metrics, &mut pushed, store.as_ref());
        }
    });
    if let Some(store) = control.clone() {
        let pace = edges.pace.clone();
        std::thread::spawn(move || {
            let _holder = state_store::phases::holder_scoped("gc", "");
            let gc = state_store::gc::Controller::new(store.contract());
            loop {
                pace.wait("gc", SWEEP_EVERY);
                super::gc_tick(&gc, store.contract());
            }
        });
    }
    crate::slow::spawn_background(crate::slow::threads::PLAN_MIRROR, crate::plan::run_mirror);
    crate::slow::spawn_background(
        crate::slow::threads::CONTENT_COMMITTER,
        crate::content_write::run_committer,
    );
    let settle_host = host.clone();
    crate::slow::spawn_background(crate::slow::threads::SETTLE, move || {
        crate::settle::run(settle_host.clone())
    });
    let (pace, store, run) = (edges.pace.clone(), control.clone(), edges.run_dir.clone());
    let sweep_host = host.clone();
    crate::slow::spawn_background(crate::slow::threads::SWEEP, move || loop {
        pace.wait("sweep", SWEEP_EVERY);
        super::alarm_tick(run.as_deref().ok());
        if let Some(store) = &store {
            let now = sweep_host.now();
            super::sweep_tick(
                store,
                now,
                crate::control::served::warm_window(run.clone(), now as u64),
            )
        }
    });
}
