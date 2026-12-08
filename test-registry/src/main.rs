use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

const COMPONENT: &str = "test-registry";
const OPERATIONS: &[&str] = &[
    "disable",
    "quarantine",
    "activate",
    "show",
    "list",
    "history",
    "deny-list",
    "clear-landed",
    "repoint",
    "backup",
    "mint",
    "stamp",
    "flips",
    "rates",
];

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let operation =
        match spira_otel::metrics::operation(spira_otel::metrics::verb(&args), OPERATIONS) {
            "other" => "unknown",
            known => known,
        };
    let mut metered = spira_otel::metrics::Run::begin(None, COMPONENT, operation);
    let code = run(&args);
    metered.set_endpoint(
        spira_config::process::cfg("SPIRA_METRICS_ENDPOINT")
            .ok()
            .as_deref(),
    );
    metered.finish_exit(code)
}

fn run(args: &[String]) -> ExitCode {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let cfg = test_registry::cli::with_run_default(spira_config::process::cfg, || {
        spira_config::resolve::run_dir_for_process().map(|d| d.display().to_string())
    });
    let out = test_registry::cli::run_seeded(
        args,
        now,
        &cfg,
        &|p| test_registry::open(p),
        &test_registry::cli::git_walk,
        &runtime::ports::os_seed,
        &spira_pub::report::Bus::Configured,
    );
    if !out.stdout.is_empty() {
        println!("{}", out.stdout.trim_end_matches('\n'));
    }
    if !out.stderr.is_empty() {
        eprintln!("test-registry: {}", out.stderr);
    }
    ExitCode::from(out.code as u8)
}
