//! `steward surfaces`: the Surfaces entries a landed change made untrue, corrected with no ask. The
//! brief is committed and landed by lint on an item filed to carry it, as `depart`'s entry is, and
//! it changes nothing but the entries that name a path no longer in the tree.

use std::fmt;

use spira_store::lc_state;

use crate::departure::{is_dead, Ports};
use crate::rule::{self, Failure as RuleFailure};
use crate::{brief, BRANCH_PREFIX, BRIEF_PATH};

#[derive(Debug, Clone)]
pub struct Request<'a> {
    pub repo: &'a str,
    /// The landing ref's head the correction was judged at.
    pub head: &'a str,
    /// The landed items that made the entries untrue.
    pub items: &'a [String],
    /// The whole brief as corrected.
    pub brief: &'a str,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Committed on the carrier's branch and handed to the queue.
    Submitted { item: String, branch: String },
    /// The carrier is already on its way.
    Already { item: String },
}

impl Outcome {
    pub fn item(&self) -> &str {
        match self {
            Outcome::Submitted { item, .. } | Outcome::Already { item } => item,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    NoBrief(String),
    NothingUntrue,
    MoreThanACorrection(Vec<String>),
    BriefFails(Vec<String>),
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refused::NoBrief(repo) => write!(f, "refused: {repo} holds no product brief at its landing ref. Exit: there is nothing to correct"),
            Refused::NothingUntrue => write!(f, "refused: every path Surfaces names is in the tree at the landing ref. Exit: there is nothing to correct; another change to the brief is the operator's ruling, noted on the pass with `work note`"),
            Refused::MoreThanACorrection(why) => write!(f, "refused: the brief is more than a correction:\n{}\nExit: change only the Surfaces entries that name an untrue path; note any other change on the pass with `work note`", why.join("\n")),
            Refused::BriefFails(faults) => write!(f, "refused: the corrected brief fails `steward brief-check`:\n{}\nExit: mend the Surfaces entries; a fault elsewhere is the operator's ruling, noted with the amendment on the pass with `work note`", faults.join("\n")),
        }
    }
}

pub enum Failure {
    Refused(Refused),
    CannotTell(String),
    Commit(RuleFailure),
}

impl Failure {
    pub fn exit(&self) -> i32 {
        match self {
            Failure::Refused(_) => rule::REFUSED,
            Failure::CannotTell(_) => rule::CANNOT_TELL,
            Failure::Commit(f) => f.exit(),
        }
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Failure::Refused(r) => r.fmt(f),
            Failure::CannotTell(e) => write!(f, "cannot tell: {e}"),
            Failure::Commit(RuleFailure::NotLanded { why, .. }) => write!(
                f,
                "cannot tell: {why}\nThe correction's commit was withdrawn and its item is held. Exit: clear what the queue reports and run the same command again"
            ),
            Failure::Commit(e) => e.fmt(f),
        }
    }
}

impl From<Refused> for Failure {
    fn from(r: Refused) -> Failure {
        Failure::Refused(r)
    }
}

/// The commit message: the landed items, and each entry as it was and as it reads now.
pub fn message(r: &Request, before: &str) -> String {
    let (removed, added) = brief::surfaces_changed(before, r.brief);
    let landed = r.items.join(", ");
    let lines = |tag: &str, of: Vec<String>| -> String {
        of.iter().map(|e| format!("{tag}: {e}\n")).collect()
    };
    format!(
        "steward: correct Surfaces after {landed} landed\n\nAuthority: a Surfaces entry records what the code serves, and the landed change decided it\nLanded: {landed}\nRead at: {}\n{}{}",
        r.head,
        lines("Was", removed),
        lines("Now", added),
    )
}

pub fn run(p: &dyn Ports, r: &Request) -> Result<Outcome, Failure> {
    let tell = Failure::CannotTell;
    let before = p
        .landing_brief()
        .map_err(tell)?
        .ok_or_else(|| Refused::NoBrief(r.repo.into()))?;
    let exists = |path: &str| path == BRIEF_PATH || p.exists_at_landing_ref(path);
    let untrue = brief::untrue_surfaces(&before, &exists);
    if untrue.is_empty() {
        return Err(Refused::NothingUntrue.into());
    }
    let beyond = brief::beyond_correction(&before, r.brief, &untrue);
    if !beyond.is_empty() {
        return Err(Refused::MoreThanACorrection(beyond).into());
    }
    let faults = brief::check(r.brief, &exists);
    if !faults.is_empty() {
        return Err(Refused::BriefFails(faults.iter().map(|f| f.to_string()).collect()).into());
    }

    // Titled by the paths, not the head, so a failed landing is tried again on the same item.
    let title = format!("Surfaces correction of {}: {}", r.repo, untrue.join(", "));
    let body = format!("## Build\nNothing by hand: `steward surfaces` commits the corrected Surfaces entries to {BRIEF_PATH} on this item's branch and submits it.\n");
    let file = |title: &str| p.file_entry_item(r.repo, title, &body, 2).map_err(tell);
    let mut carrier = file(&title)?;
    let ended = |id: &str| -> Result<bool, Failure> {
        Ok(p.item(id)
            .map_err(tell)?
            .is_some_and(|i| i.state == "LANDED" || is_dead(&i.state)))
    };
    if ended(&carrier)? {
        let at: String = r.head.chars().take(12).collect();
        carrier = file(&format!("{title} (at {at})"))?;
    }
    let row = p.item(&carrier).map_err(tell)?;
    if row
        .as_ref()
        .is_some_and(|i| lc_state::past_builder(&i.state))
    {
        return Ok(Outcome::Already { item: carrier });
    }
    if row.is_some_and(|i| i.holds.iter().any(|h| h == "manual")) {
        p.release(&carrier).map_err(tell)?;
    }
    p.withdraw(&carrier).map_err(tell)?;
    match rule::commit(p, r.repo, &carrier, r.brief, &message(r, &before)) {
        Ok(branch) => Ok(Outcome::Submitted {
            item: carrier,
            branch,
        }),
        Err(e) => {
            // A queue that took the branch and then failed has moved the item: leave it.
            let untaken = p
                .item(&carrier)
                .map_err(tell)?
                .is_some_and(|i| lc_state::is_claimable(&i.state));
            if untaken {
                p.withdraw(&carrier).map_err(tell)?;
                let why = format!("the Surfaces correction on {BRANCH_PREFIX}{carrier} is not committed; `steward surfaces` releases this");
                p.hold(&carrier, &why).map_err(tell)?;
            }
            Err(Failure::Commit(e))
        }
    }
}
