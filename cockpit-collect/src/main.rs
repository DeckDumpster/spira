//! cockpit-collect — Spira's own cockpit collector, replacing `spira/cockpit.sh` and
//! `spira/collect.sh` (sp-kt4l3). DESIGN.md has the full contract; this file is only CLI
//! dispatch.

use cockpit_collect::{io, probes};

fn usage() -> i32 {
    eprintln!(
        "usage: cockpit-collect <probe <name>|check-config>"
    );
    1
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    const OPS: [&str; 2] = ["probe", "check-config"];
    let op = match args.get(1).map(String::as_str) {
        Some(a) if OPS.contains(&a) => a,
        _ => "other",
    };
    let metered = spira_otel::metrics::Run::begin(spira_config::process::cfg("SPIRA_METRICS_ENDPOINT").ok().as_deref(), "cockpit-collect", op);
    let code = run(&args[1..]);
    metered.end(spira_otel::metrics::outcome_of(code));
    std::process::exit(code);
}

fn run(args: &[String]) -> i32 {
    if args.first().map(String::as_str) == Some("check-config") {
        return spira_config::process::check_config_verb("cockpit-collect", &[]);
    }
    // spira/cockpit.sh sourced lib.sh (which cascades into conf.sh) unconditionally at its
    // own top level before dispatching to any subcommand; see io::bootstrap_config for why
    // this binary must do the same instead of reading unresolved env vars.
    io::bootstrap_config();
    if let Err(e) = io::try_run_dir() {
        eprintln!("{e}");
        return 1;
    }
    match args.first().map(String::as_str) {
        None => usage(),
        Some("probe") => cmd_probe(args.get(1).map(String::as_str)),
        Some(other) => {
            eprintln!("cockpit-collect: unknown subcommand '{other}'");
            usage()
        }
    }
}

fn cmd_probe(name: Option<&str>) -> i32 {
    let Some(name) = name else { return usage() };
    let pcfg = match probes::Cfg::load() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("cockpit-collect: {e}");
            return 1;
        }
    };
    let answered = match name {
        "drift" => Some(probes::drift_keys_one_shot()),
        _ => probes::run(name, &pcfg),
    };
    match answered {
        Some(kv) => {
            print!("{}", probes::render(&kv));
            0
        }
        None => {
            eprintln!(
                "usage: cockpit-collect probe [now|core|core_detail|unsent|strands|sops|ratelim|reachable|well|repo_labels|livelock|dup_refs|statute|drift|mail|czar_triggers|hel|goodput|queue|slots|admission|tsd]"
            );
            1
        }
    }
}
