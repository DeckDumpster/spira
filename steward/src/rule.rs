//! `steward rule`: a new brief lands only as a commit that quotes the operator's recorded answer.
//! He records it himself, or a session records the words he gave in chat (channel `chat`).

use crate::brief;
use crate::BRIEF_PATH;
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

pub struct Prepared {
    pub branch: String,
    pub changed: Vec<String>,
}

pub trait Ports {
    fn ask(&self, id: &str) -> Result<Option<AskRecord>, String>;
    fn operator(&self) -> Result<String, String>;
    fn exists_at_landing_ref(&self, path: &str) -> bool;
    /// Commits `brief` as `.spira/product.md` on a new branch off the landing ref; reports every path that commit changes.
    fn prepare(&self, ask: &str, brief: &str, message: &str) -> Result<Prepared, String>;
    fn discard(&self, branch: &str);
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
    BriefFails(Vec<String>),
    OtherPaths(Vec<String>),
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
}

impl Failure {
    pub fn exit(&self) -> i32 {
        match self {
            Failure::Refused(_) => REFUSED,
            Failure::CannotTell(_) => CANNOT_TELL,
        }
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Failure::Refused(r) => r.fmt(f),
            Failure::CannotTell(e) => write!(f, "cannot tell: {e}"),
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

/// The branch the ruling's commit is on, handed to the queue.
pub fn run(p: &dyn Ports, ask: &str, brief_text: &str) -> Result<String, Failure> {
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
    let faults = brief::check(brief_text, &|path| {
        path == BRIEF_PATH || p.exists_at_landing_ref(path)
    });
    if !faults.is_empty() {
        return Err(Failure::Refused(Refused::BriefFails(
            faults.iter().map(|f| f.to_string()).collect(),
        )));
    }
    let prepared = p
        .prepare(ask, brief_text, &message(ask, &operator, &record))
        .map_err(Failure::CannotTell)?;
    if prepared.changed != [BRIEF_PATH] {
        p.discard(&prepared.branch);
        return Err(Failure::Refused(Refused::OtherPaths(
            prepared
                .changed
                .into_iter()
                .filter(|c| c != BRIEF_PATH)
                .collect(),
        )));
    }
    p.land(&prepared.branch).map_err(Failure::CannotTell)?;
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
        fn prepare(&self, _: &str, _: &str, message: &str) -> Result<Prepared, String> {
            self.log.borrow_mut().push(format!("prepare {message}"));
            Ok(Prepared {
                branch: "spira/steward-sp-a".into(),
                changed: self.changed.clone(),
            })
        }
        fn discard(&self, branch: &str) {
            self.log.borrow_mut().push(format!("discard {branch}"));
        }
        fn land(&self, branch: &str) -> Result<(), String> {
            self.log.borrow_mut().push(format!("land {branch}"));
            Ok(())
        }
    }

    fn refused(f: &Fake, brief: &str) -> Refused {
        match run(f, "sp-a", brief) {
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
        assert_eq!(
            run(&f, "sp-a", BRIEF).map_err(|e| e.to_string()),
            Ok("spira/steward-sp-a".to_string())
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
        assert_eq!(log[1], "land spira/steward-sp-a");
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
        assert_eq!(f.log.borrow().last().unwrap(), "discard spira/steward-sp-a");
    }

    #[test_id(t9nqskn)]
    #[test]
    fn an_answered_ask_commits_once_quoting_the_ask_and_the_words_then_lands() {
        let f = Fake::answered();
        assert_eq!(
            run(&f, "sp-a", BRIEF).ok().as_deref(),
            Some("spira/steward-sp-a")
        );
        let log = f.log.borrow();
        assert_eq!(log.len(), 2, "{log:?}");
        assert!(
            log[0].starts_with("prepare steward:")
                && log[0].contains("sp-a")
                && log[0].contains("\"take your defaults\""),
            "{log:?}"
        );
        assert_eq!(log[1], "land spira/steward-sp-a");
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
