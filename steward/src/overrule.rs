//! `steward overrule`: the operator admits a Skuld request's drafts and amendments past its source
//! check, as they stand.

use std::fmt;

use bead::source_check::{Overruled, OVERRULE_PREFIX};

use crate::rule;

const OWN_ACT: &str = "own-act";

/// What the content store holds of a request.
#[derive(Debug, Clone, Default)]
pub struct Content {
    pub notes: String,
    pub metadata: serde_json::Map<String, serde_json::Value>,
}

pub trait Ports: rule::Ports {
    fn content(&self, id: &str) -> Result<Content, String>;
    /// Whether a person is running this at their own terminal, not an agent session.
    fn own_act(&self) -> bool;
    /// Who a session running this is.
    fn session(&self) -> String;
    fn set_metadata(&self, id: &str, key: &str, value: &str) -> Result<(), String>;
    fn note(&self, id: &str, text: &str) -> Result<(), String>;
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
}

#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    EmptyWhy,
    NoAuthority(String),
    NothingHeld(String),
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refused::EmptyWhy => write!(f, "refused: the why is empty. Exit: run `steward overrule <item> \"<why>\"` with the operator's words"),
            Refused::NoAuthority(why) => write!(f, "refused: {why}. Exit: the operator runs it at their own terminal, or pass `--ask <ask-id>` of an ask they answered (`resolve --ask <ask-id> --chat-answer \"<their words>\" --account \"<what you did>\"` records a chat answer), the why quoting the answer"),
            Refused::NothingHeld(item) => write!(f, "refused: the source check holds nothing of {item}, so there is nothing to overrule. Exit: name the Skuld request whose drafts or amendments have no match, or a follow-up it holds"),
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
            Failure::Refused(_) => rule::REFUSED,
            Failure::CannotTell(_) => rule::CANNOT_TELL,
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

/// The drafts side of the request's notes.
fn session_of(item: &str, content: &Content) -> Result<bead::Session, Failure> {
    bead::Session::read(&content.notes, &content.metadata)
        .map_err(|e| Failure::CannotTell(e.why(item)))
}

fn overrule_note(by: &str, authority: &str, why: &str, what: &str) -> String {
    format!(
        "{}{by} ({authority}): \"{why}\"\n{what}",
        bead::HARNESS_OVERRULE_NOTE
    )
}

fn source_note(item: &str, source: &Overruled) -> String {
    let what = format!(
        "overrules the source check of {} draft(s) of {item}\n{}",
        source.judged.len(),
        source.key()
    );
    overrule_note(&source.by, &source.authority, &source.why, &what)
}

/// The notes of source-check overrules of this `why` that were recorded and never noted.
fn unnoted_source_overrules(item: &str, why: &str, content: &Content) -> Vec<String> {
    content
        .metadata
        .iter()
        .filter(|(k, _)| k.starts_with(OVERRULE_PREFIX))
        .filter_map(|(_, v)| Overruled::decode(v.as_str()?))
        .filter(|o| o.why == why)
        .map(|o| source_note(item, &o))
        .filter(|note| !content.notes.contains(note))
        .collect()
}

pub fn run(p: &dyn Ports, request: Request) -> Result<(), Failure> {
    let Request { item, ask, .. } = request;
    let tell = Failure::CannotTell;
    // The note quotes it, on one line.
    let why = one_line(request.why);
    if why.is_empty() {
        return Err(Refused::EmptyWhy.into());
    }
    let authority = authority(p, &why, ask)?;
    let why = why.replace('"', "'");
    let held_by = p.holder(item).map_err(tell)?;
    let item = held_by.as_deref().unwrap_or(item);
    let content = p.content(item).map_err(Failure::CannotTell)?;
    let session = session_of(item, &content)?;
    let held = bead::held(&session, &content.metadata);
    let lacking = bead::source_check::lacking_a_match(&session, &content.metadata);
    let unnoted = unnoted_source_overrules(item, &why, &content);
    if lacking.is_empty() && held.is_empty() && unnoted.is_empty() {
        return Err(Refused::NothingHeld(item.into()).into());
    }
    for note in &unnoted {
        p.note(item, note).map_err(Failure::CannotTell)?;
    }
    if !lacking.is_empty() {
        let source = Overruled {
            judged: lacking,
            why,
            by: authority.by,
            authority: authority.name,
        };
        p.set_metadata(item, &source.key(), &source.encode())
            .and_then(|()| p.note(item, &source_note(item, &source)))
            .map_err(Failure::CannotTell)?;
    }
    p.apply_held(item).map_err(|e| {
        Failure::CannotTell(format!(
            "the overrule is recorded but the held reviews and amendments of {item} were not applied (run the same command again): {e}"
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::real::at_own_terminal;
    use crate::rule::{AskRecord, Draft, ItemRecord, Ports as _};
    use std::cell::{Cell, RefCell};

    /// A Skuld request, with the operator at their terminal.
    struct Fake {
        own: bool,
        content: RefCell<Content>,
        log: RefCell<Vec<String>>,
        note_cut: Cell<bool>,
    }

    impl Fake {
        fn empty() -> Fake {
            Fake {
                own: true,
                content: RefCell::default(),
                log: RefCell::default(),
                note_cut: Cell::new(false),
            }
        }
    }

    impl rule::Ports for Fake {
        fn ask(&self, _: &str) -> Result<Option<AskRecord>, String> {
            Ok(None)
        }
        fn operator(&self) -> Result<String, String> {
            Ok("pat".into())
        }
        fn exists_at_landing_ref(&self, _: &str) -> bool {
            unreachable!("an overrule reads no tree")
        }
        fn item(&self, _: &str) -> Result<Option<ItemRecord>, String> {
            unreachable!("an overrule reads no row")
        }
        fn foreign_commits(&self, _: &str) -> Result<usize, String> {
            unreachable!("an overrule touches no branch")
        }
        fn checked_out(&self, _: &str) -> Result<Option<String>, String> {
            unreachable!("an overrule touches no branch")
        }
        fn draft(&self, _: &str, _: &str) -> Result<Draft, String> {
            unreachable!("an overrule writes no commit")
        }
        fn publish(&self, _: &str, _: &Draft) -> Result<String, String> {
            unreachable!("an overrule writes no commit")
        }
        fn land(&self, _: &str) -> Result<(), String> {
            unreachable!("an overrule lands nothing")
        }
    }

    impl Ports for Fake {
        fn content(&self, _: &str) -> Result<Content, String> {
            Ok(self.content.borrow().clone())
        }
        fn own_act(&self) -> bool {
            self.own
        }
        fn session(&self) -> String {
            "concierge".into()
        }
        fn set_metadata(&self, _: &str, key: &str, value: &str) -> Result<(), String> {
            self.log
                .borrow_mut()
                .push(format!("metadata {key}={value}"));
            let mut content = self.content.borrow_mut();
            content.metadata.insert(key.into(), value.into());
            Ok(())
        }
        fn note(&self, _: &str, text: &str) -> Result<(), String> {
            if self.note_cut.replace(false) {
                return Err("cannot tell: the step overran".into());
            }
            self.log.borrow_mut().push("note".into());
            let mut content = self.content.borrow_mut();
            let mut book = bead::notes::Notebook {
                notes: content.notes.clone(),
                metadata: content.metadata.clone(),
            };
            book.write(bead::steward::OVERRULER, text);
            content.notes = book.notes;
            content.metadata = book.metadata;
            Ok(())
        }
    }

    fn overrule(f: &Fake) -> Result<(), Failure> {
        run(
            f,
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

    /// The session sends draft `A` as `body`.
    fn redraft(f: &Fake, body: &str) {
        let mut content = f.content.borrow_mut();
        let mut book = bead::notes::Notebook {
            notes: content.notes.clone(),
            metadata: content.metadata.clone(),
        };
        book.write(bead::notes::SESSION, &format!("### Draft: A\n\n{body}\n"));
        content.notes = book.notes;
        content.metadata = book.metadata;
    }

    fn one_draft() -> Fake {
        let f = Fake::empty();
        redraft(&f, "body");
        f
    }

    /// Overrules draft `A`, then has a changed one overruled with its note write cut.
    fn overrule_twice_with_the_second_note_cut() -> Fake {
        let f = one_draft();
        assert!(overrule(&f).is_ok());
        redraft(&f, "body changed");
        note_cut_then_run_again(&f);
        f
    }

    fn note_cut_then_run_again(f: &Fake) {
        f.note_cut.set(true);
        let failed = overrule(f).expect_err("the note write was cut");
        assert!(failed.to_string().contains("overran"), "{failed}");
        let again = overrule(f).map_err(|e| e.to_string());
        assert!(again.is_ok(), "{again:?}");
    }

    fn notes(f: &Fake) -> String {
        f.content.borrow().notes.clone()
    }

    fn overrule_notes(f: &Fake) -> usize {
        notes(f).matches(bead::HARNESS_OVERRULE_NOTE).count()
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
            ..one_draft()
        };
        assert!(matches!(refused(&f), Refused::NoAuthority(_)));
        assert!(f.log.borrow().is_empty());
        assert!(f.ask("x").unwrap().is_none());
    }

    #[test_id(tlou26c)]
    #[test]
    fn a_source_check_overrule_whose_note_was_cut_is_noted_by_running_again() {
        let f = one_draft();
        note_cut_then_run_again(&f);
        assert_eq!(overrule_notes(&f), 1, "{}", notes(&f));
        assert!(matches!(refused(&f), Refused::NothingHeld(_)));
    }

    #[test_id(t1usmsk)]
    #[test]
    fn a_second_source_check_overrule_is_noted_though_its_note_was_cut() {
        let f = overrule_twice_with_the_second_note_cut();
        assert_eq!(overrule_notes(&f), 2, "{}", notes(&f));
    }

    #[test_id(txldxdl)]
    #[test]
    fn a_request_the_source_check_holds_nothing_of_is_refused_and_nothing_is_written() {
        let f = Fake::empty();
        let said = refused(&f).to_string();
        assert!(said.contains("sp-i") && said.contains("Exit:"), "{said}");
        assert!(f.log.borrow().is_empty(), "{said}");
    }
}
