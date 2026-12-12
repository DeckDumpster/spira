//! `steward overrule`: the operator admits what the steward returned, a draft or a submitted tip,
//! and his why becomes a ruling in the brief through [`rule::commit`].

use std::fmt;

use bead::source_check::Overruled;
use bead::steward::{digest, recorded, Call, Overrule};
use bead::{draft_key, DraftMark};
use spira_config::change_pass::{self, Facts};
use spira_config::fact_kind::{FactKind, STEWARD_OVERRULE};

use crate::rule::{self, ItemRecord};
use crate::{brief, BRANCH_PREFIX, BRIEF_PATH};

/// The `GateRed` reason the steward's return sends an item back with.
const RETURNED_RED: &str = "policy-violation";
const OWN_ACT: &str = "own-act";

/// What the content store holds of an item.
#[derive(Debug, Clone, Default)]
pub struct Content {
    pub notes: String,
    pub metadata: serde_json::Map<String, serde_json::Value>,
    pub priority: u8,
}

pub trait Ports: rule::Ports {
    fn content(&self, id: &str) -> Result<Content, String>;
    fn facts(&self, id: &str) -> Result<Facts, String>;
    fn branch_tip(&self, item: &str) -> Result<Option<String>, String>;
    fn landing_brief(&self) -> Result<Option<String>, String>;
    /// Whether a person is running this at their own terminal, not an agent session.
    fn own_act(&self) -> bool;
    /// Who a session running this is.
    fn session(&self) -> String;
    fn today(&self) -> String;
    fn fact(&self, id: &str, kind: FactKind, actor: &str, cause: &str) -> Result<(), String>;
    fn set_metadata(&self, id: &str, key: &str, value: &str) -> Result<(), String>;
    fn note(&self, id: &str, text: &str) -> Result<(), String>;
    /// Withdraws the red barring `tip`: REWORK goes back to SUBMITTED.
    fn absolve(
        &self,
        id: &str,
        tip: &str,
        actor: &str,
        reason: &str,
        evidence: &str,
    ) -> Result<(), String>;
    fn file_ruling_item(
        &self,
        repo: &str,
        title: &str,
        body: &str,
        priority: u8,
    ) -> Result<String, String>;
    fn count(&self, product: &str);
    /// The Skuld request that holds the follow-up `item`, or `item` itself when it is one.
    fn holder(&self, _item: &str) -> Result<Option<String>, String> {
        Ok(None)
    }
    /// Applies the reviews and amendments of `request` that its source check allows.
    fn apply_held(&self, _request: &str) -> Result<(), String> {
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Request<'a> {
    pub item: &'a str,
    pub why: &'a str,
    pub ask: Option<&'a str>,
    pub draft: Option<&'a str>,
    pub ruling_item: Option<&'a str>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    EmptyWhy,
    NoAuthority(String),
    NoReturn(String),
    ManyReturns {
        item: String,
        titles: Vec<String>,
    },
    TipMoved {
        item: String,
        returned: String,
        now: Option<String>,
    },
    DraftMoved {
        item: String,
        title: String,
    },
    NotStanding {
        item: String,
        state: String,
    },
    Held {
        item: String,
        by: String,
    },
    OnHold {
        item: String,
        holds: Vec<String>,
    },
    OtherRed {
        item: String,
        reason: String,
    },
    BriefFails(Vec<String>),
    Already {
        item: String,
        ruling: String,
        repo: String,
    },
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refused::EmptyWhy => write!(f, "refused: the why is empty, and it is the ruling. Exit: run `steward overrule <item> \"<why>\"` with the operator's words"),
            Refused::NoAuthority(why) => write!(f, "refused: {why}. Exit: the operator runs it at their own terminal, or pass `--ask <ask-id>` of an ask they answered (`resolve --ask <ask-id> --chat-answer \"<their words>\" --account \"<what you did>\"` records a chat answer), the why quoting the answer"),
            Refused::NoReturn(item) => write!(f, "refused: {item} has no standing steward return, so there is nothing to overrule. Exit: name the submitted item the steward returned, or the Skuld request holding the returned draft"),
            Refused::ManyReturns { item, titles } => write!(f, "refused: {item} holds {} returned drafts. Exit: name one with `--draft \"<title>\"`: {}", titles.len(), titles.iter().map(|t| format!("\"{t}\"")).collect::<Vec<_>>().join(", ")),
            Refused::TipMoved { item, returned, now } => write!(f, "refused: the return of {item} binds {returned}, and {BRANCH_PREFIX}{item} is at {}. Exit: the new tip gets its own pass: submit it (`work submit`), and overrule only if that pass returns it", now.as_deref().unwrap_or("no tip")),
            Refused::DraftMoved { item, title } => write!(f, "refused: draft \"{title}\" of {item} has changed since the steward returned it. Exit: the new text gets its own pass; overrule only if that pass returns it"),
            Refused::NotStanding { item, state } => write!(f, "refused: {item} is {state}, so the return holds nothing. Exit: overrule an item that is REWORK, SUBMITTED or CERTIFIED at the returned tip; to change the brief alone use `steward rule`"),
            Refused::Held { item, by } => write!(f, "refused: {item} is held by a live session ({by}). Exit: end that session or release its claim, then run again before the branch moves"),
            Refused::OnHold { item, holds } => write!(f, "refused: {item} carries a hold ({}), and nothing held lands. Exit: clear the hold where it was raised (answer its ask, or `spira-lc unhold`), then run again", holds.join(", ")),
            Refused::OtherRed { item, reason } => write!(f, "refused: {item} is in REWORK for {reason}, not for the steward's return, and an overrule withdraws no other red. Exit: fix that red; the new tip gets its own pass"),
            Refused::BriefFails(faults) => write!(f, "refused: the brief with this ruling fails `steward brief-check`:\n{}\nExit: reword the why if a fault is in it; mend any other with `steward rule`, then run again", faults.join("\n")),
            Refused::Already { item, ruling, repo } => write!(f, "refused: the return of {item} is already overruled. Exit: if its ruling has not landed, run `queue submit {BRANCH_PREFIX}{ruling} {repo}`"),
        }
    }
}

pub enum Failure {
    Refused(Refused),
    CannotTell(String),
    /// The overrule stands; its brief ruling did not get through.
    Ruling(rule::Failure),
}

impl Failure {
    pub fn exit(&self) -> i32 {
        match self {
            Failure::Refused(_) => rule::REFUSED,
            Failure::CannotTell(_) => rule::CANNOT_TELL,
            Failure::Ruling(f) => f.exit(),
        }
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Failure::Refused(r) => r.fmt(f),
            Failure::CannotTell(e) => write!(f, "cannot tell: {e}"),
            Failure::Ruling(e) => {
                write!(f, "the overrule is recorded and in force, but its brief ruling is not: {e}\nExit: once that is cleared, run the same `steward overrule` again")
            }
        }
    }
}

impl From<Refused> for Failure {
    fn from(r: Refused) -> Failure {
        Failure::Refused(r)
    }
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

struct Authority {
    by: String,
    name: String,
}

fn authority(p: &dyn Ports, why: &str, ask: Option<&str>) -> Result<Authority, Failure> {
    let refused = |why: String| Failure::Refused(Refused::NoAuthority(why));
    let operator = p.operator().map_err(Failure::CannotTell)?;
    let Some(ask) = ask else {
        if !p.own_act() {
            return Err(refused(
                "a session's account is not the operator's act".into(),
            ));
        }
        return Ok(Authority {
            by: operator,
            name: OWN_ACT.into(),
        });
    };
    let Some(record) = p.ask(ask).map_err(Failure::CannotTell)? else {
        return Err(refused(format!("{ask} is not an ask in the store")));
    };
    if record.state != "ANSWERED" || record.quote.trim().is_empty() {
        return Err(refused(format!(
            "ask {ask} is not answered (state {})",
            record.state
        )));
    }
    if record.closed_by != operator && record.channel != "chat" {
        return Err(refused(format!(
            "ask {ask} was closed by {:?}, not by the operator {operator:?}",
            record.closed_by
        )));
    }
    if !one_line(&record.quote).contains(why) {
        return Err(refused(format!(
            "ask {ask} was answered \"{}\", which does not say the why given",
            one_line(&record.quote)
        )));
    }
    Ok(Authority {
        by: p.session(),
        name: format!("ask:{ask}"),
    })
}

/// What is overruled: a submitted tip, or a draft's text.
enum Returned {
    Tip {
        tip: String,
        record: ItemRecord,
        /// The ruling item of an overrule already recorded.
        ruling: Option<String>,
    },
    Draft {
        title: String,
        digest: String,
        declined: bool,
        ruling: Option<String>,
    },
}

impl Returned {
    /// What the ruling names, the same on every day it is written.
    fn subject(&self, item: &str) -> String {
        match self {
            Returned::Tip { tip, .. } => {
                let short: String = tip.chars().take(12).collect();
                format!("overrules the steward's return of {item} at {short}")
            }
            Returned::Draft { title, .. } => {
                let title = title.replace(['"', '`'], "'");
                format!("overrules the steward's return of the draft '{title}' on {item}")
            }
        }
    }

    fn recorded_ruling(&self) -> Option<&str> {
        match self {
            Returned::Tip { ruling, .. } | Returned::Draft { ruling, .. } => ruling.as_deref(),
        }
    }
}

fn returned_tip(p: &dyn Ports, item: &str, facts: &Facts) -> Result<Option<Returned>, Failure> {
    let Some((tip, call)) = change_pass::last_verdict(facts) else {
        return Ok(None);
    };
    if call != change_pass::RETURN {
        return Err(Refused::NoReturn(item.into()).into());
    }
    let record = p
        .item(item)
        .map_err(Failure::CannotTell)?
        .ok_or_else(|| Failure::Refused(Refused::NoReturn(item.into())))?;
    let ruling = change_pass::at(facts, STEWARD_OVERRULE, tip).map(|cause| {
        cause
            .split_whitespace()
            .find_map(|w| w.strip_prefix("ruling="))
            .unwrap_or_default()
            .to_string()
    });
    if ruling.is_none() {
        standing(p, item, tip, &record)?;
    }
    Ok(Some(Returned::Tip {
        tip: tip.to_string(),
        record,
        ruling,
    }))
}

/// Whether the return of `tip` still holds `item`, with nothing else in the way.
fn standing(p: &dyn Ports, item: &str, tip: &str, record: &ItemRecord) -> Result<(), Failure> {
    let item = || item.to_string();
    let branch = p.branch_tip(&item()).map_err(Failure::CannotTell)?;
    for now in [branch, record.tip.clone()] {
        if now.as_deref() != Some(tip) {
            return Err(Refused::TipMoved {
                item: item(),
                returned: tip.into(),
                now,
            }
            .into());
        }
    }
    if let Some(by) = &record.held_by {
        return Err(Refused::Held {
            item: item(),
            by: by.clone(),
        }
        .into());
    }
    if !matches!(record.state.as_str(), "REWORK" | "SUBMITTED" | "CERTIFIED") {
        return Err(Refused::NotStanding {
            item: item(),
            state: record.state.clone(),
        }
        .into());
    }
    if !record.holds.is_empty() {
        return Err(Refused::OnHold {
            item: item(),
            holds: record.holds.clone(),
        }
        .into());
    }
    let reason = record.reason.as_deref().unwrap_or_default();
    if record.state == "REWORK" && reason != RETURNED_RED {
        return Err(Refused::OtherRed {
            item: item(),
            reason: reason.into(),
        }
        .into());
    }
    Ok(())
}

/// The drafts side of the item's notes. An item no drafts were ever recorded on holds none,
/// whatever its notes' writers.
fn session_of(item: &str, content: &Content) -> Result<bead::Session, Failure> {
    match bead::Session::read(&content.notes, &content.metadata) {
        Ok(session) => Ok(session),
        Err(bead::Unreadable::Imported) if !bead::marks_drafts(&content.metadata) => {
            Ok(bead::Session::default())
        }
        Err(e) => Err(Failure::CannotTell(e.why(item))),
    }
}

fn returned_draft(item: &str, content: &Content, named: Option<&str>) -> Result<Returned, Failure> {
    let session = session_of(item, content)?;
    let mut standing = Vec::new();
    let mut moved = None;
    for (title, disposition) in bead::draft_dispositions(&session, &content.metadata) {
        if named.is_some_and(|n| n.trim() != title)
            || matches!(disposition, bead::Disposition::Filed(_))
        {
            continue;
        }
        let Some(verdict) = recorded(&content.metadata, &title).filter(|v| v.call == Call::Return)
        else {
            continue;
        };
        let now = bead::proposed_body(&session, &title).map(|d| digest(&d.body));
        if now.as_ref() != Some(&verdict.draft) {
            moved = Some(title);
            continue;
        }
        let ruling = Overrule::recorded(&content.metadata, &title)
            .filter(|o| o.draft == verdict.draft)
            .map(|o| o.ruling);
        standing.push(Returned::Draft {
            declined: matches!(disposition, bead::Disposition::Declined(_)),
            digest: verdict.draft,
            title,
            ruling,
        });
    }
    // One already overruled is no longer a choice beside one that is not.
    if standing.iter().any(|r| r.recorded_ruling().is_none()) {
        standing.retain(|r| r.recorded_ruling().is_none());
    }
    if standing.len() > 1 {
        let titles = standing
            .into_iter()
            .filter_map(|r| match r {
                Returned::Draft { title, .. } => Some(title),
                Returned::Tip { .. } => None,
            })
            .collect();
        return Err(Refused::ManyReturns {
            item: item.into(),
            titles,
        }
        .into());
    }
    standing.pop().ok_or_else(|| {
        Failure::Refused(match moved {
            Some(title) => Refused::DraftMoved {
                item: item.into(),
                title,
            },
            None => Refused::NoReturn(item.into()),
        })
    })
}

fn record(
    p: &dyn Ports,
    item: &str,
    returned: &Returned,
    why: &str,
    authority: &Authority,
    ruling: &str,
) -> Result<(), String> {
    let Authority { by, name } = authority;
    match returned {
        Returned::Tip { tip, .. } => p.fact(
            item,
            STEWARD_OVERRULE,
            by,
            &format!("{tip} by={by} authority={name} ruling={ruling}\n{why}"),
        )?,
        Returned::Draft { title, digest, .. } => {
            p.set_metadata(
                item,
                &draft_key(DraftMark::Overrule, title),
                &Overrule {
                    draft: digest.clone(),
                    why: why.into(),
                    by: by.clone(),
                    authority: name.clone(),
                    ruling: ruling.into(),
                }
                .encode(),
            )?;
            p.fact(
                item,
                STEWARD_OVERRULE,
                by,
                &format!("{digest} by={by} authority={name} ruling={ruling}\n{why}"),
            )?
        }
    }
    p.note(
        item,
        &format!(
            "{}{by} ({name}): \"{why}\"\n{}",
            bead::HARNESS_OVERRULE_NOTE,
            returned.subject(item)
        ),
    )
}

/// What the record alone does not do: reopens a returned tip, withdraws a returned draft's
/// decline. Whether there was anything to do.
fn admit(
    p: &dyn Ports,
    item: &str,
    returned: &Returned,
    why: &str,
    authority: &Authority,
) -> Result<bool, String> {
    match returned {
        Returned::Tip { tip, record, .. } => {
            let barred = record.state == "REWORK" && record.reason.as_deref() == Some(RETURNED_RED);
            if barred && record.tip.as_deref() == Some(tip) {
                let evidence = format!(
                    "steward overrule on {}: withdraws the steward's return of {tip}",
                    authority.name
                );
                p.absolve(item, tip, &authority.by, why, &evidence)?;
                return Ok(true);
            }
            Ok(false)
        }
        Returned::Draft {
            title, declined, ..
        } => {
            if *declined {
                p.set_metadata(item, &draft_key(DraftMark::Declined, title), "")?;
            }
            Ok(*declined)
        }
    }
}

/// Records the operator's admission of drafts the source check did not match; it writes no brief ruling.
fn record_source_overrule(p: &dyn Ports, item: &str, source: &Overruled) -> Result<(), String> {
    p.set_metadata(item, &source.key(), &source.encode())?;
    p.note(
        item,
        &format!(
            "{}{} ({}): \"{}\"\noverrules the source check of {} draft(s) of {item}",
            bead::HARNESS_OVERRULE_NOTE,
            source.by,
            source.authority,
            source.why,
            source.judged.len()
        ),
    )
}

/// The branch the ruling's commit is on; empty when only the source check was overruled.
pub fn run(p: &dyn Ports, repo: &str, request: Request) -> Result<String, Failure> {
    let Request { item, ask, .. } = request;
    let tell = Failure::CannotTell;
    // The ruling quotes it, on one line.
    let why = one_line(request.why);
    if why.is_empty() {
        return Err(Refused::EmptyWhy.into());
    }
    let authority = authority(p, &why, ask)?;
    let why = why.replace('"', "'");
    let held_by = p.holder(item).map_err(tell)?;
    let item = held_by.as_deref().unwrap_or(item);
    let content = p.content(item).map_err(tell)?;
    let facts = p.facts(item).map_err(Failure::CannotTell)?;
    let tip = returned_tip(p, item, &facts)?;
    // A returned tip is the item's own verdict: no draft is read, so no note's writer is needed.
    let session = match tip {
        Some(_) => bead::Session::default(),
        None => session_of(item, &content)?,
    };
    let held = bead::held(&session, &content.metadata);
    let lacking: Vec<_> = bead::source_check::lacking_a_match(&session, &content.metadata)
        .into_iter()
        .filter(|j| request.draft.is_none_or(|t| t.trim() == j.title))
        .collect();
    let steward = match tip {
        Some(returned) => Ok(returned),
        None => returned_draft(item, &content, request.draft),
    };
    let source_only = matches!(steward, Err(Failure::Refused(Refused::NoReturn(_))));
    if (!lacking.is_empty() || !held.is_empty()) && (steward.is_ok() || source_only) {
        if !lacking.is_empty() {
            let source = Overruled {
                judged: lacking,
                why: why.replace('"', "'"),
                by: authority.by.clone(),
                authority: authority.name.clone(),
            };
            record_source_overrule(p, item, &source).map_err(Failure::CannotTell)?;
        }
        p.apply_held(item).map_err(|e| {
            Failure::CannotTell(format!(
                "the overrule is recorded but the held reviews and amendments of {item} were not applied (run the same command again): {e}"
            ))
        })?;
        if source_only {
            return Ok(String::new());
        }
    }
    let returned = steward?;

    let subject = returned.subject(item);
    let brief_now = p
        .landing_brief()
        .map_err(Failure::CannotTell)?
        .ok_or_else(|| {
            Failure::CannotTell(format!("{repo} holds no {BRIEF_PATH} at its landing ref"))
        })?;
    let entry = format!("{}: \"{why}\" {subject}", p.today());
    let ruled = brief::with_ruling(&brief_now, &entry).unwrap_or_else(|| brief_now.clone());
    let faults = brief::check(&ruled, &|path| {
        path == BRIEF_PATH || p.exists_at_landing_ref(path)
    });
    if !faults.is_empty() {
        return Err(Refused::BriefFails(faults.iter().map(|f| f.to_string()).collect()).into());
    }

    let again = returned.recorded_ruling().map(str::to_string);
    let ruling = match again.clone().or(request.ruling_item.map(str::to_string)) {
        Some(id) => id,
        None => p
            .file_ruling_item(
                repo,
                &format!("Steward ruling: overrule of {item}"),
                &format!("## Build\n`steward overrule` puts the brief ruling for {item} on this item's branch and submits it. There is nothing to build.\n"),
                content.priority,
            )
            .map_err(Failure::CannotTell)?,
    };
    if again.is_none() {
        rule::check_item(p, repo, &ruling).map_err(|e| match e {
            rule::Failure::Refused(r) => Failure::CannotTell(format!(
                "{ruling} cannot take the ruling; nothing was overruled: {r}"
            )),
            other => Failure::CannotTell(other.to_string()),
        })?;
        record(p, item, &returned, &why, &authority, &ruling).map_err(Failure::CannotTell)?;
        p.count(repo);
    }
    let admitted = admit(p, item, &returned, &why, &authority).map_err(|e| {
        Failure::CannotTell(format!(
            "the overrule is recorded but {item} was not admitted (run the same command again): {e}"
        ))
    })?;
    if again.is_some() {
        let written = brief_now.contains(&subject)
            || p.foreign_commits(&ruling).map_err(Failure::CannotTell)? > 0;
        if written {
            if admitted {
                return Ok(format!("{BRANCH_PREFIX}{ruling}"));
            }
            return Err(Refused::Already {
                item: item.into(),
                ruling,
                repo: repo.into(),
            }
            .into());
        }
    }
    let message = format!(
        "steward: rule the product brief on the overrule of {item}\n\nOverrule: {subject}\nAuthority: {}\nBy: {}\nWhy: \"{why}\"\n",
        authority.name, authority.by
    );
    rule::commit(p, repo, &ruling, &ruled, &message).map_err(Failure::Ruling)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::real::at_own_terminal;
    use crate::rule::{AskRecord, Ports as _, Prepared};
    use std::cell::{Cell, RefCell};

    const BRIEF: &str = "## Purpose\nA tool.\n## Surfaces\n- a: `src/a.rs`\n## Conventions\n- r: example: `src/a.rs`; code: `src/a.rs`\n## How to run it\nrun\n## Rulings\nnone\n## Known departures\nnone\n";

    /// A returned tip `t1`, with the operator at their terminal.
    struct Fake {
        own: bool,
        item: ItemRecord,
        content: Content,
        facts: RefCell<Facts>,
        branch: String,
        queue_fails: Cell<bool>,
        branch_written: Cell<bool>,
        log: RefCell<Vec<String>>,
    }

    impl Fake {
        fn returned() -> Fake {
            Fake {
                own: true,
                item: ItemRecord {
                    repo: "demo".into(),
                    state: "REWORK".into(),
                    held_by: None,
                    holds: Vec::new(),
                    tip: Some("t1".into()),
                    reason: Some(RETURNED_RED.into()),
                },
                content: Content::default(),
                facts: RefCell::new(vec![("steward-verdict".into(), "t1 return\nno".into())]),
                branch: "t1".into(),
                queue_fails: Cell::new(false),
                branch_written: Cell::new(false),
                log: RefCell::default(),
            }
        }
        fn did(&self, what: impl Into<String>) {
            self.log.borrow_mut().push(what.into());
        }
        fn logged(&self, start: &str) -> usize {
            self.log
                .borrow()
                .iter()
                .filter(|l| l.starts_with(start))
                .count()
        }
    }

    impl rule::Ports for Fake {
        fn ask(&self, _: &str) -> Result<Option<AskRecord>, String> {
            Ok(None)
        }
        fn operator(&self) -> Result<String, String> {
            Ok("pat".into())
        }
        fn exists_at_landing_ref(&self, path: &str) -> bool {
            path == "src/a.rs"
        }
        fn item(&self, id: &str) -> Result<Option<ItemRecord>, String> {
            Ok(Some(match id {
                "sp-r" => ItemRecord {
                    state: "READY".into(),
                    tip: None,
                    reason: None,
                    ..self.item.clone()
                },
                _ => self.item.clone(),
            }))
        }
        fn foreign_commits(&self, _: &str) -> Result<usize, String> {
            Ok(usize::from(self.branch_written.get()))
        }
        fn checked_out(&self, _: &str) -> Result<Option<String>, String> {
            Ok(None)
        }
        fn prepare(&self, item: &str, _: &str, message: &str) -> Result<Prepared, String> {
            self.did(format!("prepare {message}"));
            self.branch_written.set(true);
            Ok(Prepared {
                branch: format!("spira/{item}"),
                commit: "c1".into(),
                previous: None,
                changed: vec![BRIEF_PATH.into()],
            })
        }
        fn discard(&self, _: &Prepared) {}
        fn land(&self, branch: &str) -> Result<(), String> {
            if self.queue_fails.get() {
                return Err("the queue is down".into());
            }
            self.did(format!("land {branch}"));
            Ok(())
        }
    }

    impl Ports for Fake {
        fn content(&self, _: &str) -> Result<Content, String> {
            Ok(self.content.clone())
        }
        fn facts(&self, _: &str) -> Result<Facts, String> {
            Ok(self.facts.borrow().clone())
        }
        fn branch_tip(&self, _: &str) -> Result<Option<String>, String> {
            Ok(Some(self.branch.clone()))
        }
        fn landing_brief(&self) -> Result<Option<String>, String> {
            Ok(Some(BRIEF.into()))
        }
        fn own_act(&self) -> bool {
            self.own
        }
        fn session(&self) -> String {
            "concierge".into()
        }
        fn today(&self) -> String {
            "2026-12-08".into()
        }
        fn fact(&self, _: &str, kind: FactKind, actor: &str, cause: &str) -> Result<(), String> {
            self.did(format!("fact {actor} {cause}"));
            self.facts
                .borrow_mut()
                .push((kind.as_str().into(), cause.into()));
            Ok(())
        }
        fn set_metadata(&self, _: &str, key: &str, value: &str) -> Result<(), String> {
            self.did(format!("metadata {key}={value}"));
            Ok(())
        }
        fn note(&self, _: &str, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn absolve(
            &self,
            id: &str,
            tip: &str,
            actor: &str,
            reason: &str,
            _: &str,
        ) -> Result<(), String> {
            self.did(format!("absolve {id} {tip} {actor} {reason}"));
            Ok(())
        }
        fn file_ruling_item(&self, _: &str, _: &str, _: &str, _: u8) -> Result<String, String> {
            self.did("file");
            Ok("sp-r".into())
        }
        fn count(&self, product: &str) {
            self.did(format!("count {product}"));
        }
    }

    fn overrule(f: &Fake) -> Result<String, Failure> {
        run(
            f,
            "demo",
            Request {
                item: "sp-i",
                why: "it \"fits\"\nhere",
                ..Request::default()
            },
        )
    }

    fn refused(f: &Fake) -> Refused {
        match overrule(f) {
            Err(Failure::Refused(r)) => r,
            other => panic!(
                "expected a refusal, got {:?}",
                other.map_err(|e| e.to_string())
            ),
        }
    }

    #[test_id(t6eh089)]
    #[test]
    fn the_operators_own_act_files_the_ruling_item_records_admits_and_counts_once() {
        let f = Fake::returned();
        assert_eq!(overrule(&f).ok().as_deref(), Some("spira/sp-r"));
        let log = f.log.borrow().join("\n");
        for part in [
            "fact pat t1 by=pat authority=own-act ruling=sp-r\nit 'fits' here",
            "count demo",
            "absolve sp-i t1 pat it 'fits' here",
            "overrules the steward's return of sp-i at t1",
            "Authority: own-act",
            "land spira/sp-r",
        ] {
            assert!(log.contains(part), "{part}: {log}");
        }
        assert_eq!(f.logged("file"), 1);
    }

    #[test_id(ty2ezjj)]
    #[test]
    fn a_person_at_a_terminal_is_the_operator_and_an_agent_session_is_not() {
        assert!(at_own_terminal(true, &|_| false));
        assert!(!at_own_terminal(false, &|_| false));
        for mark in ["CLAUDECODE", "AI_AGENT"] {
            assert!(!at_own_terminal(true, &|k| k == mark), "{mark}");
        }
        let f = Fake {
            own: false,
            ..Fake::returned()
        };
        assert!(matches!(refused(&f), Refused::NoAuthority(_)));
        assert!(f.log.borrow().is_empty());
        assert!(f.ask("x").unwrap().is_none());
    }

    #[test_id(to5x27e)]
    #[test]
    fn an_item_another_red_or_a_session_or_a_hold_has_taken_is_refused_with_its_exit() {
        let mut other_red = Fake::returned();
        other_red.item.reason = Some("suites-failed".into());
        let mut held = Fake::returned();
        held.item.held_by = Some("dwarf-1".into());
        let mut on_hold = Fake::returned();
        on_hold.item.holds = vec!["manual".into()];
        let mut landed = Fake::returned();
        landed.item.state = "LANDED".into();
        let moved = Fake {
            branch: "t2".into(),
            ..Fake::returned()
        };
        let fits = Fake::returned();
        fits.facts
            .borrow_mut()
            .push(("steward-verdict".into(), "t1 fits".into()));
        for f in [other_red, held, on_hold, landed, moved, fits] {
            let said = refused(&f).to_string();
            assert!(said.contains("sp-i") && said.contains("Exit:"), "{said}");
            assert!(f.log.borrow().is_empty(), "{said}");
        }
    }

    #[test_id(t41nscs)]
    #[test]
    fn a_ruling_the_queue_did_not_take_leaves_the_overrule_in_force_and_is_not_counted_twice() {
        let f = Fake::returned();
        f.queue_fails.set(true);
        let failed = overrule(&f).expect_err("the queue failed");
        assert!(
            failed.to_string().contains("queue submit spira/sp-r demo"),
            "{failed}"
        );
        assert_eq!(f.logged("absolve"), 1);
        f.queue_fails.set(false);
        let again = Fake {
            item: ItemRecord {
                state: "SUBMITTED".into(),
                ..f.item.clone()
            },
            facts: RefCell::new(f.facts.borrow().clone()),
            branch_written: Cell::new(true),
            ..Fake::returned()
        };
        let r = refused(&again);
        assert!(matches!(r, Refused::Already { .. }), "{r}");
        assert!(r.to_string().contains("queue submit spira/sp-r demo"));
        assert!(again.log.borrow().is_empty());
    }

    #[test_id(tsumq2y)]
    #[test]
    fn a_returned_tip_is_overruled_though_the_items_notes_name_no_session() {
        let notes = "Verdict recorded before writers were".to_string();
        let mut metadata = serde_json::Map::new();
        metadata.insert(
            bead::notes::RECORD_KEY.into(),
            bead::notes::entry(0, notes.len(), bead::notes::IMPORTED).into(),
        );
        metadata.insert(draft_key(DraftMark::Verdict, "A"), "return".into());
        let f = Fake {
            content: Content {
                notes,
                metadata,
                priority: 1,
            },
            ..Fake::returned()
        };
        let request = Request {
            item: "sp-i",
            why: "yes",
            ..Request::default()
        };
        assert!(run(&f, "demo", request).is_ok(), "{:?}", f.log.borrow());
    }

    #[test_id(tkalgy2)]
    #[test]
    fn a_request_with_two_returned_drafts_names_them_and_takes_the_one_named() {
        let mut book =
            bead::notes::Notebook::session(&["### Draft: A\n\nbody\n\n### Draft: B\n\nbody\n"]);
        let metadata = &mut book.metadata;
        for title in ["A", "B"] {
            let verdict = bead::steward::Verdict {
                call: Call::Return,
                draft: digest("body"),
                text: "no".into(),
            };
            metadata.insert(
                draft_key(DraftMark::Verdict, title),
                verdict.encode().into(),
            );
            metadata.insert(draft_key(DraftMark::Declined, title), "returned".into());
        }
        let f = Fake {
            content: Content {
                notes: book.notes,
                metadata: book.metadata,
                priority: 1,
            },
            facts: RefCell::default(),
            ..Fake::returned()
        };
        let r = refused(&f).to_string();
        assert!(r.contains("--draft") && r.contains("\"A\", \"B\""), "{r}");
        let named = Request {
            item: "sp-i",
            why: "yes",
            draft: Some("B"),
            ..Request::default()
        };
        assert!(run(&f, "demo", named).is_ok());
        let declined = format!("metadata {}=", draft_key(DraftMark::Declined, "B"));
        assert!(f.log.borrow().contains(&declined), "{:?}", f.log.borrow());
        assert_eq!(f.logged("absolve"), 0);
        let fact = format!("fact pat {} by=", digest("body"));
        assert!(
            f.log.borrow().iter().any(|l| l.starts_with(&fact)),
            "{:?}",
            f.log.borrow()
        );
    }

    #[test_id(t3goqjd)]
    #[test]
    fn a_returned_replacement_can_be_overruled() {
        let mut book = bead::notes::Notebook::session(&["### Replace sp-x: A\n\nbody\n"]);
        let metadata = &mut book.metadata;
        let verdict = bead::steward::Verdict {
            call: Call::Return,
            draft: digest("body"),
            text: "no".into(),
        };
        metadata.insert(draft_key(DraftMark::Verdict, "A"), verdict.encode().into());
        metadata.insert(draft_key(DraftMark::Declined, "A"), "returned".into());
        let f = Fake {
            content: Content {
                notes: book.notes,
                metadata: book.metadata,
                priority: 1,
            },
            facts: RefCell::default(),
            ..Fake::returned()
        };
        let request = Request {
            item: "sp-i",
            why: "yes",
            ..Request::default()
        };
        assert!(run(&f, "demo", request).is_ok());
    }
}
