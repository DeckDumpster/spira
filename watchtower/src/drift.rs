//! `--drift-check` — untracked or modified files in the production checkout, installed units and
//! drop-ins this install's manifest does not ship, or a declared bulk disk without its per-device
//! dirty cap (`bdi-drift`). One incident per class, deduped by ref, and not fenrir-exempt: drift
//! that never clears should escalate the longer nobody has looked.

use crate::incident::{self, AlarmOutcome, Finding};
use crate::log::log;
use install::checkout_drift::{checkout, Probe};

pub fn probe_of(d: install::unit_drift::UnitDrift) -> Probe {
    match d {
        install::unit_drift::UnitDrift::Clean => Probe::Clean,
        install::unit_drift::UnitDrift::Drift(t) => Probe::Drift(t),
        install::unit_drift::UnitDrift::Unreadable => Probe::Unreadable,
    }
}

pub const UNREADABLE_LIMIT: u32 = 3;

pub fn checkout_target(repo: Option<String>, release: Option<String>) -> Option<String> {
    repo.filter(|r| !r.is_empty())
        .or_else(|| release.filter(|r| !r.is_empty()))
}

pub fn is_retired_release(target: &str) -> bool {
    let p = std::path::Path::new(target);
    p.is_dir() && !p.join(".git").exists()
}

fn bump(state: &std::path::Path, unreadable: bool) -> u32 {
    if !unreadable {
        let _ = std::fs::remove_file(state);
        return 0;
    }
    let n = std::fs::read_to_string(state)
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(0)
        + 1;
    if let Some(dir) = state.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(state, n.to_string());
    n
}

/// The files a unit-drift probe names, relative to the unit directory: a drop-in keeps its `.d`
/// directory. The trailing hint line names none.
fn unit_files(probe: &str) -> Vec<String> {
    probe
        .lines()
        .filter_map(|l| {
            l.strip_prefix("UNSHIPPED ")
                .or_else(|| l.strip_prefix("RETIRE-NOW "))
        })
        .map(|l| std::path::Path::new(l.split_once(" (").map_or(l, |(path, _)| path)))
        .filter_map(|path| {
            let dropin = path
                .parent()
                .filter(|p| p.extension().is_some_and(|e| e == "d"));
            let base = dropin
                .and_then(std::path::Path::parent)
                .or_else(|| path.parent())?;
            Some(path.strip_prefix(base).ok()?.display().to_string())
        })
        .collect()
}

/// Raises at once when `files` differs from the list last raised: clearing first makes the intake
/// take the new title. The same list is left to the intake's reminder interval. The list is kept
/// only once the raise is taken, so a failed one is tried again. A suspended cause clears
/// nothing: no raise would replace the held alarm.
fn alarm_per_list(
    run_dir: &std::path::Path,
    now: i64,
    said: &std::path::Path,
    files: &[String],
    f: &Finding,
) -> AlarmOutcome {
    let list: String = files.iter().map(|name| format!("{name}\n")).collect();
    if crate::ctrl_gate::condition_suspended("unit-drift")
        || std::fs::read_to_string(said).is_ok_and(|s| s == list)
    {
        return incident::alarm_if_due(run_dir, now, f);
    }
    if let Err(e) = incident::clear("incident:unit-drift") {
        log(&format!(
            "watchtower: unit-drift list changed but the old alarm was not cleared: {e}"
        ));
        return AlarmOutcome::Failed;
    }
    let outcome = incident::alarm_outcome(f);
    if outcome == AlarmOutcome::Noted {
        let kept = said
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(said, list));
        if let Err(e) = kept {
            log(&format!(
                "watchtower: {}: {e} — the unit-drift list will be raised again",
                said.display()
            ));
        }
    }
    outcome
}

/// The declared bulk disks and the cap each must carry, as the config holds them.
pub struct BdiCfg {
    pub capped: String,
    pub max_ratio: String,
    pub sysfs: std::path::PathBuf,
}

impl BdiCfg {
    /// The one reading both callers use; `get`'s refusal names the missing key.
    pub fn read(get: impl Fn(&str) -> Result<String, String>) -> Result<Self, String> {
        Ok(BdiCfg {
            capped: get("SPIRA_BDI_CAPPED")?,
            max_ratio: get("SPIRA_BDI_MAX_RATIO")?,
            sysfs: get("SPIRA_BDI_SYSFS")?.into(),
        })
    }
}

/// The retired checkout already named by this process: a standing fact is said once, and
/// again only when it changes.
static RETIRED_SAID: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// Records `retired` as the standing fact; true when it differs from the one last named.
fn newly_retired(retired: Option<&str>) -> bool {
    let mut said = RETIRED_SAID
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if said.as_deref() == retired {
        return false;
    }
    *said = retired.map(str::to_string);
    retired.is_some()
}

pub fn run(
    now: i64,
    repo: &str,
    db: &str,
    home_repo: &str,
    run_dir: &std::path::Path,
    bdi: &BdiCfg,
) {
    let units = || {
        probe_of(install::unit_drift::units_drift(
            &install::unit_drift::default_unit_dir(),
        ))
    };
    pass(now, repo, db, home_repo, run_dir, bdi, &units);
}

#[allow(clippy::too_many_arguments)]
fn pass(
    now: i64,
    repo: &str,
    db: &str,
    home_repo: &str,
    run_dir: &std::path::Path,
    bdi: &BdiCfg,
    units: &dyn Fn() -> Probe,
) {
    let classes: [(&str, &str, String); 3] = [
        (
            "checkout-drift",
            "checkout",
            format!(
                "CHECKOUT DRIFT: {repo} carries untracked or modified files git does not expect"
            ),
        ),
        ("unit-drift", "units", String::new()),
        (
            "bdi-drift",
            "bdi",
            "BDI DRIFT: a declared bulk disk is missing its per-device dirty cap".to_string(),
        ),
    ];
    let said = run_dir.join("conditions").join("unit-drift.list");
    let mut found = false;
    for (cause, what, title) in classes {
        let state = run_dir
            .join("conditions")
            .join(format!("drift-unreadable-{what}.count"));
        if what == "checkout" && !repo.is_empty() && is_retired_release(repo) {
            bump(&state, false);
            let retired = [
                format!("incident:{cause}"),
                format!("incident:drift-unreadable-{what}"),
            ];
            incident::clear_ended(run_dir, |r| retired.iter().any(|x| x == r));
            if newly_retired(Some(repo)) {
                log(&format!("watchtower: drift-check: checkout half retired — {repo} is a release directory, not a git checkout"));
            }
            continue;
        }
        if what == "checkout" {
            newly_retired(None);
        }
        let probe = match what {
            "units" => units(),
            "bdi" => install::bdi_drift::bdi_drift(&bdi.capped, &bdi.max_ratio, &bdi.sysfs),
            _ if repo.is_empty() => Probe::Unreadable,
            _ => checkout(repo),
        };
        let blind = matches!(probe, Probe::Unreadable | Probe::NoAnswer);
        let n = bump(&state, blind);
        if !blind {
            incident::clear_ended(run_dir, |r| {
                r == format!("incident:drift-unreadable-{what}")
            });
        }
        found |= !matches!(probe, Probe::Clean);
        match probe {
            Probe::Drift(out) => {
                let files = (what == "units").then(|| unit_files(&out));
                let title = match &files {
                    Some(files) => format!(
                        "UNIT DRIFT: {} installed unit file(s) this install does not ship: {}",
                        files.len(),
                        files.join(", ")
                    ),
                    None => title,
                };
                let mut f = Finding::new(db, home_repo, &title, &out)
                    .reference(format!("incident:{cause}"))
                    .cause(cause);
                f.fenrir_exempt = false;
                let outcome = match &files {
                    Some(files) => alarm_per_list(run_dir, now, &said, files, &f),
                    None => incident::alarm_if_due(run_dir, now, &f),
                };
                if outcome == AlarmOutcome::Noted {
                    log(&format!("watchtower: drift-check filed {cause} escalation"));
                }
            }
            Probe::Unreadable | Probe::NoAnswer => {
                log(&format!(
                    "watchtower: drift-check: {what} check could not run ({n} consecutive)"
                ));
                if n >= UNREADABLE_LIMIT {
                    let title = format!("DRIFT CHECK BLIND: the {what} drift check could not run {n} times in a row");
                    let body = format!("the {what} drift check exited without a verdict {n} consecutive runs; the {what} half of the drift check is not checking anything.");
                    let f = Finding::new(db, home_repo, &title, &body)
                        .reference(format!("incident:drift-unreadable-{what}"))
                        .cause(format!("drift-unreadable-{what}"));
                    if incident::alarm_if_due(run_dir, now, &f) == AlarmOutcome::Noted {
                        log(&format!(
                            "watchtower: drift-check filed {what} unreadable escalation"
                        ));
                    }
                }
            }
            Probe::Clean => {
                incident::clear_ended(run_dir, |r| r == format!("incident:{cause}"));
                if what == "units" {
                    let _ = std::fs::remove_file(&said);
                }
            }
        }
    }
    if found {
        log("watchtower: drift-check complete");
    }
}
