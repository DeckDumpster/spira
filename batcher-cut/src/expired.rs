//! What a mender that ran out of time left on a member's branch. The deadline cuts its verdict,
//! not its commit: the round's next pass judges the commit.

use std::collections::BTreeMap;
use std::path::Path;

use batcher::core::Member;
use lifecycle::mending::{escalations, FileChange, MendFacts};

use crate::endpass::Row;
use crate::gitport;

const FENCE_LIST: &str = "spira/mend-fences";

/// One member branch to take, and the expired row it is taken for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Move {
    pub bead: String,
    pub from: String,
    pub to: String,
    pub suite: String,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Found {
    pub moves: Vec<Move>,
    /// Branches that moved and are not taken, each with why.
    pub left: Vec<String>,
}

fn git(repo: &Path, args: &[&str]) -> Result<String, String> {
    let out = gitport::output(
        spira_config::bounded::bounded("git")
            .arg("-C")
            .arg(repo)
            .args(args),
    )
    .map_err(|e| format!("git {}: {e}", args.join(" ")))?;
    if !out.status.success() {
        return Err(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn changes(repo: &Path, from: &str, to: &str) -> Result<Vec<FileChange>, String> {
    Ok(git(repo, &["diff", "--numstat", "--no-renames", from, to])?
        .lines()
        .filter_map(|l| {
            let mut f = l.splitn(3, '\t');
            let (added, deleted, path) = (f.next()?, f.next()?, f.next()?);
            Some(FileChange {
                path: path.to_string(),
                added: added.parse().unwrap_or(0),
                deleted: deleted.parse().unwrap_or(0),
            })
        })
        .collect())
}

/// The members whose branch holds a commit made since one of the expired `rows` was picked up,
/// built on the tip the round holds (`recorded`, else the member's own). A commit that would
/// have needed an ask from an on-time mender is left: running out of time attaches none.
pub fn moved_branches(
    repo: &Path,
    base: &str,
    rows: &[Row],
    members: &[Member],
    recorded: &BTreeMap<String, String>,
) -> Result<Found, String> {
    let mut member_files = Vec::new();
    for m in members {
        let range = format!("{base}...{}", m.tip);
        let names = git(repo, &["diff", "--name-only", "--no-renames", &range])?;
        member_files.extend(names.lines().map(String::from));
    }
    let fences: Vec<String> = git(repo, &["show", &format!("{base}:{FENCE_LIST}")])?
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(String::from)
        .collect();
    let mut found = Found::default();
    for m in members {
        let from = recorded.get(&m.id).unwrap_or(&m.tip);
        let branch = format!("refs/heads/spira/{}^{{commit}}", m.id);
        let Ok(to) = git(repo, &["rev-parse", "--verify", &branch]) else {
            continue;
        };
        if to == *from {
            continue;
        }
        if git(repo, &["merge-base", "--is-ancestor", from, &to]).is_err() {
            found.left.push(format!(
                "{} at {to} is not built on {from}, the tip the round holds",
                m.id
            ));
            continue;
        }
        let made = git(repo, &["log", "-1", "--format=%ct", &to])?
            .parse::<i64>()
            .map_err(|e| format!("commit time of {to}: {e}"))?;
        let Some(row) = rows
            .iter()
            .find(|r| r.picked_at.is_some_and(|picked| made >= picked))
        else {
            found.left.push(format!(
                "{} at {to} was committed before the expired row was picked up",
                m.id
            ));
            continue;
        };
        let facts = MendFacts {
            changes: changes(repo, from, &to)?,
            member_files: member_files.clone(),
            required_checks: vec![],
            checked: vec![],
            ask: None,
            hand: None,
        };
        let needs_ask = escalations(&facts, &fences);
        if !needs_ask.is_empty() {
            found.left.push(format!(
                "{} at {to} needs an ask: {}",
                m.id,
                needs_ask.join("; ")
            ));
            continue;
        }
        found.moves.push(Move {
            bead: m.id.clone(),
            from: from.clone(),
            to,
            suite: row.suite.clone(),
        });
    }
    Ok(found)
}
