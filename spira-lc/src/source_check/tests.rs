use std::cell::RefCell;
use std::collections::BTreeMap;

use ::bead::source_check as sc;

use super::*;
use crate::CANNOT_TELL;
use drafts::{draft_key, DraftMark};

const NOTES: &str = "### Draft: A\n\nfirst draft line\n\n### Draft: B\n\nsecond draft line\n\n";

#[derive(Default)]
struct Fake {
    rows: BTreeMap<String, Row>,
    designs: BTreeMap<String, String>,
    paths: Vec<String>,
    counted: RefCell<Vec<(String, i64)>>,
    /// Each bead's lifecycle state; a bead not named has none.
    states: BTreeMap<String, lifecycle::bead::BeadState>,
}

fn row(title: &str, description: &str, notes: &str) -> Row {
    let mut row = Row {
        title: title.into(),
        description: description.into(),
        notes: String::new(),
        external_ref: String::new(),
        metadata: serde_json::Map::new(),
    };
    session_notes(&mut row, notes.into());
    row
}

/// `notes` as the row's own session wrote them.
fn session_notes(row: &mut Row, notes: String) {
    let record = drafts::notes::entry(0, notes.len(), drafts::notes::SESSION);
    row.metadata
        .insert(drafts::notes::RECORD_KEY.into(), record.into());
    row.notes = notes;
}

impl Fake {
    fn with(mut self, id: &str, r: Row) -> Fake {
        self.rows.insert(id.into(), r);
        self
    }

    /// A request `sp-req` holding `NOTES`, its source described by `description`, and the pass.
    fn pass(description: &str) -> Fake {
        let body = Pass {
            request: "sp-req".into(),
            repo: "spira".into(),
            ready: 100,
            drafts: "ff".into(),
        }
        .body();
        Fake::default()
            .with("sp-req", row("Plan the work", description, NOTES))
            .with("sp-pass", row("Source-check pass: sp-req", &body, ""))
    }
}

impl drafts::depends::Store for Fake {
    fn redrafts(&self, origin: &str) -> Result<Vec<drafts::depends::Link>, String> {
        let links = self.rows.iter();
        Ok(links
            .map(|(id, r)| drafts::depends::Link::of(id, &r.description))
            .filter(|l| l.origin.as_deref() == Some(origin))
            .collect())
    }
    fn carrying(&self, issue: &str) -> Result<Vec<String>, String> {
        let carrying = self.rows.iter().filter(|(_, r)| r.external_ref == issue);
        Ok(carrying.map(|(id, _)| id.clone()).collect())
    }
    fn row(&self, id: &str) -> Result<Option<drafts::depends::Row>, String> {
        Ok(self.rows.get(id).map(|r| drafts::depends::Row {
            repo: Some("spira".into()),
            external_ref: r.external_ref.clone(),
            description: r.description.clone(),
            notes: r.notes.clone(),
            metadata: r.metadata.clone(),
            state: self
                .states
                .get(id)
                .map_or(String::new(), |s| s.as_str().to_string()),
            request: id != "sp-pass",
        }))
    }
}

impl Fake {
    fn content(&self, id: &str, r: &Row) -> serde_json::Value {
        serde_json::json!({"id": id, "title": r.title, "description": r.description})
    }

    fn matching(&self, keep: impl Fn(&Row) -> bool) -> Vec<serde_json::Value> {
        let rows = self.rows.iter().filter(|(_, r)| keep(r));
        rows.map(|(id, r)| self.content(id, r)).collect()
    }
}

impl drafts::plan::Reads for Fake {
    fn item(&self, id: &str) -> Result<serde_json::Value, String> {
        let r = self.rows.get(id).ok_or("no such row")?;
        Ok(self.content(id, r))
    }
    fn drafted_by(&self, request: &str) -> Result<Vec<serde_json::Value>, String> {
        let line = format!("Drafted by Skuld: {request}\n");
        Ok(self.matching(|r| r.description.starts_with(&line)))
    }
    fn children(&self, _: &str) -> Result<Vec<serde_json::Value>, String> {
        Ok(Vec::new())
    }
    fn mentioning(&self, text: &str) -> Result<Vec<serde_json::Value>, String> {
        Ok(self.matching(|r| r.description.contains(text)))
    }
    fn state(&self, id: &str) -> Result<String, String> {
        Ok(self
            .states
            .get(id)
            .map_or("no lifecycle row".to_string(), |s| s.as_str().to_string()))
    }
    fn design(&self, path: &str) -> Result<Option<String>, String> {
        World::design(self, path)
    }
}

impl World for Fake {
    fn plan(&self, request: &str) -> Plan {
        drafts::plan::resolve_request(request, self)
    }
    fn depends(&self, request: &str) -> Result<Report, String> {
        drafts::depends::evaluate(request, self)
    }
    fn row(&self, id: &str) -> Result<Row, String> {
        let r = self.rows.get(id).ok_or("no such row")?;
        Ok(Row {
            metadata: r.metadata.clone(),
            title: r.title.clone(),
            description: r.description.clone(),
            notes: r.notes.clone(),
            external_ref: r.external_ref.clone(),
        })
    }
    fn design(&self, path: &str) -> Result<Option<String>, String> {
        Ok(self.designs.get(path).cloned())
    }
    fn landing_ref(&self, _: &str) -> Result<String, String> {
        Ok("local/main".into())
    }
    fn path_exists(&self, _: &str, path: &str) -> bool {
        self.paths.iter().any(|p| p == path)
    }
    fn set_metadata(&mut self, id: &str, key: &str, value: &str) -> Result<(), String> {
        self.rows
            .get_mut(id)
            .ok_or("no such row")?
            .metadata
            .insert(key.into(), value.into());
        Ok(())
    }
    fn now(&self) -> i64 {
        160
    }
    fn waiting(
        &self,
        id: &str,
    ) -> Result<(Option<lifecycle::bead::BeadState>, Vec<String>), String> {
        Ok((self.states.get(id).copied(), Vec::new()))
    }
    fn count(&mut self, c: &Counted) {
        self.counted
            .borrow_mut()
            .push((c.verdict.into(), c.seconds));
    }
}

fn shown(fake: &Fake) -> String {
    show("sp-pass", None, fake).unwrap()
}

fn say(fake: &mut Fake, args: &[&str], ledger: &str) -> Result<String, (i32, String)> {
    let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    verdict("sp-pass", &args, Some(ledger), fake)
}

#[test_id(tx8dmhq)]
#[test]
fn show_prints_a_design_source_with_its_text_and_the_request_as_the_brief_under_review() {
    let mut fake = Fake::pass("Source: design designs/x.md\n\nThe request.");
    fake.designs
        .insert("designs/x.md".into(), "DESIGN TEXT".into());
    let out = shown(&fake);
    assert!(
        out.contains("Source: design designs/x.md\n\nDESIGN TEXT"),
        "{out}"
    );
    assert!(
        out.contains("# The brief under review") && out.contains("The request."),
        "{out}"
    );
    assert!(
        out.contains("Repository: spira") && out.contains("Landing ref: local/main"),
        "{out}"
    );
    assert!(
        out.contains("# To judge: A (digest ") && out.contains("first draft line"),
        "{out}"
    );
}

#[test_id(tbwnlqh)]
#[test]
fn show_prints_the_operators_words_as_the_requests_intent_quotes_them() {
    let fake =
        Fake::pass("Source: words\n\n## Intent\n\"Move the check into spira.\"\n\n## Other\nx");
    let out = shown(&fake);
    assert!(
        out.contains("Source: words\n\n\"Move the check into spira.\""),
        "{out}"
    );
}

#[test_id(te62yj3)]
#[test]
fn show_prints_the_plan_of_a_words_request_beside_its_words() {
    let path = "wiki/projects/x/designs/d.md";
    let words = format!("Source: words\n\n## Intent\n\"Build {path}.\"");
    let mut fake = Fake::pass(&words)
        .with(
            "sp-old",
            row("Earlier", &format!("Source: design {path}"), ""),
        )
        .with(
            "sp-item",
            row(
                "The neighbour",
                "Drafted by Skuld: sp-old\n\n## Outcome\nThe neighbour's part.",
                "",
            ),
        );
    fake.designs.insert(path.into(), "DESIGN TEXT".into());
    fake.states
        .insert("sp-item".into(), lifecycle::bead::BeadState::Ready);
    let out = shown(&fake);
    for said in [
        "Source: words\n\n\"Build wiki/projects/x/designs/d.md.\"",
        "## The plan\n\nWhat this request is a part of.\n",
        "DESIGN TEXT",
        "#### sp-item · READY · The neighbour\n\nThe neighbour's part.\n",
    ] {
        assert!(out.contains(said), "{said}: {out}");
    }
}

#[test_id(tz0nu67)]
#[test]
fn an_uncarried_specification_or_a_withholding_line_is_counted_and_refuses_a_match() {
    for (row, printed) in [
        (
            "uncarried: \"the deck remembers its place\"",
            "FAIL uncarried | \"the deck remembers its place\"",
        ),
        (
            "withholds: \"first draft line\"",
            "FAIL withholds | \"first draft line\"",
        ),
    ] {
        let mut fake = designed();
        let rows = ledger(&[
            "requirement: \"do it\" | delivered | \"first draft line\"",
            row,
        ]);
        let (code, why) = say(&mut fake, &["match"], &rows).unwrap_err();
        assert_eq!(code, REFUSED, "{why}");
        assert!(why.contains("record `gaps 1`"), "{why}");
        say(&mut fake, &["gaps", "1"], &rows).unwrap();
        assert_eq!(sc::failing_rows(&recorded(&fake)[0].ledger).len(), 1);
        let read = recorded_on("sp-req", &fake).unwrap();
        assert!(read.contains(printed), "{read}");
    }
    let mut fake = designed();
    let (_, why) = say(
        &mut fake,
        &["gaps", "1"],
        "withholds: \"words no draft holds\"",
    )
    .unwrap_err();
    assert!(why.contains("in none of the drafts judged"), "{why}");
}

#[test_id(tul0vwb)]
#[test]
fn a_match_over_a_plan_that_cannot_be_read_whole_is_refused() {
    let mut fake = Fake::pass("Source: words\n\n## Intent\nSee wiki/projects/x/designs/gone.md");
    let rows = "requirement: \"see\" | delivered | \"first draft line\"";
    let (code, why) = say(&mut fake, &["match"], rows).unwrap_err();
    assert_eq!(code, REFUSED);
    assert!(why.contains("gone.md cannot be read"), "{why}");
    assert!(recorded(&fake).is_empty());
    let found = ledger(&[rows, "finding: the design gone.md cannot be read"]);
    say(&mut fake, &["gaps", "1"], &found).unwrap();
}

#[test_id(tsay2pb)]
#[test]
fn show_prints_a_github_issue_requests_body_as_its_source() {
    let mut fake = Fake::pass("The issue body.");
    fake.rows.get_mut("sp-req").unwrap().external_ref = "github:o/r#7".into();
    assert!(shown(&fake).contains("Source: the GitHub issue github:o/r#7\n\nThe issue body."));
}

#[test_id(tlbw198)]
#[test]
fn a_redraft_resolves_its_origins_source_not_its_own_body() {
    let mut fake = Fake::pass("Redraft of: sp-orig\n\nThe steward's return.")
        .with("sp-orig", row("Origin", "Source: design designs/o.md", ""));
    fake.designs
        .insert("designs/o.md".into(), "ORIGIN DESIGN".into());
    let out = shown(&fake);
    assert!(
        out.contains("Source: design designs/o.md\n\nORIGIN DESIGN"),
        "{out}"
    );
    assert!(
        out.contains("The steward's return."),
        "the brief under review is the request's own body: {out}"
    );
}

#[test_id(t3hxymf)]
#[test]
fn a_redraft_with_its_own_trusted_ref_is_judged_against_that_issue() {
    let mut fake = Fake::pass("Redraft of: sp-orig\n\nThe body.")
        .with("sp-orig", row("Origin", "The operator's words.", ""));
    fake.rows.get_mut("sp-req").unwrap().external_ref = "github:o/r#7".into();
    let out = shown(&fake);
    assert!(
        out.contains("Source: the GitHub issue github:o/r#7"),
        "{out}"
    );
}

#[test_id(tctlrv4)]
#[test]
fn a_review_of_a_follow_up_prints_the_item_as_its_filer_filed_it() {
    let body = ::bead::review_request_body(
        "file-followup",
        "sp-fu",
        "T",
        "spira",
        "builder",
        "sp-bound",
        "The follow-up as filed.",
        (None, None),
    );
    let fake = Fake::pass(&body).with("sp-fu", row("T", "", ""));
    let out = shown(&fake);
    assert!(out.contains("Source: the item sp-bound (filed by builder), as its filer filed it\n\nThe follow-up as filed."), "{out}");
}

#[test_id(tp4tqh5)]
#[test]
fn show_prints_a_follow_ups_draft_with_the_wait_it_will_be_applied_with_under_the_notes_digest() {
    let body = ::bead::review_request_body(
        "file-followup",
        "sp-fu",
        "A",
        "spira",
        "builder",
        "sp-bound",
        "filed",
        (None, None),
    );
    let note = "### Draft: A\n\nfirst draft line\n\nDepends: none\n\n\
                ### Draft: B\n\nthe remainder\n\nDepends: draft 1\n";
    let digest = sc::judgeable(
        &drafts::notes::Notebook::session(&[note]).read(),
        &serde_json::Map::new(),
    )[0]
    .digest
    .clone();
    for (state, line) in [
        (lifecycle::bead::BeadState::Working, "Depends: sp-bound"),
        (lifecycle::bead::BeadState::Landed, "Depends: none"),
    ] {
        let mut fake = Fake::pass(&body);
        session_notes(fake.rows.get_mut("sp-req").unwrap(), note.into());
        fake.rows.insert("sp-fu".into(), row("A", "", ""));
        fake.states.insert("sp-bound".into(), state);
        let out = shown(&fake);
        assert!(out.contains(line), "{state:?}: {out}");
        assert!(out.contains("the remainder\n\nDepends: draft 1\n"), "{out}");
        assert!(
            out.contains(&format!("# To judge: A (digest {digest})")),
            "{out}"
        );
    }
}

#[test_id(tlbzbcd)]
#[test]
fn a_design_path_the_wiki_does_not_hold_is_printed_unresolved_and_so_is_a_path_outside_it() {
    let out = shown(&Fake::pass("Source: design designs/gone.md"));
    assert!(
        out.contains(
            "Source: design designs/gone.md — unresolved: the wiki checkout holds no such file"
        ),
        "{out}"
    );
    let out = shown(&Fake::pass("Source: design ../etc/passwd"));
    assert!(
        out.contains("unresolved: the path is not one under the wiki checkout"),
        "{out}"
    );
}

#[test_id(t8u9k6x)]
#[test]
fn a_request_that_names_no_source_is_printed_as_naming_none() {
    assert!(shown(&Fake::pass("Just a request."))
        .contains("Source: none — the request names no source"));
}

fn ledger(rows: &[&str]) -> String {
    rows.join("\n")
}

fn designed() -> Fake {
    let mut fake = Fake::pass("Source: design designs/x.md");
    fake.designs.insert("designs/x.md".into(), "DESIGN".into());
    fake.paths.push("spira-lc/src/work.rs".into());
    fake
}

fn recorded(fake: &Fake) -> Vec<Record> {
    sc::records(&fake.rows["sp-req"].metadata)
}

#[test_id(tghi2or)]
#[test]
fn a_match_over_a_missing_row_or_a_false_premise_is_refused_and_records_nothing() {
    let mut fake = designed();
    for bad in [
        ledger(&["requirement: \"do it\" | missing"]),
        ledger(&[
            "requirement: \"do it\" | delivered | \"first draft line\"",
            "premise: \"it exists\" | false",
        ]),
        ledger(&[
            "requirement: \"do it\" | delivered | \"first draft line\"",
            "acceptance: step one | fails",
        ]),
    ] {
        let (code, why) = say(&mut fake, &["match"], &bad).unwrap_err();
        assert_eq!(code, REFUSED, "{why}");
        assert!(why.contains("match is refused"), "{why}");
    }
    assert!(recorded(&fake).is_empty());
}

#[test_id(tvg1v5j)]
#[test]
fn gaps_over_two_failing_rows_records_the_verdict_with_both_drafts_titles_and_digests() {
    let mut fake = designed();
    let rows = ledger(&[
        "requirement: \"a\" | missing",
        "requirement: \"b\" | weakened | \"second draft line\"",
        "requirement: \"c\" | delivered | \"first draft line\"",
    ]);
    let (code, _) = say(&mut fake, &["gaps", "3"], &rows).unwrap_err();
    assert_eq!(code, REFUSED, "gaps n must equal the count");
    say(&mut fake, &["gaps", "2"], &rows).unwrap();
    let got = recorded(&fake);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].call, Call::Gaps(2));
    let titles: Vec<&str> = got[0].judged.iter().map(|j| j.title.as_str()).collect();
    assert_eq!(titles, ["A", "B"]);
    assert!(got[0].judged.iter().all(|j| j.digest.len() == 32));
    assert_eq!(fake.counted.borrow().as_slice(), [("gaps".to_string(), 60)]);
}

#[test_id(tezf4kq)]
#[test]
fn a_second_verdict_over_the_same_digests_is_refused() {
    let mut fake = designed();
    let rows = ledger(&["requirement: \"a\" | delivered | \"first draft line\""]);
    say(&mut fake, &["match"], &rows).unwrap();
    let (code, why) = say(&mut fake, &["match"], &rows).unwrap_err();
    assert_eq!(code, REFUSED);
    assert!(why.contains("second verdict"), "{why}");
    assert_eq!(recorded(&fake).len(), 1);
}

#[test_id(thcy5bv)]
#[test]
fn after_one_judged_draft_is_filed_and_the_other_declined_the_verdict_still_reads_match_for_the_filed_one(
) {
    let mut fake = designed();
    say(
        &mut fake,
        &["match"],
        "requirement: \"a\" | delivered | \"first draft line\"",
    )
    .unwrap();
    let md = &mut fake.rows.get_mut("sp-req").unwrap().metadata;
    md.insert(
        ::bead::draft_key(::bead::DraftMark::Filed, "A"),
        "sp-new".into(),
    );
    md.insert(
        ::bead::draft_key(::bead::DraftMark::Declined, "B"),
        "no".into(),
    );
    let a = sc::judgeable(
        &drafts::notes::Notebook::session(&[NOTES]).read(),
        &serde_json::Map::new(),
    )
    .into_iter()
    .find(|j| j.title == "A")
    .unwrap();
    assert_eq!(sc::call_over(md, &a.title, &a.digest), Some(Call::Match));
    assert!(unjudged("sp-pass", &fake).is_none(), "the pass may end");
}

#[test_id(tmh4evz)]
#[test]
fn a_request_with_no_source_is_judged_gaps_naming_it_and_never_match() {
    let mut fake = Fake::pass("Just a request.");
    let rows = ledger(&["requirement: \"a\" | delivered | \"first draft line\""]);
    assert!(say(&mut fake, &["match"], &rows).is_err());
    let (_, why) = say(&mut fake, &["gaps", "0"], &rows).unwrap_err();
    assert!(why.contains("gaps 0"), "{why}");
    let with = ledger(&["finding: the request names no source"]);
    say(&mut fake, &["gaps", "1"], &with).unwrap();
}

#[test_id(tv10pvs)]
#[test]
fn a_ledger_row_it_cannot_read_a_quote_no_draft_holds_or_a_path_the_ref_lacks_refuses_the_verdict()
{
    let mut fake = designed();
    for bad in [
        "nonsense row",
        "requirement: \"a\" | delivered",
        "requirement: \"a\" | delivered | \"words no draft holds\"",
        "premise: \"p\" | true | no/such/path",
        "premise: \"p\" | true",
        "acceptance: s | maybe",
    ] {
        let (code, why) = say(&mut fake, &["match"], bad).unwrap_err();
        assert_eq!(code, REFUSED, "{bad}: {why}");
    }
    let good = ledger(&[
        "requirement: \"a\" | delivered | \"first draft line\"",
        "premise: \"p\" | true | spira-lc/src/work.rs",
        "acceptance: s | passes",
        "adds: nothing",
        "identity: the thing | name: holds | place: holds | authority: holds",
    ]);
    say(&mut fake, &["match"], &good).unwrap();
}

const OBSERVED: &str =
    "observation: \"first draft line\" | the other item has finished since; nothing to build changes";

#[test_id(t96icul)]
#[test]
fn an_observation_row_is_printed_without_fail_and_a_match_is_recorded_over_it() {
    let mut fake = designed();
    let rows = ledger(&[
        "requirement: \"a\" | delivered | \"first draft line\"",
        OBSERVED,
    ]);
    say(&mut fake, &["match"], &rows).unwrap();
    assert_eq!(recorded(&fake)[0].call, Call::Match);
    let (code, out) = read_ledger(&mut fake, "dwarf", "sp-req");
    assert_eq!(code, 0, "{out}");
    let row = "     observation | \"first draft line\" | the other item has finished since; nothing to build changes";
    assert!(out.lines().any(|l| l == row), "{row}\n{out}");
}

#[test_id(tuznpos)]
#[test]
fn an_observation_row_is_left_out_of_the_gaps_count() {
    let mut fake = designed();
    let rows = ledger(&["requirement: \"a\" | missing", OBSERVED]);
    let (_, why) = say(&mut fake, &["match"], &rows).unwrap_err();
    assert!(why.contains(sc::OBSERVATION_RULE), "{why}");
    let (code, why) = say(&mut fake, &["gaps", "2"], &rows).unwrap_err();
    assert_eq!(code, REFUSED);
    assert!(why.contains("does not match the ledger"), "{why}");
    say(&mut fake, &["gaps", "1"], &rows).unwrap();
    assert_eq!(recorded(&fake)[0].call, Call::Gaps(1));
}

#[test_id(t5palyj)]
#[test]
fn a_default_row_is_printed_without_fail_and_a_match_is_recorded_over_it() {
    let mut fake = designed();
    let delivered = "requirement: \"a\" | delivered | \"first draft line\"";
    for bad in [
        "default: \"\" | keep the page",
        "default: \"should the alarm keep paging?\" | ",
        "default: \"should the alarm keep paging?\" | \"\"",
        "default: \"should the alarm keep paging?\"",
    ] {
        let (code, why) = say(&mut fake, &["match"], &ledger(&[delivered, bad])).unwrap_err();
        assert_eq!(code, REFUSED, "{bad}: {why}");
    }
    assert!(recorded(&fake).is_empty());
    let taken = "default: \"should the alarm keep paging?\" | keep the page";
    say(&mut fake, &["match"], &ledger(&[delivered, taken])).unwrap();
    assert_eq!(recorded(&fake)[0].call, Call::Match);
    let (code, out) = read_ledger(&mut fake, "dwarf", "sp-req");
    assert_eq!(code, 0, "{out}");
    let row = "     default | \"should the alarm keep paging?\" | keep the page";
    assert!(out.lines().any(|l| l == row), "{row}\n{out}");
}

#[test_id(t2wfyib)]
#[test]
fn an_observation_of_a_line_no_judged_draft_holds_or_without_a_reason_is_refused() {
    let mut fake = designed();
    let held = "requirement: \"a\" | delivered | \"first draft line\"";
    for (bad, said) in [
        (
            "observation: \"words no draft holds\" | stale",
            "the draft line quoted is in none of the drafts judged",
        ),
        (
            "observation: \"\" | stale",
            "an observation quotes a draft line",
        ),
        (
            "observation: \"first draft line\"",
            "an observation names its draft line and why",
        ),
    ] {
        let (code, why) = say(&mut fake, &["match"], &ledger(&[held, bad])).unwrap_err();
        assert_eq!(code, REFUSED, "{why}");
        assert!(why.contains(said), "{said}\n{why}");
        assert!(
            why.contains("observation: \"<the draft line>\" | <why it is stale and harmless>"),
            "{why}"
        );
    }
    assert!(recorded(&fake).is_empty());
}

#[test_id(ti5c1vy)]
#[test]
fn every_ledger_row_form_the_prompt_lists_is_one_the_verdict_accepts() {
    let mut fake = designed();
    let rows = [
        ("<the source's words>", "a"),
        ("<the draft line>", "first draft line"),
        (
            "<what the drafts add that the source does not ask for>",
            "x",
        ),
        ("<the thing drafted>", "x"),
        ("holds|differs", "holds"),
        ("<the claim>", "c"),
        ("<the question>", "q"),
        ("<the default taken>", "d"),
        ("<path at the landing ref>", "spira-lc/src/work.rs"),
        ("<why it is stale and harmless>", "w"),
        ("<step>", "s"),
        ("passes|fails", "passes"),
        ("<text>", "x"),
        ("<the plan's words no draft carries>", "u"),
        (
            "<a draft line that withholds the plan>",
            "second draft line",
        ),
        ("<url>", "first"),
        ("<the draft line naming it>", "first draft line"),
        (
            "<a draft line naming a starting point other than a file the issue links>",
            "second draft line",
        ),
    ]
    .iter()
    .fold(sc::LEDGER_FORMS.join("\n"), |rows, (slot, filled)| {
        rows.replace(slot, filled)
    });
    assert!(!rows.contains('<'), "an unfilled slot: {rows}");
    say(&mut fake, &["gaps", "9"], &rows).unwrap();
}

/// A pass over an issue embedding one image and linking one file, draft A naming the file.
fn issue_of_two_artifacts() -> Fake {
    let mut fake = Fake::pass("![v](https://example.com/v.png)\n[m](https://example.com/m.html)");
    let request = fake.rows.get_mut("sp-req").unwrap();
    request.external_ref = "github:o/r#7".into();
    session_notes(
        request,
        "### Draft: A\n\nStart from https://example.com/m.html\nUse the shared cards\n\n".into(),
    );
    fake
}

#[test_id(tv1h93c)]
#[test]
fn a_verdict_on_an_issue_walks_every_artifact_and_counts_the_unnamed_and_other_starts() {
    let mut fake = issue_of_two_artifacts();
    let named = [
        "requirement: \"v\" | delivered | \"Use the shared cards\"",
        "artifact: https://example.com/m.html | named | \"Start from https://example.com/m.html\"",
    ];
    let (code, why) = say(&mut fake, &["match"], &ledger(&named)).unwrap_err();
    assert_eq!(code, REFUSED);
    assert!(why.contains("https://example.com/v.png"), "{why}");
    let misquoted = "artifact: https://example.com/v.png | named | \"Use the shared cards\"";
    let (_, why) = say(
        &mut fake,
        &["match"],
        &ledger(&[named[0], named[1], misquoted]),
    )
    .unwrap_err();
    assert!(why.contains("does not name the artifact's URL"), "{why}");
    assert!(recorded(&fake).is_empty());

    let rows = ledger(&[
        named[0],
        named[1],
        "artifact: https://example.com/v.png | unnamed",
        "start: \"Use the shared cards\"",
    ]);
    say(&mut fake, &["gaps", "2"], &rows).unwrap();
    assert_eq!(
        sc::failing_rows(&recorded(&fake)[0].ledger),
        [
            "artifact unnamed: https://example.com/v.png",
            "another starting point: Use the shared cards",
        ]
    );
    let printed = recorded_on("sp-req", &fake).unwrap();
    assert!(
        printed.contains("FAIL artifact | unnamed | https://example.com/v.png")
            && printed.contains("     artifact | named | https://example.com/m.html")
            && printed.contains("FAIL start | \"Use the shared cards\""),
        "{printed}"
    );
}

#[test_id(t0ggf5t)]
#[test]
fn an_artifact_a_draft_outside_the_pass_names_takes_no_row() {
    let mut fake = issue_of_two_artifacts();
    let request = fake.rows.get_mut("sp-req").unwrap();
    session_notes(
        request,
        "### Draft: A\n\nStart from https://example.com/m.html\n\n### Draft: B\n\nMatch https://example.com/v.png\n\n"
            .into(),
    );
    request.metadata.insert(
        drafts::draft_key(drafts::DraftMark::Filed, "A"),
        "sp-a".into(),
    );
    let out = shown(&fake);
    assert!(
        out.contains("- https://example.com/m.html (named by \"A\", which this pass does not judge: it takes no row)\n"),
        "{out}"
    );
    let rows = ledger(&[
        "requirement: \"v\" | delivered | \"Match https://example.com/v.png\"",
        "artifact: https://example.com/v.png | named | \"Match https://example.com/v.png\"",
    ]);
    say(&mut fake, &["match"], &rows).unwrap();
}

#[test_id(t98d93u)]
#[test]
fn the_packet_lists_an_issues_artifacts_and_no_other_sources() {
    let out = shown(&issue_of_two_artifacts());
    assert!(
        out.contains("# The issue's artifacts\n\n- https://example.com/v.png\n- https://example.com/m.html\n"),
        "{out}"
    );
    let mut bare = Fake::pass("No links.");
    bare.rows.get_mut("sp-req").unwrap().external_ref = "github:o/r#7".into();
    assert!(shown(&bare).contains("# The issue's artifacts\n\nnone:"));
    assert!(!shown(&designed()).contains("artifacts"));
}

#[test_id(td53wsk)]
#[test]
fn a_pass_does_not_end_while_a_draft_has_no_verdict_and_does_once_it_does() {
    let mut fake = designed();
    assert!(unjudged("sp-pass", &fake).is_some());
    say(
        &mut fake,
        &["match"],
        "requirement: \"a\" | delivered | \"first draft line\"",
    )
    .unwrap();
    assert!(unjudged("sp-pass", &fake).is_none());
}

#[test_id(tqpe39p)]
#[test]
fn the_rune_the_roster_helpers_name_is_the_one_the_verdict_is_recorded_for() {
    assert_eq!(spira_config::roster::SOURCE_CHECK, sc::RUNE);
}

fn wire_say(fake: &mut Fake, wire: &[&str]) -> Result<String, (i32, String)> {
    let rest: Vec<String> = wire.iter().map(|s| s.to_string()).collect();
    let call = crate::work::split_reserved(&rest);
    verdict("sp-pass", &call.args, call.stdin.as_deref(), fake)
}

#[test_id(t0ledg4)]
#[test]
fn a_verdict_is_recorded_with_or_without_a_trailing_dash() {
    let rows = ledger(&[
        "requirement: \"a\" | missing",
        "requirement: \"b\" | weakened | \"second draft line\"",
    ]);
    let ok = ledger(&["requirement: \"a\" | delivered | \"first draft line\""]);
    let actor = ["--actor", "source-check"];
    for (head, body) in [
        (&["gaps", "2"][..], &rows),
        (&["gaps", "2", "-"][..], &rows),
        (&["match"][..], &ok),
        (&["match", "-"][..], &ok),
    ] {
        let mut fake = designed();
        let mut wire: Vec<&str> = head.to_vec();
        wire.extend(["--stdin", body]);
        wire.extend(actor);
        wire_say(&mut fake, &wire).unwrap();
        assert_eq!(recorded(&fake).len(), 1, "{head:?}");
    }
    for stray in [&["gaps", "2", "x"][..], &["match", "x"][..]] {
        let mut fake = designed();
        let mut wire: Vec<&str> = stray.to_vec();
        wire.extend(["--stdin", &rows]);
        wire.extend(actor);
        let (_, why) = wire_say(&mut fake, &wire).unwrap_err();
        assert!(why.contains("usage:"), "{why}");
        assert!(recorded(&fake).is_empty());
    }
}

#[test_id(t0ledg5)]
#[test]
fn an_empty_or_blank_ledger_is_refused_as_empty_and_records_nothing() {
    let mut fake = designed();
    for blank in ["", "\n  \n"] {
        for args in [&["gaps", "2"][..], &["match"][..]] {
            let (code, why) = say(&mut fake, args, blank).unwrap_err();
            assert_eq!(code, REFUSED);
            assert!(
                why.contains("ledger is empty") && why.contains("stdin"),
                "{why}"
            );
        }
    }
    assert!(recorded(&fake).is_empty());
}

#[test_id(ti2yrqh)]
#[test]
fn a_request_holding_only_a_replacement_is_shown_to_the_pass_and_takes_a_verdict() {
    let mut fake = Fake::pass("Source: words\n\n## Intent\n\"Fix x.\"");
    session_notes(
        fake.rows.get_mut("sp-req").unwrap(),
        "### Replace sp-x: Fix x\n\nwhole new body\n".into(),
    );
    let out = shown(&fake);
    assert!(
        out.contains("# To judge: Fix x (digest ")
            && out.contains("the whole new body of the waiting item sp-x")
            && out.contains("whole new body"),
        "{out}"
    );
    assert!(unjudged("sp-pass", &fake).is_some());
    say(
        &mut fake,
        &["match"],
        "requirement: \"Fix x.\" | delivered | \"whole new body\"\n",
    )
    .unwrap();
    assert!(unjudged("sp-pass", &fake).is_none());
}

fn work(fake: &mut Fake, argv: &[&str]) -> (i32, String) {
    let argv: Vec<String> = argv.iter().map(|s| s.to_string()).collect();
    crate::work::dispatch_in(&argv, false, fake)
}

fn read_ledger(fake: &mut Fake, persona: &str, request: &str) -> (i32, String) {
    work(
        fake,
        &["-", "source-verdict", "show", request, "--actor", persona],
    )
}

fn metadata_of(fake: &Fake) -> serde_json::Map<String, serde_json::Value> {
    fake.rows["sp-req"].metadata.clone()
}

/// Sixteen failing rows of long text, far past what one line shows, and one of each passing kind.
fn long_ledger() -> (Vec<String>, Vec<String>) {
    let failing: Vec<String> = (0..16)
        .map(|n| format!("finding: the draft drops requirement number {n:02} of the source"))
        .collect();
    let passing = vec![
        "requirement: \"kept\" | delivered | \"first draft line\"".to_string(),
        "requirement: \"later\" | deferred".to_string(),
        "adds: a second mechanism".to_string(),
        "identity: the thing | name: holds | place: differs | authority: holds".to_string(),
        "premise: \"the file is there\" | true | spira-lc/src/work.rs".to_string(),
        "premise: \"unknowable\" | could-not-check".to_string(),
        "acceptance: a passing step | passes".to_string(),
    ];
    (failing, passing)
}

#[test_id(tartmqa)]
#[test]
fn any_persona_with_no_bound_bead_reads_every_row_of_a_recorded_ledger_and_writes_nothing() {
    let mut fake = designed();
    let (mut failing, passing) = long_ledger();
    failing.extend([
        "requirement: \"gone\" | missing".to_string(),
        "premise: \"a false claim\" | false".to_string(),
        "acceptance: a failing step | fails".to_string(),
    ]);
    let all: Vec<&str> = failing.iter().chain(&passing).map(String::as_str).collect();
    say(&mut fake, &["gaps", "19"], &all.join("\n")).unwrap();
    let before = metadata_of(&fake);
    let judged = recorded(&fake)[0].judged.clone();
    for persona in ["dwarf", "groomer", "source-check"] {
        let (code, out) = read_ledger(&mut fake, persona, "sp-req");
        assert_eq!(code, 0, "{persona}: {out}");
        assert!(out.contains("gaps 19"), "{out}");
        for j in &judged {
            assert!(
                out.contains(&format!("{} (digest {})", j.title, j.digest)),
                "{out}"
            );
        }
        let failed: Vec<&str> = out.lines().filter(|l| l.starts_with("FAIL ")).collect();
        assert_eq!(failed.len(), 19, "{out}");
        for n in 0..16 {
            assert!(
                out.contains(&format!("requirement number {n:02} of the source")),
                "{out}"
            );
        }
        for row in [
            "FAIL requirement | missing | \"gone\"",
            "FAIL premise | false | \"a false claim\"",
            "FAIL acceptance | fails | a failing step",
            "     requirement | delivered | \"kept\" | draft line: \"first draft line\"",
            "     requirement | deferred | \"later\"",
            "     adds | a second mechanism",
            "     identity | the thing | name: holds | place: differs | authority: holds",
            "     premise | true | \"the file is there\" | spira-lc/src/work.rs",
            "     premise | could-not-check | \"unknowable\"",
            "     acceptance | passes | a passing step",
        ] {
            assert!(out.lines().any(|l| l == row), "{row}\n{out}");
        }
    }
    assert_eq!(metadata_of(&fake), before);
    assert_eq!(fake.counted.borrow().len(), 1, "a read counts nothing");
}

#[test_id(txcaxg8)]
#[test]
fn a_request_judged_twice_prints_both_verdicts() {
    let mut fake = designed();
    say(
        &mut fake,
        &["gaps", "1"],
        "requirement: \"first round\" | missing",
    )
    .unwrap();
    session_notes(
        fake.rows.get_mut("sp-req").unwrap(),
        format!("{NOTES}### Draft: C\n\nthird draft line\n\n"),
    );
    say(
        &mut fake,
        &["match"],
        "requirement: \"second round\" | delivered | \"third draft line\"",
    )
    .unwrap();
    let (code, out) = read_ledger(&mut fake, "dwarf", "sp-req");
    assert_eq!(code, 0, "{out}");
    for said in [
        "gaps 1",
        "Verdict: match",
        "first round",
        "second round",
        "- C (digest ",
    ] {
        assert!(out.contains(said), "{said}\n{out}");
    }
}

#[test_id(tbe5vz7)]
#[test]
fn a_request_with_no_verdict_says_so_and_an_unreadable_one_cannot_be_told() {
    let mut fake = designed();
    let (code, out) = read_ledger(&mut fake, "dwarf", "sp-req");
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("no verdict is recorded on sp-req"), "{out}");
    let (code, out) = read_ledger(&mut fake, "dwarf", "sp-gone");
    assert_eq!(code, CANNOT_TELL, "{out}");
    assert!(
        out.contains("sp-gone") && out.contains("no such row"),
        "{out}"
    );
    let key = format!("{}ff", sc::VERDICT_PREFIX);
    fake.rows
        .get_mut("sp-req")
        .unwrap()
        .metadata
        .insert(key.clone(), "not a record".into());
    let (code, out) = read_ledger(&mut fake, "dwarf", "sp-req");
    assert_eq!(code, CANNOT_TELL, "{out}");
    assert!(out.contains("sp-req") && out.contains(&key), "{out}");
}

#[test_id(t1pjbkx)]
#[test]
fn only_the_source_check_persona_records_a_verdict_through_the_broker() {
    let gaps = "requirement: \"a\" | missing";
    let matched = "requirement: \"a\" | delivered | \"first draft line\"";
    for (call, ledger) in [(&["gaps", "1"][..], gaps), (&["match"][..], matched)] {
        let run = |fake: &mut Fake, persona: &str| {
            let mut argv = vec!["sp-pass", "source-verdict"];
            argv.extend(call);
            argv.extend(["--stdin", ledger, "--actor", persona]);
            work(fake, &argv)
        };
        let mut control = designed();
        let (code, out) = run(&mut control, "source-check");
        assert_eq!(code, 0, "{call:?}: {out}");
        assert_eq!(recorded(&control).len(), 1, "{call:?}");
        for persona in ["dwarf", "groomer"] {
            let mut fake = designed();
            let before = metadata_of(&fake);
            assert_eq!(
                run(&mut fake, persona),
                (
                    REFUSED,
                    format!("refused: persona {persona} may not run `work source-verdict` (allowed: source-check)")
                ),
                "{call:?}"
            );
            assert_eq!(metadata_of(&fake), before, "{call:?}");
        }
    }
}

#[test_id(t10bhgp)]
#[test]
fn a_serving_broker_answers_the_ledger_read_itself_and_queues_nothing() {
    let mut fake = designed();
    let argv = ["-", "source-verdict", "show", "sp-req", "--actor", "dwarf"].map(String::from);
    let (code, out) = crate::work::dispatch_in(&argv, true, &mut fake);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("no verdict is recorded on sp-req"), "{out}");
}

const PART_CAP: usize = 24 * 1024;

/// What a serving broker answers the pass, and every answer it took to reach the end of packet.
fn serve_show(fake: &mut Fake, extra: &[String]) -> (i32, String) {
    let mut argv: Vec<String> = ["sp-pass", "source-verdict", "show"]
        .map(String::from)
        .to_vec();
    argv.extend(extra.iter().cloned());
    argv.extend(["--actor", "source-check"].map(String::from));
    crate::work::dispatch_in(&argv, true, fake)
}

/// Follows each part's named next call, returning every answer as served.
fn every_answer(fake: &mut Fake) -> Vec<String> {
    let mut answers = Vec::new();
    let mut extra = Vec::new();
    loop {
        let (code, out) = serve_show(fake, &extra);
        assert_eq!(code, 0, "{out}");
        let next = out
            .lines()
            .nth(1)
            .and_then(|l| l.strip_prefix("next: work source-verdict show "))
            .map(|call| call.split(' ').map(String::from).collect::<Vec<_>>());
        answers.push(out);
        assert!(answers.len() < 100, "the parts never end");
        match next {
            Some(call) => extra = call,
            None => return answers,
        }
    }
}

/// An answer without its part lines.
fn packet_text(answer: &str) -> &str {
    if !answer.starts_with("part ") {
        return answer;
    }
    let (_, rest) = answer.split_once('\n').unwrap();
    match rest.strip_prefix("next: ") {
        Some(named) => named.split_once('\n').unwrap().1,
        None => rest,
    }
}

fn large_notes() -> String {
    (1..=29)
        .map(|n| {
            let body =
                format!("draft {n:02} {}\n", "filler to fill the packet ".repeat(16)).repeat(26);
            format!("### Draft: D{n:02}\n\n{body}last line of draft {n:02}\n\n")
        })
        .collect()
}

#[test_id(tbmvhrw)]
#[test]
fn a_serving_broker_answers_a_passs_show_of_a_large_request_itself_in_parts_that_end() {
    let notes = large_notes();
    let mut fake = Fake::pass("Source: design designs/x.md\n\nThe request.");
    session_notes(fake.rows.get_mut("sp-req").unwrap(), notes.clone());
    fake.designs.insert(
        "designs/x.md".into(),
        "FIRST LINE OF THE DESIGN\nand more".into(),
    );
    let answers = every_answer(&mut fake);
    let total = answers.len();
    assert!(total > 1, "a packet this large is served in parts");
    for (k, answer) in answers.iter().enumerate() {
        assert!(answer.len() <= PART_CAP, "part {k}: {}", answer.len());
        assert!(!answer.contains("[output truncated"), "{answer}");
        assert!(
            answer.starts_with(&format!("part {} of {total}\n", k + 1)),
            "{answer}"
        );
    }
    let packet: String = answers.iter().map(|a| packet_text(a)).collect();
    assert!(packet.len() > 300 * 1024, "{}", packet.len());
    assert_eq!(
        Shown::Packet(packet.clone()),
        super::packet("sp-pass", &fake).unwrap()
    );
    assert!(packet
        .contains("# The source\n\nSource: design designs/x.md\n\nFIRST LINE OF THE DESIGN\n"));
    assert!(packet.contains("# The brief under review"));
    let judged = sc::judgeable(
        &drafts::notes::Notebook::session(&[&notes]).read(),
        &serde_json::Map::new(),
    );
    assert_eq!(judged.len(), 29);
    for j in judged {
        let heading = format!("# To judge: {} (digest {})\n", j.title, j.digest);
        assert!(packet.contains(&heading), "{heading}");
    }
    assert!(packet.contains("last line of draft 29"));
    assert!(packet.ends_with("\n# End of packet\n"));
}

#[test_id(t8n1zso)]
#[test]
fn a_packet_that_fits_one_answer_is_printed_whole_and_ends_the_packet() {
    let mut fake = Fake::pass("Source: design designs/x.md\n\nThe request.");
    fake.designs
        .insert("designs/x.md".into(), "DESIGN TEXT".into());
    let (code, out) = serve_show(&mut fake, &[]);
    assert_eq!(code, 0, "{out}");
    assert!(out.len() <= PART_CAP);
    assert!(out.ends_with("\n# End of packet\n"), "{out}");
    assert!(!out.starts_with("part "), "{out}");
    for said in [
        "Source: design designs/x.md\n\nDESIGN TEXT",
        "# The brief under review",
        "The request.",
        "Repository: spira",
        "Landing ref: local/main",
        "# To judge: A (digest ",
        "first draft line",
    ] {
        assert!(out.contains(said), "{said}\n{out}");
    }
}

#[test_id(t8io6b9)]
#[test]
fn a_show_that_cannot_read_its_input_or_is_asked_past_the_last_part_prints_no_packet() {
    let mut fake = Fake::pass("Just a request.");
    fake.rows.remove("sp-req");
    let (code, out) = serve_show(&mut fake, &[]);
    assert_eq!(code, CANNOT_TELL, "{out}");
    assert!(
        out.starts_with("cannot tell: reading sp-req:") && !out.contains("# The source"),
        "{out}"
    );
    let mut fake = Fake::pass("Just a request.");
    session_notes(fake.rows.get_mut("sp-req").unwrap(), large_notes());
    let answers = every_answer(&mut fake);
    let past = (answers.len() + 1).to_string();
    let packet = answers[0]
        .lines()
        .nth(1)
        .and_then(|l| l.rsplit(' ').next())
        .unwrap()
        .to_string();
    let (code, out) = serve_show(
        &mut fake,
        &["--part".into(), past, "--packet".into(), packet],
    );
    assert_eq!(code, CANNOT_TELL, "{out}");
    assert!(
        out.starts_with("cannot tell: ") && !out.contains("# To judge"),
        "{out}"
    );
}

#[test_id(tuaxlg1)]
#[test]
fn a_later_part_of_a_packet_that_changed_since_the_first_is_not_served() {
    let mut fake = Fake::pass("Just a request.");
    session_notes(fake.rows.get_mut("sp-req").unwrap(), large_notes());
    let first = serve_show(&mut fake, &[]).1;
    let call: Vec<String> = first
        .lines()
        .nth(1)
        .and_then(|l| l.strip_prefix("next: work source-verdict show "))
        .unwrap()
        .split(' ')
        .map(String::from)
        .collect();
    session_notes(
        fake.rows.get_mut("sp-req").unwrap(),
        format!("### Draft: Z\n\nz\n\n{}", large_notes()),
    );
    let (code, out) = serve_show(&mut fake, &call);
    assert_eq!(code, CANNOT_TELL, "{out}");
    assert!(out.contains("changed"), "{out}");
}

#[test_id(t7nbo69)]
#[test]
fn a_line_longer_than_a_part_is_split_and_the_packet_still_reassembles() {
    let long = "é".repeat(PART_CAP);
    let mut fake = Fake::pass("Just a request.");
    session_notes(
        fake.rows.get_mut("sp-req").unwrap(),
        format!("### Draft: A\n\n{long}\n\n"),
    );
    let answers = every_answer(&mut fake);
    assert!(answers.iter().all(|a| a.len() <= PART_CAP));
    let packet: String = answers.iter().map(|a| packet_text(a)).collect();
    assert!(packet.contains(&long));
    assert_eq!(
        Shown::Packet(packet.clone()),
        super::packet("sp-pass", &fake).unwrap()
    );
}

/// A pass whose request's only draft was declined after the pass was filed.
fn declined() -> Fake {
    let mut fake = designed();
    let req = fake.rows.get_mut("sp-req").unwrap();
    session_notes(req, "### Draft: A\n\nfirst draft line\n\n".into());
    req.metadata.insert(
        ::bead::draft_key(::bead::DraftMark::Declined, "A"),
        "no".into(),
    );
    fake
}

const MOOT_EXIT: &str = "work done --delivers \"moot: sp-req owes no verdict\"";

#[test_id(ts2qnky)]
#[test]
fn show_over_a_request_that_owes_no_verdict_says_the_pass_is_moot_and_names_its_exit() {
    let fake = declined();
    let out = shown(&fake);
    assert!(out.contains(MOOT_EXIT), "{out}");
    assert_eq!(out.lines().count(), 1, "{out}");
    assert!(
        unjudged("sp-pass", &fake).is_none(),
        "work done is accepted"
    );
}

#[test_id(tmnofqg)]
#[test]
fn a_later_part_asked_of_a_request_that_no_longer_owes_a_verdict_is_answered_moot() {
    let mut fake = declined();
    let asked = ["--part", "2", "--packet", "0123456789abcdef"].map(String::from);
    let (code, out) = serve_show(&mut fake, &asked);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains(MOOT_EXIT), "{out}");
}

#[test_id(td6ucbn)]
#[test]
fn a_verdict_on_a_request_that_owes_none_is_refused_with_the_moot_exit_and_records_nothing() {
    let rows = ledger(&["requirement: \"a\" | missing"]);
    for args in [&["match"][..], &["gaps", "1"][..]] {
        let mut fake = declined();
        let (code, why) = say(&mut fake, args, &rows).unwrap_err();
        assert_eq!(code, REFUSED, "{why}");
        assert!(why.contains("owes no verdict"), "{why}");
        assert!(why.contains(MOOT_EXIT), "{why}");
        assert!(
            !metadata_of(&fake)
                .keys()
                .any(|k| k.starts_with(sc::VERDICT_PREFIX)),
            "{why}"
        );
    }
}

#[test_id(tii8v89)]
#[test]
fn show_prints_what_each_reference_names_and_the_drafts_digest_does_not_move_when_it_resolves() {
    let mut fake = Fake::pass("Source: design designs/x.md\n\nThe request.");
    fake.designs.insert("designs/x.md".into(), "DESIGN".into());
    session_notes(
        fake.rows.get_mut("sp-req").unwrap(),
        "### Draft: A\n\nbuild it\nDepends: github:o/r#7\n".into(),
    );
    let mut theirs = row(
        "Theirs",
        "brief",
        "### Draft: One\n\nx\n\n### Draft: Two\n\ny\n",
    );
    theirs.external_ref = "github:o/r#7".into();
    theirs
        .metadata
        .insert(draft_key(DraftMark::Filed, "One"), "sp-i1".into());
    fake.rows.insert("sp-b".into(), theirs);
    fake.states
        .insert("sp-b".into(), lifecycle::bead::BeadState::Done);
    let before = shown(&fake);
    for said in [
        "Depends: github:o/r#7",
        "- github:o/r#7: waits: request sp-b has not filed \"Two\"",
        "  - request sp-b DONE",
        "    - \"One\": item sp-i1",
        "    - \"Two\": not filed",
    ] {
        assert!(before.contains(said), "{said}\n{before}");
    }
    fake.rows
        .get_mut("sp-b")
        .unwrap()
        .metadata
        .insert(draft_key(DraftMark::Filed, "Two"), "sp-i2".into());
    let after = shown(&fake);
    assert!(
        after.contains("- github:o/r#7: resolved to sp-i1 sp-i2"),
        "{after}"
    );
    let heading = |packet: &str| {
        let line = packet
            .lines()
            .find(|l| l.starts_with("# To judge: A (digest "));
        line.unwrap().to_string()
    };
    assert_eq!(heading(&before), heading(&after));
}
