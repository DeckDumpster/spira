//! The reconciler's row engine as the runtime hosts it: the rows it is given, the record it
//! keeps on the control store through `spira-lc`, and the one pass an effect runs on a pool thread.

use std::collections::BTreeSet;
use std::panic::RefUnwindSafe;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};

use reconciler_engine::table::{
    Engine, EngineConfig, Incidents, Reads, Record, RecordStore, Row, Wake,
};
use runtime::ports::Clock;
use serde::{Deserialize, Serialize};
use spira_store::lc_call::LcClient;

use crate::settings::Settings;

const ROW_VERB: &str = "reconciler-row";
const STRANDED_ROW: &str = "queue-stranded-runs";

type Build = Arc<dyn Fn(&Links) -> Vec<Box<dyn Row>> + Send + Sync + RefUnwindSafe>;

/// The rows the engine runs, as a recipe so settings stay `Clone` and the engine can be built once, off the loop.
#[derive(Clone)]
pub struct RowSource {
    build: Build,
    links: Links,
}

/// What a pass hands the rows (the repositories whose queued-job deadline is due) and what the rows hand back (builder calls asked for).
#[derive(Clone, Default)]
pub struct Links {
    pub stranded: Arc<Mutex<BTreeSet<String>>>,
    pub calls: Arc<AtomicU64>,
}

impl RowSource {
    pub fn new(
        rows: impl Fn() -> Vec<Box<dyn Row>> + Send + Sync + RefUnwindSafe + 'static,
    ) -> RowSource {
        RowSource::linked(move |_| rows())
    }

    pub fn linked(
        rows: impl Fn(&Links) -> Vec<Box<dyn Row>> + Send + Sync + RefUnwindSafe + 'static,
    ) -> RowSource {
        RowSource {
            build: Arc::new(rows),
            links: Links::default(),
        }
    }

    pub fn rows(&self) -> Vec<Box<dyn Row>> {
        (self.build)(&self.links)
    }

    pub fn reads(&self) -> Vec<Reads> {
        self.rows().iter().map(|r| r.reads()).collect()
    }
}

impl Default for RowSource {
    fn default() -> Self {
        RowSource::new(Vec::new)
    }
}

impl std::fmt::Debug for RowSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "RowSource({} rows)", self.rows().len())
    }
}

impl PartialEq for RowSource {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.build, &other.build) || self.reads() == other.reads()
    }
}

/// The engine's record on the control store under `reconciler/rows/`. Opened with one read of
/// every record, which `load` then answers: a store that cannot be read refuses the open, so the
/// engine never starts from an empty record it did not find.
pub struct ControlRecords {
    client: LcClient,
    held: Vec<(String, Record)>,
}

#[derive(Deserialize)]
struct Kept {
    row: String,
    record: Record,
}

impl ControlRecords {
    pub fn open(client: LcClient) -> Result<ControlRecords, String> {
        let said = client
            .answer(&[ROW_VERB, "list"])
            .map_err(|e| format!("reconciler records: {e}"))?;
        let kept: Vec<Kept> =
            serde_json::from_str(&said).map_err(|e| format!("reconciler records unparsed: {e}"))?;
        Ok(ControlRecords {
            client,
            held: kept.into_iter().map(|k| (k.row, k.record)).collect(),
        })
    }
}

impl RecordStore for ControlRecords {
    fn load(&self) -> Vec<(String, Record)> {
        self.held.clone()
    }

    fn put(&mut self, row: &str, record: &Record) -> Result<(), String> {
        let body = serde_json::to_string(record).map_err(|e| e.to_string())?;
        self.client
            .answer(&[ROW_VERB, "put", row, &body])
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    fn delete(&mut self, row: &str) -> Result<(), String> {
        self.client
            .answer(&[ROW_VERB, "delete", row])
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}

/// What woke the engine, as the handler sends it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Woken {
    Store(String),
    File(String),
    Unit(String),
    Forge(String),
}

impl Woken {
    fn wake(&self) -> Wake {
        match self {
            Woken::Store(k) => Wake::Store(k.clone()),
            Woken::File(p) => Wake::File(p.clone()),
            Woken::Unit(u) => Wake::Unit(u.clone()),
            Woken::Forge(k) => Wake::Forge(k.clone()),
        }
    }
}

/// One pass asked for: when it was asked, and what woke it. No wake is a tick that only time caused.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PassIn {
    pub at: u64,
    /// Whether the task's own tick asked, which is what the backstop period is counted on.
    pub tick: bool,
    pub woken: Vec<Woken>,
    #[serde(default)]
    pub stranded: BTreeSet<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PassOut {
    pub ran: Vec<String>,
    pub stepped: Vec<String>,
    pub errors: Vec<String>,
    /// When a row's own judgement or backoff falls due, which the handler arms a deadline for.
    pub due: Option<u64>,
    /// Builder calls the fleet row asked for; the handler asks the scheduler for them.
    #[serde(default)]
    pub calls: u64,
    /// The stranded-run row read what it was asked and found nothing left to do.
    #[serde(default)]
    pub stranded_settled: bool,
}

struct Running {
    engine: Engine,
    /// When the backstop last ran, or the first tick found the engine; the period is counted from it.
    anchor: Option<u64>,
}

pub struct RowHost {
    cfg: EngineConfig,
    source: RowSource,
    clock: Arc<dyn Clock>,
    client: LcClient,
    incidents: Mutex<Option<Box<dyn Incidents>>>,
    running: Mutex<Option<Running>>,
    /// Why the rows cannot be registered; it cannot change without a new start, so every pass says it.
    refused: Mutex<Option<String>>,
    metrics: Option<spira_otel::metrics::MetricsSink>,
}

impl RowHost {
    pub fn new(
        cfg: EngineConfig,
        source: RowSource,
        clock: Arc<dyn Clock>,
        client: LcClient,
        incidents: Box<dyn Incidents>,
    ) -> RowHost {
        RowHost {
            cfg,
            source,
            clock,
            client,
            incidents: Mutex::new(Some(incidents)),
            running: Mutex::new(None),
            refused: Mutex::new(None),
            metrics: None,
        }
    }

    /// The host `serve` runs: its engine pushes each pass's measures to the settings' metrics endpoint.
    pub fn from_settings(
        s: &Settings,
        clock: Arc<dyn Clock>,
        incidents: Box<dyn Incidents>,
    ) -> RowHost {
        let mut host = RowHost::new(
            s.reconciler_table,
            s.reconciler_rows.clone(),
            clock,
            LcClient::socket(&s.lc_socket),
            incidents,
        );
        host.metrics = Some(spira_otel::metrics::MetricsSink::for_component(
            s.metrics_endpoint.as_deref(),
            "spira-runtime",
        ));
        host
    }

    fn start(&self) -> Result<Running, String> {
        let records = ControlRecords::open(self.client.clone())?;
        let incidents = self
            .incidents
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
            .ok_or("the incident intake was spent by a start that failed")?;
        let mut engine = Engine::new(self.cfg, self.clock.clone(), Box::new(records), incidents);
        if let Some(sink) = &self.metrics {
            engine = engine.with_metrics(sink.clone());
        }
        for row in self.source.rows() {
            if let Err(e) = engine.register(row) {
                let why = format!("reconciler rows refused: {e}");
                *self.refused.lock().unwrap_or_else(|p| p.into_inner()) = Some(why.clone());
                return Err(why);
            }
        }
        Ok(Running {
            engine,
            anchor: None,
        })
    }

    /// Runs the wakes, then every row if a backstop period has passed since the last backstop, or
    /// just the rows whose judgement or backoff is due. The first tick after a start only starts the period.
    pub fn pass(&self, input: &PassIn) -> Result<PassOut, String> {
        if let Some(why) = self
            .refused
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
        {
            return Err(why);
        }
        let mut guard = self.running.lock().unwrap_or_else(|p| p.into_inner());
        if guard.is_none() {
            *guard = Some(self.start()?);
        }
        let Some(run) = guard.as_mut() else {
            return Err("the engine did not start".into());
        };
        let mut out = PassOut::default();
        *self
            .source
            .links
            .stranded
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = input.stranded.clone();
        let mut merge = |report: reconciler_engine::table::PassReport| {
            out.stranded_settled |= report.satisfied.iter().any(|r| r == STRANDED_ROW);
            out.ran.extend(report.ran);
            out.stepped.extend(report.stepped);
            out.errors
                .extend(report.store_errors.into_iter().chain(report.handoff_errors));
        };
        for woken in &input.woken {
            merge(run.engine.wake(&woken.wake()));
        }
        if input.tick && run.anchor.is_none() {
            run.anchor = Some(input.at);
        }
        let period_passed = input.tick
            && run
                .anchor
                .is_some_and(|anchor| input.at.saturating_sub(anchor) >= self.cfg.backstop_ms);
        let judgement_due = run
            .engine
            .next_row_due_ms()
            .is_some_and(|due| self.clock.now_ms() >= due);
        if period_passed {
            merge(run.engine.wake(&Wake::Backstop));
            run.anchor = Some(input.at);
        } else if judgement_due {
            merge(run.engine.wake(&Wake::Due));
        }
        out.due = run.engine.next_row_due_ms();
        out.calls = self
            .source
            .links
            .calls
            .swap(0, std::sync::atomic::Ordering::SeqCst);
        Ok(out)
    }
}

/// What the registered rows add to the `reconciler` task's wake.
pub fn files(s: &Settings) -> Vec<std::path::PathBuf> {
    s.reconciler_rows
        .reads()
        .into_iter()
        .flat_map(|r| r.files)
        .map(std::path::PathBuf::from)
        .collect()
}

pub fn forge_kinds(s: &Settings) -> BTreeSet<runtime::ForgeKind> {
    let declared: BTreeSet<String> = s
        .reconciler_rows
        .reads()
        .into_iter()
        .flat_map(|r| r.forge)
        .collect();
    runtime::ForgeKind::ALL
        .into_iter()
        .filter(|k| declared.contains(k.as_str()))
        .collect()
}

/// A prefix as the `'static` string a wake holds, kept once however often the registration is built.
fn interned(prefix: String) -> &'static str {
    static KEPT: std::sync::Mutex<BTreeSet<&'static str>> = std::sync::Mutex::new(BTreeSet::new());
    let mut kept = KEPT.lock().unwrap_or_else(|p| p.into_inner());
    match kept.get(prefix.as_str()) {
        Some(held) => held,
        None => {
            let held: &'static str = Box::leak(prefix.into_boxed_str());
            kept.insert(held);
            held
        }
    }
}

/// `base` with what the registered rows declare added: their store prefixes and forge kinds, and the moved keys delivered with each run.
pub fn wake_of(s: &Settings, mut base: runtime::Wake) -> runtime::Wake {
    let mut prefixes: BTreeSet<&'static str> = base.reads.iter().copied().collect();
    prefixes.extend(
        s.reconciler_rows
            .reads()
            .into_iter()
            .flat_map(|r| r.prefixes)
            .map(interned),
    );
    base.reads = prefixes.into_iter().collect();
    for kind in forge_kinds(s) {
        if !base.forge.contains(&kind) {
            base.forge.push(kind);
        }
    }
    base.keys = base.keys || !s.reconciler_rows.reads().is_empty();
    base
}

/// A backstop pass is pushed to the metrics endpoint as `spira_reconciler_passes`.
pub fn declared() -> Vec<crate::compose::Declared> {
    use crate::compose::{Declared, Delivery};
    let drive = |hosted: &crate::compose::Hosted, drive: &crate::compose::Drive| {
        let pass = |at: u64| {
            let input = PassIn {
                at,
                tick: true,
                ..PassIn::default()
            };
            hosted
                .run(
                    crate::watchers::reconciler_rows::PASS,
                    &serde_json::to_string(&input).map_err(|e| e.to_string())?,
                )
                .map(|_| ())
        };
        pass(hosted.clock.now_ms())?;
        (drive.advance_ms)(drive.settings.reconciler_table.backstop_ms + 1_000);
        pass(hosted.clock.now_ms())
    };
    vec![Declared {
        delivers: Delivery::Metric("spira_reconciler_passes"),
        drive,
    }]
}
