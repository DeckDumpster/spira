//! The git program's `watch.skew` requests: the snapshot of the host's release, git and queue
//! lock, the operator question, the refresh alarm line, and skew's own refresh.

use decider::Decider;
use deciders::watch_skew::ports::World;
use deciders::watch_skew::{Config, Decide, Mode, Question, Snapshot, Verify, ESCALATE, KEYS};
use spira_config::process::cfg;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The values of [`KEYS`] as the host resolves them, or why one cannot be.
pub fn pinned() -> Result<Config, String> {
    let values = decider::Values::of(
        KEYS.iter()
            .map(|k| Ok((*k, cfg(k)?)))
            .collect::<Result<Vec<_>, String>>()?
            .iter()
            .map(|(k, v)| (*k, v.as_str())),
    );
    Decide::configure(&values)
}

/// The host's skew world, under the declared harness home.
fn real() -> Result<skew::real::Real, String> {
    Ok(skew::real::Real::new(
        spira_config::resolve::locate_home_for_process()?,
    ))
}

/// The snapshot from the host's skew world: the same reads `check` and `refresh` make there.
pub fn snapshot(w: &dyn World, cfg: &Config) -> Snapshot {
    let home = w.home_repo();
    let repo = w
        .repo_root(&home)
        .filter(|p| w.is_git_repo(p))
        .unwrap_or_else(|| PathBuf::from(w.env("SPIRA_REPO").ok().flatten().unwrap_or_default()));
    let releases = PathBuf::from(&cfg.releases);
    let current = releases.join("current");
    let linked = w.is_symlink(&current);
    let mode = match (w.repo_land(&home).as_str(), linked) {
        ("queue.local", _) => Mode::Local,
        (_, true) => Mode::Release,
        (_, false) => Mode::Checkout,
    };
    let activated = linked.then(|| w.readlink(&current)).flatten();
    let manifest_commit = match &activated {
        Some(name) => w
            .read_to_string(&releases.join(name).join("MANIFEST"))
            .and_then(|t| {
                t.lines()
                    .find_map(|l| l.strip_prefix("commit "))
                    .map(|c| c.trim().to_string())
            }),
        None => w.rev_parse(&repo, "HEAD", false),
    };
    let base = if mode == Mode::Local {
        w.landref(Path::new(&home))
    } else {
        w.landref(&repo)
    };
    let tip = base.as_ref().and_then(|b| w.rev_parse(&repo, b, false));
    let head = w.rev_parse(&repo, "HEAD", false);
    let behind = match (&manifest_commit, &tip) {
        (Some(m), Some(t)) if cfg.ships_release && m != t && w.is_ancestor(&repo, m, t) => {
            w.rev_list_count(&repo, &format!("{m}..{t}"))
        }
        _ => None,
    };
    let verify = match (&activated, mode) {
        (Some(name), Mode::Local) => {
            let (ok, out) = w.release_verify_no_pre_activate(name, Some(&releases));
            Verify { ok, out }
        }
        _ => Verify {
            ok: true,
            out: String::new(),
        },
    };
    let hotfix_line = w
        .release_status()
        .lines()
        .find(|l| l.starts_with("RUNNING UNLANDED "))
        .map(str::to_string);
    let tag_sidecar = activated
        .as_ref()
        .and_then(|n| w.read_to_string(&releases.join(".tags").join(n)));
    let (mut tags, mut tag_commits) = (vec![], BTreeMap::new());
    if mode == Mode::Release {
        tags = w.tags_matching(&repo, "spira-release-*");
        tags.extend(w.tags_matching(&repo, "spira-[0-9]*.[0-9]*.[0-9]*"));
        let dir = cfg
            .release_repo
            .strip_prefix("file://")
            .unwrap_or(&cfg.release_repo);
        if tags.is_empty() && dir.starts_with('/') {
            tags = w.local_tag_sidecars(Path::new(dir));
        }
        for t in &tags {
            if let Some(c) = w.rev_parse(&repo, &format!("{t}^{{commit}}"), false) {
                tag_commits.insert(t.clone(), c);
            }
        }
    }
    let queue_lock_held = w.queue_lock_held(&home);
    Snapshot {
        repo: repo.display().to_string(),
        mode,
        activated,
        manifest_commit,
        base,
        tip,
        hotfix_line,
        verify,
        queue_lock_held,
        tags,
        tag_sidecar,
        decline_streak: 0,
        stamps: BTreeMap::new(),
        behind,
        tag_commits,
        head,
    }
}

/// `watch.skew.observe`, which the git program runs: the snapshot, from the host.
pub fn observe() -> Result<String, String> {
    let cfg = pinned()?;
    serde_json::to_string(&snapshot(&real()?, &cfg)).map_err(|e| e.to_string())
}

/// `watch.skew.escalate`: the operator question, through the mail library in-process.
pub fn escalate(input: &str) -> Result<String, String> {
    let q: Question = serde_json::from_str(input).map_err(|e| format!("{ESCALATE}: {e}"))?;
    real()?
        .mail_send_question(&q.subject, &q.body, &q.default)
        .map(|_| q.subject)
}

/// `watch.skew.log`: one line to `run/skew-refresh.log`, the refresh alarm log row.
pub fn log(input: &str) -> Result<String, String> {
    real()?.run_log_append(skew::REFRESH_ALARM_LOG, input);
    Ok(skew::REFRESH_ALARM_LOG.into())
}

/// `watch.skew.refresh`, which the git program runs: skew's own refresh of the repo `input` names
/// (fetch, stage-and-swap or release build/verify/activate, then overrides). Under `queue.local`
/// it is never asked.
pub fn refresh(input: &str) -> Result<String, String> {
    match skew::refresh(&real()?, Some(input), false) {
        0 => Ok(format!("refreshed {input}")),
        rc => Err(format!("skew refresh of {input} exited {rc}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t76gxw7)]
    #[test]
    fn an_operator_question_with_unreadable_input_is_refused_before_any_mail_is_sent() {
        let err = escalate("{").unwrap_err();
        assert!(err.starts_with(ESCALATE), "{err}");
    }
}
