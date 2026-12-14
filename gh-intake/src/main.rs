//! `gh-intake [--dry-run]` — see DESIGN.md. Ported from `spira/gh-intake.sh` (deleted,
//! sp-8fsql); same env vars, same argv shape, called by bare name on the release PATH.
//!
//! `gh-intake closeout <bead-id> <sha> <repo-path>` settles one issue by hand.

use gh_intake::closeout::{self, Ctx, Deps};
use gh_intake::logic;
use gh_intake::real::{
    FileSeen, FileStamp, RealBd, RealCloseouts, RealGh, RealGit, RealHttp, RealLifecycle, RealMail,
    RealRepo,
};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

fn usage() -> ExitCode {
    println!("gh-intake — ingest public GitHub issues as beads, with author triage.");
    println!();
    println!("  gh-intake [--dry-run]");
    println!("  gh-intake backfill --repo <name> [--dry-run]   (see `gh-intake backfill -h`)");
    println!("  gh-intake closeout <bead-id> <sha> <repo-path>");
    ExitCode::from(0)
}

/// SPIRA_HOME/SPIRA_RUN, neither a registered key: SPIRA_HOME names where to find
/// `$SPIRA_TOML` in the first place, and SPIRA_RUN's resolution (`resolve_run_dir`) also
/// judges the result against the instance's containment.
fn closeout_env() -> Result<(String, PathBuf), String> {
    let home = spira_config::resolve::locate_home_for_process()?;
    let env: std::collections::BTreeMap<String, String> = std::env::vars().collect();
    let run = spira_config::resolve::resolve_run_dir(&env, &home)?;
    Ok((home.to_string_lossy().into_owned(), run))
}

fn closeout_ctx(run: PathBuf) -> Result<Ctx, String> {
    Ok(Ctx {
        run,
        skuld_label: spira_config::process::cfg("SPIRA_SKULD_LABEL")?,
    })
}

fn closeout_cmd(args: &[String]) -> ExitCode {
    if args.len() != 3 {
        eprintln!("usage: gh-intake closeout <bead-id> <sha> <repo-path>");
        return ExitCode::from(2);
    }
    let (home, run) = match closeout_env() {
        Ok(v) => v,
        Err(e) => {
            eprintln!("gh-intake: {e}");
            return ExitCode::from(1);
        }
    };
    let ctx = match closeout_ctx(run) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("gh-intake: {e}");
            return ExitCode::from(1);
        }
    };
    let (bd, gh, git, repo, mail) = match ports(home) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("gh-intake: {e}");
            return ExitCode::from(1);
        }
    };
    let (lc, co) = match (RealLifecycle::new(), RealCloseouts::new()) {
        (Ok(l), Ok(c)) => (l, c),
        (Err(e), _) | (_, Err(e)) => {
            eprintln!("gh-intake: {e}");
            return ExitCode::from(1);
        }
    };
    let d = Deps {
        bd: &bd,
        gh: &gh,
        git: &git,
        repo: &repo,
        mail: &mail,
        lc: &lc,
        co: &co,
    };
    let log = closeout::gh_issue_closeout(&d, &ctx, &args[0], &args[1], Path::new(&args[2]));
    for l in log {
        println!("{l}");
    }
    ExitCode::from(0)
}

/// The fixture's stand-in mail program (`SPIRA_MAIL_BIN`, registered config); none (empty)
/// sends in-process.
fn mail_stand_in() -> Option<String> {
    spira_config::process::cfg("SPIRA_MAIL_BIN")
        .ok()
        .filter(|m| !m.is_empty())
}

#[allow(clippy::type_complexity)]
fn ports(home: String) -> Result<(RealBd, RealGh, RealGit, RealRepo, RealMail), String> {
    // SPIRA_MAIL_BIN is registered config, read where the intake pass reads it: one source.
    let mail = RealMail::new(mail_stand_in());
    Ok((
        RealBd::default(),
        RealGh,
        RealGit,
        RealRepo::new(home),
        mail,
    ))
}

fn backfill_cmd(args: &[String]) -> ExitCode {
    let (name, dry_run) = match logic::backfill_args(args) {
        Ok(logic::BackfillArgs::Help) => {
            println!("{}", logic::BACKFILL_USAGE);
            return ExitCode::from(0);
        }
        Ok(logic::BackfillArgs::Run { repo, dry_run }) => (repo, dry_run),
        Err((code, why)) => {
            eprintln!("gh-intake: {why}");
            return ExitCode::from(code);
        }
    };
    let home = match spira_config::resolve::locate_home_for_process() {
        Ok(h) => h.to_string_lossy().into_owned(),
        Err(e) => {
            eprintln!("gh-intake: {e}");
            return ExitCode::from(1);
        }
    };
    let cfg = match logic::config_from(&spira_config::process::cfg, dry_run) {
        Ok(c) => c,
        Err((code, why)) => {
            eprintln!("gh-intake: {why}");
            return ExitCode::from(code);
        }
    };
    let report = logic::backfill(
        &RealHttp::from_broker(),
        &RealBd::default(),
        &RealRepo::new(home),
        &cfg,
        &name,
    );
    emit(&report)
}

fn main() -> ExitCode {
    if let Err(e) = spira_config::release_env::ensure_release_path() {
        eprintln!("gh-intake: {e}");
        std::process::exit(2);
    }
    let op = match std::env::args().nth(1).as_deref() {
        Some("closeout") => "closeout",
        Some("backfill") => "backfill",
        _ => "intake",
    };
    let run = spira_otel::metrics::Run::begin(
        spira_config::process::cfg("SPIRA_METRICS_ENDPOINT")
            .ok()
            .as_deref(),
        "gh-intake",
        op,
    );
    let code = dispatch();
    run.end(spira_otel::metrics::outcome_of_exit(code));
    code
}

fn dispatch() -> ExitCode {
    let all_args: Vec<String> = std::env::args().skip(1).collect();
    if all_args.first().map(String::as_str) == Some("closeout") {
        return closeout_cmd(&all_args[1..]);
    }

    if all_args.first().map(String::as_str) == Some("backfill") {
        return backfill_cmd(&all_args[1..]);
    }

    let mut dry_run = false;
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--dry-run" => dry_run = true,
            "-h" | "--help" => return usage(),
            other => {
                eprintln!("gh-intake: unknown argument: {other}");
                return ExitCode::from(2);
            }
        }
    }

    let spira_home = match spira_config::resolve::locate_home_for_process()
        .map(|home| home.to_string_lossy().into_owned())
    {
        Ok(v) => v,
        Err(e) => {
            eprintln!("gh-intake: {e}");
            return ExitCode::from(1);
        }
    };
    let stand_in = mail_stand_in();

    let cfg = match logic::config_from(&spira_config::process::cfg, dry_run) {
        Ok(c) => c,
        Err((code, why)) => {
            eprintln!("gh-intake: {why}");
            return ExitCode::from(code);
        }
    };

    let http = RealHttp::from_broker();
    let bd = RealBd::default();
    let repo_port = RealRepo::new(spira_home);
    let mail = RealMail::new(stand_in);

    let env: std::collections::BTreeMap<String, String> = std::env::vars().collect();
    let run_dir = match spira_config::resolve::locate_home_for_process()
        .and_then(|h| spira_config::resolve::resolve_run_dir(&env, &h))
    {
        Ok(v) => v,
        Err(e) => {
            eprintln!("gh-intake: {e}");
            return ExitCode::from(1);
        }
    };
    let stamp = FileStamp(run_dir.join("gh-intake.last-ok"));

    let seen = FileSeen(run_dir.join("gh-intake.seen"));
    let lc = match RealLifecycle::new() {
        Ok(l) => l,
        Err(e) => {
            eprintln!("gh-intake: {e}");
            return ExitCode::from(1);
        }
    };
    let report = logic::run(&http, &bd, &lc, &repo_port, &mail, &stamp, &seen, &cfg);
    emit(&report)
}

fn emit(report: &logic::Report) -> ExitCode {
    for line in &report.out {
        println!("{line}");
    }
    for line in &report.err {
        eprintln!("{line}");
    }
    ExitCode::from(report.code.clamp(0, 255) as u8)
}
