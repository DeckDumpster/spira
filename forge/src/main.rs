//! `forge <verb> <repo-dir> [args...]` — see DESIGN.md §3.1. Argv shape matches forge.sh's
//! own `case` dispatch exactly, so every caller (`SPIRA_FORGE`-named, bare, on PATH) needs
//! no change beyond conf.sh's default (`forge.sh` → `forge`). The verbs themselves live in the
//! library ([`forge::client`]), which in-process callers use directly.

use forge::finished::Finished;
use forge::real::{RealGh, RealProc};
use spira_otel::exit::ExitCode;
use std::io::Read;
use std::path::Path;

fn main() -> std::process::ExitCode {
    let first = std::env::args().nth(1);
    spira_otel::exit::finish(forge::telemetry::run(
        &forge::telemetry::sink(),
        first.as_deref(),
        || run_main().code(),
    ))
}

fn run_main() -> ExitCode {
    let mut argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.is_empty() {
        eprintln!("forge: usage: forge <verb> <repo-dir> [args...]");
        return ExitCode::from(1);
    }
    let cmd = argv.remove(0);
    if cmd == "webhook" {
        return webhook();
    }
    let repo = if !argv.is_empty() {
        argv.remove(0)
    } else {
        String::new()
    };
    let input = matches!(cmd.as_str(), "pr-create" | "variable-set").then(stdin_bytes);
    let out = forge::client::dispatch(
        &RealGh,
        &RealProc,
        &Finished::new(),
        &cmd,
        Path::new(&repo),
        &argv,
        input.as_deref(),
    );
    for l in forge::diag::take() {
        eprintln!("{l}");
    }
    for l in &out.lines {
        println!("{l}");
    }
    ExitCode::from(out.code.clamp(0, 255) as u8)
}

fn stdin_bytes() -> Vec<u8> {
    let mut buf = Vec::new();
    let _ = std::io::stdin().read_to_end(&mut buf);
    buf
}

/// `forge webhook`: no repository; the secret file and the Funnel port come from the configuration.
fn webhook() -> ExitCode {
    let configured = (|| {
        let cfg = |k: &str| spira_config::process::cfg(k);
        let settings = forge::webhook::Settings {
            secret_file: cfg("SPIRA_FORGE_HOOK_SECRET_FILE")?.trim().into(),
            funnel_port: cfg("SPIRA_FORGE_HOOK_FUNNEL_PORT")?
                .trim()
                .parse()
                .map_err(|_| "SPIRA_FORGE_HOOK_FUNNEL_PORT: not a port".to_string())?,
            tailscale: spira_config::funnel::tailscale_on(&cfg("SPIRA_TAILSCALE")?)?,
        };
        Ok::<_, String>((forge::webhook::RealHook::configured()?, settings))
    })();
    let (hook, settings) = match configured {
        Ok(c) => c,
        Err(e) => {
            eprintln!("forge: webhook: {e}");
            return ExitCode::from(2);
        }
    };
    let (code, said) = forge::webhook::run(&hook, &settings);
    forge::webhook::emit(&said, &mut std::io::stdout(), &mut std::io::stderr());
    ExitCode::from(code.clamp(0, 255) as u8)
}
