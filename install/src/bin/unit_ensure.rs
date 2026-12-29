//! `unit-ensure` — the non-disruptive unit installer (`systemd/unit-ensure.sh`, in Rust).
//! Safe while dwarves are active: installs new/changed unit files and daemon-reloads, but
//! never restarts a running service. `landing-pass` runs this after every pass.
//!
//! usage: unit-ensure [--diff] [--retire] [--wait-for-systemd]
//! `--retire` also stops, disables and deletes this instance's units the release no longer ships.

use install::bootstrap;
use install::ensure;
use install::install_units::Ctx;
use install::systemctl::RealSystemctl;
use std::process::ExitCode;

fn main() -> ExitCode {
    install::telemetry::metered("unit-ensure", run_main)
}

fn run_main() -> ExitCode {
    let diff = std::env::args().skip(1).any(|a| a == "--diff");
    let retire = std::env::args().skip(1).any(|a| a == "--retire");
    let instance = bootstrap::nonempty_env("SPIRA_INSTANCE").unwrap_or_else(|| "prod".into());

    if diff {
        // unit-ensure.sh --diff execs install.sh --diff — the same diff, from units-install.
        let status = spira_config::bounded::bounded("units-install")
            .arg(&instance)
            .arg("--diff")
            .status();
        return match status {
            Ok(s) => ExitCode::from(s.code().unwrap_or(1) as u8),
            Err(e) => {
                eprintln!("unit-ensure: cannot run units-install: {e}");
                ExitCode::from(1)
            }
        };
    }

    if let Some(msg) = bootstrap::refuse_if_stale_release("unit-ensure") {
        eprintln!("{msg}");
        return ExitCode::from(1);
    }

    let templates_dir = bootstrap::templates_dir();
    let manifest = match bootstrap::manifest_from_env(&instance) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("unit-ensure: {e}");
            return ExitCode::from(1);
        }
    };
    let host = match bootstrap::host_from_env(&instance) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("unit-ensure: {e}");
            return ExitCode::from(1);
        }
    };
    let dir = bootstrap::unit_dir();
    let _ = std::fs::create_dir_all(&dir);
    let mut systemctl = RealSystemctl::from_env();
    if std::env::args().any(|a| a == release::activate::WAIT_FOR_SYSTEMD) {
        systemctl = systemctl.waiting();
    }
    let world_halted = bootstrap::world_halted();
    let no_suspend = |_: &str| false; // unit-ensure.sh never read ctrl.sh's suspended set either.
    let ctx = Ctx {
        unit_dir: &dir,
        templates_dir: &templates_dir,
        host: &host,
        manifest: &manifest,
        systemctl: &systemctl,
        suspended: &no_suspend,
        world_halted,
        probe: &install::test_daemon::DockerCli,
    };

    let adapter = bootstrap::declared(release::deploy::KEY).unwrap_or_default();
    let r = match ensure::run_under(
        &ctx,
        retire,
        &adapter,
        &install::retired_persona::rune_dirs(),
    ) {
        Ok(ensure::Under::Ran(r)) => r,
        Ok(ensure::Under::Aside(line)) => {
            println!("{line}");
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("unit-ensure: {e}");
            return ExitCode::from(1);
        }
    };
    for p in &r.removed {
        println!("unit-ensure: removed    {}", p.display());
    }
    for e in &r.errors {
        eprintln!("unit-ensure: {e}");
    }
    for u in &r.installed {
        println!("unit-ensure: installed  {u}");
    }
    for u in &r.retired {
        println!("unit-ensure: retired    {u} (this release does not ship it)");
    }
    for u in &r.updated {
        println!("unit-ensure: updated    {u}");
    }
    if !r.installed.is_empty() || !r.updated.is_empty() {
        println!(
            "unit-ensure: daemon-reload after {} change(s), {} unchanged",
            r.installed.len() + r.updated.len(),
            r.unchanged
        );
    } else {
        println!("unit-ensure: no changes — {} unit(s) current", r.unchanged);
    }
    for m in &r.missing_target {
        eprintln!("unit-ensure: MISSING-TARGET  {m}");
    }
    for u in &r.enabled_started {
        println!("unit-ensure: enabled+started  {u}");
    }

    if r.errors.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}
