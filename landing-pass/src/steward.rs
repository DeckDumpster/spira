//! The landing pass's side of the steward's change pass (`spira_config::change_pass`).

use std::path::Path;

use spira_config::change_pass::{self, Passed};

use crate::lifecycle::Lc;
use crate::ports::Git;

/// The branch tip being asked about.
pub struct Ask<'a> {
    pub repo: &'a Path,
    pub base: &'a str,
    pub id: &'a str,
    pub tip: &'a str,
    pub express: bool,
}

fn forked(git: &dyn Git, repo: &Path, base: &str, tip: &str) -> String {
    git.merge_base(repo, base, tip)
        .unwrap_or_else(|| base.to_string())
}

/// Whether the brief selects `tip`, judged or not. A read that fails counts as selected.
pub fn selected(git: &dyn Git, repo: &Path, base: &str, tip: &str) -> bool {
    match git.brief_at(repo, tip) {
        Ok(None) => false,
        Ok(Some(brief)) => git
            .changed_paths(repo, &forked(git, repo, base, tip), tip)
            .is_none_or(|changed| change_pass::select(&brief, &changed).is_some()),
        Err(_) => true,
    }
}

/// `Ok` when the tip may land; `Err` is why it may not.
pub fn admit(git: &dyn Git, lc: &dyn Lc, ask: &Ask, log: &dyn Fn(&str)) -> Result<Passed, String> {
    let Ask {
        repo,
        base,
        id,
        tip,
        express,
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
    )
    .map_err(|e| {
        format!("{id}: cannot tell whether {tip} owes the steward a verdict: {e} — not landed")
    })?;
    let (passed, record) =
        change_pass::settle(id, tip, &from, admission, || express.then_some("express"));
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
        log(&format!("{id}: its row was not moved to {tip}, so no pass reads it: {e}"));
    }
}
