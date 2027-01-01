//! A session's submit ask through a real `spira-lc serve`: recorded on its attempt, sent to the
//! scheduler once by its identity, answered in a typed field, and run only under its own claim.

use crate::{FakeControl, Server, World};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;

const HALTED: &str = r#"{"at":1,"halted":true,"halt":{"reason":"world drain: planted","at":1700000000000},"tasks":[{"name":"broker.exec","mode":"act"}]}"#;
const OBSERVING: &str =
    r#"{"at":1,"halted":false,"tasks":[{"name":"broker.exec","mode":"observe"}]}"#;
const TIP: &str = "1111111111111111111111111111111111111111";
const SUBMIT: &str = r#"["work","sp-a","submit","--tip","1111111111111111111111111111111111111111","--stdin","","--actor","builder"]"#;

struct Rig {
    w: World,
    _server: Server,
    attempt: String,
}

fn call(w: &World, argv: &[&str]) -> (i64, String) {
    let mut s = UnixStream::connect(&w.socket).unwrap();
    s.write_all(format!("{}\n", json!(argv)).as_bytes())
        .unwrap();
    let mut buf = String::new();
    s.read_to_string(&mut buf).unwrap();
    let (head, body) = buf.split_once('\n').unwrap_or((&buf, ""));
    let code = serde_json::from_str::<Value>(head).unwrap()["exit_code"]
        .as_i64()
        .unwrap();
    (code, body.to_string())
}

impl Rig {
    fn new(control: &'static str) -> Rig {
        let w = World::new(&[]);
        FakeControl::answering(&w, control);
        let server = Server::start(&w);
        let rig = Rig {
            w,
            _server: server,
            attempt: String::new(),
        };
        let (code, made) = rig.lc(&["create-bead", "sp-a", "--ready"]);
        assert_eq!(code, 0, "{made}");
        let (code, reserved) = rig.lc(&[
            "reserve-attempt",
            "--rune",
            "builder",
            "--worker",
            "w",
            "--slot",
            "slot-1",
        ]);
        assert_eq!(code, 0, "{reserved}");
        let attempt = serde_json::from_str::<Value>(&reserved).unwrap()["attempt_id"]
            .as_str()
            .unwrap()
            .to_string();
        let rig = Rig { attempt, ..rig };
        rig.claim("holder-1", true);
        rig
    }

    fn lc(&self, argv: &[&str]) -> (i64, String) {
        call(&self.w, argv)
    }

    fn json(&self, argv: &[&str]) -> Value {
        let (code, out) = self.lc(argv);
        assert_eq!(code, 0, "{argv:?}: {out}");
        serde_json::from_str(&out).unwrap_or_else(|e| panic!("{out}: {e}"))
    }

    fn event(&self, holder: &str, kind: Value, attempt: Option<&str>) {
        let shown = self.json(&["show", "sp-a"]);
        let version = shown["bead"]["version"].as_str().unwrap().to_string();
        let state = shown["bead"]["state"].as_str().unwrap().to_string();
        let kind = kind.to_string();
        let mut argv = vec![
            "event",
            "bead",
            "sp-a",
            "--expect",
            &state,
            "--version",
            &version,
            "--actor",
            holder,
            "--kind",
            &kind,
        ];
        if let Some(a) = attempt {
            argv.extend(["--attempt", a]);
        }
        let (code, out) = self.lc(&argv);
        assert_eq!(code, 0, "{out}");
    }

    fn claim(&self, holder: &str, bound: bool) {
        let kind = json!({"Claim": {"holder": holder, "lease_until": 4_102_444_800i64, "persona": "builder"}});
        self.event(holder, kind, bound.then_some(self.attempt.as_str()));
    }

    fn ask(&self) -> Value {
        self.json(&["ask-attempt", &self.attempt, "--argv-json", SUBMIT])
    }

    fn send(&self) -> Value {
        self.json(&["send-ask", &self.attempt])
    }

    fn attempt_view(&self) -> Value {
        self.json(&["show-attempt", &self.attempt])
    }

    fn queued(&self) -> usize {
        let (_, out) = self.lc(&["work-request", "list", "--state", "queued"]);
        serde_json::from_str::<Vec<Value>>(&out).unwrap().len()
    }

    fn finish(&self, id: &str, code: &str, answer: &str) {
        let (taken, said) = self.lc(&["work-request", "take", id, "--actor", "spira-runtime"]);
        assert_eq!(taken, 0, "{said}");
        let (done, said) = self.lc(&[
            "work-request",
            "finish",
            id,
            "--code",
            code,
            "--answer",
            answer,
            "--stdin",
            "ran",
        ]);
        assert_eq!(done, 0, "{said}");
    }
}

#[test_id(t1nh2aq)]
#[test]
fn a_repeated_submit_while_the_latest_ask_is_unapplied_is_that_ask_and_a_submit_after_a_refusal_is_a_new_one(
) {
    let rig = Rig::new(FakeControl::RUNNING);
    assert_eq!(rig.ask()["ask"], "ask-1");
    assert_eq!(rig.ask()["ask"], "ask-1");
    let view = rig.attempt_view();
    assert_eq!(view["asks"].as_array().unwrap().len(), 1);
    assert_eq!(view["ask_unapplied"], true);
    let first = rig.send();
    let id = first["receipt"].as_str().unwrap().to_string();
    rig.finish(&id, "3", "refused");
    assert_eq!(rig.send()["state"], "refused");
    assert_eq!(rig.attempt_view()["ask_unapplied"], false);
    assert_eq!(rig.ask()["ask"], "ask-2", "a submit after a refusal is new");
}

#[test_id(tg0lm4w)]
#[test]
fn an_ask_is_sent_once_by_its_identity_however_often_it_is_sent_again() {
    let rig = Rig::new(FakeControl::RUNNING);
    rig.ask();
    let first = rig.send();
    assert_eq!(first["state"], "unapplied");
    assert_eq!(
        first["answer"],
        Value::Null,
        "a queued request decides nothing"
    );
    let receipt = first["receipt"].as_str().unwrap().to_string();
    assert_eq!(rig.send()["receipt"], receipt.as_str());
    assert_eq!(rig.send()["receipt"], receipt.as_str());
    assert_eq!(rig.queued(), 1, "three sends recorded one request");
    let (_, shown) = rig.lc(&["work-request", "show", &receipt]);
    let request: Value = serde_json::from_str(&shown).unwrap();
    assert_eq!(request["ask"]["ask"], "ask-1");
    assert_eq!(request["ask"]["attempt"], rig.attempt.as_str());
    assert!(request["ask"]["fence"]["main"].as_u64().unwrap() > 0);
}

#[test_id(t4rb7ke)]
#[test]
fn a_judged_refusal_reads_refused_and_an_applied_submit_reads_applied_in_the_typed_field() {
    for (code, answer) in [("3", "refused"), ("0", "applied")] {
        let rig = Rig::new(FakeControl::RUNNING);
        rig.ask();
        let id = rig.send()["receipt"].as_str().unwrap().to_string();
        rig.finish(&id, code, answer);
        let sent = rig.send();
        assert_eq!(
            (sent["state"].as_str(), sent["answer"].as_str()),
            (Some(answer), Some(answer))
        );
        assert_eq!(rig.queued(), 0, "an answered ask records nothing");
    }
}

#[test_id(tj8cx1n)]
#[test]
fn a_request_that_finished_undecided_is_recorded_again_never_read_as_refused() {
    let rig = Rig::new(FakeControl::RUNNING);
    rig.ask();
    let first = rig.send()["receipt"].as_str().unwrap().to_string();
    rig.finish(&first, "124", "undecided");
    let again = rig.send();
    assert_eq!(again["state"], "unapplied");
    assert_ne!(
        again["receipt"],
        first.as_str(),
        "nothing was applied, so it is recorded again"
    );
    assert_eq!(rig.queued(), 1);
}

#[test_id(t3kz6vd)]
#[test]
fn an_undecided_request_whose_submit_was_applied_under_the_claim_settles_the_ask_applied_with_no_new_request(
) {
    let rig = Rig::new(FakeControl::RUNNING);
    rig.ask();
    let first = rig.send()["receipt"].as_str().unwrap().to_string();
    rig.finish(&first, "124", "undecided");
    rig.event("holder-1", json!({"Submit": {"tip": TIP}}), None);
    let sent = rig.send();
    assert_eq!(sent["state"], "applied");
    assert_eq!(rig.queued(), 0);
    assert_eq!(rig.attempt_view()["ask_unapplied"], false);
}

#[test_id(ts5wq9y)]
#[test]
fn nothing_recorded_reads_undecided_in_the_immediate_answer_for_a_halt_and_for_observe_mode() {
    for control in [HALTED, OBSERVING] {
        let rig = Rig::new(control);
        rig.ask();
        let sent = rig.send();
        assert_eq!(sent["answer"], "undecided", "{sent}");
        assert_eq!(sent["state"], "unapplied");
        assert_eq!(sent["receipt"], Value::Null);
        assert_eq!(rig.queued(), 0, "nothing was recorded");
        assert_eq!(rig.attempt_view()["ask_unapplied"], true);
    }
}

#[test_id(tv2pl8c)]
#[test]
fn a_queued_submit_whose_claim_a_successor_took_is_refused_as_stale_and_changes_nothing() {
    let rig = Rig::new(FakeControl::RUNNING);
    rig.ask();
    let id = rig.send()["receipt"].as_str().unwrap().to_string();
    rig.event("holder-1", json!("Release"), None);
    rig.claim("holder-2", false);
    let standing = |rig: &Rig| {
        let shown = rig.json(&["show", "sp-a"]);
        ["state", "holder", "version", "tip", "holds"].map(|k| shown["bead"][k].clone())
    };
    let before = standing(&rig);
    let (code, said) = rig.lc(&["work-request", "take", &id, "--actor", "spira-runtime"]);
    assert_eq!(code, 3, "{said}");
    assert!(said.contains("stale"), "{said}");
    let (_, shown) = rig.lc(&["work-request", "show", &id]);
    let request: Value = serde_json::from_str(&shown).unwrap();
    assert_eq!(
        (request["state"].as_str(), request["answer"].as_str()),
        (Some("done"), Some("refused"))
    );
    assert!(request["started_at"].is_null());
    assert_eq!(standing(&rig), before, "the successor's claim is untouched");
    assert_eq!(rig.send()["state"], "refused");
}

#[test_id(td4v1ke)]
#[test]
fn a_submit_relayed_with_an_ask_identity_is_recorded_once_whatever_request_id_it_carries() {
    let rig = Rig::new(FakeControl::RUNNING);
    rig.ask();
    let submit = |request_id: &str| {
        let head = json!({
            "argv": ["work", "sp-a", "submit", "--ask-attempt", rig.attempt, "--ask-id", "ask-1",
                     "--tip", TIP, "--actor", "builder"],
            "request_id": request_id,
        });
        let mut s = UnixStream::connect(&rig.w.socket).unwrap();
        s.write_all(format!("{head}\n").as_bytes()).unwrap();
        let mut buf = String::new();
        s.read_to_string(&mut buf).unwrap();
        buf.split_once('\n').unwrap().1.to_string()
    };
    let first = submit("req-1");
    assert!(first.starts_with("queued wr-"), "{first}");
    assert_eq!(
        submit("req-2"),
        first,
        "a replay under another id is the same request"
    );
    assert_eq!(rig.queued(), 1);
}

#[test_id(tz9m5qx)]
#[test]
fn a_submit_of_another_tip_or_under_another_claim_never_settles_an_undecided_ask() {
    let rig = Rig::new(FakeControl::RUNNING);
    rig.ask();
    let first = rig.send()["receipt"].as_str().unwrap().to_string();
    rig.finish(&first, "124", "undecided");
    rig.event(
        "holder-1",
        json!({"Submit": {"tip": "2222222222222222222222222222222222222222"}}),
        None,
    );
    let sent = rig.send();
    assert_eq!(
        sent["state"], "unapplied",
        "another tip is not this ask's submit: {sent}"
    );
    assert_ne!(sent["receipt"], first.as_str());

    let rig = Rig::new(FakeControl::RUNNING);
    rig.ask();
    let first = rig.send()["receipt"].as_str().unwrap().to_string();
    rig.finish(&first, "124", "undecided");
    rig.event("holder-1", json!("Release"), None);
    rig.claim("holder-2", false);
    rig.event("holder-2", json!({"Submit": {"tip": TIP}}), None);
    let sent = rig.send();
    assert_eq!(
        sent["state"], "unapplied",
        "a successor's submit is not this ask's: {sent}"
    );
}

#[test_id(tc7r2sf)]
#[test]
fn a_running_request_whose_claim_a_successor_took_is_finished_refused_by_the_fence_check() {
    let rig = Rig::new(FakeControl::RUNNING);
    rig.ask();
    let id = rig.send()["receipt"].as_str().unwrap().to_string();
    let (taken, said) = rig.lc(&["work-request", "take", &id, "--actor", "spira-runtime"]);
    assert_eq!(taken, 0, "{said}");
    assert_eq!(rig.lc(&["work-request", "fence", &id]).0, 0);
    rig.event("holder-1", json!("Release"), None);
    rig.claim("holder-2", false);
    let (code, said) = rig.lc(&["work-request", "fence", &id]);
    assert_eq!(code, 3, "{said}");
    let (_, shown) = rig.lc(&["work-request", "show", &id]);
    let request: Value = serde_json::from_str(&shown).unwrap();
    assert_eq!(request["answer"], "refused");
}

#[test_id(tw3j6ha)]
#[test]
fn a_submit_cut_off_after_it_applied_is_run_again_and_answers_submitted_with_one_submit() {
    let rig = Rig::new(FakeControl::RUNNING);
    rig.ask();
    let id = rig.send()["receipt"].as_str().unwrap().to_string();
    rig.json(&[
        "work-request",
        "take",
        &id,
        "--runner",
        "broker-exec@4000000000.1",
    ]);
    rig.event("holder-1", json!({"Submit": {"tip": TIP}}), None);
    rig.json(&["work-request", "cut", &id]);
    let runner = format!("test@{}", std::process::id());
    rig.json(&["work-request", "take", &id, "--runner", &runner]);

    let ran = rig.w.run(&["work-exec", &id]);
    assert!(ran.status.success(), "{ran:?}");

    let request = rig.json(&["work-request", "show", &id]);
    assert_eq!(
        (request["code"].as_i64(), request["answer"].as_str()),
        (Some(0), Some("applied")),
        "{request}"
    );
    assert_eq!(rig.send()["state"], "applied");
    let history = rig.json(&["history", "sp-a"]);
    let submits = history.to_string().matches(r#""event":"Submit""#).count();
    assert_eq!(submits, 1, "{history}");
}
