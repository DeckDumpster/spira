#[macro_use]
extern crate spira_test_id;
use std::path::{Path, PathBuf};
use std::process::Command;

use testkit::filing_store::FilingStore;

const BRIEF: &str = "## Purpose\nA tool.\n## Surfaces\n- a: `src/a.rs`\n## Conventions\n- r: example: `src/a.rs`; code: `src/a.rs`\n## How to run it\nrun\n## Rulings\n- 2026-12-05: \"approved\"\n## Known departures\nnone\n";
#[path = "overrule_binary/departure.rs"]
mod departure;
#[path = "overrule_binary/draft_notes.rs"]
mod draft_notes;
#[path = "overrule_binary/look.rs"]
mod look;
#[path = "overrule_binary/verbs.rs"]
mod verbs;

const DRAFT: &str = "## Build\nthe thing";

fn git(dir: &Path, args: &[&str]) -> String {
    let o = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

/// A product repository and a real store; its `queue` lands the branch it is handed.
struct World {
    store: FilingStore,
}

impl World {
    /// `None` where there is no dolt.
    fn new() -> Option<World> {
        World::over(|| FilingStore::unserved("steward-overrule", &[]))
    }

    /// Served as production is, so that `work file` receives its body.
    fn served() -> Option<World> {
        World::over(|| FilingStore::serving("steward-depart", &[]))
    }

    fn over(store: impl FnOnce() -> FilingStore) -> Option<World> {
        if testkit::filing_store::dolt().is_none() {
            eprintln!("SKIP: no dolt in TESTDB_DOLT, on PATH or in ~/spira-env/bin");
            return None;
        }
        let w = World { store: store() };
        let repo = w.repo();
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::create_dir_all(repo.join(".spira")).unwrap();
        std::fs::write(repo.join("src/a.rs"), "").unwrap();
        std::fs::write(repo.join(".spira/product.md"), BRIEF).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "base"]);
        std::fs::create_dir_all(w.dir().join("bin")).unwrap();
        // Copied by a child, so no fork here holds a write handle on a program about to run.
        let copied = Command::new("cp")
            .arg(testkit::bin_exe("steward"))
            .arg(w.dir().join("bin/steward"))
            .status()
            .unwrap();
        assert!(copied.success());
        testkit::write_exe(
            w.dir().join("bin/queue"),
            &format!(
                "#!/bin/sh\ngit -C '{}' merge -q --ff-only \"$2\"\n",
                repo.display()
            ),
        );
        std::fs::write(
            w.dir().join("repos"),
            format!("demo|{}|queue.local|main||\n", repo.display()),
        )
        .unwrap();
        Some(w)
    }

    fn dir(&self) -> &testkit::TempDir {
        self.store.dir()
    }

    fn command(&self, program: &Path) -> Command {
        self.store.command(program)
    }

    fn repo(&self) -> PathBuf {
        self.dir().join("repo")
    }

    /// Runs the command `make` builds. A guard step cut by the served deadline answers before
    /// anything is written, so on a loaded host that answer alone is asked again, as its callers do.
    fn run_split(&self, make: impl Fn() -> Command) -> (Option<i32>, String, String) {
        let mut tries = 0;
        loop {
            let out = make().output().unwrap();
            let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
            let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
            tries += 1;
            let overran = format!("{stdout}{stderr}");
            if tries < 8
                && overran.contains("cannot tell:")
                && overran.contains("against its bound of")
            {
                continue;
            }
            return (out.status.code(), stdout, stderr);
        }
    }

    fn run(&self, make: impl Fn() -> Command) -> (Option<i32>, String) {
        let (code, stdout, stderr) = self.run_split(make);
        (code, format!("{stdout}{stderr}"))
    }

    fn lc(&self, args: &[&str]) -> String {
        let (code, said) = self.run(|| {
            let mut c = self.command(&testkit::bin_exe("spira-lc"));
            c.args(args);
            c
        });
        assert_eq!(code, Some(0), "{args:?}: {said}");
        said
    }

    fn create(&self, title: &str) -> String {
        self.create_labelled(title, "repo:demo,spira,draft")
    }

    fn create_labelled(&self, title: &str, labels: &str) -> String {
        let (code, said, err) = self.run_split(|| {
            let mut c = self.command(&testkit::bin_exe("spira-lc"));
            c.args(["content", "create", title, "--silent"])
                .args(["-l", labels]);
            c
        });
        assert_eq!(code, Some(0), "{said}{err}");
        said.lines().last().unwrap().trim().to_string()
    }

    /// A note the bead's own session writes, as `work note` sends it.
    fn session_note(&self, id: &str, text: &str) {
        self.lc(&["work", id, "note", text, "--writer", "session"]);
    }

    fn row(&self, id: &str, extra: &[&str]) {
        let mut args = vec!["create-bead", id, "--repo", "demo"];
        args.extend(extra);
        self.lc(&args);
    }

    fn shown(&self, id: &str) -> serde_json::Value {
        let out = self.lc(&["show", id]);
        serde_json::Deserializer::from_str(&out)
            .into_iter::<serde_json::Value>()
            .next()
            .unwrap()
            .unwrap()["bead"]
            .clone()
    }

    fn answered(&self, ask: &str, quote: &str) {
        self.lc(&["create-ask", ask]);
        self.lc(&[
            "close-ask",
            ask,
            "--exit",
            "answered",
            "--quote",
            quote,
            "--actor",
            "pat",
            "--channel",
            "pane",
        ]);
    }

    fn overrule(&self, args: &[&str]) -> (Option<i32>, String) {
        self.run(|| {
            let mut c = self.command(&self.dir().join("bin/steward"));
            c.arg("overrule").args(args);
            c
        })
    }

    /// A source-check `match` over the draft `title` as `notes` holds it.
    fn matched(&self, request: &str, notes: &str, title: &str) {
        let record = bead::source_check::Record {
            call: bead::source_check::Call::Match,
            judged: vec![bead::source_check::Judged {
                title: title.into(),
                digest: bead::steward::digest(
                    &bead::source_check::body_of(&drafted(notes), title).unwrap(),
                ),
            }],
            ledger: serde_json::json!({}),
        };
        let pair = format!("{}={}", record.key(), record.encode());
        self.lc(&["content", "update", request, "--set-metadata", &pair]);
    }

    fn file_draft(&self, request: &str, body: &Path) -> (Option<i32>, String) {
        self.run(|| {
            let mut c = self.command(&testkit::bin_exe("bead"));
            c.env("SPIRA_CONCIERGE", "1")
                .arg("--home")
                .arg(spira_config::resolve::locate_home_for_process().unwrap())
                .args(["file", "T", "--for", "builder", "--repo", "demo"])
                .args(["--drafted-by", request, "--body-file"])
                .arg(body);
            c
        })
    }

    fn rulings(&self) -> Vec<String> {
        let brief = git(&self.repo(), &["show", "main:.spira/product.md"]);
        brief
            .split("## Rulings\n")
            .nth(1)
            .unwrap()
            .lines()
            .take_while(|l| !l.starts_with("## "))
            .filter(|l| l.starts_with("- "))
            .map(str::to_string)
            .collect()
    }

    fn brief_check(&self) {
        let said = self.run(|| {
            let mut c = self.command(&self.dir().join("bin/steward"));
            c.arg("brief-check").arg(self.repo());
            c
        });
        assert_eq!(said, (Some(0), String::new()));
    }

    /// A submitted item whose tip the steward returned.
    fn returned_change(&self) -> (String, String) {
        let id = self.create("Draw cards");
        git(
            &self.repo(),
            &["checkout", "-q", "-b", &format!("spira/{id}")],
        );
        git(
            &self.repo(),
            &["commit", "-q", "--allow-empty", "-m", "work"],
        );
        let tip = git(&self.repo(), &["rev-parse", "HEAD"]);
        git(&self.repo(), &["checkout", "-q", "main"]);
        self.row(&id, &["--submitted-tip", &tip]);
        self.lc(&[
            "fact",
            "add",
            &id,
            "--kind",
            "steward-verdict",
            "--actor",
            "steward",
            "--cause",
            &format!("{tip} return\nit draws by hand"),
        ]);
        let version = self.shown(&id)["version"].to_string();
        let red = format!(
            r#"{{"GateRed":{{"tip":"{tip}","reason":"policy-violation","step":"steward"}}}}"#
        );
        self.lc(&[
            "event",
            "bead",
            &id,
            "--expect",
            "SUBMITTED",
            "--version",
            version.trim_matches('"'),
            "--actor",
            "steward",
            "--kind",
            &red,
        ]);
        assert_eq!(self.shown(&id)["state"], "REWORK");
        (id, tip)
    }
}

#[test_id(t22gjmw)]
#[test]
fn a_returned_change_is_admitted_at_its_tip_and_the_why_lands_as_a_ruling() {
    let Some(w) = World::new() else { return };
    let (id, tip) = w.returned_change();
    let ruling = w.create("ruling");
    w.row(&ruling, &["--ready"]);
    w.answered("sp-ask1", "ship it, hand drawing is fine here");

    let args = [
        id.as_str(),
        "hand drawing is fine here",
        "--ask",
        "sp-ask1",
        "--ruling-item",
        &ruling,
    ];
    let (code, said) = w.overrule(&args);
    assert_eq!(code, Some(0), "{said}");
    let row = w.shown(&id);
    assert_eq!(
        (row["state"].as_str(), row["tip"].as_str()),
        (Some("SUBMITTED"), Some(tip.as_str())),
        "{row}"
    );
    let facts = w.lc(&["fact", "list", "--ids", &id, "--kinds", "steward-overrule"]);
    assert!(
        facts.contains("authority=ask:sp-ask1") && facts.contains("hand drawing is fine here"),
        "{facts}"
    );
    let rulings = w.rulings();
    assert_eq!(rulings.len(), 2, "{rulings:?}");
    let entry = &rulings[1];
    assert!(
        entry.contains("\"hand drawing is fine here\"") && entry.contains(&id),
        "{entry}"
    );
    assert!(entry.starts_with("- 20"), "dated: {entry}");
    w.brief_check();

    let (code, said) = w.overrule(&args);
    assert_eq!(code, Some(3), "{said}");
    assert!(said.contains("already overruled"), "{said}");
    assert_eq!(w.rulings().len(), 2);
}

#[test_id(to1apao)]
#[test]
fn an_overrule_without_authority_a_why_a_return_or_the_returned_tip_changes_nothing() {
    let Some(w) = World::new() else { return };
    let (id, _) = w.returned_change();
    let plain = w.create("never returned");
    w.row(&plain, &["--ready"]);
    w.answered("sp-ask1", "fine");

    let refused = |args: &[&str], say: &str| {
        let (code, said) = w.overrule(args);
        assert_eq!(code, Some(3), "{args:?}: {said}");
        assert!(said.contains(say) && said.contains("Exit:"), "{said}");
    };
    refused(&[&id, "fine"], "a session's account");
    refused(&[&id, " ", "--ask", "sp-ask1"], "the why is empty");
    refused(
        &[&id, "words never said", "--ask", "sp-ask1"],
        "does not say the why",
    );
    refused(&[&plain, "fine", "--ask", "sp-ask1"], "no standing");

    git(&w.repo(), &["checkout", "-q", &format!("spira/{id}")]);
    git(&w.repo(), &["commit", "-q", "--allow-empty", "-m", "more"]);
    git(&w.repo(), &["checkout", "-q", "main"]);
    refused(&[&id, "fine", "--ask", "sp-ask1"], "binds");

    assert_eq!(w.shown(&id)["state"], "REWORK");
    assert_eq!(w.rulings().len(), 1);
}

#[test_id(td24f6s)]
#[test]
fn a_returned_draft_files_after_the_overrule_and_the_why_lands_as_a_ruling() {
    let Some(w) = World::new() else { return };
    let request = w.create("Ask");
    w.row(&request, &["--ready"]);
    let note = format!("### Draft: T\n\n{DRAFT}\n");
    let verdict = bead::steward::Verdict {
        call: bead::steward::Call::Return,
        draft: bead::steward::digest(DRAFT),
        text: "no".into(),
    };
    for (mark, value) in [
        (bead::DraftMark::Verdict, verdict.encode()),
        (bead::DraftMark::Declined, "returned by the steward".into()),
    ] {
        let pair = format!("{}={value}", bead::draft_key(mark, "T"));
        w.lc(&["content", "update", &request, "--set-metadata", &pair]);
    }
    w.session_note(&request, &note);
    w.matched(&request, &note, "T");
    let ruling = w.create("ruling");
    w.row(&ruling, &["--ready"]);
    w.answered("sp-ask1", "file it as written");

    let body = w.dir().join("draft.md");
    std::fs::write(&body, DRAFT).unwrap();
    let file = || w.file_draft(&request, &body);
    let (code, said) = file();
    assert_eq!(code, Some(2), "{said}");
    assert!(said.contains("declined: returned by the steward"), "{said}");

    let (code, said) = w.overrule(&[
        &request,
        "file it as written",
        "--ask",
        "sp-ask1",
        "--ruling-item",
        &ruling,
    ]);
    assert_eq!(code, Some(0), "{said}");
    let (code, said) = file();
    assert_eq!(code, Some(0), "{said}");
    let rulings = w.rulings();
    assert_eq!(rulings.len(), 2, "{rulings:?}");
    assert!(
        rulings[1].contains("\"file it as written\"") && rulings[1].contains(&request),
        "{rulings:?}"
    );
    w.brief_check();
}

#[test_id(tisv1x7)]
#[test]
fn an_overrule_of_a_request_without_a_match_admits_its_drafts_and_records_the_why() {
    let Some(w) = World::new() else { return };
    let request = w.create("Ask");
    w.row(&request, &["--ready"]);
    w.session_note(&request, &format!("### Draft: T\n\n{DRAFT}\n"));
    let fits = bead::steward::Verdict {
        call: bead::steward::Call::Fits,
        draft: bead::steward::digest(DRAFT),
        text: String::new(),
    };
    let pair = format!(
        "{}={}",
        bead::draft_key(bead::DraftMark::Verdict, "T"),
        fits.encode()
    );
    w.lc(&["content", "update", &request, "--set-metadata", &pair]);
    w.answered("sp-ask1", "the source is the operator's own words");
    let body = w.dir().join("draft.md");
    std::fs::write(&body, DRAFT).unwrap();

    let (code, said) = w.file_draft(&request, &body);
    assert_eq!(code, Some(2), "{said}");
    assert!(said.contains("steward overrule"), "{said}");

    let (code, said) = w.overrule(&[&request, "the source is the operator's own words"]);
    assert_eq!(code, Some(3), "{said}");
    let held = w.lc(&["content", "show", &request, "--json"]);
    assert!(!held.contains("source_check_overrule."), "{held}");
    let (code, said) = w.file_draft(&request, &body);
    assert_eq!(code, Some(2), "{said}");

    let (code, said) = w.overrule(&[
        &request,
        "the source is the operator's own words",
        "--ask",
        "sp-ask1",
    ]);
    assert_eq!(code, Some(0), "{said}");
    let held = w.lc(&["content", "show", &request, "--json"]);
    assert!(
        held.contains("source_check_overrule.") && held.contains("the source is the operator"),
        "{held}"
    );
    let (code, said) = w.file_draft(&request, &body);
    assert_eq!(code, Some(0), "{said}");
    assert_eq!(w.rulings().len(), 1, "no ruling is written to the brief");
}

fn drafted(note: &str) -> bead::Session {
    bead::notes::Notebook::session(&[note]).read()
}

/// A Skuld request that reviews the follow-up it blocks, gaps recorded on its one draft and the
/// review held: the request and the follow-up.
fn held_review(w: &World, title: &str) -> (String, String) {
    let request = w.create(&format!("Draft: {title}"));
    w.row(&request, &["--ready"]);
    let follow = w.create_labelled(title, "repo:demo,spira,builder");
    w.row(&follow, &["--ready"]);
    w.lc(&[
        "content", "dep", "add", &follow, &request, "--type", "blocks",
    ]);
    let note = format!("### Draft: {title}\n\n{DRAFT}\n");
    w.session_note(&request, &note);
    let marks = [(
        bead::draft_key(bead::DraftMark::Held, title),
        follow.clone(),
    )];
    for (key, value) in marks {
        w.lc(&[
            "content",
            "update",
            &request,
            "--set-metadata",
            &format!("{key}={value}"),
        ]);
    }
    let held_why = format!("{} {request} waits", bead::source_check::HOLD_WHY);
    w.lc(&[
        "hold",
        &follow,
        "manual",
        "--reason",
        &held_why,
        "--purpose",
        "sequence",
    ]);
    let record = bead::source_check::Record {
        call: bead::source_check::Call::Gaps(1),
        judged: vec![bead::source_check::Judged {
            title: title.into(),
            digest: bead::steward::digest(
                &bead::source_check::body_of(&drafted(&note), title).unwrap(),
            ),
        }],
        ledger: serde_json::json!({}),
    };
    let pair = format!("{}={}", record.key(), record.encode());
    w.lc(&["content", "update", &request, "--set-metadata", &pair]);
    (request, follow)
}

#[test_id(tfxn3rk)]
#[test]
fn an_overrule_of_a_request_with_a_held_review_applies_it_by_the_request_or_its_follow_up() {
    let Some(w) = World::new() else { return };
    w.answered("sp-ask1", "apply it as the draft stands");
    let why = "apply it as the draft stands";
    for (title, by_follow_up) in [("Fix cards", false), ("Fix decks", true)] {
        let (request, follow) = held_review(&w, title);
        let named = if by_follow_up { &follow } else { &request };

        let (code, said) = w.overrule(&[named, why]);
        assert_eq!(code, Some(3), "{said}");
        let before = w.lc(&["content", "show", &follow, "--json"]);
        assert!(!before.contains("Drafted by Skuld"), "{before}");
        assert!(
            w.shown(&follow)["holds"].to_string().contains("manual"),
            "still held"
        );

        let (code, said) = w.overrule(&[named, why, "--ask", "sp-ask1"]);
        assert_eq!(code, Some(0), "{said}");
        let after = w.lc(&["content", "show", &follow, "--json"]);
        assert!(
            after.contains(&format!("Drafted by Skuld: {request}")) && after.contains("the thing"),
            "{after}"
        );
        assert_eq!(w.shown(&follow)["holds"], "[]", "released");
        let held = w.lc(&["content", "show", &request, "--json"]);
        assert!(
            held.contains("source_check_overrule.") && held.contains(why),
            "{held}"
        );
        let (code, said) = w.overrule(&[named, why, "--ask", "sp-ask1"]);
        assert_eq!(code, Some(3), "{said}");
    }
}
