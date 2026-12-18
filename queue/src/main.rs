//! `queue` — see DESIGN.md §2.

use std::process::ExitCode;

use queue::cli;
use queue::ports::World;
use queue::real::*;

use queue::conf::harness_home;

fn main() -> ExitCode {
    if spira_config::verbs::answered(cli::verbs()) {
        return ExitCode::SUCCESS;
    }
    if let Err(e) = spira_config::release_env::ensure_release_path() {
        eprintln!("queue: {e}");
        std::process::exit(2);
    }
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.len() == 1 && argv[0] == cli::CHECK_CONFIG {
        let rc = spira_config::process::check_config_verb("queue", queue::real::CONFIG_KEYS);
        return ExitCode::from(u8::try_from(rc).unwrap_or(1));
    }
    let cmd = match cli::parse(&argv) {
        Ok(c) => c,
        Err(cli::Usage(m)) => {
            eprintln!("{m}");
            return ExitCode::from(2);
        }
    };
    if cmd == cli::Cmd::Help {
        println!("{}", cli::USAGE);
        return ExitCode::SUCCESS;
    }
    let Some(home) = harness_home() else {
        eprintln!("queue: cannot find the harness (lib.sh): set SPIRA_HOME or SPIRA_RELEASE");
        return ExitCode::from(1);
    };
    let lib = RealLib {
        home: home.clone(),
        store: RealLc::configured(spira_store::lifecycle_row::lc_bin().ok().map(Into::into)),
        warn: std::sync::Arc::new(|m: &str| eprintln!("{m}")),
        retry: std::sync::Arc::new(spira_store::lifecycle_row::Retry::configured),
    };
    // spira-lc and the forge are configured by conf.sh; resolve once for them.
    let (bd, lc) = match queue::ports::Lib::context(&lib, None) {
        Ok((s, _)) => (
            RealBd {
                lc: s
                    .lc_bin
                    .as_ref()
                    .ok_or_else(|| "no spira-lc program".to_string())
                    .and_then(|b| spira_store::lc_call::LcClient::for_bin(&b.to_string_lossy())),
            },
            RealLc::configured(s.lc_bin.clone()),
        ),
        Err(e) => {
            eprintln!("queue: cannot resolve the harness configuration: {e}");
            return ExitCode::from(1);
        }
    };
    let (git, scripts, forge, config, clock, env, io) = (
        RealGit,
        RealScripts { home },
        RealForge,
        RealConfig,
        SysClock,
        SysEnv,
        StdEmit::new(),
    );
    let rounds = queue::round_bus::RoundBus::configured();
    let refs = spira_pub::refs::RefBus::configured("queue-refs");
    let w = World {
        git: &git,
        bd: &bd,
        lib: &lib,
        scripts: &scripts,
        forge: &forge,
        lc: &lc,
        config: &config,
        clock: &clock,
        env: &env,
        io: &io,
        rounds: &rounds,
        refs: &refs,
    };
    let _run = spira_store::askers::begin("queue", false);
    let rc = queue::telemetry::run(
        &queue::telemetry::sink(),
        argv.first().map(String::as_str),
        || queue::dispatch(&w, &cmd),
    );
    ExitCode::from(u8::try_from(rc.clamp(0, 255)).unwrap_or(1))
}
