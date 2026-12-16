//! `work review` end to end: a fake service answering `work show`, and a reviewer that keeps the
//! stdin it was handed.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::process::{Command, Output};

const ITEM: &str = "the item as show prints it\n";
const PLAN: &str = "## The plan\n\n<design path=\"wiki/designs/deck.md\">\nthe design\n</design>\n\n### Sibling items\n\n#### sp-y\n\n## The item's notes\n\nthe builder's note\n";

/// `work review`'s output, and the reviewer's stdin if it ran, when the service answers
/// `show --plan` with the exit code and text of `plan`.
fn reviewed(tag: &str, plan: (i32, &'static str)) -> (Output, Option<String>) {
    let d = testkit::TempDir::new(tag);
    let repo = d.path().join("spira");
    std::fs::create_dir(&repo).unwrap();
    testkit::git(&repo, &["init", "-q", "-b", "work"]);
    testkit::git(&repo, &["commit", "-q", "--allow-empty", "-m", "base"]);

    let sock = d.path().join("lc.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut line = String::new();
            BufReader::new(&stream).read_line(&mut line).unwrap();
            let (code, out) = if line.contains("--plan") {
                plan
            } else {
                (0, ITEM)
            };
            let head = serde_json::json!({"exit_code": code, "len": out.len(), "err_len": 0, "read_ended": true});
            let _ = (&stream).write_all(format!("{head}\n{out}").as_bytes());
        }
    });

    let handed = d.path().join("handed");
    let agent = d.path().join("reviewer");
    testkit::write_exe(
        &agent,
        &format!(
            "#!/bin/sh\ncat > '{}'\necho '{{\"type\":\"result\",\"result\":\"No findings.\"}}'\n",
            handed.display()
        ),
    );
    let toml = spira_config::process::fixture_toml(
        d.path(),
        &[
            ("SPIRA_AGENT", &agent.display().to_string()),
            ("SPIRA_LC_SOCKET", &sock.display().to_string()),
            ("SPIRA_RUN", &d.path().join("run").display().to_string()),
        ],
    );
    let o = Command::new(testkit::bin_exe("work"))
        .args(["review", "--base", "HEAD"])
        .current_dir(&repo)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("SPIRA_HOME", spira_config::process::spira_home())
        .env("SPIRA_TOML", &toml)
        .env("SPIRA_WORK_BEAD_ID", "sp-x")
        .output()
        .unwrap();
    let handed = std::fs::read_to_string(&handed).ok();
    (o, handed)
}

fn reviewed_stdin(tag: &str, plan: &'static str) -> String {
    let (o, handed) = reviewed(tag, (0, plan));
    handed.unwrap_or_else(|| panic!("{}", String::from_utf8_lossy(&o.stderr)))
}

#[test_id(tr2tqf9)]
#[test]
fn a_planned_items_reviewer_reads_the_plan_and_the_notes_between_the_item_and_the_diff() {
    let stdin = reviewed_stdin("work-review-plan", PLAN);
    let at = |s: &str| {
        stdin
            .find(s)
            .unwrap_or_else(|| panic!("{s:?} is missing from:\n{stdin}"))
    };
    let order = [
        at("## Work item"),
        at("the design"),
        at("### Sibling items"),
        at("the builder's note"),
        at("## Diff"),
    ];
    assert!(order.is_sorted(), "{stdin}");
}

#[test_id(tyd4ruv)]
#[test]
fn an_unplanned_items_reviewer_reads_the_item_and_the_diff_alone() {
    assert_eq!(
        reviewed_stdin("work-review-alone", ""),
        "## Work item\n\nthe item as show prints it\n\n## Diff\n\n(the branch has no diff against the base)\n"
    );
}

#[test_id(t88nz5d)]
#[test]
fn a_plan_that_cannot_be_read_refuses_the_review_and_no_reviewer_runs() {
    let (o, handed) = reviewed("work-review-unread", (2, "cannot tell: the store"));
    let err = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(2), "{err}");
    assert!(err.contains("cannot tell: the store"), "{err}");
    assert_eq!(handed, None);
}
