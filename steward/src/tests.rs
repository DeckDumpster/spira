use std::path::Path;

use testkit::TempDir;

use crate::live::{Absent, Family, Running as Live, Sockets};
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
    for kind in [
        Kind::Tables,
        Kind::Topics,
        Kind::Tasks,
        Kind::Verbs,
        Kind::Keys,
    ] {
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
    put(
        ws.path(),
        "spira-runtime/src/tasks/g/own.rs",
        &BASE_TASKS.replace("];", row),
    );
    assert_eq!(names(Kind::Tasks, ws.path()), ["base-task", "own-name"]);
}

fn serve(socket: &Path, replies: Vec<String>) -> std::thread::JoinHandle<Vec<String>> {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::os::unix::net::UnixListener::bind(socket).unwrap();
    std::thread::spawn(move || {
        let mut asked = Vec::new();
        for body in replies {
            let (stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(&stream).read_line(&mut line).unwrap();
            asked.push(line.trim().to_string());
            let mut stream = &stream;
            write!(stream, "{{\"exit_code\":0,\"len\":{}}}\n{body}", body.len()).unwrap();
        }
        asked
    })
}

#[test_id(tyusiho)]
#[test]
fn the_topic_record_is_read_page_by_page_from_the_store_socket() {
    let dir = TempDir::new("steward-lc");
    let socket = dir.path().join("lc.sock");
    let pages = vec![
        r#"{"topics":[{"family":"a/+","resident":["x"]}],"next":"a/+"}"#.to_string(),
        r#"{"topics":[{"family":"b","resident":[]}],"next":null}"#.to_string(),
    ];
    let server = serve(&socket, pages);
    let record = Sockets {
        lc: Some(socket),
        ..Sockets::default()
    }
    .topic_record()
    .unwrap();
    assert_eq!(
        record,
        [
            Family {
                family: "a/+".into(),
                resident: vec!["x".into()]
            },
            Family {
                family: "b".into(),
                resident: vec![]
            }
        ]
    );
    let asked = server.join().unwrap();
    assert_eq!(asked[0], r#"["topics"]"#);
    assert_eq!(asked[1], r#"["topics","--after","a/+"]"#);
}

#[test_id(tkix3en)]
#[test]
fn the_tasks_the_scheduler_hosts_are_read_from_its_status() {
    let dir = TempDir::new("steward-rt");
    let socket = dir.path().join("rt.sock");
    let server = serve(
        &socket,
        vec![r#"{"tasks":[{"name":"t1"},{"name":"t2"}]}"#.to_string()],
    );
    assert_eq!(
        Sockets {
            runtime: Some(socket),
            ..Sockets::default()
        }
        .tasks()
        .unwrap(),
        ["t1", "t2"]
    );
    assert_eq!(server.join().unwrap(), [r#"["scheduler","status"]"#]);
}

#[test_id(t46oi4s)]
#[test]
fn an_unset_or_dead_socket_is_unreachable_and_the_answer_stays_code_only() {
    let ws = workspace();
    let dir = TempDir::new("steward-dead");
    let dead = Sockets {
        lc: Some(dir.path().join("none.sock")),
        runtime: Some(dir.path().join("none.sock")),
        sub_dir: Some(dir.path().join("nodir")),
    };
    for sockets in [dead, Sockets::default()] {
        for kind in [Kind::Topics, Kind::Tasks] {
            let answer = machinery(kind, ws.path(), &sockets).unwrap();
            assert!(
                matches!(answer.running, Running::Unreachable(_)),
                "{kind:?}"
            );
            assert!(!answer.entries.is_empty());
        }
    }
}

#[test_id(takl7g9)]
#[test]
fn a_subscribers_saved_set_names_a_reader_of_a_fixture_topic() {
    let subs = TempDir::new("steward-subs");
    put(
        subs.path(),
        "concierge.subs",
        r#"{"next":3,"subs":[{"id":"s1","filter":"base/#"},{"id":"s2","at_ms":5}]}"#,
    );
    put(subs.path(), "concierge.sock", "not a set");
    let sockets = Sockets {
        sub_dir: Some(subs.path().to_path_buf()),
        ..Sockets::default()
    };
    assert_eq!(
        sockets.subscriptions().unwrap(),
        [("concierge".to_string(), "base/#".to_string())]
    );
}

#[test_id(thrsrgb)]
#[test]
fn a_cfg_test_import_does_not_hide_what_follows_and_a_test_module_stays_out() {
    let ws = TempDir::new("steward-cfg");
    put(ws.path(), "store/a.rs", "#[cfg(test)]\nuse x::y;\nconst A: &str = \"CREATE TABLE real_one (id INT)\";\n#[cfg(test)]\nmod tests {\n    const B: &str = \"CREATE TABLE test_only (id INT)\";\n}\n");
    assert_eq!(names(Kind::Tables, ws.path()), ["real_one"]);
}

#[test_id(tymsyqz)]
#[test]
fn the_command_line_refuses_an_unknown_kind_with_the_five_and_exits_one_on_an_empty_scan() {
    let ws = workspace();
    let argv = |words: &[&str]| words.iter().map(|w| w.to_string()).collect::<Vec<_>>();
    let (code, why) = crate::cli::answer(&argv(&["indexes"])).unwrap_err();
    assert_eq!(code, 2);
    assert!(KINDS.iter().all(|k| why.contains(k)), "{why}");
    let checkout = ws.path().to_str().unwrap();
    assert!(
        crate::cli::answer(&argv(&["tables", "--checkout", checkout]))
            .unwrap()
            .contains("base_table")
    );
    let empty = TempDir::new("steward-cli-empty");
    put(empty.path(), "spira-runtime/src/lib.rs", "");
    let (code, _) = crate::cli::answer(&argv(&[
        "tables",
        "--checkout",
        empty.path().to_str().unwrap(),
    ]))
    .unwrap_err();
    assert_eq!(code, 1);
}
