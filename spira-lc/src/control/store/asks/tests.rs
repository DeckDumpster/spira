use std::cell::Cell;

use lifecycle::ask::{AskEventKind, AskState};
use lifecycle::bead::HoldKind;
use runtime::ports::VirtualClock;
use serde_json::{json, Value};
use state_store::{Config, Contract, MemBackend, Object, Ports, Request};

use super::{AskClose, Store};
use crate::callers::{self, Machine};
use crate::control::bridge::Outbox;
use crate::control::claimable::{Inputs, UNREADABLE};
use crate::control::state::{self, Call};

const AT: i64 = 1_767_225_600;

struct Rig {
    s: Store<MemBackend>,
    n: Cell<u64>,
}

impl Machine for &Rig {
    fn call(&mut self, args: &[String]) -> (i32, String) {
        self.lc_args(args)
    }
}

impl Rig {
    fn new() -> Self {
        let c = Contract::open(
            MemBackend::new(),
            Ports::virtual_clock(&VirtualClock::new(AT as u64 * 1_000)),
            Config {
                min_lock_ttl_ms: 1_000,
            },
        )
        .unwrap();
        Rig {
            s: Store::new(c, 1_000),
            n: Cell::new(0),
        }
    }

    fn req(&self) -> Request {
        self.n.set(self.n.get() + 1);
        Request::new(&format!("r{}", self.n.get()), "test", "t")
    }

    fn lc_args(&self, args: &[String]) -> (i32, String) {
        self.lc_reading(args, &crate::control::claimable::FIXED)
    }

    fn lc_reading(&self, args: &[String], inputs: &dyn Inputs) -> (i32, String) {
        let req = self.req();
        state::run(
            &self.s,
            args,
            &Call {
                now: AT,
                request: &req.id,
                inputs,
            },
        )
    }

    fn ok(&self, argv: &[&str]) {
        let args: Vec<String> = argv.iter().map(|s| s.to_string()).collect();
        let (rc, out) = self.lc_args(&args);
        assert_eq!(rc, 0, "{argv:?}: {out}");
    }

    fn json(&self, argv: &[&str]) -> Value {
        let args: Vec<String> = argv.iter().map(|s| s.to_string()).collect();
        let (rc, out) = self.lc_args(&args);
        assert_eq!(rc, 0, "{argv:?}: {out}");
        serde_json::from_str(&out).unwrap()
    }

    fn duties(&self) -> Vec<Value> {
        self.json(&["list-duties"])["duties"]
            .as_array()
            .unwrap()
            .clone()
    }

    fn exit(&self, ask: &str, exit: &str) -> (i32, String) {
        let args = [
            "close-ask",
            ask,
            "--exit",
            exit,
            "--quote",
            "q",
            "--channel",
            "pane",
            "--actor",
            "t",
        ]
        .map(String::from);
        self.lc_args(&args)
    }

    /// A READY record held on an ask, and the ask naming it.
    fn asked(&self) {
        self.ok(&["create-bead", "sp-w", "--repo", "spira", "--ready"]);
        let mut m = self;
        let held = callers::run(
            "hold",
            &["sp-w", "ask", "which way?", "test"].map(String::from),
            &mut m,
        );
        assert_eq!(held.code, 0, "{held:?}");
        self.ok(&["create-ask", "sp-q", "--work-bead", "sp-w"]);
    }

    /// `show-ask`'s `subject`, which must be a field of its answer even when null.
    fn shown_subject(&self, id: &str) -> Value {
        let (rc, out) = self.lc_args(&["show-ask".to_string(), id.to_string()]);
        assert_eq!(rc, 0, "{out}");
        let shown: Value = serde_json::from_str(&out).unwrap();
        shown
            .get("subject")
            .expect("show-ask has a subject field")
            .clone()
    }

    fn holds(&self) -> Vec<HoldKind> {
        let rec = self.s.record("sp-w").unwrap().unwrap();
        rec.value.row.holds.into_iter().collect()
    }
}

fn answer() -> AskEventKind {
    AskEventKind::Answer {
        quote: "this way".into(),
        channel: "chat".into(),
    }
}

#[test_id(trlodfw)]
#[test]
fn closing_an_ask_lifts_its_work_beads_hold_in_the_same_txn() {
    let r = Rig::new();
    r.asked();
    assert_eq!(r.holds(), [HoldKind::Ask]);
    let head = r.s.contract().head().unwrap();
    let closed = r.s.close_ask("sp-q", answer(), "test", "m-1", AT, &r.req());
    assert_eq!(closed.unwrap(), AskClose::Closed);
    assert_eq!(r.s.contract().head().unwrap(), head + 1, "one revision");
    assert_eq!(
        r.s.ask("sp-q").unwrap().unwrap().row.state,
        AskState::Answered
    );
    assert!(r.holds().is_empty());
}

#[test_id(t8res4y)]
#[test]
fn a_closed_ask_is_refused_and_an_existing_ask_is_left_as_it_is() {
    let r = Rig::new();
    r.asked();
    let close = || r.s.close_ask("sp-q", answer(), "test", "m-1", AT, &r.req());
    assert_eq!(close().unwrap(), AskClose::Closed);
    assert!(matches!(
        close().unwrap(),
        AskClose::Refused(lifecycle::Refusal::Terminal { .. })
    ));
    r.ok(&["create-ask", "sp-q"]);
    let ask = r.s.ask("sp-q").unwrap().unwrap();
    assert_eq!(
        (ask.row.state, ask.row.work_bead.as_deref()),
        (AskState::Answered, Some("sp-w"))
    );
}

#[test_id(t04ugtt)]
#[test]
fn a_close_that_loses_the_race_publishes_nothing_of_the_ask() {
    let r = Rig::new();
    r.asked();
    let (outbox, published) = Outbox::captured();
    r.s.set_bridge(outbox);
    let req = r.req();
    let kind = answer();
    let planned =
        r.s.plan_close_ask("sp-q", kind, "test", "m-1", AT, &req)
            .unwrap();
    let Ok(planned) = planned else {
        panic!("the close is planned")
    };
    let mut m = &r;
    let moved = callers::run(
        "hold",
        &["sp-w", "wait", "moved", "test"].map(String::from),
        &mut m,
    );
    assert_eq!(moved.code, 0, "{moved:?}");
    published();

    let closed = r.s.commit_close(planned, &req);

    assert_eq!(closed.unwrap(), AskClose::LostRace);
    assert_eq!(published(), []);
    assert_eq!(r.s.ask("sp-q").unwrap().unwrap().row.state, AskState::Open);
}

#[test_id(thux3yw)]
#[test]
fn a_replayed_create_of_a_since_closed_ask_publishes_nothing() {
    let r = Rig::new();
    let req = r.req();
    r.s.create_ask("sp-q", None, None, AT, &req).unwrap();
    let closed = r.s.close_ask("sp-q", answer(), "test", "m-1", AT, &r.req());
    assert_eq!(closed.unwrap(), AskClose::Closed);
    let (outbox, published) = Outbox::captured();
    r.s.set_bridge(outbox);

    r.s.create_ask("sp-q", None, None, AT, &req).unwrap();

    assert_eq!(published(), []);
}

#[test_id(trix31x)]
#[test]
fn show_ask_returns_the_subject_the_ask_was_created_with() {
    let r = Rig::new();
    r.ok(&["create-ask", "sp-q", "--subject", "Which way?"]);
    assert_eq!(r.shown_subject("sp-q"), json!("Which way?"));
}

#[test_id(tiaoemg)]
#[test]
fn show_ask_has_a_null_subject_for_an_ask_created_without_one() {
    let r = Rig::new();
    r.ok(&["create-ask", "sp-q"]);
    r.ok(&["create-ask", "sp-e", "--subject", ""]);
    assert_eq!(r.shown_subject("sp-q"), Value::Null);
    assert_eq!(r.shown_subject("sp-e"), Value::Null);
}

#[test_id(t7om4km)]
#[test]
fn an_ask_stored_before_asks_had_subjects_reads_with_a_null_one() {
    let r = Rig::new();
    let mut old = serde_json::to_value(lifecycle::ask::AskRow::open("sp-q", None)).unwrap();
    old["opened_at"] = json!(AT);
    r.s.contract()
        .create(
            &crate::control::keys::ask("sp-q"),
            Object::new(old),
            &r.req(),
        )
        .unwrap();
    assert_eq!(r.shown_subject("sp-q"), Value::Null);
}

#[test_id(tkbfvlf)]
#[test]
fn close_ask_on_an_id_with_no_ask_row_names_resolve() {
    let r = Rig::new();
    let args = [
        "close-ask",
        "sp-mail",
        "--exit",
        "withdrawn",
        "--quote",
        "q",
        "--actor",
        "concierge",
    ]
    .map(String::from);
    let (code, out) = r.lc_args(&args);
    assert_eq!(code, 1, "{out}");
    assert!(out.starts_with("close-ask: sp-mail is no ask"), "{out}");
    assert!(out.contains("resolve sp-mail \""), "{out}");
}

/// The fixed inputs' follow-through allowance; not the shipped value.
const FOLLOW_THROUGH: i64 = 900;

#[test_id(t09omxo)]
#[test]
fn answering_an_ask_opens_one_concierge_duty_to_check_its_follow_through() {
    let r = Rig::new();
    r.ok(&["create-bead", "sp-w", "--repo", "spira", "--ready"]);
    r.ok(&[
        "create-ask",
        "sp-q",
        "--work-bead",
        "sp-w",
        "--subject",
        "Which way?",
    ]);
    assert!(r.duties().is_empty());

    assert_eq!(r.exit("sp-q", "answered").0, 0);

    let [duty] = &r.duties()[..] else {
        panic!("one duty: {:?}", r.duties())
    };
    assert_eq!(duty["owner"], "concierge");
    assert_eq!(duty["condition"], "ask-answered=sp-q");
    assert_eq!(duty["item"], "sp-w");
    assert_eq!(duty["deadline"], json!(AT + FOLLOW_THROUGH));
    assert_eq!(duty["state"], "WAITING");
    let text = duty["text"].as_str().unwrap();
    for said in ["sp-q", "Which way?", "filing, redraft or overrule"] {
        assert!(text.contains(said), "{said}: {text}");
    }
    assert_eq!(r.json(&["list-ask-duties-owed"]), json!([]));
}

#[test_id(tjq25l6)]
#[test]
fn the_duty_of_an_ask_with_no_work_bead_has_no_item() {
    let r = Rig::new();
    r.ok(&["create-ask", "sp-q"]);
    assert_eq!(r.exit("sp-q", "answered").0, 0);
    let [duty] = &r.duties()[..] else {
        panic!("one duty: {:?}", r.duties())
    };
    assert_eq!(duty["item"], Value::Null);
}

#[test_id(tl9t44s)]
#[test]
fn an_ask_closed_by_its_default_or_withdrawn_opens_no_duty() {
    let r = Rig::new();
    for (ask, exit) in [("sp-d", "default"), ("sp-x", "withdrawn")] {
        r.ok(&["create-ask", ask]);
        assert_eq!(r.exit(ask, exit).0, 0);
    }
    assert!(r.duties().is_empty());
    assert_eq!(r.json(&["list-ask-duties-owed"]), json!([]));
}

#[test_id(t2upld7)]
#[test]
fn a_second_answer_is_refused_and_leaves_one_duty() {
    let r = Rig::new();
    r.ok(&["create-ask", "sp-q"]);
    assert_eq!(r.exit("sp-q", "answered").0, 0);
    let (code, out) = r.exit("sp-q", "answered");
    assert_ne!(code, 0, "{out}");
    assert_eq!(r.duties().len(), 1);
}

#[test_id(t1ztq0d)]
#[test]
fn a_duty_that_could_not_be_opened_stays_owed_until_one_call_opens_it() {
    let r = Rig::new();
    r.asked();
    let close = [
        "close-ask",
        "sp-q",
        "--exit",
        "answered",
        "--quote",
        "q",
        "--channel",
        "pane",
        "--actor",
        "t",
    ]
    .map(String::from);

    let (code, out) = r.lc_reading(&close, &UNREADABLE);

    assert_eq!(code, 0, "{out}");
    assert_eq!(
        r.s.ask("sp-q").unwrap().unwrap().row.state,
        AskState::Answered
    );
    assert!(r.holds().is_empty());
    assert!(r.duties().is_empty());
    assert_eq!(r.json(&["list-ask-duties-owed"]), json!(["sp-q"]));

    let made = r.json(&["open-ask-duty", "sp-q"]);
    assert_eq!(made["deadline"], json!(AT + FOLLOW_THROUGH));
    assert_eq!(r.json(&["open-ask-duty", "sp-q"]), json!({}));
    assert_eq!(r.duties().len(), 1);
    assert_eq!(r.json(&["list-ask-duties-owed"]), json!([]));
}

// covers: UC-operator-channel-51
#[test_id(tk6w3dz)]
#[test]
fn an_answer_by_mail_counts_as_a_bare_one_off_until_classed_and_is_then_counted_once() {
    let r = Rig::new();
    let at = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(AT as u64 + 60);
    let week = || {
        crate::store_gauges::ask_week_series(&r.s.asks().unwrap(), at)
            .into_iter()
            .map(|s| {
                let label = |k: &str| s.labels.iter().find(|l| l.0 == k).map(|l| l.1.clone());
                match s.name.as_str() {
                    crate::store_gauges::ASK_WEEK_GAUGE => {
                        format!("{}={}", label("figure").unwrap(), s.value)
                    }
                    _ => format!(
                        "one-off {}|{}|{}",
                        label("question").unwrap(),
                        label("words").unwrap(),
                        label("reason").unwrap()
                    ),
                }
            })
            .collect::<std::collections::BTreeSet<_>>()
    };
    let has = |wants: &[&str]| {
        let got = week();
        for w in wants {
            assert!(got.contains(*w), "{w} missing from {got:?}");
        }
    };
    let class = |json: &str| {
        r.lc_args(&["class-ask", "sp-q", "--class", json, "--actor", "claude"].map(String::from))
    };

    r.ok(&["create-ask", "sp-q", "--subject", "Move it?"]);
    r.ok(&["create-ask", "sp-w", "--subject", "Moot?"]);
    r.ok(&[
        "close-ask",
        "sp-w",
        "--exit",
        "withdrawn",
        "--quote",
        "law-disks rules it",
        "--actor",
        "t",
    ]);
    assert_eq!(
        class(r#"{"one_off":"x"}"#).0,
        crate::REFUSED,
        "an open ask has no answer"
    );
    r.ok(&[
        "close-ask",
        "sp-q",
        "--exit",
        "answered",
        "--channel",
        "mail",
        "--quote",
        "no",
        "--actor",
        "operator",
    ]);
    has(&[
        "created=2",
        "withdrawn_citing_a_ruling=1",
        "delivered=1",
        "one_off_with_none=1",
        "one-off Move it?|no|none given",
    ]);

    assert_eq!(class(r#"{"one_off":"this disk"}"#).0, 0);
    has(&[
        "one_off_with_none=0",
        "one_off_with_a_reason=1",
        "one-off Move it?|no|this disk",
    ]);

    let miss =
        r#"{"missed":{"slug":"law-disks","ruling":"Stay put.","repeat":true,"found":false}}"#;
    assert_eq!(class(miss).0, 0);
    has(&[
        "one_off_with_a_reason=0",
        "answered_as_law=1",
        "misses=1",
        "repeats=1",
    ]);
    assert!(!week().iter().any(|l| l.starts_with("one-off ")));
    let shown = r.json(&["show-ask", "sp-q"]);
    assert_eq!(shown["quote"], "no");
    assert_eq!(shown["class"]["missed"]["ruling"], "Stay put.");

    assert_eq!(
        class(r#"{"law":"law-a","one_off":"b"}"#).0,
        crate::CANNOT_TELL
    );
    assert_eq!(class(r#"{"law":"law-disks"}"#).0, 0);
    has(&["answered_as_law=1", "misses=1", "repeats=1"]);
    assert_eq!(class(r#"{"one_off":"no miss after all"}"#).0, 0);
    has(&["misses=0", "one_off_with_a_reason=1"]);

    let run = testkit::TempDir::new("ask-week-run");
    let hold = |run: &std::path::Path| {
        crate::slow::forget_held();
        let run = Ok(run.display().to_string());
        crate::store_gauges::hold_ask_week(&r.s, Ok("{}".into()), run, at);
        crate::slow::held()
    };
    let chats = |held: Vec<spira_otel::metrics::Series>| {
        held.into_iter()
            .find(|s| {
                s.labels
                    .contains(&("figure".into(), "decisions_in_chat".into()))
            })
            .map(|s| (s.name, s.value))
    };
    let gauge = crate::store_gauges::ASK_WEEK_GAUGE.to_string();
    assert_eq!(chats(hold(run.path())), Some((gauge.clone(), 0.0)), "quiet");
    let say = |id: &str, reply: &str| {
        let turn = saga_claude::Turn {
            reply: reply.into(),
            reply_id: id.into(),
            results: Vec::new(),
        };
        statute_check::chat::stop(&turn, "s", run.path(), &Vec::new, at)
    };
    say("m1", "Landed it.");
    say("m2", "Shall I move it?");
    assert_eq!(chats(hold(run.path())), Some((gauge, 1.0)));
    assert_eq!(chats(hold(&run.path().join("absent"))), None, "unread");

    let held: std::collections::BTreeSet<_> =
        hold(run.path()).into_iter().map(|s| s.name).collect();
    for gauge in [
        crate::store_gauges::ASK_WEEK_GAUGE,
        crate::store_gauges::ASK_ONE_OFF_GAUGE,
        crate::store_gauges::ASK_CASES_GAUGE,
    ] {
        assert!(held.contains(gauge), "{gauge} not held: {held:?}");
    }
}
