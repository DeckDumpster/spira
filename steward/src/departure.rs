//! `steward depart <item>`: a departure the steward noted on an item drafted from a trusted GitHub
//! issue is entered under the brief's Known departures, on the issue's authority. It is committed
//! and landed as a ruling is, on an item filed for it, and nothing waits on that landing.

use std::fmt;

use bead::steward::{citations, recorded, Cite};
use spira_config::change_pass::Facts;
use spira_config::fact_kind::{FactKind, STEWARD_DEPARTURE, STEWARD_DEPARTURE_ENTRY};
use spira_config::upkeep;
use spira_store::lc_state;

use crate::rule::{self, Failure as RuleFailure};
use crate::{brief, BRANCH_PREFIX, BRIEF_PATH};

/// The word of a `steward-departure-entry` cause: the item filed to carry the entry.
pub const FILED: &str = "filed";
/// The word of a `steward-departure-entry` cause: its commit reached the landing path.
pub const HANDED: &str = "handed";

/// What the content store holds of a bead the entry is judged from.
#[derive(Debug, Clone, Default)]
pub struct Content {
    pub title: String,
    pub description: String,
    pub external_ref: String,
    pub metadata: serde_json::Map<String, serde_json::Value>,
    pub priority: u8,
}

pub trait Ports: rule::Ports {
    fn bead(&self, id: &str) -> Result<Content, String>;
    /// `item`'s `steward-departure` and `steward-departure-entry` facts, oldest first.
    fn departure_facts(&self, item: &str) -> Result<Facts, String>;
    fn landing_brief(&self) -> Result<Option<String>, String>;
    fn record(&self, item: &str, kind: FactKind, cause: &str) -> Result<(), String>;
    fn file_entry_item(
        &self,
        repo: &str,
        title: &str,
        body: &str,
        priority: u8,
    ) -> Result<String, String>;
    /// Removes `item`'s branch when every commit it has off the landing ref is one the steward
    /// made to the brief alone, so an earlier attempt leaves nothing behind.
    fn withdraw(&self, item: &str) -> Result<(), String>;
    /// Holds the carrier so no builder claims it while its entry is not on its way.
    fn hold(&self, item: &str, why: &str) -> Result<(), String>;
    fn release(&self, item: &str) -> Result<(), String>;
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Committed on this branch and handed to the queue.
    Entered(String),
    /// Nothing to do: the brief names it, or its commit is already on its way.
    Already(String),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    NoDeparture(String),
    NoBrief(String),
    /// The item's request is no GitHub issue the intake trusted.
    NoAuthority(String),
    NoLine(String),
    NoSection,
    BriefFails(Vec<String>),
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refused::NoDeparture(item) => write!(f, "refused: {item} carries no steward departure, so there is nothing to enter. Exit: name an item the steward recorded `departs` on"),
            Refused::NoBrief(repo) => write!(f, "refused: {repo} holds no product brief at its landing ref. Exit: there is nothing to enter the departure in"),
            Refused::NoAuthority(item) => write!(f, "refused: {item} was not drafted from a GitHub issue the operator filed, so nothing but their answer changes the brief. Exit: ask them to amend it and run `steward rule <repo> --ask <ask-id> --item <item-id> --brief-file <path>`"),
            Refused::NoLine(item) => write!(f, "refused: the departure recorded on {item} cites no brief line. Exit: the steward records it again with brief: \"<line>\""),
            Refused::NoSection => write!(f, "refused: the brief has no Known departures section. Exit: restore the section by `steward rule`, then `steward depart` runs again"),
            Refused::BriefFails(faults) => write!(f, "refused: the brief with this departure fails `steward brief-check`:\n{}\nExit: mend each fault by `steward rule`, then `steward depart` runs again", faults.join("\n")),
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
                "cannot tell: {why}\nThe entry's commit was withdrawn. Exit: clear what the queue reports; `steward depart` runs again when the landing ref or the item moves"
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

/// The last `word <id>` of `item`'s entry facts.
fn last<'a>(facts: &'a Facts, word: &str) -> Option<&'a str> {
    facts
        .iter()
        .rev()
        .filter(|(k, _)| k == STEWARD_DEPARTURE_ENTRY.as_str())
        .find_map(|(_, cause)| cause.strip_prefix(word)?.strip_prefix(' '))
}

/// Ended with nothing landed: it can carry nothing more.
pub fn is_dead(state: &str) -> bool {
    lc_state::is_terminal(state) && state != "LANDED"
}

/// The issue `item` was drafted from, when the intake trusted it.
fn issue_of(p: &dyn Ports, item: &Content) -> Result<Option<String>, String> {
    let Some(request) = item
        .metadata
        .get(drafts::DRAFTED_BY_KEY)
        .and_then(|v| v.as_str())
    else {
        return Ok(None);
    };
    let request = p.bead(request)?;
    let origin = match bead::steward::redraft_of(&request.description) {
        Some(id) => {
            let o = p.bead(id)?;
            Some((o.description, o.external_ref))
        }
        None => None,
    };
    if !drafts::issue::sourced(&request.description, &request.external_ref, origin.as_ref()) {
        return Ok(None);
    }
    Ok([Some(request.external_ref), origin.map(|(_, r)| r)]
        .into_iter()
        .flatten()
        .find(|r| drafts::issue::trusted_ref(r)))
}

pub fn run(p: &dyn Ports, repo: &str, item: &str) -> Result<Outcome, Failure> {
    let tell = Failure::CannotTell;
    let facts = p.departure_facts(item).map_err(tell)?;
    if !facts.iter().any(|(k, _)| k == STEWARD_DEPARTURE.as_str()) {
        return Err(Refused::NoDeparture(item.into()).into());
    }
    let text = p
        .landing_brief()
        .map_err(tell)?
        .ok_or_else(|| Refused::NoBrief(repo.into()))?;
    if brief::departures(&text)
        .iter()
        .any(|d| upkeep::introduces(&d.entry, item))
    {
        return Ok(Outcome::Already(format!(
            "the brief names {item}'s departure"
        )));
    }
    let mut carrier = last(&facts, FILED).map(str::to_string);
    if let Some(filed) = carrier.clone() {
        match p.item(&filed).map_err(tell)?.map(|r| r.state) {
            None => carrier = None,
            Some(state) if is_dead(&state) => carrier = None,
            // Its commit is past the builders: on its way, whether or not that was recorded.
            Some(state) if lc_state::past_builder(&state) => {
                if last(&facts, HANDED) != Some(filed.as_str()) {
                    p.record(item, STEWARD_DEPARTURE_ENTRY, &format!("{HANDED} {filed}"))
                        .map_err(tell)?;
                }
                return Ok(Outcome::Already(format!(
                    "{item}'s departure is on its way on {BRANCH_PREFIX}{filed}"
                )));
            }
            Some(_) => {}
        }
    }

    let departed = p.bead(item).map_err(tell)?;
    let issue = issue_of(p, &departed)
        .map_err(tell)?
        .ok_or_else(|| Refused::NoAuthority(item.into()))?;
    let verdict = recorded(&departed.metadata, &departed.title)
        .ok_or_else(|| Refused::NoLine(item.into()))?;
    let line = citations(&verdict.text)
        .into_iter()
        .find_map(|c| match c {
            Cite::Brief(line) => Some(line.trim().trim_start_matches("- ").to_string()),
            _ => None,
        })
        .ok_or_else(|| Refused::NoLine(item.into()))?;

    let entry = upkeep::departure_entry(item, &issue, &line);
    let next = brief::with_entry(&text, "Known departures", &entry).ok_or(Refused::NoSection)?;
    let faults = brief::check(&next, &|path| {
        path == BRIEF_PATH || p.exists_at_landing_ref(path)
    });
    if !faults.is_empty() {
        return Err(Refused::BriefFails(faults.iter().map(|f| f.to_string()).collect()).into());
    }

    let carrier = match carrier {
        Some(carrier) => carrier,
        None => {
            let body = format!("## Build\nNothing by hand: `steward depart {item}` commits the Known departures entry for {item} ({issue}) to {BRIEF_PATH} on this item's branch and submits it.\n");
            let title = format!("Known departure of {item}");
            let carrier = p
                .file_entry_item(repo, &title, &body, departed.priority)
                .map_err(tell)?;
            p.record(item, STEWARD_DEPARTURE_ENTRY, &format!("{FILED} {carrier}"))
                .map_err(tell)?;
            carrier
        }
    };
    if p.item(&carrier)
        .map_err(tell)?
        .is_some_and(|r| r.holds.iter().any(|h| h == "manual"))
    {
        p.release(&carrier).map_err(tell)?;
    }
    let message = format!(
        "steward: enter the departure of {item} under Known departures\n\nAuthority: {issue}, the operator's own issue\nDeparture:\n{}\n",
        verdict.text.trim()
    );
    p.withdraw(&carrier).map_err(tell)?;
    let branch = match rule::commit(p, repo, &carrier, &next, &message) {
        Ok(branch) => branch,
        Err(e) => {
            // A queue that took the branch and then failed has moved the item: leave it.
            let untaken = p
                .item(&carrier)
                .map_err(tell)?
                .is_some_and(|r| lc_state::is_claimable(&r.state));
            if untaken {
                p.withdraw(&carrier).map_err(tell)?;
                let why = format!("the departure entry of {item} is not committed; `steward depart {item}` releases this");
                p.hold(&carrier, &why).map_err(tell)?;
            }
            return Err(Failure::Commit(e));
        }
    };
    p.record(
        item,
        STEWARD_DEPARTURE_ENTRY,
        &format!("{HANDED} {carrier}"),
    )
    .map_err(tell)?;
    Ok(Outcome::Entered(branch))
}
