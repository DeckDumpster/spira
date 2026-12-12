//! spira-heimdall — `serve` is the resident program: it looks when something it reads changes or
//! a deadline it armed comes due, apart from the scheduler, so it keeps watching while the
//! scheduler is down. `pass` is one look.

use heimdall::pass::{pass, Deps};
use heimdall::watch::{Cfg, KEYS};
use ports::WallClock;

fn with_deps<R>(f: impl FnOnce(&Cfg, &Deps) -> Result<R, String>) -> Result<R, String> {
    let cfg: Cfg = KEYS
        .iter()
        .map(|k| spira_config::process::cfg(k).map(|v| (k.to_string(), v)))
        .collect::<Result<_, _>>()?;
    let run_dir = std::path::PathBuf::from(&cfg["SPIRA_RUN"]);
    let control = std::path::PathBuf::from(&cfg[heimdall::watch::CONTROL_SOCKET_KEY]);
    let lc = spira_store::lc_call::LcClient::configured()?;
    let publisher = spira_pub::Publisher::new("heimdall")
        .inspect_err(|e| eprintln!("heimdall alarm topics: {e}"))
        .ok()
        .map(heimdall::alarm::Announcer::new);
    let announce = |alarms: &heimdall::alarm::Alarms| match &publisher {
        Some(a) => a.deliver(alarms),
        None => {
            eprintln!("heimdall alarm topics: not published: there is no publisher");
            Vec::new()
        }
    };
    let endpoint = spira_config::process::cfg("SPIRA_METRICS_ENDPOINT").ok();
    let deps = Deps {
        clock: &WallClock,
        lc: &lc,
        bus: &heimdall::broker::Bus::Configured,
        run_dir: &run_dir,
        control: &control,
        mail: mail::env::Env::load().map_err(|e| format!("mail environment: {e}")),
        alarms: &announce,
        metrics: endpoint.as_deref(),
    };
    f(&cfg, &deps)
}

fn serve() -> Result<(), String> {
    with_deps(|cfg, d| {
        let (tx, rx) = std::sync::mpsc::channel();
        heimdall::sources::watch_files(d.run_dir, tx.clone())?;
        let backoff = std::time::Duration::from_millis(heimdall::wake::sight_ms(cfg)?);
        heimdall::sources::watch_store(d.lc.clone(), backoff, tx);
        heimdall::serve::serve(cfg, d, &rx, &mut std::io::stdout())
    })
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let op = args.first().cloned().unwrap_or_else(|| "usage".into());
    let result = match op.as_str() {
        "serve" => serve().map(|()| String::new()),
        "pass" => {
            let metered = spira_otel::metrics::Run::begin(
                spira_config::process::cfg("SPIRA_METRICS_ENDPOINT")
                    .ok()
                    .as_deref(),
                "heimdall",
                &op,
            );
            let result = with_deps(pass);
            metered.end(if result.is_ok() { "ok" } else { "error" });
            result
        }
        _ => Err("usage: spira-heimdall serve | pass".into()),
    };
    match result {
        Ok(line) if line.is_empty() => {}
        Ok(line) => println!("{}", line.trim_end()),
        Err(e) => {
            eprintln!("spira-heimdall: {e}");
            std::process::exit(1);
        }
    }
}
