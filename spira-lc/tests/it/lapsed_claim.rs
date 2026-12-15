//! A registered attempt's completed result outlasting its claim lease, through a real
//! `spira-lc serve`: the claim lock lapses with the item still WORKING and no successor, and the
//! original attempt still settles its recorded tip once.

use crate::{FakeControl, Server, World};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;

const TIP: &str = "1111111111111111111111111111111111111111";

struct Rig {
    w: World,
    _server: Server,
    attempt: String,
    clock: testkit::TempDir,
    now_ms: std::cell::Cell<u64>,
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

/// A lease that ended long before any lock the store grants, so a claim's lock is the floor.
const LAPSED_LEASE: i64 = 1;
const LOCK_FLOOR_MS: u64 = 1000;

impl Rig {
    /// An item claimed by an owed, pending attempt that recorded `TIP`, its lease running to
    /// `lease_until`.
    fn new(lease_until: i64) -> Rig {
        let clock = testkit::TempDir::new("spira-lc-lock-clock");
        let clock_file = clock.join("now_ms").display().to_string();
        let w = World::new(&[
            ("SPIRA_LC_LOCK_TTL_MIN_MS", &LOCK_FLOOR_MS.to_string()),
            ("SPIRA_LC_LOCK_CLOCK_FILE", &clock_file),
        ]);
        FakeControl::answering(&w, FakeControl::RUNNING);
        let server = Server::start(&w);
        let mut rig = Rig {
            w,
            _server: server,
            attempt: String::new(),
            clock,
            now_ms: std::cell::Cell::new(0),
        };
        rig.json(&["create-bead", "sp-a", "--ready"]);
        let reserved = rig.json(&[
            "reserve-attempt",
            "--rune",
            "builder",
            "--worker",
            "w",
            "--slot",
            "slot-1",
        ]);
        rig.attempt = reserved["attempt_id"].as_str().unwrap().to_string();
        let shown = rig.json(&["show", "sp-a"]);
        let version = shown["bead"]["version"].as_str().unwrap().to_string();
        let kind = json!({"Claim": {"holder": "holder-1@1.2", "lease_until": lease_until, "persona": "builder"}}).to_string();
        rig.json(&[
            "event",
            "bead",
            "sp-a",
            "--expect",
            "READY",
            "--version",
            &version,
            "--actor",
            "holder-1",
            "--kind",
            &kind,
            "--attempt",
            &rig.attempt.clone(),
        ]);
        let a = rig.attempt.clone();
        rig.json(&["owed-attempt", &a]);
        rig.json(&["pend-attempt", &a]);
        rig.json(&["tip-attempt", &a, "--tip", TIP]);
        rig
    }

    fn lc(&self, argv: &[&str]) -> (i64, String) {
        call(&self.w, argv)
    }

    fn json(&self, argv: &[&str]) -> Value {
        let (code, out) = self.lc(argv);
        assert_eq!(code, 0, "{argv:?}: {out}");
        serde_json::from_str(&out).unwrap_or(Value::Null)
    }

    /// What a submit's preparation observes now.
    fn observe(&self) -> Value {
        self.json(&["submit-observe", "sp-a"])
    }

    fn prepared(&self, observed: &Value) -> Value {
        json!({
            "fence": observed["fence"], "record_rev": observed["record_rev"],
            "stack_depth": 0, "kept": {},
        })
    }

    fn apply(&self, observed: &Value, attempt: &str) -> (i64, Value) {
        let (code, out) = self.lc(&[
            "submit-prepared",
            "sp-a",
            "--attempt",
            attempt,
            "--tip",
            TIP,
            "--observed",
            &self.prepared(observed).to_string(),
            "--actor",
            "holder-1",
        ]);
        (
            code,
            serde_json::from_str(&out).unwrap_or(Value::String(out)),
        )
    }

    fn state(&self) -> String {
        self.json(&["show", "sp-a"])["bead"]["state"]
            .as_str()
            .unwrap()
            .to_string()
    }

    fn submits(&self) -> usize {
        self.json(&["history", "sp-a", "--machine", "bead"])
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["event"] == "Submit" && r["applied"] == true)
            .count()
    }

    /// Moves the clock the store's locks run on past the end of a floor-length lock.
    fn lapse(&self) {
        let to = self.now_ms.get() + LOCK_FLOOR_MS + 1;
        self.now_ms.set(to);
        let file = self.clock.join("now_ms");
        let staged = self.clock.join("now_ms.new");
        std::fs::write(&staged, to.to_string()).unwrap();
        std::fs::rename(staged, file).unwrap();
        assert!(self.observe()["fence"].is_null(), "the lock is still live");
    }
}

#[test_id(t0etmct)]
#[test]
fn a_prepared_submit_applies_while_the_claim_is_live() {
    let rig = Rig::new(4_102_444_800);
    let observed = rig.observe();
    assert!(!observed["fence"].is_null());
    let (code, out) = rig.apply(&observed, "submit-1");
    assert_eq!(
        (code, out["answer"].as_str()),
        (0, Some("applied")),
        "{out}"
    );
    assert_eq!(rig.state(), "SUBMITTED");
}

#[test_id(t52x8cz)]
#[test]
fn a_lapsed_claim_refuses_the_old_preparation_and_the_original_attempt_applies_its_tip_once_after_taking_the_claim_again(
) {
    let rig = Rig::new(LAPSED_LEASE);
    let stale = rig.observe();
    rig.lapse();
    let (code, out) = rig.apply(&stale, "submit-1");
    assert_eq!(
        (
            code,
            out["answer"].as_str(),
            out["reason"]["moved"].as_str()
        ),
        (3, Some("refused"), Some("holder")),
        "{out}"
    );
    assert_eq!(rig.state(), "WORKING");
    let shown = rig.json(&["show-attempt", &rig.attempt]);
    assert_eq!(
        (shown["state"].as_str(), shown["holds_slot"].as_bool()),
        (Some("PENDING"), Some(true))
    );

    let taken = rig.json(&["relock-attempt", &rig.attempt]);
    assert_eq!(taken["relocked"], true, "{taken}");
    let again = rig.json(&["relock-attempt", &rig.attempt]);
    assert_eq!(
        again["relocked"], false,
        "a live claim is left as it is: {again}"
    );

    let fresh = rig.observe();
    assert!(!fresh["fence"].is_null(), "{fresh}");
    let (code, out) = rig.apply(&fresh, "submit-2");
    assert_eq!(
        (code, out["answer"].as_str()),
        (0, Some("applied")),
        "{out}"
    );
    assert_eq!(out["receipt"]["tip"], TIP);
    let (code, replay) = rig.apply(&fresh, "submit-2");
    assert_eq!((code, &replay), (0, &out));
    assert_eq!((rig.state().as_str(), rig.submits()), ("SUBMITTED", 1));
    let (code, said) = rig.lc(&["relock-attempt", &rig.attempt]);
    assert_eq!(
        (code, said.trim()),
        (0, r#"{"relocked":false}"#),
        "an item its own tip already left WORKING is not stranded by a later pass"
    );
}

#[test_id(tf3g36h)]
#[test]
fn a_claim_a_successor_took_is_never_taken_again_for_the_lapsed_attempt() {
    let rig = Rig::new(LAPSED_LEASE);
    rig.lapse();
    let a = rig.attempt.clone();
    let shown = rig.json(&["show", "sp-a"]);
    let version = shown["bead"]["version"].as_str().unwrap().to_string();
    rig.json(&[
        "event",
        "bead",
        "sp-a",
        "--expect",
        "WORKING",
        "--version",
        &version,
        "--actor",
        "holder-1",
        "--kind",
        r#""HolderDead""#,
    ]);
    let next = rig.json(&[
        "reserve-attempt",
        "--rune",
        "builder",
        "--worker",
        "w",
        "--slot",
        "slot-2",
    ]);
    let next = next["attempt_id"].as_str().unwrap().to_string();
    let shown = rig.json(&["show", "sp-a"]);
    let (version, state) = (
        shown["bead"]["version"].as_str().unwrap().to_string(),
        shown["bead"]["state"].as_str().unwrap().to_string(),
    );
    let kind = json!({"Claim": {"holder": "holder-2@1.2", "lease_until": 4_102_444_800i64, "persona": "builder"}}).to_string();
    rig.json(&[
        "event",
        "bead",
        "sp-a",
        "--expect",
        &state,
        "--version",
        &version,
        "--actor",
        "holder-2",
        "--kind",
        &kind,
        "--attempt",
        &next,
    ]);
    let before = rig.observe();
    let (code, said) = rig.lc(&["relock-attempt", &a]);
    assert_eq!(code, 3, "{said}");
    assert_eq!(
        rig.observe()["fence"],
        before["fence"],
        "the successor's lock is untouched"
    );
    let list = rig.json(&["list-attempts"]);
    let view = list["attempts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["attempt_id"] == a.as_str())
        .unwrap()
        .clone();
    assert_eq!(view["claim_passed"], true, "{view}");
}
