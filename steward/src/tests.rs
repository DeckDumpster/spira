use std::path::Path;

use testkit::TempDir;

use crate::live::{Absent, Family, Running as Live};
use crate::{machinery, Kind, Running, KINDS};

fn put(root: &Path, rel: &str, text: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

const BASE_TASKS: &str = r#"
pub static TASKS: &[Task] = &[
    Task {
        name: "base-task",
        reads: Reads::Only(&["lifecycle/"]),
        plane: runtime::Plane::Work,
        files: |_| vec![], units: |_| vec![],
        forge: &[],
        period: None,
    },
];
"#;

const BASE_SCHEMA: &str = "CREATE TABLE `base_table` (\n  id INT\n);\n";

const BASE_PUBLISHER: &str = r#"
fn go() {
    let p = Publisher::new("base-pub").unwrap();
    p.publish(Class::State, "base/status", &v);
}
"#;

fn workspace() -> TempDir {
    let ws = TempDir::new("steward-ws");
    put(ws.path(), "spira-runtime/src/tasks/a.rs", BASE_TASKS);
    put(ws.path(), "store/schema.sql", BASE_SCHEMA);
    put(ws.path(), "base-pub/src/lib.rs", BASE_PUBLISHER);
    ws
}

struct Nothing;

impl Live for Nothing {
    fn topic_record(&self) -> Result<Vec<Family>, String> {
        Ok(vec![])
    }
    fn subscriptions(&self) -> Result<Vec<(String, String)>, String> {
        Ok(vec![])
    }
    fn tasks(&self) -> Result<Vec<String>, String> {
        Ok(vec![])
    }
}

fn names(kind: Kind, ws: &Path) -> Vec<String> {
    machinery(kind, ws, &Nothing)
        .unwrap()
        .entries
        .into_iter()
        .map(|e| e.name)
        .collect()
}

fn facts(kind: Kind, ws: &Path, name: &str, fact: &str) -> Vec<String> {
    let answer = machinery(kind, ws, &Nothing).unwrap();
    answer
        .entries
        .into_iter()
        .find(|e| e.name == name)
        .unwrap_or_else(|| panic!("no {name}"))
        .facts
        .get(fact)
        .cloned()
        .unwrap_or_default()
}

#[test_id(taqezu6)]
#[test]
fn a_topic_publisher_added_to_the_code_appears_with_its_publisher() {
    let ws = workspace();
    assert!(!names(Kind::Topics, ws.path()).contains(&"fixture/+/state".to_string()));
    put(ws.path(), "fixture-pub/src/lib.rs", "let p = Publisher::new(\"fixture-pub\")?;\np.publish(Class::State, &format!(\"fixture/{id}/state\"), &v);");
    assert_eq!(
        facts(Kind::Topics, ws.path(), "fixture/+/state", "publisher"),
        ["fixture-pub"]
    );
    assert_eq!(
        names(Kind::Topics, ws.path()),
        ["base/status", "fixture/+/state"]
    );
}

#[test_id(tkls8ab)]
#[test]
fn a_store_table_added_to_the_schema_appears_with_where_it_is_declared() {
    let ws = workspace();
    put(
        ws.path(),
        "store/more.sql",
        "CREATE TABLE IF NOT EXISTS fixture_rows (id INT);",
    );
    assert_eq!(
        names(Kind::Tables, ws.path()),
        ["base_table", "fixture_rows"]
    );
    assert_eq!(
        facts(Kind::Tables, ws.path(), "fixture_rows", "declared in"),
        ["store/more.sql"]
    );
}

#[test_id(te0wv6q)]
#[test]
fn a_task_row_added_to_the_table_appears_with_every_cause_that_wakes_it() {
    let ws = workspace();
    let row = r#"
    Task {
        name: "fixture-task",
        reads: Reads::Looks { wakes: &["asks/", "knobs/"], looks: &["facts/"] },
        plane: runtime::Plane::Work,
        files: |s| vec![s.run.clone()], units: |_| vec![],
        forge: &[runtime::ForgeKind::Checks],
        period: Some(Period::new(Duty::Probe, "why", |_| 5)),
    },
];"#;
    put(
        ws.path(),
        "spira-runtime/src/tasks/a.rs",
        &BASE_TASKS.replace("];", row),
    );
    assert_eq!(
        facts(Kind::Tasks, ws.path(), "fixture-task", "woken by"),
        [
            "a change under store prefix asks/",
            "a change under store prefix knobs/",
            "forge change Checks",
            "its period (Probe)",
            "a change to files it reads"
        ]
    );
    assert_eq!(
        facts(Kind::Tasks, ws.path(), "base-task", "woken by"),
        ["a change under store prefix lifecycle/"]
    );
}

#[test_id(t4cd941)]
#[test]
fn a_task_named_by_a_module_constant_is_listed_under_that_name() {
    let ws = workspace();
    put(
        ws.path(),
        "spira-runtime/src/tasks/a/sweeper.rs",
        "pub const NAME: &str = \"sweep-fixture\";",
    );
    let row = "    Task {\n        name: sweeper::NAME,\n        reads: Reads::None,\n        files: |_| vec![], units: |_| vec![],\n        forge: &[],\n        period: None,\n    },\n];";
    put(
        ws.path(),
        "spira-runtime/src/tasks/a.rs",
        &BASE_TASKS.replace("];", row),
    );
    assert_eq!(
        facts(Kind::Tasks, ws.path(), "sweep-fixture", "woken by"),
        ["nothing declared"]
    );
}

#[test_id(t6bupib)]
#[test]
fn topics_names_a_reader_for_a_topic_a_script_subscribes_to() {
    let ws = workspace();
    put(
        ws.path(),
        "hooks/session.sh",
        "spira-sub add 'base/#' --batch 10m\n",
    );
    assert_eq!(
        facts(Kind::Topics, ws.path(), "base/status", "subscriber"),
        ["hooks/session.sh (code) on base/#"]
    );
}

#[test_id(tcukh1i)]
#[test]
fn a_running_subscriber_and_resident_publisher_join_the_code_answer() {
    struct Running1;
    impl Live for Running1 {
        fn topic_record(&self) -> Result<Vec<Family>, String> {
            Ok(vec![Family {
                family: "base/status".into(),
                resident: vec!["daemon".into()],
            }])
        }
        fn subscriptions(&self) -> Result<Vec<(String, String)>, String> {
            Ok(vec![("concierge".into(), "base/+".into())])
        }
        fn tasks(&self) -> Result<Vec<String>, String> {
            Ok(vec![])
        }
    }
    let ws = workspace();
    let answer = machinery(Kind::Topics, ws.path(), &Running1).unwrap();
    assert_eq!(answer.running, Running::Answered);
    let facts = &answer.entries[0].facts;
    assert_eq!(facts["publisher"], ["base-pub", "daemon (resident)"]);
    assert_eq!(facts["subscriber"], ["concierge (running) on base/+"]);
}

#[test_id(te4ez88)]
#[test]
fn an_unreachable_running_system_gives_a_code_only_answer_marked_as_such() {
    let ws = workspace();
    for kind in [Kind::Topics, Kind::Tasks] {
        let answer = machinery(kind, ws.path(), &Absent("the socket is gone".into())).unwrap();
        assert_eq!(
            answer.running,
            Running::Unreachable("the socket is gone".into())
        );
        assert!(!answer.entries.is_empty());
        assert!(answer.render(ws.path()).contains("from the code only"));
    }
}

#[test_id(t75jrvx)]
#[test]
fn a_kind_that_finds_nothing_is_a_fault_not_an_empty_list() {
    let ws = TempDir::new("steward-empty");
    put(ws.path(), "spira-runtime/src/lib.rs", "");
    for kind in [Kind::Tables, Kind::Topics, Kind::Tasks, Kind::Verbs] {
        let fault = machinery(kind, ws.path(), &Nothing).unwrap_err();
        assert!(fault.contains("the scan is at fault"), "{fault}");
    }
}

#[test_id(ttypf46)]
#[test]
fn an_unknown_kind_is_refused_listing_the_five_kinds() {
    let refusal = "indexes".parse::<Kind>().unwrap_err();
    for kind in KINDS {
        assert!(refusal.contains(kind), "{refusal}");
    }
}

#[test_id(t3hwbg0)]
#[test]
fn a_key_added_to_the_registry_appears_with_its_type_and_group() {
    let ws = workspace();
    put(ws.path(), "spira/conf.d/SPIRA_FIXTURE_KEY", "TYPE=string\nGROUP=fixture\nDOC=a fixture key\nDEFAULT<<'SPIRA_CONF_DEFAULT_EOF'\n    : \"${SPIRA_FIXTURE_KEY:=x}\"\nSPIRA_CONF_DEFAULT_EOF\n");
    assert_eq!(names(Kind::Keys, ws.path()), ["SPIRA_FIXTURE_KEY"]);
    assert_eq!(
        facts(Kind::Keys, ws.path(), "SPIRA_FIXTURE_KEY", "group"),
        ["fixture"]
    );
}

#[test_id(t9va072)]
#[test]
fn a_verb_in_a_tools_usage_text_appears_under_the_tool() {
    let ws = workspace();
    put(
        ws.path(),
        "fixtool/Cargo.toml",
        "[package]\nname = \"fixtool\"\nversion = \"1.0.0\"\n",
    );
    put(
        ws.path(),
        "fixtool/src/cli.rs",
        "pub const HELP: &str = \"\\\nusage: fixtool list [--all]\n       fixtool drop <id>\n\";",
    );
    assert_eq!(
        names(Kind::Verbs, ws.path()),
        ["fixtool drop", "fixtool list"]
    );
}

#[test_id(twod5ne)]
#[test]
fn a_task_named_by_a_constant_in_its_own_file_is_listed_under_that_name() {
    let ws = workspace();
    let row = "    Task {\n        name: NAME,\n        reads: Reads::None,\n        files: |_| vec![], units: |_| vec![],\n        forge: &[],\n        period: None,\n    },\n];\npub const NAME: &str = \"own-name\";";
    put(ws.path(), "spira-runtime/src/tasks/g/own.rs", &BASE_TASKS.replace("];", row));
    assert_eq!(names(Kind::Tasks, ws.path()), ["base-task", "own-name"]);
}
