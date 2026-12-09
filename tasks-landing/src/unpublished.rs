//! How far a queue.local repo's forge trails its landing ref, measured from the checkout.
//! `read_at` is when the forge tip was last known current, so a failed refresh ages the measure.

use std::path::Path;
use std::time::Duration;

use crate::queue_step::edge::git_with;

/// Whether the landing ref and the forge's remote-tracking ref are one commit already: no fetch can
/// make them agree, and the first one that moves the forge past it is seen after the landing ref moves.
pub fn published(repo: &Path, base: &str, remote: &str, branch: &str) -> bool {
    spira_config::git_refs::same_tip(repo, base, &format!("refs/remotes/{remote}/{branch}"))
        .is_some()
}

const GIT_DEADLINE: Duration = Duration::from_secs(5);

#[derive(Debug, PartialEq)]
pub struct Measured {
    pub landing_tip: String,
    pub forge_tip: String,
    pub count: u64,
    pub oldest_arrival: Option<u64>,
    pub read_at: u64,
}

pub fn measure_repo(
    git: &Path,
    repo: &Path,
    base: &str,
    remote: &str,
    branch: &str,
    now: u64,
) -> Result<Measured, String> {
    let tracking = format!("refs/remotes/{remote}/{branch}");
    let forge_tip =
        rev(git, repo, &tracking).map_err(|e| format!("{e}: the forge has not been fetched"))?;
    let landing_tip = rev(git, repo, base)?;
    let age = last_fetch_age(repo, now)
        .or_else(|| {
            (forge_tip == landing_tip)
                .then(|| ref_file_age(repo, &tracking, now))
                .flatten()
        })
        .or_else(|| tip_age(git, repo, &tracking, now))
        .ok_or("the forge tip's age is unknown: no fetch left a FETCH_HEAD or a reflog")?;
    let (count, oldest_arrival) = if forge_tip == landing_tip {
        (0, None)
    } else {
        range_facts(git, repo, base, &forge_tip, &landing_tip)?
    };
    Ok(Measured {
        landing_tip,
        forge_tip,
        count,
        oldest_arrival,
        read_at: now.saturating_sub(age),
    })
}

/// Seconds since a fetch last completed in the checkout (FETCH_HEAD is rewritten even when no ref moved).
fn last_fetch_age(repo: &Path, now: u64) -> Option<u64> {
    let (gitdir, _) = spira_config::git_refs::git_dirs(repo)?;
    let modified = std::fs::metadata(gitdir.join("FETCH_HEAD"))
        .ok()?
        .modified()
        .ok()?;
    let at = modified
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    Some(now.saturating_sub(at))
}

/// Seconds since the remote-tracking ref's own file was written, for a checkout whose fetches left no FETCH_HEAD.
fn ref_file_age(repo: &Path, tracking: &str, now: u64) -> Option<u64> {
    let (_, common) = spira_config::git_refs::git_dirs(repo)?;
    let at = std::fs::metadata(common.join(tracking))
        .ok()?
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    Some(now.saturating_sub(at))
}

/// Seconds since the remote-tracking ref last moved, from its reflog.
fn tip_age(git: &Path, repo: &Path, tracking: &str, now: u64) -> Option<u64> {
    let last = git_with(
        git,
        repo,
        &["log", "-g", "-1", "--date=unix", "--format=%gd", tracking],
        GIT_DEADLINE,
    )
    .ok()?;
    let at: u64 = last
        .trim()
        .rsplit_once('{')
        .and_then(|(_, t)| t.strip_suffix('}'))
        .and_then(|t| t.parse().ok())?;
    Some(now.saturating_sub(at))
}

pub fn rev(git: &Path, repo: &Path, name: &str) -> Result<String, String> {
    if let Some(sha) = spira_config::git_refs::sha_of(repo, name) {
        return Ok(sha);
    }
    git_with(
        git,
        repo,
        &["rev-parse", "-q", "--verify", name],
        GIT_DEADLINE,
    )
    .ok()
    .filter(|s| !s.is_empty())
    .ok_or_else(|| format!("cannot resolve {name}"))
}

/// The unpublished count and when the landing ref first moved onto it: one `rev-list` of the range
/// and one reflog read, bounded by the range and the reflog, never by history.
fn range_facts(
    git: &Path,
    repo: &Path,
    base: &str,
    forge_tip: &str,
    landing_tip: &str,
) -> Result<(u64, Option<u64>), String> {
    let range = git_with(
        git,
        repo,
        &["rev-list", &format!("{forge_tip}..{landing_tip}")],
        GIT_DEADLINE,
    )
    .map_err(|e| format!("cannot list the unpublished range: {e}"))?;
    let count = range.split_whitespace().count() as u64;
    if count == 0 {
        return Ok((0, None));
    }
    let reflog = git_with(
        git,
        repo,
        &["log", "-g", "--date=unix", "--format=%H %gd", base],
        GIT_DEADLINE,
    )
    .map_err(|e| format!("the landing ref has no readable reflog: {e}"))?;
    Ok((count, Some(arrival_in(&range, &reflog)?)))
}

/// The oldest reflog update (`<tip> <ref>@{<unix>}` per line, newest first) whose tip is a commit of the range.
fn arrival_in(range: &str, reflog: &str) -> Result<u64, String> {
    let range: std::collections::HashSet<&str> = range.split_whitespace().collect();
    reflog
        .lines()
        .rev()
        .filter_map(|l| {
            let (tip, gd) = l.split_once(' ')?;
            let secs = gd.rsplit_once('{')?.1.strip_suffix('}')?.parse().ok()?;
            range.contains(tip).then_some(secs)
        })
        .next()
        .ok_or_else(|| "no reflog entry of the landing ref lands on the unpublished range".into())
}

#[cfg(test)]
#[path = "unpublished_tests.rs"]
mod tests;
