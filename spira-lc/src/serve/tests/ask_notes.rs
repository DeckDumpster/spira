use super::*;

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

use drafts::notes::Notebook;

/// The content plane's notes, readable as `show --json` gives them.
#[derive(Default)]
struct Planning {
    books: RefCell<BTreeMap<String, Notebook>>,
    /// Writes to refuse before the next one is applied.
    refuse: Cell<u32>,
    /// Writes to apply and then answer as failed.
    lose_answer: Cell<u32>,
    reads: Cell<usize>,
    write_statements: Cell<usize>,
}

/// The content store's SQL as the notes see it: one `issues` row for each book, every statement
/// counted as `spira.content.queries` counts it.
struct Rows<'a>(&'a Planning);

impl crate::content_sql::Sql for Rows<'_> {
    fn rows(&self, sql: &str) -> Result<Vec<serde_json::Value>, crate::content_sql::Failure> {
        self.0.reads.set(self.0.reads.get() + 1);
        let named = |from: &str| {
            let at = sql.find(from)? + from.len();
            Some(sql[at..].split('\'').next()?.to_string())
        };
        let Some(id) = named("id = '").or_else(|| named("id IN ('")) else {
            return Ok(Vec::new());
        };
        let book = self.0.book(&id);
        Ok(vec![serde_json::json!({
            "id": id,
            "notes": book.notes,
            "metadata": serde_json::Value::Object(book.metadata).to_string(),
        })])
    }
}

impl Planning {
    fn notes(&self, id: &str) -> String {
        self.book(id).notes
    }

    fn book(&self, id: &str) -> Notebook {
        self.books.borrow().get(id).cloned().unwrap_or_default()
    }
}

impl crate::composed::Content for Planning {
    fn read(&self, args: &[String]) -> Result<String, crate::composed::ReadError> {
        crate::content_sql::answer(&Rows(self), "`spira`", args)
            .map_err(crate::composed::ReadError::from)
    }
    fn write(&self, args: &[&str]) -> Result<String, String> {
        let argv: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        assert!(
            crate::content_write::Mutation::of(&argv, None).is_some(),
            "not a write the service applies: {argv:?}"
        );
        let script = crate::content_write::Mutation::of(&argv, None).map(|m| m.script("`spira`"));
        let sent = script.map_or(0, |s| s.len());
        self.write_statements
            .set(self.write_statements.get() + sent);
        if self.refuse.get() > 0 {
            self.refuse.set(self.refuse.get() - 1);
            return Err("the content store is down".into());
        }
        self.books
            .borrow_mut()
            .entry(argv[1].clone())
            .or_default()
            .call(args, None);
        if self.lose_answer.get() > 0 {
            self.lose_answer.set(self.lose_answer.get() - 1);
            return Err("the answer was lost".into());
        }
        Ok(String::new())
    }
    fn write_stdin(
        &self,
        args: &[String],
        _: Option<&str>,
    ) -> Result<String, crate::content_sql::Failure> {
        panic!("unexpected write {args:?}")
    }
    fn delete(&self, _: &[String]) -> Result<(), String> {
        Ok(())
    }
    fn row_prefix(&self) -> Result<String, String> {
        Ok("sp".into())
    }
    fn ask_label(&self) -> Result<String, String> {
        // literal-ok: test fixture label
        Ok("needs-ryan".into())
    }
    fn registry(&self) -> spira_config::repos::Registry {
        Default::default()
    }
}

const WORDS: &str = "record it as a departure,\nand say why";

fn asked(work: Option<&str>) -> (World, Planning) {
    let w = World::new();
    filed(&w, "sp-w");
    w.file("sp-q", "decision", None, &[]);
    let mut argv = vec!["create-ask", "sp-q"];
    if let Some(work) = work {
        argv.extend(["--work-bead", work]);
    }
    w.ok(&argv);
    (w, Planning::default())
}

fn close(w: &World, c: &Planning, exit: &str, more: &[&str]) -> i32 {
    let mut argv = vec![
        "close-ask",
        "sp-q",
        "--exit",
        exit,
        "--quote",
        WORDS,
        "--actor",
        "operator",
    ];
    argv.extend(more);
    over(w, c, &argv, None).0
}

/// What one reconcile pass does: every owed note, one call each.
fn pass(w: &World, c: &Planning) -> Vec<String> {
    let owed: Vec<String> =
        serde_json::from_str(&w.lc(&["list-ask-notes-owed"]).1).expect("the owed list");
    for id in &owed {
        over(w, c, &["note-ask-answer", id], None);
    }
    owed
}

fn answers(c: &Planning) -> usize {
    c.notes("sp-w").matches("Answer to ask sp-q ").count()
}

#[test_id(t1en63r)]
#[test]
fn a_chat_answer_is_on_the_items_notes_with_the_ask_id_and_the_words() {
    let (w, c) = asked(Some("sp-w"));
    assert_eq!(close(&w, &c, "answered", &["--channel", "chat"]), 0);
    let notes = c.notes("sp-w");
    for said in ["sp-q", WORDS, "operator", "by chat, 2", "Z:\n"] {
        assert!(notes.contains(said), "{said}: {notes:?}");
    }
}

#[test_id(tbdohj1)]
#[test]
fn a_mail_answer_is_on_the_items_notes_with_the_ask_id_and_the_words() {
    let (w, c) = asked(Some("sp-w"));
    let more = ["--channel", "mail", "--message-id", "m-1@spira"];
    assert_eq!(close(&w, &c, "answered", &more), 0);
    let notes = c.notes("sp-w");
    for said in ["sp-q", WORDS, "operator", "mail"] {
        assert!(notes.contains(said), "{said}: {notes:?}");
    }
}

#[test_id(tagju6y)]
#[test]
fn a_note_whose_write_failed_is_written_by_the_next_pass_and_only_once() {
    let (w, c) = asked(Some("sp-w"));
    c.refuse.set(1);
    assert_eq!(close(&w, &c, "answered", &["--channel", "chat"]), 0);
    assert_eq!(c.notes("sp-w"), "");

    assert_eq!(pass(&w, &c), ["sp-q"]);
    assert!(c.notes("sp-w").contains(WORDS));
    assert!(pass(&w, &c).is_empty());
    assert_ne!(close(&w, &c, "answered", &["--channel", "chat"]), 0);
    over(&w, &c, &["note-ask-answer", "sp-q"], None);
    assert_eq!(answers(&c), 1, "{}", c.notes("sp-w"));
}

#[test_id(tf23cvs)]
#[test]
fn a_note_written_but_never_settled_is_not_written_again() {
    let (w, c) = asked(Some("sp-w"));
    c.lose_answer.set(1);
    assert_eq!(close(&w, &c, "answered", &["--channel", "chat"]), 0);

    assert_eq!(pass(&w, &c), ["sp-q"]);
    assert!(pass(&w, &c).is_empty());
    assert_eq!(answers(&c), 1, "{}", c.notes("sp-w"));
}

#[test_id(tibu4lb)]
#[test]
fn an_ask_closed_without_an_answer_or_naming_no_item_writes_no_note() {
    for (work, exit, more) in [
        (Some("sp-w"), "default", &[][..]),
        (Some("sp-w"), "withdrawn", &[]),
        (None, "answered", &["--channel", "chat"]),
    ] {
        let (w, c) = asked(work);
        assert_eq!(close(&w, &c, exit, more), 0, "{exit}");
        assert!(pass(&w, &c).is_empty(), "{exit}");
        over(&w, &c, &["note-ask-answer", "sp-q"], None);
        assert!(c.books.borrow().is_empty(), "{exit}: {:?}", c.books);
    }
}

#[test_id(tygo0ib)]
#[test]
fn a_session_note_quoting_the_header_does_not_stand_in_for_the_answer() {
    let (w, c) = asked(Some("sp-w"));
    let quoted = "Answer to ask sp-q from operator by chat:";
    c.books
        .borrow_mut()
        .insert("sp-w".into(), Notebook::session(&[quoted]));
    assert_eq!(close(&w, &c, "answered", &["--channel", "chat"]), 0);
    assert!(c.notes("sp-w").contains(WORDS), "{}", c.notes("sp-w"));
    let record = c.book("sp-w").metadata["note_writers"].to_string();
    assert!(record.contains(":ask-answer;"), "{record}");
}

fn statements(c: &Planning) -> (usize, usize) {
    (c.reads.get(), c.write_statements.get())
}

#[test_id(t8jhzfp)]
#[test]
fn an_owed_answer_not_yet_noted_costs_one_read_and_one_note_write() {
    let (w, c) = asked(Some("sp-w"));
    c.refuse.set(1);
    assert_eq!(close(&w, &c, "answered", &["--channel", "chat"]), 0);
    c.reads.set(0);
    c.write_statements.set(0);
    assert_eq!(over(&w, &c, &["note-ask-answer", "sp-q"], None).0, 0);
    let one_note = crate::content_write::Mutation::of(
        &["note", "sp-w", "x", "--writer", "ask-answer"].map(String::from),
        None,
    )
    .expect("a served write")
    .script("`spira`")
    .len();
    assert_eq!(statements(&c), (1, one_note));
}

#[test_id(txped8i)]
#[test]
fn an_owed_answer_already_noted_costs_one_read_and_no_write() {
    let (w, c) = asked(Some("sp-w"));
    c.lose_answer.set(1);
    assert_eq!(close(&w, &c, "answered", &["--channel", "chat"]), 0);
    c.reads.set(0);
    c.write_statements.set(0);
    assert_eq!(over(&w, &c, &["note-ask-answer", "sp-q"], None).0, 0);
    assert_eq!(statements(&c), (1, 0));
}

#[test_id(th4j7u9)]
#[test]
fn an_ask_that_is_not_owed_touches_no_content_statement() {
    let (w, c) = asked(Some("sp-w"));
    assert_eq!(close(&w, &c, "answered", &["--channel", "chat"]), 0);
    c.reads.set(0);
    c.write_statements.set(0);
    assert_eq!(over(&w, &c, &["note-ask-answer", "sp-q"], None).0, 0);
    assert_eq!(statements(&c), (0, 0));
}
