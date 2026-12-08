#[macro_use]
extern crate spira_test_id;
use std::path::Path;
use std::process::Command;

fn git(dir: &Path, args: &[&str]) {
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
}

fn fixture(with_brief: bool) -> testkit::TempDir {
    let d = testkit::TempDir::new("brief");
    git(d.path(), &["init", "-q", "-b", "main"]);
    std::fs::create_dir_all(d.path().join(".spira")).unwrap();
    std::fs::write(d.path().join("a.txt"), "a").unwrap();
    if with_brief {
        std::fs::write(d.path().join(".spira/product.md"), "old").unwrap();
    }
    git(d.path(), &["add", "-A"]);
    git(d.path(), &["commit", "-q", "-m", "base"]);
    git(d.path(), &["checkout", "-q", "-b", "work"]);
    d
}

fn commit_all(d: &Path) {
    git(d, &["add", "-A"]);
    git(d, &["commit", "-q", "-m", "change"]);
}

fn refused_text(e: &str) -> String {
    work::help::refusal(work::help::R::SubmitBrief, "submit", &[("err", e)])
}

#[test_id(tn4j4g0)]
#[test]
fn a_branch_that_edits_creates_or_deletes_the_brief_is_refused_naming_the_way_through() {
    for (with_brief, change) in [(true, "edit"), (false, "create"), (true, "delete")] {
        let d = fixture(with_brief);
        let brief = d.path().join(".spira/product.md");
        match change {
            "delete" => std::fs::remove_file(&brief).unwrap(),
            _ => std::fs::write(&brief, "new").unwrap(),
        }
        commit_all(d.path());
        let e = work::brief::gate(d.path(), "main").unwrap_err();
        let text = refused_text(&e);
        assert!(
            text.contains(".spira/product.md")
                && text.contains("steward rule")
                && text.contains("ruling"),
            "{change}: {text}"
        );
    }
    assert_eq!(work::REFUSED, 3);
}

#[test_id(tsg25nn)]
#[test]
fn a_branch_that_leaves_the_brief_alone_passes_even_where_a_brief_exists() {
    let d = fixture(true);
    std::fs::write(d.path().join("a.txt"), "b").unwrap();
    commit_all(d.path());
    work::brief::gate(d.path(), "main").unwrap();
}

#[test_id(t8anwrt)]
#[test]
fn an_unresolvable_landing_ref_refuses() {
    let d = fixture(false);
    assert!(work::brief::gate(d.path(), "no-such-ref").is_err());
}
