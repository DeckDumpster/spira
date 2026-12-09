//! `--pr-stall-check` — PR-mode stall detector: a certified pr-mode bead older than the stall
//! window is escalated.

use crate::incident::{self, Finding};
use crate::lc;
use crate::log::log;
use crate::seams;
use spira_store::lc_call::LcClient;
use std::path::Path;

pub struct Cfg {
    pub stall_secs: i64,
}

impl Cfg {
    /// The check's config from the configured stall threshold in minutes.
    pub fn from_mins(stall_mins: i64) -> Cfg {
        Cfg {
            stall_secs: stall_mins * 60,
        }
    }
}

impl Default for Cfg {
    fn default() -> Self {
        Cfg::from_mins(60)
    }
}

/// Beads CERTIFIED for longer than `stall_secs` in a pr-mode repo:
/// the landing pass never opened their pull request. Pure over its inputs.
pub fn unopened(
    certified: &[lc::BeadRow],
    repo_of: &dyn Fn(&str) -> Option<String>,
    is_pr: &dyn Fn(&str) -> bool,
    now: i64,
    stall_secs: i64,
) -> Vec<(String, String, i64)> {
    certified
        .iter()
        .filter_map(|b| {
            let age = now - b.since?;
            if age < stall_secs {
                return None;
            }
            let repo = repo_of(&b.id)?;
            is_pr(&repo).then(|| (b.id.clone(), repo, age))
        })
        .collect()
}

/// What one pass positively read, which is all that can end an alarm it raised.
#[derive(Debug, Default)]
pub struct Seen {
    /// The unopened references standing; `None` when the store did not answer.
    unopened: Option<Vec<String>>,
}

impl Seen {
    /// Whether the condition behind `reference`, one of this check's, has ended.
    pub fn ended(&self, reference: &str) -> bool {
        reference.starts_with("incident:pr-stall-unopened:")
            && self
                .unopened
                .as_ref()
                .is_some_and(|u| !u.iter().any(|s| s == reference))
    }
}

fn escalate_unopened(
    reg: &spira_config::repos::Registry,
    now: i64,
    act: &Acting,
    raise: &mut dyn FnMut(&Finding),
) -> Option<Vec<String>> {
    let Acting {
        lc,
        cfg,
        db,
        home_repo,
    } = *act;
    let certified = lc::beads_in_on(lc, "CERTIFIED")?;
    let mut standing = Vec::new();
    let repo_of = |id: &str| {
        let refname = format!("refs/heads/spira/{id}");
        reg.all().into_iter().find(|n| {
            reg.root(n)
                .map(|r| crate::git::ref_exists(Some(&r), &refname))
                .unwrap_or(false)
        })
    };
    let is_pr = |repo: &str| reg.land(repo) == "pr";
    for (id, repo, age) in unopened(
        &certified,
        &repo_of,
        &is_pr,
        now,
        (30 * 60).min(cfg.stall_secs),
    ) {
        let body = format!(
            "PR stall: bead {id} in pr-mode repo {repo} has been CERTIFIED for {} minutes and no pull request is open.\n\nThe landing pass opens it; check that its walk is not held (SPIRA_BATCHER_FORGE_ENABLE) and that the branch exists in the repository checkout.\n",
            age / 60
        );
        let f = Finding::new(
            db,
            home_repo,
            &format!("PR STALL: {id} in {repo} is certified with no pull request"),
            &body,
        )
        .priority(1)
        .reference(format!("incident:pr-stall-unopened:{repo}:{id}"))
        .cause("pr-stall-unopened");
        standing.extend(f.reference.clone());
        raise(&f);
        log(&format!("watchtower: pr-stall-check: {id} in {repo} certified {age}s with no pull request — escalated"));
    }
    Some(standing)
}

pub fn run(now: i64, run_dir: &Path, db: &str, home_repo: &str, cfg: &Cfg) {
    let Some(lc) = lc::client() else {
        log("watchtower: pr-stall-check skipped — spira-lc is unreachable");
        return;
    };
    let registry = match seams::registry() {
        Ok(r) => r,
        Err(e) => {
            log(&format!("watchtower: pr-stall-check skipped — {e}"));
            return;
        }
    };
    let seen = pass(
        &registry,
        now,
        &Acting {
            lc: &lc,
            cfg,
            db,
            home_repo,
        },
        &mut |f| {
            incident::alarm(f);
        },
    );
    incident::clear_ended(run_dir, |r| seen.ended(r));
}

/// The store, config and filing identity one check pass acts with.
struct Acting<'a> {
    lc: &'a LcClient,
    cfg: &'a Cfg,
    db: &'a str,
    home_repo: &'a str,
}

/// One check pass over `reg`: certified-but-unopened escalations. Nothing is filed when the store
/// cannot answer.
fn pass(
    reg: &spira_config::repos::Registry,
    now: i64,
    act: &Acting,
    raise: &mut dyn FnMut(&Finding),
) -> Seen {
    let seen = Seen {
        unopened: escalate_unopened(reg, now, act, raise),
    };
    match &seen.unopened {
        None => log("watchtower: pr-stall-check skipped — spira-lc is unreachable"),
        Some(u) if !u.is_empty() => log("watchtower: pr-stall-check complete"),
        Some(_) => {}
    }
    seen
}
