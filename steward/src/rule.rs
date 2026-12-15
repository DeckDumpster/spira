//! `steward rule`: a new brief lands only as a commit that quotes the operator's recorded answer.
//! He records it himself, or a session records the words he gave in chat (channel `chat`). The
//! ruling lands on an item filed for it, which is SUBMITTED before its branch holds the commit, so
//! no builder can claim it.

use crate::brief;
use crate::{BRANCH_PREFIX, BRIEF_PATH};
use spira_store::lc_state;
use std::fmt;

pub const REFUSED: i32 = 3;
pub const CANNOT_TELL: i32 = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskRecord {
    pub state: String,
    pub closed_by: String,
    pub quote: String,
    pub channel: String,
}

/// `spira-lc show-ask`'s JSON: the record is the authority, never a label.
pub fn parse_ask(json: &str) -> Result<AskRecord, String> {
    let v: serde_json::Value = serde_json::from_str(json).map_err(|e| format!("show-ask: {e}"))?;
    let text = |k: &str| v[k].as_str().unwrap_or_default().to_string();
    Ok(AskRecord {
        state: text("state"),
        closed_by: text("closed_by"),
        quote: text("quote"),
        channel: text("channel"),
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemRecord {
    pub repo: String,
    pub state: String,
    /// Who holds it now: a lease not provably lapsed, a takeover or a live process.
    pub held_by: Option<String>,
    /// Lifecycle holds (ask, wait, manual, poison): the queue certifies no held row.
    pub holds: Vec<String>,
}

/// The item's row in `spira-lc list --ids`'s JSON.
pub fn parse_item(json: &str, id: &str, now: i64) -> Result<Option<ItemRecord>, String> {
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(json.trim()).map_err(|e| format!("spira-lc list: {e}"))?;
    let Some(v) = rows.iter().find(|v| v["bead_id"].as_str() == Some(id)) else {
        return Ok(None);
    };
    let row = lc_state::row_of(v)?;
    let leased = row
        .holder
        .filter(|_| row.lease_until.is_none_or(|until| until > now));
    Ok(Some(ItemRecord {
        repo: v["repo"].as_str().unwrap_or_default().to_string(),
        state: row.state,
        held_by: v["takeover"]["by"].as_str().map(String::from).or(leased),
        holds: row.holds,
    }))
}

/// A ruling's commit, on no branch yet.
pub struct Draft {
    pub commit: String,
    /// The landing ref's commit it is built on.
    pub base: String,
    /// Every path it changes against `base`.
    pub changed: Vec<String>,
}

pub trait Ports {
    fn ask(&self, id: &str) -> Result<Option<AskRecord>, String>;
    fn operator(&self) -> Result<String, String>;
    fn exists_at_landing_ref(&self, path: &str) -> bool;
    fn item(&self, id: &str) -> Result<Option<ItemRecord>, String>;
    /// How many commits the item's branch has that the landing ref does not; 0 with no branch.
    fn foreign_commits(&self, item: &str) -> Result<usize, String>;
    /// The worktree that has the item's branch checked out.
    fn checked_out(&self, item: &str) -> Result<Option<String>, String>;
    /// Commits `brief` as `.spira/product.md` off the landing ref, moving no branch.
    fn draft(&self, brief: &str, message: &str) -> Result<Draft, String>;
    /// Points the item's branch at `draft`, over nothing but earlier commits of the brief by the
    /// steward; the branch's name.
    fn publish(&self, item: &str, draft: &Draft) -> Result<String, String>;
    /// Hands the branch to the repository's own landing path (the queue).
    fn land(&self, branch: &str) -> Result<(), String>;
}

/// What `steward rule` needs to carry a ruling on an item of its own.
pub trait OwnItem: Ports {
    /// The brief at the landing ref.
    fn current_brief(&self) -> Result<Option<String>, String>;
    /// The item of `repo` already filed under `title`.
    fn filed_as(&self, repo: &str, title: &str) -> Result<Option<String>, String>;
    fn file_own_item(&self, repo: &str, title: &str, body: &str) -> Result<String, String>;
    /// Whether the item's branch exists and the landing ref already holds all of it.
    fn on_landing_ref(&self, item: &str) -> Result<bool, String>;
    /// The brief as `ask`'s ruling committed it, on the item's branch or the landing ref.
    fn ruled_brief(&self, ask: &str, item: &str) -> Result<Option<String>, String>;
    /// Keeps builders off the item while its ruling is not handed over.
    fn hold_own(&self, item: &str, why: &str) -> Result<(), String>;
    fn release_own(&self, item: &str) -> Result<(), String>;
    /// How many commits the item's branch has off the landing ref, if any is not the steward's own
    /// change to the brief alone.
    fn other_work(&self, item: &str) -> Result<usize, String>;
    /// Makes the item SUBMITTED at `tip`.
    fn hand_over(&self, item: &str, tip: &str) -> Result<(), String>;
}

#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    NoSuchAsk(String),
    Unanswered {
        ask: String,
        state: String,
    },
    NotTheOperator {
        ask: String,
        by: String,
        operator: String,
    },
    NoSuchItem {
        item: String,
        repo: String,
    },
    ItemNotOpen {
        item: String,
        state: String,
    },
    ItemHeld {
        item: String,
        by: String,
    },
    ItemOnHold {
        item: String,
        holds: Vec<String>,
    },
    BranchCheckedOut {
        item: String,
        worktree: String,
    },
    BranchHasWork {
        item: String,
        repo: String,
        commits: usize,
    },
    BriefFails(Vec<String>),
    OtherPaths(Vec<String>),
    ChangesNothing {
        kept: Vec<String>,
    },
    ForeignWork {
        item: String,
        commits: usize,
    },
    NoRow {
        item: String,
        repo: String,
    },
    ItemEnded {
        item: String,
        state: String,
    },
    AlreadyRuled {
        ask: String,
        item: String,
    },
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refused::NoSuchAsk(a) => write!(f, "refused: {a} is not an ask in the store. Exit: name the ask the operator answered (`--ask <ask-id>`)"),
            Refused::Unanswered { ask, state } => write!(
                f,
                "refused: ask {ask} is not answered (state {state}), and the brief changes only on the operator's recorded answer. Exit: get his answer on an open ask (a new one if this one is closed): he answers it in the pane or by mail, or, when he answered in chat, record his words with `resolve --ask <ask-id> --chat-answer \"<his words>\" --account \"<what you did>\"`; then run `steward rule <repo> --ask {ask} --brief-file <path>`, naming that ask"
            ),
            Refused::NotTheOperator { ask, by, operator } => write!(
                f,
                "refused: ask {ask} was closed by {by:?}, not by the operator {operator:?}; only his answer is a ruling. Exit: ask him in a new ask and rule on that one"
            ),
            Refused::NoSuchItem { item, repo } => write!(f, "refused: {item} is not an item of {repo}, and only an item's branch can be certified and landed. Exit: run `spira-lc create-bead {item} --ready --repo {repo}`, then the same command again"),
            Refused::ItemNotOpen { item, state } => write!(f, "refused: {item} is {state}, not READY or REWORK. Exit: run the same command again once it is open"),
            Refused::ItemHeld { item, by } => write!(f, "refused: {item} is held by a live session ({by}). Exit: run the same command again once that session has ended or released it"),
            Refused::ItemOnHold { item, holds } => write!(f, "refused: {item} carries a hold ({}), and the queue certifies no held item. Exit: clear the hold where it was raised (answer its ask, or `spira-lc unhold`), then run the same command again", holds.join(", ")),
            Refused::BranchCheckedOut { item, worktree } => write!(f, "refused: {BRANCH_PREFIX}{item} is checked out at {worktree}, and moving it would leave that tree showing the ruling undone. Exit: run `git -C {worktree} switch --detach` (its uncommitted changes stay), then run the same command again"),
            Refused::BranchHasWork { item, repo, commits } => write!(
                f,
                "refused: {BRANCH_PREFIX}{item} has {commits} commit(s) not on the landing ref, and a ruling never replaces another's work. Exit: if they are this ruling from an earlier run, run `queue submit {BRANCH_PREFIX}{item} {repo}`; otherwise move that work to a branch of its own item, then run the same command again"
            ),
            Refused::ChangesNothing { kept } if kept.is_empty() => write!(f, "refused: the brief file changes nothing on the landing ref. Exit: there is nothing to rule; if the change is missing from the file, add it and run again"),
            Refused::ChangesNothing { kept } => write!(f, "refused: the brief file changes nothing on the landing ref: a ruling keeps every Known departures entry there, so it strikes none ({}). Exit: put the strike to the Concierge (`work ask --to concierge`); to rule another change, add it to the file and run again", kept.join("; ")),
            Refused::ForeignWork { item, commits } => write!(f, "refused: {BRANCH_PREFIX}{item}, filed for this ruling, has {commits} commit(s) off the landing ref that are not only the steward's, and a ruling never replaces another's work. Exit: move that work to a branch of its own item, then run the same command again"),
            Refused::NoRow { item, repo } => write!(f, "refused: {item} was filed for this ruling but has no lifecycle row. Exit: run `spira-lc create-bead {item} --ready --repo {repo}`, then the same command again"),
            Refused::ItemEnded { item, state } => write!(f, "refused: {item}, filed for this ruling, is {state}. Exit: put the ruling to the operator in a new ask and run with `--ask <ask-id>` of that one"),
            Refused::AlreadyRuled { ask, item } => write!(f, "refused: the ruling of ask {ask} already landed on {item}, and the brief file now says something else; one answer rules once. Exit: put the further change to the operator in a new ask and run with `--ask <ask-id>` of that one"),
            Refused::BriefFails(faults) => write!(f, "refused: the new brief fails `steward brief-check`:\n{}\nExit: fix each fault in the brief file and run again", faults.join("\n")),
            Refused::OtherPaths(paths) => write!(
                f,
                "refused: the change touches {}, not only {BRIEF_PATH}; a ruling changes the brief alone. Exit: submit the other change as its own work item",
                paths.join(", ")
            ),
        }
    }
}

pub enum Failure {
    Refused(Refused),
    CannotTell(String),
    NotLanded {
        branch: String,
        why: String,
        /// The command that carries the ruling on.
        again: String,
    },
}

impl Failure {
    pub fn exit(&self) -> i32 {
        match self {
            Failure::Refused(_) => REFUSED,
            Failure::CannotTell(_) | Failure::NotLanded { .. } => CANNOT_TELL,
        }
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Failure::Refused(r) => r.fmt(f),
            Failure::CannotTell(e) => write!(f, "cannot tell: {e}"),
            Failure::NotLanded { branch, why, again } => write!(
                f,
                "cannot tell: {why}\nThe ruling for {branch} has not landed, and its item is kept. Exit: clear what is reported, then run `{again}`"
            ),
        }
    }
}

pub fn message(ask: &str, operator: &str, record: &AskRecord) -> String {
    let how = if record.closed_by == operator {
        String::new()
    } else {
        format!(", in chat, recorded by {}", record.closed_by)
    };
    format!("steward: rule the product brief on ask {ask}\n\nAsk: {ask}\nAnswer ({operator}{how}): \"{}\"\n", record.quote.trim())
}

/// Whether `item`'s branch can take a ruling's commit.
pub fn check_item(p: &dyn Ports, repo: &str, item: &str) -> Result<(), Failure> {
    let refuse = |r| Err(Failure::Refused(r));
    let record = p.item(item).map_err(Failure::CannotTell)?;
    let Some(record) = record.filter(|r| r.repo == repo) else {
        return refuse(Refused::NoSuchItem {
            item: item.into(),
            repo: repo.into(),
        });
    };
    if !lc_state::is_claimable(&record.state) {
        return refuse(Refused::ItemNotOpen {
            item: item.into(),
            state: record.state,
        });
    }
    if let Some(by) = record.held_by {
        return refuse(Refused::ItemHeld {
            item: item.into(),
            by,
        });
    }
    if !record.holds.is_empty() {
        return refuse(Refused::ItemOnHold {
            item: item.into(),
            holds: record.holds,
        });
    }
    let commits = p.foreign_commits(item).map_err(Failure::CannotTell)?;
    if commits > 0 {
        return refuse(Refused::BranchHasWork {
            item: item.into(),
            repo: repo.into(),
            commits,
        });
    }
    if let Some(worktree) = p.checked_out(item).map_err(Failure::CannotTell)? {
        return refuse(Refused::BranchCheckedOut {
            item: item.into(),
            worktree,
        });
    }
    Ok(())
}

fn check_brief(p: &dyn Ports, brief_text: &str) -> Result<(), Failure> {
    let faults = brief::check(brief_text, &|path| {
        path == BRIEF_PATH || p.exists_at_landing_ref(path)
    });
    if faults.is_empty() {
        return Ok(());
    }
    Err(Failure::Refused(Refused::BriefFails(
        faults.iter().map(|f| f.to_string()).collect(),
    )))
}

/// The commit of `brief_text`, checked to change the brief and nothing else.
fn drafted(
    p: &dyn Ports,
    brief_text: &str,
    message: &str,
    kept: &[String],
) -> Result<Draft, Failure> {
    let draft = p.draft(brief_text, message).map_err(Failure::CannotTell)?;
    if draft.changed.is_empty() {
        return Err(Failure::Refused(Refused::ChangesNothing {
            kept: kept.to_vec(),
        }));
    }
    let others: Vec<String> = draft
        .changed
        .iter()
        .filter(|c| *c != BRIEF_PATH)
        .cloned()
        .collect();
    if !others.is_empty() {
        return Err(Failure::Refused(Refused::OtherPaths(others)));
    }
    Ok(draft)
}

#[derive(Debug, PartialEq, Eq)]
pub enum Ruled {
    /// Committed on the item's branch and handed to the queue.
    Submitted {
        item: String,
        branch: String,
        /// The landing ref's departures the brief file did not list, which stay.
        kept: Vec<String>,
    },
    /// Nothing to do: it has landed, or is in delivery.
    Already { item: String, state: String },
}

/// The title that finds the item of `ask`'s ruling again.
pub fn title(repo: &str, ask: &str) -> String {
    format!("Steward ruling: product brief of {repo} on ask {ask}")
}

/// Whether the item an earlier run filed still takes the ruling; `Some` when it needs nothing.
/// `brief_text` is the brief file as given.
fn resume(
    p: &dyn OwnItem,
    repo: &str,
    ask: &str,
    item: &str,
    brief_text: &str,
    landing: Option<&str>,
) -> Result<Option<Ruled>, Failure> {
    let tell = Failure::CannotTell;
    let refuse = |r| Err(Failure::Refused(r));
    let Some(record) = p.item(item).map_err(tell)? else {
        return refuse(Refused::NoRow {
            item: item.into(),
            repo: repo.into(),
        });
    };
    let state = record.state;
    let landed = state == "LANDED"
        || (lc_state::past_builder(&state) && p.on_landing_ref(item).map_err(tell)?);
    if landed || state == "IN_DELIVERY" {
        let ruled = p.ruled_brief(ask, item).map_err(tell)?;
        let says_more = ruled
            .as_deref()
            .or(landing)
            .is_none_or(|ruled| brief::keeping_departures(brief_text, Some(ruled)).text != ruled);
        if says_more {
            return refuse(Refused::AlreadyRuled {
                ask: ask.into(),
                item: item.into(),
            });
        }
        return Ok(Some(Ruled::Already {
            item: item.into(),
            state: if landed { "LANDED".into() } else { state },
        }));
    }
    if lc_state::is_terminal(&state) {
        return refuse(Refused::ItemEnded {
            item: item.into(),
            state,
        });
    }
    if let Some(by) = record.held_by {
        return refuse(Refused::ItemHeld {
            item: item.into(),
            by,
        });
    }
    // The hold an earlier run put on it when the hand-over failed.
    let ours = lc_state::is_claimable(&state) && record.holds == ["manual"];
    if !record.holds.is_empty() && !ours {
        return refuse(Refused::ItemOnHold {
            item: item.into(),
            holds: record.holds,
        });
    }
    if state == "WORKING" {
        return refuse(Refused::ItemNotOpen {
            item: item.into(),
            state,
        });
    }
    let commits = p.other_work(item).map_err(tell)?;
    if commits > 0 {
        return refuse(Refused::ForeignWork {
            item: item.into(),
            commits,
        });
    }
    if let Some(worktree) = p.checked_out(item).map_err(tell)? {
        return refuse(Refused::BranchCheckedOut {
            item: item.into(),
            worktree,
        });
    }
    if ours {
        p.release_own(item).map_err(tell)?;
    }
    Ok(None)
}

/// `steward rule`: the brief the operator ruled on, committed on an item of its own and landed.
pub fn run(p: &dyn OwnItem, repo: &str, ask: &str, brief_text: &str) -> Result<Ruled, Failure> {
    let tell = Failure::CannotTell;
    let record = p
        .ask(ask)
        .map_err(tell)?
        .ok_or_else(|| Failure::Refused(Refused::NoSuchAsk(ask.into())))?;
    let operator = p.operator().map_err(Failure::CannotTell)?;
    if record.state != "ANSWERED" || record.quote.trim().is_empty() {
        return Err(Failure::Refused(Refused::Unanswered {
            ask: ask.into(),
            state: record.state,
        }));
    }
    if record.closed_by != operator && record.channel != "chat" {
        return Err(Failure::Refused(Refused::NotTheOperator {
            ask: ask.into(),
            by: record.closed_by,
            operator,
        }));
    }
    let landing = p.current_brief().map_err(tell)?;
    let merged = brief::keeping_departures(brief_text, landing.as_deref());
    check_brief(p, &merged.text)?;

    let title = title(repo, ask);
    let filed = p.filed_as(repo, &title).map_err(tell)?;
    if let Some(item) = &filed {
        if let Some(done) = resume(p, repo, ask, item, brief_text, landing.as_deref())? {
            return Ok(done);
        }
    }
    let message = message(ask, &operator, &record);
    let draft = drafted(p, &merged.text, &message, &merged.kept)?;
    let item = match filed {
        Some(item) => item,
        None => {
            let body = format!("## Build\nNothing by hand: `steward rule` commits the brief ruled on ask {ask} to {BRIEF_PATH} on this item's branch and submits it.\n");
            p.file_own_item(repo, &title, &body).map_err(tell)?
        }
    };
    let branch = format!("{BRANCH_PREFIX}{item}");
    let not_landed = |why| Failure::NotLanded {
        branch: branch.clone(),
        why,
        again: format!("steward rule {repo} --ask {ask} --brief-file <path>"),
    };
    // SUBMITTED first: the branch never holds the commit while a builder can claim the item.
    if let Err(why) = p.hand_over(&item, &draft.commit) {
        // Only an item a builder could claim is held: a hold on any other refuses the re-run.
        let row = p.item(&item).ok().flatten();
        if row.is_some_and(|r| !lc_state::is_claimable(&r.state)) {
            return Err(not_landed(why));
        }
        let held = p.hold_own(
            &item,
            &format!("the ruling of ask {ask} is not handed over; `steward rule` releases this"),
        );
        return Err(not_landed(match held {
            Ok(()) => why,
            Err(e) => format!("{why}\n{item} could not be held, so a builder can claim it: {e}"),
        }));
    }
    p.publish(&item, &draft).map_err(not_landed)?;
    p.land(&branch).map_err(not_landed)?;
    Ok(Ruled::Submitted {
        item,
        branch,
        kept: merged.kept,
    })
}

/// A brief change committed and landed on `item`'s branch, an open item someone filed for it:
/// checked, changing the brief alone, `message` saying whose ruling it is.
pub fn commit(
    p: &dyn Ports,
    repo: &str,
    item: &str,
    brief_text: &str,
    message: &str,
) -> Result<String, Failure> {
    check_item(p, repo, item)?;
    check_brief(p, brief_text)?;
    let draft = drafted(p, brief_text, message, &[])?;
    let branch = p.publish(item, &draft).map_err(Failure::CannotTell)?;
    p.land(&branch).map_err(|why| Failure::NotLanded {
        branch: branch.clone(),
        why,
        again: format!("queue submit {branch} {repo}"),
    })?;
    Ok(branch)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    const BRIEF: &str = "## Purpose\nA tool.\n## Surfaces\n- a: `src/a.rs`\n## Conventions\n- r: example: `src/a.rs`; code: `src/a.rs`\n## How to run it\nrun\n## Rulings\n- 2026-12-05: \"approved\"\n## Known departures\nnone\n";

    struct Fake {
        ask: Option<AskRecord>,
        changed: Vec<String>,
        item: Option<ItemRecord>,
        foreign: usize,
        queue_fails: bool,
        /// The item an earlier run filed under the ruling's title.
        filed: Option<String>,
        landing: Option<String>,
        on_ref: bool,
        other: usize,
        hand_over_fails: bool,
        ruled: Option<String>,
        log: RefCell<Vec<String>>,
    }

    impl Fake {
        fn answered() -> Fake {
            Fake {
                ask: Some(AskRecord {
                    state: "ANSWERED".into(),
                    closed_by: "operator".into(),
                    quote: "take your defaults".into(),
                    channel: "pane".into(),
                }),
                changed: vec![BRIEF_PATH.into()],
                item: Some(ItemRecord {
                    repo: "demo".into(),
                    state: "READY".into(),
                    held_by: None,
                    holds: Vec::new(),
                }),
                foreign: 0,
                queue_fails: false,
                filed: None,
                landing: Some(BRIEF.replace("A tool.", "An old tool.")),
                on_ref: false,
                other: 0,
                hand_over_fails: false,
                ruled: None,
                log: RefCell::default(),
            }
        }
        fn with(mut self, state: &str, by: &str) -> Fake {
            self.ask = Some(AskRecord {
                state: state.into(),
                closed_by: by.into(),
                quote: "words".into(),
                channel: "pane".into(),
            });
            self
        }
        fn item_in(mut self, state: &str, held_by: Option<&str>) -> Fake {
            let item = self.item.as_mut().unwrap();
            item.state = state.into();
            item.held_by = held_by.map(String::from);
            self
        }
        fn closed_on(mut self, channel: &str) -> Fake {
            self.ask.as_mut().unwrap().channel = channel.into();
            self
        }
    }

    impl Ports for Fake {
        fn ask(&self, _: &str) -> Result<Option<AskRecord>, String> {
            Ok(self.ask.clone())
        }
        fn operator(&self) -> Result<String, String> {
            Ok("operator".into())
        }
        fn exists_at_landing_ref(&self, path: &str) -> bool {
            path == "src/a.rs"
        }
        fn item(&self, _: &str) -> Result<Option<ItemRecord>, String> {
            Ok(self.item.clone())
        }
        fn foreign_commits(&self, _: &str) -> Result<usize, String> {
            Ok(self.foreign)
        }
        fn checked_out(&self, _: &str) -> Result<Option<String>, String> {
            Ok(None)
        }
        fn draft(&self, _: &str, message: &str) -> Result<Draft, String> {
            self.log.borrow_mut().push(format!("draft {message}"));
            Ok(Draft {
                commit: "c1".into(),
                base: "b0".into(),
                changed: self.changed.clone(),
            })
        }
        fn publish(&self, item: &str, _: &Draft) -> Result<String, String> {
            self.log.borrow_mut().push(format!("publish {item}"));
            Ok(format!("spira/{item}"))
        }
        fn land(&self, branch: &str) -> Result<(), String> {
            self.log.borrow_mut().push(format!("land {branch}"));
            if self.queue_fails {
                return Err("queue submit: failed the gate".into());
            }
            Ok(())
        }
    }

    impl OwnItem for Fake {
        fn current_brief(&self) -> Result<Option<String>, String> {
            Ok(self.landing.clone())
        }
        fn filed_as(&self, _: &str, _: &str) -> Result<Option<String>, String> {
            Ok(self.filed.clone())
        }
        fn file_own_item(&self, repo: &str, title: &str, _: &str) -> Result<String, String> {
            self.log.borrow_mut().push(format!("file {repo} {title}"));
            Ok("sp-i".into())
        }
        fn on_landing_ref(&self, _: &str) -> Result<bool, String> {
            Ok(self.on_ref)
        }
        fn ruled_brief(&self, _: &str, _: &str) -> Result<Option<String>, String> {
            Ok(self.ruled.clone())
        }
        fn hold_own(&self, item: &str, _: &str) -> Result<(), String> {
            self.log.borrow_mut().push(format!("hold {item}"));
            Ok(())
        }
        fn release_own(&self, item: &str) -> Result<(), String> {
            self.log.borrow_mut().push(format!("release {item}"));
            Ok(())
        }
        fn other_work(&self, _: &str) -> Result<usize, String> {
            Ok(self.other)
        }
        fn hand_over(&self, item: &str, tip: &str) -> Result<(), String> {
            self.log.borrow_mut().push(format!("submit {item} {tip}"));
            if self.hand_over_fails {
                return Err("spira-lc is not answering".into());
            }
            Ok(())
        }
    }

    fn rule(f: &Fake, brief: &str) -> Result<Ruled, Failure> {
        run(f, "demo", "sp-a", brief)
    }

    /// The door `depart` commits through, onto the item it filed to carry the entry.
    fn on_item(f: &Fake) -> Result<String, Failure> {
        commit(f, "demo", "sp-i", BRIEF, "steward: a ruling")
    }

    fn submitted() -> Ruled {
        Ruled::Submitted {
            item: "sp-i".into(),
            branch: "spira/sp-i".into(),
            kept: Vec::new(),
        }
    }

    fn refused(f: &Fake, brief: &str) -> Refused {
        match rule(f, brief) {
            Err(Failure::Refused(r)) => r,
            other => panic!(
                "expected a refusal, got {:?}",
                other.map_err(|e| e.to_string())
            ),
        }
    }

    /// Nothing filed, submitted, committed on a branch or landed.
    fn untouched(f: &Fake) -> bool {
        f.log.borrow().iter().all(|l| l.starts_with("draft "))
    }

    #[test_id(t73iykx)]
    #[test]
    fn an_unanswered_ask_is_refused_naming_its_exit_and_nothing_is_committed() {
        for state in ["OPEN", "WITHDRAWN", "DEFAULT_TAKEN"] {
            let f = Fake::answered().with(state, "operator");
            let r = refused(&f, BRIEF);
            assert_eq!(
                r,
                Refused::Unanswered {
                    ask: "sp-a".into(),
                    state: state.into()
                }
            );
            assert!(
                r.to_string()
                    .contains("steward rule <repo> --ask sp-a --brief-file"),
                "{r}"
            );
            assert!(
                r.to_string().contains("pane or by mail")
                    && r.to_string()
                        .contains("resolve --ask <ask-id> --chat-answer"),
                "{r}"
            );
            assert!(f.log.borrow().is_empty());
        }
    }

    #[test_id(tud1o8j)]
    #[test]
    fn an_answer_given_in_chat_and_recorded_by_a_session_commits_naming_both_then_lands() {
        let mut f = Fake::answered()
            .with("ANSWERED", "claude")
            .closed_on("chat");
        f.ask.as_mut().unwrap().quote = "yes, this new brief is good. approved.".into();
        assert_eq!(rule(&f, BRIEF).map_err(|e| e.to_string()), Ok(submitted()));
        let log = f.log.borrow();
        for part in [
            "Ask: sp-a",
            "\"yes, this new brief is good. approved.\"",
            "in chat",
            "claude",
        ] {
            assert!(log[0].contains(part), "{part}: {log:?}");
        }
        assert_eq!(log.last().unwrap(), "land spira/sp-i");
    }

    #[test_id(tbti67n)]
    #[test]
    fn a_session_s_close_is_a_ruling_only_as_an_answer_from_chat() {
        for channel in ["pane", "mail", ""] {
            let f = Fake::answered()
                .with("ANSWERED", "claude")
                .closed_on(channel);
            assert!(
                matches!(refused(&f, BRIEF), Refused::NotTheOperator { .. }),
                "{channel:?}"
            );
            assert!(f.log.borrow().is_empty());
        }
        let f = Fake::answered()
            .with("WITHDRAWN", "claude")
            .closed_on("chat");
        assert!(matches!(refused(&f, BRIEF), Refused::Unanswered { .. }));
        assert!(f.log.borrow().is_empty());
    }

    #[test_id(tu24ywi)]
    #[test]
    fn an_ask_closed_by_anyone_but_the_operator_is_refused() {
        let f = Fake::answered().with("ANSWERED", "concierge");
        let r = refused(&f, BRIEF);
        assert!(
            matches!(r, Refused::NotTheOperator { .. }) && r.to_string().contains("Exit:"),
            "{r}"
        );
        assert!(f.log.borrow().is_empty());
    }

    #[test_id(tzmbbcu)]
    #[test]
    fn a_missing_ask_is_refused() {
        let f = Fake {
            ask: None,
            ..Fake::answered()
        };
        assert!(matches!(refused(&f, BRIEF), Refused::NoSuchAsk(_)));
    }

    #[test_id(tefl6ko)]
    #[test]
    fn a_brief_that_fails_the_check_is_refused_with_its_faults() {
        let f = Fake::answered();
        let r = refused(&f, &BRIEF.replace("## Purpose\nA tool.\n", ""));
        assert!(
            r.to_string().contains("Purpose: the section is missing")
                && r.to_string().contains("Exit:"),
            "{r}"
        );
        assert!(f.log.borrow().is_empty());
    }

    #[test_id(tc28ptv)]
    #[test]
    fn a_change_to_any_other_path_is_refused_and_nothing_is_filed_or_committed() {
        let f = Fake {
            changed: vec![BRIEF_PATH.into(), "src/a.rs".into()],
            ..Fake::answered()
        };
        assert_eq!(
            refused(&f, BRIEF),
            Refused::OtherPaths(vec!["src/a.rs".into()])
        );
        assert!(untouched(&f), "{:?}", f.log.borrow());
    }

    #[test_id(tfgnq04)]
    #[test]
    fn an_answered_ask_files_an_item_submits_it_before_its_branch_holds_the_commit_then_lands() {
        let f = Fake::answered();
        assert_eq!(rule(&f, BRIEF).ok(), Some(submitted()));
        let log = f.log.borrow();
        assert!(
            log[0].starts_with("draft steward:")
                && log[0].contains("sp-a")
                && log[0].contains("\"take your defaults\""),
            "{log:?}"
        );
        assert_eq!(
            log[1..],
            [
                format!("file demo {}", title("demo", "sp-a")),
                "submit sp-i c1".into(),
                "publish sp-i".into(),
                "land spira/sp-i".into()
            ]
        );
    }

    #[test_id(t613dy2)]
    #[test]
    fn a_second_run_lands_the_item_already_filed_and_files_no_other() {
        let f = Fake {
            filed: Some("sp-i".into()),
            ..Fake::answered().item_in("SUBMITTED", None)
        };
        assert_eq!(rule(&f, BRIEF).ok(), Some(submitted()));
        let log = f.log.borrow();
        assert!(
            !log.iter().any(|l| l.starts_with("file ")) && log.contains(&"land spira/sp-i".into()),
            "{log:?}"
        );
    }

    #[test_id(trt9v86)]
    #[test]
    fn a_ruling_already_landed_is_said_so_and_a_different_brief_for_its_ask_is_refused() {
        let landed = |state: &str, on_ref: bool| Fake {
            filed: Some("sp-i".into()),
            landing: Some(BRIEF.to_string()),
            on_ref,
            ..Fake::answered().item_in(state, None)
        };
        for f in [landed("LANDED", false), landed("CERTIFIED", true)] {
            assert!(matches!(rule(&f, BRIEF), Ok(Ruled::Already { .. })));
            assert!(f.log.borrow().is_empty());
            let r = refused(&f, &BRIEF.replace("A tool.", "Another."));
            assert!(
                matches!(r, Refused::AlreadyRuled { .. }) && r.to_string().contains("Exit:"),
                "{r}"
            );
        }
    }

    #[test_id(t3a56fo)]
    #[test]
    fn a_failed_hand_over_holds_the_item_and_the_next_run_releases_it() {
        let f = Fake {
            hand_over_fails: true,
            ..Fake::answered()
        };
        assert!(matches!(rule(&f, BRIEF), Err(Failure::NotLanded { .. })));
        assert_eq!(f.log.borrow().last().unwrap(), "hold sp-i");

        let mut again = Fake {
            filed: Some("sp-i".into()),
            ..Fake::answered().item_in("READY", None)
        };
        again.item.as_mut().unwrap().holds = vec!["manual".into()];
        assert_eq!(rule(&again, BRIEF).ok(), Some(submitted()));
        assert!(again.log.borrow().contains(&"release sp-i".into()));

        let past = Fake {
            filed: Some("sp-i".into()),
            hand_over_fails: true,
            ..Fake::answered().item_in("SUBMITTED", None)
        };
        assert!(matches!(rule(&past, BRIEF), Err(Failure::NotLanded { .. })));
        let log = past.log.borrow();
        assert!(!log.iter().any(|l| l.starts_with("hold ")), "{log:?}");
    }

    #[test_id(tn9h30f)]
    #[test]
    fn a_ruling_in_delivery_or_landed_is_judged_against_its_own_commit() {
        let later = BRIEF.replace("A tool.", "Ruled since on another ask.");
        for state in ["IN_DELIVERY", "LANDED"] {
            let f = Fake {
                filed: Some("sp-i".into()),
                landing: Some(later.clone()),
                ruled: Some(BRIEF.to_string()),
                ..Fake::answered().item_in(state, None)
            };
            assert!(
                matches!(rule(&f, BRIEF), Ok(Ruled::Already { .. })),
                "{state}"
            );
            let r = refused(&f, &BRIEF.replace("A tool.", "Another."));
            assert!(matches!(r, Refused::AlreadyRuled { .. }), "{state}: {r}");
        }
    }

    #[test_id(tge6unb)]
    #[test]
    fn a_brief_that_only_strikes_a_departure_is_refused_saying_a_ruling_keeps_it() {
        let landing = BRIEF.replace("\nnone\n", "\n- the old page, sp-abc12\n");
        let f = Fake {
            landing: Some(landing),
            changed: Vec::new(),
            ..Fake::answered()
        };
        let r = refused(&f, BRIEF).to_string();
        assert!(
            r.contains("the old page, sp-abc12") && r.contains("Exit:"),
            "{r}"
        );
        assert!(untouched(&f), "{r}");
    }

    #[test_id(tdrixhl)]
    #[test]
    fn the_filed_item_in_a_state_that_cannot_take_the_ruling_is_refused_with_its_exit() {
        let resumed = |state: &str, held: Option<&str>| Fake {
            filed: Some("sp-i".into()),
            ..Fake::answered().item_in(state, held)
        };
        let mut on_hold = resumed("SUBMITTED", None);
        on_hold.item.as_mut().unwrap().holds = vec!["manual".into()];
        let cases = [
            resumed("WORKING", None),
            resumed("READY", Some("dwarf-1")),
            resumed("DROPPED", None),
            on_hold,
            Fake {
                other: 1,
                ..resumed("REWORK", None)
            },
            Fake {
                item: None,
                ..resumed("READY", None)
            },
        ];
        for f in cases {
            let r = refused(&f, BRIEF).to_string();
            assert!(r.contains("sp-i") && r.contains("Exit:"), "{r}");
            assert!(untouched(&f), "{r}");
        }
    }

    #[test_id(tkvpcej)]
    #[test]
    fn an_item_that_is_not_an_open_unheld_item_of_the_repository_is_refused_with_its_exit() {
        let missing = Fake {
            item: None,
            ..Fake::answered()
        };
        let mut elsewhere = Fake::answered();
        elsewhere.item.as_mut().unwrap().repo = "other".into();
        let mut on_hold = Fake::answered();
        on_hold.item.as_mut().unwrap().holds = vec!["manual".into()];
        let mut cases = vec![missing, elsewhere, on_hold];
        for state in ["WORKING", "SUBMITTED", "CERTIFIED", "IN_DELIVERY"] {
            cases.push(Fake::answered().item_in(state, None));
        }
        for state in ["READY", "REWORK"] {
            cases.push(Fake::answered().item_in(state, Some("dwarf-1")));
        }
        for f in cases {
            let r = on_item(&f).map_err(|e| e.to_string()).unwrap_err();
            assert!(r.contains("sp-i") && r.contains("Exit:"), "{r}");
            assert!(f.log.borrow().is_empty(), "{r}");
        }
        assert!(on_item(&Fake::answered().item_in("REWORK", None)).is_ok());
    }

    #[test_id(t9x75in)]
    #[test]
    fn an_item_branch_holding_other_commits_is_refused_and_nothing_is_committed() {
        let f = Fake {
            foreign: 2,
            ..Fake::answered()
        };
        let r = on_item(&f).map_err(|e| e.to_string()).unwrap_err();
        assert!(
            r.contains("spira/sp-i") && r.contains("2 commit") && r.contains("Exit:"),
            "{r}"
        );
        assert!(f.log.borrow().is_empty());
    }

    #[test_id(traraxp)]
    #[test]
    fn a_queue_failure_keeps_the_item_and_says_how_to_run_it_again() {
        let f = Fake {
            queue_fails: true,
            ..Fake::answered()
        };
        let Err(failure) = rule(&f, BRIEF) else {
            panic!("expected the queue failure")
        };
        assert_eq!(failure.exit(), CANNOT_TELL);
        let said = failure.to_string();
        assert!(
            said.contains("failed the gate")
                && said.contains("`steward rule demo --ask sp-a --brief-file <path>`"),
            "{said}"
        );
    }

    #[test_id(tyiibrp)]
    #[test]
    fn the_item_row_names_its_repository_state_and_live_holder() {
        let row =
            |extra: &str| format!(r#"[{{"bead_id":"sp-i","state":"READY","repo":"demo"{extra}}}]"#);
        let held = |extra: &str| {
            parse_item(&row(extra), "sp-i", 100)
                .unwrap()
                .unwrap()
                .held_by
        };
        assert_eq!(held(""), None);
        assert_eq!(held(r#","holder":"d","lease_until":99"#), None);
        assert_eq!(
            held(r#","holder":"d","lease_until":101"#).as_deref(),
            Some("d")
        );
        assert_eq!(held(r#","holder":"d""#).as_deref(), Some("d"));
        assert_eq!(
            held(r#","takeover":{"by":"concierge","owner":"s"}"#).as_deref(),
            Some("concierge")
        );
        let item = parse_item(&row(""), "sp-i", 100).unwrap().unwrap();
        assert_eq!((item.repo.as_str(), item.state.as_str()), ("demo", "READY"));
        assert_eq!(parse_item("[]", "sp-i", 100), Ok(None));
        assert!(parse_item("nope", "sp-i", 100).is_err());
    }

    #[test_id(tq2a6hn)]
    #[test]
    fn an_amendment_the_operator_accepted_is_committed_and_lands_and_its_brief_passes_the_check() {
        let stale = BRIEF.replace("src/a.rs", "src/old.rs");
        let renames = [("src/old.rs".to_string(), "src/a.rs".to_string())];
        let exists = |p: &str| p == "src/a.rs";
        assert!(
            !brief::check(&stale, &exists).is_empty(),
            "the brief has a broken pointer"
        );
        let amendments = spira_config::upkeep::broken_pointers(&stale, &exists, &renames);
        let proposed = amendments[0]
            .text
            .clone()
            .expect("a rename carries its text");
        let f = Fake::answered();
        assert!(rule(&f, &proposed).is_ok());
        assert!(brief::check(&proposed, &exists).is_empty());
        assert!(
            f.log.borrow().iter().any(|l| l == "land spira/sp-i"),
            "{:?}",
            f.log
        );
        let refused_stale = rule(&f, &stale);
        assert!(
            refused_stale.is_err(),
            "a brief with the broken pointer is not committed"
        );
    }

    #[test_id(tsjb4bc)]
    #[test]
    fn show_ask_json_is_read_as_the_record() {
        let r = parse_ask(r#"{"ask_id":"sp-a","state":"ANSWERED","closed_by":"operator","quote":"yes","channel":"chat"}"#).unwrap();
        assert_eq!(
            r,
            AskRecord {
                state: "ANSWERED".into(),
                closed_by: "operator".into(),
                quote: "yes".into(),
                channel: "chat".into()
            }
        );
        assert!(parse_ask("nope").is_err());
    }
}
