use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use super::*;
use crate::notes::Notebook;

/// Beads by id; a request is one given a row through `request`.
#[derive(Default)]
struct Fake {
    rows: BTreeMap<String, Row>,
    requests: Vec<String>,
    read: RefCell<BTreeSet<String>>,
}

impl Fake {
    fn request(
        &mut self,
        id: &str,
        state: &str,
        description: &str,
        issue: &str,
        draft_lines: &[(&str, &str)],
    ) {
        let notes: Vec<String> = draft_lines
            .iter()
            .map(|(title, line)| format!("### Draft: {title}\n\n## Build\nx\nDepends: {line}"))
            .collect();
        let notes: Vec<&str> = notes.iter().map(String::as_str).collect();
        let book = Notebook::session(&notes);
        self.requests.push(id.to_string());
        self.rows.insert(
            id.to_string(),
            Row {
                repo: Some("demo".into()),
                external_ref: issue.into(),
                description: description.into(),
                notes: book.notes,
                metadata: book.metadata,
                state: state.into(),
                request: true,
            },
        );
    }

    fn item(&mut self, id: &str) {
        self.rows.insert(
            id.to_string(),
            Row {
                repo: Some("demo".into()),
                ..Row::default()
            },
        );
    }

    fn mark(&mut self, id: &str, kind: DraftMark, title: &str, value: &str) {
        let row = self.rows.get_mut(id).expect("a request");
        row.metadata.insert(draft_key(kind, title), value.into());
    }
}

impl Store for Fake {
    fn redrafts(&self, origin: &str) -> Result<Vec<Link>, String> {
        Ok(self
            .requests
            .iter()
            .map(|id| Link::of(id, &self.rows[id].description))
            .filter(|l| l.origin.as_deref() == Some(origin))
            .collect())
    }
    fn carrying(&self, issue: &str) -> Result<Vec<String>, String> {
        let carrying = self.rows.iter().filter(|(_, r)| r.external_ref == issue);
        Ok(carrying.map(|(id, _)| id.clone()).collect())
    }
    fn row(&self, id: &str) -> Result<Option<Row>, String> {
        self.read.borrow_mut().insert(id.to_string());
        Ok(self.rows.get(id).cloned())
    }
}

const ISSUE: &str = "github:o/r#7";

fn waiting_on(line: &str) -> Fake {
    let mut f = Fake::default();
    f.request("sp-a", "DONE", "brief", "github:o/r#1", &[("A", line)]);
    f
}

fn deps(f: &Fake) -> Deps {
    evaluate("sp-a", f)
        .expect("evaluated")
        .drafts
        .remove("A")
        .expect("the draft names something")
}

fn resolved(f: &Fake, token: &str) -> Vec<String> {
    let d = deps(f);
    d.resolved
        .get(token)
        .unwrap_or_else(|| panic!("{token}: {d:?}"))
        .clone()
}

fn never(f: &Fake) -> String {
    let d = deps(f);
    assert!(d.waits.is_empty() && d.never.len() == 1, "{d:?}");
    d.never[0].why.clone()
}

#[test_id(tpfnry4)]
#[test]
fn a_quoted_title_holds_its_commas_and_quotes_on_a_line_of_every_form() {
    let line = r#"sp-x, draft 2, github:o/r#7 "Add \"x\", and y", sp-req "T", none"#;
    let tokens = split_line(line);
    assert_eq!(tokens.len(), 5, "{tokens:?}");
    assert!(tokens.iter().all(|t| admits(t)), "{tokens:?}");
    assert_eq!(
        token(&tokens[2]),
        Some(Token::Work(Reference {
            target: Target::Issue(ISSUE.into()),
            title: Some("Add \"x\", and y".into())
        }))
    );
    for prose in [
        r#"github:o/r#7 "open"#,
        r#"sp-x "a" and b"#,
        "github:o/r",
        "after the other",
    ] {
        assert!(!admits(prose), "{prose}");
    }
}

#[test_id(tdnclxl)]
#[test]
fn a_reference_to_an_issue_waits_for_every_draft_of_its_requests_and_then_names_their_items() {
    let mut f = waiting_on(ISSUE);
    assert!(deps(&f).waits[0].why.contains("no request"));
    f.request(
        "sp-b",
        "DONE",
        "brief",
        ISSUE,
        &[("One", "none"), ("Two", "none")],
    );
    f.mark("sp-b", DraftMark::Filed, "One", "sp-i1");
    let why = deps(&f).waits[0].why.clone();
    assert!(
        why.contains("sp-b") && why.contains("\"Two\"") && !why.contains("\"One\""),
        "{why}"
    );
    f.mark("sp-b", DraftMark::Filed, "Two", "sp-i2");
    assert_eq!(resolved(&f, ISSUE), ["sp-i1", "sp-i2"]);
}

#[test_id(txouk57)]
#[test]
fn a_reference_with_a_title_waits_only_for_that_draft() {
    let token = r#"sp-b "Two""#;
    let mut f = waiting_on(token);
    f.request(
        "sp-b",
        "DONE",
        "brief",
        ISSUE,
        &[("One", "none"), ("Two", "none")],
    );
    assert!(!deps(&f).waits.is_empty());
    f.mark("sp-b", DraftMark::Filed, "Two", "sp-i2");
    assert_eq!(resolved(&f, token), ["sp-i2"]);
}

#[test_id(t24qmwz)]
#[test]
fn a_bare_request_id_follows_its_redrafts_and_an_item_id_stays_an_item() {
    let mut f = waiting_on("sp-b, sp-item");
    f.item("sp-item");
    f.request("sp-b", "DONE", "brief", "", &[("One", "none")]);
    f.mark("sp-b", DraftMark::Declined, "One", "redrafted as sp-c");
    f.request(
        "sp-c",
        "DONE",
        "Redraft of: sp-b\nRedrafted from: sp-b\n",
        "",
        &[("Again", "none")],
    );
    assert!(!deps(&f).waits.is_empty());
    assert_eq!(resolved(&f, "sp-item"), ["sp-item"]);
    f.mark("sp-c", DraftMark::Filed, "Again", "sp-i3");
    assert_eq!(resolved(&f, "sp-b"), ["sp-i3"]);
}

#[test_id(twgkxl2)]
#[test]
fn a_request_that_ended_dropped_or_superseded_stands_for_nothing() {
    for ended in ["DROPPED", "SUPERSEDED"] {
        let mut f = waiting_on(ISSUE);
        f.request("sp-dup", ended, "brief", ISSUE, &[("Dup", "none")]);
        f.mark("sp-dup", DraftMark::Filed, "Dup", "sp-dupitem");
        let why = never(&f);
        assert!(why.contains(&format!("sp-dup {ended}")), "{why}");
        f.request("sp-b", "DONE", "brief", ISSUE, &[("One", "none")]);
        f.mark("sp-b", DraftMark::Filed, "One", "sp-i1");
        assert_eq!(resolved(&f, ISSUE), ["sp-i1"]);
    }
}

#[test_id(tjsynj8)]
#[test]
fn an_amendment_stands_for_the_item_it_amends_once_it_is_no_longer_held() {
    let mut f = waiting_on("sp-b");
    f.request("sp-b", "DONE", "brief", "", &[]);
    let book = Notebook::session(&["### Amend sp-old: T\n\nevidence"]);
    let row = f.rows.get_mut("sp-b").expect("sp-b");
    (row.notes, row.metadata) = (book.notes, book.metadata);
    f.mark("sp-b", DraftMark::Held, "T", "sp-old");
    assert!(!deps(&f).waits.is_empty());
    f.mark("sp-b", DraftMark::Held, "T", "");
    assert_eq!(resolved(&f, "sp-b"), ["sp-old"]);
}

#[test_id(tt9aig6)]
#[test]
fn a_reference_that_can_never_resolve_says_why() {
    let mut f = waiting_on("sp-b");
    f.request("sp-b", "DONE", "brief", "", &[("One", "none")]);
    f.mark("sp-b", DraftMark::Declined, "One", "a duplicate");
    assert!(never(&f).contains("came to no item"));

    let mut f = waiting_on(r#"sp-b "Other""#);
    f.request("sp-b", "DONE", "brief", "", &[("One", "none")]);
    f.mark("sp-b", DraftMark::Filed, "One", "sp-i1");
    assert!(never(&f).contains("no filed draft titled \"Other\""));

    let mut f = waiting_on("sp-z");
    f.request(
        "sp-z",
        "DONE",
        "Redraft of: sp-a\nRedrafted from: sp-a\n",
        "",
        &[],
    );
    assert!(never(&f).contains("own chain"));
}

#[test_id(tyha659)]
#[test]
fn references_that_lead_back_to_each_other_are_named_from_both_requests() {
    let mut f = waiting_on("sp-b");
    f.request("sp-b", "DONE", "brief", "", &[("B", "github:o/r#1 \"A\"")]);
    for (request, draft) in [("sp-a", "A"), ("sp-b", "B")] {
        let d = evaluate(request, &f)
            .expect("evaluated")
            .drafts
            .remove(draft)
            .expect("deps");
        assert!(d.waits.is_empty(), "{d:?}");
        assert!(
            d.never[0]
                .why
                .contains("sp-a, sp-b lead back to each other"),
            "{d:?}"
        );
    }
}

#[test_id(tc7c9a0)]
#[test]
fn a_draft_that_waits_on_a_loop_it_is_no_part_of_only_waits() {
    let mut f = waiting_on("sp-b \"Free\"");
    f.request(
        "sp-b",
        "DONE",
        "brief",
        "",
        &[("Free", "none"), ("Back", "sp-a")],
    );
    let d = deps(&f);
    assert!(d.never.is_empty() && d.waits.len() == 1, "{d:?}");
}

#[test_id(t5u26vm)]
#[test]
fn done_refuses_what_no_filing_could_follow_and_accepts_the_rest() {
    let mut f = Fake::default();
    f.request("sp-first", "DONE", "brief", "github:o/r#1", &[]);
    f.request("sp-other", "DONE", "brief", "", &[]);
    f.rows.get_mut("sp-other").expect("row").repo = Some("elsewhere".into());
    f.item("sp-item");
    let again = "Redraft of: sp-first\nRedrafted from: sp-first\n";
    f.request("sp-a", "WORKING", again, "", &[]);
    let refused = |line: &str, new_item: bool| {
        let notes = format!("### Draft: A\n\nx\nDepends: {line}");
        let session = Notebook::session(&[&notes]).read();
        done_refusals("sp-a", &session, &|_| new_item, &f).expect("judged")
    };
    for fine in [
        "github:o/r#7",
        "github:o/r#7 \"T\"",
        "sp-item",
        "sp-item, draft 1",
        "none",
    ] {
        assert_eq!(refused(fine, true), Vec::<String>::new(), "{fine}");
    }
    for (line, new_item, why) in [
        ("sp-gone", true, "no such item or Skuld request"),
        ("sp-gone \"T\"", true, "no such Skuld request"),
        ("sp-item \"T\"", true, "no such Skuld request"),
        ("sp-other", true, "another repository"),
        ("github:o/r#1", true, "own issue"),
        ("sp-first", true, "own chain"),
        ("sp-a", true, "own chain"),
        ("github:o/r#7", false, "not filed as a new item"),
    ] {
        let said = refused(line, new_item);
        assert!(
            said.len() == 1 && said[0].contains(line) && said[0].contains(why),
            "{line}: {said:?}"
        );
    }
}

#[test_id(tyqrrgi)]
#[test]
fn resolving_a_line_reads_only_what_it_reaches() {
    let mut f = waiting_on("sp-named");
    f.request("sp-named", "DONE", "brief", "", &[("B", "none")]);
    f.mark("sp-named", DraftMark::Filed, "B", "sp-item");
    f.request("sp-redo", "DONE", "Redraft of: sp-named\n", "", &[]);
    f.request(
        "sp-other",
        "DONE",
        "brief",
        "github:o/r#2",
        &[("C", "none")],
    );
    f.request("sp-again", "DONE", "Redraft of: sp-other\n", "", &[]);

    assert_eq!(deps(&f).resolved["sp-named"], ["sp-item"]);
    assert_eq!(
        *f.read.borrow(),
        BTreeSet::from(["sp-a", "sp-named", "sp-redo"].map(String::from))
    );
}
