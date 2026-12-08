//! The service around the `runtime` crate: its pinned settings, the effect runner, the
//! systemd notifier the dispatch loop kicks, and the OTLP log sink for wide events.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
pub mod api_budget;
pub mod broker_host;
pub mod classes;
pub mod compose;
pub mod duty_rows;
#[cfg(any(test, feature = "integration"))]
pub mod fixture;
pub mod forge;
pub mod held_inputs;
pub mod modes;
pub mod notify;
pub mod pr_topics;
pub mod reconcile_host;
pub mod repin;
pub mod resident_topics;
pub mod review_topics;
pub mod row_host;
pub mod settings;
pub mod sink;
pub mod sources;
pub mod status;
pub mod store;
pub mod tasks;
pub mod unpublished;
pub mod waits;
pub mod watch_topics;
pub mod watchers;
pub mod wiki_git;
pub mod world;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use runtime::host::EffectRunner;
use runtime::{EffectSpec, Engine, Journal, Marker, Registration, Value, WideSink};

pub use settings::Settings;

/// Every task in `tasks::all()`, in family order, each in the mode `SPIRA_TASK_MODES` gives it,
/// on its row's plane, with its row's signal effects and the shared ones let through a halt.
/// `Settings::from_lookup` refuses a table that does not name every task exactly.
pub fn registrations(s: &Settings) -> Vec<Registration> {
    modes::apply(
        tasks::all().map(|t| registration(t, s)).collect(),
        &s.task_modes,
    )
    .expect("Settings::from_lookup checked the task modes")
}

/// Row `t`'s registration as `registrations` builds it, before its mode is applied.
pub fn registration(t: &tasks::Task, s: &Settings) -> Registration {
    waking(
        t,
        s,
        (t.build)(s)
            .with_plane(t.plane)
            .with_signal_effects(t.signal)
            .with_signal_effects(tasks::SIGNAL_EFFECTS)
            .with_effects(t.effects),
    )
}

/// `reg` with the wake its row declares: the store prefixes and files it decides from, and its period if its duty is one.
pub fn waking(t: &tasks::Task, s: &Settings, reg: Registration) -> Registration {
    reg.with_wake(wake(t, s))
}

/// The wake row `t` declares under `s`.
pub fn wake(t: &tasks::Task, s: &Settings) -> runtime::Wake {
    let arrivals = if t.name == tasks::c::lc_ship::NAME {
        (t.files)(s)
    } else {
        vec![]
    };
    let files = (t.files)(s);
    let ignored = if files.contains(&s.world.run_dir) {
        let mut ignored = tasks::a::idle_writes(s);
        ignored.extend(tasks::published_files(s));
        ignored
    } else {
        vec![]
    };
    let base = runtime::Wake {
        reads: t.reads.prefixes().to_vec(),
        files,
        arrivals,
        ignored,
        units: (t.units)(s),
        // The landing leg's end retires the overrides it landed; the row's gap paces its files.
        units_past_gap: t.name == watchers::overrides::NAME,
        forge: t.forge.to_vec(),
        topics: tasks::topics_for(t, s),
        min_gap_ms: (t.cadence_ms)(s),
        period_ms: t
            .period
            .filter(|p| p.duty != tasks::Duty::Backstop)
            .map(|p| (p.every)(s)),
        backstop_ms: t
            .period
            .filter(|p| p.duty == tasks::Duty::Backstop)
            .map(|p| (p.every)(s)),
        keys: [
            tasks::f::duties::NAME,
            tasks::f::intake_gh::NAME,
            tasks::a::publish::NAME,
        ]
        .contains(&t.name),
        ..Default::default()
    };
    if t.name == watchers::reconciler::NAME {
        row_host::wake_of(s, base)
    } else {
        base
    }
}

/// The control socket's submit: one `Submit` on the host's channel, answered once the host has
/// queued it or refused it.
pub fn control_submit(tx: tokio::sync::mpsc::Sender<runtime::host::Submit>) -> status::SubmitFn {
    Arc::new(move |id: &str, stream: &str, kind: runtime::EventKind| {
        let (sub, reply) = runtime::host::Submit::with_reply(id, stream, kind);
        tx.blocking_send(sub)
            .map_err(|_| "the scheduler is not taking submissions".to_string())?;
        reply
            .blocking_recv()
            .map_err(|_| "the scheduler dropped the submission".to_string())?
    })
}

/// Answers `scheduler status|halt|resume` on `path` from its own thread, replacing a socket a
/// previous process left behind.
pub fn spawn_control(
    path: &std::path::Path,
    control: status::Control,
) -> Result<std::thread::JoinHandle<()>, String> {
    if path.exists() {
        std::fs::remove_file(path)
            .map_err(|e| format!("control socket {}: {e}", path.display()))?;
    }
    let listener = std::os::unix::net::UnixListener::bind(path)
        .map_err(|e| format!("control socket {}: {e}", path.display()))?;
    std::thread::Builder::new()
        .name("control".into())
        .spawn(move || {
            if let Err(e) = runtime::socket::answer(&listener, &|argv| control.respond(argv)) {
                eprintln!("spira-runtime: control socket stopped: {e}");
            }
        })
        .map_err(|e| format!("control thread: {e}"))
}

/// The most bytes a record journaled as one carry may serialize to: three quarters of the store's
/// 65,535-byte column, the rest left for an entry that grows once carried.
pub const CARRY_BYTES: usize = 48 * 1024;

/// Tells the engine every row's tick and runs none: a row runs when one of its causes delivers.
pub fn declare_tasks(engine: &mut Engine) {
    for t in tasks::all() {
        let (_, stream, kind) = (t.boot)();
        engine.declare(t.name, stream, kind);
    }
}

/// What a start gives an engine under its sweep, for a driver with no sources to give it: every
/// row's tick, each declared file once, and the store views' first load at `rev`.
pub fn start_causes(engine: &mut Engine, s: &Settings, rev: u64) {
    use runtime::Executor;
    declare_tasks(engine);
    let files = sources::files::at_start(&tasks::watched_files(s));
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

pub const BOOT_RETRY_FIRST_MS: u64 = 250;
pub const BOOT_RETRY_CEILING_MS: u64 = 1_000;

/// `line` under the UTC stamp every line in the service's log carries.
pub fn stamped(line: &str) -> String {
    format!(
        "{} {line}",
        watchers::iso8601(runtime::ports::Clock::now_ms(&runtime::ports::WallClock) / 1000)
    )
}

fn boot_retry(s: &Settings, bound: Duration) -> runtime::engine::BootRetry {
    runtime::engine::BootRetry {
        first_ms: BOOT_RETRY_FIRST_MS,
        ceiling_ms: BOOT_RETRY_CEILING_MS,
        bound_ms: bound.as_millis() as u64,
        store: format!("the journal store at {}", s.lc_socket.display()),
        // waits-on: the journal store's next answer; cap `bound`
        sleep: Arc::new(|ms| std::thread::sleep(std::time::Duration::from_millis(ms))),
    }
}

/// `bound` is how long the journal may stay unanswered before the open gives up.
pub fn open_engine(
    s: &Settings,
    journal: Arc<dyn Journal>,
    clock: Arc<dyn runtime::ports::Clock>,
    marker: Arc<dyn Marker>,
    sink: Arc<dyn WideSink>,
    extra: Vec<Registration>,
    bound: Duration,
) -> runtime::Result<Engine> {
    let mut regs = registrations(s);
    regs.extend(extra);
    let mut engine = Engine::open_with(journal, clock, regs, 0, boot_retry(s, bound))?;
    if s.run_dir.join("world.halted").exists() {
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
        .with_stall_limit(s.stall_limit)
        .with_marker(marker)
        .map(|e| {
            e.with_routine_units(vec![spira_config::unit::unit_name(
                "watchdog", "service", "*",
            )])
        })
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

/// The installed store views, the table of the revision applied to them, and the store's socket.
pub type StoreViews = (
    Arc<store_view::Projection>,
    Arc<store::ChangeTable>,
    std::path::PathBuf,
);

/// Everything that must finish before the dispatch loop can start. The journal is asked for at
/// most half of `deadline`, so a store that cannot tell is reported here with time left to print it.
pub fn start_engine(
    s: &Settings,
    journal: Arc<dyn Journal>,
    clock: Arc<dyn runtime::ports::Clock>,
    marker: Arc<dyn Marker>,
    sink: Arc<dyn WideSink>,
    board: Arc<runtime::engine::StatusBoard>,
    startup: &Arc<Startup>,
) -> Result<(Engine, Option<StoreViews>), String> {
    startup.enter("journal boot");
    let journal = Arc::new(Overheard {
        inner: journal,
        startup: startup.clone(),
    });
    let engine = open_engine(
        s,
        journal,
        clock,
        marker,
        sink,
        vec![],
        startup.deadline / 2,
    )
    .map_err(|e| stamped(&format!("spira-runtime: startup, journal boot: {e}")))?;
    let engine = engine.with_status_board(board);
    startup.enter("store::start");
    let store = store::start(&s.lc_socket)
        .map(|(views, table)| (views, table, s.lc_socket.clone()))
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
    let mut engine = engine.with_sweep(s.sweep_secs * 1000, changes);
    startup.enter("declare_tasks");
    declare_tasks(&mut engine);
    Ok((engine, store))
}

/// Runs the effects the service's workflows ask for. HTTP goes to the heartbeat URL and the forge; the watchers read files, the lifecycle socket and (brain-dirty) a bounded git on the wiki checkout, and the operator's mail is delivered in-process.
#[derive(Default)]
pub struct Effects {
    pub heartbeat_url: String,
    /// How every publisher this runs reaches the broker.
    pub dial: compose::Dial,
    pub world: world::World,
    pub forge: forge::Forge,
    pub mail: Option<Arc<mail::env::Env>>,
    pub reconciler: Option<watchers::reconciler::Reconciler>,
    /// The engine behind `reconciler.rows`; none refuses its pass.
    pub row_host: Option<Arc<row_host::RowHost>>,
    pub landrefs: Arc<reconcile_host::Landrefs>,
    /// What the reconciler has asked git, by the shas that decided the answer.
    pub memo: Arc<std::sync::Mutex<reconciler::Memo>>,
    /// The programs the reconciler launches and the bus it reads, when not the installed ones.
    pub seams: Option<reconciler::Seams>,
    pub bus: Option<String>,
    /// The scheduler's status board, which the fleet check reads the sentinel's last pass from.
    pub board: Option<Arc<runtime::engine::StatusBoard>>,
    /// The `forge.changed` source's handles, which a Funnel-returned cause is given through; none outside the scheduler.
    pub forge_catchup: Option<sources::forge_catchup::Handles>,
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
    pub overrides_held: wiki_git::Held,
    /// Where the gate worker's moves of the gate queue are said, built at its first use.
    pub gate_say: OnceLock<landing_pass::gateq::Say>,
    /// The publisher of `ref/<repo>/<refname>` for the refs this process moves.
    pub refs: spira_pub::refs::RefBus,
    /// The publishers of `pr/<repo>/<n>`, one per task that reads a pull request.
    pub pr_topics: pr_topics::PrPublishers,
    /// What publish last read from each repo's forge.
    pub publish_kept: tasks::a::publish::edge::Kept,
    /// intake.gh's `issue/<repo>/<n>` publisher, built at its first use, as each of `pr_topics` is.
    pub issue_topics: OnceLock<Option<resident_topics::ResidentTopics>>,
    /// The broker the ops view reads `cockpit/snapshot` from; `None` is the configured one, as
    /// [`compose::Dial`]'s default is.
    pub snapshot_broker: Option<std::path::PathBuf>,
    /// The `cockpit/snapshot` publisher, built at its first use, as intake.gh's is.
    pub cockpit_topics: OnceLock<Option<resident_topics::ResidentTopics>>,
    /// Asked once: a down broker must not make every observe wait out the connect deadline.
    pub issue_asked_to_connect: AtomicBool,
    /// The watch rows' publisher, built at its first use; `None` when the configuration names
    /// no broker.
    pub watch_topics: OnceLock<Option<watch_topics::WatchTopics>>,
    /// heimdall's `alarm/<key>` publisher, built at its first use, as intake.gh's is.
    pub heimdall_alarms: OnceLock<Option<heimdall::alarm::Announcer>>,
    /// The broker heimdall checks each pass: the configured one.
    pub broker: heimdall::broker::Bus,
    /// The sentinel's tower checks' memory from pass to pass.
    pub tower: sentinel::tower::Carry,
}

/// The mail environment operator alerts are sent under: no bd (an alert needs no tracking bead, and an empty db keeps the mailer from launching one), the operator override deploy.verdict's alerts are admitted by, and the repeat guard overridden because consecutive merges normalise to one subject.
pub fn operator_mail(mut env: mail::env::Env) -> mail::env::Env {
    env.db.clear();
    env.repeat_considered = Some(
        "deploy.verdict deduplicates by merge sha; subjects differ only in PR number and sha"
            .into(),
    );
    env.operator_considered =
        Some("deploy.verdict reports a deploy that failed or never went live".into());
    env
}

/// The mail environment the Concierge's alerts are sent under: no bd, as for a note.
pub fn concierge_mail(mut env: mail::env::Env) -> mail::env::Env {
    env.db.clear();
    env
}

impl Effects {
    fn concierge_note(&self, input: &str) -> Result<String, String> {
        let env = self
            .concierge_mail
            .as_deref()
            .ok_or("no concierge mail environment configured")?;
        let note: watchers::reconciler_flow::Mail =
            serde_json::from_str(input).map_err(|e| e.to_string())?;
        let args = mail::cmds::SendArgs {
            mailbox: "concierge",
            from: Some(reconciler_engine::mail::FROM),
            subject: &note.subject,
            kind: "note",
            default: "",
            class: "",
            bead: "",
            urgent: false,
            digest: false,
            dry_run: false,
            requested_by: "",
        };
        let bd = mail::bead::BdCli { conn_retries: 1 };
        mail::cmds::send(&bd, env, &args, format!("## Note\n{}\n", note.body))
            .map(|o| o.delivered_path.display().to_string())
            .inspect_err(|_| eprintln!("flow.watch: concierge alert failed for: {}", note.subject))
    }

    pub(crate) fn gate_say(&self) -> landing_pass::gateq::Say {
        let dial = self.dial.clone();
        self.gate_say
            .get_or_init(|| landing_pass::gateq::say_on(move || dial.publisher("gate.worker")))
            .clone()
    }

    /// Sends one retained snapshot topic; a broker that is down is handed it when it returns.
    pub(crate) fn cockpit_send(
        &self,
        topic: &str,
        payload: &serde_json::Value,
    ) -> Result<(), String> {
        let build = || {
            self.dial
                .publisher("cockpit-collect")
                .inspect_err(|e| eprintln!("cockpit: no snapshot will be published: {e}"))
                .ok()
                .map(resident_topics::ResidentTopics::new)
        };
        self.cockpit_topics
            .get_or_init(build)
            .as_ref()
            .ok_or("no broker is configured to publish the cockpit snapshot to")?
            .publish_one(topic, payload)
    }

    fn issue_topics(&self) -> Option<&resident_topics::ResidentTopics> {
        let build = || {
            self.dial
                .publisher("intake.gh")
                .inspect_err(|e| eprintln!("intake.gh: nothing will be published: {e}"))
                .ok()
                .map(resident_topics::ResidentTopics::new)
        };
        self.issue_topics.get_or_init(build).as_ref()
    }

    /// The first call connects, so `publisher/intake.gh` reads up before any issue moves; the
    /// publisher reconnects by itself after that.
    pub(crate) fn issue_connect(&self) {
        if let Some(topics) = self.issue_topics() {
            if !self.issue_asked_to_connect.swap(true, Ordering::SeqCst) {
                topics.connect();
            }
        }
    }

    pub(crate) fn issue_publish(&self, input: &str) -> Result<String, String> {
        self.issue_topics().map_or_else(
            || Ok("not published: no broker configured".into()),
            |t| t.publish(input),
        )
    }

    /// Puts `alarm/<key>` on the broker, answering the keys whose clear it took.
    pub(crate) fn heimdall_alarms(&self, input: &str) -> Result<String, String> {
        let alarms: heimdall::alarm::Alarms =
            serde_json::from_str(input).map_err(|e| e.to_string())?;
        let build = || {
            self.dial
                .publisher("heimdall")
                .inspect_err(|e| eprintln!("heimdall alarm topics: {e}"))
                .ok()
                .map(heimdall::alarm::Announcer::new)
        };
        let cleared = match self.heimdall_alarms.get_or_init(build) {
            Some(announcer) => announcer.deliver(&alarms),
            None => {
                eprintln!("heimdall alarm topics: not published: there is no publisher");
                Vec::new()
            }
        };
        serde_json::to_string(&cleared).map_err(|e| e.to_string())
    }

    /// Publishes the topics `task` read off the forge, under its own name.
    pub(crate) fn pr_publish(&self, task: &str, input: &str) -> Result<String, String> {
        self.pr_topics.publish(task, input)
    }

    fn watch_topics(&self) -> Option<&watch_topics::WatchTopics> {
        let build = || {
            pr_topics::source_publisher(&self.dial)
                .inspect_err(|e| eprintln!("watch rows: nothing will be published: {e}"))
                .ok()
                .map(watch_topics::WatchTopics::new)
        };
        self.watch_topics.get_or_init(build).as_ref()
    }

    /// Gives `forge.changed` its Funnel-returned cause.
    pub(crate) fn funnel_returned(&self) -> Result<String, String> {
        let handles = self
            .forge_catchup
            .as_ref()
            .ok_or("no forge.changed source is running here")?;
        handles.funnel_returned();
        Ok("forge.changed told Funnel returned".into())
    }

    /// What a watch row's observe was asked with: nothing to say builds no publisher.
    pub(crate) fn watch_track(&self, input: &str) {
        if !watch_topics::carries(input) {
            return;
        }
        if let Some(topics) = self.watch_topics() {
            topics.track(input);
        }
    }

    pub(crate) fn watch_publish(&self, input: &str) -> Result<String, String> {
        self.watch_topics().map_or_else(
            || Ok("not published: no broker configured".into()),
            |t| t.publish(input),
        )
    }

    fn operator_note(&self, input: &str) -> Result<String, String> {
        let note: watchers::deploy_verdict::Note =
            serde_json::from_str(input).map_err(|e| e.to_string())?;
        self.operator_mail(
            "Deploy Verdict <deploy-verdict@spira>",
            &note.subject,
            &note.body,
            true,
        )
        .inspect_err(|_| eprintln!("deploy.verdict: operator mail failed for: {}", note.subject))
    }

    /// One mail to the operator that is not folded into a digest.
    pub fn operator_alert(&self, from: &str, subject: &str, body: &str) -> Result<String, String> {
        self.operator_mail(from, subject, body, false)
    }

    fn operator_mail(
        &self,
        from: &str,
        subject: &str,
        body: &str,
        digest: bool,
    ) -> Result<String, String> {
        let env = self
            .mail
            .as_deref()
            .ok_or("no mail environment configured")?;
        let args = mail::cmds::SendArgs {
            mailbox: "operator",
            from: Some(from),
            subject,
            kind: "alert",
            default: "",
            class: "",
            bead: "",
            urgent: false,
            digest,
            dry_run: false,
            requested_by: "",
        };
        let bd = mail::bead::BdCli { conn_retries: 1 };
        mail::cmds::send(&bd, env, &args, format!("## Alert\n{body}\n"))
            .map(|o| o.delivered_path.display().to_string())
    }
}

/// Marks a pass running and frees the mark on drop, so two passes never overlap.
struct Passing<'a>(&'a AtomicBool);

impl Drop for Passing<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

impl Effects {
    /// One pass of the row engine, as a serialised `PassOut`.
    fn reconciler_rows_pass(&self, input: &str) -> Result<String, String> {
        let host = self.row_host.as_ref().ok_or("no row engine configured")?;
        let input: row_host::PassIn = serde_json::from_str(input).map_err(|e| e.to_string())?;
        serde_json::to_string(&host.pass(&input)?).map_err(|e| e.to_string())
    }

    /// The reconciler configuration a standing duty reads under, over the host this process is.
    fn standing_config(
        &self,
        input: &watchers::standing::LookIn,
    ) -> Result<reconciler::Config, String> {
        let r = self.reconciler.as_ref().ok_or("no reconciler configured")?;
        let at = input.at / 1000;
        let run = self.world.run_dir.clone();
        let pinned = |k: &str| {
            input
                .values
                .get(k)
                .cloned()
                .ok_or_else(|| format!("{k} unknown"))
        };
        let instance = pinned("SPIRA_INSTANCE")?;
        let enabled = self
            .enabled
            .get_or_init(|| {
                install::bootstrap::manifest_from_env(&instance)
                    .map(|m| m.enable(&instance).join("\n"))
                    .unwrap_or_default()
            })
            .clone();
        let min_age = pinned("SPIRA_STRANDED_RUNNER_MIN_AGE")?
            .trim()
            .parse()
            .unwrap_or(0);
        let mut host = reconcile_host::RuntimeHost::new(
            self.world.clone(),
            self.forge.clone(),
            self.mail.clone(),
            r.home.clone().into(),
            pinned("SPIRA_RUNES")?,
            min_age,
            at,
            enabled,
            self.landrefs.clone(),
        );
        host.bus = self.bus.clone();
        let cfg = reconciler::Config::from_lookup(
            &pinned,
            match self.seams.clone() {
                Some(s) => s,
                None => reconciler::Seams::production()?,
            },
            run,
            r.home.clone(),
            at,
            reconciler_engine::clock::iso_of(at),
        )?
        .with_host(Arc::new(host));
        let mut cfg = cfg.with_memo(self.memo.clone());
        cfg.skip_units = own_skip_units(&instance);
        Ok(cfg)
    }

    /// One look of a standing duty, serialised as an `Observation`: only the part `read` fills.
    fn standing_observe(
        &self,
        input: &str,
        read: impl FnOnce(&reconciler::Config, &watchers::standing::LookIn) -> reconciler::Observation,
    ) -> Result<String, String> {
        let input: watchers::standing::LookIn =
            serde_json::from_str(input).map_err(|e| e.to_string())?;
        let cfg = self.standing_config(&input)?;
        serde_json::to_string(&read(&cfg, &input)).map_err(|e| e.to_string())
    }

    fn hold_sweep_observe(&self, input: &str) -> Result<String, String> {
        // The sweep acts as it reads, so two never run at once.
        if self.reconciling.swap(true, Ordering::SeqCst) {
            return Err("a hold sweep is still running".into());
        }
        let _passing = Passing(&self.reconciling);
        self.standing_observe(input, |cfg, _| reconciler::observe_holds(cfg))
    }

    fn suspension_reminders_observe(&self, input: &str) -> Result<String, String> {
        self.standing_observe(input, |cfg, input| {
            reconciler::observe_reminders(cfg, &input.reminded)
        })
    }

    /// Runs `act` once per request id: a restart re-issues an effect that has no outcome, and a
    /// remedy or a mail must not go twice for it. The act does not run unless the store says it has not.
    fn once(
        &self,
        key: &str,
        act: impl FnOnce() -> Result<String, String>,
    ) -> Result<String, String> {
        let lc = spira_store::lc_call::LcClient::socket(&self.world.lc_socket);
        match lc
            .answer(&["journal", "has-done", key])
            .map_err(|e| format!("effect {key}: cannot tell whether it already ran: {e}"))?
            .trim()
        {
            "true" => return Ok(format!("effect {key} already ran")),
            "false" => {}
            other => {
                return Err(format!(
                "effect {key}: cannot tell whether it already ran: the store answered {other:?}"
            ))
            }
        }
        let out = act()?;
        if let Err(e) = lc.answer(&["journal", "done", key]) {
            eprintln!("spira-runtime: effect {key} ran, but the store did not record it: {e}");
        }
        Ok(out)
    }

    fn log_line(&self, line: &str) {
        use std::io::Write;
        let stamp = reconciler_engine::clock::iso_of(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
        );
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.world.run_dir.join("reconciler.log"))
        {
            let _ = writeln!(f, "{stamp} spira: {line}");
        }
    }

    fn hold_sweep_record(&self, input: &str) -> Result<String, String> {
        let r = self.reconciler.as_ref().ok_or("no reconciler configured")?;
        let rec: watchers::standing::hold_sweep::Record =
            serde_json::from_str(input).map_err(|e| e.to_string())?;
        let endpoint = r
            .values
            .get("SPIRA_METRICS_ENDPOINT")
            .cloned()
            .filter(|e| !e.trim().is_empty());
        let store = tsd::store::Pusher::new(endpoint);
        let now_iso = reconciler_engine::clock::iso_of(rec.at / 1000);
        let release = reconciler::release_of(&r.home);
        for e in &rec.events {
            reconciler_engine::effect::append_event(
                &store,
                &reconciler_engine::effect::RemedyEvent {
                    ts: &now_iso,
                    event: &e.event,
                    kind: reconciler_engine::effect::kind_of(&e.key),
                    key: &e.key,
                    action: &e.action,
                    metric: "gap",
                    before: 1.0,
                    after: None,
                    release: &release,
                },
            );
        }
        rec.log.iter().for_each(|l| self.log_line(l));
        Ok(format!("{} events", rec.events.len()))
    }

    fn suspension_reminder_mail(&self, key: &str, input: &str) -> Result<String, String> {
        let job: watchers::standing::suspension_reminders::MailJob =
            serde_json::from_str(input).map_err(|e| e.to_string())?;
        self.once(key, || {
            reconcile_host::send_mail(self.mail.as_deref(), &job.mail)
                .inspect_err(|e| self.log_line(&format!("reconciler: {} failed: {e}", job.what)))?;
            self.log_line(&format!("suspension-reminders: {}", job.what));
            Ok(job.what.clone())
        })
    }
}

impl Effects {
    /// One `unit.*` effect (`spec.name`) on the configured unit manager, through
    /// `runtime::units::effect`, so the host and the simulator answer it the same way.
    fn unit(&self, spec: &EffectSpec) -> Result<String, String> {
        let units = self.units.as_deref().ok_or("no unit manager configured")?;
        let done = runtime::units::effect(units, &spec.name, &spec.input)?;
        tasks::g::cockpit::view::unit_effect(&spec.name, &spec.input);
        Ok(done)
    }

    fn ping(&self, spec: &EffectSpec) -> Result<String, String> {
        if self.heartbeat_url.is_empty() {
            return Ok("no heartbeat url configured".into());
        }
        let r = ureq::AgentBuilder::new()
            .timeout(Duration::from_millis(spec.deadline_ms))
            .build()
            .get(&self.heartbeat_url)
            .call()
            .map_err(|e| e.to_string())?;
        Ok(format!("status {}", r.status()))
    }
}

#[cfg(test)]
mod operator_note_tests {
    use super::*;

    // covers: UC-operator-channel-38
    #[test_id(t0f7q3u)]
    #[test]
    fn a_deploy_verdict_note_passes_the_lint_and_reaches_the_operator_as_a_digest_alert() {
        let tmp = testkit::TempDir::new("operator-note");
        let root = tmp.path().to_path_buf();
        std::fs::create_dir_all(root.join("run")).unwrap();
        let base = mail::env::Env {
            mail_root: root.join("mail"),
            kinds_dir: testkit::manifest_dir().join("../spira/mail/kinds"),
            index_file: root.join("index"),
            mute: false,
            loom_budget_ms: 1000,
            repeat_window_s: 0,
            tidy_fresh_s: 0,
            id_prefix: "sp".into(),
            ask_label: String::new(),
            db: String::new(),
            bd_conn_retries: 1,
            operator_actor: "operator".into(),
            run_dir: root.join("run"),
            home: root.clone(),
            mail_from: None,
            lint_considered: None,
            repeat_considered: None,
            operator_considered: None,
            statute_guards: String::new(),
            statute_considered: None,
            allow_blocking: false,
            bead_id: None,
            lock_timeout_ms: 1000,
            condition: None,
        };
        let effects = Effects {
            mail: Some(Arc::new(operator_mail(base))),
            ..Effects::default()
        };
        let note = watchers::deploy_verdict::Note {
            subject: "NOT LIVE [r] 012345678".into(),
            body: "NOT LIVE [r] 012345678: no deploy.yml on o/r\n".into(),
        };
        let path = effects
            .operator_note(&serde_json::to_string(&note).unwrap())
            .unwrap();
        assert!(
            std::path::Path::new(&path).starts_with(root.join("mail/operator")),
            "{path}"
        );
        let sent = std::fs::read_to_string(path).unwrap();
        assert!(
            sent.contains("Deploy Verdict <deploy-verdict@spira>"),
            "{sent}"
        );
        assert!(
            sent.contains("\nX-Spira-Kind: alert\n")
                && sent.contains("\nX-Spira-Digest: yes\n")
                && sent.contains("\n## Alert\n"),
            "{sent}"
        );
    }
}

/// Runs one named effect: `(effects, idempotency key, spec)`.
pub type Runner = fn(&Effects, &str, &EffectSpec) -> Result<String, String>;

fn routes() -> &'static std::collections::BTreeMap<&'static str, Runner> {
    static ROUTES: OnceLock<std::collections::BTreeMap<&'static str, Runner>> = OnceLock::new();
    ROUTES.get_or_init(tasks::routes)
}

impl EffectRunner for Effects {
    fn run(&self, key: &str, spec: &EffectSpec) -> Result<String, String> {
        match routes().get(spec.name.as_str()) {
            Some(runner) => runner(self, key, spec),
            None => Err(format!("no runner for effect {}", spec.name)),
        }
    }

    fn run_for_task(&self, task: &str, key: &str, spec: &EffectSpec) -> Result<String, String> {
        spira_store::lc_call::as_task(task, || self.run(key, spec))
    }

    /// The class in [`classes::CLASSES`]. A name no task registers has no runner either; it
    /// runs, and fails at once, under Host.
    fn class(&self, spec: &EffectSpec) -> runtime::pools::EffectClass {
        classes::class_of(&spec.name).unwrap_or(runtime::pools::EffectClass::Host)
    }
}

/// The runtime's own unit, which its reconciler must not treat as a subject.
fn own_skip_units(instance: &str) -> Vec<String> {
    vec![spira_config::unit::unit_name(
        "runtime", "service", instance,
    )]
}

#[cfg(test)]
mod own_unit_tests {
    use runtime::journal::MemJournal;
    use runtime::ports::VirtualClock;
    use runtime::{
        Command, Ctx, EffectSpec, Event, EventKindTag, Handler, Projection, Registration,
    };
    use std::sync::Arc;
    use std::time::Duration;

    #[test_id(tm78dmb)]
    #[test]
    fn the_boot_retry_caps_its_backoff_below_the_bound_so_a_late_store_is_found_soon() {
        let r = super::super::boot_retry(&crate::settings::fixture(), Duration::from_secs(10));
        assert_eq!(
            (r.first_ms, r.ceiling_ms),
            (
                super::super::BOOT_RETRY_FIRST_MS,
                super::super::BOOT_RETRY_CEILING_MS
            )
        );
        assert!(r.ceiling_ms < r.bound_ms);
    }

    struct Silent;
    impl runtime::Journal for Silent {
        fn record(&self, _: &Event) {}
        fn boot(&self) -> runtime::Result<runtime::journal::Boot> {
            Err(runtime::RuntimeError::cannot_tell(
                "cannot tell: spira-lc took the journal request but its reply was lost",
            ))
        }
        fn commit(&self, _: &runtime::journal::Turn) -> runtime::Result<()> {
            Ok(())
        }
        fn poison(&self, _: &runtime::journal::Poison) -> runtime::Result<()> {
            Ok(())
        }
        fn poisoned(
            &self,
            _: &runtime::StreamKey,
        ) -> runtime::Result<Option<runtime::journal::Poison>> {
            Ok(None)
        }
        fn poisoned_all(&self) -> runtime::Result<Vec<runtime::journal::Poison>> {
            Ok(vec![])
        }
    }

    #[test_id(ts0avk9)]
    #[test]
    fn a_startup_over_a_journal_that_cannot_tell_fails_inside_the_deadline_with_a_stamped_line_naming_the_step(
    ) {
        let deadline = Duration::from_millis(800);
        let startup = Arc::new(super::super::Startup::new(deadline));
        let err = super::super::start_engine(
            &crate::settings::fixture(),
            Arc::new(Silent),
            Arc::new(VirtualClock::new(1_000)),
            Arc::new(runtime::marker::NullMarker),
            Arc::new(runtime::NullSink),
            Arc::new(runtime::engine::StatusBoard::default()),
            &startup,
        )
        .err()
        .expect("must fail");
        let stamp = err.split(' ').next().unwrap();
        assert!(
            stamp.len() == 20 && stamp.ends_with('Z') && stamp.as_bytes()[10] == b'T',
            "{err}"
        );
        assert!(
            err.contains("journal boot") && err.contains("reply was lost"),
            "{err}"
        );
        assert!(
            startup.unfinished().contains("reply was lost"),
            "the timeout line carries the journal's last words too"
        );
    }

    struct Writer;
    impl Handler for Writer {
        fn interests(&self) -> &[EventKindTag] {
            &["start"]
        }
        fn handle(&self, _: &Ctx, _: &Projection, _: &Event) -> Vec<Command> {
            vec![Command::Effect(EffectSpec::keyed(
                "write",
                "write",
                String::new(),
                1000,
            ))]
        }
    }

    fn boot_under(stamp: bool) -> (Vec<String>, runtime::engine::SchedulerStatus) {
        let dir = testkit::TempDir::new("boot-halt");
        let mut s = crate::settings::fixture();
        s.run_dir = dir.path().to_path_buf();
        if stamp {
            std::fs::write(
                dir.path().join("world.halted"),
                "2000-01-01T00:00:00Z\nwhy: planted\n",
            )
            .unwrap();
        }
        let j = MemJournal::new();
        let mut e = super::open_engine(
            &s,
            j.clone(),
            Arc::new(VirtualClock::new(1_000)),
            Arc::new(runtime::marker::NullMarker),
            Arc::new(runtime::NullSink),
            vec![Registration::new("probe", Writer)],
            Duration::from_secs(10),
        )
        .unwrap();
        e.start("probe", runtime::EventKind::new("start", ""));
        runtime::Executor::run_until_idle(&mut e).unwrap();
        let tags = runtime::conformance::trace(&*j)
            .into_iter()
            .map(|t| t.2.to_string())
            .filter(|t| t.starts_with("effect."))
            .collect();
        (tags, e.status())
    }

    #[test_id(tb6w1vw)]
    #[test]
    fn a_scheduler_booted_under_the_halt_stamp_leaves_world_status_halted_not_degraded() {
        let status = boot_under(true).1;
        let doc = crate::status::document(&status).to_string();
        let parsed = spira_world::scheduler::parse_status(&doc).unwrap();
        assert_eq!(
            spira_world::scheduler::mismatch(true, &parsed),
            None,
            "{doc}"
        );
    }

    #[test_id(t4tgqmz)]
    #[test]
    fn a_boot_under_the_halt_stamp_holds_its_first_work_effect() {
        let tags = boot_under(true).0;
        assert!(
            tags.iter().any(|t| t == runtime::EFFECT_HELD)
                && !tags.iter().any(|t| t == runtime::EFFECT_REQUESTED),
            "{tags:?}"
        );
    }

    #[test_id(tygv5ry)]
    #[test]
    fn a_boot_without_the_halt_stamp_requests_its_first_work_effect() {
        let tags = boot_under(false).0;
        assert!(
            tags.iter().any(|t| t == runtime::EFFECT_REQUESTED)
                && !tags.iter().any(|t| t == runtime::EFFECT_HELD),
            "{tags:?}"
        );
    }

    #[test_id(tixxf4a)]
    #[test]
    fn skip_list_holds_the_installed_runtime_service_name() {
        assert_eq!(
            super::super::own_skip_units("prod"),
            vec!["spira-runtime-prod.service".to_string()]
        );
    }
}

#[cfg(test)]
mod once_tests {
    use super::*;
    use spira_lc::effect_ledger;
    use spira_lc::keys;
    use state_store::{Config, Contract, MemBackend, Object, Ports, Request, Txn};
    use std::cell::Cell;

    /// The store's `journal done|has-done` over an in-process store, behind the socket the real
    /// client dials. `refuse` names an op it answers "cannot tell".
    struct Store {
        dir: testkit::TempDir,
        raw: Contract<MemBackend>,
    }

    fn store(refuse: &'static str) -> Store {
        let dir = testkit::TempDir::new("once-lc");
        let backend = MemBackend::new();
        let open = |b: MemBackend| {
            Contract::open(
                b,
                Ports::virtual_clock(&runtime::ports::VirtualClock::new(1_000)),
                Config {
                    min_lock_ttl_ms: 1_000,
                },
            )
            .unwrap()
        };
        let (served, raw) = (open(backend.clone()), open(backend));
        let listener = std::os::unix::net::UnixListener::bind(dir.join("sock")).unwrap();
        std::thread::spawn(move || {
            let n = std::sync::atomic::AtomicU64::new(0);
            runtime::socket::answer(&listener, &|argv| {
                let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
                match argv.as_slice() {
                    ["journal", op, _] if *op == refuse => {
                        Err(runtime::RuntimeError::cannot_tell("cannot tell: deadline"))
                    }
                    ["journal", "done", id] => {
                        let request = Request::new(
                            &format!("done-{}", n.fetch_add(1, Ordering::SeqCst)),
                            "test",
                            "journal-done",
                        );
                        Ok(effect_ledger::done(&served, id, &request)
                            .unwrap()
                            .to_string())
                    }
                    ["journal", "has-done", id] => {
                        Ok(effect_ledger::has_done(&served, id).unwrap().to_string())
                    }
                    other => Err(runtime::RuntimeError::refused(format!(
                        "not served: {other:?}"
                    ))),
                }
            })
        });
        Store { dir, raw }
    }

    impl Store {
        fn effects(&self) -> Effects {
            let run_dir = self.dir.join("run");
            std::fs::create_dir_all(&run_dir).unwrap();
            Effects {
                world: world::World {
                    run_dir,
                    lc_socket: self.dir.join("sock"),
                    ..Default::default()
                },
                ..Default::default()
            }
        }

        fn write(&self, id: &str, txn: Txn) {
            assert!(
                self.raw
                    .txn(&txn, &Request::new(id, "test", "raw"))
                    .unwrap()
                    .succeeded
            );
        }

        fn open_effect(&self, id: &str) {
            self.write(
                "open",
                Txn::new().put(
                    &keys::runtime(effect_ledger::OPEN_EFFECT, &[id]),
                    Object::new(serde_json::json!({})),
                ),
            );
        }

        /// What the resolving turn does to the two keys the ledger reads.
        fn resolve(&self, id: &str) {
            self.write(
                "resolve",
                Txn::new()
                    .delete(&keys::runtime(effect_ledger::OPEN_EFFECT, &[id]))
                    .delete(&keys::runtime(effect_ledger::DONE, &[id])),
            );
        }
    }

    fn run_once(e: &Effects, ran: &Cell<u32>) -> Result<String, String> {
        e.once("r1", || {
            ran.set(ran.get() + 1);
            Ok("did it".into())
        })
    }

    #[test_id(tktgwoa)]
    #[test]
    fn an_act_runs_once_though_the_run_directory_is_lost() {
        let (store, ran) = (store(""), Cell::new(0));
        store.open_effect("r1");
        let e = store.effects();
        assert_eq!(run_once(&e, &ran), Ok("did it".into()));
        std::fs::remove_dir_all(&e.world.run_dir).unwrap();
        assert_eq!(
            run_once(&store.effects(), &ran),
            Ok("effect r1 already ran".into())
        );
        assert_eq!(ran.get(), 1);
        store.resolve("r1");
        let lc = spira_store::lc_call::LcClient::socket(&e.world.lc_socket);
        assert_eq!(lc.answer(&["journal", "done", "r1"]).unwrap(), "false");
        assert!(
            !effect_ledger::has_done(&store.raw, "r1").unwrap(),
            "a mark written after the resolve would never be deleted"
        );
    }

    #[test_id(t2o1w2j)]
    #[test]
    fn an_act_does_not_run_while_the_store_cannot_say_whether_it_already_did() {
        let (store, ran) = (store("has-done"), Cell::new(0));
        store.open_effect("r1");
        let err = run_once(&store.effects(), &ran).unwrap_err();
        assert!(err.contains("cannot tell"), "{err}");
        assert_eq!(ran.get(), 0);
    }

    #[test_id(tttdf3t)]
    #[test]
    fn an_act_that_ran_keeps_its_answer_when_the_store_cannot_record_it() {
        let (store, ran) = (store("done"), Cell::new(0));
        store.open_effect("r1");
        assert_eq!(run_once(&store.effects(), &ran), Ok("did it".into()));
        assert_eq!(ran.get(), 1);
    }
}

#[cfg(test)]
mod unit_effect_tests {
    use super::*;
    use cockpit_collect::probes::inputs;
    use runtime::units::{
        ScriptedUnits, UnitFacts, UnitHandle, UnitState, DWARF_PREFIX, UNIT_START_INSTALLED,
    };

    #[test_id(tms8zhm)]
    #[test]
    fn a_unit_started_through_the_effect_moves_the_cockpits_unit_readers_and_a_dwarfs_start_lets_nothing_be_held(
    ) {
        let units = std::sync::Arc::new(ScriptedUnits::new(std::sync::Arc::new(
            runtime::ports::VirtualClock::new(0),
        )));
        let effects = Effects {
            units: Some(units.clone()),
            ..Effects::default()
        };
        let start = |name: &str| {
            units.install(
                name,
                UnitFacts {
                    state: UnitState::Inactive,
                    ..UnitFacts::absent()
                },
            );
            let input = serde_json::to_string(&UnitHandle::named(name)).unwrap();
            effects
                .unit(&EffectSpec::keyed(UNIT_START_INSTALLED, name, input, 1_000))
                .unwrap();
        };
        let now = spira_config::vtime::wall_epoch() as i64;
        let before = inputs::units_count();
        start("planted.service");
        assert!(inputs::units_count() > before);
        assert!(!inputs::units_settling(now));
        start(&format!("{DWARF_PREFIX}planted.service"));
        assert!(inputs::units_settling(now + 1));
    }
}

#[cfg(test)]
mod waking_tests {
    use super::*;

    #[test_id(t0soomt)]
    #[test]
    fn a_rows_declared_files_units_period_and_prefixes_reach_its_registration_wake() {
        let s = settings::fixture();
        let row = tasks::Task {
            files: |_| vec!["d/x".into()],
            units: |_| vec!["x.service".into()],
            period: None,
            forge: &[runtime::ForgeKind::PullRequest],
            reads: tasks::Reads::Only(&["lifecycle/"]),
            ..*tasks::all().next().unwrap()
        };
        let wake = waking(&row, &s, (row.build)(&s))
            .wake
            .expect("every row has a wake");
        assert_eq!(
            (
                wake.files,
                wake.units,
                wake.period_ms,
                wake.reads,
                wake.forge
            ),
            (
                vec![std::path::PathBuf::from("d/x")],
                vec!["x.service".to_string()],
                None,
                vec!["lifecycle/"],
                vec![runtime::ForgeKind::PullRequest]
            )
        );
    }
}
