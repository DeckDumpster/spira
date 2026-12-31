//! incident — CLI entry point. DESIGN.md has the subcommand contract in full; this file
//! only reads the environment and argv, builds a `run::FileConfig`, and dispatches.
//!
//!   incident systemd <unit>           file an incident for a failed systemd user unit
//!   incident file <title> [-|<file>]  file one from an arbitrary payload
//!   incident alarm --clear <reference>  the condition ended: clear its retained `alarm/<reference>`
//!   incident clear-retired              clear held alarms on the retired list; run at activation
//!   incident grafana-alarms [address] hold Grafana's notifications as `alarm/grafana/<rule uid>`
//!   incident retry [<reference>]      make refused and unread rows pending again
//!   incident list                     open incidents, then the unfiled rows
//!   incident collapse <dup> --of <keep>  mark <dup> a duplicate of <keep> and label it for the meter
//!
//! `backfill-ref-labels`, `retire-unsatisfiable-delivers` and `repair-mismatch-delivers`
//! are retired (DESIGN.md §Decisions): one-time migrations with no live caller, already
//! believed applied everywhere the ref: label and the delivers: schema matter.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
use std::process::ExitCode;

use incident::intake::*;
use incident::ports::Bd;
use incident::real::{RealBd, RealClock, RealMailer};
use incident::run;
use spira_pub::report::Reporter;

/// `incident alarm --clear <reference>`: the detector saw its condition end.
fn cmd_alarm_clear(env: &Env, reference: &str) -> ExitCode {
    match incident::alarm::clear_held(env, &Reporter::new("incident"), reference) {
        Ok(()) => {
            println!("cleared");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("incident: alarm --clear: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `incident clear-retired`: the running release's own list.
fn cmd_clear_retired(env: &Env) -> ExitCode {
    let done = spira_home_dir()
        .map(|h| h.join(incident::alarm::RETIRED_FILE))
        .and_then(|path| {
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))
        })
        .and_then(|text| {
            incident::alarm::clear_retired_held(env, &Reporter::new("incident"), &text)
        })
        .and_then(|mut cleared| {
            let lc = |args: &[&str]| {
                let r = spira_store::lc_call::LcClient::configured()?
                    .call(args)
                    .map_err(String::from)?;
                match r.code {
                    0 => Ok(r.out),
                    c => Err(format!(
                        "spira-lc {}: exit {c}: {}",
                        args.join(" "),
                        r.why()
                    )),
                }
            };
            cleared.extend(incident::alarm::clear_watcher_remains(
                std::path::Path::new(&env.spira_run),
                &lc,
                &Reporter::new("incident"),
            )?);
            Ok(cleared)
        });
    match done {
        Ok(cleared) => {
            for reference in &cleared {
                println!("cleared {reference}");
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("incident: clear-retired: {e}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_retry(bd: &dyn Bd, reference: Option<&str>) -> ExitCode {
    let key = reference.map(spira_store::incident::key);
    match bd.incident_rows().retry(key.as_deref()) {
        Ok(n) => {
            println!("retried {n}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("incident: retry: {e}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_list(env: &Env, bd: &incident::real::RealBd) -> ExitCode {
    if env.db.is_none() {
        return require_db(env);
    }
    let open = |labels: &str| {
        bd.list_beads(
            incident::decide::Scope::Unfinished,
            Some(labels),
            None,
            None,
        )
    };
    // The intake's own filings under Skuld's label are the ones carrying a `ref:` label.
    let routed = incident::decide::incident_labels(
        None,
        incident::intake::env("SPIRA_SCOPE_LABEL").as_deref(),
        &env.skuld_label,
    );
    let rows = match open(&env.labels).and_then(|mut rows| {
        if !env.skuld_label.is_empty() {
            for (row, bead) in open(&routed)? {
                if row.labels.iter().any(|l| l.starts_with("ref:"))
                    && !rows.iter().any(|(r, _)| r.id == row.id)
                {
                    rows.push((row, bead));
                }
            }
        }
        Ok(rows)
    }) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("incident: list: {e}");
            return ExitCode::FAILURE;
        }
    };
    for (row, bead) in rows {
        let priority = bead
            .get("priority")
            .and_then(|p| p.as_i64())
            .map(|p| p.to_string())
            .unwrap_or_else(|| "?".into());
        let title = bead.get("title").and_then(|t| t.as_str()).unwrap_or("");
        println!("{} P{priority} {title}", row.id);
    }
    match bd.incident_rows().list() {
        Ok(unfiled) => {
            for (_, r) in unfiled {
                println!(
                    "unfiled {} ({} event(s)) {} {}",
                    r.payload.reference,
                    r.events,
                    r.standing(),
                    r.payload.title
                );
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("incident: list: the unfiled rows: {e}");
            ExitCode::FAILURE
        }
    }
}

/// A green landing ends the repo's held local reds raised before it, and closes its open local-red
/// beads.
fn cmd_supersede_red(env: &Env, bd: &RealBd, repo: &str, landing: &str, round: &str) -> ExitCode {
    let landed_at = spira_config::vtime::now_epoch() as i64;
    let cleared = match incident::alarm::clear_superseded_held(
        env,
        &Reporter::new("incident"),
        &incident::supersede::red_ref_prefix(repo),
        landed_at,
    ) {
        Ok(cleared) => cleared,
        Err(e) => {
            eprintln!("incident supersede-red: {e}");
            return ExitCode::FAILURE;
        }
    };
    for reference in &cleared {
        ilog(&format!("supersede-red: cleared {reference}"));
    }
    let Some(plan_label) = incident::intake::env("SPIRA_PLAN_LABEL") else {
        eprintln!("incident supersede-red: SPIRA_PLAN_LABEL is not set — the plan lane's reds cannot be listed");
        return ExitCode::FAILURE;
    };
    let Some(skuld_label) = incident::intake::env("SPIRA_SKULD_LABEL") else {
        eprintln!("incident supersede-red: SPIRA_SKULD_LABEL is not set — the reds awaiting a cover sheet cannot be listed");
        return ExitCode::FAILURE;
    };
    let s = incident::supersede::RealSuperseder {
        bd,
        labels: vec![
            env_or("SPIRA_INCIDENT_LABEL", "incident"),
            plan_label,
            skuld_label,
        ],
    };
    match incident::supersede::supersede(&s, repo, round, landing, landed_at) {
        Ok(outcomes) => {
            for o in &outcomes {
                ilog(&format!("supersede-red: {o:?}"));
            }
            let closed = outcomes
                .iter()
                .filter(|o| matches!(o, incident::supersede::Outcome::Closed(_)))
                .count();
            println!(
                "cleared {} alarm(s), closed {closed} of {}",
                cleared.len(),
                outcomes.len()
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("incident supersede-red: {e}");
            ExitCode::FAILURE
        }
    }
}

fn main() -> ExitCode {
    if let Err(e) = spira_config::release_env::ensure_release_path() {
        eprintln!("incident: {e}");
        std::process::exit(2);
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("grafana-alarms") {
        let cfg = spira_config::process::cfg;
        let done = match args.get(1).map(String::as_str) {
            None => incident::grafana::serve(&cfg),
            Some("address") => cfg(incident::grafana::ADDR_KEY)
                .and_then(|spec| incident::grafana::listen_addr(&spec))
                .map(|addr| println!("{addr}")),
            Some(other) => Err(format!("unknown argument {other:?}; only `address`")),
        };
        return match done {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("incident: grafana-alarms: {e}");
                ExitCode::from(2)
            }
        };
    }
    let env_cfg = match Env::load() {
        Ok(e) => e,
        Err(e) => {
            eprintln!("incident: {e}");
            return ExitCode::from(2);
        }
    };

    if let Some("clear-retired") = args.first().map(String::as_str) {
        return cmd_clear_retired(&env_cfg);
    }

    if args.first().map(String::as_str) == Some("alarm") {
        let (Some("--clear"), Some(reference), None) =
            (args.get(1).map(String::as_str), args.get(2), args.get(3))
        else {
            eprintln!("usage: incident alarm --clear <reference>");
            return ExitCode::from(2);
        };
        return cmd_alarm_clear(&env_cfg, reference);
    }

    let bd = match RealBd::from_env() {
        Ok(b) => b,
        Err(e) => {
            eprintln!("incident: {e}");
            return ExitCode::from(2);
        }
    };
    let mailer = RealMailer;
    let clock = RealClock;
    let provenance = env_cfg.provenance();
    let _ = &provenance;

    match args.first().map(String::as_str) {
        Some("systemd") => {
            let Some(unit) = args.get(1) else {
                eprintln!("usage: incident systemd <unit>");
                return ExitCode::from(2);
            };
            if env_cfg.db.is_none() {
                return require_db(&env_cfg);
            }
            cmd_systemd(&env_cfg, &bd, &mailer, &clock, unit)
        }
        Some("file") => {
            let Some(title) = args.get(1) else {
                eprintln!("usage: incident file <title> [-|<file>]");
                return ExitCode::from(2);
            };
            if env_cfg.db.is_none() {
                return require_db(&env_cfg);
            }
            let src = args.get(2).map(String::as_str).unwrap_or("-");
            cmd_file(&env_cfg, &bd, &mailer, &clock, title, src)
        }
        Some("retry") => cmd_retry(&bd, args.get(1).map(String::as_str)),
        Some("list") => cmd_list(&env_cfg, &bd),
        Some("supersede-red") => {
            let (Some(repo), Some(landing), Some(round), None) =
                (args.get(1), args.get(2), args.get(3), args.get(4))
            else {
                eprintln!("usage: incident supersede-red <repo> <landing-sha> <round>");
                return ExitCode::from(2);
            };
            if env_cfg.db.is_none() {
                return require_db(&env_cfg);
            }
            cmd_supersede_red(&env_cfg, &bd, repo, landing, round)
        }
        Some("collapse") => {
            let (Some(dup), Some("--of"), Some(keep), None) = (
                args.get(1),
                args.get(2).map(String::as_str),
                args.get(3),
                args.get(4),
            ) else {
                eprintln!("usage: incident collapse <dup> --of <keep>");
                return ExitCode::from(2);
            };
            let Some(db) = env_cfg.db.as_deref() else {
                return require_db(&env_cfg);
            };
            match run::collapse(&bd, db, dup, keep) {
                Ok(()) => {
                    println!("collapsed {dup} into {keep}");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("incident collapse: {e}");
                    ExitCode::from(1)
                }
            }
        }
        _ => {
            eprintln!("incident.sh — turn a production event into a bead\n\n  incident systemd <unit>           file an incident for a failed systemd user unit\n  incident file <title> [-|<file>]  file one from an arbitrary payload\n  incident alarm --clear <reference>  clear a condition held before alarms moved to Grafana\n  incident clear-retired              clear held alarms on the retired list\n  incident grafana-alarms           hold Grafana's notifications as alarm topics\n  incident retry [<reference>]      make refused and unread rows pending again\n  incident list                     open incidents, then the unfiled rows\n  incident collapse <dup> --of <keep>  mark a duplicate incident");
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tlo7jbk)]
    #[test]
    fn systemd_payload_carries_the_systemctl_facts_and_reads_no_journal() {
        let p = systemd_payload(
            "spira-x.service",
            "h",
            "2026-01-01T00:00:00Z",
            "Result=exit-code\nExecMainStatus=3\n",
        );
        assert!(
            p.contains("Result=exit-code") && p.contains("ExecMainStatus=3"),
            "{p}"
        );
        assert!(p.contains("systemctl --user status spira-x.service"), "{p}");
        assert!(!p.contains("journal"), "{p}");
    }

    /// A NON-registered name still falls back to `spira_config::resolve()` between the raw
    /// environment and the caller's own default — unchanged by the `SPIRA_WATCHER_INTERVAL_S`
    /// migration below, since `SPIRA_NO_SUCH_KEY_AT_ALL_EVER` is not in `spira/conf.d`.
    #[test_id(tzs191s)]
    #[test]
    fn a_non_registered_name_still_falls_back_through_the_registry() {
        assert_eq!(env("SPIRA_NO_SUCH_KEY_AT_ALL_EVER"), None);
    }
}
