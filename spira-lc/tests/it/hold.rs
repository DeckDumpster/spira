//! A verb the scheduler will not run is refused by lc-serve at once and recorded nowhere.

use crate::{text, FakeControl, Server, World};
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;

const HALTED: &str = r#"{"at":1,"halted":true,"halt":{"reason":"world drain: planted","at":1700000000000},"tasks":[{"name":"broker.exec","mode":"act"}]}"#;
const OBSERVING: &str =
    r#"{"at":1,"halted":false,"tasks":[{"name":"broker.exec","mode":"observe"}]}"#;

fn ask(w: &World, argv: &[&str]) -> (i64, String) {
    let mut s = UnixStream::connect(&w.socket).unwrap();
    s.write_all(format!("{}\n", serde_json::json!(argv)).as_bytes())
        .unwrap();
    let mut buf = String::new();
    s.read_to_string(&mut buf).unwrap();
    let (head, body) = buf.split_once('\n').unwrap_or((&buf, ""));
    let code = serde_json::from_str::<serde_json::Value>(head).unwrap()["exit_code"]
        .as_i64()
        .unwrap();
    (code, body.to_string())
}

/// `ask`, sent again while the scheduler is reported silent: a refusal records nothing, so a
/// host too slow to read the scheduler's answer in time is told apart from one that never answers.
fn ask_unheld(w: &World, argv: &[&str]) -> (i64, String) {
    let mut last = ask(w, argv);
    for _ in 0..200 {
        if !last.1.contains("not answering on") {
            break;
        }
        last = ask(w, argv);
    }
    last
}

fn queued(w: &World) -> String {
    ask(w, &["work-request", "list", "--state", "queued"]).1
}

fn world(control: Option<&'static str>) -> (World, Server) {
    let w = World::new(&[]);
    if let Some(doc) = control {
        FakeControl::answering(&w, doc);
    }
    let server = Server::start(&w);
    let made = w.run(&["create-bead", "sp-a", "--ready"]);
    assert!(made.status.success(), "{}", text(&made.stderr));
    (w, server)
}

fn refused(control: Option<&'static str>, argv: &[&str], names: &[&str]) {
    let (w, _server) = world(control);
    let before = queued(&w);
    let (code, said) = ask(&w, argv);
    assert_eq!(code, 3, "{said}");
    for n in names {
        assert!(said.contains(n), "{n} not in {said}");
    }
    assert!(
        !said.contains("retry") && !said.contains("`spira-lc"),
        "{said}"
    );
    assert_eq!(queued(&w), before, "a refused verb records nothing");
}

#[test_id(tuhvvi8)]
#[test]
fn a_submit_under_a_halt_is_refused_naming_the_halt_who_since_when_and_the_exit() {
    refused(
        Some(HALTED),
        &[
            "work", "sp-a", "submit", "--tip", "abc", "--actor", "builder",
        ],
        &[
            "the world is halted",
            "world drain: planted",
            "since 20",
            "`work note`",
            "world.sh start",
        ],
    );
}

#[test_id(te9tbmq)]
#[test]
fn a_blocked_under_a_halt_is_refused_the_same_way() {
    refused(
        Some(HALTED),
        &[
            "work",
            "sp-a",
            "blocked",
            "q",
            "--default",
            "d",
            "--actor",
            "builder",
        ],
        &["the world is halted"],
    );
}

#[test_id(tmavxql)]
#[test]
fn a_verb_with_broker_exec_in_observe_mode_is_refused_naming_observe_mode() {
    refused(
        Some(OBSERVING),
        &[
            "work", "sp-a", "submit", "--tip", "abc", "--actor", "builder",
        ],
        &["broker.exec is in observe mode"],
    );
}

#[test_id(ttawl3b)]
#[test]
fn a_verb_with_no_scheduler_answering_is_refused_naming_the_socket() {
    refused(
        None,
        &["work", "sp-a", "submit", "--actor", "builder"],
        &["not answering on", "runtime.sock"],
    );
}

#[test_id(tvnkiy3)]
#[test]
fn a_scheduler_that_accepts_and_never_answers_is_refused_naming_the_socket() {
    let w = World::new(&[]);
    let silent = std::os::unix::net::UnixListener::bind(&w.runtime_socket).unwrap();
    std::thread::spawn(move || {
        let held: Vec<_> = silent.incoming().flatten().collect();
        std::thread::park();
        drop(held);
    });
    let server = Server::start(&w);
    let made = w.run(&["create-bead", "sp-a", "--ready"]);
    assert!(made.status.success(), "{}", text(&made.stderr));
    let (code, said) = ask(&w, &["work", "sp-a", "submit", "--actor", "builder"]);
    assert_eq!(
        (code, said.contains("not answering on")),
        (3, true),
        "{said}"
    );
    drop(server);
}

#[test_id(tnnm9i2)]
#[test]
fn a_verb_the_service_answers_itself_keeps_working_under_a_halt() {
    let (w, _server) = world(Some(HALTED));
    let (code, said) = ask(&w, &["work", "sp-a", "show"]);
    assert!(!said.contains("the world is halted"), "{code} {said}");
}

#[test_id(tz8nx1x)]
#[test]
fn a_running_scheduler_has_the_verb_recorded_as_before() {
    let (w, _server) = world(Some(FakeControl::RUNNING));
    let (code, said) = ask_unheld(
        &w,
        &[
            "work",
            "sp-a",
            "blocked",
            "q",
            "--default",
            "d",
            "--actor",
            "builder",
        ],
    );
    assert_eq!(code, 0, "{said}");
    assert!(said.contains("queued wr-"), "{said}");
}
