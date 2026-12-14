//! The gate step's path: `sop alert-runbooks --tree --base` over a real git diff.

use sop::alert_runbooks::{main, ALERTING_DIR, UNJUDGED};
use sop::logic::Report;
use sop::ports::Bd;
use testkit::{git, TempDir};

struct Shelf;

impl Bd for Shelf {
    fn recall(&self, key: &str) -> Option<String> {
        (key == "sop-alarm-held").then(|| "SYMPTOM: s".to_string())
    }
    fn memories_json(&self) -> Option<String> {
        Some(r#"{"sop-alarm-held": "SYMPTOM: s"}"#.to_string())
    }
    fn remember(&self, _: &str, _: &str) -> Result<(), String> {
        unreachable!("the check only reads")
    }
    fn forget(&self, _: &str) -> bool {
        unreachable!("the check only reads")
    }
    fn note(&self, _: &str, _: &str) -> bool {
        unreachable!("the check only reads")
    }
}

fn commit(repo: &TempDir, path: &str, text: &str) {
    std::fs::create_dir_all(repo.join(path).parent().unwrap()).unwrap();
    std::fs::write(repo.join(path), text).unwrap();
    git(repo, &["add", "."]);
    git(repo, &["commit", "-q", "-m", path]);
}

/// A repository whose base holds a good rule and whose `HEAD` is one commit writing `path`.
fn repo(tag: &str, path: &str, text: &str) -> TempDir {
    let repo = TempDir::new(tag);
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "t"]);
    git(&repo, &["config", "user.email", "t@t"]);
    commit(&repo, &rule_file("a.yaml"), &rule("a", "alarm-held"));
    git(&repo, &["branch", "base"]);
    commit(&repo, path, text);
    repo
}

fn rule_file(name: &str) -> String {
    format!("{ALERTING_DIR}/{name}")
}

fn rule(uid: &str, slug: &str) -> String {
    format!("groups:\n  - rules:\n      - uid: {uid}\n        annotations: {{ runbook: {slug} }}\n")
}

fn run(repo: &TempDir, base: &str, store: bool) -> Report {
    let args = ["--tree", &repo.display().to_string(), "--base", base].map(String::from);
    main(&args, &|| {
        assert!(store, "the store was asked for");
        Ok(Box::new(Shelf) as Box<dyn Bd>)
    })
}

#[test_id(tik19t1)]
#[test]
fn a_diff_that_adds_a_rule_with_a_missing_runbook_is_red() {
    let repo = repo(
        "shelf-red",
        &rule_file("b.yaml"),
        &rule("b", "alarm-planted"),
    );

    let r = run(&repo, "base", true);

    assert_eq!(r.code, 1);
    assert_eq!(r.err, ["rule b: runbook alarm-planted is not on the shelf"]);
}

#[test_id(tev5ars)]
#[test]
fn a_diff_that_touches_no_rule_never_asks_for_the_store() {
    let repo = repo("shelf-untouched", "README.md", "x\n");

    let r = run(&repo, "base", false);

    assert_eq!(r.code, 0);
    assert_eq!(
        r.out,
        ["fence: alert-runbooks checked 1 files (0 touched, shelf not read)"]
    );
}

#[test_id(tmw17ao)]
#[test]
fn a_missing_directory_or_an_unknown_base_cannot_be_judged() {
    let empty = TempDir::new("shelf-no-dir");
    assert_eq!(run(&empty, "base", false).code, UNJUDGED);
    let repo = repo("shelf-no-base", "README.md", "x\n");
    assert_eq!(run(&repo, "nowhere", false).code, UNJUDGED);
}
