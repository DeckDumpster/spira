//! A request's drafts against a real store, written through the calls each writer makes: a note
//! by anyone but the request's session never becomes part of one.

use super::World;
use spira_test_id::test_id;

const FIRST: &str =
    "### Draft: First\n\n## Build\nthe first thing\nDepends: none\nOpen: which colour?; default: red";
const SECOND: &str = "### Draft: Second\n\n## Build\nthe second thing\nDepends: draft 1";
const FIRST_BODY: &str = "## Build\nthe first thing\nDepends: none";
const SECOND_BODY: &str = "## Build\nthe second thing\nDepends: draft 1";
const ALONE: &str = "### Draft: Alone\n\n## Build\nthe only thing\nDepends: none";
const ALONE_BODY: &str = "## Build\nthe only thing\nDepends: none";
const RETURNED: &str = "Returned unchanged by dwarf: the account's capacity window was spent mid-session, so no attempt was charged.";
const RELEASED: &str = "Released by dwarf: the session asked a question and waits on its answer.";

impl World {
    /// A note a component other than the session writes, by the call it makes.
    fn noted(&self, writer: &str, id: &str, text: &str) {
        self.lc(&["content", "note", id, text, "--writer", writer]);
    }

    fn issue(&self, id: &str) -> serde_json::Value {
        let out = self.lc(&["content", "show", id, "--json"]);
        serde_json::from_str::<serde_json::Value>(&out).unwrap()[0].clone()
    }

    fn notes_of(&self, id: &str) -> String {
        self.issue(id)["notes"].as_str().unwrap_or_default().into()
    }

    /// The source check and steward verdicts over `drafts`, as they stand on the request.
    fn judged(&self, request: &str, drafts: &[(&str, &str)]) {
        let judged = drafts
            .iter()
            .map(|(title, body)| {
                let note = format!("### Draft: {title}\n\n{body}");
                let held = bead::source_check::body_of(&super::drafted(&note), title).unwrap();
                bead::source_check::Judged {
                    title: title.to_string(),
                    digest: bead::steward::digest(&held),
                }
            })
            .collect();
        let record = bead::source_check::Record {
            call: bead::source_check::Call::Match,
            judged,
            ledger: serde_json::json!({}),
        };
        let mut pairs = vec![format!("{}={}", record.key(), record.encode())];
        for (title, body) in drafts {
            let fits = bead::steward::Verdict {
                call: bead::steward::Call::Fits,
                draft: bead::steward::digest(body),
                text: String::new(),
            };
            pairs.push(format!(
                "{}={}",
                bead::draft_key(bead::DraftMark::Verdict, title),
                fits.encode()
            ));
        }
        for pair in pairs {
            self.lc(&["content", "update", request, "--set-metadata", &pair]);
        }
    }

    /// `bead.sh file "<title>" --for builder --drafted-by <request>`, with or without a body file.
    fn file(
        &self,
        request: &str,
        title: &str,
        body: Option<&str>,
        depends: Option<&str>,
    ) -> (Option<i32>, String) {
        let path = self.dir.join("filed-body.md");
        if let Some(body) = body {
            std::fs::write(&path, body).unwrap();
        }
        self.run(|| {
            let mut c = self.command(&testkit::bin_exe("bead"));
            c.env("SPIRA_CONCIERGE", "1")
                .arg("--home")
                .arg(spira_config::resolve::locate_home_for_process().unwrap())
                .args(["file", title, "--for", "builder", "--repo", "demo"])
                .args(["--priority", "2", "--drafted-by", request]);
            if body.is_some() {
                c.arg("--body-file").arg(&path);
            }
            if let Some(on) = depends {
                c.args(["--depends-on", on]);
            }
            c
        })
    }

    /// The item `title` was filed as, and its description.
    fn filed(&self, request: &str, title: &str) -> (String, String) {
        let key = bead::draft_key(bead::DraftMark::Filed, title);
        let id = self.issue(request)["metadata"][&key]
            .as_str()
            .expect("filed")
            .to_string();
        let body = self.issue(&id)["description"].as_str().unwrap().to_string();
        (id, body)
    }

    /// The request claimed by a session, which then says it is done.
    fn done(&self, request: &str) -> (Option<i32>, String) {
        let version = self.shown(request)["version"].to_string();
        self.lc(&[
            "event",
            "bead",
            request,
            "--expect",
            "READY",
            "--version",
            version.trim_matches('"'),
            "--actor",
            "skuld",
            "--kind",
            r#"{"Claim":{"holder":"skuld","lease_until":4102444800}}"#,
        ]);
        self.run(|| {
            let mut c = self.command(&testkit::bin_exe("spira-lc"));
            c.args(["work", request, "done", "--actor", "skuld"])
                .args(["--delivers", "drafts as notes"]);
            c
        })
    }

    /// Takes every writer record off the store, as notes stored before there were records are.
    fn forget_writers(&self) {
        let dolt = dolt_path().expect("the world is up, so dolt is");
        let home = self.dir.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let out = std::process::Command::new(dolt)
            .args(["--host", "127.0.0.1", "--port", &self.beads_port()])
            .args(["--user", "root", "--password", "", "--no-tls"])
            .args(["--use-db", "sptest", "sql", "-q"])
            .arg("UPDATE issues SET metadata = JSON_REMOVE(metadata, '$.note_writers') WHERE metadata IS NOT NULL")
            .env("HOME", home)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

fn dolt_path() -> Option<std::path::PathBuf> {
    super::dolt().map(std::path::PathBuf::from)
}

/// The sp-je499y shape: two drafts, each followed by a dwarf teardown note.
fn returned_request(w: &World) -> String {
    let request = w.create("Ask");
    w.row(&request, &["--ready"]);
    w.session_note(&request, FIRST);
    w.noted("dwarf", &request, RETURNED);
    w.session_note(&request, SECOND);
    w.noted("dwarf", &request, RELEASED);
    request
}

fn judge_both(w: &World, request: &str) {
    w.judged(request, &[("First", FIRST_BODY), ("Second", SECOND_BODY)]);
}

#[test_id(tvaq4c7)]
#[test]
fn a_dwarf_note_after_each_draft_holds_back_neither_done_nor_filing() {
    let Some(w) = World::new() else { return };
    let request = w.create("Ask");
    w.row(&request, &["--ready"]);
    w.session_note(&request, FIRST);
    w.noted("dwarf", &request, RETURNED);
    w.session_note(&request, SECOND);
    // The verdicts are recorded before the note that follows the last draft.
    judge_both(&w, &request);
    w.noted("dwarf", &request, RELEASED);

    let (code, said) = w.file(&request, "First", None, None);
    assert_eq!(code, Some(0), "{said}");
    let (first, body) = w.filed(&request, "First");
    assert!(
        body.ends_with("Open: which colour?; default: red"),
        "{body}"
    );

    let second = format!("{SECOND_BODY}\n");
    let (code, said) = w.file(&request, "Second", Some(&second), Some(&first));
    assert_eq!(code, Some(0), "{said}");
    let (_, body) = w.filed(&request, "Second");
    assert!(body.trim_end().ends_with("Depends: draft 1"), "{body}");
    assert!(!body.contains("Released by dwarf:"), "{body}");

    let (code, said) = w.done(&request);
    assert_eq!(code, Some(0), "{said}");
}

#[test_id(tyigrit)]
#[test]
fn a_draft_sent_again_after_a_dwarf_note_replaces_only_its_own_text() {
    let Some(w) = World::new() else { return };
    let request = returned_request(&w);
    let resent = FIRST.replace("the first thing", "the first thing, corrected");
    w.session_note(&request, &resent);
    let notes = w.notes_of(&request);
    assert_eq!(notes.matches("### Draft: First").count(), 1, "{notes}");
    assert_eq!(notes.matches(RETURNED).count(), 1, "{notes}");
    assert!(
        notes.contains(&format!("{resent}\n{RETURNED}\n")),
        "{notes}"
    );

    let body = FIRST_BODY.replace("the first thing", "the first thing, corrected");
    w.judged(&request, &[("First", &body), ("Second", SECOND_BODY)]);
    let sent = resent.strip_prefix("### Draft: First\n\n").unwrap();
    let (code, said) = w.file(&request, "First", Some(sent), None);
    assert_eq!(code, Some(0), "{said}");
}

#[test_id(t9sxuoc)]
#[test]
fn notes_by_a_dwarf_and_by_bead_sh_after_a_draft_stay_out_of_it() {
    let Some(w) = World::new() else { return };
    let request = w.create("Ask");
    w.row(&request, &["--ready"]);
    w.session_note(&request, FIRST);
    let (code, said) = w.run(|| {
        let mut c = w.command(&testkit::bin_exe("bead"));
        c.env("SPIRA_CONCIERGE", "1")
            .arg("--home")
            .arg(spira_config::resolve::locate_home_for_process().unwrap())
            .args([
                "amend",
                &request,
                "--note",
                "Concierge: checked against sp-x",
            ]);
        c
    });
    assert_eq!(code, Some(0), "{said}");
    w.session_note(&request, SECOND);
    w.noted("dwarf", &request, "Paused by dwarf: test");
    judge_both(&w, &request);

    let (code, said) = w.file(&request, "First", None, None);
    assert_eq!(code, Some(0), "{said}");
    let (first, body) = w.filed(&request, "First");
    assert!(!body.contains("Concierge"), "{body}");
    let (code, said) = w.file(&request, "Second", Some(SECOND_BODY), Some(&first));
    assert_eq!(code, Some(0), "{said}");
    let (code, said) = w.done(&request);
    assert_eq!(code, Some(0), "{said}");
}

#[test_id(t4pjvc4)]
#[test]
fn a_reclaim_note_the_decider_emits_stays_out_of_the_draft_before_it() {
    use decider::{Decider, Effect, Event, Facts, Input};
    use deciders::dead_holder_reclaim::{Config, Decide};
    let Some(w) = World::new() else { return };
    let request = w.create("Ask");
    w.row(&request, &["--ready"]);
    w.session_note(&request, ALONE);
    let facts = Facts {
        reads: [(
            "rows".to_string(),
            format!(
                r#"[{{"bead_id":"{request}","state":"WORKING","version":"7","holder":"dwarf-a@1.2","lease_until":"1","holds":[]}}]"#
            ),
        )]
        .into(),
        published: [(
            deciders::sentinel_wire::LIVENESS.to_string(),
            "{}".to_string(),
        )]
        .into(),
        ..Facts::default()
    };
    let decision = Decide::default().decide(&Input {
        event: &Event::Woke,
        now_ms: 100_000_000,
        facts: Ok(&facts),
        delivered: &[],
        carried: &(),
        config: &Config {
            grace_secs: 10_800,
            off: false,
        },
    });
    let (argv, text) = decision
        .effects
        .iter()
        .filter_map(|e| match e {
            Effect::Request(r) => Some(r),
            _ => None,
        })
        .find_map(|r| {
            let argv = decider::store_argv(&r.input)?;
            (argv[0] == "work").then(|| (argv, decider::store_body(&r.input).unwrap()))
        })
        .expect("the reclaim writes a note");
    // The service hands a store call's body to the verb as its `--stdin` trailer.
    let mut call: Vec<&str> = argv.iter().map(String::as_str).collect();
    call.extend(["--stdin", &text]);
    w.lc(&call);
    assert!(w.notes_of(&request).contains("Reclaimed by CHECK 2:"));
    let writers = w.issue(&request)["metadata"]["note_writers"].to_string();
    assert!(writers.contains(":dead-holder-reclaim;"), "{writers}");

    w.judged(&request, &[("Alone", ALONE_BODY)]);
    let (code, said) = w.file(&request, "Alone", Some(ALONE_BODY), None);
    assert_eq!(code, Some(0), "{said}");
    let (code, said) = w.done(&request);
    assert_eq!(code, Some(0), "{said}");
}

#[test_id(txivgma)]
#[test]
fn a_note_write_that_names_no_writer_is_refused_and_writes_nothing() {
    let Some(w) = World::new() else { return };
    let request = w.create("Ask");
    w.row(&request, &["--ready"]);
    w.session_note(&request, SECOND);
    let before = w.notes_of(&request);
    for argv in [
        &["content", "note", &request, "x"][..],
        &["content", "note", &request, "x", "--writer", "session"],
        &["bd-note", &request, "x"],
        &["work", &request, "note", "x"],
    ] {
        let (code, said) = w.run(|| {
            let mut c = w.command(&testkit::bin_exe("spira-lc"));
            c.args(argv);
            c
        });
        assert_ne!(code, Some(0), "{argv:?}: {said}");
        assert!(said.contains("writer"), "{argv:?}: {said}");
    }
    assert_eq!(w.notes_of(&request), before);
}

#[test_id(tfr6v6r)]
#[test]
fn the_overrule_note_after_the_last_draft_stays_out_of_the_filed_body() {
    let Some(w) = World::new() else { return };
    let request = w.create("Ask");
    w.row(&request, &["--ready"]);
    w.session_note(&request, ALONE);
    let verdict = bead::steward::Verdict {
        call: bead::steward::Call::Return,
        draft: bead::steward::digest(ALONE_BODY),
        text: "no".into(),
    };
    for (mark, value) in [
        (bead::DraftMark::Verdict, verdict.encode()),
        (bead::DraftMark::Declined, "returned by the steward".into()),
    ] {
        let pair = format!("{}={value}", bead::draft_key(mark, "Alone"));
        w.lc(&["content", "update", &request, "--set-metadata", &pair]);
    }
    w.matched(&request, ALONE, "Alone");
    let ruling = w.create("ruling");
    w.row(&ruling, &["--ready"]);
    w.answered("sp-ask1", "file it as written");
    let (code, said) = w.overrule(&[
        &request,
        "file it as written",
        "--ask",
        "sp-ask1",
        "--ruling-item",
        &ruling,
    ]);
    assert_eq!(code, Some(0), "{said}");
    assert!(w.notes_of(&request).contains("Steward return overruled by"));

    let (code, said) = w.file(&request, "Alone", None, None);
    assert_eq!(code, Some(0), "{said}");
    let (_, body) = w.filed(&request, "Alone");
    assert!(!body.contains("overruled"), "{body}");
    assert!(body.contains(ALONE_BODY), "{body}");
}

#[test_id(t6tlt00)]
#[test]
fn the_conversion_cuts_a_living_request_and_imports_every_other_bead_as_stored() {
    let Some(w) = World::new() else { return };
    let owed = returned_request(&w);
    let working = w.create("Working");
    w.row(&working, &["--ready"]);
    w.session_note(&working, ALONE);
    w.noted(
        "dead-holder-reclaim",
        &working,
        "Reclaimed by CHECK 2: the holder's session is gone and never released the claim.",
    );
    let spent = w.create("Spent");
    w.row(&spent, &["--ready"]);
    w.session_note(&spent, ALONE);
    let pair = format!(
        "{}=sp-new",
        bead::draft_key(bead::DraftMark::Filed, "Alone")
    );
    w.lc(&["content", "update", &spent, "--set-metadata", &pair]);
    let other = w.create_labelled("Other", "repo:demo,spira,builder");
    w.row(&other, &["--ready"]);
    w.noted("dwarf", &other, RETURNED);
    let unapplied = w.create("Unapplied");
    w.row(&unapplied, &["--ready"]);
    let replacement = format!("### Replace {other}: Other\n\n## Outcome\nwhole new body");
    w.session_note(&unapplied, &replacement);
    w.noted("dwarf", &unapplied, "Released by dwarf: asked");
    judge_both(&w, &owed);
    w.judged(&spent, &[("Alone", ALONE_BODY)]);
    w.judged(&unapplied, &[("Other", "## Outcome\nwhole new body")]);
    for done in [&owed, &spent, &unapplied] {
        let (code, said) = w.done(done);
        assert_eq!(code, Some(0), "{said}");
    }
    w.forget_writers();
    let stored: Vec<String> = [&spent, &other].map(|id| w.notes_of(id)).into();

    let report = w.lc(&["convert-note-writers"]);
    assert!(report.contains("converted 3 Skuld request(s)"), "{report}");
    let writers = w.issue(&unapplied)["metadata"]["note_writers"].to_string();
    assert!(
        writers.contains(":session;") && writers.ends_with(":dwarf;\""),
        "{writers}"
    );
    assert!(
        report.contains(&format!("imported as stored: {spent}\n")),
        "{report}"
    );
    for (id, before) in [&spent, &other].into_iter().zip(stored) {
        assert_eq!(w.notes_of(id), before);
        let writers = w.issue(id)["metadata"]["note_writers"].to_string();
        assert!(writers.ends_with(":imported;\""), "{writers}");
    }
    let again = w.lc(&["convert-note-writers"]);
    assert!(
        again.contains("converted 0 Skuld request(s), 0 note(s); imported 0"),
        "{again}"
    );

    let (code, said) = w.file(&spent, "Alone", Some(ALONE_BODY), None);
    assert_eq!(code, Some(2), "{said}");
    assert!(
        said.contains("imported as stored") && said.contains(&format!("names {spent}")),
        "{said}"
    );
    let (code, said) = w.file(&owed, "First", None, None);
    assert_eq!(code, Some(0), "{said}");
    let (first, body) = w.filed(&owed, "First");
    assert!(!body.contains("Returned unchanged"), "{body}");
    let (code, said) = w.file(&owed, "Second", None, Some(&first));
    assert_eq!(code, Some(0), "{said}");
    let (_, body) = w.filed(&owed, "Second");
    assert!(!body.contains("Released by dwarf:"), "{body}");
    w.judged(&working, &[("Alone", ALONE_BODY)]);
    let (code, said) = w.file(&working, "Alone", None, None);
    assert_eq!(code, Some(0), "{said}");
    let (_, body) = w.filed(&working, "Alone");
    assert!(!body.contains("CHECK 2"), "{body}");
}
