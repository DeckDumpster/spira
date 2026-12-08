//! The cut's own resolution of a member that does not merge onto the round: the shared
//! `rebase_stale::merge_into` resolver, run in a scratch worktree beside the cut's. The
//! resolution commit is remembered per (member, certified tip) so every rebuild of the round
//! tree merges it where the certified tip would conflict; no branch moves here.

use std::fs;
use std::path::{Path, PathBuf};

use batcher::core::Member;
use rebase_stale::git::Git;
use rebase_stale::merge_into::{self, Outcome};
use rebase_stale::resolve::Rules;

use crate::io::{self, Env, Repo};

fn remembered_file(env: &Env, id: &str, tip: &str) -> PathBuf {
    env.run.join("resolutions").join(format!("{id}-{tip}"))
}

pub fn remember(env: &Env, id: &str, tip: &str, resolved: &str, onto_label: &str) {
    let path = remembered_file(env, id, tip);
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let _ = fs::write(path, format!("{resolved}\n{onto_label}\n"));
}

pub fn remembered(env: &Env, repo: &Repo, id: &str, tip: &str) -> Option<String> {
    remembered_in(env, &repo.path, id, tip)
}

/// [`remembered`] for a caller that has the round worktree but not the repo.
pub fn remembered_in(env: &Env, wt: &std::path::Path, id: &str, tip: &str) -> Option<String> {
    let sha = fs::read_to_string(remembered_file(env, id, tip))
        .ok()?
        .lines()
        .next()?
        .trim()
        .to_string();
    Git::new(wt, &env.git_name, &env.git_email).rev(&sha)
}

/// The resolution `id` entered the round at (certified tip `tip`) and the paths where it differs from both parents.
pub fn entered_at(
    env: &Env,
    wt: &std::path::Path,
    id: &str,
    tip: &str,
) -> Option<batcher::pathattr::ResolutionPaths> {
    let sha = remembered_in(env, wt, id, tip)?;
    let label = fs::read_to_string(remembered_file(env, id, tip))
        .ok()?
        .lines()
        .nth(1)
        .unwrap_or_default()
        .trim()
        .to_string();
    let git = Git::new(wt, &env.git_name, &env.git_email);
    let listed = git.out(batcher::evidence::resolution_paths_args(&sha))?;
    Some(batcher::pathattr::ResolutionPaths {
        sha,
        onto_label: label,
        paths: listed.lines().map(str::to_string).collect(),
    })
}

pub enum Attempt {
    Resolved(merge_into::Resolved),
    Unresolved(Vec<rebase_stale::resolve::ConflictFile>),
}

/// What `m` conflicts with: the base itself, else the earliest earlier member it clashes with.
/// None when neither names a conflict (it clashes only with the round's accumulation).
pub fn onto_of(
    env: &Env,
    repo: &Repo,
    wt: &std::path::Path,
    base_sha: &str,
    m: &Member,
    winners: &[(String, String)],
) -> Option<(String, String)> {
    if io::base_conflict(repo, base_sha, &m.tip).is_some() {
        return Some((base_sha.to_string(), repo.base.clone()));
    }
    let files = io::conflict_files(wt, "HEAD", &m.tip)?;
    let (lost_to, _) = io::sibling_conflict(repo, base_sha, &files, winners)?;
    let tip = winners
        .iter()
        .find(|(id, _)| *id == lost_to)
        .map(|(id, tip)| remembered(env, repo, id, tip).unwrap_or_else(|| tip.clone()))?;
    Some((tip, lost_to))
}

pub fn attempt(
    env: &Env,
    repo: &Repo,
    m: &Member,
    onto: &str,
    onto_label: &str,
    round: &str,
) -> Attempt {
    let git = Git::new(&repo.path, &env.git_name, &env.git_email);
    let scratch = env
        .run
        .join("worktree")
        .join(format!(".batcher-resolve-{}", repo.name));
    let job = merge_into::Job {
        id: &m.id,
        certified_tip: &m.tip,
        onto,
        onto_label,
        batch: round,
        scratch: &scratch,
    };
    match merge_into::resolve_into(
        &git,
        &job,
        &Rules::standard(Some(env.run.join("batcher-resolve.target"))),
    ) {
        Outcome::Resolved(r) => {
            remember(env, &m.id, &m.tip, &r.tip, onto_label);
            Attempt::Resolved(r)
        }
        Outcome::Unresolved(files) => Attempt::Unresolved(files),
    }
}

/// Merges every member into `wt` in order. One that conflicts is resolved against what it
/// conflicts with (the base, else the earlier member it clashes with) and merged at its
/// resolution; one the rules leave unresolved is Pending: it stays in the round for a mender.
/// The second map holds the suites a base-conflicting member lost.
pub fn merge_members(
    env_: &Env,
    repo: &Repo,
    wt: &std::path::Path,
    sorted: &[Member],
    base_sha: &str,
    round: &str,
) -> (
    std::collections::BTreeMap<String, batcher::core::MergeResult>,
    std::collections::BTreeMap<String, Vec<String>>,
) {
    let mut merges: std::collections::BTreeMap<String, batcher::core::MergeResult> =
        std::collections::BTreeMap::new();
    let mut deleted = std::collections::BTreeMap::new();
    let mut winners: Vec<(String, String)> = Vec::new();
    for m in sorted {
        let mut merged = io::merge_member(env_, wt, &m.id, &m.tip);
        if merged == batcher::core::MergeResult::Conflict {
            if io::base_conflict(repo, base_sha, &m.tip).is_some() {
                deleted.insert(m.id.clone(), io::deleted_suites(repo, &m.tip, base_sha));
            }
            if let Some((onto, label)) = onto_of(env_, repo, wt, base_sha, m, &winners) {
                match attempt(env_, repo, m, &onto, &label, round) {
                    Attempt::Resolved(r) => {
                        if repo.land != io::Land::Local {
                            for f in &r.files {
                                let _ = io::bead_note(
                                    env_,
                                    &m.id,
                                    &merge_into::proof_note(&m.id, &label, f),
                                );
                            }
                        }
                        merged = io::merge_member(env_, wt, &m.id, &m.tip);
                    }
                    Attempt::Unresolved(_) => merged = batcher::core::MergeResult::Pending,
                }
            }
        }
        if merged == batcher::core::MergeResult::Ok {
            winners.push((m.id.clone(), m.tip.clone()));
        }
        merges.insert(m.id.clone(), merged);
    }
    (merges, deleted)
}

/// The proof notes for a mender's merge `tip` on `member`: the other side's label is read from the
/// merge subject the mender is held to.
pub fn mender_proof_notes(
    env: &Env,
    wt: &Path,
    id: &str,
    member_tip: &str,
    tip: &str,
) -> Vec<String> {
    let git = Git::new(wt, &env.git_name, &env.git_email);
    let label = git
        .out(["log", "-1", "--format=%s", tip])
        .and_then(|s| onto_label_of(&s, id))
        .unwrap_or_else(|| "the other side".into());
    merge_into::resolution_notes(&git, id, member_tip, tip, &label)
}

pub fn onto_label_of(subject: &str, id: &str) -> Option<String> {
    let rest = subject.strip_prefix(&format!("spira: {id}: resolve conflict with "))?;
    rest.rsplit_once(" for round ")
        .map(|(label, _)| label.to_string())
}

#[cfg(test)]
mod label_tests {
    use super::*;

    #[test_id(ti33tv5)]
    #[test]
    fn the_other_sides_label_is_read_from_the_mender_merge_subject() {
        assert_eq!(
            onto_label_of(
                "spira: sp-1: resolve conflict with sp-2 for round b-9",
                "sp-1"
            )
            .as_deref(),
            Some("sp-2")
        );
        assert_eq!(onto_label_of("something else", "sp-1"), None);
    }
}
