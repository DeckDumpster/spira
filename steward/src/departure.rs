//! `steward depart <item>`: a departure the steward noted on an item is entered under the brief's
//! Known departures, on the authority of the operator's issue the item was drafted from, else of
//! the statute that the steward advises. It is committed and landed as a ruling is, on an item filed
//! for it, and nothing waits on that landing.

use std::fmt;

use bead::steward::{citations, recorded, Cite};
use spira_config::change_pass::Facts;
use spira_config::fact_kind::{FactKind, STEWARD_DEPARTURE, STEWARD_DEPARTURE_ENTRY};
use spira_config::upkeep;
use spira_store::lc_state;

use crate::rule::{self, Failure as RuleFailure};
use crate::{brief, BRANCH_PREFIX, BRIEF_PATH};

/// What authorises the entry of an item no operator issue filed.
const ADVISES: &str = "law-the-steward-advises-and-never-blocks";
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
    NoLine(String),
    NoSection,
    BriefFails(Vec<String>),
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refused::NoDeparture(item) => write!(f, "refused: {item} carries no steward departure, so there is nothing to enter. Exit: name an item the steward recorded `departs` on"),
            Refused::NoBrief(repo) => write!(f, "refused: {repo} holds no product brief at its landing ref. Exit: there is nothing to enter the departure in"),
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

/// Whether a departure was recorded after the last entry was handed to the queue.
pub fn recorded_since_handed(facts: &Facts) -> bool {
    let handed = facts
        .iter()
        .rposition(|(k, cause)| k == STEWARD_DEPARTURE_ENTRY.as_str() && cause.starts_with(HANDED));
    handed.is_some_and(|at| {
        facts[at..]
            .iter()
            .any(|(k, _)| k == STEWARD_DEPARTURE.as_str())
    })
}

/// The brief lines the departure recorded on `item` cites that no entry of `brief_text` enters for
/// it; `None` when no recorded departure can be read.
pub fn unentered(
    brief_text: &str,
    item: &str,
    title: &str,
    metadata: &serde_json::Map<String, serde_json::Value>,
) -> Option<Vec<String>> {
    let lines: Vec<String> = citations(&recorded(metadata, title)?.text)
        .into_iter()
        .filter_map(|c| match c {
            Cite::Brief(line) => Some(line.trim().trim_start_matches("- ").to_string()),
            _ => None,
        })
        .collect();
    if lines.is_empty() {
        return None;
    }
    let entries = brief::departures(brief_text);
    Some(
        lines
            .into_iter()
            .filter(|line| {
                let departs = format!("departs from \"{line}\"");
                !entries
                    .iter()
                    .any(|d| upkeep::introduces(&d.entry, item) && d.entry.contains(&departs))
            })
            .collect(),
    )
}

/// Why a carrier holds no commit on its way.
pub enum Uncarried {
    CannotTell(String),
    Commit(RuleFailure),
}

/// Commits `brief_text` on `carrier` and lands it, from the landing ref whatever an earlier try
/// left. A failure withdraws the commit and holds the carrier with `why_held`, so no builder claims
/// it until the next try releases it.
pub fn land_on_carrier(
    p: &dyn Ports,
    repo: &str,
    carrier: &str,
    brief_text: &str,
    message: &str,
    why_held: &str,
) -> Result<String, Uncarried> {
    let tell = Uncarried::CannotTell;
    if p.item(carrier)
        .map_err(tell)?
        .is_some_and(|r| r.holds.iter().any(|h| h == "manual"))
    {
        p.release(carrier).map_err(tell)?;
    }
    p.withdraw(carrier).map_err(tell)?;
    rule::commit(p, repo, carrier, brief_text, message).or_else(|e| {
        // A queue that took the branch and then failed has moved the item: leave it.
        let untaken = p
            .item(carrier)
            .map_err(tell)?
            .is_some_and(|r| lc_state::is_claimable(&r.state));
        if untaken {
            p.withdraw(carrier).map_err(tell)?;
            p.hold(carrier, why_held).map_err(tell)?;
        }
        Err(Uncarried::Commit(e))
    })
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
    let departed = p.bead(item).map_err(tell)?;
    let lines = unentered(&text, item, &departed.title, &departed.metadata)
        .ok_or_else(|| Refused::NoLine(item.into()))?;
    if lines.is_empty() {
        return Ok(Outcome::Already(format!(
            "the brief names {item}'s departure"
        )));
    }
    let mut carrier = last(&facts, FILED).map(str::to_string);
    if let Some(filed) = carrier.clone() {
        match p.item(&filed).map_err(tell)?.map(|r| r.state) {
            None => carrier = None,
            Some(state) if is_dead(&state) => carrier = None,
            // The landed carrier holds an earlier departure; this one needs its own.
            Some(state) if state == "LANDED" && recorded_since_handed(&facts) => carrier = None,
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

    let issue = issue_of(p, &departed).map_err(tell)?;
    let verdict = recorded(&departed.metadata, &departed.title)
        .ok_or_else(|| Refused::NoLine(item.into()))?;

    let next = lines.iter().try_fold(text.clone(), |text, line| {
        let entry = upkeep::departure_entry(item, issue.as_deref(), line);
        brief::with_entry(&text, "Known departures", &entry).ok_or(Refused::NoSection)
    })?;
    let faults = brief::check(&next, &|path| {
        path == BRIEF_PATH || p.exists_at_landing_ref(path)
    });
    if !faults.is_empty() {
        return Err(Refused::BriefFails(faults.iter().map(|f| f.to_string()).collect()).into());
    }

    let carrier = match carrier {
        Some(carrier) => carrier,
        None => {
            let of = issue.as_ref().map_or(String::new(), |i| format!(" ({i})"));
            let body = format!("## Build\nNothing by hand: `steward depart {item}` commits the Known departures entry for {item}{of} to {BRIEF_PATH} on this item's branch and submits it.\n");
            // Filing a title twice answers the item that already has it.
            let title = match last(&facts, FILED) {
                Some(before) => format!("Known departure of {item}, after {before}"),
                None => format!("Known departure of {item}"),
            };
            let carrier = p
                .file_entry_item(repo, &title, &body, departed.priority)
                .map_err(tell)?;
            p.record(item, STEWARD_DEPARTURE_ENTRY, &format!("{FILED} {carrier}"))
                .map_err(tell)?;
            carrier
        }
    };
    let authority = issue.map_or(ADVISES.to_string(), |i| {
        format!("{i}, the operator's own issue")
    });
    let message = format!(
        "steward: enter the departure of {item} under Known departures\n\nAuthority: {authority}\nDeparture:\n{}\n",
        verdict.text.trim()
    );
    let why = format!(
        "the departure entry of {item} is not committed; `steward depart {item}` releases this"
    );
    let branch =
        land_on_carrier(p, repo, &carrier, &next, &message, &why).map_err(|e| match e {
            Uncarried::CannotTell(e) => Failure::CannotTell(e),
            Uncarried::Commit(e) => Failure::Commit(e),
        })?;
    p.record(
        item,
        STEWARD_DEPARTURE_ENTRY,
        &format!("{HANDED} {carrier}"),
    )
    .map_err(tell)?;
    Ok(Outcome::Entered(branch))
}
