//! The landing pass's side of the steward's change pass (`spira_config::change_pass`).

use std::path::Path;

use spira_config::change_pass::{self, Passed};

use crate::lifecycle::Lc;
use crate::ports::{Beads, Git};

/// The branch tip being asked about.
pub struct Ask<'a> {
    pub repo: &'a Path,
    pub base: &'a str,
    pub id: &'a str,
    pub tip: &'a str,
    pub express: bool,
    /// Where the item's external reference is read, when a tip is held.
    pub beads: &'a dyn Beads,
}

fn forked(git: &dyn Git, repo: &Path, base: &str, tip: &str) -> String {
    git.merge_base(repo, base, tip)
        .unwrap_or_else(|| base.to_string())
}

/// [`change_pass::selects`] of `tip` since it forked from `base`.
pub fn selected(git: &dyn Git, repo: &Path, base: &str, tip: &str) -> bool {
    change_pass::selects(
        git.brief_at(repo, tip),
        || git.changed_paths(repo, &forked(git, repo, base, tip), tip),
        &change_pass::covered(repo),
    )
}

/// `Ok` when the tip may land; `Err` is why it may not.
pub fn admit(git: &dyn Git, lc: &dyn Lc, ask: &Ask, log: &dyn Fn(&str)) -> Result<Passed, String> {
    let Ask {
        repo,
        base,
        id,
        tip,
        express,
        beads,
    } = *ask;
    let from = forked(git, repo, base, tip);
    let admission = change_pass::admit(
        tip,
        git.brief_at(repo, tip),
        || {
            git.changed_paths(repo, &from, tip)
                .ok_or_else(|| "git diff".to_string())
        },
        || lc.steward_facts(id),
        &change_pass::covered(repo),
    )
    .map_err(|e| {
        format!("{id}: cannot tell whether {tip} owes the steward a verdict: {e} — not landed")
    })?;
    let (passed, record) = change_pass::settle(
        id,
        tip,
        &from,
        admission,
        || express.then_some("express"),
        || {
            let rows = beads.show(&[id.to_string()])?;
            Ok(rows
                .into_iter()
                .find(|r| r.id == id)
                .and_then(|r| r.external_ref))
        },
    );
    if let Some((kind, cause)) = record {
        if let Err(e) = lc.fact(id, kind, &cause) {
            log(&format!("{id}: {kind} was not recorded: {e}"));
        }
    }
    passed
}

/// A pass reads the row's tip, so a held tip the row does not hold is moved onto it.
pub fn follow(lc: &dyn Lc, id: &str, tip: &str, log: &dyn Fn(&str)) {
    let moved = lc.waiting().and_then(|rows| {
        if rows.iter().any(|w| w.id == id && w.tip != tip) {
            lc.resubmit_submitted(id, tip)
                .or_else(|_| lc.resubmit(id, tip))?;
        }
        Ok(())
    });
    if let Err(e) = moved {
        log(&format!(
            "{id}: its row was not moved to {tip}, so no pass reads it: {e}"
        ));
    }
}
