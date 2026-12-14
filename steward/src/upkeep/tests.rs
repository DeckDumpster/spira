use std::path::Path;

use testkit::TempDir;

use super::*;

fn put(root: &Path, rel: &str, text: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

const PUBLISHER: &str = r#"
fn go() {
    let p = Publisher::new("base-pub").unwrap();
    p.publish(Class::State, "base/status", &v);
}
"#;

const ADDED: &str = r#"
fn go() {
    let p = Publisher::new("fresh-pub").unwrap();
    p.publish(Class::State, "fresh/changed", &v);
}
"#;

const SCHEMA: &str = "CREATE TABLE `base_table` (\n  id INT\n);\n";
const TASKS: &str = "pub static TASKS: &[Task] = &[\n    Task {\n        name: \"base-task\",\n        reads: Reads::Only(&[\"lifecycle/\"]),\n        plane: runtime::Plane::Work,\n        files: |_| vec![], units: |_| vec![],\n        forge: &[],\n        period: None,\n    },\n];\n";
const VERBS: &str =
    "[package]\nname = \"base-pub\"\n\n[[bin]]\nname = \"basetool\"\npath = \"src/main.rs\"\n";
const BRIEF: &str = "## Purpose\nSpira.\n\n## Surfaces\n- Base: served by `base-pub/src/lib.rs`\n\n## Conventions\nnone\n\n## How to run it\n`make`\n\n## Rulings\nnone\n\n## Known departures\nnone\n";

fn tree(extra: bool) -> TempDir {
    let ws = TempDir::new("steward-upkeep");
    put(ws.path(), "spira-runtime/src/tasks/a.rs", TASKS);
    put(ws.path(), "store/schema.sql", SCHEMA);
    put(ws.path(), "base-pub/src/lib.rs", PUBLISHER);
    put(ws.path(), "base-pub/Cargo.toml", VERBS);
    put(
        ws.path(),
        "base-pub/src/main.rs",
        "usage: base-pub go\nfn main() {}\n",
    );
    if extra {
        put(ws.path(), "fresh-pub/src/lib.rs", ADDED);
    }
    ws
}

#[test_id(tu8nq1w)]
#[test]
fn a_topic_publisher_the_landing_added_is_one_amendment_while_a_listed_one_is_none() {
    let (old, new) = (tree(false), tree(true));
    let found = added(old.path(), new.path()).unwrap();
    let names: Vec<&str> = found.iter().map(|(_, e)| e.name.as_str()).collect();
    assert_eq!(names, ["fresh/changed"], "{found:?}");
    let amendments = unlisted(BRIEF, &found);
    assert_eq!(amendments.len(), 1, "{amendments:?}");
    assert_eq!(amendments[0].key, "surface:topic:fresh/changed");
    let text = amendments[0].text.as_deref().unwrap();
    assert!(text.contains("fresh/changed (topic): served by `fresh-pub/src/lib.rs`"));
    assert_eq!(
        spira_config::brief::check(text, &|p| new.path().join(p).exists()),
        vec![],
        "the proposed brief passes the check in the new tree"
    );
    let listed = BRIEF.replace(
        "`base-pub/src/lib.rs`",
        "`base-pub/src/lib.rs`, `fresh-pub/`",
    );
    assert!(unlisted(&listed, &found).is_empty());
    assert!(added(new.path(), new.path()).unwrap().is_empty());
}

#[test_id(tzseqxn)]
#[test]
fn a_departure_the_landed_item_introduced_is_not_proposed_for_striking() {
    let brief = BRIEF.replace(
        "## Known departures\nnone\n",
        "## Known departures\n- introduced by sp-abc123 for github:o/r#7: departs from \"cards are served by `old/cards.rs`\"\n",
    );
    let landed = ["sp-abc123".to_string()];
    let found = spira_config::upkeep::fixed_departures(&brief, &landed, &|_| false, &|_, _| false);
    assert!(found.is_empty(), "{found:?}");
}
