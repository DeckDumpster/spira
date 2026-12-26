//! The one composition `spira-runtime serve` hosts: the engine's sink, the effect runners and the
//! sources, built from `Settings` and the process's edges. A test builds it from the same
//! function with a double at each edge.

use std::sync::Arc;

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
use runtime_host::sources::forge_hook::{Counts, Repositories};
use runtime_host::StoreViews;
use spira_otel::logs::LogSink;
use spira_otel::metrics::MetricsSink;

use crate::tasks::COMPOSITION;
use crate::{Effects, Settings};

/// What the composition reaches outside `Settings`: the broker, mail, the unit backend, the log
/// directory, the in-flight marker and the VM pool. The lifecycle store socket and the metrics endpoint are `Settings`'.
pub struct Edges {
    pub dial: Dial,
    pub mail: mail::env::Env,
    pub units: Backend,
    pub logs: LogSink,
    pub log_queue: usize,
    pub debug: bool,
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
    /// Where the `forge.changed` source pushes tier times.
    pub metrics_endpoint: Option<String>,
    pub units: Backend,
    pub marker: Arc<dyn Marker>,
    pub clock: Arc<dyn Clock>,
    /// What the start-up step that holds the scheduler's code in memory found and the kernel counts.
    pub code: ports::code_hold::Record,
}

type LogAttr = (String, spira_otel::logs::Attr);

/// Holds this process's code in memory and records it, as the start record's `code.*` fields.
fn hold_code(emit: &dyn Fn(&str, &[LogAttr])) -> ports::code_hold::Record {
    let code = ports::code_hold::hold_process();
    let attrs: Vec<(String, spira_otel::logs::Attr)> = code
        .fields()
        .into_iter()
        .map(|(k, v)| {
            let v = match v {
                ports::code_hold::FieldValue::Int(n) => spira_otel::logs::Attr::Int(n as i64),
                ports::code_hold::FieldValue::Str(s) => spira_otel::logs::Attr::Str(s),
            };
            (k.to_string(), v)
        })
        .collect();
    emit("spira-runtime start", &attrs);
    code
}

pub fn compose(settings: &Settings, edges: Edges) -> Hosted {
    let code = hold_code(&|body, attrs| edges.logs.emit(body, attrs));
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
    let operator_mail = edges.mail.for_operator();
    let effects = Arc::new(Effects {
        dial: edges.dial.clone(),
        refs: refs(edges.dial.clone()),
        pr_topics: runtime_host::pr_topics::PrPublishers::dialing(edges.dial),
        world: settings.world.clone(),
        mail: Some(Arc::new(operator_mail)),
        units: Some(edges.units.units()),
        board: Some(board.clone()),
        forge_catchup: Some(catchup.clone()),
        programs: edges.programs,
        ..Effects::default()
    });
    Hosted {
        metrics_endpoint: settings.host.metrics_endpoint.clone(),
        sink,
        effects,
        board,
        catchup,
        forge_counts,
        units: edges.units,
        marker: edges.marker,
        clock: edges.clock,
        code,
    }
}

impl Hosted {
    /// The sources, not yet started: the unit manager the effects run on is the one `unit.ran` reads.
    pub fn sources(
        &self,
        settings: &Settings,
        cfg: &dyn Fn(&str) -> Result<String, String>,
        store: Option<StoreViews>,
        repos: Repositories,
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
        repos: Repositories,
    ) -> runtime_host::sources::forge_hook::Admit {
        runtime_host::sources::forge_hook::Admit {
            repos: repos.slugs,
            names: repos.names,
            dial: Some(self.effects.dial.clone()),
            metrics_endpoint: self.metrics_endpoint.clone(),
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
        watchdog_period_ms: Option<u64>,
    ) -> ServeOpts {
        ServeOpts {
            kick: Some(kick),
            max_sleep_ms,
            sink: Some(self.sink.clone()),
            pool: None,
            before_turn: Some(before_turn),
            turn_budget: None,
            sampler: Some(runtime::turnwait::Sampler::new(Arc::new(
                runtime::turnwait::ProcProbe::new(),
            ))),
            watchdog_period_ms,
        }
    }
}

fn refs(dial: Dial) -> spira_pub::refs::RefBus {
    spira_pub::refs::RefBus::with(move || dial.publisher("ref-moves"))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;

    use runtime::journal::{Boot, BootReads, Poison, Turn};
    use runtime::ports::{Clock, VirtualClock};
    use runtime::{Engine, Journal, MemJournal, NullMarker, NullSink, RuntimeError, StreamKey};
    use runtime_host::composition::{
        EngineEdges, Startup, StoreReady, JOURNAL_BOOT_BOUND, JOURNAL_CALL, START_BOUND,
    };

    use super::{compose, Edges};
    use crate::tasks::COMPOSITION;
    use crate::Settings;
    use runtime::units::Backend;
    use runtime_host::dial::Dial;
    use runtime_host::sources::forge_hook::Repositories;
    use spira_otel::logs::LogSink;

    /// A store on a virtual clock: it refuses every read until `up_at`, each read then takes
    /// `read_ms`, and after `answers` reads in one boot it stops answering.
    struct Store {
        clock: VirtualClock,
        up_at: u64,
        pages: u64,
        read_ms: u64,
        answers: u64,
        inner: Arc<MemJournal>,
    }

    impl Store {
        fn answering(clock: &VirtualClock) -> Self {
            Store {
                clock: clock.clone(),
                up_at: 0,
                pages: 1,
                read_ms: 0,
                answers: u64::MAX,
                inner: MemJournal::new(),
            }
        }

        fn read(&self, n: u64) -> runtime::Result<()> {
            if self.clock.now_ms() < self.up_at {
                return Err(RuntimeError::cannot_tell(
                    "cannot tell: spira-lc is not answering on d/sock: Connection refused",
                ));
            }
            self.clock.advance(self.read_ms);
            if n >= self.answers {
                return Err(RuntimeError::cannot_tell(
                    "cannot tell: spira-lc took the journal request but its reply was lost (no reply)",
                ));
            }
            Ok(())
        }
    }

    impl Journal for Store {
        fn record(&self, _: &runtime::Event) {}
        fn boot(&self) -> runtime::Result<Boot> {
            self.boot_heard(&())
        }
        fn boot_heard(&self, reads: &dyn BootReads) -> runtime::Result<Boot> {
            let names = (0..self.pages)
                .map(|p| match p {
                    0 => "journal state".to_string(),
                    p => format!("journal state --after k{p}"),
                })
                .chain(["journal open-effects".into(), "journal due".into()]);
            for (n, name) in names.enumerate() {
                reads.asking(&name);
                self.read(n as u64)?;
                reads.answered();
            }
            Ok(Boot::default())
        }
        fn commit(&self, t: &Turn) -> runtime::Result<()> {
            self.inner.commit(t)
        }
        fn poison(&self, p: &Poison) -> runtime::Result<()> {
            self.inner.poison(p)
        }
        fn poisoned(&self, s: &StreamKey) -> runtime::Result<Option<Poison>> {
            self.inner.poisoned(s)
        }
        fn poisoned_all(&self) -> runtime::Result<Vec<Poison>> {
            self.inner.poisoned_all()
        }
    }

    /// Wakes at `up_at`, the store's restart, or when the wait it is given runs out; counts its waits.
    fn ready_at(clock: &VirtualClock, up_at: u64, waits: Arc<AtomicU64>) -> StoreReady {
        let clock = clock.clone();
        Arc::new(move |ms| {
            waits.fetch_add(1, Ordering::SeqCst);
            let now = clock.now_ms();
            clock.advance_to(up_at.max(now).min(now + ms));
        })
    }

    /// The store views' own client retries on this, not on the wall clock: no view store answers here.
    #[derive(Default)]
    struct ViewsPace(AtomicU64);

    impl spira_store::lifecycle_row::Pace for ViewsPace {
        fn now(&self) -> std::time::Duration {
            std::time::Duration::from_millis(self.0.load(Ordering::SeqCst))
        }
        fn sleep(&self, d: std::time::Duration) {
            self.0.fetch_add(d.as_millis() as u64, Ordering::SeqCst);
        }
    }

    fn start(store: Store, waits: Arc<AtomicU64>) -> Result<Engine, String> {
        let settings = Settings::from_lookup(&crate::fixture::lookup()).expect("settings");
        let clock = store.clock.clone();
        let startup = Arc::new(Startup::new(
            START_BOUND,
            JOURNAL_BOOT_BOUND,
            ready_at(&clock, store.up_at, waits),
        ));
        let pace = Arc::new(ViewsPace::default());
        spira_store::lc_call::paced(pace, || {
            COMPOSITION.start_engine(
                &settings,
                EngineEdges {
                    journal: Arc::new(store),
                    clock: Arc::new(clock),
                    marker: Arc::new(NullMarker),
                    sink: Arc::new(NullSink),
                },
                Arc::default(),
                &startup,
            )
        })
        .map(|(engine, _)| engine)
    }

    #[test_id(tcdh0ld)]
    #[cfg_attr(
        not(target_os = "linux"),
        ignore = "the locked size is read from /proc"
    )]
    #[test]
    fn the_composition_holds_the_code_and_records_what_the_kernel_counts() {
        let settings = Settings::from_lookup(&crate::fixture::lookup()).expect("settings");
        let clock = Arc::new(VirtualClock::new(0));
        let home = spira_config::resolve::locate_home_for_process().expect("home");
        let edges = Edges {
            dial: Dial::configured(),
            mail: mail::env::Env::from_config(home, &spira_config::process::cfg).expect("mail"),
            units: Backend::Scripted(Arc::new(runtime::units::ScriptedUnits::new(clock.clone()))),
            logs: LogSink::new("", "spira-runtime"),
            log_queue: 8,
            debug: false,
            marker: Arc::new(NullMarker),
            clock,
            programs: None,
        };
        let hosted = compose(&settings, edges);
        assert!(hosted.code.bytes > 0, "{:?}", hosted.code);
        assert_eq!(
            hosted.code.held_bytes,
            ports::code_hold::vm_lck().expect("VmLck")
        );
        assert_eq!(
            hosted.code.short_by.is_some(),
            hosted.code.held_bytes < hosted.code.bytes
        );
    }

    #[test_id(t0b0fc5)]
    #[test]
    fn the_forge_source_is_given_the_registered_names_and_a_way_to_publish() {
        let settings = Settings::from_lookup(&crate::fixture::lookup()).expect("settings");
        let clock = Arc::new(VirtualClock::new(0));
        let home = spira_config::resolve::locate_home_for_process().expect("home");
        let edges = Edges {
            dial: Dial::configured(),
            mail: mail::env::Env::from_config(home, &spira_config::process::cfg).expect("mail"),
            units: Backend::Scripted(Arc::new(runtime::units::ScriptedUnits::new(clock.clone()))),
            logs: LogSink::new("", "spira-runtime"),
            log_queue: 8,
            debug: false,
            marker: Arc::new(NullMarker),
            clock,
            programs: None,
        };
        let repos = Repositories {
            slugs: ["a/b".into()].into(),
            names: [("a/b".into(), "b".into())].into(),
        };
        let admit = compose(&settings, edges).forge_admit(&settings, repos.clone());
        assert_eq!((admit.repos, admit.names), (repos.slugs, repos.names));
        assert!(admit.dial.is_some());
    }

    #[test_id(tl9b31t)]
    #[test]
    fn the_start_event_carries_the_code_fields_the_kernel_counts() {
        use spira_otel::logs::Attr;
        let seen = std::sync::Mutex::new(Vec::new());
        let code = crate::compose::hold_code(&|body, attrs| {
            seen.lock()
                .unwrap()
                .push((body.to_string(), attrs.to_vec()));
        });
        let seen = seen.into_inner().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].0, "spira-runtime start");
        let get = |k: &str| {
            seen[0]
                .1
                .iter()
                .find(|(n, _)| n == k)
                .map(|(_, v)| v.clone())
        };
        assert!(matches!(get("code.bytes"), Some(Attr::Int(n)) if n as u64 == code.bytes));
        assert!(
            matches!(get("code.held_bytes"), Some(Attr::Int(n)) if n as u64 == code.held_bytes)
        );
        assert!(get("code.held_through").is_some());
        assert_eq!(
            get("code.held_short_by").is_some(),
            code.held_bytes < code.bytes
        );
    }

    #[test_id(tr2gsho)]
    #[test]
    fn a_store_that_first_answers_after_twenty_seconds_still_starts_the_scheduler() {
        let clock = VirtualClock::new(0);
        let store = Store {
            up_at: 30_000,
            ..Store::answering(&clock)
        };
        let waits = Arc::new(AtomicU64::new(0));
        start(store, waits.clone()).expect("the scheduler starts once the store answers");
        assert_eq!(
            clock.now_ms(),
            30_000,
            "woken by the store, not by an interval"
        );
        assert!(waits.load(Ordering::SeqCst) >= 1);
    }

    #[test_id(t52fbkm)]
    #[test]
    fn state_pages_each_in_time_but_over_twenty_seconds_together_still_start_the_scheduler() {
        let clock = VirtualClock::new(0);
        let store = Store {
            pages: 6,
            read_ms: JOURNAL_CALL.as_millis() as u64 - 1_000,
            ..Store::answering(&clock)
        };
        start(store, Arc::default()).expect("a boot whose every read answers in time starts");
        assert_eq!(clock.now_ms(), 8 * 4_000);
    }

    #[test_id(tb16owr)]
    #[test]
    fn a_store_that_never_answers_is_given_up_at_the_journal_bound_naming_what_boot_waited_on() {
        let clock = VirtualClock::new(0);
        let store = Store {
            read_ms: JOURNAL_CALL.as_millis() as u64,
            answers: 0,
            ..Store::answering(&clock)
        };
        let err = start(store, Arc::default())
            .err()
            .expect("a silent store fails the start");
        assert_eq!(clock.now_ms(), JOURNAL_BOOT_BOUND.as_millis() as u64);
        assert!(err.contains("startup, journal boot:"), "{err}");
        assert!(err.contains("12 attempt(s)"), "{err}");
        assert!(
            err.contains("0 journal read(s) answered, waiting on `journal state`"),
            "{err}"
        );
    }

    #[test_id(tfd9gde)]
    #[test]
    fn a_store_that_stops_answering_mid_boot_names_the_reads_it_answered_and_the_one_outstanding() {
        let clock = VirtualClock::new(0);
        let store = Store {
            pages: 4,
            read_ms: 1_000,
            answers: 2,
            ..Store::answering(&clock)
        };
        let err = start(store, Arc::default())
            .err()
            .expect("a store that stops answering fails the start");
        assert!(
            err.contains("2 journal read(s) answered, waiting on `journal state --after k2`"),
            "{err}"
        );
    }

    #[test_id(tl8da8o)]
    #[test]
    fn a_store_that_answers_at_once_starts_the_scheduler_without_waiting() {
        let clock = VirtualClock::new(0);
        let waits = Arc::new(AtomicU64::new(0));
        start(Store::answering(&clock), waits.clone()).expect("starts");
        assert_eq!(clock.now_ms(), 0);
        assert_eq!(waits.load(Ordering::SeqCst), 0);
    }

    #[test_id(toykxe3)]
    #[test]
    fn the_start_bound_holds_the_journal_bound_and_a_call_and_fits_inside_the_units_start_timeout()
    {
        let unit = std::fs::read_to_string(
            testkit::manifest_dir().join("../systemd/spira-runtime.service"),
        )
        .expect("the unit");
        let timeout: u64 = unit
            .lines()
            .find_map(|l| l.strip_prefix("TimeoutStartSec="))
            .expect("the unit names its start timeout")
            .parse()
            .expect("whole seconds");
        assert!(JOURNAL_BOOT_BOUND + JOURNAL_CALL < START_BOUND);
        assert!(
            START_BOUND.as_secs() < timeout,
            "{START_BOUND:?} vs {timeout} s"
        );
    }
}
