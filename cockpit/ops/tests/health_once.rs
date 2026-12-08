//! `health once` as an operator runs it: it prints the ops pane's own tree, drawn from the
//! document the scheduler keeps, at the size asked for.

#[macro_use]
extern crate spira_test_id;
use cockpit_ops::lcview::{document_path, Meta, Row, Snapshot};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

fn plant(view_dir: &std::path::Path, now: i64) {
    let row = Row {
        id: "sp-a".into(),
        state: "WORKING".into(),
        holder: Some("1@1".into()),
        since: now - 90,
        updated_at: now - 90,
        repo: "spira".into(),
        ..Default::default()
    };
    let doc = Snapshot {
        now,
        good_at: now,
        rows: vec![row],
        meta: [(
            "sp-a".to_string(),
            Meta {
                title: "title of sp-a".into(),
                priority: Some(1),
                ..Default::default()
            },
        )]
        .into(),
        world: "plane work: RUNNING".into(),
        ..Default::default()
    };
    std::fs::create_dir_all(view_dir).unwrap();
    std::fs::write(document_path(view_dir), serde_json::to_vec(&doc).unwrap()).unwrap();
}

fn plain(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            for e in chars.by_ref() {
                if e.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn health(runtime: &std::path::Path, run: &std::path::Path, args: &[&str]) -> String {
    let out = Command::new(testkit::bin_exe("health"))
        .args(args)
        .env_clear()
        .env("XDG_RUNTIME_DIR", runtime)
        .env("SPIRA_RUN", run)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

#[test_id(tzu1gvi)]
#[test]
fn health_once_prints_the_ops_panes_tree_at_the_size_it_is_given() {
    let dir = testkit::TempDir::new("health-once");
    let (runtime, run) = (dir.path().join("runtime"), dir.path().join("run"));
    let view_dir = spira_config::cockpit_view_dir(&runtime);
    plant(&view_dir, unix_now());
    let printed = health(&runtime, &run, &["once", "30", "100"]);

    assert!(
        plain(printed.lines().next().unwrap()).starts_with("SPIRA "),
        "the first line is the pane's banner: {printed}"
    );
    assert!(
        plain(&printed).contains("title of sp-a"),
        "the pane's rows are drawn: {printed}"
    );
    assert!(printed.lines().count() <= 30, "{printed}");
}
