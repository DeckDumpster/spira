//! `gate [--home <spira-dir>] [--release-bins] <branch> [repo-name]` — see DESIGN.md.
//! `gate [--home <spira-dir>] --definition [--json] [repo-name]` — the landing ref's gate command.
//! `gate fences --tree <dir> [--bin-dir <dir>]` — the fences a round runs on its tree.
//! `gate [--home <spira-dir>] prebuild [repo-name]` — build the landing ref for the next gates.

use gate::engine::{Args, Trial};
use gate::real::{install_signal_handlers, Real};
use std::path::PathBuf;

/// The declared harness home: `SPIRA_HOME`, else `$SPIRA_RELEASE/spira`; neither set is a refusal naming them.
fn default_home() -> Result<PathBuf, String> {
    spira_config::resolve::locate_home_for_process()
}

const IN_UNIT_ENV: &str = "SPIRA_GATE_IN_UNIT";

fn confine(
    self_exe: &std::path::Path,
    args: &[String],
) -> Option<Result<std::convert::Infallible, String>> {
    use std::os::unix::process::CommandExt;
    let quota = std::env::var(gate::cgroup::QUOTA_ENV)
        .ok()
        .filter(|v| !v.is_empty())?;
    if std::env::var_os(IN_UNIT_ENV).is_some() {
        return None;
    }
    let weight = match spira_config::process::build_cpu_weight() {
        Ok(w) => w,
        Err(e) => return Some(Err(e)),
    };
    let argv = match gate::cgroup::scope_argv(&quota, weight, self_exe, args) {
        Ok(a) => a,
        Err(e) => return Some(Err(e)),
    };
    // batch-job: child is spawned or exec-replaced, not awaited under a deadline
    let err = std::process::Command::new(&argv[0])
        .args(&argv[1..])
        .env(IN_UNIT_ENV, "1")
        .exec();
    Some(Err(format!("cannot exec {}: {err}", argv[0])))
}

/// Move into the quota's own unit when one is configured. Err is why it cannot, with no verdict
/// given; it returns at all only when there is nothing to move into.
fn confine_here() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match std::env::current_exe()
        .map_err(|e| e.to_string())
        .map(|exe| confine(&exe, &args))
    {
        Ok(Some(Err(why))) | Err(why) => Err(why),
        Ok(_) => Ok(()),
    }
}

fn cannot_confine(branch: &str, repo: Option<&str>, why: &str) {
    let rp = repo.unwrap_or("?");
    eprintln!(
        "gate: VERDICT=NO_VERDICT reason=cgroup-unavailable branch={branch} repo={rp} suite=-"
    );
    eprintln!(
        "gate: {} is set but the gate cannot run in its own unit: {why}",
        gate::cgroup::QUOTA_ENV
    );
}

fn main() {
    let mut argv: Vec<String> = std::env::args().skip(1).collect();
    if gate::asks_help(&argv) {
        print!("{}", gate::USAGE);
        std::process::exit(0);
    }
    // `gate fences --tree <dir>`: the fences a round runs on its merged tree (fences.rs).
    if argv.first().map(String::as_str) == Some("fences") {
        std::process::exit(gate::fences::main(&argv[1..]));
    }
    if argv.first().map(String::as_str) == Some("check-crates") {
        std::process::exit(gate::check_crates::main(&argv[1..]));
    }
    if argv.first().map(String::as_str) == Some("fixture-config") {
        std::process::exit(gate::fixture::main(&argv[1..]));
    }
    if argv.first().map(String::as_str) == Some("spawn-tally") {
        std::process::exit(gate::spawn_tally::main(&argv[1..]));
    }
    if argv.first().map(String::as_str) == Some("testenv-image") {
        std::process::exit(gate::testenv_image::main(&argv[1..]));
    }
    if argv.first().map(String::as_str) == Some("alert-drill") {
        std::process::exit(gate::alert_drill::main(&argv[1..]));
    }
    if argv.first().map(String::as_str) == Some("run-guard") {
        std::process::exit(gate::run_guard::main(&argv[1..]));
    }
    if argv.first().map(String::as_str) == Some("alert-routes") {
        std::process::exit(gate::alert_drill::routes_main(&argv[1..]));
    }
    if argv.first().map(String::as_str) == Some("grafana-log") {
        std::process::exit(gate::grafana_log::main(&argv[1..]));
    }
    if argv.first().map(String::as_str) == Some("lint-run") {
        std::process::exit(gate::lint_run::main(&argv[1..]));
    }
    if argv.first().map(String::as_str) == Some("fence-run") {
        std::process::exit(gate::fences::run_main(&argv[1..]));
    }
    if matches!(argv.first().map(String::as_str), Some("status" | "cancel")) {
        let run = match spira_config::process::cfg("SPIRA_RUN") {
            Ok(r) => PathBuf::from(r),
            Err(e) => {
                eprintln!("gate {}: {e}", argv[0]);
                std::process::exit(1);
            }
        };
        let rc = if argv[0] == "status" {
            gate::machine::status_main(&run, &argv[1..])
        } else {
            gate::machine::cancel_main(&run, &argv[1..])
        };
        std::process::exit(rc);
    }
    let mut home = None;
    if matches!(
        argv.first().map(String::as_str),
        Some("test-review-tools" | "test-review-run")
    ) {
        match default_home() {
            Ok(h) => std::process::exit(gate::test_review::detached_main(&argv, &h)),
            Err(e) => {
                eprintln!("gate {}: {e}", argv[0]);
                std::process::exit(2);
            }
        }
    }
    if argv.first().map(String::as_str) == Some("test-review") {
        std::process::exit(gate::test_review::main(&argv[1..], default_home));
    }
    if argv.first().map(String::as_str) == Some("--home") {
        if argv.len() < 2 {
            eprintln!("gate: --home needs a directory");
            std::process::exit(1);
        }
        home = Some(PathBuf::from(argv.remove(1)));
        argv.remove(0);
    }
    let home = match home.map(Ok).unwrap_or_else(default_home) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("gate: {e}");
            std::process::exit(2);
        }
    };
    if argv.first().map(String::as_str) == Some("prebuild") {
        let _run = spira_store::askers::begin("gate", false);
        let repo = argv.get(1).filter(|r| !r.is_empty()).cloned();
        if let Err(why) = confine_here() {
            cannot_confine("-", repo.as_deref(), &why);
            std::process::exit(1);
        }
        install_signal_handlers();
        let world = Real::new(home.clone());
        std::process::exit(gate::engine::prebuild(&world, home, repo));
    }
    // `--release-bins` (sp-z61hj): on a PASS, build the judged tree's release binaries in the
    // gate tree for a hand landing (engine.rs `release_bins`).
    let mut release_bins = false;
    if argv.first().map(String::as_str) == Some("--release-bins") {
        release_bins = true;
        argv.remove(0);
    }
    if argv.first().map(String::as_str) == Some("--definition") {
        let json = argv.get(1).map(String::as_str) == Some("--json");
        let repo = argv
            .get(if json { 2 } else { 1 })
            .filter(|r| !r.is_empty())
            .cloned();
        let world = Real::new(home.clone());
        match gate::engine::definition_answer(&world, repo.as_deref()) {
            Ok(answer) => {
                println!(
                    "{}",
                    if json {
                        answer.to_json()
                    } else {
                        answer.command
                    }
                );
                std::process::exit(0);
            }
            Err(e) => {
                eprintln!("gate: --definition: {e}");
                std::process::exit(1);
            }
        }
    }
    let Some(branch) = argv.first().filter(|b| !b.is_empty()).cloned() else {
        eprintln!("gate.sh: 1: usage: gate.sh [--release-bins] <branch> [repo-name]");
        std::process::exit(1);
    };
    let repo = argv.get(1).filter(|r| !r.is_empty()).cloned();
    if let Err(why) = confine_here() {
        cannot_confine(&branch, repo.as_deref(), &why);
        std::process::exit(1);
    }
    install_signal_handlers();
    // A panic unwinding out of `Trial::run` (a bug, not a signal) would otherwise exit via
    // Rust's default panic runtime with no `gate: VERDICT=` line at all — the same hang for
    // a waiter as a SIGKILL, just self-inflicted (sp-tcarr).
    {
        let br = branch.clone();
        let rp = repo.clone().unwrap_or_else(|| "?".to_string());
        std::panic::set_hook(Box::new(move |info| {
            eprintln!("gate: VERDICT=NO_VERDICT reason=exit-101 branch={br} repo={rp} suite=-");
            eprintln!("gate: panic: {info}");
        }));
    }
    let world = Real::new(home.clone());
    let code = Trial::new(
        &world,
        Args {
            home,
            branch,
            repo,
            release_bins,
        },
    )
    .run();
    std::process::exit(code);
}
