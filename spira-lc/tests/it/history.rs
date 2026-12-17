//! What a content write records of an edit, and `admin-history` moving the long values out of
//! the store, on a real dolt.

use std::io::Write;
use std::process::Stdio;

use serde_json::Value;
use testkit::filing_store::FilingStore;

fn filed(store: &FilingStore, description: &str) -> String {
    store
        .ok(&[
            "content",
            "create",
            "an item with a history",
            "--silent",
            "-l",
            "spira,repo:demo",
            "-d",
            description,
        ])
        .trim()
        .to_string()
}

/// What `spira-lc <args>` printed, given `input` on stdin; it must have succeeded.
fn fed(store: &FilingStore, args: &[&str], input: &str) -> String {
    let mut command = store.command(&testkit::bin_exe("spira-lc"));
    command
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[allow(
        clippy::disallowed_methods,
        reason = "test scaffolding: no scheduler task starts it"
    )]
    let mut child = command.spawn().expect("spira-lc runs");
    let mut stdin = child.stdin.take().expect("a stdin");
    stdin.write_all(input.as_bytes()).expect("the input");
    drop(stdin);
    let out = child.wait_with_output().expect("spira-lc ends");
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn sql(store: &FilingStore, statement: &str) -> Vec<Value> {
    serde_json::from_str(&fed(store, &["admin-store", "sql", "--json"], statement))
        .expect("json rows")
}

/// The `updated` events of `id`, as `(old_value, new_value)`.
fn edits(rows: &[Value]) -> Vec<(Value, Value)> {
    let json = |v: &Value| {
        v.as_str()
            .map(|s| serde_json::from_str(s).expect("json"))
            .unwrap_or(Value::Null)
    };
    rows.iter()
        .filter(|r| r["event_type"] == "updated")
        .map(|r| (json(&r["old_value"]), json(&r["new_value"])))
        .collect()
}

fn events(store: &FilingStore, id: &str) -> Vec<Value> {
    sql(store, &format!("SELECT id, event_type, old_value, new_value FROM events WHERE issue_id = '{id}' ORDER BY created_at, id"))
}

/// `old[..at] + added + old[at + cut..]`, in characters.
fn applied(old: &str, at: usize, cut: &str, added: &str) -> String {
    let head: String = old.chars().take(at).collect();
    let tail: String = old.chars().skip(at + cut.chars().count()).collect();
    format!("{head}{added}{tail}")
}

#[test_id(tm4h2rd)]
#[test]
fn an_edit_of_a_long_text_records_about_the_size_of_the_change() {
    let store = FilingStore::serving("history-size", &[]);
    let long = format!("{} é middle {}", "a".repeat(20_000), "z".repeat(20_000));
    let id = filed(&store, &long);
    let edited = long.replace("é middle", "é changed middle");
    fed(
        &store,
        &["content", "update", &id, "--body-file", "-"],
        &edited,
    );
    store.ok(&[
        "content",
        "note",
        &id,
        "a note's text",
        "--writer",
        "bead.sh",
    ]);
    store.ok(&["content", "update", &id, "-p", "1"]);

    let rows = events(&store, &id);
    let bytes: usize = rows
        .iter()
        .filter(|r| r["event_type"] == "updated")
        .map(|r| {
            r["old_value"].as_str().map_or(0, str::len)
                + r["new_value"].as_str().map_or(0, str::len)
        })
        .sum();
    assert!(bytes < 600, "{bytes} bytes for three small edits: {rows:?}");

    let edits = edits(&rows);
    let (old, new) = edits
        .iter()
        .find(|(_, n)| !n["description_added"].is_null())
        .expect("the description edit");
    let text = |v: &Value| v.as_str().expect("text").to_string();
    let at: usize = new["description_at"]
        .to_string()
        .trim_matches('"')
        .parse()
        .expect("at");
    assert_eq!(
        applied(
            &long,
            at,
            &text(&old["description_cut"]),
            &text(&new["description_added"])
        ),
        edited
    );
    assert!(edits
        .iter()
        .any(|(_, n)| n["notes_added"] == "a note's text" && n["writer"] == "bead.sh"));
}

#[test_id(tb8k5we)]
#[test]
fn moved_values_are_read_back_whole_and_each_reader_of_the_store_gets_what_it_read() {
    let store = FilingStore::serving("history-move", &[]);
    let id = filed(&store, "x");
    let long = "v".repeat(900);
    for (kind, value) in [
        ("updated", long.clone()),
        (
            "status_changed",
            format!("{{\"status\":\"in_progress\",\"pad\":\"{long}\"}}"),
        ),
        ("requeued", long.clone()),
    ] {
        store.content_sql(&format!(
            "INSERT INTO events (id, issue_id, event_type, actor, old_value, new_value, created_at) VALUES (UUID(), '{id}', '{kind}', 'dwarf-1', '{long}', '{value}', UTC_TIMESTAMP())"
        ));
    }
    let before = events(&store, &id);
    let fold = store.ok(&["content", "events", "--id", &id]);
    assert!(
        fold.contains("in_progress") && fold.contains("requeued"),
        "{fold}"
    );
    let dir = store.dir().join("history");
    let dir = dir.to_str().expect("utf-8");

    let said = store.ok(&["admin-history", "move", "--dir", dir]);
    assert!(said.contains("3 rows cut"), "{said}");

    // The claim fold reads the first 120 characters of a state event's new value.
    assert_eq!(store.ok(&["content", "events", "--id", &id]), fold);
    let after = events(&store, &id);
    let row = |rows: &[Value], kind: &str| {
        rows.iter()
            .find(|r| r["event_type"] == kind)
            .expect("the row")
            .clone()
    };
    // The census reads a cause whole.
    assert_eq!(
        row(&after, "requeued")["new_value"],
        row(&before, "requeued")["new_value"]
    );
    assert!(row(&after, "updated")["old_value"].is_null());
    assert_eq!(
        row(&after, "updated")["new_value"].as_str().map(str::len),
        Some(200)
    );

    let shown: Vec<Value> =
        serde_json::from_str(&store.ok(&["admin-history", "show", &id, "--dir", dir]))
            .expect("json");
    assert_eq!(shown.len(), before.len());
    for was in &before {
        let now = shown
            .iter()
            .find(|r| r["id"] == was["id"])
            .expect("the event");
        assert_eq!(now["old_value"], was["old_value"], "{was}");
        assert_eq!(now["new_value"], was["new_value"], "{was}");
    }
    let again = store.ok(&["admin-history", "move", "--dir", dir]);
    assert!(again.contains("0 rows cut"), "{again}");
}

#[test_id(tn6c3qa)]
#[test]
fn a_description_changed_since_it_was_read_is_recorded_whole_on_both_sides() {
    let store = FilingStore::serving("history-stale", &[]);
    let id = filed(&store, "what the row holds");
    let metadata =
        std::fs::read(std::path::Path::new(store.database().0).join(".beads/metadata.json"))
            .expect("the workspace names its database");
    let metadata: Value = serde_json::from_slice(&metadata).expect("json");
    let db = format!("`{}`", metadata["dolt_database"].as_str().expect("a name"));
    let script = spira_lc::script_as_read(
        &["update", &id, "--body-file", "-"],
        "a new tail",
        "a old tail",
        &db,
    );
    fed(&store, &["admin-store", "sql"], &script.join("; "));

    let (old, new) = edits(&events(&store, &id)).pop().expect("the edit");
    assert_eq!(old["description_cut"], "what the row holds");
    assert_eq!(new["description_added"], "a new tail");
    assert_eq!(new["description_at"].to_string().trim_matches('"'), "0");
}
