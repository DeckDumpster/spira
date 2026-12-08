//! What a mender that ran out of time left on a member's branch. The deadline cuts its verdict,
//! not its commit: the round's next pass judges the commit.

use std::collections::BTreeMap;
use std::path::Path;

use batcher::core::Member;
use batcher::drive::Carried;
use lifecycle::mending::{escalations, fence_list, numstat_changes, MendFacts, FENCE_LIST};

use crate::endpass::{self, Row};
use crate::gitport;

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

/// Why a mend of `from..to` would be reported to the Concierge.
fn reportable(
    repo: &Path,
    base: &str,
    members: &[Member],
    from: &str,
    to: &str,
) -> Result<Vec<String>, String> {
    let mut member_files = Vec::new();
    for m in members {
        let range = format!("{base}...{}", m.tip);
        let names = git(repo, &["diff", "--name-only", "--no-renames", &range])?;
        member_files.extend(names.lines().map(String::from));
    }
    let fences = fence_list(&git(repo, &["show", &format!("{base}:{FENCE_LIST}")])?);
    let facts = MendFacts {
        changes: numstat_changes(&git(
            repo,
            &["diff", "--numstat", "--no-renames", from, to],
        )?),
        member_files,
        required_checks: vec![],
        checked: vec![],
        hand: None,
    };
    Ok(escalations(&facts, &fences))
}

/// The members whose branch has moved past their round tip by a commit made since one of the
/// expired `rows` was picked up. A move already `recorded` was assessed when it was recorded.
/// Any other must be built on the recorded tip and have nothing to report: a carry records no
/// report.
pub fn moved_branches(
    repo: &Path,
    base: &str,
    rows: &[Row],
    members: &[Member],
    recorded: &BTreeMap<String, String>,
) -> Result<Found, String> {
    let mut found = Found::default();
    for m in members {
        let branch = format!("refs/heads/spira/{}^{{commit}}", m.id);
        let Ok(to) = git(repo, &["rev-parse", "--verify", &branch]) else {
            continue;
        };
        if to == m.tip {
            continue;
        }
        let from = recorded.get(&m.id).unwrap_or(&m.tip);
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
        if *from != to {
            let why = reportable(repo, base, members, from, &to)?;
            if !why.is_empty() {
                found.left.push(format!(
                    "{} at {to} would need reporting: {}",
                    m.id,
                    why.join("; ")
                ));
                continue;
            }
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

/// The round whose expired rows are being read.
pub struct Round<'a> {
    pub name: &'a str,
    pub repo: &'a Path,
    pub base: &'a str,
    pub batch: &'a str,
    pub pass: u32,
}

/// Records each moved branch of `round`'s expired `reds` through `lc`, one `spira-lc` call per
/// argv. A move the store refuses is not taken.
pub fn carry(
    lc: &mut dyn FnMut(&[&str]) -> Result<String, String>,
    round: &Round,
    reds: &[&str],
    members: &[Member],
) -> Result<Carried, String> {
    let Round {
        name, batch, pass, ..
    } = *round;
    let rows: Vec<Row> = endpass::parse_rows(&lc(&["mending", "list", "--batch", batch])?)?
        .into_iter()
        .filter(|r| r.pass == pass && r.expired && reds.contains(&r.suite.as_str()))
        .collect();
    if rows.is_empty() {
        return Ok(Carried::default());
    }
    let ids: Vec<String> = members.iter().map(|m| m.id.clone()).collect();
    let tips = lc(&[
        "mending",
        "tips",
        "--batch",
        batch,
        "--beads",
        &ids.join(","),
    ])?;
    let recorded = endpass::mended_tips(&tips, &ids, members)?;
    let found = moved_branches(round.repo, round.base, &rows, members, &recorded)?;
    for why in &found.left {
        println!("batcher {name}: expired mend not taken: {why}");
    }
    let pass = pass.to_string();
    let mut taken = BTreeMap::new();
    for m in found.moves {
        let moved = format!("{}:{}:{}", m.bead, m.from, m.to);
        let carried = lc(&[
            "mending",
            "carry",
            batch,
            "--pass",
            &pass,
            "--suite",
            &m.suite,
            "--members",
            &moved,
            "--actor",
            "batcher",
        ]);
        match carried {
            Ok(_) => {
                println!(
                    "batcher {name}: {} is taken at {} from an expired mend of {batch} pass {pass} {}",
                    m.bead, m.to, m.suite
                );
                taken.insert(m.bead, m.to);
            }
            Err(why) => println!(
                "batcher {name}: expired mend not taken: {} at {}: {why}",
                m.bead, m.to
            ),
        }
    }
    Ok(Carried {
        reds: rows.into_iter().map(|r| r.suite).collect(),
        tips: taken,
    })
}
