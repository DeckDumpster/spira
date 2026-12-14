//! `steward depart` against a real store and repository: the entry lands on the issue's authority
//! alone, once, and a refusal or a failed landing leaves the brief and the item as they were.

use spira_test_id::test_id;

use super::{git, World};

const LINE: &str = "- r: example: `src/a.rs`; code: `src/a.rs`";

impl World {
    /// An item drafted from a request with `external_ref`, carrying a recorded departure.
    fn departed(&self, external_ref: &str) -> String {
        let request = self.create("Ask");
        if !external_ref.is_empty() {
            self.lc(&[
                "content",
                "update",
                &request,
                "--external-ref",
                external_ref,
            ]);
        }
        let item = self.create("Draw cards");
        self.row(&item, &["--ready"]);
        let verdict = bead::steward::Verdict {
            call: bead::steward::Call::Departs,
            draft: bead::steward::digest(""),
            text: format!("It draws by hand.\nbrief: \"{LINE}\""),
        };
        for pair in [
            format!("{}={request}", drafts::DRAFTED_BY_KEY),
            format!(
                "{}={}",
                bead::draft_key(bead::DraftMark::Verdict, "Draw cards"),
                verdict.encode()
            ),
        ] {
            self.lc(&["content", "update", &item, "--set-metadata", &pair]);
        }
        self.record_departure(&item);
        item
    }

    fn record_departure(&self, item: &str) {
        self.lc(&[
            "fact",
            "add",
            item,
            "--kind",
            "steward-departure",
            "--actor",
            "steward",
            "--cause",
            "d1 Draw cards",
        ]);
    }

    fn landed(&self, id: &str) {
        let row = self.shown(id);
        let version = row["version"].to_string();
        self.lc(&[
            "event",
            "bead",
            id,
            "--expect",
            row["state"].as_str().expect("a state"),
            "--version",
            version.trim_matches('"'),
            "--actor",
            "t",
            "--kind",
            r#"{"ContentOnBase":{"proof":"ancestry:test"}}"#,
        ]);
        assert_eq!(self.shown(id)["state"], "LANDED");
    }

    fn depart(&self, item: &str) -> (Option<i32>, String) {
        self.run(|| {
            let mut c = self.command(&self.dir().join("bin/steward"));
            // Production sets no stand-in, so the store is reached on its socket.
            c.args(["depart", item]).env_remove("SPIRA_LC_BIN");
            c
        })
    }

    fn carrier(&self, item: &str) -> String {
        let facts = self.lc(&[
            "fact",
            "list",
            "--ids",
            item,
            "--kinds",
            "steward-departure-entry",
        ]);
        let rows: serde_json::Value = serde_json::from_str(&facts).unwrap();
        rows.as_array()
            .unwrap()
            .iter()
            .rev()
            .find_map(|r| r["new_value"].as_str()?.strip_prefix("filed "))
            .expect("a carrier was filed")
            .to_string()
    }

    /// Records `carrier` as filed to carry `item`'s entry, as a run that was cut off would leave it.
    fn filed_to(&self, item: &str, carrier: &str) {
        self.lc(&[
            "fact",
            "add",
            item,
            "--kind",
            "steward-departure-entry",
            "--actor",
            "steward",
            "--cause",
            &format!("filed {carrier}"),
        ]);
    }

    fn brief(&self) -> String {
        git(&self.repo(), &["show", "main:.spira/product.md"])
    }

    fn entries(&self) -> usize {
        self.brief().matches("introduced by ").count()
    }

    fn branches(&self) -> String {
        git(
            &self.repo(),
            &["for-each-ref", "--format=%(refname)", "refs/heads/spira"],
        )
    }
}

#[test_id(thkfdci)]
#[test]
fn a_departure_on_an_issue_sourced_item_is_entered_once_as_a_commit_of_the_brief_alone() {
    let Some(w) = World::served() else { return };
    let item = w.departed("github:o/r#7");
    let before = w.shown(&item)["state"].clone();

    let (code, said) = w.depart(&item);
    assert_eq!(code, Some(0), "{said}");

    let brief = w.brief();
    let entry = brief
        .lines()
        .find(|l| l.contains(&item))
        .expect("an entry names the item");
    assert!(
        entry.contains("github:o/r#7") && entry.contains("example: `src/a.rs`"),
        "{entry}"
    );
    assert_eq!(
        git(&w.repo(), &["diff", "--name-only", "main^", "main"]),
        ".spira/product.md"
    );
    let message = git(&w.repo(), &["log", "-1", "--format=%B", "main"]);
    assert!(
        message.contains("github:o/r#7") && message.contains("It draws by hand."),
        "{message}"
    );
    w.brief_check();
    assert_eq!(w.shown(&item)["state"], before);

    w.record_departure(&item);
    let (code, said) = w.depart(&item);
    assert_eq!(code, Some(0), "{said}");
    assert!(said.contains("already entered"), "{said}");
    assert_eq!(w.entries(), 1, "{}", w.brief());
}

#[test_id(tio0rg2)]
#[test]
fn a_second_departure_from_another_line_gets_its_own_entry_after_the_first_carrier_landed() {
    let Some(w) = World::served() else { return };
    let item = w.departed("");
    let (code, said) = w.depart(&item);
    assert_eq!(code, Some(0), "{said}");
    let first = w.carrier(&item);
    w.landed(&first);

    let verdict = bead::steward::Verdict {
        call: bead::steward::Call::Departs,
        draft: bead::steward::digest("again"),
        text: "It also skips the shared path.\nbrief: \"- s: the second line\"".into(),
    };
    let pair = format!(
        "{}={}",
        bead::draft_key(bead::DraftMark::Verdict, "Draw cards"),
        verdict.encode()
    );
    w.lc(&["content", "update", &item, "--set-metadata", &pair]);
    w.lc(&[
        "fact",
        "add",
        &item,
        "--kind",
        "steward-departure",
        "--actor",
        "steward",
        "--cause",
        "d2 Draw cards",
    ]);
    let (code, said) = w.depart(&item);
    assert_eq!(code, Some(0), "{said}");

    assert_eq!(w.entries(), 2, "{}", w.brief());
    assert!(w.brief().contains("departs from \"s: the second line\""));
    assert_ne!(w.carrier(&item), first);
}

#[test_id(t22chxg)]
#[test]
fn a_departure_on_an_ordinary_item_is_entered_once_as_a_commit_of_the_brief_alone() {
    let Some(w) = World::served() else { return };
    for (n, external_ref) in ["", "github-untrusted:o/r#7"].into_iter().enumerate() {
        let item = w.departed(external_ref);
        let (code, said) = w.depart(&item);
        assert_eq!(code, Some(0), "{external_ref}: {said}");

        let brief = w.brief();
        let entry = brief
            .lines()
            .find(|l| l.contains(&item))
            .expect("an entry names the item");
        assert!(
            entry.ends_with(&format!(
                "introduced by {item}: departs from \"{}\" (accepted, because the steward advises and never blocks)",
                LINE.trim_start_matches("- ")
            )),
            "{entry}"
        );
        assert_eq!(w.entries(), n + 1);
        assert_eq!(
            git(&w.repo(), &["diff", "--name-only", "main^", "main"]),
            ".spira/product.md"
        );
        let message = git(&w.repo(), &["log", "-1", "--format=%B", "main"]);
        assert!(
            message.contains("Authority: law-the-steward-advises-and-never-blocks")
                && message.contains("It draws by hand."),
            "{message}"
        );
        w.brief_check();
    }
    assert_eq!(w.lc(&["list-asks"]).trim(), "[]");
}

#[test_id(tb4x4yb)]
#[test]
fn a_landing_that_fails_leaves_no_branch_no_ask_and_the_item_as_it_was_and_is_tried_again() {
    let Some(w) = World::served() else { return };
    let item = w.departed("github:o/r#7");
    let before = w.shown(&item)["state"].clone();
    let queue = w.dir().join("bin/queue");
    let working = std::fs::read_to_string(&queue).unwrap();
    testkit::write_exe(&queue, "#!/bin/sh\necho 'the gate is red' >&2\nexit 1\n");

    let (code, said) = w.depart(&item);
    assert_eq!(code, Some(2), "{said}");
    assert!(
        said.contains("the gate is red") && said.contains("Exit:"),
        "{said}"
    );
    assert_eq!(w.entries(), 0);
    assert_eq!(w.branches(), "", "no half-made branch");
    let carrier = w.carrier(&item);
    assert!(
        w.shown(&carrier)["holds"].to_string().contains("manual"),
        "no builder can claim the carrier: {}",
        w.shown(&carrier)
    );
    assert_eq!(w.shown(&item)["state"], before);
    assert_eq!(w.lc(&["list-asks"]).trim(), "[]");
    let carriers = w.lc(&[
        "fact",
        "list",
        "--ids",
        &item,
        "--kinds",
        "steward-departure-entry",
    ]);

    testkit::write_exe(&queue, &working);
    let (code, said) = w.depart(&item);
    assert_eq!(code, Some(0), "{said}");
    assert_eq!(w.entries(), 1);
    let after = w.lc(&[
        "fact",
        "list",
        "--ids",
        &item,
        "--kinds",
        "steward-departure-entry",
    ]);
    assert_eq!(
        after.matches("filed ").count(),
        carriers.matches("filed ").count(),
        "one carrier item: {after}"
    );
}

#[test_id(trm1t8o)]
#[test]
fn a_carrier_already_submitted_keeps_its_branch() {
    let Some(w) = World::served() else { return };
    let item = w.departed("github:o/r#7");
    let carrier = w.create("carrier");
    let branch = format!("spira/{carrier}");
    git(&w.repo(), &["branch", &branch, "main"]);
    let tip = git(&w.repo(), &["rev-parse", "main"]);
    w.row(&carrier, &["--submitted-tip", &tip]);
    w.filed_to(&item, &carrier);

    let (code, said) = w.depart(&item);
    assert_eq!(code, Some(0), "{said}");
    assert!(said.contains("on its way"), "{said}");
    assert!(w.branches().contains(&branch), "{}", w.branches());
}

#[test_id(tr9zlq3)]
#[test]
fn a_dropped_carrier_is_replaced() {
    let Some(w) = World::served() else { return };
    let item = w.departed("github:o/r#7");
    let carrier = w.create("carrier");
    w.row(&carrier, &["--ready"]);
    w.lc(&["drop", &carrier, "unwanted"]);
    w.filed_to(&item, &carrier);

    let (code, said) = w.depart(&item);
    assert_eq!(code, Some(0), "{said}");
    assert_ne!(w.carrier(&item), carrier);
    assert_eq!(w.entries(), 1);
}

#[test_id(tk47yeb)]
#[test]
fn a_carrier_that_came_back_is_committed_again_from_the_new_landing_ref() {
    let Some(w) = World::served() else { return };
    let item = w.departed("github:o/r#7");
    let queue = w.dir().join("bin/queue");
    let working = std::fs::read_to_string(&queue).unwrap();
    // The queue takes the branch and lands nothing; the carrier stays claimable.
    testkit::write_exe(&queue, "#!/bin/sh\nexit 0\n");
    let (code, said) = w.depart(&item);
    assert_eq!(code, Some(0), "{said}");
    let branch = format!("spira/{}", w.carrier(&item));
    let first = git(&w.repo(), &["rev-parse", &branch]);

    git(&w.repo(), &["commit", "-q", "--allow-empty", "-m", "moved"]);
    testkit::write_exe(&queue, &working);
    let (code, said) = w.depart(&item);
    assert_eq!(code, Some(0), "{said}");
    assert_ne!(git(&w.repo(), &["rev-parse", "main"]), first);
    assert_eq!(w.entries(), 1);
}
