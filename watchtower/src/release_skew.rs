//! `--release-skew-check` — live `spira-*` units spread over more than one release for
//! longer than a dwarf's lifetime means something old is still spawning successors.

use crate::incident::{self, Finding};
use crate::log::log;
use runtime::units::{UnitDetail, UnitState, Units};
use std::collections::BTreeMap;
use std::path::Path;

pub struct Cfg {
    pub systemctl: Option<String>,
    pub max_secs: i64,
    pub dwarf_max_secs: i64,
}

impl Cfg {
    fn grace(&self, activated: Option<i64>, now: i64) -> Grace {
        Grace {
            activated,
            now,
            dwarf_max_secs: self.dwarf_max_secs,
        }
    }
}

/// A dwarf (either name, `runtime::units::is_dwarf_unit`) that started before `activated` and is within `dwarf_max_secs` of its start finishes
/// on the release it was called from by design; it is not skew. Sessions renew their lease while
/// they work, so this bound is the longest a healthy session runs, and is wider than `Cfg::max_secs`.
pub struct Grace {
    pub activated: Option<i64>,
    pub now: i64,
    pub dwarf_max_secs: i64,
}

impl Grace {
    fn excuses(&self, id: &str, started: Option<i64>) -> bool {
        match (self.activated, started) {
            (Some(act), Some(st)) => {
                runtime::units::is_dwarf_unit(id)
                    && st < act
                    && self.now - st <= self.dwarf_max_secs
            }
            _ => false,
        }
    }
}

fn release_of(u: &UnitDetail) -> Option<&str> {
    u.environment
        .iter()
        .find_map(|e| e.trim_matches(['"', '\'']).strip_prefix("SPIRA_RELEASE="))
}

/// Live-unit count per release, from the active units' `Environment` and start time.
pub fn count_by_release(
    units: &[UnitDetail],
    resolve: impl Fn(&str) -> Option<String>,
    grace: &Grace,
) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for u in units {
        if let Some(r) = release_of(u) {
            let started = u.since_ms.map(|ms| (ms / 1000) as i64);
            if grace.excuses(&u.name, started) {
                continue;
            }
            let r = r.trim_end_matches('/');
            let resolved = resolve(r);
            let r = resolved.as_deref().unwrap_or(r).trim_end_matches('/');
            let sha = r.rsplit('/').next().unwrap_or(r);
            *counts.entry(sha.to_string()).or_insert(0) += 1;
        }
    }
    counts
}

/// When `current` was last repointed: the mtime of the symlink beside the release roots.
fn activation_time(units: &[UnitDetail]) -> Option<i64> {
    use std::os::unix::fs::MetadataExt;
    let root = units.iter().find_map(release_of)?;
    let parent = Path::new(root.trim_end_matches('/')).parent()?;
    std::fs::symlink_metadata(parent.join(spira_config::release_skew::CURRENT))
        .ok()
        .map(|m| m.mtime())
}

#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    Clear,
    Since(i64),
    Anomaly,
}

/// `since` is when more than one release was first seen live; `None` if it was not.
pub fn decide(releases: usize, since: Option<i64>, now: i64, max_secs: i64) -> Verdict {
    if releases < 2 {
        return Verdict::Clear;
    }
    match since {
        None => Verdict::Since(now),
        Some(s) if now - s > max_secs => Verdict::Anomaly,
        Some(s) => Verdict::Since(s),
    }
}

pub fn run(now: i64, run_dir: &Path, db: &str, home_repo: &str, cfg: &Cfg) {
    let _ = check(
        runtime::units::host(cfg.systemctl.as_deref()).as_ref(),
        now,
        run_dir,
        db,
        home_repo,
        cfg,
    );
}

pub fn check(
    units: &dyn Units,
    now: i64,
    run_dir: &Path,
    db: &str,
    home_repo: &str,
    cfg: &Cfg,
) -> Option<Verdict> {
    let active: Vec<UnitDetail> = match units.list("spira-*") {
        Ok(all) => all
            .into_iter()
            .filter(|u| u.state == UnitState::Active)
            .collect(),
        Err(e) => {
            log(&format!(
                "watchtower: release-skew-check skipped — cannot list units: {e}"
            ));
            return None;
        }
    };
    let grace = cfg.grace(activation_time(&active), now);
    let counts = count_by_release(
        &active,
        |p| {
            std::fs::canonicalize(p)
                .ok()
                .map(|c| c.to_string_lossy().into_owned())
        },
        &grace,
    );
    let stamp = run_dir.join("release-skew.since");
    let since = std::fs::read_to_string(&stamp)
        .ok()
        .and_then(|s| s.trim().parse().ok());
    let verdict = decide(counts.len(), since, now, cfg.max_secs);
    match &verdict {
        Verdict::Clear => {
            let _ = std::fs::remove_file(&stamp);
            incident::clear_ended(run_dir, |r| r == "incident:release-skew");
        }
        &Verdict::Since(s) => {
            if since != Some(s) {
                let _ = std::fs::write(&stamp, s.to_string());
            }
            log(&format!(
                "watchtower: release-skew-check: live units span {} releases {counts:?}",
                counts.len()
            ));
        }
        Verdict::Anomaly => {
            let body = format!(
                "Live spira units have run from more than one release for over {}s: {counts:?}.\n\nA process from an old release keeps spawning successors (refills, landing passes) from itself, so landed fixes are not in force. Find the old-release units and stop them; `release status` names the current release.\n",
                cfg.max_secs
            );
            let f = Finding::new(
                db,
                home_repo,
                "RELEASE SKEW: live units span more than one release",
                &body,
            )
            .priority(1)
            .reference("incident:release-skew")
            .cause("release-skew");
            incident::alarm(&f);
            log("watchtower: release-skew-check filed escalation");
        }
    }
    Some(verdict)
}
