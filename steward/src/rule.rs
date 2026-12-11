//! `steward rule`: a new brief lands only as a commit that quotes the operator's recorded answer.
//! He records it himself, or a session records the words he gave in chat (channel `chat`).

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
    /// The tip its work was submitted at.
    pub tip: Option<String>,
    /// Why it is in its state.
    pub reason: Option<String>,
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
        tip: row.tip,
        reason: row.reason,
    }))
}

pub struct Prepared {
    pub branch: String,
    pub commit: String,
    /// Where the branch was before the commit; `None` if the commit created it.
    pub previous: Option<String>,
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
    /// Commits `brief` as `.spira/product.md` on the item's branch off the landing ref; reports every path that commit changes.
    fn prepare(&self, item: &str, brief: &str, message: &str) -> Result<Prepared, String>;
    /// Puts the branch back where it was before `prepare`.
    fn discard(&self, prepared: &Prepared);
    /// Hands the branch to the repository's own landing path (the queue).
    fn land(&self, branch: &str) -> Result<(), String>;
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
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refused::NoSuchAsk(a) => write!(f, "refused: {a} is not an ask in the store. Exit: name the ask the operator answered (`--ask <ask-id>`)"),
            Refused::Unanswered { ask, state } => write!(
                f,
                "refused: ask {ask} is not answered (state {state}), and the brief changes only on the operator's recorded answer. Exit: get his answer on an open ask (a new one if this one is closed): he answers it in the pane or by mail, or, when he answered in chat, record his words with `resolve --ask <ask-id> --chat-answer \"<his words>\" --account \"<what you did>\"`; then run `steward rule <repo> --ask {ask} --item <item-id> --brief-file <path>`, naming that ask"
            ),
            Refused::NotTheOperator { ask, by, operator } => write!(
                f,
                "refused: ask {ask} was closed by {by:?}, not by the operator {operator:?}; only his answer is a ruling. Exit: ask him in a new ask and rule on that one"
            ),
            Refused::NoSuchItem { item, repo } => write!(f, "refused: {item} is not an item of {repo}, and only an item's branch can be certified and landed. Exit: name an open item of {repo} with `--item <item-id>`, filing one for this ruling if none exists"),
            Refused::ItemNotOpen { item, state } => write!(f, "refused: {item} is {state}, not READY or REWORK. Exit: name a READY or REWORK item with `--item <item-id>`, filing one for this ruling if none exists"),
            Refused::ItemHeld { item, by } => write!(f, "refused: {item} is held by a live session ({by}). Exit: run again once that session has ended or released it, or name another item with `--item <item-id>`"),
            Refused::ItemOnHold { item, holds } => write!(f, "refused: {item} carries a hold ({}), and the queue certifies no held item. Exit: clear the hold where it was raised (answer its ask, or `spira-lc unhold`), or name another item with `--item <item-id>`", holds.join(", ")),
            Refused::BranchCheckedOut { item, worktree } => write!(f, "refused: {BRANCH_PREFIX}{item} is checked out at {worktree}, and moving it would leave that tree showing the ruling undone. Exit: run `git -C {worktree} switch --detach` (its uncommitted changes stay), or name another item with `--item <item-id>`"),
            Refused::BranchHasWork { item, repo, commits } => write!(
                f,
                "refused: {BRANCH_PREFIX}{item} has {commits} commit(s) not on the landing ref, and a ruling never replaces another's work. Exit: if they are this ruling from an earlier run, run `queue submit {BRANCH_PREFIX}{item} {repo}`; otherwise name an item whose branch has none with `--item <item-id>`"
            ),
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
        repo: String,
        why: String,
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
            Failure::NotLanded { branch, repo, why } => write!(
                f,
                "cannot tell: {why}\nThe ruling is committed on {branch}, which is left in place. Exit: clear what the queue reports, then run `queue submit {branch} {repo}`"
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

/// The branch the ruling's commit is on, handed to the queue.
pub fn run(
    p: &dyn Ports,
    repo: &str,
    ask: &str,
    item: &str,
    brief_text: &str,
) -> Result<String, Failure> {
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
    commit(p, repo, item, brief_text, &message(ask, &operator, &record))
}

/// The one way a brief change is committed and landed: on `item`'s branch, checked, changing the
/// brief alone, `message` saying whose ruling it is.
pub fn commit(
    p: &dyn Ports,
    repo: &str,
    item: &str,
    brief_text: &str,
    message: &str,
) -> Result<String, Failure> {
    check_item(p, repo, item)?;
    let faults = brief::check(brief_text, &|path| {
        path == BRIEF_PATH || p.exists_at_landing_ref(path)
    });
    if !faults.is_empty() {
        return Err(Failure::Refused(Refused::BriefFails(
            faults.iter().map(|f| f.to_string()).collect(),
        )));
    }
    let prepared = p
        .prepare(item, brief_text, message)
        .map_err(Failure::CannotTell)?;
    if prepared.changed != [BRIEF_PATH] {
        p.discard(&prepared);
        return Err(Failure::Refused(Refused::OtherPaths(
            prepared
                .changed
                .into_iter()
                .filter(|c| c != BRIEF_PATH)
                .collect(),
        )));
    }
    p.land(&prepared.branch).map_err(|why| Failure::NotLanded {
        branch: prepared.branch.clone(),
        repo: repo.into(),
        why,
    })?;
    Ok(prepared.branch)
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
                    tip: None,
                    reason: None,
                }),
                foreign: 0,
                queue_fails: false,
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
        fn prepare(&self, item: &str, _: &str, message: &str) -> Result<Prepared, String> {
            self.log.borrow_mut().push(format!("prepare {message}"));
            Ok(Prepared {
                branch: format!("spira/{item}"),
                commit: "c1".into(),
                previous: None,
                changed: self.changed.clone(),
            })
        }
        fn discard(&self, prepared: &Prepared) {
            self.log
                .borrow_mut()
                .push(format!("discard {}", prepared.branch));
        }
        fn land(&self, branch: &str) -> Result<(), String> {
            self.log.borrow_mut().push(format!("land {branch}"));
            if self.queue_fails {
                return Err("queue submit: failed the gate".into());
            }
            Ok(())
        }
    }

    fn rule(f: &Fake, brief: &str) -> Result<String, Failure> {
        run(f, "demo", "sp-a", "sp-i", brief)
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
                    .contains("steward rule <repo> --ask sp-a --item <item-id> --brief-file"),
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
        assert_eq!(
            rule(&f, BRIEF).map_err(|e| e.to_string()),
            Ok("spira/sp-i".to_string())
        );
        let log = f.log.borrow();
        assert_eq!(log.len(), 2, "{log:?}");
        for part in [
            "Ask: sp-a",
            "\"yes, this new brief is good. approved.\"",
            "in chat",
            "claude",
        ] {
            assert!(log[0].contains(part), "{part}: {log:?}");
        }
        assert_eq!(log[1], "land spira/sp-i");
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

    #[test_id(tjt0sjk)]
    #[test]
    fn a_change_to_any_other_path_is_refused_and_the_branch_discarded() {
        let f = Fake {
            changed: vec![BRIEF_PATH.into(), "src/a.rs".into()],
            ..Fake::answered()
        };
        assert_eq!(
            refused(&f, BRIEF),
            Refused::OtherPaths(vec!["src/a.rs".into()])
        );
        assert_eq!(f.log.borrow().last().unwrap(), "discard spira/sp-i");
    }

    #[test_id(t9nqskn)]
    #[test]
    fn an_answered_ask_commits_once_quoting_the_ask_and_the_words_then_lands() {
        let f = Fake::answered();
        assert_eq!(rule(&f, BRIEF).ok().as_deref(), Some("spira/sp-i"));
        let log = f.log.borrow();
        assert_eq!(log.len(), 2, "{log:?}");
        assert!(
            log[0].starts_with("prepare steward:")
                && log[0].contains("sp-a")
                && log[0].contains("\"take your defaults\""),
            "{log:?}"
        );
        assert_eq!(log[1], "land spira/sp-i");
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
            let r = refused(&f, BRIEF).to_string();
            assert!(r.contains("sp-i") && r.contains("Exit:"), "{r}");
            assert!(f.log.borrow().is_empty(), "{r}");
        }
        assert!(rule(&Fake::answered().item_in("REWORK", None), BRIEF).is_ok());
    }

    #[test_id(t9x75in)]
    #[test]
    fn an_item_branch_holding_other_commits_is_refused_and_nothing_is_committed() {
        let f = Fake {
            foreign: 2,
            ..Fake::answered()
        };
        let r = refused(&f, BRIEF).to_string();
        assert!(
            r.contains("spira/sp-i") && r.contains("2 commit") && r.contains("Exit:"),
            "{r}"
        );
        assert!(f.log.borrow().is_empty());
    }

    #[test_id(tdwbted)]
    #[test]
    fn a_queue_failure_keeps_the_branch_and_says_how_to_submit_it_again() {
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
            said.contains("failed the gate") && said.contains("`queue submit spira/sp-i demo`"),
            "{said}"
        );
        assert!(
            !f.log.borrow().iter().any(|l| l.starts_with("discard")),
            "{:?}",
            f.log.borrow()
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
