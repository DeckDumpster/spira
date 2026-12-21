//! What the host does with the rows the composition hands it: registers and wakes them, opens
//! the engine over them, and runs the effects they ask for. It reads no row's contents.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use runtime::pools::EffectClass;
use runtime::{EffectSpec, Engine, Journal, Marker, Registration, Value, WideSink};
use task_kernel::topics::topics_for;
use task_kernel::{Runner, Task};

use crate::settings::Pinned;
use crate::{stamped, store};

/// How long the journal boot waits for the store: as long as an activation waits for a restarted
/// store's first answer, so a store restart never outlasts the scheduler's start.
pub const JOURNAL_BOOT_BOUND: Duration = runtime::socket::STORE_RESTART;
/// How long the whole start may take: the journal boot, one call past it, and the steps after it.
pub const START_BOUND: Duration = Duration::from_secs(100);
/// One journal call's deadline: the slot an ask is given before the next.
pub const JOURNAL_CALL: Duration = runtime::socket::DEADLINE;

/// The installed store views, the table of the revision applied to them, and the store's socket.
pub type StoreViews = (
    Arc<store_view::Projection>,
    Arc<store::ChangeTable>,
    PathBuf,
);

/// Every decider's row with what the host cannot read from a row: the effects several rows share,
/// each effect's class, and the hooks the host hands it.
pub struct Composition<S: 'static, E: 'static> {
    /// Every row, in boot order.
    pub rows: &'static [Task<S, E>],
    /// Effects more than one task emits, each with its runner.
    pub shared: &'static [(&'static str, Runner<E>)],
    /// Shared effects that run through a halt whichever task asks for them.
    pub signal_effects: &'static [&'static str],
    /// The class of each effect a row's requests run in; a name nothing lists runs under `Host`.
    pub classes: &'static [(&'static str, EffectClass)],
    /// The class of the effects no single row owns.
    pub shared_classes: &'static [(&'static str, EffectClass)],
    /// Every task the release declares, with its default mode.
    pub declared: &'static [crate::modes::Declared],
    /// Forge kinds the composition admits beyond those its rows declare.
    pub extra_forge_kinds: fn(&S) -> BTreeSet<runtime::ForgeKind>,
    /// The registered name of the `unit.ran` source.
    pub unit_ran: &'static str,
    /// Why a re-pin of `key` must wait, when a decider is mid-act on it.
    pub repin_hold: fn(&Engine, &str) -> Option<&'static str>,
    pub routes: OnceLock<BTreeMap<&'static str, Runner<E>>>,
}

/// A check the engine runs for itself: its registration and the tick it is declared with.
pub struct Check {
    pub reg: Registration,
    pub boot: (&'static str, &'static str, runtime::EventKind),
}

/// What the engine is opened over.
pub struct EngineEdges {
    pub journal: Arc<dyn Journal>,
    pub clock: Arc<dyn runtime::ports::Clock>,
    pub marker: Arc<dyn Marker>,
    pub sink: Arc<dyn WideSink>,
}

impl<S: Pinned, E: 'static> Composition<S, E> {
    pub fn all(&self) -> impl Iterator<Item = &'static Task<S, E>> {
        self.rows.iter()
    }

    /// Every task, in boot order, each in its effective mode,
    /// on its row's plane, with its row's signal effects and the shared ones let through a halt.
    /// The settings' constructor refuses a declared task no row exists for, and a row nothing declares.
    pub fn registrations(&self, s: &S) -> Vec<Registration> {
        let mut regs = crate::modes::apply(
            self.all().map(|t| self.registration(t, s)).collect(),
            &s.host().effective_modes,
        )
        .expect("the settings checked the task modes");
        regs.extend(s.checks().into_iter().map(|c| c.reg.as_check()));
        regs
    }

    /// Row `t`'s registration as `registrations` builds it, before its mode is applied.
    pub fn registration(&self, t: &Task<S, E>, s: &S) -> Registration {
        self.waking(
            t,
            s,
            (t.build)(s)
                .with_plane(t.plane)
                .with_signal_effects(t.signal)
                .with_signal_effects(self.signal_effects)
                .with_effects(t.effects),
        )
    }

    /// `reg` with the wake its row declares: the store prefixes and files it decides from, and its period if its duty is one.
    pub fn waking(&self, t: &Task<S, E>, s: &S, reg: Registration) -> Registration {
        reg.with_wake(self.wake(t, s))
    }

    /// The wake row `t` declares under `s`.
    pub fn wake(&self, t: &Task<S, E>, s: &S) -> runtime::Wake {
        let run_dir = &s.host().run_dir;
        let ignored = if (t.files)(s).contains(run_dir) {
            vec![run_dir.join(watchdog::RESTARTS_FILE)]
        } else {
            vec![]
        };
        task_kernel::wake::of(t, s, vec![], ignored)
    }

    /// Tells the engine every row's tick and every check's, and runs none: each runs when one of its causes delivers.
    pub fn declare_tasks(&self, engine: &mut Engine, s: &S) {
        for t in self.all() {
            let (_, stream, kind) = (t.boot)();
            engine.declare(t.name, stream, kind);
        }
        for c in s.checks() {
            let (_, stream, kind) = c.boot;
            engine.declare(&c.reg.name, stream, kind);
        }
    }

    /// What a start gives an engine under its sweep, for a driver with no sources to give it: every
    /// row's tick, each declared file once, and the store views' first load at `rev`.
    pub fn start_causes(&self, engine: &mut Engine, s: &S, rev: u64) {
        use runtime::Executor;
        self.declare_tasks(engine, s);
        let files = crate::sources::files::at_start(&self.watched_files(s));
        let store = runtime::StoreChanged {
            rev,
            keys: vec![],
            reload: true,
            after: None,
            unmoved: vec![],
        };
        for sub in [files.submit(), store.submit()] {
            engine
                .submit(&sub.id, &sub.stream, sub.kind)
                .expect("a start's causes are accepted");
        }
    }

    /// The prefixes every `Only` row declares, each once: what the store's projection must keep current.
    pub fn watched_prefixes(&self, s: &S) -> Vec<&'static str> {
        let mut all: Vec<&'static str> = self
            .all()
            .flat_map(|t| t.reads.prefixes().iter().copied())
            .chain(
                s.checks()
                    .into_iter()
                    .flat_map(|c| c.reg.wake.unwrap_or_default().reads),
            )
            .collect();
        all.sort_unstable();
        all.dedup();
        all
    }

    /// Every file and directory any row declares under `s`, each once: what the files source must watch.
    pub fn watched_files(&self, s: &S) -> Vec<PathBuf> {
        let mut all: Vec<PathBuf> = self
            .all()
            .flat_map(|t| (t.files)(s))
            .chain(
                s.checks()
                    .into_iter()
                    .flat_map(|c| c.reg.wake.unwrap_or_default().files),
            )
            .collect();
        all.sort_unstable();
        all.dedup();
        all
    }

    /// Every forge kind any row declares: what the forge source admits.
    pub fn forge_kinds(&self, s: &S) -> BTreeSet<runtime::ForgeKind> {
        self.all()
            .flat_map(|t| t.forge.iter().copied())
            .chain((self.extra_forge_kinds)(s))
            .collect()
    }

    /// Every topic filter any row declares, each once: what the `topic.changed` source subscribes to.
    pub fn declared_topics(&self, s: &S) -> Vec<String> {
        let mut all: Vec<String> = self.all().flat_map(|t| topics_for(t, s)).collect();
        all.sort_unstable();
        all.dedup();
        all
    }

    /// The stream of the booted task named `task`, where its `unit.ran` lands.
    pub fn stream_of(&self, task: &str) -> Option<String> {
        self.all()
            .find(|t| t.name == task)
            .map(|t| t.stream().to_string())
    }

    /// Every runner by effect name. A name owned twice keeps the first.
    pub fn routes(&self) -> &BTreeMap<&'static str, Runner<E>> {
        self.routes.get_or_init(|| {
            let mut out = BTreeMap::new();
            for (name, r) in self.all().flat_map(|t| t.runners.iter()).chain(self.shared) {
                out.entry(*name).or_insert(*r);
            }
            out
        })
    }

    /// Runs the effect `spec` names on `env`.
    pub fn run(&self, env: &E, key: &str, spec: &EffectSpec) -> Result<String, String> {
        match self.routes().get(spec.name.as_str()) {
            Some(runner) => runner(env, key, spec),
            None => Err(format!("no runner for effect {}", spec.name)),
        }
    }

    /// The class `spec` runs under. A name no row lists has no runner either; it runs, and
    /// fails at once, under Host.
    pub fn class(&self, spec: &EffectSpec) -> EffectClass {
        self.classes
            .iter()
            .chain(self.shared_classes)
            .find(|(name, _)| *name == spec.name)
            .map_or(EffectClass::Host, |(_, class)| *class)
    }

    /// `retry` is how the open waits for a journal that cannot tell.
    pub fn open_engine(
        &self,
        s: &S,
        edges: EngineEdges,
        extra: Vec<Registration>,
        retry: runtime::engine::BootRetry,
    ) -> runtime::Result<Engine> {
        let EngineEdges {
            journal,
            clock,
            marker,
            sink,
        } = edges;
        let mut regs = self.registrations(s);
        regs.extend(extra);
        let mut engine = Engine::open_with(journal, clock, regs, 0, retry)?;
        if s.host().run_dir.join("world.halted").exists() {
            engine.halt_at_boot("the world's halt stamp is present at boot")?;
        }
        engine
            .with_sink(sink)
            .with_baseline(vec![
                (
                    "runtime.version".into(),
                    Value::from(env!("CARGO_PKG_VERSION")),
                ),
                ("config.hash".into(), Value::from(s.hash())),
            ])
            .with_stall_limit(s.host().stall_limit)
            .with_marker(marker)
            .map(|e| {
                e.with_routine_units(vec![spira_config::unit::unit_name(
                    "watchdog", "service", "*",
                )])
            })
    }

    /// Everything that must finish before the dispatch loop can start. The journal is waited for
    /// up to `startup`'s journal bound, which leaves time inside its whole bound to report a store that never answered.
    pub fn start_engine(
        &self,
        s: &S,
        edges: EngineEdges,
        board: Arc<runtime::engine::StatusBoard>,
        startup: &Arc<Startup>,
    ) -> Result<(Engine, Option<StoreViews>), String> {
        startup.enter("journal boot");
        let edges = EngineEdges {
            journal: Arc::new(Overheard {
                inner: edges.journal,
                startup: startup.clone(),
            }),
            ..edges
        };
        let engine = self
            .open_engine(s, edges, vec![], startup.retry(s))
            .map_err(|e| {
                stamped(&format!(
                    "spira-runtime: startup, journal boot: {e}; {}",
                    startup.reads()
                ))
            })?;
        let engine = engine.with_status_board(board);
        startup.enter("store::start");
        let lc_socket = &s.host().lc_socket;
        let store = store::start(lc_socket, &self.watched_prefixes(s))
            .map(|(views, table)| (views, table, lc_socket.clone()));
        let facts = Arc::new(crate::facts::StoreFacts {
            lc_socket: lc_socket.clone(),
            bound: crate::facts::FETCH_BOUND,
        });
        let (mut engine, store) = match store {
            Ok((views, table, socket)) => (
                engine.with_sweep(s.host().sweep_secs * 1000, table.clone()),
                Some((views, table, socket)),
            ),
            Err(e) => {
                eprintln!(
                    "{}",
                    stamped(&format!(
                        "spira-runtime: no store views, no store change wakes a task: {e}"
                    ))
                );
                (engine.without_store_views(&e), None)
            }
        };
        engine = engine.with_facts(facts);
        startup.enter("declare_tasks");
        self.declare_tasks(&mut engine, s);
        Ok((engine, store))
    }
}

/// Returns when the store says it is ready, or once the milliseconds given have passed.
pub type StoreReady = Arc<dyn Fn(u64) + Send + Sync>;

/// Where startup is, what the journal has answered and what it was last asked, for the line written
/// if startup gives up.
pub struct Startup {
    whole: Duration,
    journal: Duration,
    ready: StoreReady,
    step: std::sync::Mutex<&'static str>,
    last_answer: std::sync::Mutex<String>,
    answered: std::sync::atomic::AtomicU64,
    asking: std::sync::Mutex<Option<String>>,
}

impl Startup {
    /// A start bounded by `whole`, whose journal boot waits on `ready` for at most `journal`.
    pub fn new(whole: Duration, journal: Duration, ready: StoreReady) -> Self {
        Startup {
            whole,
            journal,
            ready,
            step: Default::default(),
            last_answer: Default::default(),
            answered: Default::default(),
            asking: Default::default(),
        }
    }

    fn enter(&self, step: &'static str) {
        *self.step.lock().unwrap_or_else(|p| p.into_inner()) = step;
    }

    fn heard(&self, answer: &str) {
        *self.last_answer.lock().unwrap_or_else(|p| p.into_inner()) = answer.to_string();
    }

    fn attempt(&self) {
        self.answered.store(0, std::sync::atomic::Ordering::SeqCst);
        *self.asking.lock().unwrap_or_else(|p| p.into_inner()) = None;
    }

    fn retry<S: Pinned>(&self, s: &S) -> runtime::engine::BootRetry {
        runtime::engine::BootRetry {
            call_ms: JOURNAL_CALL.as_millis() as u64,
            bound_ms: self.journal.as_millis() as u64,
            store: format!("the journal store at {}", s.host().lc_socket.display()),
            ready: self.ready.clone(),
        }
    }

    /// How many journal reads the latest boot attempt had answered, and the read it was waiting on.
    pub fn reads(&self) -> String {
        let answered = self.answered.load(std::sync::atomic::Ordering::SeqCst);
        match &*self.asking.lock().unwrap_or_else(|p| p.into_inner()) {
            Some(read) => format!("{answered} journal read(s) answered, waiting on `{read}`"),
            None => format!("{answered} journal read(s) answered, none outstanding"),
        }
    }

    pub fn unfinished(&self) -> String {
        let whole = self.whole;
        let step = *self.step.lock().unwrap_or_else(|p| p.into_inner());
        let answer = self
            .last_answer
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let heard = if answer.is_empty() {
            "no journal read failed".to_string()
        } else {
            format!("last journal failure: {answer}")
        };
        stamped(&format!(
            "spira-runtime: startup did not finish within {whole:?}: still in {step}; {}; {heard}",
            self.reads()
        ))
    }
}

impl runtime::journal::BootReads for Startup {
    fn asking(&self, read: &str) {
        *self.asking.lock().unwrap_or_else(|p| p.into_inner()) = Some(read.to_string());
    }

    fn answered(&self) {
        self.answered
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        *self.asking.lock().unwrap_or_else(|p| p.into_inner()) = None;
    }
}

struct Overheard {
    inner: Arc<dyn Journal>,
    startup: Arc<Startup>,
}

impl Journal for Overheard {
    fn record(&self, ev: &runtime::Event) {
        self.inner.record(ev)
    }
    fn record_memory_only(&self, ev: &runtime::Event) {
        self.inner.record_memory_only(ev)
    }
    fn committed(&self, ids: &[String], at: u64) {
        self.inner.committed(ids, at)
    }
    fn boot(&self) -> runtime::Result<runtime::journal::Boot> {
        self.startup.attempt();
        self.inner
            .boot_heard(self.startup.as_ref())
            .inspect_err(|e| self.startup.heard(&e.0))
    }
    fn commit(&self, turn: &runtime::journal::Turn) -> runtime::Result<()> {
        self.inner.commit(turn)
    }
    fn poison(&self, p: &runtime::journal::Poison) -> runtime::Result<()> {
        self.inner.poison(p)
    }
    fn poisoned(
        &self,
        stream: &runtime::StreamKey,
    ) -> runtime::Result<Option<runtime::journal::Poison>> {
        self.inner.poisoned(stream)
    }
    fn poisoned_all(&self) -> runtime::Result<Vec<runtime::journal::Poison>> {
        self.inner.poisoned_all()
    }
    fn shipped(&self) -> Option<spira_otel::vlogs::ShipCounts> {
        self.inner.shipped()
    }
}

#[cfg(test)]
mod tests {
    use runtime::journal::BootReads;

    use super::*;

    #[test_id(tcmtovh)]
    #[test]
    fn the_journal_wrapped_for_startup_still_hears_a_turn_committed_and_a_memory_only_event() {
        let inner = runtime::MemJournal::new();
        let startup = Startup::new(START_BOUND, JOURNAL_BOOT_BOUND, Arc::new(|_| {}));
        let wrapped = Overheard {
            inner: inner.clone(),
            startup: Arc::new(startup),
        };
        let ev = runtime::Event {
            id: runtime::EventId("e1".into()),
            stream: runtime::StreamKey("s".into()),
            kind: runtime::EventKind::new("t", ""),
            at: 0,
            cause: None,
            correlation: runtime::event::CorrelationId("e1".into()),
        };
        wrapped.record_memory_only(&ev);
        wrapped.committed(&["e2".to_string()], 0);
        assert_eq!(inner.memory_only_ids(), ["e1"]);
        assert_eq!(inner.committed_ids(), ["e2"]);
    }

    #[test_id(tcmtovi)]
    #[test]
    fn a_turn_committed_through_the_wrapped_journal_ships_a_record_naming_its_event_ids() {
        use std::io::{Read as _, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (lines, received) = std::sync::mpsc::channel::<serde_json::Value>();
        std::thread::spawn(move || {
            for mut conn in listener.incoming().flatten() {
                let mut raw = Vec::new();
                let mut buf = [0u8; 4096];
                let body = loop {
                    let n = conn.read(&mut buf).unwrap_or(0);
                    raw.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&raw).into_owned();
                    if let Some((head, body)) = text.split_once("\r\n\r\n") {
                        let len = head
                            .to_lowercase()
                            .split("content-length: ")
                            .nth(1)
                            .and_then(|l| l.split("\r\n").next()?.parse::<usize>().ok())
                            .unwrap_or(0);
                        if body.len() >= len || n == 0 {
                            break body.to_string();
                        }
                    }
                    if n == 0 {
                        break String::new();
                    }
                };
                let _ = conn.write_all(b"HTTP/1.0 200 OK\r\n\r\n");
                for line in body.lines() {
                    let _ = lines.send(serde_json::from_str(line).unwrap());
                }
            }
        });
        let shipper = spira_otel::vlogs::Shipper::start(&url);
        let inner = runtime::socket::SocketJournal::new("nowhere.sock", shipper).as_writer(
            runtime::socket::Start {
                writer: "w1".into(),
                program: "p".into(),
                commit: "c".into(),
                configuration: "h".into(),
                at: 1,
            },
        );
        let wrapped = Overheard {
            inner: Arc::new(inner),
            startup: Arc::new(Startup::new(
                START_BOUND,
                JOURNAL_BOOT_BOUND,
                Arc::new(|_| {}),
            )),
        };
        wrapped.committed(&["e2".to_string(), "e3".to_string()], 7);
        let shipped = loop {
            let record = received.recv().unwrap();
            if record["kind_tag"] == runtime::socket::TURN_COMMITTED {
                break record;
            }
        };
        assert_eq!(shipped["writer"], "w1");
        assert_eq!(shipped["body"], r#"["e2","e3"]"#);
    }

    #[test_id(tltijvx)]
    #[test]
    fn a_start_cut_at_its_bound_names_the_step_the_reads_answered_and_the_read_outstanding() {
        let startup = Startup::new(START_BOUND, JOURNAL_BOOT_BOUND, Arc::new(|_| {}));
        startup.enter("journal boot");
        startup.attempt();
        startup.asking("journal state");
        startup.answered();
        startup.asking("journal state --after k1");
        let line = startup.unfinished();
        assert!(
            line.contains(&format!(
                "startup did not finish within {START_BOUND:?}: still in journal boot"
            )),
            "{line}"
        );
        assert!(
            line.contains("1 journal read(s) answered, waiting on `journal state --after k1`"),
            "{line}"
        );
        assert!(line.contains("no journal read failed"), "{line}");
    }
}
