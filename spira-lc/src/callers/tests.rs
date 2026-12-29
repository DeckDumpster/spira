//! The caller verbs against an in-memory machine that applies the REAL transition tables
//! (`lifecycle::bead::apply`, `lifecycle::delivery::apply`) and answers `show`/`list`/
//! `event` in the shape `dolt -r json` gives them — every column string-valued, JSON
//! columns as JSON text. What these prove is the composition (which row is read, which
//! event is built, under which CAS); the SQL and the CAS race are spira-lc's own and are
//! proven against a real server by the container suites (test-lc-hold.sh and friends).

use std::collections::BTreeMap;

use lifecycle::bead::{BeadEvent, BeadState, HoldKind, LifecycleRow};
use lifecycle::certify_answer::{CertifyAnswer, CertifyCause, CertifyResult};
use lifecycle::delivery::{DeliveryEvent, DeliveryRow, DeliveryState};
use lifecycle::reason::HoldCause;
use serde_json::{json, Value};

use super::*;

#[derive(Default)]
struct Fake {
    beads: BTreeMap<String, LifecycleRow>,
    deliveries: BTreeMap<String, DeliveryRow>,
    /// Every `event` call, as `(machine, key, expect, version, actor, kind-json)`.
    events: Vec<(String, String, String, String, String, String)>,
    calls: usize,
    /// Every call's arguments, joined.
    seen: Vec<String>,
    /// `(ask, work bead)` of each OPEN ask `list-asks` answers.
    open_asks: Vec<(String, String)>,
    /// Answer every call with this (a machine that cannot be reached).
    down: bool,
    /// Ask rows on the ask machine, and the `close-ask` calls made against them.
    ask_rows: Vec<String>,
    ask_closes: Vec<Vec<String>>,
    /// bead id -> the `(batch, state)` pairs it is a member of, and the `eject-member` calls made.
    batches: BTreeMap<String, Vec<(String, String)>>,
    ejects: Vec<Vec<String>>,
    /// bead id -> content status, as `plan items` reports it.
    content: BTreeMap<String, String>,
    /// The `event-seq` answer: newest seq and the keys changed after any `--since`.
    seq: u64,
    changed: Vec<String>,
    content_reads: usize,
    list_asks: usize,
    /// `list` calls with no `--ids`, `--state` or `--live`: every record.
    whole_lists: usize,
    deleted: Vec<String>,
    /// The `skew-check` answer; `None` is the planes agreeing.
    skew: Option<(i32, String)>,
    skew_checks: usize,
    /// `show` answers "cannot tell" once this many shows have been answered.
    show_fails_after: Option<usize>,
    shows: usize,
    /// `show` prints a holds column that is not a JSON array.
    garble_holds: bool,
    /// `history` answers "cannot tell".
    history_down: bool,
    /// `event` answers "cannot tell": the store took no write.
    event_fails: bool,
}

fn opt(v: &Option<String>) -> Value {
    v.clone().map(Value::String).unwrap_or(Value::Null)
}

impl Fake {
    fn bead(&mut self, id: &str, state: BeadState) -> &mut LifecycleRow {
        let mut r = LifecycleRow::filed(id);
        r.state = state;
        self.beads.insert(id.into(), r);
        self.beads.get_mut(id).unwrap()
    }
    fn row_json(r: &LifecycleRow) -> Value {
        let holds: Vec<&str> = r.holds.iter().map(|h| h.as_str()).collect();
        json!({
            "bead_id": r.bead_id, "state": r.state.as_str(), "tip": opt(&r.tip), "gate_key": opt(&r.gate_key),
            "holder": opt(&r.holder), "lease_until": r.lease_until.map(|n| Value::String(n.to_string())).unwrap_or(Value::Null),
            "holds": serde_json::to_string(&holds).unwrap(), "reason": opt(&r.reason), "version": r.version.to_string(),
            "dwarf_phase": r.phase.map(|p| Value::String(p.as_str().into())).unwrap_or(Value::Null),
            "disposition": r.disposition.map(|d| Value::String(d.as_str().into())).unwrap_or(Value::Null),
            "disposition_note": opt(&r.disposition_note),
            "ejected_red_tip": opt(&r.ejected_red_tip),
        })
    }
    fn state(&self, id: &str) -> &'static str {
        self.beads[id].state.as_str()
    }
}

fn flag(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

impl Machine for Fake {
    fn call(&mut self, args: &[String]) -> (i32, String) {
        self.calls += 1;
        self.seen.push(args.join(" "));
        if self.down {
            return (CANNOT_TELL, "cannot tell: down".into());
        }
        match args[0].as_str() {
            "show" if self.show_fails_after.is_some_and(|n| self.shows >= n) => {
                (CANNOT_TELL, "cannot tell: deadline".into())
            }
            "event" if self.event_fails => (CANNOT_TELL, "cannot tell: store down".into()),
            "history" if self.history_down => (CANNOT_TELL, "cannot tell: deadline".into()),
            "show" if self.garble_holds && self.beads.contains_key(&args[1]) => {
                let mut row = Self::row_json(&self.beads[&args[1]]);
                row["holds"] = json!("cannot tell: deadline");
                (0, json!({"bead": row, "delivery": null}).to_string())
            }
            "show" => match self.beads.get(&args[1]) {
                None => (1, "{}".into()),
                Some(r) => {
                    self.shows += 1;
                    let d = self.deliveries.get(&args[1]).map(|d| {
                        json!({"bead_id": d.bead_id, "mode": d.mode.as_str(), "state": d.state.as_str(), "version": d.version.to_string()})
                    });
                    (
                        0,
                        json!({"bead": Self::row_json(r), "delivery": d}).to_string(),
                    )
                }
            },
            "delete-bead-row" => {
                self.deleted.push(args[1].clone());
                self.beads.remove(&args[1]);
                (0, String::new())
            }
            "event-seq" => {
                let since: u64 = flag(args, "--since")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
                let keys: Vec<&String> = if since >= self.seq {
                    Vec::new()
                } else {
                    self.changed.iter().collect()
                };
                (0, json!({"seq": self.seq, "keys": keys}).to_string())
            }
            "plan" if args.get(1).map(String::as_str) == Some("items") => {
                self.content_reads += 1;
                let only_open = args.iter().any(|a| a == "--open");
                let ids = flag(args, "--ids")
                    .unwrap_or_else(|| self.content.keys().cloned().collect::<Vec<_>>().join(","));
                let rows: Vec<Value> = ids
                    .split(',')
                    .filter_map(|i| self.content.get(i).map(|st| (i, st)))
                    .filter(|(_, st)| !only_open || st.as_str() != "closed")
                    .map(|(i, st)| json!({"id": i, "status": st}))
                    .collect();
                (0, json!({"watermark": 0, "items": rows}).to_string())
            }
            "list" => {
                if flag(args, "--ids").is_none()
                    && flag(args, "--state").is_none()
                    && !args.iter().any(|a| a == "--live")
                {
                    self.whole_lists += 1;
                }
                let st = flag(args, "--state");
                let hold = flag(args, "--hold");
                let live = args.iter().any(|a| a == "--live");
                let rows: Vec<Value> = self
                    .beads
                    .values()
                    .filter(|r| !live || !r.state.is_terminal())
                    .filter(|r| {
                        st.as_deref()
                            .is_none_or(|s| s.split(',').any(|x| r.state.as_str() == x))
                    })
                    .filter(|r| {
                        flag(args, "--ids").is_none_or(|ids| ids.split(',').any(|x| r.bead_id == x))
                    })
                    .filter(|r| {
                        hold.as_deref()
                            .is_none_or(|h| r.holds.iter().any(|x| x.as_str() == h))
                    })
                    .map(Self::row_json)
                    .collect();
                (0, Value::Array(rows).to_string())
            }
            "event" => {
                let (machine, key) = (args[1].clone(), args[2].clone());
                let (expect, version, actor, kind) = (
                    flag(args, "--expect").unwrap(),
                    flag(args, "--version").unwrap(),
                    flag(args, "--actor").unwrap(),
                    flag(args, "--kind").unwrap(),
                );
                self.events.push((
                    machine.clone(),
                    key.clone(),
                    expect.clone(),
                    version.clone(),
                    actor.clone(),
                    kind.clone(),
                ));
                let ver: u64 = version.parse().unwrap();
                if machine == "bead" {
                    let Some(row) = self.beads.get(&key) else {
                        return (2, "no row".into());
                    };
                    let ev = BeadEvent {
                        expect: BeadState::from_str(&expect).unwrap(),
                        version: ver,
                        kind: serde_json::from_str(&kind).unwrap(),
                        actor,
                        at: None,
                    };
                    let o = lifecycle::bead::apply(row, &ev);
                    if let Some(refusal) = o.refusal {
                        return (REFUSED, crate::control::state::refusal_text(refusal));
                    }
                    self.beads.insert(key, o.row);
                } else {
                    let Some(row) = self.deliveries.get(&key) else {
                        return (2, "no row".into());
                    };
                    let ev = DeliveryEvent {
                        expect: DeliveryState::from_str(&expect).unwrap(),
                        version: ver,
                        kind: serde_json::from_str(&kind).unwrap(),
                        actor,
                    };
                    let o = lifecycle::delivery::apply(row, &ev);
                    if !o.applied {
                        return (REFUSED, format!("refused: {:?}", o.refusal));
                    }
                    self.deliveries.insert(key, o.row);
                }
                (0, String::new())
            }
            "history" => {
                let rows: Vec<Value> = self
                    .events
                    .iter()
                    .enumerate()
                    .filter(|(_, e)| e.1 == args[1])
                    .map(|(i, e)| {
                        let kind: Value = serde_json::from_str(&e.5).unwrap();
                        let name = kind
                            .as_object()
                            .and_then(|o| o.keys().next().cloned())
                            .unwrap_or_else(|| kind.as_str().unwrap_or("").to_string());
                        json!({"seq": (i + 1).to_string(), "event": name})
                    })
                    .collect();
                (0, Value::Array(rows).to_string())
            }
            "batches-of" => {
                let rows: Vec<Value> = self
                    .batches
                    .get(&args[1])
                    .into_iter()
                    .flatten()
                    .map(|(b, st)| json!({"batch_id": b, "state": st, "version": "3"}))
                    .collect();
                (0, Value::Array(rows).to_string())
            }
            "eject-member" => {
                self.ejects.push(args.to_vec());
                let bead = flag(args, "--bead-id").unwrap();
                if flag(args, "--expect").as_deref() == Some("ATTRIBUTING") {
                    return (REFUSED, "refused".into());
                }
                if flag(args, "--expect").as_deref() == Some("CI_RUNNING") {
                    return (REFUSED, "refused: Some(PassRunning { state: \"CI_RUNNING (pass 3, phase build)\", exit: \"to take it out at once, `queue round abandon`\" })".into());
                }
                self.batches
                    .get_mut(&bead)
                    .unwrap()
                    .retain(|(b, _)| *b != args[1]);
                (0, String::new())
            }
            "list-asks" => {
                self.list_asks += 1;
                let rows: Vec<Value> = self
                    .open_asks
                    .iter()
                    .map(|(a, w)| json!({"ask_id": a, "work_bead": w, "state": "OPEN"}))
                    .collect();
                (0, Value::Array(rows).to_string())
            }
            "show-ask" if self.ask_rows.contains(&args[1]) => {
                let closed = self.ask_closes.iter().any(|c| c[1] == args[1]);
                (0, json!({"ask_id": args[1], "state": if closed { "WITHDRAWN" } else { "OPEN" }, "quote": "q"}).to_string())
            }
            "show-ask" => (1, "{}".into()),
            "close-ask" => {
                self.ask_closes.push(args.to_vec());
                if self.ask_rows.contains(&args[1]) {
                    (0, String::new())
                } else {
                    (1, format!("close-ask: {} is no ask", args[1]))
                }
            }
            "skew-check" => {
                self.skew_checks += 1;
                self.skew
                    .clone()
                    .unwrap_or((0, "skew-check: the planes agree".into()))
            }
            other => panic!("unexpected primitive {other}"),
        }
    }
}

fn v(xs: &[&str]) -> Vec<String> {
    xs.iter().map(|s| s.to_string()).collect()
}

fn go(f: &mut Fake, verb: &str, args: &[&str]) -> Answer {
    run(verb, &v(args), f)
}

#[test_id(t5c29bm)]
#[test]
fn every_verb_is_a_caller_verb_and_no_primitive_is() {
    for verb in VERBS {
        assert!(is_verb(verb));
    }
    assert!(
        !is_verb("show") && !is_verb("event") && !is_verb("list"),
        "primitives are not caller verbs"
    );
}

// ---- holds -----------------------------------------------------------------------------

#[test_id(ta8x9ny)]
#[test]
fn a_manual_hold_with_a_bare_bead_id_or_no_reason_is_refused_and_a_snooze_is_a_wait_hold() {
    let mut f = Fake::default();
    f.bead("sp-m", BeadState::Ready);
    for bad in ["sp-blocker1", "snooze-until:99"] {
        assert_ne!(
            go(
                &mut f,
                "hold",
                &["sp-m", "manual", bad, "t", "--purpose", "sequence"]
            )
            .code,
            APPLIED,
            "{bad}"
        );
        assert_eq!(go(&mut f, "holds", &["sp-m"]).stdout, "");
    }
    assert_ne!(
        go(
            &mut f,
            "hold",
            &["sp-m", "manual", "", "t", "--purpose", "verify"]
        )
        .code,
        APPLIED
    );
    assert_eq!(
        go(&mut f, "hold", &["sp-m", "wait", "snooze-until:99", "t"]).code,
        APPLIED
    );
    assert_eq!(go(&mut f, "holds", &["sp-m"]).stdout, "wait");
}

#[test_id(t32olkc)]
#[test]
fn a_manual_hold_carries_its_reason_and_review_date_in_the_event() {
    let mut f = Fake::default();
    f.bead("sp-r", BeadState::Ready);
    let a = go(
        &mut f,
        "hold",
        &[
            "sp-r",
            "manual",
            "operator",
            "--purpose",
            "sequence",
            "--reason",
            "waits on tenancy",
            "--review-by",
            "2026-10-20",
        ],
    );
    assert_eq!(a.code, APPLIED, "{a:?}");
    assert!(
        f.events[0]
            .5
            .contains(r#""detail":"review-by:2026-10-20 waits on tenancy""#),
        "{}",
        f.events[0].5
    );
    assert_eq!(f.events[0].4, "operator");
    let bad = go(
        &mut f,
        "hold",
        &[
            "sp-r",
            "manual",
            "--purpose",
            "sequence",
            "--reason",
            "x",
            "--review-by",
            "next week",
        ],
    );
    assert_eq!(bad.code, REFUSED);
    assert_eq!(f.events.len(), 1, "a malformed date sends nothing");
    for v in [
        "2026-11-15T22:00",
        "2026-11-15junk",
        "2026-13-01",
        "2026-11-99",
        "2026-11-15T99:00:00Z",
    ] {
        assert_eq!(
            go(
                &mut f,
                "hold",
                &[
                    "sp-r",
                    "manual",
                    "--purpose",
                    "sequence",
                    "--reason",
                    "x",
                    "--review-by",
                    v
                ]
            )
            .code,
            REFUSED,
            "{v}"
        );
    }
    assert_eq!(f.events.len(), 1, "an unreadable review-by sends nothing");
    let ok = go(
        &mut f,
        "hold",
        &[
            "sp-r",
            "manual",
            "--purpose",
            "sequence",
            "--reason",
            "x",
            "--review-by",
            "2026-11-15T22:00:00Z",
        ],
    );
    assert_eq!(ok.code, APPLIED, "{ok:?}");
    assert!(
        f.events[1]
            .5
            .contains(r#""detail":"review-by:2026-11-15T22:00:00Z x""#),
        "{}",
        f.events[1].5
    );
}

#[test_id(tt0lga3)]
#[test]
fn a_manual_hold_is_refused_unheld_unless_it_names_a_known_purpose() {
    let mut f = Fake::default();
    f.bead("sp-p", BeadState::Ready);
    for flags in [&[][..], &["--purpose", "later"]] {
        let a = go(
            &mut f,
            "hold",
            &[&["sp-p", "manual", "waits", "t"], flags].concat(),
        );
        assert_eq!(a.code, REFUSED, "{flags:?}: {a:?}");
        assert!(
            a.stderr.contains("a manual hold needs --purpose sequence")
                && a.stderr.contains("--purpose verify")
                && a.stderr.contains("no hold was applied"),
            "{}",
            a.stderr
        );
        assert!(f.beads["sp-p"].holds.is_empty() && f.events.is_empty());
    }
    for kind in ["wait", "poison", "ask"] {
        let a = go(
            &mut f,
            "hold",
            &["sp-p", kind, "waits", "t", "--purpose", "sequence"],
        );
        assert_eq!(a.code, REFUSED, "{kind}: {a:?}");
        assert!(a.stderr.contains("no hold was applied"), "{}", a.stderr);
        assert!(
            f.beads["sp-p"].holds.is_empty() && f.events.is_empty(),
            "{kind}"
        );
    }
    for (purpose, cause) in [
        ("sequence", HoldCause::Sequencing),
        ("verify", HoldCause::Verification),
    ] {
        let a = go(
            &mut f,
            "hold",
            &["sp-p", "manual", "waits", "t", "--purpose", purpose],
        );
        assert_eq!(a.code, APPLIED, "{a:?}");
        assert_eq!(
            f.beads["sp-p"].manual_hold.as_ref().map(|h| h.cause),
            Some(cause),
            "{purpose}"
        );
    }
}

#[test_id(tkjppdu)]
#[test]
fn only_a_verification_hold_on_a_red_rework_tip_needs_evidence_to_lift() {
    let mut f = Fake::default();
    let tip = "c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3";
    for (id, purpose) in [("sp-seq", "sequence"), ("sp-ver", "verify")] {
        let r = f.bead(id, BeadState::Rework);
        r.tip = Some(tip.into());
        r.ejected_red_tip = Some(tip.into());
        assert_eq!(
            go(
                &mut f,
                "hold",
                &[id, "manual", "waits", "concierge", "--purpose", purpose]
            )
            .code,
            APPLIED
        );
    }
    let a = go(&mut f, "unhold", &["sp-seq", "manual", "concierge"]);
    assert_eq!(a.code, APPLIED, "{}", a.stderr);
    assert!(f.beads["sp-seq"].holds.is_empty());
    let a = go(&mut f, "unhold", &["sp-ver", "manual", "concierge"]);
    assert_eq!(a.code, REFUSED, "{}", a.stderr);
    assert!(
        a.stderr.contains("BreakGlassIncomplete") && a.stderr.contains("verification hold"),
        "{}",
        a.stderr
    );
    assert!(f.beads["sp-ver"].holds.contains(&HoldKind::Manual));
}

#[test_id(tl7etz1)]
#[test]
fn hold_suspends_without_moving_state_and_unhold_restores_it() {
    let mut f = Fake::default();
    f.bead("sp-h", BeadState::Working);
    for kind in ["poison", "wait", "manual", "ask"] {
        let purpose: &[&str] = if kind == "manual" {
            &["--purpose", "sequence"]
        } else {
            &[]
        };
        assert_eq!(
            go(
                &mut f,
                "hold",
                &[&["sp-h", kind, "held for it", "t"], purpose].concat()
            )
            .code,
            APPLIED,
            "{kind}"
        );
        assert_eq!(f.state("sp-h"), "WORKING");
        assert_eq!(go(&mut f, "holds", &["sp-h"]).stdout, kind);
        assert_eq!(go(&mut f, "held", &["sp-h", kind]).code, 0);
        assert_eq!(go(&mut f, "held", &["sp-h", "other"]).code, 1);
        if kind == "ask" {
            assert_ne!(
                go(&mut f, "unhold", &["sp-h", kind, "t"]).code,
                APPLIED,
                "an ask lifts only on a reply event"
            );
            assert_eq!(go(&mut f, "holds", &["sp-h"]).stdout, kind);
            continue;
        }
        assert_eq!(go(&mut f, "unhold", &["sp-h", kind, "t"]).code, APPLIED);
        assert_eq!(go(&mut f, "holds", &["sp-h"]).stdout, "");
    }
}

#[test_id(tgqgrrh)]
#[test]
fn hold_event_is_byte_identical_to_the_shell_librarys() {
    let mut f = Fake::default();
    f.bead("sp-j", BeadState::Ready);
    go(
        &mut f,
        "hold",
        &["sp-j", "poison", "seed \"quoted\"", "test"],
    );
    go(&mut f, "unhold", &["sp-j", "poison"]);
    go(&mut f, "hold", &["sp-j", "wait", ""]);
    go(
        &mut f,
        "hold",
        &["sp-j", "wait", "snooze-until:99 no-progress: stuck"],
    );
    let kinds: Vec<&str> = f.events.iter().map(|e| e.5.as_str()).collect();
    assert_eq!(
        kinds,
        [
            r#"{"Hold":{"kind":"Poison","cause":"attempts-exhausted","detail":"seed \"quoted\""}}"#,
            r#"{"Unhold":{"kind":"Poison"}}"#,
            r#"{"Hold":{"kind":"Wait","cause":"unlanded-blocker","detail":""}}"#,
            r#"{"Hold":{"kind":"Wait","cause":"no-progress-backoff","detail":"snooze-until:99 no-progress: stuck"}}"#,
        ]
    );
    // CAS from the same read; default actor "sentinel", as lc.sh.
    assert_eq!(
        (
            f.events[0].2.as_str(),
            f.events[0].3.as_str(),
            f.events[0].4.as_str()
        ),
        ("READY", "0", "test")
    );
    assert_eq!(
        (f.events[1].3.as_str(), f.events[1].4.as_str()),
        ("1", "sentinel")
    );
}

#[test_id(tmmak1y)]
#[test]
fn hold_refusals_and_absences_keep_the_shell_exit_codes() {
    let mut f = Fake::default();
    f.bead("sp-t", BeadState::Landed);
    assert_eq!(
        go(&mut f, "hold", &["sp-t", "poison", "x"]).code,
        REFUSED,
        "terminal refuses"
    );
    assert_eq!(
        go(&mut f, "hold", &["sp-none", "poison", "x"]).code,
        NO_ROW,
        "no row"
    );
    let a = go(&mut f, "hold", &["sp-t", "bogus", "x"]);
    assert_eq!(
        (a.code, a.stderr.as_str()),
        (CANNOT_TELL, "lc: unknown hold kind 'bogus'\n")
    );
    assert_eq!(go(&mut f, "holds", &["sp-none"]), Answer::code(0));
    assert_eq!(go(&mut f, "held", &["sp-none", "poison"]).code, 1);
    let mut down = Fake {
        down: true,
        ..Default::default()
    };
    assert_eq!(
        go(&mut down, "hold", &["sp-t", "poison", "x"]).code,
        CANNOT_TELL
    );
    assert_eq!(
        go(&mut down, "list-state", &["READY"]).code,
        CANNOT_TELL,
        "an unreachable machine is cannot tell, never an empty list"
    );
}

// ---- sp-cxfgj5: a read that failed is cannot tell, never an answer ---------------------

#[test_id(trywbcs)]
#[test]
fn holds_on_a_machine_that_cannot_tell_is_exit_2_not_an_empty_list() {
    let mut down = Fake {
        down: true,
        ..Default::default()
    };
    let a = go(&mut down, "holds", &["sp-x"]);
    assert_eq!((a.code, a.stdout.as_str()), (CANNOT_TELL, ""), "{a:?}");
    assert_eq!(
        go(&mut down, "held", &["sp-x", "poison"]).code,
        CANNOT_TELL,
        "held cannot say 'not held' when it could not read"
    );
    assert_eq!(go(&mut down, "state", &["sp-x"]).code, CANNOT_TELL);
    assert_eq!(go(&mut down, "list-held", &["poison"]).code, CANNOT_TELL);
    assert_eq!(go(&mut down, "list-state", &["READY"]).code, CANNOT_TELL);
}

#[test_id(tmemry0)]
#[test]
fn a_holds_column_that_does_not_parse_is_cannot_tell_never_unheld() {
    let mut f = Fake {
        garble_holds: true,
        ..Default::default()
    };
    f.bead("sp-g", BeadState::Ready)
        .holds
        .insert(HoldKind::Poison);
    let a = go(&mut f, "holds", &["sp-g"]);
    assert_eq!((a.code, a.stdout.as_str()), (CANNOT_TELL, ""), "{a:?}");
    assert_eq!(go(&mut f, "held", &["sp-g", "poison"]).code, CANNOT_TELL);
    assert_eq!(
        go(&mut f, "release", &["sp-g"]).code,
        CANNOT_TELL,
        "no event under a row read wrong"
    );
    assert!(f.events.is_empty());
}

#[test_id(tn8afg5)]
#[test]
fn holds_and_state_answer_typed_json_and_no_row_is_exit_1() {
    let mut f = Fake::default();
    f.bead("sp-j", BeadState::Working)
        .holds
        .insert(HoldKind::Poison);
    for verb in ["holds", "state"] {
        let a = go(&mut f, verb, &["sp-j", "--json"]);
        assert_eq!(a.code, APPLIED, "{a:?}");
        let t: lc_state::HoldsAnswer = serde_json::from_str(&a.stdout).unwrap();
        assert_eq!(
            t.typed().unwrap(),
            (BeadState::Working, vec![HoldKind::Poison])
        );
        assert_eq!(
            lc_state::holds_answer_from(a.code, &a.stdout, ""),
            lc_state::Lookup::Found((BeadState::Working, vec![HoldKind::Poison]))
        );
        let none = go(&mut f, verb, &["sp-none", "--json"]);
        assert_eq!((none.code, none.stdout.as_str()), (NO_ROW, ""));
    }
    assert_eq!(
        go(&mut f, "holds", &["sp-none"]),
        Answer::code(0),
        "the text form keeps no row as no holds"
    );
    assert_eq!(
        go(&mut f, "state", &["sp-j"]).stdout,
        "WORKING",
        "the text form is unchanged"
    );
    let mut down = Fake {
        down: true,
        ..Default::default()
    };
    let a = go(&mut down, "holds", &["sp-j", "--json"]);
    assert_eq!((a.code, a.stdout.as_str()), (CANNOT_TELL, ""));
}

#[test_id(tnu8sui)]
#[test]
fn a_delivery_exit_whose_read_cannot_tell_is_cannot_tell_not_inert() {
    let mut f = Fake {
        show_fails_after: Some(0),
        ..Default::default()
    };
    f.bead("sp-d", BeadState::Certified);
    let a = go(&mut f, "deliver", &["push-delivered", "sp-d", "abc"]);
    assert_eq!(a.code, CANNOT_TELL, "{a:?}");
    assert!(f.events.is_empty());
}

#[test_id(t94qs4a)]
#[test]
fn a_delivery_exit_on_a_bead_in_a_delivery_round_sends_nothing_and_names_the_round_state() {
    let mut f = Fake::default();
    f.bead("sp-b", BeadState::Certified);
    let mut d = DeliveryRow::start_queue("sp-b");
    d.state = DeliveryState::Batched;
    f.deliveries.insert("sp-b".into(), d);
    let a = go(&mut f, "deliver", &["push-delivered", "sp-b", "abc"]);
    assert_eq!(a.code, NO_ROW, "{a:?}");
    assert!(
        a.stdout.contains("is in a delivery round (BATCHED)"),
        "{}",
        a.stdout
    );
    assert!(f.events.is_empty());
}

#[test_id(tipmj12)]
#[test]
fn a_delivery_exit_on_a_bead_holding_an_ask_sends_nothing_and_says_why() {
    let mut f = Fake::default();
    f.bead("sp-b", BeadState::Certified)
        .holds
        .insert(HoldKind::Ask);
    let a = go(&mut f, "deliver", &["push-delivered", "sp-b", "abc"]);
    assert_eq!(a.code, NO_ROW, "{a:?}");
    assert!(a.stdout.contains("holds an ask"), "{}", a.stdout);
    assert!(f.events.is_empty());
}

#[test_id(tg7muyf)]
#[test]
fn an_infra_verdict_whose_stale_tip_check_cannot_read_is_not_applied() {
    let mut f = Fake {
        show_fails_after: Some(1),
        ..Default::default()
    };
    f.bead("sp-i", BeadState::Submitted).tip = Some("t1".into());
    let a = go(&mut f, "certify", &["sp-i", "t1", "infra"]);
    assert_eq!(a.code, CANNOT_TELL, "{a:?}");
    assert!(f.events.is_empty(), "{:?}", f.events);
}

#[test_id(t3ldm2o)]
#[test]
fn a_reply_by_seq_whose_history_cannot_tell_is_cannot_tell_not_refused() {
    let mut f = Fake {
        history_down: true,
        ..Default::default()
    };
    f.bead("sp-q", BeadState::Ready);
    assert_eq!(go(&mut f, "reply", &["sp-q", "seq:4"]).code, CANNOT_TELL);
    assert!(f.events.is_empty());
}

#[test_id(tn48t5j)]
#[test]
fn a_snooze_with_an_explanation_holds_and_a_malformed_one_is_refused_unheld() {
    let mut f = Fake::default();
    f.bead("sp-s", BeadState::Ready);
    let bad = go(
        &mut f,
        "hold",
        &["sp-s", "wait", "snooze-until:tomorrow because", "t"],
    );
    assert_eq!(bad.code, REFUSED);
    assert!(
        bad.stderr.contains("snooze-until:<epoch seconds>"),
        "{}",
        bad.stderr
    );
    let late = go(
        &mut f,
        "hold",
        &["sp-s", "wait", "wait for snooze-until:5", "t"],
    );
    assert_eq!(late.code, REFUSED);
    assert_eq!(go(&mut f, "holds", &["sp-s"]).stdout, "");
    assert_eq!(
        go(
            &mut f,
            "hold",
            &["sp-s", "wait", "snooze-until:9 because upstream lands", "t"]
        )
        .code,
        APPLIED
    );
    assert_eq!(go(&mut f, "holds", &["sp-s"]).stdout, "wait");
}

// ---- releases, drops, returns, content-on-base -----------------------------------------

#[test_id(t2p511g)]
#[test]
fn release_and_holder_dead_return_working_to_ready_and_refuse_elsewhere() {
    let mut f = Fake::default();
    f.bead("sp-r", BeadState::Working).holder = Some("dwarf-1".into());
    assert_eq!(go(&mut f, "release", &["sp-r", "t"]).code, APPLIED);
    assert_eq!(f.state("sp-r"), "READY");
    assert_eq!(go(&mut f, "release", &["sp-r"]).code, REFUSED);
    f.bead("sp-d", BeadState::Working).holder = Some("dwarf-2".into());
    assert_eq!(go(&mut f, "holder-dead", &["sp-d", "slay"]).code, APPLIED);
    assert_eq!(f.state("sp-d"), "READY");
    assert_eq!(f.events.last().unwrap().5, r#""HolderDead""#);
    f.bead("sp-sub", BeadState::Submitted).holder = Some("dwarf-3".into());
    assert_eq!(go(&mut f, "holder-dead", &["sp-sub", "slay"]).code, APPLIED);
    assert_eq!(f.state("sp-sub"), "SUBMITTED");
    assert_eq!(f.events.last().unwrap().5, r#""HolderDead""#);
}

#[test_id(tcw3uzt)]
#[test]
fn writers_acting_on_a_state_that_moved_send_no_event() {
    let mut f = Fake::default();
    f.bead("sp-ready", BeadState::Ready);
    let a = go(&mut f, "holder-dead", &["sp-ready"]);
    assert_eq!(a.code, REFUSED);
    assert!(a.stderr.contains("sp-ready is READY"), "{}", a.stderr);
    f.bead("sp-deliv", BeadState::InDelivery);
    assert_eq!(go(&mut f, "withdraw-ask", &["sp-deliv"]).code, REFUSED);
    f.bead("sp-r", BeadState::Ready);
    assert_eq!(go(&mut f, "reply", &["sp-r", "m-1@spira"]).code, REFUSED);
    assert!(f.events.is_empty(), "{:?}", f.events);
}

#[test_id(t8mhshr)]
#[test]
fn a_reply_by_hold_seq_lifts_an_ask_whose_mail_is_lost() {
    let mut f = Fake::default();
    f.bead("sp-q", BeadState::Working);
    assert_eq!(
        go(&mut f, "hold", &["sp-q", "ask", "which way?", "dwarf"]).code,
        APPLIED
    );
    assert_eq!(
        go(&mut f, "reply", &["sp-q", "seq:9", "ops"]).code,
        REFUSED,
        "no such seq"
    );
    assert_eq!(go(&mut f, "holds", &["sp-q"]).stdout, "ask");
    assert_eq!(go(&mut f, "reply", &["sp-q", "seq:1", "ops"]).code, APPLIED);
    assert_eq!(go(&mut f, "holds", &["sp-q"]).stdout, "");
}

#[test_id(twoxwcj)]
#[test]
fn certify_on_a_bead_sent_to_rework_sends_neither_submit_nor_verdict() {
    let mut f = Fake::default();
    f.bead("sp-rw", BeadState::Rework);
    let a = go(
        &mut f,
        "certify",
        &["sp-rw", "fff666", "pass", "keyB", "gate"],
    );
    assert_eq!(a.code, REFUSED);
    assert_eq!(a.cert_log.map(|c| c.0), Some("skip".into()));
    assert!(f.events.is_empty(), "{:?}", f.events);
}

#[test_id(t29any8)]
#[test]
fn drop_is_orthogonal_and_terminal() {
    let mut f = Fake::default();
    f.bead("sp-x", BeadState::Ready);
    assert_eq!(
        go(&mut f, "drop", &["sp-x", "operator decided", "slay"]).code,
        APPLIED
    );
    assert_eq!(f.state("sp-x"), "DROPPED");
    assert_eq!(f.events[0].5, r#"{"Drop":{"reason":"unwanted"}}"#);
    assert_eq!(go(&mut f, "drop", &["sp-x", "again"]).code, REFUSED);
}

#[test_id(tgkgdm2)]
#[test]
fn content_on_base_lands_any_non_terminal_state_with_its_proof() {
    let mut f = Fake::default();
    f.bead("sp-c", BeadState::Working);
    assert_eq!(
        go(&mut f, "content-on-base", &["sp-c", "merge-tree:abc"]).code,
        APPLIED
    );
    assert_eq!(f.state("sp-c"), "LANDED");
    assert_eq!(f.beads["sp-c"].reason.as_deref(), Some("merge-tree:abc"));
    assert_eq!(f.events[0].4, "hel", "lc_content_on_base's default actor");
    assert_eq!(
        go(&mut f, "content-on-base", &["sp-c", "again"]).code,
        REFUSED
    );
}

#[test_id(t58jq45)]
#[test]
fn supersede_retires_a_non_terminal_bead_by_its_successor_and_refuses_a_terminal_one() {
    let mut f = Fake::default();
    f.bead("sp-s", BeadState::Ready)
        .holds
        .insert(HoldKind::Manual);
    assert_eq!(go(&mut f, "supersede", &["sp-s", "sp-succ"]).code, APPLIED);
    assert_eq!(f.state("sp-s"), "SUPERSEDED");
    assert_eq!(f.beads["sp-s"].reason.as_deref(), Some("sp-succ"));
    assert_eq!(f.events[0].4, "operator");
    assert_eq!(f.events[0].5, r#"{"Supersede":{"by":"sp-succ"}}"#);
    assert_eq!(go(&mut f, "supersede", &["sp-s", "sp-other"]).code, REFUSED);
}

// ---- reads -----------------------------------------------------------------------------

#[test_id(tjvt7oa)]
#[test]
fn state_and_the_bulk_lists_keep_their_line_shapes() {
    let mut f = Fake::default();
    let w = f.bead("sp-1", BeadState::Working);
    w.holder = Some("dwarf-1".into());
    w.lease_until = Some(1_700_000_000);
    w.holds.insert(HoldKind::Wait);
    w.holds.insert(HoldKind::Poison);
    f.bead("sp-2", BeadState::Ready)
        .holds
        .insert(HoldKind::Poison);
    f.bead("sp-3", BeadState::Working);
    assert_eq!(go(&mut f, "state", &["sp-1"]).stdout, "WORKING");
    assert_eq!(go(&mut f, "state", &["sp-9"]).code, NO_ROW);
    assert_eq!(go(&mut f, "list-held", &["poison"]).stdout, "sp-1\nsp-2");
    assert_eq!(
        go(&mut f, "list-state", &["WORKING"]).stdout,
        "sp-1\t1700000000\tpoison,wait\nsp-3\t\t"
    );
}

#[test_id(tf6cslw)]
#[test]
fn list_held_never_names_a_terminal_bead() {
    let mut f = Fake::default();
    f.bead("sp-live", BeadState::Ready)
        .holds
        .insert(HoldKind::Manual);
    for (id, st) in [
        ("sp-l", BeadState::Landed),
        ("sp-s", BeadState::Superseded),
        ("sp-d", BeadState::Dropped),
        ("sp-n", BeadState::Done),
    ] {
        f.bead(id, st).holds.insert(HoldKind::Manual);
    }
    assert_eq!(go(&mut f, "list-held", &["manual"]).stdout, "sp-live");
}

// ---- delivery exits --------------------------------------------------------------------

// ---- certification ---------------------------------------------------------------------

#[test_id(ttifz2u)]
#[test]
fn certify_on_a_bead_a_dwarf_is_working_sends_neither_submit_nor_verdict() {
    let tip = "f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6";
    for verdict in [
        &["pass", "keyB", "gate"][..],
        &["red", "suites-failed", "gate"][..],
    ] {
        let mut f = Fake::default();
        f.bead("sp-w", BeadState::Working).holder = Some("dwarf-nordri".into());
        let mut args = vec!["sp-w", tip];
        args.extend_from_slice(verdict);
        let a = go(&mut f, "certify", &args);
        assert_eq!(
            (a.code, a.cert_log.map(|c| c.0)),
            (REFUSED, Some("skip".into())),
            "{verdict:?}"
        );
        assert!(f.events.is_empty(), "{verdict:?}");
        assert_eq!(f.state("sp-w"), "WORKING");
        assert_eq!(f.beads["sp-w"].holder.as_deref(), Some("dwarf-nordri"));
    }
}

#[test_id(tx4d908)]
#[test]
fn certify_by_queue_submit_still_walks_a_working_bead_through_submit_to_its_verdict() {
    let tip = "f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6";
    let mut f = Fake::default();
    f.bead("sp-w", BeadState::Working).holder = Some("dwarf".into());
    let a = go(&mut f, "certify", &["sp-w", tip, "pass", "queue-submit"]);
    assert_eq!(a.code, APPLIED, "{}", a.stderr);
    assert_eq!(
        (f.state("sp-w"), f.beads["sp-w"].tip.as_deref()),
        ("CERTIFIED", Some(tip))
    );
    let kinds: Vec<String> = f
        .events
        .iter()
        .map(|e| {
            e.5.chars()
                .skip(2)
                .take_while(|c| c.is_alphabetic())
                .collect()
        })
        .collect();
    assert_eq!(kinds, ["Submit", "GatePass"]);
}

#[test_id(t82ts76)]
#[test]
fn certify_submit_walks_a_working_bead_to_submitted_with_no_verdict_and_leaves_a_certified_one() {
    let tip = "f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6";
    let mut f = Fake::default();
    f.bead("sp-w", BeadState::Working).holder = Some("dwarf".into());
    let a = go(&mut f, "certify", &["sp-w", tip, "submit", "queue-submit"]);
    assert_eq!(
        (a.code, a.cert_log.map(|c| c.0)),
        (APPLIED, Some("submitted".into())),
        "{}",
        a.stderr
    );
    assert_eq!(
        (f.state("sp-w"), f.beads["sp-w"].tip.as_deref()),
        ("SUBMITTED", Some(tip))
    );
    let kinds: Vec<String> = f
        .events
        .iter()
        .map(|e| {
            e.5.chars()
                .skip(2)
                .take_while(|c| c.is_alphabetic())
                .collect()
        })
        .collect();
    assert_eq!(kinds, ["Submit"]);

    let mut f = Fake::default();
    let r = f.bead("sp-c", BeadState::Certified);
    r.tip = Some(tip.into());
    let a = go(&mut f, "certify", &["sp-c", tip, "submit", "queue-submit"]);
    assert_eq!(a.code, APPLIED);
    assert!(f.events.is_empty());
    assert_eq!(f.state("sp-c"), "CERTIFIED");
}

#[test_id(to3fraj)]
#[test]
fn certify_by_queue_submit_walks_an_unclaimed_ready_bead_through_claim_and_submit() {
    let mut f = Fake::default();
    let tip = "a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1";
    f.bead("sp-rd", BeadState::Ready);
    let a = go(&mut f, "certify", &["sp-rd", tip, "pass", "queue-submit"]);
    assert_eq!(a.code, APPLIED, "{}", a.stderr);
    assert_eq!(
        (f.state("sp-rd"), f.beads["sp-rd"].tip.as_deref()),
        ("CERTIFIED", Some(tip))
    );
    let kinds: Vec<String> = f
        .events
        .iter()
        .map(|e| {
            e.5.chars()
                .skip(2)
                .take_while(|c| c.is_alphabetic())
                .collect()
        })
        .collect();
    assert_eq!(kinds, ["Claim", "Submit", "GatePass"]);
    assert!(
        f.beads["sp-rd"].holder.is_none(),
        "the walk leaves no claim behind"
    );

    f.bead("sp-keyed", BeadState::Ready);
    let a = go(&mut f, "certify", &["sp-keyed", tip, "pass", "gate"]);
    assert_eq!(
        (a.code, f.state("sp-keyed")),
        (REFUSED, "READY"),
        "only queue submit gated this tip itself"
    );

    f.bead("sp-held", BeadState::Ready)
        .holds
        .insert(lifecycle::bead::HoldKind::Wait);
    let a = go(&mut f, "certify", &["sp-held", tip, "pass", "queue-submit"]);
    assert_eq!(
        (a.code, f.state("sp-held")),
        (REFUSED, "READY"),
        "a held bead is not walked past its hold"
    );
}

#[test_id(tyqgwjz)]
#[test]
fn certify_voids_a_stale_certification_first_and_leaves_a_current_one_alone() {
    let mut f = Fake::default();
    let r = f.bead("sp-s", BeadState::Certified);
    r.tip = Some("a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1".into());
    r.gate_key = Some("keyA".into());
    // Same tip: the same pass again is idempotent — applied as "already", no event. A red
    // verdict on it is still not a SUBMITTED transition — skipped, rc 3.
    let a = go(
        &mut f,
        "certify",
        &[
            "sp-s",
            "a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1",
            "pass",
            "keyA",
        ],
    );
    assert_eq!((a.code, a.cert_log.unwrap().0), (APPLIED, "already".into()));
    let a = go(
        &mut f,
        "certify",
        &[
            "sp-s",
            "a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1",
            "red",
            "branch-red",
        ],
    );
    assert_eq!((a.code, a.cert_log.unwrap().0), (REFUSED, "skip".into()));
    assert!(f.events.is_empty());
    // Moved tip: Submit voids it, then the verdict lands on SUBMITTED.
    assert_eq!(
        go(
            &mut f,
            "certify",
            &[
                "sp-s",
                "b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2",
                "pass",
                "queue-submit"
            ]
        )
        .code,
        APPLIED
    );
    assert_eq!(
        (f.state("sp-s"), f.beads["sp-s"].tip.as_deref()),
        (
            "CERTIFIED",
            Some("b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2")
        )
    );
    assert_eq!(f.events[0].4, "lifecycle-cert", "default actor");
}

const REPLACED_TIP: &str = "a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1";
const HELD_TIP: &str = "b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2";

fn certified_at_the_held_tip() -> Fake {
    let mut f = Fake::default();
    let r = f.bead("sp-late", BeadState::Certified);
    r.tip = Some(HELD_TIP.into());
    r.gate_key = Some("keyB".into());
    f
}

fn assert_late_gate_verdict_changes_nothing(outcome: &str, detail: &str) {
    let mut f = certified_at_the_held_tip();
    let a = go(
        &mut f,
        "certify",
        &["sp-late", REPLACED_TIP, outcome, detail, "gate"],
    );
    assert!(f.events.is_empty(), "{outcome}: {:?}", f.events);
    let row = &f.beads["sp-late"];
    assert_eq!(
        (row.state, row.tip.as_deref(), row.gate_key.as_deref()),
        (BeadState::Certified, Some(HELD_TIP), Some("keyB")),
        "{outcome}"
    );
    let (kind, said) = *a.cert_log.unwrap();
    assert_eq!((a.code, kind.as_str()), (REFUSED, "skip"), "{outcome}");
    assert!(said.contains(HELD_TIP), "{said}");
    assert!(
        a.stderr.contains(&format!("tip mismatch: held {HELD_TIP}")),
        "the gate logs a stale verdict by these words: {}",
        a.stderr
    );
}

#[test_id(tf4dm4v)]
#[test]
fn certify_refuses_a_late_gate_pass_for_a_tip_a_certified_row_replaced() {
    assert_late_gate_verdict_changes_nothing("pass", "keyA");
}

#[test_id(t2c8aqm)]
#[test]
fn certify_refuses_a_late_gate_red_for_a_tip_a_certified_row_replaced() {
    assert_late_gate_verdict_changes_nothing("red", "branch-red");
}

#[test_id(tpc2ui0)]
#[test]
fn certify_refuses_a_late_gate_non_verdict_for_a_tip_a_certified_row_replaced() {
    assert_late_gate_verdict_changes_nothing("infra", "timeout");
    assert_late_gate_verdict_changes_nothing("nothing", "certifies-nothing");
}

fn answer_of(a: &Answer) -> CertifyAnswer {
    CertifyAnswer::read(a.code, &a.stdout)
        .unwrap_or_else(|| panic!("an answer its exit code agrees with: {a:?}"))
}

#[test_id(tj1fkzz)]
#[test]
fn certify_answers_applied_and_already_apart_on_stdout_with_exit_zero() {
    let mut f = Fake::default();
    f.bead("sp-t", BeadState::Submitted).tip = Some("t1".into());
    let a = go(&mut f, "certify", &["sp-t", "t1", "pass", "keyA", "gate"]);
    assert_eq!(a.code, APPLIED);
    assert_eq!(answer_of(&a), CertifyAnswer::new(CertifyResult::Applied));
    let a = go(&mut f, "certify", &["sp-t", "t1", "pass", "keyA", "gate"]);
    assert_eq!(a.code, APPLIED);
    assert_eq!(answer_of(&a), CertifyAnswer::new(CertifyResult::Already));
    assert_eq!(f.events.len(), 1, "the repeat wrote nothing");
}

#[test_id(txd71vw)]
#[test]
fn certify_answers_the_held_tip_for_a_certified_row_and_for_a_submitted_one_that_moved() {
    for (state, key) in [
        (BeadState::Certified, Some("keyB")),
        (BeadState::Submitted, None),
    ] {
        let mut f = Fake::default();
        let r = f.bead("sp-h", state);
        r.tip = Some(HELD_TIP.into());
        r.gate_key = key.map(Into::into);
        let a = go(
            &mut f,
            "certify",
            &["sp-h", REPLACED_TIP, "pass", "keyA", "gate"],
        );
        assert_eq!(a.code, REFUSED, "{state:?}");
        let got = answer_of(&a);
        assert_eq!(got.result, CertifyResult::Refused, "{state:?}");
        assert_eq!(got.cause, Some(CertifyCause::Stale), "{state:?}");
        assert_eq!(got.held.as_deref(), Some(HELD_TIP), "{state:?}");
        assert!(got.evidence.unwrap().contains(HELD_TIP), "{state:?}");
    }
}

#[test_id(tkd35p0)]
#[test]
fn certify_tells_an_absent_row_from_one_it_could_not_read_and_both_are_exit_two() {
    let mut f = Fake::default();
    let a = go(
        &mut f,
        "certify",
        &["sp-none", "t1", "pass", "keyA", "gate"],
    );
    assert_eq!(a.code, CANNOT_TELL);
    assert_eq!(answer_of(&a).cause, Some(CertifyCause::NoRow));
    assert_eq!(answer_of(&a).result, CertifyResult::Refused);

    let mut f = Fake {
        show_fails_after: Some(0),
        ..Default::default()
    };
    f.bead("sp-u", BeadState::Submitted).tip = Some("t1".into());
    let a = go(&mut f, "certify", &["sp-u", "t1", "pass", "keyA", "gate"]);
    assert_eq!(a.code, CANNOT_TELL);
    let got = answer_of(&a);
    assert_eq!(
        (got.result, got.cause),
        (
            CertifyResult::Unavailable,
            Some(CertifyCause::RowUnreadable)
        )
    );
    assert!(got.evidence.unwrap().contains("deadline"));
    assert!(f.events.is_empty());
}

#[test_id(tmadrr1)]
#[test]
fn certify_answers_a_failed_write_as_unavailable_with_the_stores_line_never_as_a_refusal() {
    let mut f = Fake {
        event_fails: true,
        ..Default::default()
    };
    f.bead("sp-w", BeadState::Submitted).tip = Some("t1".into());
    let a = go(&mut f, "certify", &["sp-w", "t1", "pass", "keyA", "gate"]);
    assert_eq!(a.code, CANNOT_TELL);
    let got = answer_of(&a);
    assert_eq!(
        (got.result, got.cause),
        (CertifyResult::Unavailable, Some(CertifyCause::WriteFailed))
    );
    assert_eq!(got.evidence.as_deref(), Some("cannot tell: store down"));
}

#[test_id(tg8xtdv)]
#[test]
fn certify_answers_an_unknown_outcome_as_a_refusal_with_exit_two() {
    let mut f = Fake::default();
    f.bead("sp-x", BeadState::Submitted).tip = Some("t1".into());
    let a = go(&mut f, "certify", &["sp-x", "t1", "bogus", "d", "gate"]);
    assert_eq!(a.code, CANNOT_TELL);
    assert_eq!(answer_of(&a).cause, Some(CertifyCause::UnknownOutcome));
}

#[test_id(tjjesjz)]
#[test]
fn certify_moves_a_certified_row_to_the_branch_tip_queue_submit_or_the_landing_pass_gated() {
    for (args, gate_key) in [
        (&["pass", "queue-submit"][..], "queue-submit"),
        (&["pass", "gate", "landing-pass"][..], "gate"),
    ] {
        let mut f = certified_at_the_held_tip();
        let a = go(
            &mut f,
            "certify",
            &[&["sp-late", REPLACED_TIP][..], args].concat(),
        );
        assert_eq!(a.code, APPLIED, "{args:?}: {a:?}");
        assert_eq!(
            (f.state("sp-late"), f.beads["sp-late"].tip.as_deref()),
            ("CERTIFIED", Some(REPLACED_TIP))
        );
        let kinds: Vec<&str> = f.events.iter().map(|e| e.5.as_str()).collect();
        assert_eq!(
            kinds,
            [
                format!(r#"{{"Submit":{{"tip":"{REPLACED_TIP}"}}}}"#),
                format!(r#"{{"GatePass":{{"tip":"{REPLACED_TIP}","gate_key":"{gate_key}"}}}}"#),
            ]
        );
    }
}

#[test_id(tdben6i)]
#[test]
fn certify_records_a_moved_tip_on_a_submitted_bead_before_a_pass_and_never_before_a_red() {
    let (old, new) = ("a".repeat(40), "b".repeat(40));
    let (old, new) = (old.as_str(), new.as_str());
    let mut f = Fake::default();
    f.bead("sp-m", BeadState::Submitted).tip = Some(old.into());
    go(&mut f, "certify", &["sp-m", new, "pass", "keyA"]);
    assert!(
        !f.events.iter().any(|e| e.5.contains("Submit")),
        "a keyed worker pass never moves the tip"
    );
    f.events.clear();
    let a = go(&mut f, "certify", &["sp-m", new, "pass", "queue-submit"]);
    assert_eq!(a.code, APPLIED);
    assert_eq!(
        (f.state("sp-m"), f.beads["sp-m"].tip.as_deref()),
        ("CERTIFIED", Some(new))
    );
    let kinds: Vec<String> = f.events.iter().map(|e| e.5.clone()).collect();
    let want = [
        format!(r#"{{"Submit":{{"tip":"{new}"}}}}"#),
        format!(r#"{{"GatePass":{{"tip":"{new}","gate_key":"queue-submit"}}}}"#),
    ];
    let kinds: Vec<&str> = kinds.iter().map(|k| k.as_str()).collect();
    let want: Vec<&str> = want.iter().map(|k| k.as_str()).collect();
    assert_eq!(kinds, want);

    let mut f = Fake::default();
    f.bead("sp-n", BeadState::Submitted).tip = Some(old.into());
    let a = go(&mut f, "certify", &["sp-n", new, "red", "branch-red"]);
    assert_eq!(f.beads["sp-n"].tip.as_deref(), Some(old), "{a:?}");
}

#[test_id(tb99qgr)]
#[test]
fn a_red_certify_records_the_step_and_message_on_the_gate_red_and_omits_them_when_empty() {
    let tip = "dddddddddddddddddddddddddddddddddddddddd";
    let mut f = Fake::default();
    f.bead("sp-r", BeadState::Submitted).tip = Some(tip.into());
    let a = go(
        &mut f,
        "certify",
        &[
            "sp-r",
            tip,
            "red",
            "branch-red",
            "landing-pass",
            "fixture-config",
            "SPIRA_X is not declared",
        ],
    );
    assert_eq!(a.code, APPLIED);
    assert_eq!(
        f.events[0].5,
        format!(
            r#"{{"GateRed":{{"tip":"{tip}","reason":"suites-failed","step":"fixture-config","message":"SPIRA_X is not declared","run_started":0}}}}"#
        )
    );
    let mut f = Fake::default();
    f.bead("sp-q", BeadState::Submitted).tip = Some(tip.into());
    go(
        &mut f,
        "certify",
        &["sp-q", tip, "red", "branch-red", "landing-pass", "", ""],
    );
    assert_eq!(
        f.events[0].5,
        format!(r#"{{"GateRed":{{"tip":"{tip}","reason":"suites-failed","run_started":0}}}}"#)
    );
}

#[test_id(ttjtmbr)]
#[test]
fn certify_carries_the_deny_list_of_a_red_and_of_a_rejudge_to_the_machine() {
    let tip = "dddddddddddddddddddddddddddddddddddddddd";
    let mut f = Fake::default();
    f.bead("sp-r", BeadState::Submitted).tip = Some(tip.into());
    go(
        &mut f,
        "certify",
        &["sp-r", tip, "red", "branch-red", "gate", "", "", "d1"],
    );
    assert_eq!(f.beads["sp-r"].red_deny.as_deref(), Some("d1"));
    assert_eq!(
        go(
            &mut f,
            "certify",
            &[
                "sp-r",
                tip,
                "rejudge-red",
                "branch-red",
                "landing-pass",
                "",
                "",
                "d2"
            ]
        )
        .code,
        APPLIED
    );
    assert_eq!(
        (f.beads["sp-r"].state, f.beads["sp-r"].red_deny.as_deref()),
        (BeadState::Rework, Some("d2"))
    );
    assert_eq!(
        go(
            &mut f,
            "certify",
            &["sp-r", tip, "rejudged", "", "landing-pass"]
        )
        .code,
        APPLIED
    );
    assert_eq!(f.beads["sp-r"].state, BeadState::Submitted);
    assert_eq!(
        go(
            &mut f,
            "certify",
            &["sp-r", tip, "rejudged", "", "landing-pass"]
        )
        .code,
        REFUSED
    );
}

#[test_id(trc7vk3)]
#[test]
fn certify_skips_an_infra_verdict_on_a_tip_the_row_has_left() {
    let mut f = Fake::default();
    f.bead("sp-st", BeadState::Submitted).tip =
        Some("9191919191919191919191919191919191919191".into());
    let a = go(
        &mut f,
        "certify",
        &[
            "sp-st",
            "9090909090909090909090909090909090909090",
            "infra",
            "-",
        ],
    );
    assert_eq!((a.code, a.cert_log.unwrap().0), (REFUSED, "skip".into()));
    assert!(f.events.is_empty());
    assert_eq!(
        go(
            &mut f,
            "certify",
            &[
                "sp-st",
                "9191919191919191919191919191919191919191",
                "infra",
                "-"
            ]
        )
        .code,
        APPLIED
    );
}

#[test_id(t6srkub)]
#[test]
fn certify_nothing_marks_a_submitted_row_once_and_skips_a_tip_the_row_has_left() {
    let mut f = Fake::default();
    let (tip, left) = (
        "9191919191919191919191919191919191919191",
        "9090909090909090909090909090909090909090",
    );
    f.bead("sp-x", BeadState::Submitted).tip = Some(tip.into());
    let stale = go(
        &mut f,
        "certify",
        &["sp-x", left, "nothing", "certifies-nothing"],
    );
    assert_eq!(
        (stale.code, stale.cert_log.unwrap().0),
        (REFUSED, "skip".into())
    );
    assert!(f.events.is_empty());
    let a = go(
        &mut f,
        "certify",
        &["sp-x", tip, "nothing", "certifies-nothing"],
    );
    assert_eq!(a.code, APPLIED, "{a:?}");
    assert_eq!(
        f.events[0].5,
        format!(r#"{{"GateNothing":{{"tip":"{tip}"}}}}"#)
    );
    assert_eq!(f.state("sp-x"), "SUBMITTED");
    let again = go(
        &mut f,
        "certify",
        &["sp-x", tip, "nothing", "certifies-nothing"],
    );
    assert_eq!(
        (again.code, again.cert_log.unwrap().0),
        (APPLIED, "already".into())
    );
    assert_eq!(f.events.len(), 1, "{:?}", f.events);
}

#[test_id(tcktc0p)]
#[test]
fn certify_maps_red_reasons_and_infra_and_refuses_what_it_cannot_reach() {
    for (raw, want) in [
        ("branch-red", "suites-failed"),
        ("syntax", "syntax"),
        ("beads-data", "policy-violation"),
        ("foreign-harness", "policy-violation"),
        ("no-rebase", "no-rebase"),
        ("timeout", "timeout"),
        ("confine", "confine"),
        ("phantom-bead-id", "phantom-bead-id"),
        ("image-build", "image-build"),
        ("a-reason-never-heard-of", "suites-failed"),
    ] {
        let mut f = Fake::default();
        f.bead("sp-r", BeadState::Submitted).tip =
            Some("dddddddddddddddddddddddddddddddddddddddd".into());
        assert_eq!(
            go(
                &mut f,
                "certify",
                &[
                    "sp-r",
                    "dddddddddddddddddddddddddddddddddddddddd",
                    "red",
                    raw
                ]
            )
            .code,
            APPLIED,
            "{raw}"
        );
        assert_eq!(
            f.events[0].5,
            format!(
                r#"{{"GateRed":{{"tip":"dddddddddddddddddddddddddddddddddddddddd","reason":"{want}","run_started":0}}}}"#
            )
        );
        assert_eq!(f.state("sp-r"), "REWORK");
    }
    let mut f = Fake::default();
    f.bead("sp-i", BeadState::Submitted).tip =
        Some("eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee".into());
    assert_eq!(
        go(
            &mut f,
            "certify",
            &[
                "sp-i",
                "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
                "infra",
                "-"
            ]
        )
        .code,
        APPLIED
    );
    assert_eq!(
        f.events[0].5,
        r#"{"GateInfra":{"tip":"eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee"}}"#
    );
    assert_eq!(
        f.state("sp-i"),
        "SUBMITTED",
        "an infra verdict is a retry: the row stays SUBMITTED"
    );
    // REWORK: lifecycle-cert.sh tried Submit from REWORK too, but the machine has no such
    // transition (a REWORK bead is re-claimed first) — the attempt is refused, the row is
    // not SUBMITTED, and the verdict is skipped: rc 3, exactly as the shell answered.
    f.bead("sp-rw", BeadState::Rework);
    let a = go(
        &mut f,
        "certify",
        &[
            "sp-rw",
            "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
            "pass",
            "k",
        ],
    );
    assert_eq!((a.code, a.cert_log.unwrap().0), (REFUSED, "skip".into()));
    assert_eq!(f.state("sp-rw"), "REWORK");
    let a = go(
        &mut f,
        "certify",
        &[
            "sp-none",
            "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
            "pass",
            "k",
        ],
    );
    assert_eq!(
        (a.code, *a.cert_log.unwrap()),
        (
            CANNOT_TELL,
            ("cannot-tell".into(), "no lifecycle row yet".into())
        )
    );
    f.bead("sp-rd", BeadState::Ready);
    assert_eq!(
        go(
            &mut f,
            "certify",
            &[
                "sp-rd",
                "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
                "pass",
                "k"
            ]
        )
        .code,
        REFUSED,
        "READY never reaches SUBMITTED"
    );
    f.bead("sp-o", BeadState::Submitted).tip =
        Some("eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee".into());
    let a = go(
        &mut f,
        "certify",
        &[
            "sp-o",
            "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
            "bogus",
            "k",
        ],
    );
    assert_eq!(
        (a.code, a.cert_log.unwrap().1),
        (CANNOT_TELL, "unknown outcome bogus".into())
    );
}

#[test_id(ta5mkmq)]
#[test]
fn certify_records_a_red_verdict_for_a_bead_already_in_delivery_and_ignores_the_rest() {
    let mut f = Fake::default();
    f.bead("sp-d", BeadState::InDelivery).tip =
        Some("dddddddddddddddddddddddddddddddddddddddd".into());
    let a = go(
        &mut f,
        "certify",
        &[
            "sp-d",
            "dddddddddddddddddddddddddddddddddddddddd",
            "red",
            "branch-red",
        ],
    );
    assert_eq!(a.code, APPLIED, "{:?}", a.cert_log);
    assert_eq!(f.events.last().unwrap().2, "IN_DELIVERY");
    assert_eq!(f.state("sp-d"), "IN_DELIVERY");
    assert_eq!(
        f.beads["sp-d"].reason.as_deref(),
        Some("gate-red: suites-failed")
    );

    f.bead("sp-m", BeadState::InDelivery).tip = Some("new".into());
    let a = go(&mut f, "certify", &["sp-m", "old", "red", "branch-red"]);
    assert_eq!(a.code, REFUSED, "a red at a superseded tip is refused");
    assert_eq!(f.beads["sp-m"].reason, None);

    f.bead("sp-p", BeadState::InDelivery).tip = Some("ppp".into());
    let n = f.events.len();
    let a = go(&mut f, "certify", &["sp-p", "ppp", "pass", "k"]);
    assert_eq!(
        (a.code, f.events.len()),
        (REFUSED, n),
        "a pass in delivery changes nothing"
    );
}

#[test_id(t4f1kq8)]
#[test]
fn resubmit_records_a_moved_tip_with_no_verdict() {
    let mut f = Fake::default();
    let r = f.bead("sp-m", BeadState::Certified);
    r.tip = Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into());
    let a = go(
        &mut f,
        "resubmit",
        &["sp-m", "c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3"],
    );
    assert_eq!(
        (a.code, *a.cert_log.unwrap()),
        (
            APPLIED,
            (
                "applied".into(),
                "resubmit tip=c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3".into()
            )
        )
    );
    assert_eq!(
        (f.state("sp-m"), f.beads["sp-m"].tip.as_deref()),
        (
            "SUBMITTED",
            Some("c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3")
        )
    );
    let a = go(
        &mut f,
        "resubmit",
        &["sp-m", "dddddddddddddddddddddddddddddddddddddddd"],
    );
    assert_eq!((a.code, a.cert_log.unwrap().0), (REFUSED, "skip".into()));
    assert_eq!(
        go(
            &mut f,
            "resubmit",
            &["sp-none", "dddddddddddddddddddddddddddddddddddddddd"]
        )
        .code,
        CANNOT_TELL
    );
}

#[test_id(t9e00qk)]
#[test]
fn resubmit_submitted_moves_a_submitted_row_to_the_gated_tip_and_only_then() {
    let mut f = Fake::default();
    let held = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let gated = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    f.bead("sp-s", BeadState::Submitted).tip = Some(held.into());
    let a = go(&mut f, "certify", &["sp-s", gated, "pass", "gate"]);
    assert_eq!(a.code, REFUSED, "the stale-tip pass is refused first");
    let a = go(&mut f, "resubmit-submitted", &["sp-s", gated]);
    assert_eq!(a.code, APPLIED, "{:?}", a.cert_log);
    assert_eq!(
        (f.state("sp-s"), f.beads["sp-s"].tip.as_deref()),
        ("SUBMITTED", Some(gated))
    );
    assert_eq!(
        go(&mut f, "certify", &["sp-s", gated, "pass", "gate"]).code,
        APPLIED
    );
    assert_eq!(f.state("sp-s"), "CERTIFIED");
    let a = go(&mut f, "resubmit-submitted", &["sp-s", held]);
    assert_eq!(
        (a.code, f.state("sp-s")),
        (REFUSED, "CERTIFIED"),
        "only a SUBMITTED row is moved"
    );
}

#[test_id(tm85g57)]
#[test]
fn resubmit_on_a_rework_bead_names_its_refusal() {
    let mut f = Fake::default();
    f.bead("sp-rw", BeadState::Rework);
    let a = go(
        &mut f,
        "resubmit",
        &["sp-rw", "dddddddddddddddddddddddddddddddddddddddd"],
    );
    assert_eq!((a.code, f.state("sp-rw")), (REFUSED, "REWORK"));
    assert!(
        a.stderr.contains("sp-rw is REWORK") && a.stderr.contains("spira-lc event"),
        "{}",
        a.stderr
    );
}

#[test_id(tjylmyu)]
#[test]
fn retip_moves_ready_and_held_rework_beads_to_submitted_and_refuses_a_working_one() {
    let mut f = Fake::default();
    f.bead("sp-r", BeadState::Ready);
    f.bead("sp-w", BeadState::Working);
    let tip = "c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3";
    let glass = |t: &'static str| ["concierge", "hand-mended", "npm test 101/0", t];
    let call = |id: &'static str, g: [&'static str; 4]| [&[id, tip][..], &g[..]].concat();
    let a = go(&mut f, "retip", &call("sp-r", glass(tip)));
    assert_eq!(
        (a.code, f.state("sp-r"), f.beads["sp-r"].tip.as_deref()),
        (APPLIED, "SUBMITTED", Some(tip))
    );
    let a = go(&mut f, "retip", &call("sp-w", glass(tip)));
    assert_eq!((a.code, f.state("sp-w")), (REFUSED, "WORKING"));
}

#[test_id(tq2ld81)]
#[test]
fn retip_moves_a_submitted_bead_to_the_new_tip_and_leaves_it_submitted() {
    let mut f = Fake::default();
    let old = "b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2";
    let tip = "c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3";
    let r = f.bead("sp-s", BeadState::Submitted);
    r.tip = Some(old.into());
    let a = go(
        &mut f,
        "retip",
        &[
            "sp-s",
            tip,
            "concierge",
            "hand-rebased",
            "npm test 101/0",
            tip,
        ],
    );
    assert_eq!(
        (a.code, f.state("sp-s"), f.beads["sp-s"].tip.as_deref()),
        (APPLIED, "SUBMITTED", Some(tip)),
        "{}",
        a.stderr
    );
    assert!(f.beads["sp-s"]
        .reason
        .as_deref()
        .unwrap_or("")
        .contains("break_glass=true"));
}

#[test_id(t41gc25)]
#[test]
fn unholding_a_red_rework_bead_by_hand_needs_provenance() {
    let mut f = Fake::default();
    let tip = "c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3";
    let r = f.bead("sp-g", BeadState::Rework);
    r.tip = Some(tip.into());
    r.ejected_red_tip = Some(tip.into());
    r.holds.insert(HoldKind::Manual);
    let a = go(&mut f, "unhold", &["sp-g", "manual", "concierge"]);
    assert!(
        a.code != APPLIED && f.beads["sp-g"].holds.contains(&HoldKind::Manual),
        "{}",
        a.stderr
    );
    let a = go(
        &mut f,
        "unhold",
        &[
            "sp-g",
            "manual",
            "concierge",
            "--reason",
            "hand-mended",
            "--evidence",
            "npm test 101/0",
            "--evidence-tip",
            "d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4",
        ],
    );
    assert!(
        a.code != APPLIED && f.beads["sp-g"].holds.contains(&HoldKind::Manual),
        "{}",
        a.stderr
    );
    let a = go(
        &mut f,
        "unhold",
        &[
            "sp-g",
            "manual",
            "concierge",
            "--reason",
            "hand-mended",
            "--evidence",
            "npm test 101/0",
            "--evidence-tip",
            tip,
        ],
    );
    assert_eq!(a.code, APPLIED, "{}", a.stderr);
    assert!(f.beads["sp-g"].holds.is_empty());
    assert!(f.beads["sp-g"]
        .reason
        .as_deref()
        .unwrap_or("")
        .contains("break_glass=true"));
}

#[test_id(tsy3cpt)]
#[test]
fn retip_refuses_without_provenance_naming_the_missing_field() {
    let mut f = Fake::default();
    f.bead("sp-r", BeadState::Ready);
    let tip = "c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3";
    let other = "d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4";
    for (args, field) in [
        (
            vec!["sp-r", tip, "concierge", "why", "x", other],
            "evidence tip",
        ),
        (vec!["sp-r", tip, "concierge", "why", "", tip], "evidence"),
        (vec!["sp-r", tip, "concierge", "", "ran", tip], "reason"),
    ] {
        let a = go(&mut f, "retip", &args);
        assert!(
            a.code == REFUSED && a.stderr.contains(field) && f.state("sp-r") == "READY",
            "{field}: code={} {}",
            a.code,
            a.stderr
        );
    }
}

#[test_id(tb92v43)]
#[test]
fn absolve_refuses_without_evidence_and_clears_the_recorded_red_with_it() {
    let mut f = Fake::default();
    let tip = "c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3";
    let r = f.bead("sp-a", BeadState::Certified);
    r.tip = Some(tip.into());
    r.ejected_red_tip = Some(tip.into());
    for args in [
        vec!["sp-a", tip, "concierge", "infra red", "", tip],
        vec![
            "sp-a",
            tip,
            "concierge",
            "infra red",
            "image build timed out",
            "d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4",
        ],
    ] {
        let a = go(&mut f, "absolve", &args);
        assert_eq!(a.code, REFUSED, "{}", a.stderr);
        assert_eq!(f.beads["sp-a"].ejected_red_tip.as_deref(), Some(tip));
    }
    let a = go(
        &mut f,
        "absolve",
        &[
            "sp-a",
            tip,
            "concierge",
            "infra red",
            "sccache startup timeout, no suite ran",
            tip,
        ],
    );
    assert_eq!(a.code, APPLIED, "{}", a.stderr);
    assert_eq!(
        (f.state("sp-a"), f.beads["sp-a"].ejected_red_tip.clone()),
        ("CERTIFIED", None)
    );
}

/// The content store of a composed verb that never touches it.
struct NoContent;

impl crate::composed::Content for NoContent {
    fn read(&self, _: &[String]) -> Result<String, crate::composed::ReadError> {
        unimplemented!()
    }
    fn write(&self, _: &[&str]) -> Result<String, String> {
        unimplemented!()
    }
    fn write_stdin(
        &self,
        _: &[String],
        _: Option<&str>,
    ) -> Result<String, crate::content_sql::Failure> {
        unimplemented!()
    }
    fn delete(&self, _: &[String]) -> Result<(), String> {
        unimplemented!()
    }
    fn ask_label(&self) -> Result<String, String> {
        unimplemented!()
    }
    fn registry(&self) -> spira_config::repos::Registry {
        unimplemented!()
    }
}

#[test_id(tapsl9b)]
#[test]
fn unland_returns_a_false_landing_to_ready_prints_the_state_and_reopens_the_store() {
    let at = "c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3";
    let mut f = Fake::default();
    f.bead("sp-u", BeadState::Landed).reason = Some(format!("merge-tree:{at}"));
    let mut bd = FakeBd::default();
    let a = crate::composed::run(
        &v(&[
            "unland",
            "sp-u",
            "concierge",
            "never delivered",
            "git ls-tree lacks it",
            at,
        ]),
        crate::composed::Ports {
            m: &mut f,
            bd: &mut bd,
            content: &NoContent,
            stdin: &mut || Err("no stdin".into()),
            run_dir: &|| Err("no run dir".into()),
            now: 0,
            caller: &BTreeMap::new(),
        },
    );
    assert_eq!(a.code, APPLIED, "{}", a.stderr);
    assert_eq!(a.stdout, "spira-lc unland: sp-u LANDED -> READY");
    assert_eq!(f.state("sp-u"), "READY");
    assert_eq!(bd.reopened, ["sp-u"]);
    let last = f.events.last().unwrap();
    assert_eq!((last.4.as_str(), last.2.as_str()), ("concierge", "LANDED"));
    assert!(
        last.5.contains("never delivered") && last.5.contains(at),
        "{}",
        last.5
    );
}

#[test_id(tpshxaw)]
#[test]
fn unland_refusals_say_the_machines_reason_in_words_and_reopen_nothing() {
    let at = "c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3";
    let mut f = Fake::default();
    f.bead("sp-bare", BeadState::Landed).reason = Some(format!("merge-tree:{at}"));
    let tipped = f.bead("sp-tip", BeadState::Landed);
    tipped.tip = Some(at.into());
    tipped.reason = Some(format!("merge-tree:{at}"));
    f.bead("sp-ready", BeadState::Ready);
    let mut bd = FakeBd::default();
    for (id, evidence, words) in [
        ("sp-bare", "", "missing evidence"),
        ("sp-tip", "ran", "queue revert sp-tip"),
        ("sp-ready", "ran", "sp-ready is READY, and the machine"),
    ] {
        let a = unland(&v(&[id, "concierge", "why", evidence, at]), &mut f, &mut bd);
        assert_eq!(a.code, REFUSED, "{id}: {}", a.stderr);
        assert!(a.stderr.contains(words), "{id}: {}", a.stderr);
        assert!(
            !a.stderr.contains('{') && !a.stderr.contains("Some("),
            "{id}: a debug value: {}",
            a.stderr
        );
    }
    assert!(bd.reopened.is_empty(), "{:?}", bd.reopened);
}

#[test_id(t15m3ui)]
#[test]
fn retip_usage_says_the_branch_ref_is_not_moved_and_names_queue_resubmit() {
    let mut f = Fake::default();
    let a = go(&mut f, "retip", &["sp-a"]);
    assert_eq!(a.code, CANNOT_TELL);
    assert!(a.stderr.contains("queue resubmit"), "{}", a.stderr);
    assert!(a.stderr.contains("branch ref is not moved"), "{}", a.stderr);
}

#[test_id(t6wx5qd)]
#[test]
fn absolve_usage_says_the_evidence_tip_must_equal_the_tip() {
    let mut f = Fake::default();
    let a = go(&mut f, "absolve", &["sp-a"]);
    assert_eq!(a.code, CANNOT_TELL);
    assert!(
        a.stderr.contains("<evidence-tip> must equal <tip>"),
        "{}",
        a.stderr
    );
}

#[test_id(txnhyhn)]
#[test]
fn every_event_verb_needs_its_arguments() {
    let mut f = Fake::default();
    for (verb, args) in [
        ("hold", vec!["sp-a"]),
        ("drop", vec!["sp-a"]),
        ("content-on-base", vec!["sp-a"]),
        ("certify", vec!["sp-a", "t"]),
        ("deliver", vec!["push-delivered", "sp-a"]),
        ("state", vec![]),
    ] {
        let a = go(&mut f, verb, &args);
        assert_eq!(a.code, CANNOT_TELL, "{verb}");
        assert!(
            a.stderr.starts_with("usage: spira-lc "),
            "{verb}: {}",
            a.stderr
        );
    }
    assert_eq!(f.calls, 0, "a malformed call reads nothing");
}

#[test_id(tor0uvk)]
#[test]
fn log_lines_carry_libsh_logs_timestamp() {
    assert_eq!(fmt_utc(0), "1970-01-01T00:00:00Z");
    assert_eq!(fmt_utc(1_790_000_000), "2026-09-21T14:13:20Z");
    assert_eq!(fmt_utc(951_782_400), "2000-02-29T00:00:00Z");
    let l = log_line("x");
    assert!(
        l.len() == "2026-09-21T14:13:20Z spira: x\n".len() && l.ends_with("Z spira: x\n"),
        "{l}"
    );
}

#[test_id(tj94he9)]
#[test]
fn a_push_landing_with_no_delivery_round_records_landed_on_a_certified_bead() {
    // Push mode creates no delivery row; the landing is recorded on the bead (sp-51lgh).
    let mut f = Fake::default();
    f.bead("sp-q", BeadState::Certified);
    let a = go(&mut f, "deliver", &["push-delivered", "sp-q", "abc"]);
    assert_eq!(a.code, APPLIED, "{}", a.stdout);
    assert!(
        a.stdout
            .contains("lc: sp-q landed by push — CERTIFIED -> LANDED"),
        "{}",
        a.stdout
    );
    let last = f.events.last().unwrap();
    assert_eq!(last.5, r#"{"ContentOnBase":{"proof":"ancestry:abc"}}"#);
    // Not CERTIFIED (e.g. a queue-mode bead mid-delivery): still no row, nothing recorded.
    let n = f.events.len();
    f.bead("sp-r", BeadState::Submitted);
    assert_eq!(
        go(&mut f, "deliver", &["push-delivered", "sp-r", "abc"]).code,
        NO_ROW
    );
    assert_eq!(
        f.events.len(),
        n,
        "no event for a bead that is not CERTIFIED"
    );
}

// ---- unclaim / close-epic (sp-hyo5e) ---------------------------------------------------

#[derive(Default)]
struct FakeBd {
    /// bead id -> (issue_type, assignee)
    rows: BTreeMap<String, (String, Option<String>)>,
    closed: Vec<(String, String)>,
    /// bead id -> close reason, for beads bd reports closed.
    reasons: BTreeMap<String, String>,
    reopened: Vec<String>,
    /// ask bead id -> the work beads its `work-bead:` labels name.
    asks: BTreeMap<String, Vec<String>>,
    /// bead ids carrying an `external_ref`.
    external: std::collections::BTreeSet<String>,
    /// bead id -> the beads that `blocks`-depend on it (open unless in `closed`).
    dependents: BTreeMap<String, Vec<String>>,
    down: bool,
    close_fails: bool,
}

impl Bd for FakeBd {
    fn planning_watermark(&mut self) -> Result<Option<u64>, String> {
        Ok(None)
    }
    fn blocking_dependents(&mut self, id: &str) -> Result<Vec<String>, String> {
        if self.down {
            return Err("bd down".into());
        }
        Ok(self
            .dependents
            .get(id)
            .into_iter()
            .flatten()
            .filter(|d| !self.closed.iter().any(|(c, _)| c == *d))
            .cloned()
            .collect())
    }
    fn external(&mut self, id: &str) -> Result<bool, String> {
        if self.down {
            return Err("bd down".into());
        }
        Ok(self.external.contains(id))
    }
    fn work_beads(&mut self, id: &str) -> Result<Vec<String>, String> {
        if self.down {
            return Err("bd down".into());
        }
        Ok(self.asks.get(id).cloned().unwrap_or_default())
    }
    fn reopen(&mut self, id: &str) -> Result<(), String> {
        if self.down {
            return Err("bd down".into());
        }
        self.reopened.push(id.into());
        Ok(())
    }
    fn issue_type(&mut self, id: &str) -> Result<String, String> {
        if self.down {
            return Err("bd down".into());
        }
        self.rows
            .get(id)
            .map(|r| r.0.clone())
            .ok_or_else(|| "no such issue".into())
    }
    fn close(&mut self, id: &str, reason: &str) -> Result<(), String> {
        if self.close_fails {
            return Err("bd close failed".into());
        }
        self.closed.push((id.into(), reason.into()));
        Ok(())
    }
    fn closed(&mut self, ids: &[String]) -> Result<Vec<(String, String)>, String> {
        if self.down {
            return Err("bd down".into());
        }
        Ok(ids
            .iter()
            .filter_map(|i| self.reasons.get(i).map(|r| (i.clone(), r.clone())))
            .collect())
    }
    fn known(&mut self, ids: &[String]) -> Result<Vec<String>, String> {
        if self.down {
            return Err("bd down".into());
        }
        Ok(ids
            .iter()
            .filter(|i| self.rows.contains_key(*i))
            .cloned()
            .collect())
    }
    fn open_among(&mut self, ids: &[String]) -> Result<Vec<String>, String> {
        if self.down {
            return Err("bd down".into());
        }
        Ok(ids
            .iter()
            .filter(|i| self.rows.contains_key(*i) && !self.closed.iter().any(|(c, _)| c == *i))
            .cloned()
            .collect())
    }
}

#[test_id(tp4d5ai)]
#[test]
fn unclaim_releases_the_row_under_the_holders_name() {
    let mut f = Fake::default();
    f.bead("sp-u", BeadState::Working).holder = Some("dwarf-1".into());
    assert_eq!(unclaim(&v(&["sp-u", "dwarf-1"]), &mut f).code, APPLIED);
    assert_eq!(f.state("sp-u"), "READY");
    assert_eq!(f.events.last().unwrap().5, r#""Release""#);
}

#[test_id(td89kx8)]
#[test]
fn unclaim_never_robs_another_holder_and_a_claim_already_over_is_success() {
    let mut f = Fake::default();
    f.bead("sp-s", BeadState::Submitted);
    assert_eq!(unclaim(&v(&["sp-s", "dwarf-1"]), &mut f).code, APPLIED);
    assert!(
        f.events.is_empty(),
        "past WORKING: nothing to release, no event"
    );
    // Reaped and handed to another dwarf in between: refused, the new holder keeps it.
    f.bead("sp-h", BeadState::Working).holder = Some("dwarf-2".into());
    let a = unclaim(&v(&["sp-h", "dwarf-1"]), &mut f);
    assert_eq!(a.code, NO_ROW, "{}", a.stderr);
    assert_eq!(f.state("sp-h"), "WORKING");
    assert!(f.events.is_empty());
    assert_eq!(unclaim(&v(&["sp-none", "dwarf-1"]), &mut f).code, NO_ROW);
}

// covers: UC-dwarf-execution-20
#[test_id(tfpc94v)]
#[test]
fn releasing_under_the_rune_name_leaves_the_claim_held_and_the_claiming_actor_frees_it() {
    let mut f = Fake::default();
    f.bead("sp-r", BeadState::Working).holder = Some("dwarf-regin".into());
    let refused = unclaim(&v(&["sp-r", "dwarf-builder"]), &mut f);
    assert_eq!(refused.code, NO_ROW, "{}", refused.stderr);
    assert_eq!(
        (f.state("sp-r"), f.events.len()),
        ("WORKING", 0),
        "the rune's name does not release it"
    );
    assert_eq!(unclaim(&v(&["sp-r", "dwarf-regin"]), &mut f).code, APPLIED);
    assert_eq!(f.state("sp-r"), "READY");
}

#[test_id(thficws)]
#[test]
fn unclaim_needs_an_actor() {
    let mut f = Fake::default();
    assert_eq!(
        unclaim(&v(&["sp-o"]), &mut f).code,
        CANNOT_TELL,
        "no actor: usage"
    );
    assert_eq!(
        unclaim(&v(&["sp-o", ""]), &mut f).code,
        CANNOT_TELL,
        "empty actor: usage"
    );
    assert_eq!(f.calls, 0);
}

#[test_id(tw8e34r)]
#[test]
fn close_epic_closes_only_an_epic_and_writes_it_no_record() {
    let w = super::world::World::new();
    w.file("sp-e", "epic", None, &[]);
    w.file("sp-w", "task", None, &[]);
    let (mut m, mut b) = (&w, &w);
    assert_eq!(
        close_epic(&v(&["sp-e", "Pilgrimage complete"]), &mut m, &mut b).code,
        APPLIED
    );
    assert_eq!(*w.writes.borrow(), ["close sp-e"]);
    assert_eq!(
        w.lc(&["show", "sp-e"]).0,
        NO_ROW,
        "an epic has no lifecycle record"
    );
    let a = close_epic(&v(&["sp-w", "x"]), &mut m, &mut b);
    assert_eq!(a.code, REFUSED, "a work bead is never closed through bd");
    assert!(a.stderr.contains("not an epic"));
    assert_eq!(
        close_epic(&v(&["sp-gone", "x"]), &mut m, &mut b).code,
        CANNOT_TELL,
        "an unreadable type: cannot tell"
    );
    assert_eq!(
        close_epic(&v(&["sp-e"]), &mut m, &mut b).code,
        CANNOT_TELL,
        "no reason: usage"
    );
    assert_eq!(w.writes.borrow().len(), 1);
}

#[test_id(t5jhu4o)]
#[test]
fn close_epic_refuses_while_a_child_is_live_and_closes_once_every_child_is_terminal() {
    let w = super::world::World::new();
    w.file("sp-e", "epic", None, &[]);
    w.file("sp-a", "task", Some("sp-e"), &[]);
    w.file("sp-b", "task", Some("sp-e"), &[]);
    w.ok(&["create-bead", "sp-a", "--ready"]);
    w.ok(&["create-bead", "sp-b", "--ready"]);
    let (mut m, mut b) = (&w, &w);
    w.drop("sp-a");
    let a = close_epic(&v(&["sp-e", "x"]), &mut m, &mut b);
    assert_eq!(a.code, REFUSED, "{}", a.stderr);
    assert!(
        a.stderr.contains("sp-b") && !a.stderr.contains("sp-a"),
        "{}",
        a.stderr
    );
    assert!(w.writes.borrow().is_empty(), "a refusal changes nothing");
    w.drop("sp-b");
    assert_eq!(close_epic(&v(&["sp-e", "x"]), &mut m, &mut b).code, APPLIED);
    assert_eq!(*w.writes.borrow(), ["close sp-e"]);
}

// ---- renew (sp-2jf0a): the working dwarf's lease renewal --------------------------------

#[test_id(tpdkbvu)]
#[test]
fn renew_advances_the_holders_lease_and_keeps_the_row_working() {
    let mut f = Fake::default();
    let r = f.bead("sp-n", BeadState::Working);
    r.holder = Some("dwarf-1".into());
    r.lease_until = Some(600);
    for until in ["660", "720", "780"] {
        let a = go(&mut f, "renew", &["sp-n", "dwarf-1", until]);
        assert_eq!(a.code, APPLIED, "{}", a.stderr);
        assert_eq!(f.state("sp-n"), "WORKING");
        assert_eq!(f.beads["sp-n"].lease_until, Some(until.parse().unwrap()));
    }
    let (_, _, expect, _, actor, kind) = f.events.last().unwrap().clone();
    assert_eq!(
        (expect.as_str(), actor.as_str(), kind.as_str()),
        ("WORKING", "dwarf-1", r#"{"Renew":{"lease_until":780}}"#)
    );
}

#[test_id(two7r7i)]
#[test]
fn renew_by_a_non_holder_is_refused_and_leaves_the_lease_alone() {
    let mut f = Fake::default();
    let r = f.bead("sp-h", BeadState::Working);
    r.holder = Some("dwarf-2".into());
    r.lease_until = Some(600);
    let a = go(&mut f, "renew", &["sp-h", "dwarf-1", "9999"]);
    assert_eq!(a.code, NO_ROW, "{}", a.stderr);
    assert!(a.stderr.contains("dwarf-2"), "{}", a.stderr);
    assert_eq!(f.beads["sp-h"].lease_until, Some(600));
    assert!(
        f.events.is_empty(),
        "a renewal that is not ours sends nothing"
    );
    // Past WORKING (submitted, or reaped back to READY): nothing to renew, and nothing sent.
    f.bead("sp-s", BeadState::Submitted);
    assert_eq!(
        go(&mut f, "renew", &["sp-s", "dwarf-1", "9999"]).code,
        NO_ROW
    );
    f.bead("sp-r", BeadState::Ready);
    assert_eq!(
        go(&mut f, "renew", &["sp-r", "dwarf-1", "9999"]).code,
        NO_ROW
    );
    assert!(f.events.is_empty());
    assert_eq!(
        go(&mut f, "renew", &["sp-none", "dwarf-1", "9999"]).code,
        NO_ROW
    );
}

#[test_id(t3ayob3)]
#[test]
fn renew_needs_a_numeric_deadline_and_reads_nothing_without_one() {
    let mut f = Fake::default();
    for args in [
        vec!["sp-a", "dwarf-1"],
        vec!["sp-a", "dwarf-1", "soon"],
        vec!["sp-a", "", "5"],
    ] {
        let a = go(&mut f, "renew", &args);
        assert_eq!(a.code, CANNOT_TELL, "{args:?}");
        assert!(a.stderr.starts_with("usage: spira-lc "), "{}", a.stderr);
    }
    assert_eq!(f.calls, 0);
    let mut down = Fake {
        down: true,
        ..Default::default()
    };
    assert_eq!(
        go(&mut down, "renew", &["sp-a", "dwarf-1", "5"]).code,
        CANNOT_TELL
    );
}

// ---- reconcile-closed (sp-bc0rlt) ------------------------------------------------------

#[test_id(t9jzbml)]
#[test]
fn reconcile_closed_moves_a_closed_beads_ready_row_to_the_terminal_its_reason_earns() {
    let mut f = Fake::default();
    f.bead("sp-d", BeadState::Ready);
    f.bead("sp-s", BeadState::Ready);
    f.bead("sp-open", BeadState::Ready);
    f.bead("sp-w", BeadState::Working);
    let mut b = FakeBd::default();
    b.reasons.insert("sp-d".into(), "Answered: yes".into());
    b.reasons.insert(
        "sp-s".into(),
        "OUTCOME: duplicate\nSuperseded by sp-zz, same work".into(),
    );
    b.reasons.insert("sp-w".into(), "closed by hand".into());

    let dry = reconcile_closed(&[], &mut f, &mut b);
    assert_eq!(dry.code, APPLIED, "{}", dry.stderr);
    assert!(
        dry.stdout.contains("would move sp-d READY -> DROPPED"),
        "{}",
        dry.stdout
    );
    assert!(f.events.is_empty(), "a dry run writes nothing");
    assert_eq!(f.state("sp-d"), "READY");

    let ans = reconcile_closed(&v(&["--apply"]), &mut f, &mut b);
    assert_eq!(ans.code, APPLIED, "{}", ans.stdout);
    assert_eq!(f.state("sp-d"), "DROPPED");
    assert_eq!(f.state("sp-s"), "SUPERSEDED");
    assert_eq!(f.state("sp-open"), "READY", "bd says open: untouched");
    assert_eq!(
        f.state("sp-w"),
        "WORKING",
        "only never-claimed READY rows are rewritten"
    );
}

#[test_id(t8qn03m)]
#[test]
fn reconcile_closed_with_ids_touches_only_those_and_cannot_tell_when_bd_is_down() {
    let mut f = Fake::default();
    f.bead("sp-a", BeadState::Ready);
    f.bead("sp-b", BeadState::Ready);
    let mut b = FakeBd::default();
    b.reasons.insert("sp-a".into(), "x".into());
    b.reasons.insert("sp-b".into(), "x".into());
    assert_eq!(
        reconcile_closed(&v(&["--apply", "sp-a"]), &mut f, &mut b).code,
        APPLIED
    );
    assert_eq!((f.state("sp-a"), f.state("sp-b")), ("DROPPED", "READY"));
    b.down = true;
    assert_eq!(
        reconcile_closed(&v(&["--apply"]), &mut f, &mut b).code,
        CANNOT_TELL
    );
    assert_eq!(reconcile_closed(&v(&["--bogus"]), &mut f, &mut b).code, 2);
}

#[test_id(tdhormu)]
#[test]
fn reconcile_closed_reports_an_ask_hold_as_refused() {
    let mut f = Fake::default();
    f.bead("sp-h", BeadState::Ready).holds.insert(HoldKind::Ask);
    let mut b = FakeBd::default();
    b.reasons.insert("sp-h".into(), "x".into());
    let ans = reconcile_closed(&v(&["--apply", "sp-h"]), &mut f, &mut b);
    assert_eq!(ans.code, REFUSED, "{}", ans.stdout);
    assert_eq!(f.state("sp-h"), "READY");
}

// ---- reconcile-content: epics -----------------------------------------------------------

#[test_id(tprymqs)]
#[test]
fn a_full_reconcile_pass_reads_only_the_beads_bd_holds_open() {
    let w = super::world::World::new();
    for n in 0..250 {
        let id = format!("sp-old{n:03}");
        w.file(&id, "task", None, &[]);
        w.ok(&["create-bead", &id, "--ready"]);
        w.drop(&id);
        w.plan.borrow_mut().get_mut(&id).unwrap().status = "closed".into();
    }
    w.file("sp-open", "task", None, &[]);
    w.ok(&["create-bead", "sp-open", "--ready"]);
    w.drop("sp-open");
    w.file("sp-dec", "decision", None, &["ask"]);
    w.ok(&["create-ask", "sp-dec"]);
    w.ok(&[
        "close-ask",
        "sp-dec",
        "--exit",
        "answered",
        "--quote",
        "ship it",
        "--actor",
        "operator",
        "--channel",
        "pane",
    ]);
    w.file("sp-epic", "epic", None, &[]);
    w.file("sp-kid", "task", Some("sp-epic"), &[]);
    w.ok(&["create-bead", "sp-kid", "--ready"]);
    w.drop("sp-kid");
    w.plan.borrow_mut().get_mut("sp-kid").unwrap().status = "closed".into();
    w.file("sp-live-epic", "epic", None, &[]);
    w.file("sp-live-kid", "task", Some("sp-live-epic"), &[]);
    w.ok(&["create-bead", "sp-live-kid", "--ready"]);
    w.plan.borrow_mut().get_mut("sp-live-kid").unwrap().status = "closed".into();
    w.argv.borrow_mut().clear();

    let (mut m, mut b) = (&w, &w);
    let dry = reconcile_content(&[], &mut m, &mut b);
    assert_eq!(dry.code, APPLIED, "{dry:?}");
    let wants: Vec<&str> = dry
        .stdout
        .lines()
        .filter(|l| l.starts_with("would close"))
        .collect();
    assert_eq!(wants.len(), 3, "{}", dry.stdout);
    for id in ["sp-open", "sp-dec", "sp-epic"] {
        assert!(wants.iter().any(|l| l.contains(id)), "{id}: {}", dry.stdout);
    }
    assert!(
        !dry.stdout.contains("sp-live-epic"),
        "a child closed in bd with a live record is not terminal: {}",
        dry.stdout
    );
    let sent = w.argv.borrow().clone();
    assert!(
        sent.iter()
            .any(|a| a[0] == "list" && a.iter().any(|x| x.split(',').any(|i| i == "sp-live-kid"))),
        "the child's record is read by id: {sent:?}"
    );
    assert!(
        !sent.iter().any(|a| a
            .windows(2)
            .any(|p| p[0] == "--ids" && p[1].contains("sp-old"))),
        "a closed bead's id was sent: {sent:?}"
    );
    assert!(
        !sent
            .iter()
            .any(|a| a[0] == "list" && !a.iter().any(|x| x == "--ids")),
        "a whole list walk: {sent:?}"
    );
}

#[test_id(t3xxhun)]
#[test]
fn reconcile_content_closes_an_epic_once_every_child_is_terminal_and_never_one_with_none() {
    let w = super::world::World::new();
    w.file("sp-e", "epic", None, &[]);
    w.file("sp-empty", "epic", None, &[]);
    w.file("sp-a", "task", Some("sp-e"), &[]);
    w.file("sp-b", "task", Some("sp-e"), &[]);
    w.file("sp-c", "task", Some("sp-e"), &[]);
    w.ok(&["create-bead", "sp-a", "--ready"]);
    w.ok(&["create-bead", "sp-b", "--ready"]);
    w.drop("sp-a");
    w.plan.borrow_mut().get_mut("sp-c").unwrap().status = "closed".into();
    let (mut m, mut b) = (&w, &w);
    let held = reconcile_content(&v(&["--apply"]), &mut m, &mut b);
    assert_eq!(held.code, APPLIED, "{held:?}");
    assert_eq!(w.status("sp-e"), "open", "sp-b is live: {}", held.stdout);

    w.drop("sp-b");
    let dry = reconcile_content(&[], &mut m, &mut b);
    assert!(
        dry.stdout
            .contains("would close sp-e (epic-complete: 1 CLOSED, 2 DROPPED)"),
        "{}",
        dry.stdout
    );
    assert_eq!(w.status("sp-e"), "open", "a dry run writes nothing");
    let done = reconcile_content(&v(&["--apply"]), &mut m, &mut b);
    assert_eq!(
        (done.code, w.status("sp-e"), w.status("sp-empty")),
        (APPLIED, "closed".to_string(), "open".to_string()),
        "{}",
        done.stdout
    );
    assert_eq!(
        w.lc(&["show", "sp-e"]).0,
        NO_ROW,
        "closing an epic writes it no record"
    );
    let again = reconcile_content(&v(&["--apply"]), &mut m, &mut b);
    assert!(
        again.stdout.ends_with("reconcile-content: 0 closed"),
        "{}",
        again.stdout
    );
}

// ---- reconcile-content ------------------------------------------------------------------

#[test_id(txcbyaq)]
#[test]
fn reconcile_content_closes_the_store_bead_of_every_terminal_state_and_only_those() {
    let mut f = Fake::default();
    let mut b = FakeBd::default();
    for (id, st) in [
        ("sp-landed", BeadState::Landed),
        ("sp-done", BeadState::Done),
        ("sp-dropped", BeadState::Dropped),
        ("sp-super", BeadState::Superseded),
        ("sp-ready", BeadState::Ready),
        ("sp-working", BeadState::Working),
    ] {
        f.bead(id, st);
        b.rows.insert(id.into(), ("task".into(), None));
        f.content.insert(id.into(), "open".into());
    }

    let dry = reconcile_content(&[], &mut f, &mut b);
    assert_eq!(dry.code, APPLIED, "{}", dry.stderr);
    assert!(
        dry.stdout.contains("would close sp-done (lifecycle DONE)")
            && dry
                .stdout
                .ends_with("4 would close (dry run; --apply to write)"),
        "{}",
        dry.stdout
    );
    assert!(
        b.closed.is_empty() && f.events.is_empty(),
        "a dry run writes nothing"
    );

    let ans = reconcile_content(&v(&["--apply"]), &mut f, &mut b);
    assert_eq!(ans.code, APPLIED, "{}", ans.stdout);
    let mut got: Vec<&str> = b.closed.iter().map(|(i, _)| i.as_str()).collect();
    got.sort();
    assert_eq!(got, ["sp-done", "sp-dropped", "sp-landed", "sp-super"]);
    for (id, reason) in &b.closed {
        let state = f.state(id);
        assert!(
            reason.contains(&format!("the lifecycle row is {state}")),
            "{id}: {reason}"
        );
    }
    let done = &b.closed.iter().find(|(i, _)| i == "sp-done").unwrap().1;
    assert!(
        done.contains("done-without-landing") && !done.starts_with("OUTCOME: done\n"),
        "{done}"
    );
    assert!(f.events.is_empty(), "the row is never written");
    for (id, _) in &b.closed {
        f.content.insert(id.clone(), "closed".into());
    }
    assert_eq!(
        reconcile_content(&v(&["--apply"]), &mut f, &mut b).stdout,
        "reconcile-content: 0 closed"
    );
}

#[test_id(tw03vie)]
#[test]
fn reconcile_content_since_seq_reads_only_what_changed_and_nothing_when_nothing_did() {
    let mut f = Fake::default();
    let mut b = FakeBd::default();
    for id in ["sp-a", "sp-b"] {
        f.bead(id, BeadState::Landed);
        f.content.insert(id.into(), "open".into());
    }
    f.seq = 7;
    let quiet = reconcile_content(&v(&["--since-seq", "7"]), &mut f, &mut b);
    assert_eq!(quiet.code, APPLIED, "{}", quiet.stderr);
    assert_eq!(
        f.content_reads, 0,
        "an unchanged store reads no content rows"
    );
    assert_eq!(
        quiet.stdout,
        "through-seq: 7\nreconcile-content: 0 would close (dry run; --apply to write)"
    );

    f.changed = vec!["sp-a".into()];
    let one = reconcile_content(&v(&["--since-seq", "3"]), &mut f, &mut b);
    assert!(
        one.stdout.contains("would close sp-a")
            && !one.stdout.contains("sp-b")
            && one.stdout.contains("through-seq: 7"),
        "{}",
        one.stdout
    );
    let carried = reconcile_content(&v(&["--since-seq", "7", "sp-b"]), &mut f, &mut b);
    assert!(
        carried.stdout.contains("would close sp-b") && !carried.stdout.contains("sp-a"),
        "{}",
        carried.stdout
    );
    assert_eq!(
        reconcile_content(&v(&["--since-seq", "x"]), &mut f, &mut b).code,
        2
    );
}

/// Two LANDED work beads, each held by an OPEN ask.
fn two_landed_with_asks() -> Fake {
    let mut f = Fake {
        seq: 7,
        ..Default::default()
    };
    for (ask, work) in [("ask-a", "sp-a"), ("ask-b", "sp-b")] {
        f.bead(work, BeadState::Landed);
        f.open_asks.push((ask.into(), work.into()));
    }
    f
}

#[test_id(tqk3w8d)]
#[test]
fn reconcile_content_since_seq_with_nothing_after_it_lists_no_ask_and_reads_no_record() {
    let mut f = two_landed_with_asks();
    let quiet = reconcile_content(&v(&["--since-seq", "7"]), &mut f, &mut FakeBd::default());
    assert_eq!(quiet.code, APPLIED, "{}", quiet.stderr);
    assert_eq!(f.seen, ["event-seq --since 7 --limit 500"]);
}

#[test_id(tz9mf4c)]
#[test]
fn reconcile_content_since_seq_withdraws_the_ask_of_a_bead_that_landed_after_it_alone() {
    let mut f = two_landed_with_asks();
    f.changed = vec!["sp-a".into()];
    let ans = reconcile_content(&v(&["--since-seq", "3"]), &mut f, &mut FakeBd::default());
    assert!(
        ans.stdout.contains("would withdraw ask ask-a") && !ans.stdout.contains("ask-b"),
        "{}",
        ans.stdout
    );
    assert!(f.seen.iter().all(|c| !c.contains("sp-b")), "{:?}", f.seen);
}

#[test_id(trfoexp)]
#[test]
fn reconcile_content_since_seq_and_apply_by_id_never_list_every_record() {
    let mut f = Fake::default();
    let mut b = FakeBd::default();
    for id in ["sp-a", "sp-b"] {
        f.bead(id, BeadState::Landed);
        b.rows.insert(id.into(), ("task".into(), None));
        f.content.insert(id.into(), "open".into());
    }
    f.seq = 7;
    f.changed = vec!["sp-a".into()];
    let since = reconcile_content(&v(&["--since-seq", "3"]), &mut f, &mut b);
    assert!(
        since.stdout.contains("would close sp-a") && !since.stdout.contains("sp-b"),
        "{}",
        since.stdout
    );
    let applied = reconcile_content(&v(&["--apply", "sp-a"]), &mut f, &mut b);
    assert_eq!(applied.code, APPLIED, "{}", applied.stderr);
    assert_eq!(
        b.closed.iter().map(|(i, _)| i.as_str()).collect::<Vec<_>>(),
        ["sp-a"]
    );
    assert_eq!(
        f.whole_lists, 0,
        "a scoped pass reads the records of its ids only"
    );
    reconcile_content(&[], &mut f, &mut b);
    assert_eq!(
        f.whole_lists, 0,
        "a full pass reads the records of the open beads only"
    );
}

#[test_id(tltxtes)]
#[test]
fn apply_by_id_in_lc_serve_owes_the_close_and_settles_it_after_the_answer() {
    let w = super::world::World::new();
    w.file("sp-a", "task", None, &[]);
    w.ok(&["create-bead", "sp-a", "--ready"]);
    w.drop("sp-a");
    let _settler = crate::settle::install_for_test();
    let (mut m, mut b) = (&w, &w);
    let ans = reconcile_content(&v(&["--apply", "sp-a"]), &mut m, &mut b);
    assert_eq!(ans.code, APPLIED, "{ans:?}");
    assert!(
        ans.stdout.contains("owed sp-a") && ans.stdout.ends_with("reconcile-content: 1 owed"),
        "{}",
        ans.stdout
    );
    assert!(
        w.writes.borrow().is_empty(),
        "owed, not forked inside the request"
    );
    crate::callers::settle_owed_with(&ans.owed, &mut |id, r| {
        crate::reconcile_content::settle_owed(&mut b, id, r)
    });
    assert_eq!(*w.writes.borrow(), ["close sp-a"]);
}

#[test_id(t48gf2k)]
#[test]
fn apply_by_id_reads_the_ask_by_key_and_the_planning_row_once() {
    let mut f = Fake {
        ask_rows: vec!["sp-a".into()],
        ..Default::default()
    };
    f.bead("sp-a", BeadState::Landed);
    f.content.insert("sp-a".into(), "open".into());
    let mut b = FakeBd::default();
    b.rows.insert("sp-a".into(), ("task".into(), None));
    let ans = reconcile_content(&v(&["--apply", "sp-a"]), &mut f, &mut b);
    assert_eq!(ans.code, APPLIED, "{}", ans.stderr);
    assert_eq!(f.content_reads, 1, "one plan items read for the id");
    assert_eq!(f.list_asks, 0, "the ask is read by key, never listed");
}

#[test_id(t5mo803)]
#[test]
fn apply_by_id_with_the_planes_skewed_refuses_and_owes_nothing() {
    let mut f = Fake::default();
    f.bead("sp-a", BeadState::Landed);
    f.content.insert("sp-a".into(), "open".into());
    f.skew = Some((REFUSED, SKEWED.into()));
    let _settler = crate::settle::install_for_test();
    let mut b = FakeBd::default();
    let ans = reconcile_content(&v(&["--apply", "sp-a"]), &mut f, &mut b);
    assert_eq!(ans.code, REFUSED);
    assert!(ans.owed.is_empty() && b.closed.is_empty());
}

#[test_id(tfr28yf)]
#[test]
fn reconcile_content_since_seq_scoped_to_a_child_still_closes_its_complete_epic() {
    let w = super::world::World::new();
    w.file("sp-e", "epic", None, &[]);
    w.file("sp-a", "task", Some("sp-e"), &[]);
    w.file("sp-b", "task", Some("sp-e"), &[]);
    w.ok(&["create-bead", "sp-a", "--ready"]);
    w.ok(&["create-bead", "sp-b", "--ready"]);
    w.drop("sp-a");
    w.drop("sp-b");
    let (mut m, mut b) = (&w, &w);
    let done = reconcile_content(&v(&["--since-seq", "0", "sp-a", "--apply"]), &mut m, &mut b);
    assert_eq!(done.code, APPLIED, "{done:?}");
    assert_eq!(w.status("sp-e"), "closed", "{}", done.stdout);
}

#[test_id(txoh7ap)]
#[test]
fn reconcile_content_reads_no_bd_and_cannot_tell_when_the_store_is_down() {
    let mut f = Fake::default();
    f.bead("sp-done", BeadState::Done);
    f.content.insert("sp-done".into(), "open".into());
    let mut b = FakeBd {
        down: true,
        ..FakeBd::default()
    };
    let ans = reconcile_content(&v(&[]), &mut f, &mut b);
    assert_eq!(
        ans.code, APPLIED,
        "a down bd must not matter to a read: {}",
        ans.stderr
    );
    assert!(ans.stdout.contains("would close sp-done"), "{}", ans.stdout);
    let mut down = Fake::default();
    down.bead("sp-done", BeadState::Done);
    down.content.insert("sp-done".into(), "open".into());
    struct Refusing(Fake);
    impl Machine for Refusing {
        fn call(&mut self, args: &[String]) -> (i32, String) {
            if args[0] == "plan" {
                return (CANNOT_TELL, "cannot tell: deadline".into());
            }
            self.0.call(args)
        }
    }
    let mut r = Refusing(down);
    let ans = reconcile_content(&v(&["--apply"]), &mut r, &mut b);
    assert_eq!(ans.code, CANNOT_TELL);
    assert!(
        ans.stderr
            .contains("content store unreadable: cannot tell: deadline"),
        "{}",
        ans.stderr
    );
    assert!(b.closed.is_empty());
    assert_eq!(reconcile_content(&v(&["--bogus"]), &mut f, &mut b).code, 2);
}

// ---- reconcile-content: asks over a finished work item ------------------------------------

const TIP: &str = "1111111111111111111111111111111111111111";

type World = super::world::World;

fn ask_on(w: &World, ask: &str, work: &str) {
    w.file(work, "task", None, &[]);
    w.ok(&["create-bead", work, "--repo", "spira", "--ready"]);
    w.file(ask, "decision", None, &["ask"]);
    w.ok(&["create-ask", ask, "--work-bead", work]);
}

fn shown_ask(w: &World, ask: &str) -> Value {
    serde_json::from_str(&w.ok(&["show-ask", ask])).unwrap()
}

fn work_state(w: &World, id: &str) -> String {
    serde_json::from_str::<Value>(&w.ok(&["show", id])).unwrap()["bead"]["state"]
        .as_str()
        .unwrap()
        .to_string()
}

fn head_seq(w: &World) -> String {
    serde_json::from_str::<Value>(&w.ok(&["event-seq", "--head"])).unwrap()["seq"]
        .as_u64()
        .unwrap()
        .to_string()
}

fn submit(w: &World, id: &str) {
    let claim = r#"{"Claim":{"holder":"dwarf-1","lease_until":1767229200}}"#;
    w.ok(&[
        "event",
        "bead",
        id,
        "--expect",
        "READY",
        "--version",
        "0",
        "--actor",
        "test",
        "--kind",
        claim,
    ]);
    let submit = format!(r#"{{"Submit":{{"tip":"{TIP}"}}}}"#);
    w.ok(&[
        "event",
        "bead",
        id,
        "--expect",
        "WORKING",
        "--version",
        "1",
        "--actor",
        "test",
        "--kind",
        &submit,
    ]);
}

fn land(w: &World, id: &str) {
    submit(w, id);
    let pass = format!(r#"{{"GatePass":{{"tip":"{TIP}","gate_key":"k1"}}}}"#);
    w.ok(&[
        "event",
        "bead",
        id,
        "--expect",
        "SUBMITTED",
        "--version",
        "2",
        "--actor",
        "test",
        "--kind",
        &pass,
    ]);
    w.ok(&[
        "cut",
        "b-1",
        "--repo",
        "spira",
        "--head",
        "H",
        "--base",
        "B",
        "--members",
        &format!("{id}:{TIP}"),
        "--actor",
        "test",
    ]);
    w.ok(&[
        "event",
        "batch",
        "b-1",
        "--expect",
        "OPEN",
        "--version",
        "1",
        "--actor",
        "test",
        "--kind",
        r#"{"CiStarted":{"run":"r1"}}"#,
    ]);
    w.ok(&[
        "event",
        "batch",
        "b-1",
        "--expect",
        "CI_RUNNING",
        "--version",
        "2",
        "--actor",
        "test",
        "--kind",
        r#""Green""#,
    ]);
    w.ok(&[
        "land",
        "b-1",
        "--expect",
        "GREEN",
        "--version",
        "3",
        "--actor",
        "test",
        "--sha",
        "M1",
    ]);
}

fn supersede(w: &World, id: &str) {
    let mut m = w;
    let a = run("supersede", &v(&[id, "sp-next"]), &mut m);
    assert_eq!(a.code, APPLIED, "{a:?}");
}

fn dropped(w: &World, id: &str) {
    let (mut m, mut b) = (w, w);
    let a = drop_bead(&v(&[id, "--reason", "unwanted"]), &mut m, &mut b);
    assert_eq!(a.code, APPLIED, "{a:?}");
}

fn pass(w: &World, args: &[&str]) -> Answer {
    let (mut m, mut b) = (w, w);
    reconcile_content(&v(args), &mut m, &mut b)
}

#[test_id(tmwl4na)]
#[test]
fn an_open_ask_is_withdrawn_on_the_next_incremental_pass_once_its_work_item_is_over() {
    type End = fn(&World, &str);
    for (end, state) in [
        (land as End, "LANDED"),
        (supersede, "SUPERSEDED"),
        (dropped, "DROPPED"),
    ] {
        let w = World::new();
        ask_on(&w, "sp-a", "sp-w");
        let since = head_seq(&w);
        end(&w, "sp-w");
        assert_eq!(work_state(&w, "sp-w"), state);
        let a = pass(&w, &["--since-seq", &since, "--apply"]);
        assert_eq!(a.code, APPLIED, "{state}: {a:?}");
        let ask = shown_ask(&w, "sp-a");
        assert_eq!(
            (ask["state"].as_str(), ask["closed_by"].as_str()),
            (Some("WITHDRAWN"), Some("reconcile-content")),
            "{state}: {}",
            a.stdout
        );
        assert_eq!(
            ask["quote"],
            format!("work item sp-w is {state}; this ask no longer holds anything")
        );
        assert_eq!(
            w.status("sp-a"),
            "closed",
            "{state}: the decision bead closes in the same pass: {}",
            a.stdout
        );
        assert_eq!(
            serde_json::from_str::<Value>(&w.ok(&["list-asks"])).unwrap(),
            json!([]),
            "{state}: nothing is waiting"
        );
    }
}

#[test_id(t7ii06p)]
#[test]
fn an_ask_closed_since_the_seq_lists_its_decision_bead_without_reading_every_ask() {
    let w = World::new();
    for ask in ["sp-old", "sp-a"] {
        w.file(ask, "decision", None, &["ask"]);
        w.ok(&["create-ask", ask]);
    }
    let answer = |ask: &str| {
        w.ok(&[
            "close-ask",
            ask,
            "--exit",
            "answered",
            "--quote",
            "ship it",
            "--actor",
            "operator",
            "--channel",
            "pane",
        ])
    };
    answer("sp-old");
    let since = head_seq(&w);
    answer("sp-a");
    w.argv.borrow_mut().clear();
    let dry = pass(&w, &["--dry-run", "--since-seq", &since]);
    assert_eq!(dry.code, APPLIED, "{dry:?}");
    assert!(
        dry.stdout
            .lines()
            .any(|l| l == "would close sp-a (ask ANSWERED)"),
        "{}",
        dry.stdout
    );
    assert!(
        !dry.stdout.contains("sp-old"),
        "an ask closed before the seq is not read: {}",
        dry.stdout
    );
    assert!(
        !w.argv
            .borrow()
            .iter()
            .any(|a| a[0] == "list-asks" && a.contains(&"ALL".to_string())),
        "{:?}",
        w.argv.borrow()
    );
    let named = pass(&w, &["--dry-run", "--since-seq", &head_seq(&w), "sp-old"]);
    assert!(
        named.stdout.contains("would close sp-old (ask ANSWERED)"),
        "a named closed ask is listed again: {}",
        named.stdout
    );
}

#[test_id(t496684)]
#[test]
fn an_ask_that_was_an_epics_last_open_child_closes_that_epic_and_the_epic_above_it() {
    let w = World::new();
    w.file("sp-outer", "epic", None, &[]);
    w.file("sp-inner", "epic", Some("sp-outer"), &[]);
    w.file("sp-a", "decision", Some("sp-inner"), &["ask"]);
    w.ok(&["create-ask", "sp-a"]);
    let since = head_seq(&w);
    w.ok(&[
        "close-ask",
        "sp-a",
        "--exit",
        "answered",
        "--quote",
        "ship it",
        "--actor",
        "operator",
        "--channel",
        "pane",
    ]);
    let dry = pass(&w, &["--dry-run", "--since-seq", &since]);
    for line in [
        "would close sp-a (",
        "would close sp-inner (epic-complete",
        "would close sp-outer (epic-complete",
    ] {
        assert!(dry.stdout.contains(line), "{line}: {}", dry.stdout);
    }
    let retried = pass(&w, &["--dry-run", "--since-seq", &head_seq(&w), "sp-inner"]);
    assert!(
        retried
            .stdout
            .contains("would close sp-inner (epic-complete"),
        "a named epic is listed again: {}",
        retried.stdout
    );
    let alone = pass(&w, &["--apply", "sp-outer"]);
    assert_eq!(alone.code, APPLIED, "{alone:?}");
    assert_eq!(
        *w.writes.borrow(),
        ["close sp-outer"],
        "one close by id writes that id alone, whatever order the closes run in"
    );
}

#[test_id(tdzgi4u)]
#[test]
fn an_ask_over_a_done_or_unfinished_work_item_stays_open() {
    let w = World::new();
    ask_on(&w, "sp-a", "sp-done");
    ask_on(&w, "sp-b", "sp-sub");
    let (mut m, mut b) = (&w, &w);
    let done = close(
        &v(&["sp-done", "--delivered", "--reason", "design written"]),
        &mut m,
        &mut b,
        &mut no_file,
    );
    assert_eq!(done.code, APPLIED, "{done:?}");
    submit(&w, "sp-sub");
    assert_eq!(
        (work_state(&w, "sp-done"), work_state(&w, "sp-sub")),
        ("DONE".to_string(), "SUBMITTED".to_string())
    );
    for args in [
        &["--since-seq", "0", "--apply"][..],
        &["--apply"],
        &["--apply", "sp-a", "sp-b"],
    ] {
        let a = pass(&w, args);
        assert_eq!(a.code, APPLIED, "{args:?}: {a:?}");
        for ask in ["sp-a", "sp-b"] {
            assert_eq!(
                (shown_ask(&w, ask)["state"].as_str(), w.status(ask)),
                (Some("OPEN"), "open".to_string()),
                "{args:?} {ask}: {}",
                a.stdout
            );
        }
    }
}

#[test_id(t2xgb8i)]
#[test]
fn a_dry_run_lists_a_withdrawal_and_writes_nothing_and_apply_by_ask_id_makes_it() {
    let w = World::new();
    ask_on(&w, "sp-a", "sp-w");
    land(&w, "sp-w");
    for args in [&[][..], &["--since-seq", "0"], &["sp-a"]] {
        let dry = pass(&w, args);
        assert!(
            dry.stdout
                .lines()
                .any(|l| l == "would withdraw ask sp-a (work item sp-w LANDED)"),
            "{args:?}: {}",
            dry.stdout
        );
    }
    assert_eq!(
        (shown_ask(&w, "sp-a")["state"].as_str(), w.status("sp-a")),
        (Some("OPEN"), "open".to_string())
    );
    let a = pass(&w, &["--apply", "sp-a"]);
    assert_eq!(a.code, APPLIED, "{a:?}");
    assert_eq!(
        (shown_ask(&w, "sp-a")["state"].as_str(), w.status("sp-a")),
        (Some("WITHDRAWN"), "closed".to_string()),
        "{}",
        a.stdout
    );
    assert_eq!(*w.writes.borrow(), ["close sp-a"]);
}

#[test_id(tpra9y8)]
#[test]
fn inside_lc_serve_the_ask_is_withdrawn_in_the_request_and_only_its_bead_close_is_owed() {
    let w = World::new();
    ask_on(&w, "sp-a", "sp-w");
    land(&w, "sp-w");
    let _settler = crate::settle::install_for_test();
    let a = pass(&w, &["--apply", "sp-a"]);
    assert_eq!(a.code, APPLIED, "{a:?}");
    assert_eq!(shown_ask(&w, "sp-a")["state"], "WITHDRAWN");
    assert!(
        w.writes.borrow().is_empty(),
        "the bd close is owed: {}",
        a.stdout
    );
    assert_eq!(
        a.owed.to_vec(),
        vec![(
            "sp-a".to_string(),
            "ask withdrawn: work item sp-w is LANDED; this ask no longer holds anything"
                .to_string()
        )]
    );
}

#[test_id(t07zr91)]
#[test]
fn reconcile_asks_lists_and_makes_the_same_withdrawals_as_the_whole_pass() {
    let w = World::new();
    ask_on(&w, "sp-a", "sp-w");
    dropped(&w, "sp-w");
    let (mut m, mut b) = (&w, &w);
    let dry = crate::reconcile_content::reconcile_asks(&[], &mut m, &mut b);
    assert!(
        dry.stdout
            .contains("would withdraw ask sp-a (work item sp-w DROPPED)"),
        "{}",
        dry.stdout
    );
    assert_eq!(shown_ask(&w, "sp-a")["state"], "OPEN");
    let a = crate::reconcile_content::reconcile_asks(&v(&["--apply"]), &mut m, &mut b);
    assert_eq!(a.code, APPLIED, "{a:?}");
    assert_eq!(
        (shown_ask(&w, "sp-a")["state"].as_str(), w.status("sp-a")),
        (Some("WITHDRAWN"), "closed".to_string()),
        "{}",
        a.stdout
    );
}

/// Answers `close-ask` by first closing the ask for someone else, so the pass's own close is refused.
struct Beaten<'a>(&'a World);

impl Machine for Beaten<'_> {
    fn call(&mut self, args: &[String]) -> (i32, String) {
        if args[0] == "close-ask" {
            self.0.ok(&[
                "close-ask",
                &args[1],
                "--exit",
                "answered",
                "--quote",
                "ship it",
                "--actor",
                "operator",
                "--channel",
                "pane",
            ]);
        }
        let mut w = self.0;
        w.call(args)
    }
}

#[test_id(ttanzht)]
#[test]
fn an_ask_answered_between_the_read_and_the_withdrawal_keeps_its_answer_quietly() {
    let w = World::new();
    ask_on(&w, "sp-a", "sp-w");
    dropped(&w, "sp-w");
    let (mut m, mut b) = (Beaten(&w), &w);
    let a = reconcile_content(&v(&["--apply", "sp-a"]), &mut m, &mut b);
    assert_eq!(a.code, APPLIED, "{a:?}");
    assert!(!a.stdout.contains("failed") && a.stderr.is_empty(), "{a:?}");
    assert_eq!(shown_ask(&w, "sp-a")["state"], "ANSWERED");
    assert_eq!(
        w.status("sp-a"),
        "closed",
        "the bead follows the exit the ask took: {}",
        a.stdout
    );
}

#[test_id(twqhj8z)]
#[test]
fn an_unreadable_ask_list_never_holds_back_the_work_bead_closes() {
    struct NoAsks<'a>(&'a World);
    impl Machine for NoAsks<'_> {
        fn call(&mut self, args: &[String]) -> (i32, String) {
            if args[0] == "list-asks" {
                return (CANNOT_TELL, "cannot tell: deadline".into());
            }
            let mut w = self.0;
            w.call(args)
        }
    }
    let w = World::new();
    ask_on(&w, "sp-a", "sp-w");
    land(&w, "sp-w");
    let (mut m, mut b) = (NoAsks(&w), &w);
    let a = reconcile_content(&v(&["--since-seq", "0", "--apply"]), &mut m, &mut b);
    assert_eq!(a.code, CANNOT_TELL, "{a:?}");
    assert!(a.stderr.contains("list-asks failed"), "{}", a.stderr);
    assert_eq!(
        (w.status("sp-w"), shown_ask(&w, "sp-a")["state"].clone()),
        ("closed".to_string(), json!("OPEN")),
        "{}",
        a.stdout
    );
}

#[test_id(tz9hyzg)]
#[test]
fn a_refused_withdrawal_that_leaves_the_ask_open_fails_so_it_is_tried_again() {
    struct Refuses<'a>(&'a World);
    impl Machine for Refuses<'_> {
        fn call(&mut self, args: &[String]) -> (i32, String) {
            if args[0] == "close-ask" {
                return (REFUSED, "refused: lost the race to another writer".into());
            }
            let mut w = self.0;
            w.call(args)
        }
    }
    let w = World::new();
    ask_on(&w, "sp-a", "sp-w");
    dropped(&w, "sp-w");
    let (mut m, mut b) = (Refuses(&w), &w);
    let a = reconcile_content(&v(&["--apply", "sp-a"]), &mut m, &mut b);
    assert_eq!(a.code, REFUSED, "{a:?}");
    assert!(
        a.stdout.contains("failed sp-a: refused: lost the race"),
        "{}",
        a.stdout
    );
    let alone = crate::reconcile_content::reconcile_asks(&v(&["--apply"]), &mut m, &mut b);
    assert_ne!(alone.code, APPLIED, "{alone:?}");
    assert_eq!(
        (shown_ask(&w, "sp-a")["state"].clone(), w.status("sp-a")),
        (json!("OPEN"), "open".to_string())
    );
}

#[test_id(thw88sq)]
#[test]
fn reconcile_asks_still_closes_a_closed_asks_bead_when_the_work_records_are_unreadable() {
    struct NoRecords<'a>(&'a World);
    impl Machine for NoRecords<'_> {
        fn call(&mut self, args: &[String]) -> (i32, String) {
            if args[0] == "list" {
                return (CANNOT_TELL, "cannot tell: deadline".into());
            }
            let mut w = self.0;
            w.call(args)
        }
    }
    let w = World::new();
    ask_on(&w, "sp-a", "sp-w");
    w.file("sp-old", "decision", None, &["ask"]);
    w.ok(&["create-ask", "sp-old"]);
    w.ok(&[
        "close-ask",
        "sp-old",
        "--exit",
        "answered",
        "--quote",
        "ship it",
        "--actor",
        "operator",
        "--channel",
        "pane",
    ]);
    let (mut m, mut b) = (NoRecords(&w), &w);
    let a = crate::reconcile_content::reconcile_asks(&v(&["--apply"]), &mut m, &mut b);
    assert_eq!(a.code, CANNOT_TELL, "{a:?}");
    assert!(a.stderr.contains("lifecycle list failed"), "{}", a.stderr);
    assert_eq!(
        (w.status("sp-old"), w.status("sp-a")),
        ("closed".to_string(), "open".to_string()),
        "{}",
        a.stdout
    );
}

// ---- drop-orphans (sp-b411iv) ------------------------------------------------------------

#[test_id(to39ezp)]
#[test]
fn drop_orphans_moves_only_ready_rows_bd_has_no_bead_for() {
    let mut f = Fake::default();
    f.bead("sp-real", BeadState::Ready);
    f.bead("sp-gone", BeadState::Ready);
    f.bead("sp-work", BeadState::Working);
    let mut b = FakeBd::default();
    b.rows.insert("sp-real".into(), ("task".into(), None));

    let dry = drop_orphans(&[], &mut f, &mut b);
    assert_eq!(dry.code, APPLIED, "{}", dry.stderr);
    assert!(
        dry.stdout.contains("would move sp-gone READY -> DROPPED"),
        "{}",
        dry.stdout
    );
    assert!(f.events.is_empty(), "a dry run writes nothing");

    assert_eq!(drop_orphans(&v(&["--apply"]), &mut f, &mut b).code, APPLIED);
    assert_eq!(f.state("sp-gone"), "DROPPED");
    assert_eq!(f.state("sp-real"), "READY", "bd has it: untouched");
    assert_eq!(
        f.state("sp-work"),
        "WORKING",
        "only READY rows are rewritten"
    );
}

#[test_id(tgm5jwg)]
#[test]
fn drop_orphans_cannot_tell_when_bd_is_down_or_knows_nothing() {
    let mut f = Fake::default();
    f.bead("sp-a", BeadState::Ready);
    let mut b = FakeBd::default();
    assert_eq!(
        drop_orphans(&v(&["--apply"]), &mut f, &mut b).code,
        CANNOT_TELL,
        "bd knowing nothing is a misread"
    );
    assert_eq!(f.state("sp-a"), "READY");
    assert_eq!(
        drop_orphans(&v(&["--apply", "sp-a"]), &mut f, &mut b).code,
        APPLIED,
        "named explicitly it is dropped"
    );
    assert_eq!(f.state("sp-a"), "DROPPED");
    b.down = true;
    assert_eq!(
        drop_orphans(&[], &mut f, &mut b).code,
        APPLIED,
        "nothing READY left: nothing to ask bd"
    );
    f.bead("sp-b", BeadState::Ready);
    assert_eq!(drop_orphans(&[], &mut f, &mut b).code, CANNOT_TELL);
    assert_eq!(drop_orphans(&v(&["--bogus"]), &mut f, &mut b).code, 2);
}

// ---- the skew guard ------------------------------------------------------------------------

const SKEWED: &str = "refused: the planes' planning watermarks differ by 50, past SPIRA_PLANE_SKEW_MAX 25 (control plane 90, bd 40); the exit is the restore procedure: after a restore: (0)";

#[test_id(t20zn2m)]
#[test]
fn with_the_planes_skewed_reconcile_content_and_drop_orphans_refuse_to_act_and_name_the_exit() {
    let mut f = Fake::default();
    let mut b = FakeBd::default();
    f.bead("sp-landed", BeadState::Landed);
    f.content.insert("sp-landed".into(), "open".into());
    f.bead("sp-gone", BeadState::Ready);
    f.bead("sp-real", BeadState::Ready);
    b.rows.insert("sp-real".into(), ("task".into(), None));
    b.rows.insert("sp-landed".into(), ("task".into(), None));
    f.skew = Some((REFUSED, SKEWED.into()));

    let rc = reconcile_content(&v(&["--apply"]), &mut f, &mut b);
    assert_eq!(rc.code, REFUSED, "{rc:?}");
    assert!(rc.stderr.contains(SKEWED), "{}", rc.stderr);
    let dropped = drop_orphans(&v(&["--apply"]), &mut f, &mut b);
    assert_eq!(dropped.code, REFUSED, "{dropped:?}");
    assert!(
        dropped.stderr.contains("the exit is the restore procedure"),
        "{}",
        dropped.stderr
    );
    assert!(
        b.closed.is_empty() && f.events.is_empty(),
        "a refused sweep writes nothing"
    );

    let checks = f.skew_checks;
    let dry = reconcile_content(&v(&["--dry-run"]), &mut f, &mut b);
    assert!(
        dry.code == APPLIED
            && dry
                .stdout
                .ends_with("1 would close (dry run; --apply to write)"),
        "{dry:?}"
    );
    let dry = drop_orphans(&v(&["--dry-run"]), &mut f, &mut b);
    assert!(
        dry.code == APPLIED && dry.stdout.contains("would move sp-gone READY -> DROPPED"),
        "{dry:?}"
    );
    assert_eq!(
        f.skew_checks, checks,
        "a dry run acts on nothing, so it is never refused"
    );

    f.skew = Some((
        CANNOT_TELL,
        "cannot tell: bd's planning watermark: down".into(),
    ));
    assert_eq!(
        drop_orphans(&v(&["--apply"]), &mut f, &mut b).code,
        CANNOT_TELL
    );
    f.skew = None;
    assert_eq!(drop_orphans(&v(&["--apply"]), &mut f, &mut b).code, APPLIED);
    assert_eq!(f.state("sp-gone"), "DROPPED");
    assert_eq!(
        reconcile_content(&v(&["--apply", "--dry-run"]), &mut f, &mut b).code,
        2
    );
    assert_eq!(
        drop_orphans(&v(&["--dry-run", "--apply"]), &mut f, &mut b).code,
        2
    );
}

#[test_id(thy2eqb)]
#[test]
fn a_close_reason_naming_a_successor_supersedes_otherwise_drops() {
    assert_eq!(
        terminal_event_for("dup. superseded by sp-9x."),
        BeadEventKind::Supersede { by: "sp-9x".into() }
    );
    assert_eq!(
        terminal_event_for("superseded by nobody"),
        BeadEventKind::Drop {
            reason: DropReason::ClosedNoBranch
        }
    );
    assert_eq!(
        terminal_event_for(""),
        BeadEventKind::Drop {
            reason: DropReason::ClosedNoBranch
        }
    );
}

// ---- close (sp-3fue0j): the one door for closing a bead -----------------------------------

fn no_file(_: &str) -> Result<String, String> {
    Err("no reason file in this test".into())
}

#[test_id(tw46yyk)]
#[test]
fn close_records_the_end_on_the_row_before_the_store_closes() {
    let mut f = Fake::default();
    f.bead("sp-d", BeadState::Ready);
    let mut bd = FakeBd::default();
    let a = close(
        &v(&["sp-d", "--reason", "Decided by the Concierge: neither"]),
        &mut f,
        &mut bd,
        &mut no_file,
    );
    assert_eq!(a.code, APPLIED, "{}", a.stderr);
    assert_eq!(
        f.state("sp-d"),
        "DROPPED",
        "a closed bead never stays READY on its row"
    );
    assert!(
        bd.closed.is_empty(),
        "the store close runs after the answer"
    );
    assert_eq!(
        a.owed.to_vec(),
        vec![(
            "sp-d".to_string(),
            "Decided by the Concierge: neither".to_string()
        )]
    );
    assert_eq!(f.events.last().unwrap().4, "close", "default actor");
}

#[test_id(tgqm658)]
#[test]
fn a_mail_close_never_drops_a_live_work_bead_unless_the_reply_says_drop() {
    let mut f = Fake::default();
    f.bead("sp-w", BeadState::Rework);
    let mut bd = FakeBd::default();
    let a = close(
        &v(&["sp-w", "--reason", "Keep going.", "--actor", "mail"]),
        &mut f,
        &mut bd,
        &mut no_file,
    );
    assert_eq!(a.code, REFUSED, "{}", a.stderr);
    assert_eq!(f.state("sp-w"), "REWORK");
    assert!(bd.closed.is_empty() && f.events.is_empty());
    let a = close(
        &v(&["sp-w", "--reason", "DROP it.", "--actor", "mail"]),
        &mut f,
        &mut bd,
        &mut no_file,
    );
    assert_eq!(a.code, APPLIED, "{}", a.stderr);
    assert_eq!(f.state("sp-w"), "DROPPED");
}

#[test_id(t4yr1nd)]
#[test]
fn an_incident_close_never_drops_a_working_bead_while_an_operator_drop_and_an_unclaimed_close_still_work(
) {
    let mut f = Fake::default();
    f.bead("sp-held", BeadState::Working);
    let mut bd = FakeBd::default();
    let refused = close(
        &v(&[
            "sp-held",
            "--reason",
            "already-fixed-by deadbeef",
            "--actor",
            "incident",
        ]),
        &mut f,
        &mut bd,
        &mut no_file,
    );
    assert_eq!(refused.code, REFUSED, "{}", refused.stderr);
    assert_eq!(f.state("sp-held"), "WORKING");
    assert!(bd.closed.is_empty() && f.events.is_empty());

    let by_person = close(
        &v(&[
            "sp-held",
            "--reason",
            "dropping by hand",
            "--actor",
            "operator",
        ]),
        &mut f,
        &mut bd,
        &mut no_file,
    );
    assert_eq!(by_person.code, APPLIED, "{}", by_person.stderr);
    assert_eq!(f.state("sp-held"), "DROPPED");

    f.bead("sp-open", BeadState::Rework);
    let unclaimed = close(
        &v(&[
            "sp-open",
            "--reason",
            "already-fixed-by deadbeef",
            "--actor",
            "incident",
        ]),
        &mut f,
        &mut bd,
        &mut no_file,
    );
    assert_eq!(unclaimed.code, APPLIED, "{}", unclaimed.stderr);
    assert_eq!(f.state("sp-open"), "DROPPED");
}

#[test_id(t6q6amn)]
#[test]
fn close_withdraws_an_open_ask_first_and_names_a_successor() {
    let mut f = Fake::default();
    f.bead("sp-a", BeadState::Ready).holds.insert(HoldKind::Ask);
    let mut bd = FakeBd::default();
    let a = close(
        &v(&[
            "sp-a",
            "--reason",
            "answered",
            "--superseded-by",
            "sp-b",
            "--actor",
            "operator",
        ]),
        &mut f,
        &mut bd,
        &mut no_file,
    );
    assert_eq!(a.code, APPLIED, "{}", a.stderr);
    assert_eq!(f.state("sp-a"), "SUPERSEDED");
    let kinds: Vec<&str> = f.events.iter().map(|e| e.5.as_str()).collect();
    assert_eq!(
        kinds,
        vec![r#""AskWithdrawn""#, r#"{"Supersede":{"by":"sp-b"}}"#]
    );
    assert!(f.events.iter().all(|e| e.4 == "operator"));
    // A successor named in the prose earns SUPERSEDED as reconcile-closed reads it.
    f.bead("sp-c", BeadState::Rework);
    assert_eq!(
        close(
            &v(&["sp-c", "--reason", "Superseded by sp-z (landed)"]),
            &mut f,
            &mut bd,
            &mut no_file
        )
        .code,
        APPLIED
    );
    assert_eq!(f.state("sp-c"), "SUPERSEDED");
    assert_eq!(f.beads["sp-c"].reason.as_deref(), Some("sp-z"));
}

#[test_id(tudc13f)]
#[test]
fn closing_an_ask_withdraws_the_hold_on_its_work_bead_and_moves_nothing_else() {
    for state in [BeadState::Submitted, BeadState::Ready, BeadState::Certified] {
        let mut f = Fake::default();
        f.bead("sp-w", state).holds.insert(HoldKind::Ask);
        let mut bd = FakeBd::default();
        bd.asks.insert("sp-d".into(), vec!["sp-w".into()]);
        let a = close(
            &v(&["sp-d", "--reason", "decided"]),
            &mut f,
            &mut bd,
            &mut no_file,
        );
        assert_eq!(a.code, APPLIED, "{}", a.stderr);
        assert_eq!(
            f.beads["sp-w"].state, state,
            "the work bead keeps its state"
        );
        assert!(f.beads["sp-w"].holds.is_empty(), "the ask hold is lifted");
        let kinds: Vec<&str> = f.events.iter().map(|e| e.5.as_str()).collect();
        assert_eq!(kinds, vec![r#""AskWithdrawn""#]);
        assert_eq!(bd.closed.len(), 1);
    }
}

#[test_id(tt5park)]
#[test]
fn closing_an_ask_with_no_bead_row_closes_its_ask_row_withdrawn_and_a_bead_with_a_row_does_not() {
    let mut f = Fake {
        ask_rows: vec!["sp-ask".into()],
        ..Default::default()
    };
    f.bead("sp-w", BeadState::Landed);
    let mut bd = FakeBd::default();
    let a = close(
        &v(&["sp-ask", "--reason", "moot", "--actor", "claude"]),
        &mut f,
        &mut bd,
        &mut no_file,
    );
    assert_eq!(a.code, APPLIED);
    assert_eq!(
        f.ask_closes,
        vec![v(&[
            "close-ask",
            "sp-ask",
            "--exit",
            "withdrawn",
            "--quote",
            "moot",
            "--actor",
            "claude"
        ])]
    );
    assert!(bd.closed.is_empty(), "the request forks no bd");
    assert_eq!(
        a.owed.to_vec(),
        vec![("sp-ask".to_string(), "ask withdrawn: q".to_string())],
        "the decision bead follows its closed ask"
    );
    assert_eq!(
        close(
            &v(&["sp-w", "--reason", "landed at abc"]),
            &mut f,
            &mut bd,
            &mut no_file
        )
        .code,
        APPLIED
    );
    assert_eq!(f.ask_closes.len(), 1, "a bead with a row is no ask");
}

#[test_id(te78a8b)]
#[test]
fn closing_an_ask_whose_work_bead_has_no_hold_or_no_row_still_closes() {
    let mut f = Fake::default();
    f.bead("sp-w", BeadState::Submitted);
    let mut bd = FakeBd::default();
    bd.asks
        .insert("sp-d".into(), vec!["sp-w".into(), "sp-gone".into()]);
    assert_eq!(
        close(
            &v(&["sp-d", "--reason", "decided"]),
            &mut f,
            &mut bd,
            &mut no_file
        )
        .code,
        APPLIED
    );
    assert_eq!(f.state("sp-w"), "SUBMITTED");
}

#[test_id(t2fbwit)]
#[test]
fn close_of_a_terminal_or_rowless_bead_closes_the_store_alone() {
    let mut f = Fake::default();
    f.bead("sp-l", BeadState::Landed);
    let mut bd = FakeBd::default();
    assert_eq!(
        close(
            &v(&["sp-l", "--reason", "landed at abc"]),
            &mut f,
            &mut bd,
            &mut no_file
        )
        .code,
        APPLIED
    );
    assert_eq!(
        close(
            &v(&["sp-none", "--reason", "an alert"]),
            &mut f,
            &mut bd,
            &mut no_file
        )
        .code,
        APPLIED
    );
    assert!(
        f.events.is_empty(),
        "nothing to record: already terminal, or no row"
    );
    assert_eq!(
        bd.closed,
        vec![("sp-none".to_string(), "an alert".to_string())],
        "a rowless bead's store close is its only record"
    );
    let a = close(
        &v(&["sp-l", "--reason", "landed at abc"]),
        &mut f,
        &mut bd,
        &mut no_file,
    );
    assert_eq!(
        a.owed.to_vec(),
        vec![("sp-l".to_string(), "landed at abc".to_string())]
    );
}

#[test_id(ty98fir)]
#[test]
fn close_answers_success_once_the_row_is_terminal_even_when_the_store_close_would_fail() {
    let mut f = Fake::default();
    f.bead("sp-d", BeadState::Ready);
    let mut bd = FakeBd {
        close_fails: true,
        ..Default::default()
    };
    let a = close(
        &v(&[
            "sp-d",
            "--reason",
            "shipped",
            "--delivered",
            "--actor",
            "concierge",
        ]),
        &mut f,
        &mut bd,
        &mut no_file,
    );
    assert_eq!(a.code, APPLIED, "{}", a.stderr);
    assert_eq!(f.state("sp-d"), "DONE");
    assert!(bd.closed.is_empty());
    assert_eq!(
        a.owed.to_vec(),
        vec![("sp-d".to_string(), "shipped".to_string())]
    );
    let mut left = Vec::new();
    crate::callers::settle_owed_with(&a.owed, &mut |id, r| {
        left.push(id.to_string());
        crate::reconcile_content::settle_owed(&mut bd, id, r)
    });
    assert_eq!(left, vec!["sp-d"]);
}

#[test_id(t07pkm6)]
#[test]
fn close_never_closes_the_store_when_the_row_cannot_be_read_or_moved() {
    let mut f = Fake {
        down: true,
        ..Default::default()
    };
    let mut bd = FakeBd::default();
    let a = close(
        &v(&["sp-d", "--reason", "x"]),
        &mut f,
        &mut bd,
        &mut no_file,
    );
    assert_eq!(a.code, CANNOT_TELL, "{}", a.stderr);
    assert!(
        bd.closed.is_empty(),
        "fail closed: no store close without the row's end"
    );
}

#[test_id(t0vh92o)]
#[test]
fn close_reads_its_reason_from_a_file_and_refuses_without_one() {
    let mut f = Fake::default();
    f.bead("sp-r", BeadState::Ready);
    let mut bd = FakeBd::default();
    let mut file = |p: &str| -> Result<String, String> {
        if p == "-" {
            Ok("from stdin\n".into())
        } else {
            Err("nope".into())
        }
    };
    assert_eq!(
        close(
            &v(&["sp-r", "--reason-file", "-"]),
            &mut f,
            &mut bd,
            &mut file
        )
        .code,
        APPLIED
    );
    assert!(bd.closed.is_empty());
    let a = close(
        &v(&["sp-r", "--reason-file", "-"]),
        &mut f,
        &mut bd,
        &mut file,
    );
    assert_eq!(
        a.owed.to_vec(),
        vec![("sp-r".to_string(), "from stdin".to_string())]
    );
    for bad in [
        &["sp-r"][..],
        &["--reason", "x"],
        &["sp-r", "--reason", "  "],
        &["sp-r", "--reason", "x", "--bogus", "y"],
    ] {
        assert_eq!(
            close(&v(bad), &mut f, &mut bd, &mut no_file).code,
            CANNOT_TELL,
            "{bad:?}: usage"
        );
    }
    let a = close(
        &v(&["sp-r", "--reason-file", "nope"]),
        &mut f,
        &mut bd,
        &mut file,
    );
    assert_eq!(a.code, CANNOT_TELL);
    assert!(a.owed.is_empty() && bd.closed.is_empty());
}

#[test_id(tpy5e5o)]
#[test]
fn a_landing_close_leaves_the_row_to_the_delivery_and_is_refused_outside_it() {
    let mut f = Fake::default();
    let mut bd = FakeBd::default();
    for (id, st) in [
        ("sp-c", BeadState::Certified),
        ("sp-s", BeadState::Submitted),
        ("sp-l", BeadState::Landed),
    ] {
        f.bead(id, st);
        let a = close(
            &v(&[id, "--reason", "landed at abc", "--landing"]),
            &mut f,
            &mut bd,
            &mut no_file,
        );
        assert_eq!(a.code, APPLIED, "{id}: {}", a.stderr);
        assert_eq!(
            a.owed.len(),
            usize::from(id == "sp-l"),
            "{id}: bd follows the record: only the LANDED one is over"
        );
    }
    assert!(f.events.is_empty(), "the landing records LANDED itself");
    assert_eq!(
        (f.state("sp-c"), f.state("sp-s")),
        ("CERTIFIED", "SUBMITTED")
    );
    assert!(bd.closed.is_empty());
    f.bead("sp-r", BeadState::Ready);
    let a = close(
        &v(&["sp-r", "--reason", "x", "--landing"]),
        &mut f,
        &mut bd,
        &mut no_file,
    );
    assert_eq!(a.code, REFUSED, "{}", a.stderr);
    assert_eq!(f.state("sp-r"), "READY");
    assert!(a.owed.is_empty(), "refused: nothing owed");
    assert_eq!(
        close(
            &v(&[
                "sp-r",
                "--reason",
                "x",
                "--landing",
                "--superseded-by",
                "sp-z"
            ]),
            &mut f,
            &mut bd,
            &mut no_file
        )
        .code,
        CANNOT_TELL
    );
}

// ---- reopen (sp-swh8b8): the machine's return-to-rework --------------------------------

fn reopen_kinds(f: &Fake) -> Vec<String> {
    f.events.iter().map(|e| e.5.clone()).collect()
}

fn claimable_by_a_builder(f: &mut Fake, id: &str) -> bool {
    let row = &f.beads[id];
    let o = lifecycle::bead::apply(
        row,
        &BeadEvent {
            expect: row.state,
            version: row.version,
            kind: BeadEventKind::Claim {
                holder: "dwarf-2".into(),
                lease_until: 1,
                stack: Default::default(),
                stack_depth: 0,
                stack_max_depth: 4,
                persona: None,
                directed: None,
                account: None,
                launch: None,
            },
            actor: "dwarf-2".into(),
            at: None,
        },
    );
    o.applied
}

#[test_id(tv78k11)]
#[test]
fn reopen_records_the_event_each_row_state_implies_and_leaves_the_bead_claimable() {
    let cases: [(BeadState, &str, &[&str]); 6] = [
        (
            BeadState::Submitted,
            "REWORK",
            &[r#"{"Reopened":{"tip":"abc","cause":"rebase-conflict","bars_tip":false}}"#],
        ),
        (
            BeadState::Certified,
            "REWORK",
            &[r#""Deliver""#, r#"{"Returned":{"reason":"push-rejected"}}"#],
        ),
        (
            BeadState::InDelivery,
            "REWORK",
            &[r#"{"Returned":{"reason":"push-rejected"}}"#],
        ),
        (BeadState::Working, "READY", &[r#""Release""#]),
        (BeadState::Ready, "READY", &[]),
        (BeadState::Rework, "REWORK", &[]),
    ];
    for (from, to, want) in cases {
        let mut f = Fake::default();
        f.bead("sp-o", from).tip = Some("abc".into());
        let mut bd = FakeBd::default();
        let a = reopen_cmd(&v(&["sp-o", "rebase-conflict", "dwarf-1"]), &mut f, &mut bd);
        assert_eq!(
            bd.reopened,
            vec!["sp-o".to_string()],
            "{from:?}: the store follows the row"
        );
        assert_eq!(a.code, APPLIED, "{from:?}: {}", a.stderr);
        assert_eq!(f.state("sp-o"), to, "{from:?}");
        let got = reopen_kinds(&f);
        assert_eq!(got, want, "{from:?}");
        assert!(
            claimable_by_a_builder(&mut f, "sp-o"),
            "{from:?}: a reopened bead must be claimable again"
        );
    }
}

/// A tip `Submit` accepts: it refuses a short one before it looks at the bar.
const RESUBMITTED: &str = "abc0000000000000000000000000000000000000";

/// Reopens a SUBMITTED row through `reopen_cmd`, then claims it and submits the same tip again.
fn reopen_then_resubmit(args: &[&str]) -> (LifecycleRow, Option<lifecycle::Refusal>) {
    let mut f = Fake::default();
    f.bead("sp-o", BeadState::Submitted).tip = Some(RESUBMITTED.into());
    let a = reopen_cmd(&v(args), &mut f, &mut FakeBd::default());
    assert_eq!(a.code, APPLIED, "{args:?}: {}", a.stderr);
    let row = f.beads["sp-o"].clone();
    let send = |row: &LifecycleRow, kind| {
        let ev = BeadEvent {
            expect: row.state,
            version: row.version,
            kind,
            actor: "dwarf-2".into(),
            at: None,
        };
        lifecycle::bead::apply(row, &ev)
    };
    let claimed = send(
        &row,
        BeadEventKind::Claim {
            holder: "dwarf-2".into(),
            lease_until: 1,
            stack: Default::default(),
            stack_depth: 0,
            stack_max_depth: 4,
            persona: None,
            directed: None,
            account: None,
            launch: None,
        },
    );
    assert!(claimed.applied, "{args:?}: {:?}", claimed.refusal);
    let submit = BeadEventKind::Submit {
        tip: RESUBMITTED.into(),
    };
    (row, send(&claimed.row, submit).refusal)
}

#[test_id(tyhkiyg)]
#[test]
fn reopening_a_submitted_row_for_no_red_records_the_cause_and_leaves_the_tip_resubmittable() {
    for cause in ["rebase-conflict", "eject", "gate-no-verdict", "timeout"] {
        let (row, refused) = reopen_then_resubmit(&["sp-o", cause, "dwarf-1"]);
        assert_eq!(row.state, BeadState::Rework, "{cause}");
        assert_eq!(row.reason.as_deref(), Some(cause));
        assert_eq!(row.ejected_red_tip, None, "{cause}");
        assert_eq!(refused, None, "{cause}");
    }
    let (row, refused) = reopen_then_resubmit(&["sp-o"]);
    assert_eq!(
        (row.reason, row.ejected_red_tip, refused),
        (None, None, None)
    );
}

#[test_id(tmauiwm)]
#[test]
fn reopening_a_submitted_row_for_a_red_on_the_tree_bars_its_tip() {
    for cause in [
        "eject-red",
        "gate-red",
        "suites-failed",
        "syntax",
        "beads-data",
        "foreign-harness",
        "confine",
        "phantom-bead-id",
        "image-build",
        "confine-fail",
        "confine-violation",
        "cert-gate-red",
        "pr-checks-red",
        "fast-tier-red",
    ] {
        let (row, refused) = reopen_then_resubmit(&["sp-o", cause, "dwarf-1"]);
        assert_eq!(row.state, BeadState::Rework, "{cause}");
        assert_eq!(row.reason.as_deref(), Some(cause));
        assert_eq!(row.ejected_red_tip.as_deref(), Some(RESUBMITTED), "{cause}");
        assert_eq!(
            refused,
            Some(lifecycle::Refusal::EjectedRedTip {
                tip: RESUBMITTED.into()
            }),
            "{cause}"
        );
    }
}

#[test_id(tu1xnus)]
#[test]
fn reopen_refuses_a_terminal_row_and_a_missing_row_and_an_unreachable_machine() {
    for st in [
        BeadState::Landed,
        BeadState::Superseded,
        BeadState::Dropped,
        BeadState::Done,
    ] {
        let mut f = Fake::default();
        f.bead("sp-t", st);
        let mut bd = FakeBd::default();
        let a = reopen_cmd(&v(&["sp-t", "gate-red"]), &mut f, &mut bd);
        assert_eq!(a.code, REFUSED, "{st:?}");
        assert!(f.events.is_empty(), "{st:?}: a terminal row gets no event");
        assert!(bd.reopened.is_empty(), "{st:?}: nor a store reopen");
    }
    // No row: an alert or an ask, whose state is bd's — reopened in the store alone.
    let mut bd = FakeBd::default();
    assert_eq!(
        reopen_cmd(&v(&["sp-none"]), &mut Fake::default(), &mut bd).code,
        APPLIED
    );
    assert_eq!(bd.reopened, vec!["sp-none".to_string()]);
    let mut bd = FakeBd::default();
    assert_eq!(
        reopen_cmd(
            &v(&["sp-t"]),
            &mut Fake {
                down: true,
                ..Default::default()
            },
            &mut bd
        )
        .code,
        CANNOT_TELL
    );
    assert!(
        bd.reopened.is_empty(),
        "an unreadable machine reopens nothing"
    );
    let mut bd = FakeBd {
        down: true,
        ..Default::default()
    };
    let mut f = Fake::default();
    f.bead("sp-s", BeadState::Submitted).tip = Some("abc".into());
    assert_eq!(
        reopen_cmd(&v(&["sp-s"]), &mut f, &mut bd).code,
        CANNOT_TELL,
        "the store reopen failing is reported"
    );
}

#[test_id(t1bghxw)]
#[test]
fn a_row_the_machine_cannot_read_is_refused_with_the_machines_own_answer() {
    let down = || Fake {
        down: true,
        ..Default::default()
    };
    let mut no_file = |_: &str| Ok(String::new());
    let answers = [
        (
            "reopen",
            reopen_cmd(&v(&["sp-t"]), &mut down(), &mut FakeBd::default()),
        ),
        (
            "close",
            close(
                &v(&["sp-t", "--reason", "r"]),
                &mut down(),
                &mut FakeBd::default(),
                &mut no_file,
            ),
        ),
        (
            "drop-bead",
            drop_bead(
                &v(&["sp-t", "--reason", "no"]),
                &mut down(),
                &mut FakeBd::default(),
            ),
        ),
        (
            "drop-row",
            drop_row(&v(&["sp-t"]), &mut down(), &mut FakeBd::default()),
        ),
    ];
    for (verb, a) in answers {
        assert_eq!(a.code, CANNOT_TELL, "{verb}");
        assert!(
            a.stderr.contains("cannot tell: down"),
            "{verb}: {}",
            a.stderr
        );
        assert!(
            a.stderr.contains(&format!(
                "spira-lc {verb}: sp-t: cannot read the lifecycle row"
            )),
            "{verb}: {}",
            a.stderr
        );
    }
}

#[test_id(t2t9uwu)]
#[test]
fn settle_owed_reopen_of_a_row_the_machine_cannot_read_carries_the_machines_answer() {
    let e = crate::reconcile_content::settle_owed_reopen(
        &mut Fake {
            down: true,
            ..Default::default()
        },
        &mut FakeBd::default(),
        "sp-t",
    )
    .unwrap_err();
    assert!(e.contains("cannot tell: down"), "{e}");
}

#[test_id(t6wd4vw)]
#[test]
fn record_state_of_a_row_the_machine_cannot_read_carries_the_machines_answer() {
    let e = crate::reconcile_content::record_state(
        &mut Fake {
            down: true,
            ..Default::default()
        },
        "sp-t",
    )
    .unwrap_err();
    assert!(e.contains("cannot tell: down"), "{e}");
}

#[test_id(torsr4s)]
#[test]
fn a_reopen_inside_lc_serve_reads_the_row_once_and_owes_the_bd_half_to_the_settler() {
    let settler = crate::settle::install_for_test();
    let mut f = Fake::default();
    f.bead("sp-q", BeadState::Certified);
    let mut bd = FakeBd::default();
    assert_eq!(
        reopen_cmd(&v(&["sp-q", "eject", "queue"]), &mut f, &mut bd).code,
        0
    );
    assert_eq!(
        reopen_kinds(&f),
        [r#""Deliver""#, r#"{"Returned":{"reason":"batch-ejected"}}"#]
    );
    assert_eq!(f.state("sp-q"), "REWORK");
    let versions: Vec<&str> = f.events.iter().map(|e| e.3.as_str()).collect();
    assert_eq!(
        versions,
        ["0", "1"],
        "Returned follows Deliver at version + 1"
    );
    assert_eq!(f.shows, 1, "one show");
    assert!(bd.reopened.is_empty(), "no inline bd write");
    assert_eq!(settler.owed_reopens(), ["sp-q"]);
}

#[test_id(t53zzxu)]
#[test]
fn a_reopen_of_a_row_already_open_inside_lc_serve_owes_the_bd_half_and_records_no_event() {
    let settler = crate::settle::install_for_test();
    for st in [BeadState::Ready, BeadState::Rework] {
        let mut f = Fake::default();
        f.bead("sp-q", st);
        let mut bd = FakeBd::default();
        assert_eq!(
            reopen_cmd(&v(&["sp-q", "eject", "queue"]), &mut f, &mut bd).code,
            0,
            "{st:?}"
        );
        assert!(f.events.is_empty() && bd.reopened.is_empty(), "{st:?}");
        assert_eq!(settler.owed_reopens(), ["sp-q"], "{st:?}");
    }
}

#[test_id(t0nrpb0)]
#[test]
fn a_reopen_with_no_settler_writes_the_bd_half_inline() {
    let mut f = Fake::default();
    f.bead("sp-q", BeadState::Certified);
    let mut bd = FakeBd::default();
    assert_eq!(
        reopen_cmd(&v(&["sp-q", "eject", "queue"]), &mut f, &mut bd).code,
        0
    );
    assert_eq!(bd.reopened, ["sp-q"]);
}

#[test_id(tc2lbyu)]
#[test]
fn reopen_names_an_eject_as_the_batchs_and_keeps_a_hold() {
    let mut f = Fake::default();
    f.bead("sp-e", BeadState::Certified);
    f.beads
        .get_mut("sp-e")
        .unwrap()
        .holds
        .insert(HoldKind::Manual);
    assert_eq!(
        reopen_cmd(&v(&["sp-e", "eject"]), &mut f, &mut FakeBd::default()).code,
        APPLIED
    );
    assert_eq!(
        reopen_kinds(&f).last().unwrap(),
        r#"{"Returned":{"reason":"batch-ejected"}}"#
    );
    assert!(
        f.beads["sp-e"].holds.contains(&HoldKind::Manual),
        "reopening is not an unhold"
    );
}

#[test_id(t60de0n)]
#[test]
fn reopen_names_a_moved_base_as_a_batch_conflict_and_bars_no_tip() {
    let mut f = Fake::default();
    f.bead("sp-m", BeadState::Certified).tip = Some("tc".into());
    assert_eq!(
        reopen_cmd(
            &v(&["sp-m", "batch-conflict"]),
            &mut f,
            &mut FakeBd::default()
        )
        .code,
        APPLIED
    );
    assert_eq!(
        reopen_kinds(&f).last().unwrap(),
        r#"{"Returned":{"reason":"batch-conflict"}}"#
    );
    assert_eq!(f.beads["sp-m"].ejected_red_tip, None);
}

#[test_id(t4arrxf)]
#[test]
fn reopen_names_a_red_eject_so_the_tip_is_barred() {
    let mut f = Fake::default();
    f.bead("sp-r", BeadState::Certified).tip = Some("red1".into());
    assert_eq!(
        reopen_cmd(&v(&["sp-r", "eject-red"]), &mut f, &mut FakeBd::default()).code,
        APPLIED
    );
    assert_eq!(
        reopen_kinds(&f).last().unwrap(),
        r#"{"Returned":{"reason":"batch-ejected-red"}}"#
    );
    assert_eq!(f.beads["sp-r"].ejected_red_tip.as_deref(), Some("red1"));
}

#[test_id(tesbijg)]
#[test]
fn reopen_is_refused_while_a_live_round_holds_the_bead() {
    let mut f = Fake::default();
    f.bead("sp-b", BeadState::InDelivery);
    let mut d = DeliveryRow::start_queue("sp-b");
    d.state = DeliveryState::Batched;
    f.deliveries.insert("sp-b".into(), d);
    let mut bd = FakeBd::default();
    let a = reopen_cmd(&v(&["sp-b", "push-rejected", "dwarf-1"]), &mut f, &mut bd);
    assert_eq!(a.code, REFUSED, "{}", a.stderr);
    assert_eq!(f.state("sp-b"), "IN_DELIVERY");
    assert!(f.events.is_empty() && bd.reopened.is_empty());
    assert_eq!(
        reopen_cmd(&v(&["sp-b", "eject", "queue"]), &mut f, &mut bd).code,
        APPLIED,
        "the round's own eject still returns it"
    );
    assert_eq!(f.state("sp-b"), "REWORK");
}

// ---- external provenance ------------------------------------------------------------------

fn external_world() -> (Fake, FakeBd) {
    let mut f = Fake::default();
    f.bead("sp-x", BeadState::Ready);
    let mut b = FakeBd::default();
    b.external.insert("sp-x".into());
    (f, b)
}

#[test_id(t7hqr01)]
#[test]
fn closing_an_external_bead_with_no_named_outcome_is_refused() {
    let (mut f, mut bd) = external_world();
    let a = close(
        &v(&["sp-x", "--reason", "closed as residue"]),
        &mut f,
        &mut bd,
        &mut no_file,
    );
    assert_eq!(a.code, REFUSED, "{}", a.stderr);
    assert!(a.stderr.contains("named outcome"), "{}", a.stderr);
    assert_eq!(f.state("sp-x"), "READY");
    assert!(
        bd.closed.is_empty() && f.events.is_empty(),
        "nothing written"
    );
}

#[test_id(tq5yehw)]
#[test]
fn an_external_bead_closes_on_a_named_outcome_or_a_successor() {
    let (mut f, mut bd) = external_world();
    let a = close(
        &v(&["sp-x", "--reason", "duplicate-of sp-7"]),
        &mut f,
        &mut bd,
        &mut no_file,
    );
    assert_eq!(a.code, APPLIED, "{}", a.stderr);
    assert_eq!(f.state("sp-x"), "DROPPED");
    let (mut f, mut bd) = external_world();
    let a = close(
        &v(&[
            "sp-x",
            "--reason",
            "fixed elsewhere",
            "--superseded-by",
            "sp-8",
        ]),
        &mut f,
        &mut bd,
        &mut no_file,
    );
    assert_eq!(a.code, APPLIED, "{}", a.stderr);
    assert_eq!(f.state("sp-x"), "SUPERSEDED");
}

#[test_id(tvgk6wv)]
#[test]
fn a_bead_with_no_external_origin_still_closes_bare() {
    let mut f = Fake::default();
    f.bead("sp-n", BeadState::Ready);
    let mut bd = FakeBd::default();
    assert_eq!(
        close(
            &v(&["sp-n", "--reason", "decided"]),
            &mut f,
            &mut bd,
            &mut no_file
        )
        .code,
        APPLIED
    );
}

#[test_id(ttxogox)]
#[test]
fn an_unreadable_origin_refuses_the_close() {
    let (mut f, mut bd) = external_world();
    bd.down = true;
    assert_eq!(
        close(
            &v(&["sp-x", "--reason", "duplicate-of sp-7"]),
            &mut f,
            &mut bd,
            &mut no_file
        )
        .code,
        CANNOT_TELL
    );
}

#[test_id(tvzp5zf)]
#[test]
fn the_drop_verb_refuses_a_bare_drop_of_an_external_bead() {
    let (mut f, mut bd) = external_world();
    assert_eq!(
        drop_cmd(&v(&["sp-x", "operator decided", "slay"]), &mut f, &mut bd).code,
        REFUSED
    );
    assert_eq!(f.state("sp-x"), "READY");
    assert_eq!(
        drop_cmd(&v(&["sp-x", "won't-fix by ryan", "slay"]), &mut f, &mut bd).code,
        APPLIED
    );
    assert_eq!(f.state("sp-x"), "DROPPED");
}

#[test_id(txrplcf)]
#[test]
fn reconcile_closed_leaves_an_external_residue_ready() {
    let (mut f, mut bd) = external_world();
    bd.reasons.insert("sp-x".into(), "Answered: yes".into());
    let a = reconcile_closed(&v(&["--apply"]), &mut f, &mut bd);
    assert_eq!(a.code, REFUSED, "{}", a.stdout);
    assert_eq!(f.state("sp-x"), "READY");
}

// ---- phase and disposition: the WORKING row's own record of its run ---------------------

fn claim_for(f: &mut Fake, id: &str, holder: &str) {
    f.bead(id, BeadState::Ready);
    let ev = serde_json::to_string(&BeadEventKind::Claim {
        holder: holder.into(),
        lease_until: 600,
        stack: Default::default(),
        stack_depth: 0,
        stack_max_depth: 4,
        persona: None,
        directed: None,
        account: None,
        launch: None,
    })
    .unwrap();
    let (rc, out) = f.call(&v(&[
        "event",
        "bead",
        id,
        "--expect",
        "READY",
        "--version",
        "0",
        "--actor",
        holder,
        "--kind",
        &ev,
    ]));
    assert_eq!(rc, 0, "{out}");
}

#[test_id(tb1id4k)]
#[test]
fn phase_walks_the_holder_forward_and_show_reads_back_exactly_what_was_recorded() {
    let mut f = Fake::default();
    claim_for(&mut f, "sp-p", "dwarf-1");
    for name in ["building", "session", "teardown"] {
        let a = go(&mut f, "phase", &["sp-p", "dwarf-1", name]);
        assert_eq!(a.code, APPLIED, "{name}: {}", a.stderr);
        let shown: Value = serde_json::from_str(&f.call(&v(&["show", "sp-p"])).1).unwrap();
        assert_eq!(bead_field(&shown, "dwarf_phase"), name);
    }
}

#[test_id(tc7twyd)]
#[test]
fn a_phase_for_a_bead_the_queue_already_dropped_sends_no_event() {
    let mut f = Fake::default();
    claim_for(&mut f, "sp-t", "dwarf-1");
    let sent = f.events.len();
    f.beads.get_mut("sp-t").unwrap().state = BeadState::Dropped;
    let a = go(&mut f, "phase", &["sp-t", "dwarf-1", "building"]);
    assert_eq!(a.code, REFUSED);
    assert!(a.stderr.contains("already closed"), "{}", a.stderr);
    assert_eq!(
        f.events.len(),
        sent,
        "a refused event is a row the incident detector counts"
    );
}

#[test_id(tihye7h)]
#[test]
fn disposition_is_recorded_on_the_working_row_and_refused_elsewhere() {
    let mut f = Fake::default();
    claim_for(&mut f, "sp-d", "dwarf-1");
    let a = go(
        &mut f,
        "disposition",
        &["sp-d", "lapsed", "300\tlast words", "watchdog"],
    );
    assert_eq!(a.code, APPLIED, "{}", a.stderr);
    assert_eq!(f.beads["sp-d"].disposition, Some(DispositionStatus::Lapsed));
    assert_eq!(
        f.beads["sp-d"].disposition_note.as_deref(),
        Some("300\tlast words")
    );
    assert_eq!(
        go(&mut f, "disposition", &["sp-d", "slain", "operator"]).code,
        APPLIED
    );
    assert_eq!(
        go(&mut f, "disposition", &["sp-d", "thrash", "x"]).code,
        REFUSED,
        "a weaker word never overwrites"
    );
    assert_eq!(f.beads["sp-d"].disposition, Some(DispositionStatus::Slain));
    f.bead("sp-r", BeadState::Ready);
    assert_eq!(
        go(&mut f, "disposition", &["sp-r", "slain", "x"]).code,
        REFUSED
    );
}

#[test_id(t5htrxp)]
#[test]
fn close_delivered_ends_hand_delivered_work_done_with_its_reason_and_refuses_an_empty_one() {
    let mut f = Fake::default();
    f.bead("sp-h", BeadState::Ready);
    let mut bd = FakeBd::default();
    assert_eq!(
        close(
            &v(&["sp-h", "--delivered", "--reason", "  "]),
            &mut f,
            &mut bd,
            &mut no_file
        )
        .code,
        CANNOT_TELL,
        "an empty reason is refused"
    );
    assert!(bd.closed.is_empty() && f.events.is_empty());
    let a = close(
        &v(&["sp-h", "--delivered", "--reason", "live: dolt 2.4.2"]),
        &mut f,
        &mut bd,
        &mut no_file,
    );
    assert_eq!(a.code, APPLIED, "{}", a.stderr);
    assert_eq!(f.state("sp-h"), "DONE");
    assert_eq!(f.beads["sp-h"].reason.as_deref(), Some("live: dolt 2.4.2"));
    assert_eq!(
        a.owed.to_vec(),
        vec![("sp-h".to_string(), "live: dolt 2.4.2".to_string())]
    );
    f.bead("sp-p", BeadState::Ready);
    assert_eq!(
        close(
            &v(&["sp-p", "--reason", "abandoned"]),
            &mut f,
            &mut bd,
            &mut no_file
        )
        .code,
        APPLIED
    );
    assert_eq!(
        f.state("sp-p"),
        "DROPPED",
        "close without --delivered keeps its meaning"
    );
    assert_eq!(
        close(
            &v(&["sp-p", "--delivered", "--landing", "--reason", "x"]),
            &mut f,
            &mut bd,
            &mut no_file
        )
        .code,
        CANNOT_TELL
    );
}

#[test_id(tqdi39p)]
#[test]
fn close_delivered_corrects_a_dropped_bead_to_done() {
    let mut f = Fake::default();
    f.bead("sp-x", BeadState::Dropped);
    let mut bd = FakeBd::default();
    let a = close(
        &v(&["sp-x", "--delivered", "--reason", "spira-env live"]),
        &mut f,
        &mut bd,
        &mut no_file,
    );
    assert_eq!(a.code, APPLIED, "{}", a.stderr);
    assert_eq!(f.state("sp-x"), "DONE");
    assert_eq!(f.beads["sp-x"].reason.as_deref(), Some("spira-env live"));
}

// ---- drop-bead -------------------------------------------------------------------------

#[test_id(tsiqihc)]
#[test]
fn drop_bead_ends_a_live_work_bead_as_dropped_with_the_reason_from_any_live_state() {
    for st in [
        BeadState::Submitted,
        BeadState::InDelivery,
        BeadState::Rework,
    ] {
        let mut f = Fake::default();
        f.bead("sp-x", st);
        let mut bd = FakeBd::default();
        let a = drop_bead(
            &v(&[
                "sp-x",
                "--reason",
                "failed five gates",
                "--actor",
                "concierge",
            ]),
            &mut f,
            &mut bd,
        );
        assert_eq!(a.code, APPLIED, "{st:?}: {}", a.stderr);
        assert_eq!(f.state("sp-x"), "DROPPED", "{st:?}");
        assert_eq!(
            a.owed.to_vec(),
            vec![("sp-x".to_string(), "failed five gates".to_string())]
        );
        assert_eq!(f.events.last().unwrap().4, "concierge");
    }
}

#[test_id(tzuxw86)]
#[test]
fn drop_bead_drops_an_external_bead_on_each_named_outcome_storing_the_reason_as_given() {
    for reason in [
        "duplicate-of sp-7",
        "already-fixed-by abc1234",
        "moot: the importer was removed",
        "won't-fix by Ryan (ruling 2026-11-28)",
    ] {
        let (mut f, mut bd) = external_world();
        let a = drop_bead(
            &v(&["sp-x", "--reason", reason, "--actor", "concierge"]),
            &mut f,
            &mut bd,
        );
        assert_eq!(a.code, APPLIED, "{reason}: {}", a.stderr);
        assert_eq!(f.state("sp-x"), "DROPPED", "{reason}");
        assert_eq!(
            a.owed.to_vec(),
            vec![("sp-x".to_string(), reason.to_string())]
        );
    }
}

#[test_id(t8mk9ct)]
#[test]
fn drop_bead_still_refuses_an_external_bead_whose_reason_names_no_outcome() {
    let (mut f, mut bd) = external_world();
    let a = drop_bead(
        &v(&["sp-x", "--reason", "no longer wanted"]),
        &mut f,
        &mut bd,
    );
    assert_eq!(a.code, REFUSED, "{}", a.stderr);
    assert!(a.stderr.contains("named outcome"), "{}", a.stderr);
    assert_eq!(f.state("sp-x"), "READY");
    assert!(
        bd.closed.is_empty() && f.events.is_empty(),
        "nothing written"
    );
}

#[test_id(tihjlk4)]
#[test]
fn a_dropped_bead_leaves_its_batches_first_and_is_never_claimable_again() {
    let mut f = Fake::default();
    f.bead("sp-b", BeadState::InDelivery);
    f.batches
        .insert("sp-b".into(), vec![("batch-1".into(), "OPEN".into())]);
    let mut bd = FakeBd::default();
    assert_eq!(
        drop_bead(&v(&["sp-b", "--reason", "no"]), &mut f, &mut bd).code,
        APPLIED
    );
    assert_eq!(f.ejects.len(), 1);
    assert!(f.batches["sp-b"].is_empty(), "no batch still names it");
    assert_eq!(f.state("sp-b"), "DROPPED");
    let again = drop_bead(&v(&["sp-b", "--reason", "no"]), &mut f, &mut bd);
    assert_eq!(
        again.code, REFUSED,
        "terminal: nothing further can batch or call it"
    );
}

#[test_id(tnlyns7)]
#[test]
fn a_bead_in_a_batch_that_cannot_release_it_is_not_dropped() {
    let mut f = Fake::default();
    f.bead("sp-a", BeadState::InDelivery);
    f.batches.insert(
        "sp-a".into(),
        vec![("batch-2".into(), "ATTRIBUTING".into())],
    );
    let mut bd = FakeBd::default();
    let a = drop_bead(&v(&["sp-a", "--reason", "no"]), &mut f, &mut bd);
    assert_eq!(a.code, REFUSED, "{}", a.stderr);
    assert!(a.stderr.contains("batch-2"), "{}", a.stderr);
    assert_eq!(f.state("sp-a"), "IN_DELIVERY");
    assert!(bd.closed.is_empty());
}

#[test_id(t1djvf3)]
#[test]
fn a_bead_in_a_round_whose_pass_is_running_is_not_dropped_and_the_refusal_names_its_exit() {
    let mut f = Fake::default();
    f.bead("sp-a", BeadState::InDelivery);
    f.batches
        .insert("sp-a".into(), vec![("batch-3".into(), "CI_RUNNING".into())]);
    let mut bd = FakeBd::default();
    let a = drop_bead(&v(&["sp-a", "--reason", "no"]), &mut f, &mut bd);
    assert_eq!(a.code, REFUSED, "{}", a.stderr);
    assert!(
        a.stderr.contains("batch-3")
            && a.stderr.contains("round abandon")
            && a.stderr.contains("nothing dropped"),
        "{}",
        a.stderr
    );
    assert_eq!(f.state("sp-a"), "IN_DELIVERY");
    assert!(bd.closed.is_empty());
    assert!(f.batches["sp-a"].len() == 1, "still a member");
}

#[test_id(tegbg6v)]
#[test]
fn drop_bead_with_an_open_dependent_refuses_naming_it() {
    let mut f = Fake::default();
    f.bead("sp-p", BeadState::Submitted);
    let mut bd = FakeBd::default();
    bd.dependents.insert("sp-p".into(), vec!["sp-kid".into()]);
    let a = drop_bead(&v(&["sp-p", "--reason", "no"]), &mut f, &mut bd);
    assert_eq!(a.code, REFUSED);
    assert!(a.stderr.contains("sp-kid"), "{}", a.stderr);
    assert_eq!(f.state("sp-p"), "SUBMITTED");
    assert!(f.events.is_empty() && bd.closed.is_empty());
    bd.closed.push(("sp-kid".into(), "done".into()));
    assert_eq!(
        drop_bead(&v(&["sp-p", "--reason", "no"]), &mut f, &mut bd).code,
        APPLIED,
        "a closed dependent is no obstacle"
    );
}

#[test_id(t9bovsl)]
#[test]
fn drop_bead_needs_a_reason_and_a_work_bead() {
    let mut f = Fake::default();
    let mut bd = FakeBd::default();
    assert_eq!(drop_bead(&v(&["sp-q"]), &mut f, &mut bd).code, 2);
    assert_eq!(
        drop_bead(&v(&["sp-none", "--reason", "x"]), &mut f, &mut bd).code,
        REFUSED
    );
}

#[test_id(tjssv4p)]
#[test]
fn free_text_in_the_actor_slot_is_refused_not_sent() {
    let mut f = Fake::default();
    f.bead("sp-q", BeadState::Working);
    assert_eq!(
        go(&mut f, "hold", &["sp-q", "ask", "which way?", "dwarf"]).code,
        APPLIED
    );
    let text = "Cause found: the Concierge's worktree; DROP TABLE x; --";
    let a = go(&mut f, "reply", &["sp-q", "seq:1", text]);
    assert_eq!(a.code, REFUSED);
    assert!(a.stderr.contains("actor"), "{}", a.stderr);
    assert_eq!(
        go(&mut f, "holds", &["sp-q"]).stdout,
        "ask",
        "nothing was sent"
    );
}

// ---- drop-row --------------------------------------------------------------------------

#[test_id(tr5e7ba)]
#[test]
fn drop_row_removes_a_no_row_kinds_row_and_closes_nothing() {
    let mut f = Fake::default();
    f.bead("sp-ask", BeadState::Ready);
    let mut bd = FakeBd::default();
    bd.rows.insert("sp-ask".into(), ("decision".into(), None));
    let a = drop_row(&v(&["sp-ask"]), &mut f, &mut bd);
    assert_eq!(a.code, APPLIED, "{}", a.stderr);
    assert_eq!(f.deleted, vec!["sp-ask".to_string()]);
    assert!(bd.closed.is_empty(), "the content bead stays open");
}

#[test_id(t4grb6m)]
#[test]
fn drop_row_refuses_a_work_bead() {
    let mut f = Fake::default();
    f.bead("sp-w", BeadState::Ready);
    let mut bd = FakeBd::default();
    bd.rows.insert("sp-w".into(), ("task".into(), None));
    let a = drop_row(&v(&["sp-w"]), &mut f, &mut bd);
    assert_eq!(a.code, REFUSED, "{}", a.stderr);
    assert!(f.deleted.is_empty());
}

struct Recording<'a> {
    inner: &'a mut Fake,
    sent: Vec<Vec<String>>,
}

impl Machine for Recording<'_> {
    fn call(&mut self, args: &[String]) -> (i32, String) {
        self.sent.push(args.to_vec());
        self.inner.call(args)
    }
}

#[test_id(tt4ubfv)]
#[test]
fn the_admin_verbs_that_read_the_table_ask_for_pages_or_the_one_state_they_act_on() {
    let mut f = Fake::default();
    f.bead("sp-1", BeadState::Ready);
    let mut b = FakeBd::default();
    let first = |sent: &[Vec<String>]| sent[0].clone();

    let mut r = Recording {
        inner: &mut f,
        sent: Vec::new(),
    };
    reconcile_closed(&[], &mut r, &mut b);
    assert_eq!(
        first(&r.sent),
        ["list", "--state", "READY", "--limit", "1000"]
    );

    let mut r = Recording {
        inner: &mut f,
        sent: Vec::new(),
    };
    drop_orphans(&[], &mut r, &mut b);
    assert_eq!(
        first(&r.sent),
        ["list", "--state", "READY", "--limit", "1000"]
    );
}

// ---- takeover --------------------------------------------------------------------------

fn claim_as(f: &mut Fake, id: &str, directed: bool) -> i32 {
    let (state, version) = (f.beads[id].state.as_str(), f.beads[id].version.to_string());
    let directed = if directed {
        json!({"by": "op", "reason": "r", "previous_holder": null})
    } else {
        Value::Null
    };
    let kind =
        json!({"Claim": {"holder": "h", "lease_until": 9, "directed": directed}}).to_string();
    f.call(&v(&[
        "event",
        "bead",
        id,
        "--expect",
        state,
        "--version",
        &version,
        "--actor",
        "h",
        "--kind",
        &kind,
    ]))
    .0
}

#[test_id(tmw8c4r)]
#[test]
fn a_takeover_holds_off_pool_claims_through_the_stop_until_the_directed_claim_applies() {
    for (from, stop) in [
        (BeadState::Working, "holder-dead"),
        (BeadState::Working, "release"),
        (BeadState::Ready, "express"),
        (BeadState::Rework, "express"),
    ] {
        let mut f = Fake::default();
        let r = f.bead("sp-t", from);
        r.holder = (from == BeadState::Working).then(|| "dwarf-old".to_string());
        assert_eq!(
            go(&mut f, "takeover", &["sp-t", "concierge", "direct@1.2"]).code,
            APPLIED,
            "{from:?}"
        );
        assert_eq!(
            go(&mut f, stop, &["sp-t", "slay"]).code,
            APPLIED,
            "{from:?} {stop}"
        );
        assert_eq!(
            claim_as(&mut f, "sp-t", false),
            REFUSED,
            "{from:?} {stop}: a pool claim must not fit between the stop and the directed claim"
        );
        assert_eq!(claim_as(&mut f, "sp-t", true), APPLIED, "{from:?} {stop}");
        assert!(f.beads["sp-t"].takeover.is_none());
    }
}

#[test_id(tg5n2pu)]
#[test]
fn only_the_owner_ends_a_takeover_and_ending_it_reopens_the_bead_to_pool_claims() {
    let mut f = Fake::default();
    f.bead("sp-t", BeadState::Ready);
    assert_eq!(
        go(&mut f, "takeover", &["sp-t", "concierge", "direct@1.2"]).code,
        APPLIED
    );
    assert_ne!(
        go(&mut f, "takeover-end", &["sp-t", "direct@9.9"]).code,
        APPLIED
    );
    assert_eq!(claim_as(&mut f, "sp-t", false), REFUSED);
    assert_eq!(
        go(&mut f, "takeover-end", &["sp-t", "direct@1.2"]).code,
        APPLIED
    );
    assert_eq!(claim_as(&mut f, "sp-t", false), APPLIED);
}

#[test_id(t7hj9lt)]
#[test]
fn certify_by_queue_submit_walks_an_unclaimed_rework_bead_but_never_back_to_its_ejected_tip() {
    let mut f = Fake::default();
    let tip = "a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2";
    f.bead("sp-rw", BeadState::Rework);
    let a = go(&mut f, "certify", &["sp-rw", tip, "pass", "queue-submit"]);
    assert_eq!(a.code, APPLIED, "{}", a.stderr);
    assert_eq!(f.state("sp-rw"), "CERTIFIED");

    f.bead("sp-ej", BeadState::Rework);
    f.beads.get_mut("sp-ej").unwrap().ejected_red_tip = Some(tip.into());
    let a = go(&mut f, "certify", &["sp-ej", tip, "pass", "queue-submit"]);
    assert_eq!(a.code, REFUSED, "{}", a.stderr);
    assert_eq!(f.state("sp-ej"), "REWORK");
}

#[test_id(trp3rnp)]
#[test]
fn a_certified_tip_held_for_a_match_is_reopened_without_entering_delivery() {
    let mut f = Fake::default();
    let row = f.bead("sp-o", BeadState::Certified);
    row.tip = Some(RESUBMITTED.into());
    row.holds.insert(HoldKind::IssueMatch);
    let a = reopen_cmd(
        &v(&["sp-o", "rework", "dwarf-1"]),
        &mut f,
        &mut FakeBd::default(),
    );
    assert_eq!(a.code, APPLIED, "{}", a.stderr);
    assert_eq!(f.beads["sp-o"].state, BeadState::Rework);
}
