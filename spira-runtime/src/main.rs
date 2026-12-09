//! `spira-runtime serve` — runs until stopped. Config is read once here and pinned.

use std::sync::Arc;

use runtime::host::serve_with;
use runtime::ports::WallClock;
use runtime::socket::SocketJournal;
use runtime::FileMarker;
use runtime_host::dial::Dial;
use runtime_host::notify::Notifier;
use runtime_host::Pinned;
use spira_runtime::compose::{compose, Edges};
use spira_runtime::Settings;
use std::time::Duration;
use tokio::sync::mpsc;

const USAGE: &str = "usage: spira-runtime serve|check-config|reflect <ids>…";

/// The OTLP log queue: a full queue drops and counts rather than blocking the loop.
const LOG_QUEUE: usize = 1024;
const SUBMIT_QUEUE: usize = 16;
const NO_WATCHDOG_BOOT: Duration = Duration::from_secs(20);

/// A line for the log that already carries its UTC stamp; any other `String` error is stamped on the way out.
struct Stamped(String);

impl From<String> for Stamped {
    fn from(line: String) -> Self {
        Stamped(runtime_host::stamped(&format!("spira-runtime: {line}")))
    }
}

fn check() -> Result<(), String> {
    spira_config::process::check_config(&Settings::keys())?;
    Ok(())
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some(tasks_sentinel::sentinel_pass::REFLECT_VERB) {
        let ids = tasks_sentinel::sentinel_pass::reflect_ids(std::env::args().skip(2));
        match sentinel::reflect::run(&ids) {
            Ok(log) => print!("{log}"),
            Err(e) => {
                eprintln!("spira-runtime reflect: {e}"); // loop-safe: no event loop exists on this path
                std::process::exit(1); // loop-safe: same
            }
        }
        return;
    }
    let verb = std::env::args().nth(1);
    if std::env::args().count() != 2 || !matches!(verb.as_deref(), Some("serve" | "check-config")) {
        eprintln!("{USAGE}");
        std::process::exit(2);
    }
    if let Err(e) = run(verb.as_deref() == Some("check-config")) {
        eprintln!("{}", e.0);
        std::process::exit(1);
    }
}

fn run(check_only: bool) -> Result<(), Stamped> {
    check()?;
    let mut settings = Settings::load()?;
    settings.reconciler_rows = runtime_watchers::duty_rows::source(
        &settings.watchers.reconciler,
        &settings.world,
        &settings.watchers.forge,
        &settings.host.run_dir,
        &settings.host.lc_socket,
        settings.reconciler_backstop_secs * 1000,
    )?;
    if check_only {
        let mode = settings
            .host
            .task_modes
            .get(tasks_sweeps::lc_ship::NAME)
            .copied()
            .unwrap_or(runtime::Mode::Observe);
        tasks_sweeps::lc_ship::check_credentials(
            mode,
            &spira_config::process::cfg(tasks_sweeps::lc_ship::URL_KEY)?,
            |k| std::env::var(k).ok(),
        )?;
        let refused: Vec<String> = spira_runtime::groups::all()
            .filter_map(|t| {
                (t.build)(&settings)
                    .refused
                    .map(|why| format!("{}: {why}", t.name))
            })
            .collect();
        if !refused.is_empty() {
            return Err(Stamped(runtime_host::stamped(&format!(
                "spira-runtime: {}",
                refused.join("\nspira-runtime: ")
            ))));
        }
        println!("ok {}", settings.hash());
        return Ok(());
    }
    let marker =
        Arc::new(FileMarker::open(settings.host.marker_path()?).map_err(|e| e.to_string())?);
    if let Some(credential) = settings
        .watchers
        .reconciler
        .values
        .get("SPIRA_LC_PASSWORD_FILE")
    {
        // Before any thread exists: the programs the reconciler launches read the store's credential from their environment.
        std::env::set_var("SPIRA_LC_PASSWORD_FILE", credential);
    }
    let notifier = Arc::new(
        runtime_host::notify::Notifier::from_env().map_err(|e| format!("notify socket: {e}"))?,
    );
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("tokio runtime: {e}"))?;
    rt.block_on(serve(settings, notifier, marker))
}

async fn serve(
    settings: Settings,
    notifier: Arc<Notifier>,
    marker: Arc<FileMarker>,
) -> Result<(), Stamped> {
    let base_mail = mail::env::Env::load().map_err(|e| format!("mail environment: {e}"))?;
    let kick: Arc<dyn Fn() + Send + Sync> = {
        let n = notifier.clone();
        Arc::new(move || n.kick())
    };
    let max_sleep = notifier.max_sleep();
    let debug = spira_config::process::cfg("SPIRA_RUNTIME_LOG_DEBUG")? == "1";
    let cap_mb: u64 = spira_config::process::cfg_parse("SPIRA_RUNTIME_LOG_CAP_MB")?;
    let keep: usize = spira_config::process::cfg_parse("SPIRA_RUNTIME_LOG_KEEP")?;
    let logs = spira_otel::logs::LogSink::new(settings.host.otel_dir(), "spira-runtime")
        .capped(cap_mb.max(1).saturating_mul(1 << 20), keep);
    let clock = Arc::new(WallClock);
    let units = runtime::units::from_value_for_start(clock.clone(), Some(&settings.host.units))
        .map_err(|e| format!("unit manager: {e}"))?;
    let programs = runtime_host::programs::of_this_release().map(Arc::new);
    for why in programs.iter().flat_map(|p| p.start()) {
        // loop-safe: runs before the event loop starts
        eprintln!(
            "{}",
            runtime_host::stamped(&format!("spira-runtime: {why}"))
        );
    }
    let edges = Edges {
        dial: Dial::configured(),
        bus: Default::default(),
        mail: base_mail,
        units,
        logs,
        log_queue: LOG_QUEUE,
        debug,
        incidents: Box::new(incident::intake::ReconcilerIntake),
        vm_pool: round_vm::config::Config::load()
            .ok()
            .map(|c| Arc::new(round_vm::cli::pool_for(&c))),
        marker,
        clock: clock.clone(),
        programs: programs
            .clone()
            .map(|p| p as Arc<dyn runtime::programs::Programs>),
    };
    let hosted = compose(&settings, edges);
    let journal = Arc::new(SocketJournal::new(
        settings.host.lc_socket.clone(),
        spira_otel::vlogs::Shipper::start(&settings.host.victorialogs_url),
    ));
    let deadline = max_sleep.map_or(NO_WATCHDOG_BOOT, |m| m * 2);
    let startup = Arc::new(runtime_host::composition::Startup::new(deadline));
    let hosted = Arc::new(hosted);
    let boot = {
        let (settings, hosted, startup) = (settings.clone(), hosted.clone(), startup.clone());
        move || hosted.boot(&settings, journal, &startup)
    };
    let mut starting =
        runtime::offload::offload("startup", None, boot).map_err(|e| e.to_string())?;
    let started = tokio::time::timeout(deadline, &mut starting)
        .await
        .map_err(|_| Stamped(startup.unfinished()))?
        .map_err(|e| e.to_string())?;
    let (engine, store) = started.map_err(Stamped)?;
    let repos = runtime::offload::offload("forge repos", None, || {
        runtime_host::sources::forge_hook::repositories(&|k: &str| spira_config::process::cfg(k))
    })
    .map_err(|e| e.to_string())?
    .await
    .map_err(|e| e.to_string())??;
    let engine = engine.with_forge_repos(repos.clone());
    let (tx, rx) = mpsc::channel(SUBMIT_QUEUE);
    let _sources = hosted
        .sources(
            &settings,
            &|k: &str| spira_config::process::cfg(k),
            store,
            repos,
        )?
        .start(tx.clone());
    let home = settings.watchers.reconciler.home.clone();
    let repin = Arc::new(runtime_host::repin::Repin::new(
        &spira_runtime::groups::COMPOSITION,
        settings.clone(),
        Arc::new(|keys: &[String]| spira_config::process::fresh(keys)),
        Arc::new(|k: &str| spira_config::process::cfg(k)),
        Arc::new(move |lookup| {
            let mut next = Settings::from_lookup(lookup)?
                .with_environment(&|k| std::env::var(k).ok().filter(|v| !v.is_empty()))?;
            next.watchers.reconciler.home = home.clone();
            Ok(next)
        }),
    ));
    let control = runtime_host::status::Control::new(
        hosted.board.clone(),
        runtime_host::status::control_submit(tx),
        clock.clone(),
    )
    .with_repin(repin.clone())
    .with_waits(tasks_landing::waits_of)
    .with_verb(Arc::new(tasks_sentinel::status_verbs::answer))
    .with_forge_catchup(hosted.catchup.status.clone());
    runtime_host::status::spawn_control(&settings.host.control_socket, control)?;
    notifier.ready();
    let opts = hosted.serve_opts(
        kick,
        max_sleep.map(|d| d.as_millis() as u64),
        Arc::new(move |engine| repin.apply(engine)),
    );
    serve_with(
        engine,
        clock,
        hosted.effects.clone(),
        settings.host.pool_caps,
        rx,
        opts,
    )
    .await
    .map_err(|e| Stamped::from(e.to_string()))
}
