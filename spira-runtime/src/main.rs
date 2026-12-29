//! `spira-runtime serve` — runs until stopped. Config is read once here and pinned.

use std::sync::Arc;

use runtime::host::serve_with;
use runtime::ports::{Clock, WallClock};
use runtime::socket::{SocketJournal, Start};
use runtime::FileMarker;
use runtime_host::composition::{JOURNAL_BOOT_BOUND, START_BOUND};
use runtime_host::dial::Dial;
use runtime_host::notify::Notifier;
use spira_runtime::compose::{compose, Edges};
use spira_runtime::Settings;
use tokio::sync::mpsc;

const USAGE: &str = "usage: spira-runtime serve|check-config";

/// The OTLP log queue: a full queue drops and counts rather than blocking the loop.
const LOG_QUEUE: usize = 1024;
const SUBMIT_QUEUE: usize = 16;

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
    let settings = Settings::load()?;
    if check_only {
        let mode = settings
            .host
            .effective_modes
            .get(deciders::lc_ship::NAME)
            .copied()
            .unwrap_or(runtime::Mode::Observe);
        let credentials = spira_runtime::ship_credentials::check(
            mode,
            &spira_config::process::cfg(deciders::lc_ship::URL_KEY)?,
            |k| std::env::var(k).ok(),
        );
        let refused: Vec<String> = spira_runtime::tasks::all()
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
        let (out, verdict) = spira_runtime::check_outcome(&settings, credentials);
        print!("{out}");
        return verdict
            .map_err(|why| Stamped(runtime_host::stamped(&format!("spira-runtime: {why}"))));
    }
    let marker =
        Arc::new(FileMarker::open(settings.host.marker_path()?).map_err(|e| e.to_string())?);
    if let Ok(credential) = spira_config::process::cfg("SPIRA_LC_PASSWORD_FILE") {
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

/// What this process says of itself to the history: its program, the commit of the release it
/// runs from, and the configuration it was composed with.
fn history_start(settings: &Settings, at: u64) -> Start {
    let exe = std::env::current_exe().ok();
    let name = |p: Option<&std::path::Path>| {
        p.and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    Start {
        writer: at.to_string(),
        program: name(exe.as_deref()),
        commit: name(exe.as_deref().and_then(|e| e.parent()?.parent())),
        configuration: runtime_host::settings::Pinned::hash(settings),
        at,
    }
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
    let logs = spira_otel::logs::LogSink::new(
        &spira_config::process::cfg("SPIRA_OTEL_COLLECTOR_ENDPOINT")?,
        "spira-runtime",
    );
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
        mail: base_mail,
        units,
        logs,
        log_queue: LOG_QUEUE,
        debug,
        marker,
        clock: clock.clone(),
        programs: programs
            .clone()
            .map(|p| p as Arc<dyn runtime::programs::Programs>),
    };
    let hosted = compose(&settings, edges);
    let journal = SocketJournal::new(
        settings.host.lc_socket.clone(),
        spira_otel::vlogs::Shipper::start(&settings.host.victorialogs_url),
    );
    let journal = Arc::new(
        if spira_config::process::cfg("SPIRA_RUNTIME_EDDA_CHAIN")? == "1" {
            journal.as_writer(history_start(&settings, clock.now_ms()))
        } else {
            journal
        },
    );
    let startup = Arc::new(runtime_host::composition::Startup::new(
        START_BOUND,
        JOURNAL_BOOT_BOUND,
        runtime_host::store::Serving::on(spira_pub::Retained::configured(
            spira_pub::topics::SERVE_LC,
            "spira-runtime-boot",
            &|k: &str| spira_config::process::cfg(k),
        ))
        .ready(),
    ));
    let hosted = Arc::new(hosted);
    let boot = {
        let (settings, hosted, startup) = (settings.clone(), hosted.clone(), startup.clone());
        move || hosted.boot(&settings, journal, &startup)
    };
    let mut starting =
        runtime::offload::offload("startup", None, boot).map_err(|e| e.to_string())?;
    let started = tokio::time::timeout(START_BOUND, &mut starting)
        .await
        .map_err(|_| Stamped(startup.unfinished()))?
        .map_err(|e| e.to_string())?;
    let (mut engine, store) = started.map_err(Stamped)?;
    // Read once: changing the lease's settings takes a restart, as it does for lc-serve.
    let leased = !spira_config::process::cfg("SPIRA_LEASE_URL")?.is_empty();
    if leased {
        engine.stand_by_at_boot();
    } else {
        engine
            .release_stranded_at_boot()
            .map_err(|e| e.to_string())?;
    }
    let repos = runtime::offload::offload("forge repos", None, || {
        runtime_host::sources::forge_hook::repositories(&|k: &str| spira_config::process::cfg(k))
    })
    .map_err(|e| e.to_string())?
    .await
    .map_err(|e| e.to_string())??;
    let engine = engine.with_forge_repos(repos.slugs.clone());
    let (tx, rx) = mpsc::channel(SUBMIT_QUEUE);
    let mut sources = hosted.sources(
        &settings,
        &|k: &str| spira_config::process::cfg(k),
        store,
        repos,
    )?;
    for resident in programs.iter().flat_map(|p| p.sources()) {
        sources.register(resident).map_err(|e| e.to_string())?;
    }
    if leased {
        let held = runtime_host::sources::lease::LeaseHeld::on(&settings.host.lc_socket);
        sources
            .register(Box::new(held))
            .map_err(|e| e.to_string())?;
    }
    let _sources = sources.start(tx.clone());
    let repin = Arc::new(runtime_host::repin::Repin::new(
        &spira_runtime::tasks::COMPOSITION,
        settings.clone(),
        Arc::new(|keys: &[String]| spira_config::process::fresh(keys)),
        Arc::new(|k: &str| spira_config::process::cfg(k)),
        Arc::new(|lookup| {
            Settings::from_lookup(lookup)?
                .with_environment(&|k| std::env::var(k).ok().filter(|v| !v.is_empty()))
        }),
    ));
    let control = runtime_host::status::Control::new(
        hosted.board.clone(),
        runtime_host::status::control_submit(tx),
        clock.clone(),
    )
    .with_repin(repin.clone())
    .with_waits(spira_runtime::waits::of)
    .with_verb(Arc::new(spira_runtime::status_verbs::answer))
    .with_forge_catchup(hosted.catchup.status.clone())
    .with_programs(programs.clone());
    runtime_host::status::spawn_control(&settings.host.control_socket, control)?;
    notifier.ready();
    let opts = hosted.serve_opts(
        kick,
        max_sleep.map(|d| d.as_millis() as u64),
        Arc::new(move |engine| repin.apply(engine)),
        notifier.watchdog_period().map(|d| d.as_millis() as u64),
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
