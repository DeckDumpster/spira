use crate::door::{event_argv, two_beads, two_beads_declaring};
use crate::World;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;

/// The reply head and the stdout the service sends one request line.
fn ask(w: &World, head: &Value) -> (Value, String) {
    let mut s = UnixStream::connect(&w.socket).expect("the service answers");
    s.write_all(format!("{head}\n").as_bytes()).unwrap();
    let mut buf = Vec::new();
    s.read_to_end(&mut buf).unwrap();
    let text = String::from_utf8_lossy(&buf).into_owned();
    let (line, rest) = text.split_once('\n').unwrap();
    (serde_json::from_str(line).unwrap(), rest.to_string())
}

fn audits(w: &World) -> Vec<Value> {
    let out = w.run(&["audits", "--limit", "100"]);
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    v["rows"].as_array().unwrap().clone()
}

fn event(w: &World, id: &str, request: &str, because: Option<&str>) -> Value {
    let mut head = json!({"argv": event_argv(w, id), "request_id": request});
    if let Some(b) = because {
        head["because"] = b.into();
    }
    head
}

#[test_id(tz5v0re)]
#[test]
fn a_change_is_kept_with_what_asked_and_answered_with_its_number_once_however_often_it_is_sent() {
    let (w, _server) = two_beads();
    let before = audits(&w).len();
    let head = event(&w, "sp-a", "r1", Some("local/watch.x/x.tick/1/1/t/1"));
    let (first, _) = ask(&w, &head);
    assert_eq!(first["exit_code"], 0, "{first}");
    let revs = first["revs"].as_array().unwrap().clone();
    assert_eq!(revs.len(), 1, "{first}");
    assert_eq!(first["seen"], revs[0]);
    let (again, _) = ask(&w, &head);
    assert_eq!(
        again["revs"], first["revs"],
        "a resend is the first send's answer"
    );
    let rows = audits(&w);
    assert_eq!(rows.len(), before + 1, "the change was made once");
    let made = rows.iter().find(|r| r["seq"] == revs[0]).unwrap();
    assert_eq!(made["because"], "local/watch.x/x.tick/1/1/t/1");
    assert!(
        rows.iter()
            .filter(|r| r["seq"] != revs[0])
            .all(|r| r.get("because").is_none()),
        "what was written before names nothing and reads as it did"
    );
}

#[test_id(tr7d2yk)]
#[test]
fn a_refused_call_and_a_call_that_names_no_asker_say_what_they_made() {
    let (w, _server) = two_beads();
    let first = event(&w, "sp-a", "r1", Some("asker-1"));
    ask(&w, &first);
    let stale = json!({"argv": first["argv"], "request_id": "r2", "because": "asker-2"});
    let (refused, _) = ask(&w, &stale);
    assert_ne!(refused["exit_code"], 0, "{refused}");
    assert_eq!(
        refused["revs"],
        json!([]),
        "a refusal made no change: {refused}"
    );
    let (plain, _) = ask(&w, &event(&w, "sp-b", "r3", None));
    assert_eq!(plain["exit_code"], 0, "{plain}");
    assert!(
        plain.get("revs").is_none(),
        "nothing asked, nothing answered: {plain}"
    );
    let (read, _) = ask(&w, &json!({"argv": ["show", "sp-a"], "because": "asker-3"}));
    assert_eq!(
        read["exit_code"], 0,
        "a head naming only its asker is read: {read}"
    );
    assert_eq!(read["revs"], json!([]));
}

#[test_id(tk8h3wn)]
#[test]
fn with_the_key_off_the_same_call_applies_unnamed_and_unanswered() {
    let (w, _server) = two_beads_declaring(&[("SPIRA_LC_ASKERS", "false")]);
    let (said, _) = ask(&w, &event(&w, "sp-a", "r1", Some("asker-1")));
    assert_eq!(said["exit_code"], 0, "{said}");
    assert!(said.get("revs").is_none(), "{said}");
    assert!(audits(&w).iter().all(|r| r.get("because").is_none()));
}
