use std::cell::Cell;

use runtime::ports::VirtualClock;
use serde_json::Value;
use state_store::{Config, Contract, MemBackend, Ports, Request};

use super::{Allocation, AttemptAudit, AttemptOutput};
use crate::control::state::{self, Call};
use crate::control::store::Store;

const AT: i64 = 1_767_225_600;

struct Rig {
    s: Store<MemBackend>,
    n: Cell<u64>,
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

    fn lc(&self, argv: &[&str]) -> (i32, String) {
        self.n.set(self.n.get() + 1);
        let id = format!("r{}", self.n.get());
        let args: Vec<String> = argv.iter().map(|s| s.to_string()).collect();
        state::run(
            &self.s,
            &args,
            &Call {
                now: AT,
                request: &id,
                inputs: &crate::control::claimable::FIXED,
            },
        )
    }

    fn json(&self, argv: &[&str]) -> Value {
        let (rc, out) = self.lc(argv);
        assert_eq!(rc, 0, "{argv:?}: {out}");
        serde_json::from_str(&out).unwrap()
    }

    fn reserve(&self, slot: &str, succeeds: Option<&str>) -> String {
        let mut argv = vec![
            "reserve-attempt",
            "--rune",
            "builder",
            "--worker",
            "local",
            "--slot",
            slot,
        ];
        if let Some(a) = succeeds {
            argv.extend(["--succeeds", a]);
        }
        self.json(&argv)["attempt_id"].as_str().unwrap().to_string()
    }

    fn state(&self, id: &str) -> String {
        self.json(&["show-attempt", id])["state"]
            .as_str()
            .unwrap()
            .to_string()
    }

    fn audit(&self, id: &str) -> Vec<AttemptAudit> {
        self.s.attempt_audit(id).unwrap()
    }

    fn releases(&self, slot: &str) -> u64 {
        self.s.allocation(slot).unwrap().releases
    }

    fn holder(&self, slot: &str) -> Option<String> {
        let Allocation { attempt, .. } = self.s.allocation(slot).unwrap();
        attempt
    }
}

#[test_id(t27qxpe)]
#[test]
fn an_attempt_is_reserved_with_a_store_allocated_id_and_holds_its_slot_until_it_settles() {
    let r = Rig::new();
    let a = r.reserve("unit-a", None);
    let b = r.reserve("unit-b", None);
    assert_ne!(a, b, "each attempt id is unique");
    assert_eq!(r.state(&a), "RESERVED");
    assert_eq!(r.holder("unit-a").as_deref(), Some(a.as_str()));
    let (rc, why) = r.lc(&[
        "reserve-attempt",
        "--rune",
        "builder",
        "--worker",
        "local",
        "--slot",
        "unit-a",
    ]);
    assert_eq!(rc, 3, "a live holder keeps its slot: {why}");
    let open = r.json(&["list-attempts"]);
    assert_eq!(open["attempts"].as_array().unwrap().len(), 2);
}

#[test_id(ttma1sv)]
#[test]
fn a_result_owed_is_pended_with_its_tip_once_and_a_cancelling_attempt_is_owed_nothing() {
    let r = Rig::new();
    let a = r.reserve("unit-a", None);
    r.json(&["run-attempt", &a]);
    r.json(&["owed-attempt", &a]);
    let pended = r.json(&["pend-attempt", &a]);
    assert_eq!(
        (pended["state"].as_str(), pended["owed"].as_bool()),
        (Some("PENDING"), Some(true))
    );
    assert_eq!(r.json(&["pend-attempt", &a])["repeat"], true);
    r.json(&["tip-attempt", &a, "--tip", "aaa"]);
    let (rc, why) = r.lc(&["tip-attempt", &a, "--tip", "bbb"]);
    assert_eq!(rc, 3, "{why}");
    assert!(why.contains("aaa"), "{why}");
    assert_eq!(r.json(&["show-attempt", &a])["tip"], "aaa");

    let b = r.reserve("unit-b", None);
    r.json(&["cancel-attempt", &b]);
    let (rc, why) = r.lc(&["owed-attempt", &b]);
    assert_eq!(rc, 3, "{why}");
    let (rc, _) = r.lc(&["pend-attempt", &b]);
    assert_eq!(rc, 3, "nothing is owed, so nothing pends");
}

#[test_id(tu8a7ll)]
#[test]
fn an_attempt_superseded_by_the_reconciler_frees_its_own_slot_exactly_once() {
    let r = Rig::new();
    let a = r.reserve("unit-a", None);
    r.json(&["supersede-attempt", &a]);
    assert_eq!(r.state(&a), "SUPERSEDED");
    assert_eq!(r.releases("unit-a"), 1);
    assert_eq!(r.json(&["supersede-attempt", &a])["repeat"], true);
    assert_eq!(r.releases("unit-a"), 1);
}

#[test_id(tqhjfui)]
#[test]
fn start_run_cancel_and_settle_each_answer_their_first_outcome_when_repeated() {
    let r = Rig::new();
    let a = r.reserve("unit-a", None);
    for verb in ["start-attempt", "run-attempt", "cancel-attempt"] {
        let first = r.json(&[verb, &a]);
        assert_eq!(first["repeat"], false, "{verb}");
        let again = r.json(&[verb, &a]);
        assert_eq!(again["repeat"], true, "{verb}");
        assert_eq!(again["state"], first["state"], "{verb}");
    }
    let settle = [
        "settle-attempt",
        &a,
        "--to",
        "CANCELLED",
        "--why",
        "stopped",
    ];
    let first = r.json(&settle);
    let again = r.json(&settle);
    assert_eq!(
        (first["repeat"].clone(), again["repeat"].clone()),
        (false.into(), true.into())
    );
    assert_eq!(again["outcome"], "stopped");
    assert_eq!(
        r.releases("unit-a"),
        1,
        "a repeated settle releases nothing more"
    );
    assert_eq!(
        r.audit(&a).len(),
        4,
        "start, run, cancel and one settle are audited; repeats are not"
    );
}

#[test_id(t780cj9)]
#[test]
fn a_completion_racing_a_cancel_settles_one_terminal_state_and_releases_the_slot_once() {
    for cancel_first in [true, false] {
        let r = Rig::new();
        let a = r.reserve("unit-a", None);
        r.json(&["run-attempt", &a]);
        let complete = ["settle-attempt", &a, "--to", "COMPLETED", "--why", "exit 0"];
        let cancelled = [
            "settle-attempt",
            &a,
            "--to",
            "CANCELLED",
            "--why",
            "stopped",
        ];
        if cancel_first {
            r.json(&["cancel-attempt", &a]);
            r.json(&complete);
            r.json(&cancelled);
        } else {
            r.json(&complete);
            r.json(&["cancel-attempt", &a]);
            r.json(&cancelled);
        }
        assert_eq!(r.state(&a), "COMPLETED", "the first to settle wins");
        assert_eq!(r.releases("unit-a"), 1);
        assert_eq!(r.audit(&a).iter().filter(|l| l.release).count(), 1);
        assert_eq!(r.holder("unit-a"), None);
    }
}

#[test_id(trc7c7e)]
#[test]
fn a_late_completion_and_output_under_an_older_fence_are_refused_and_kept_with_their_own_attempt() {
    let r = Rig::new();
    let a = r.reserve("unit-a", None);
    r.json(&["bind-attempt", &a, "--bead", "sp-x", "--fence", "5.0"]);
    let b = r.reserve("unit-a", Some(&a));
    assert_eq!(r.state(&a), "SUPERSEDED");
    assert_eq!(r.holder("unit-a").as_deref(), Some(b.as_str()));
    assert_eq!(r.releases("unit-a"), 0, "taking over a slot frees nothing");

    let (rc, why) = r.lc(&[
        "settle-attempt",
        &a,
        "--to",
        "COMPLETED",
        "--why",
        "late",
        "--fence",
        "5.0",
    ]);
    assert_eq!(rc, 3, "{why}");
    let (rc, why) = r.lc(&[
        "attempt-output",
        &a,
        "--text",
        "late words",
        "--fence",
        "5.0",
    ]);
    assert_eq!(rc, 3, "{why}");

    assert_eq!(
        r.holder("unit-a").as_deref(),
        Some(b.as_str()),
        "B stays assigned"
    );
    assert_eq!(r.state(&b), "RESERVED");
    assert_eq!(r.releases("unit-a"), 0);
    let outputs: Vec<AttemptOutput> = r.s.attempt_outputs(&a).unwrap();
    assert_eq!(outputs.len(), 1);
    assert!(outputs[0].stale && outputs[0].text == "late words");
    assert!(
        r.s.attempt_outputs(&b).unwrap().is_empty(),
        "nothing reaches the successor"
    );
    let refused = r.audit(&a).into_iter().filter(|l| !l.applied).count();
    assert_eq!(refused, 1, "the stale completion is audited under A");
    assert!(r.audit(&b).is_empty());
}

#[test_id(tyj24f4)]
#[test]
fn an_attempt_in_cancelling_settles_through_the_verbs_and_frees_its_slot_exactly_once() {
    let r = Rig::new();
    let a = r.reserve("unit-a", None);
    r.json(&["run-attempt", &a]);
    r.json(&["cancel-attempt", &a]);
    assert_eq!(r.state(&a), "CANCELLING");
    assert_eq!(
        r.json(&["list-attempts"])["attempts"][0]["attempt_id"],
        a.as_str()
    );
    for _ in 0..2 {
        r.json(&[
            "settle-attempt",
            &a,
            "--to",
            "CANCELLED",
            "--why",
            "unit gone",
        ]);
    }
    assert_eq!(r.state(&a), "CANCELLED");
    assert_eq!(r.releases("unit-a"), 1);
    assert!(r.json(&["list-attempts"])["attempts"]
        .as_array()
        .unwrap()
        .is_empty());
    let next = r.reserve("unit-a", None);
    assert_ne!(next, a, "a freed slot takes a new attempt");
}

#[test_id(thsx957)]
#[test]
fn a_claims_event_binds_the_attempt_to_the_claims_fence_and_a_later_claim_does_not_rebind_it() {
    let r = Rig::new();
    assert_eq!(
        r.lc(&["create-bead", "sp-x", "--repo", "spira", "--ready"])
            .0,
        0
    );
    let a = r.reserve("unit-a", None);
    let kind = r#"{"Claim":{"holder":"dwarf-x@1.2","lease_until":9999999999,"stack":{},"stack_depth":0,"stack_max_depth":4,"persona":null,"directed":null,"account":null}}"#;
    let (rc, out) = r.lc(&[
        "event",
        "bead",
        "sp-x",
        "--expect",
        "READY",
        "--version",
        "0",
        "--actor",
        "dwarf-x",
        "--kind",
        kind,
        "--attempt",
        &a,
    ]);
    assert_eq!(rc, 0, "{out}");
    let bound = r.json(&["show-attempt", &a]);
    assert_eq!(bound["bead"], "sp-x");
    assert_eq!(bound["state"], "RUNNING");
    assert!(bound["fence"].as_str().is_some_and(|f| f.contains('.')));
    let (rc, _) = r.lc(&["bind-attempt", &a, "--bead", "sp-x", "--fence", "999999.0"]);
    assert_eq!(rc, 3, "an attempt keeps the first fence it was bound to");
}

#[test_id(tj492v6)]
#[test]
fn a_claim_naming_an_unknown_attempt_stands_and_says_the_attempt_was_not_bound() {
    let r = Rig::new();
    assert_eq!(
        r.lc(&["create-bead", "sp-x", "--repo", "spira", "--ready"])
            .0,
        0
    );
    let kind = r#"{"Claim":{"holder":"dwarf-x@1.2","lease_until":9999999999,"stack":{},"stack_depth":0,"stack_max_depth":4,"persona":null,"directed":null,"account":null}}"#;
    let (rc, out) = r.lc(&[
        "event",
        "bead",
        "sp-x",
        "--expect",
        "READY",
        "--version",
        "0",
        "--actor",
        "dwarf-x",
        "--kind",
        kind,
        "--attempt",
        "at-99999999",
    ]);
    assert_eq!(rc, 0, "the claim stands: {out}");
    assert!(out.contains("attempt at-99999999 not bound"), "{out}");
}

#[test_id(ti49yed)]
#[test]
fn a_refused_stale_event_is_counted_and_open_attempts_are_counted_by_state() {
    let r = Rig::new();
    let a = r.reserve("unit-a", None);
    r.json(&["bind-attempt", &a, "--bead", "sp-x", "--fence", "5.0"]);
    r.reserve("unit-a", Some(&a));
    let before = crate::control::store::STALE_REFUSED.load(std::sync::atomic::Ordering::Relaxed);
    assert_eq!(
        r.lc(&[
            "settle-attempt",
            &a,
            "--to",
            "COMPLETED",
            "--why",
            "late",
            "--fence",
            "5.0"
        ])
        .0,
        3
    );
    let after = crate::control::store::STALE_REFUSED.load(std::sync::atomic::Ordering::Relaxed);
    assert_eq!(after, before + 1);
    let open: Vec<_> =
        r.s.open_attempts()
            .unwrap()
            .iter()
            .map(|a| a.row.state)
            .collect();
    let series =
        crate::store_gauges::attempt_series(&open, after, std::time::SystemTime::UNIX_EPOCH);
    let value = |state: &str| {
        series
            .iter()
            .find(|s| s.labels.iter().any(|(_, v)| v == state))
            .map(|s| s.value)
    };
    assert_eq!(
        (value("RESERVED"), value("RUNNING")),
        (Some(1.0), Some(0.0))
    );
    assert!(series
        .iter()
        .any(|s| s.name == crate::store_gauges::ATTEMPT_STALE_REFUSED && s.value == after as f64));
}

#[test_id(tl9lcsh)]
#[test]
fn the_first_claims_launch_assignment_is_shown_on_the_row_and_a_later_claims_is_not_taken() {
    let r = Rig::new();
    assert_eq!(
        r.lc(&["create-bead", "sp-x", "--repo", "spira", "--ready"])
            .0,
        0
    );
    assert!(r.json(&["show", "sp-x"])["bead"].get("launch").is_none());
    let claim = |profile: &str| {
        format!(
            r#"{{"Claim":{{"holder":"dwarf-x@1.2","lease_until":9999999999,"stack":{{}},"stack_depth":0,"stack_max_depth":4,"persona":"builder","directed":null,"account":null,"launch":{{"profile":"{profile}","executor":"local","agent":"agent-{profile}","model":"model-{profile}","policy_version":"v1"}}}}}}"#
        )
    };
    let send = |state: &str, version: &str, kind: &str| {
        r.lc(&[
            "event",
            "bead",
            "sp-x",
            "--expect",
            state,
            "--version",
            version,
            "--actor",
            "dwarf-x",
            "--kind",
            kind,
        ])
    };
    let (rc, out) = send("READY", "0", &claim("A"));
    assert_eq!(rc, 0, "{out}");
    let shown = r.json(&["show", "sp-x"]);
    assert_eq!(shown["bead"]["launch"]["profile"], "A");
    let version = shown["bead"]["version"].as_str().unwrap().to_string();
    let (rc, out) = send("WORKING", &version, "\"Release\"");
    assert_eq!(rc, 0, "{out}");
    let version = r.json(&["show", "sp-x"])["bead"]["version"]
        .as_str()
        .unwrap()
        .to_string();
    let (rc, out) = send("READY", &version, &claim("B"));
    assert_eq!(rc, 0, "{out}");
    let shown = r.json(&["show", "sp-x"]);
    assert_eq!(shown["bead"]["launch"]["agent"], "agent-A");
    assert_eq!(shown["bead"]["state"], "WORKING");
}

#[test_id(t1flviz)]
#[test]
fn claim_attempts_still_names_the_claims_attempt_once_its_lapsed_lock_is_collected() {
    let r = Rig::new();
    assert_eq!(
        r.lc(&["create-bead", "sp-x", "--repo", "spira", "--ready"])
            .0,
        0
    );
    let a = r.reserve("unit-a", None);
    let kind = r#"{"Claim":{"holder":"dwarf-x@1.2","lease_until":9999999999,"stack":{},"stack_depth":0,"stack_max_depth":4,"persona":null,"directed":null,"account":null}}"#;
    let (rc, out) = r.lc(&[
        "event",
        "bead",
        "sp-x",
        "--expect",
        "READY",
        "--version",
        "0",
        "--actor",
        "dwarf-x",
        "--kind",
        kind,
        "--attempt",
        &a,
    ]);
    assert_eq!(rc, 0, "{out}");
    let named = |r: &Rig| {
        r.json(&["claim-attempts", "sp-x"])["attempts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a["attempt_id"].as_str().unwrap().to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(named(&r), [a.as_str()]);
    let fence = r.s.holder_fence("sp-x").unwrap().unwrap();
    let req = Request::new("release-lock", "test", "lc.attempt");
    r.s.contract().release(&fence, &req).unwrap();
    assert!(r.s.holder_fence("sp-x").unwrap().is_none());
    assert_eq!(named(&r), [a.as_str()]);
}

#[test_id(tf8ju55)]
#[test]
fn a_placement_for_a_superseded_attempt_is_refused_and_the_successors_is_untouched() {
    let r = Rig::new();
    let a = r.reserve("unit-a", None);
    let b = r.reserve("unit-a", Some(&a));
    let place = |id: &str, ws: &str, engine: &str| {
        r.lc(&[
            "place-attempt",
            id,
            "--allocation",
            ws,
            "--engine",
            engine,
            "--model",
            "m-1",
        ])
    };
    assert_eq!(place(&b, "ws-b", "codex").0, 0);
    let (rc, out) = place(&a, "ws-a", "claude");
    assert_eq!(rc, 3, "{out}");
    assert!(out.contains("SUPERSEDED"), "{out}");
    assert!(
        r.audit(&a)
            .iter()
            .any(|l| l.event == "Placement" && !l.applied),
        "the refusal is audited under the reporting attempt"
    );
    let shown = r.json(&["show-attempt", &b]);
    assert_eq!(shown["placement"]["allocation"], "ws-b");
    assert_eq!(shown["placement"]["engine"], "codex");
    assert_eq!(r.json(&["show-attempt", &a])["placement"], Value::Null);
}

#[test_id(twpn7om)]
#[test]
fn a_repeated_placement_adds_no_audit_and_a_different_one_is_refused_naming_the_held() {
    let r = Rig::new();
    let a = r.reserve("unit-a", None);
    let argv = |ws: &'static str| {
        [
            "place-attempt",
            a.as_str(),
            "--allocation",
            ws,
            "--engine",
            "claude",
            "--model",
            "m-1",
        ]
    };
    assert_eq!(r.json(&argv("ws-a"))["repeat"], false);
    let audited = r.audit(&a).len();
    assert_eq!(r.json(&argv("ws-a"))["repeat"], true);
    assert_eq!(r.audit(&a).len(), audited);
    let (rc, out) = r.lc(&argv("ws-z"));
    assert_eq!(rc, 3, "{out}");
    assert!(out.contains("ws-a"), "{out}");
}

#[test_id(tzrjt7p)]
#[test]
fn a_placement_missing_a_field_is_refused_naming_it_and_stores_nothing() {
    let r = Rig::new();
    let a = r.reserve("unit-a", None);
    let (rc, out) = r.lc(&[
        "place-attempt",
        &a,
        "--allocation",
        "ws-a",
        "--engine",
        "",
        "--model",
        "m-1",
    ]);
    assert_eq!(rc, 3, "{out}");
    assert!(out.contains("--engine"), "{out}");
    assert_eq!(r.json(&["show-attempt", &a])["placement"], Value::Null);
}

#[test_id(tdg81pe)]
#[test]
fn a_placement_repeated_on_a_settled_attempt_is_refused_not_answered_as_a_repeat() {
    let r = Rig::new();
    let a = r.reserve("unit-a", None);
    r.json(&["bind-attempt", &a, "--bead", "sp-x", "--fence", "5.0"]);
    let argv = [
        "place-attempt",
        a.as_str(),
        "--allocation",
        "ws-a",
        "--engine",
        "claude",
        "--model",
        "m-1",
    ];
    r.json(&argv);
    let listed = r.json(&["list-attempts"]);
    assert_eq!(listed["attempts"][0]["placement"]["model"], "m-1");
    r.json(&["settle-attempt", &a, "--to", "COMPLETED", "--why", "done"]);
    let (rc, out) = r.lc(&argv);
    assert_eq!(rc, 3, "{out}");
    assert!(out.contains("COMPLETED"), "{out}");
}
