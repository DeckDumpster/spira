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

    fn depart(&self, item: &str) -> (Option<i32>, String) {
        self.run(|| {
            let mut c = self.command(&self.dir().join("bin/steward"));
            // Production sets no stand-in, so the store is reached on its socket.
            c.args(["depart", item]).env_remove("SPIRA_LC_BIN");
            c
        })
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

#[test_id(to27tmy)]
#[test]
fn a_departure_whose_request_is_no_trusted_issue_leaves_the_brief_alone() {
    let Some(w) = World::served() else { return };
    for external_ref in ["", "github-untrusted:o/r#7"] {
        let item = w.departed(external_ref);
        let (code, said) = w.depart(&item);
        assert_eq!(code, Some(3), "{external_ref}: {said}");
        assert!(said.contains("Exit:"), "{said}");
    }
    assert_eq!(w.entries(), 0);
    assert_eq!(w.branches(), "");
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
