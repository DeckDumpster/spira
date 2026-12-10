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

pub const BOOT_RETRY_FIRST_MS: u64 = 250;
pub const BOOT_RETRY_CEILING_MS: u64 = 1_000;

/// The installed store views, the table of the revision applied to them, and the store's socket.
pub type StoreViews = (
    Arc<store_view::Projection>,
    Arc<store::ChangeTable>,
    PathBuf,
);

/// Every group's rows with what the host cannot read from a row: the effects several rows share,
/// each effect's class, and the hooks the groups hand it.
pub struct Composition<S: 'static, E: 'static> {
    /// Every group's rows, in boot order.
    pub groups: &'static [&'static [Task<S, E>]],
    /// Effects more than one task emits, each with its runner.
    pub shared: &'static [(&'static str, Runner<E>)],
    /// Shared effects that run through a halt whichever task asks for them.
    pub signal_effects: &'static [&'static str],
    /// The class of each effect, by group; a name no group lists runs under `Host`.
    pub classes: &'static [&'static [(&'static str, EffectClass)]],
    /// The class of the effects no single group owns.
    pub shared_classes: &'static [(&'static str, EffectClass)],
    /// Every task the release declares, with its default mode.
    pub declared: &'static [crate::modes::Declared],
    /// Forge kinds the composition admits beyond those its rows declare.
    pub extra_forge_kinds: fn(&S) -> BTreeSet<runtime::ForgeKind>,
    /// The registered name of the `unit.ran` source.
    pub unit_ran: &'static str,
    /// Why a re-pin of `key` must wait, when a group is mid-act on it.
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
        self.groups.iter().flat_map(|g| g.iter())
    }

    /// Every task of the composed groups, in boot order, each in its effective mode,
    /// on its row's plane, with its row's signal effects and the shared ones let through a halt.
    /// The settings' constructor refuses a declared task no group has a row for, and a row nothing declares.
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
            .chain(s.checks().into_iter().flat_map(|c| c.reg.wake.unwrap_or_default().reads))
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
            .chain(s.checks().into_iter().flat_map(|c| c.reg.wake.unwrap_or_default().files))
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
            for (name, r) in self
                .all()
                .flat_map(|t| t.runners.iter())
                .chain(self.shared)
            {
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

    /// The class `spec` runs under. A name no group lists has no runner either; it runs, and
    /// fails at once, under Host.
    pub fn class(&self, spec: &EffectSpec) -> EffectClass {
        self.classes
            .iter()
            .flat_map(|c| c.iter())
            .chain(self.shared_classes)
            .find(|(name, _)| *name == spec.name)
            .map_or(EffectClass::Host, |(_, class)| *class)
    }

    /// `bound` is how long the journal may stay unanswered before the open gives up.
    pub fn open_engine(
        &self,
        s: &S,
        edges: EngineEdges,
        extra: Vec<Registration>,
        bound: Duration,
    ) -> runtime::Result<Engine> {
        let EngineEdges {
            journal,
            clock,
            marker,
            sink,
        } = edges;
        let mut regs = self.registrations(s);
        regs.extend(extra);
        let mut engine = Engine::open_with(journal, clock, regs, 0, boot_retry(s, bound))?;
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

    /// Everything that must finish before the dispatch loop can start. The journal is asked for at
    /// most half of `deadline`, so a store that cannot tell is reported here with time left to print it.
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
            .open_engine(s, edges, vec![], startup.deadline / 2)
            .map_err(|e| stamped(&format!("spira-runtime: startup, journal boot: {e}")))?;
        let engine = engine.with_status_board(board);
        startup.enter("store::start");
        let lc_socket = &s.host().lc_socket;
        let store = store::start(lc_socket, &self.watched_prefixes(s))
            .map(|(views, table)| (views, table, lc_socket.clone()))
            .inspect_err(|e| {
                eprintln!(
                    "{}",
                    stamped(&format!(
                        "spira-runtime: no store views, no store change wakes a task: {e}"
                    ))
                )
            })
            .ok(); // loop-safe: runs on the startup offload thread
        let changes = store
            .as_ref()
            .map_or_else(Default::default, |(_, table, _)| table.clone());
        let mut engine = engine
            .with_sweep(s.host().sweep_secs * 1000, changes)
            .with_facts(Arc::new(crate::facts::StoreFacts {
                lc_socket: lc_socket.clone(),
                bound: crate::facts::FETCH_BOUND,
            }));
        startup.enter("declare_tasks");
        self.declare_tasks(&mut engine, s);
        Ok((engine, store))
    }
}

fn boot_retry<S: Pinned>(s: &S, bound: Duration) -> runtime::engine::BootRetry {
    runtime::engine::BootRetry {
        first_ms: BOOT_RETRY_FIRST_MS,
        ceiling_ms: BOOT_RETRY_CEILING_MS,
        bound_ms: bound.as_millis() as u64,
        store: format!("the journal store at {}", s.host().lc_socket.display()),
        // waits-on: the journal store's next answer; cap `bound`
        sleep: Arc::new(|ms| std::thread::sleep(std::time::Duration::from_millis(ms))),
    }
}

/// Where startup is and what the journal last said, for the line written if it never finishes.
pub struct Startup {
    deadline: Duration,
    step: std::sync::Mutex<&'static str>,
    last_answer: std::sync::Mutex<String>,
}

impl Startup {
    pub fn new(deadline: Duration) -> Self {
        Startup {
            deadline,
            step: Default::default(),
            last_answer: Default::default(),
        }
    }

    fn enter(&self, step: &'static str) {
        *self.step.lock().unwrap_or_else(|p| p.into_inner()) = step;
    }

    fn heard(&self, answer: &str) {
        *self.last_answer.lock().unwrap_or_else(|p| p.into_inner()) = answer.to_string();
    }

    pub fn unfinished(&self) -> String {
        let deadline = self.deadline;
        let step = *self.step.lock().unwrap_or_else(|p| p.into_inner());
        let answer = self
            .last_answer
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let heard = if answer.is_empty() {
            "no journal answer yet".to_string()
        } else {
            format!("last journal answer: {answer}")
        };
        stamped(&format!(
            "spira-runtime: startup did not finish within {deadline:?}: still in {step}; {heard}"
        ))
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
    fn boot(&self) -> runtime::Result<runtime::journal::Boot> {
        self.inner.boot().inspect_err(|e| self.startup.heard(&e.0))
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
