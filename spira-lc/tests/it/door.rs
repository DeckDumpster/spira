use crate::{text, FakeControl, Server, World};
use spira_store::session_door::{Binding, SessionDoor};
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;

/// The raw bytes the service or a door answers one request line (and its body) with.
fn raw(socket: &Path, request: &[u8]) -> String {
    let mut s = UnixStream::connect(socket).expect("the address answers");
    s.write_all(request).unwrap();
    let mut buf = Vec::new();
    s.read_to_end(&mut buf).unwrap();
    String::from_utf8_lossy(&buf).into_owned()
}

fn line(argv: &[&str]) -> Vec<u8> {
    format!("{}\n", serde_json::json!(argv)).into_bytes()
}

fn with_head(argv: &[&str], body: &str, request_id: &str) -> Vec<u8> {
    let head = serde_json::json!({"argv": argv, "len": body.len(), "request_id": request_id});
    format!("{head}\n{body}").into_bytes()
}

fn code(answer: &str) -> i64 {
    let head = answer.lines().next().unwrap();
    serde_json::from_str::<serde_json::Value>(head).unwrap()["exit_code"]
        .as_i64()
        .unwrap()
}

fn door_for(w: &World, item: &str) -> SessionDoor {
    SessionDoor::open(
        &w.dir.join("door.sock"),
        &w.socket,
        Binding {
            item: item.into(),
            persona: "builder".into(),
            is_item_id: Box::new(|s| s.starts_with("sp-")),
        },
    )
    .expect("the door opens")
}

pub fn two_beads() -> (World, Server) {
    two_beads_declaring(&[])
}

pub fn two_beads_declaring(declare: &[(&str, &str)]) -> (World, Server) {
    let w = World::new(declare);
    FakeControl::answering(&w, FakeControl::RUNNING);
    let server = Server::start(&w);
    for id in ["sp-a", "sp-b"] {
        let made = w.run(&["create-bead", id, "--ready"]);
        assert!(made.status.success(), "{}", text(&made.stderr));
    }
    (w, server)
}

fn history_rows(w: &World, id: &str) -> usize {
    let shown = w.run(&["history", id, "--machine", "bead"]);
    let v: serde_json::Value = serde_json::from_slice(&shown.stdout).unwrap();
    v.as_array()
        .map(Vec::len)
        .or_else(|| v["history"].as_array().map(Vec::len))
        .unwrap()
}

pub fn event_argv(w: &World, id: &str) -> Vec<String> {
    let shown = w.run(&["show", id]);
    let v: serde_json::Value = serde_json::from_slice(&shown.stdout).unwrap();
    let kind = serde_json::json!({"Claim": {"holder": "h", "lease_until": 4102444800i64}});
    [
        "event",
        "bead",
        id,
        "--expect",
        v["bead"]["state"].as_str().unwrap(),
        "--version",
        v["bead"]["version"].as_str().unwrap(),
        "--actor",
        "test",
        "--kind",
        &kind.to_string(),
    ]
    .map(String::from)
    .to_vec()
}

fn event_on(w: &World, id: &str) -> Vec<u8> {
    let argv = event_argv(w, id);
    line(&argv.iter().map(String::as_str).collect::<Vec<_>>())
}

#[test_id(tn06kgk)]
#[test]
fn a_request_for_another_item_is_refused_at_the_door_and_the_session_own_item_answers_as_on_the_service(
) {
    let (w, _server) = two_beads();
    let door = door_for(&w, "sp-a");
    let show = line(&["work", "sp-a", "show"]);
    assert_eq!(raw(door.path(), &show), raw(&w.socket, &show));
    let note = line(&[
        "work", "sp-a", "note", "hello", "--writer", "session", "--actor", "builder",
    ]);
    assert_eq!(raw(door.path(), &note), raw(&w.socket, &note));
    let note_on_b = line(&[
        "work", "sp-b", "note", "hello", "--writer", "session", "--actor", "builder",
    ]);
    let at_door = raw(door.path(), &note_on_b);
    assert_eq!(code(&at_door), 3, "{at_door}");
    assert!(
        at_door.contains("sp-b") && at_door.contains("sp-a"),
        "{at_door}"
    );
    assert_ne!(
        code(&raw(&w.socket, &note_on_b)),
        3,
        "the service itself takes a note on any item"
    );
}

#[test_id(txifxwg)]
#[test]
fn another_persona_and_a_verb_that_is_not_work_are_refused_and_nothing_is_applied() {
    let (w, _server) = two_beads();
    let door = door_for(&w, "sp-a");
    let before = history_rows(&w, "sp-a");
    let event = event_on(&w, "sp-a");
    let as_steward = line(&["work", "sp-a", "done", "--actor", "steward"]);
    for refused in [&event, &as_steward] {
        let said = raw(door.path(), refused);
        assert_eq!(code(&said), 3, "{said}");
    }
    assert_eq!(history_rows(&w, "sp-a"), before);
    let direct = raw(&w.socket, &event);
    assert_eq!(
        code(&direct),
        0,
        "the same event applies on the service: {direct}"
    );
    assert_eq!(history_rows(&w, "sp-a"), before + 1);
}

#[test_id(ta6ygvb)]
#[test]
fn a_body_and_a_request_id_cross_the_door_and_a_replay_is_applied_once() {
    let (w, _server) = two_beads();
    let door = door_for(&w, "sp-a");
    let argv = [
        "work",
        "sp-a",
        "blocked",
        "a question",
        "--default",
        "d",
        "--actor",
        "builder",
    ];
    let first = raw(door.path(), &with_head(&argv, "body", "req-1"));
    let again = raw(door.path(), &with_head(&argv, "body", "req-1"));
    assert_eq!(code(&first), 0, "{first}");
    assert_eq!(again, first, "the replay gets the first answer");
    let fresh = raw(door.path(), &with_head(&argv, "body", "req-2"));
    assert_ne!(fresh, first, "another request id is another request");
    let plain = line(&["work", "sp-a", "show"]);
    assert_eq!(raw(door.path(), &plain), raw(&w.socket, &plain));
}

#[test_id(teyogg0)]
#[test]
fn a_recorded_request_is_followed_to_its_answer_through_the_door_by_its_own_session_only() {
    let (w, _server) = two_beads();
    let door = door_for(&w, "sp-a");
    let argv = [
        "work",
        "sp-a",
        "blocked",
        "a question",
        "--default",
        "d",
        "--actor",
        "builder",
    ];
    let queued = raw(door.path(), &line(&argv));
    let id = spira_store::lc_call::queued_id(queued.split_once('\n').unwrap().1)
        .unwrap_or_else(|| panic!("{queued}"))
        .to_string();
    let show = line(&["work-request", "show", &id]);
    let through = raw(door.path(), &show);
    assert_eq!(code(&through), 0, "{through}");
    assert_eq!(through, raw(&w.socket, &show));
    assert_eq!(
        code(&raw(
            door.path(),
            &line(&["work-request", "show", "wr-999"])
        )),
        3
    );
}

#[test_id(t6ct4ff)]
#[test]
fn a_door_that_has_closed_answers_nothing_and_applies_no_late_request() {
    let (w, _server) = two_beads();
    let door = door_for(&w, "sp-a");
    let path = door.path().to_path_buf();
    let before = history_rows(&w, "sp-a");
    drop(door);
    assert!(UnixStream::connect(&path).is_err());
    assert_eq!(history_rows(&w, "sp-a"), before);
}
