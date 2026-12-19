//! `unpoison` against an in-memory world (DESIGN.md §8.4). No store, no clock, no sleep.

use super::*;
use std::collections::{BTreeMap, BTreeSet};

const T0: i64 = 1_790_596_800; // 2026-09-28T12:00:00Z

#[derive(Default)]
struct Fake {
    beads: BTreeMap<String, BeadRecord>,
    events: Vec<EventRow>,
    lc: BTreeMap<String, LcRow>,
    asked: BTreeSet<String>,
    asks: Vec<AskRow>,
    closed: Vec<(String, String)>,
    notes: Vec<(String, String)>,
    removed_labels: Vec<(String, String)>,
    now: i64,
    /// Every mutating call, in order: "event:<type>", "unhold", "note", "close", "rm-asked", "label".
    trail: Vec<String>,
    fail_events_read: bool,
    fail_lc_read: bool,
    fail_event_write: bool,
    refuse_unhold_times: u32,
}

impl Fake {
    fn new() -> Self {
        Fake {
            now: T0,
            ..Default::default()
        }
    }
    fn bead(mut self, id: &str, status: &str, assignee: Option<&str>, labels: &[&str]) -> Self {
        self.beads.insert(
            id.into(),
            BeadRecord {
                id: id.into(),
                status: status.into(),
                assignee: assignee.map(str::to_string),
                labels: labels.iter().map(|s| s.to_string()).collect(),
            },
        );
        self
    }
    fn claims(mut self, id: &str, n: usize) -> Self {
        for i in 0..n {
            self.events.push(EventRow::new(
                id,
                "claimed",
                "",
                &format!("2026-09-28T09:{i:02}:00Z"),
            ));
        }
        self
    }
    fn lc(mut self, id: &str, state: BeadState, holds: &[HoldKind], holder: Option<&str>) -> Self {
        self.lc.insert(
            id.into(),
            LcRow {
                state,
                version: 7,
                holds: holds.iter().copied().collect(),
                holder: holder.map(str::to_string),
            },
        );
        self
    }
    fn ask(mut self, id: &str, title: &str) -> Self {
        self.asks.push(AskRow {
            id: id.into(),
            title: title.into(),
        });
        self
    }
    fn writes(&self) -> usize {
        self.trail.len()
    }
}

impl World for Fake {
    fn bead(&mut self, id: &str) -> Result<Option<BeadRecord>, String> {
        Ok(self.beads.get(id).cloned())
    }
    fn events(&mut self, id: &str) -> Result<Vec<EventRow>, String> {
        if self.fail_events_read {
            return Err("bd sql: exit 1: connection refused".into());
        }
        Ok(self
            .events
            .iter()
            .filter(|e| e.issue_id == id)
            .cloned()
            .collect())
    }
    fn lc_row(&mut self, id: &str) -> Result<Option<LcRow>, String> {
        if self.fail_lc_read {
            return Err("exit 2: cannot tell".into());
        }
        Ok(self.lc.get(id).cloned())
    }
    fn lc_unhold_poison(&mut self, id: &str, row: &LcRow, _actor: &str) -> LcApply {
        if self.refuse_unhold_times > 0 {
            self.refuse_unhold_times -= 1;
            if let Some(r) = self.lc.get_mut(id) {
                r.version += 1; // someone else wrote: the caller's version is stale
            }
            return LcApply::Refused("refused: lost the race to another writer".into());
        }
        let cur = self.lc.get_mut(id).expect("unhold on a missing row");
        assert_eq!(
            cur.version, row.version,
            "unhold must use the version it just read"
        );
        cur.holds.remove(&HoldKind::Poison);
        cur.version += 1;
        self.trail.push("unhold".into());
        LcApply::Applied
    }
    fn write_event(
        &mut self,
        id: &str,
        kind: spira_config::fact_kind::FactKind,
        value: &str,
    ) -> Result<(), String> {
        let event_type = kind.as_str();
        if self.fail_event_write {
            return Err("bd sql: exit 1: read-only".into());
        }
        self.events
            .push(EventRow::new(id, event_type, value, &fmt_utc(self.now)));
        self.trail.push(format!("event:{event_type}"));
        Ok(())
    }
    fn clear_ask_history(&mut self, id: &str) -> Result<(), String> {
        self.asked.remove(id);
        self.trail.push("rm-asked".into());
        Ok(())
    }
    fn ask_history_exists(&mut self, id: &str) -> bool {
        self.asked.contains(id)
    }
    fn remove_label(&mut self, id: &str, label: &str) -> Result<(), String> {
        if let Some(b) = self.beads.get_mut(id) {
            b.labels.retain(|l| l != label);
        }
        self.removed_labels.push((id.into(), label.into()));
        self.trail.push("label".into());
        Ok(())
    }
    fn note(&mut self, id: &str, text: &str) -> Result<(), String> {
        self.notes.push((id.into(), text.into()));
        self.trail.push("note".into());
        Ok(())
    }
    fn open_asks(&mut self) -> Result<Vec<AskRow>, String> {
        Ok(self.asks.clone())
    }
    fn close(&mut self, id: &str, reason: &str) -> Result<(), String> {
        self.closed.push((id.into(), reason.into()));
        self.asks.retain(|a| a.id != id);
        self.trail.push("close".into());
        Ok(())
    }
    fn mark_poison_lifted(&mut self, _id: &str, _attempts: u32) -> Result<(), String> {
        unreachable!("unpoison never marks a lift — its own floor is poison.cleared")
    }
}

fn opts(beads: &[&str]) -> Opts {
    Opts {
        beads: beads.iter().map(|s| s.to_string()).collect(),
        cause: "every charged session ended waiting for a background batch — yield-headless".into(),
        dry_run: false,
        credit: None,
        actor: "unpoison".into(),
        poison_at: 3,
    }
}

const ASK: &str = "Spira bead sp-a — 3 in_progress transition(s) without landing (3 attempts) — change the approach or drop it?";

fn poisoned_a() -> Fake {
    let mut f = Fake::new()
        .bead("sp-a", "open", None, &["spira", "plan", "spira-poison"])
        .claims("sp-a", 3)
        .lc("sp-a", BeadState::Ready, &[HoldKind::Poison], None)
        .ask("sp-ask1", ASK);
    f.asked.insert("sp-a".into());
    f
}

// ---------------------------------------------------------------------------------------

// covers: UC-dwarf-execution-21
#[test_id(teo5bpl)]
#[test]
fn clear_then_verify_ok_with_zero_events() {
    // sp-r66qd: right after the floor there are NO events to count. The count must be 0,
    // not "<nil>", and the clear must verify.
    let mut f = poisoned_a();
    let (code, out) = run(&opts(&["sp-a"]), &mut f);
    assert_eq!(code, EXIT_OK, "{out}");
    assert!(
        out.contains("OK   sp-a: cleared — attempts 3 -> 0, check4 decides \"none\""),
        "{out}"
    );
    assert!(!f.lc["sp-a"].poisoned());
    assert_eq!(
        f.lc["sp-a"].state,
        BeadState::Ready,
        "releasing a hold moves no state"
    );
    assert!(!f.asked.contains("sp-a"));
    assert!(!f.beads["sp-a"].labels.contains(&"spira-poison".to_string()));
    assert_eq!(f.notes.len(), 1);
    assert!(f.notes[0].1.contains("attempts were 3"), "{:?}", f.notes);
    assert!(f.notes[0].1.contains("yield-headless"));
    // The only events after the floor: none.
    let l = events::fold("sp-a", &f.events);
    assert_eq!(l.attempts, 0);
}

#[test_id(t0huusa)]
#[test]
fn clear_a_bead_that_never_had_events() {
    // Poisoned by hand with no events at all: still 0, still OK.
    let mut f = Fake::new().bead("sp-z", "open", None, &[]).lc(
        "sp-z",
        BeadState::Ready,
        &[HoldKind::Poison],
        None,
    );
    let (code, out) = run(&opts(&["sp-z"]), &mut f);
    assert_eq!(code, EXIT_OK, "{out}");
    assert!(out.contains("attempts 0 -> 0"), "{out}");
}

#[test_id(t5k542m)]
#[test]
fn floor_is_written_before_the_hold_is_released() {
    let mut f = poisoned_a();
    run(&opts(&["sp-a"]), &mut f);
    let floor = f
        .trail
        .iter()
        .position(|t| t == "event:poison.cleared")
        .unwrap();
    let unhold = f.trail.iter().position(|t| t == "unhold").unwrap();
    assert!(floor < unhold, "{:?}", f.trail);
    assert_eq!(
        f.trail.first().map(String::as_str),
        Some("event:poison.cleared")
    );
}

/// sp-mve9i: on, the claim is the lifecycle row — bd's in_progress and assignee are not a
/// holder (no on-mode claim writes them), and a READY row is nobody's.
#[test_id(tj4ksi5)]
#[test]
fn on_bd_in_progress_is_not_a_holder() {
    let mut f = Fake::new()
        .bead("pz3", "in_progress", Some("dwarf-test"), &["spira-poison"])
        .claims("pz3", 3)
        .lc("pz3", BeadState::Ready, &[HoldKind::Poison], None);
    let (code, out) = run(&opts(&["pz3"]), &mut f);
    assert_eq!(code, EXIT_OK, "{out}");
    assert!(out.contains("OK   pz3"), "{out}");
    assert!(!f.lc["pz3"].poisoned());
}

/// The refusal names the holder and the exit.
// covers: UC-dwarf-execution-21
#[test_id(twffmqr)]
#[test]
fn refuse_when_held_names_the_exit() {
    let mut f = Fake::new()
        .bead("pz3", "open", None, &["spira-poison"])
        .claims("pz3", 3)
        .lc(
            "pz3",
            BeadState::Working,
            &[HoldKind::Poison],
            Some("dwarf-test"),
        );
    let (code, out) = run(&opts(&["pz3"]), &mut f);
    assert_eq!(code, EXIT_FAILED);
    assert!(
        out.contains("FAIL pz3: held by dwarf-test (lifecycle WORKING)"),
        "{out}"
    );
    assert!(out.contains("let that dwarf finish"), "{out}");
    assert!(
        out.contains("slay.sh --bead pz3"),
        "the refusal names the exit: {out}"
    );
    assert_eq!(f.writes(), 0, "{:?}", f.trail);
    assert!(f.lc["pz3"].poisoned());
}

#[test_id(teb0636)]
#[test]
fn refuse_when_lifecycle_holder() {
    let mut f = Fake::new()
        .bead("sp-w", "open", None, &[])
        .claims("sp-w", 3)
        .lc(
            "sp-w",
            BeadState::Working,
            &[HoldKind::Poison],
            Some("dwarf-kimahri"),
        );
    let (code, out) = run(&opts(&["sp-w"]), &mut f);
    assert_eq!(code, EXIT_FAILED);
    assert!(
        out.contains("held by dwarf-kimahri (lifecycle WORKING)"),
        "{out}"
    );
    assert_eq!(f.writes(), 0);
}

// covers: UC-dwarf-execution-21
#[test_id(t7hatcm)]
#[test]
fn skip_when_not_poisoned_and_below_threshold() {
    let mut f = Fake::new()
        .bead("pz4", "open", None, &["spira"])
        .claims("pz4", 2);
    let (code, out) = run(&opts(&["pz4"]), &mut f);
    assert_eq!(code, EXIT_OK);
    assert!(
        out.contains("SKIP pz4: not poisoned and attempts 2 < 3 — nothing to clear"),
        "{out}"
    );
    assert_eq!(f.writes(), 0);
}

#[test_id(td7myid)]
#[test]
fn at_threshold_without_hold_is_cleared() {
    // No lifecycle row, but attempts at the threshold: the next pass would poison — clear it.
    let mut f = Fake::new()
        .bead("sp-t", "open", None, &[])
        .claims("sp-t", 4);
    let (code, out) = run(&opts(&["sp-t"]), &mut f);
    assert_eq!(code, EXIT_OK, "{out}");
    assert!(out.contains("attempts 4 -> 0"), "{out}");
    assert!(!f.trail.contains(&"unhold".to_string()));
}

#[test_id(t638070)]
#[test]
fn cannot_tell_writes_nothing() {
    let mut f = poisoned_a();
    f.fail_events_read = true;
    let (code, out) = run(&opts(&["sp-a"]), &mut f);
    assert_eq!(code, EXIT_FAILED);
    assert!(out.contains("FAIL sp-a: cannot tell (events:"), "{out}");
    assert_eq!(f.writes(), 0);

    let mut f = poisoned_a();
    f.fail_lc_read = true;
    let (code, out) = run(&opts(&["sp-a"]), &mut f);
    assert_eq!(code, EXIT_FAILED);
    assert!(
        out.contains("FAIL sp-a: cannot tell (spira-lc show:"),
        "{out}"
    );
    assert_eq!(f.writes(), 0);

    let mut f = Fake::new();
    let (code, out) = run(&opts(&["sp-nope"]), &mut f);
    assert_eq!(code, EXIT_FAILED);
    assert!(out.contains("FAIL sp-nope: no such bead"), "{out}");
}

#[test_id(tfudc9r)]
#[test]
fn floor_write_failure_stops_before_unhold() {
    let mut f = poisoned_a();
    f.fail_event_write = true;
    let (code, out) = run(&opts(&["sp-a"]), &mut f);
    assert_eq!(code, EXIT_FAILED);
    assert!(
        out.contains("could not write the poison.cleared floor"),
        "{out}"
    );
    assert_eq!(f.writes(), 0);
    assert!(
        f.lc["sp-a"].poisoned(),
        "the hold stays when the floor could not be written"
    );
}

#[test_id(tniw52d)]
#[test]
fn unhold_refused_retries_once() {
    let mut f = poisoned_a();
    f.refuse_unhold_times = 1;
    let (code, out) = run(&opts(&["sp-a"]), &mut f);
    assert_eq!(code, EXIT_OK, "{out}");
    assert!(!f.lc["sp-a"].poisoned());
}

#[test_id(t7zguob)]
#[test]
fn verify_fails_when_hold_remains() {
    let mut f = poisoned_a();
    f.refuse_unhold_times = 2; // lost the race twice
    let (code, out) = run(&opts(&["sp-a"]), &mut f);
    assert_eq!(code, EXIT_FAILED);
    assert!(
        out.contains("FAIL sp-a: did not verify: lifecycle-hold-still-present"),
        "{out}"
    );
}

#[test_id(tj34v6g)]
#[test]
fn verify_fails_when_count_does_not_drop() {
    // A claim stamped after the floor (a racing dwarf) keeps the count; 3 of them re-poison.
    let mut f = poisoned_a();
    for i in 0..3 {
        f.events.push(EventRow::new(
            "sp-a",
            "claimed",
            "",
            &format!("2026-09-28T13:0{i}:00Z"),
        ));
    }
    let (code, out) = run(&opts(&["sp-a"]), &mut f);
    assert_eq!(code, EXIT_FAILED);
    assert!(out.contains("attempts-still-3"), "{out}");
}

#[test_id(tq3lx8g)]
#[test]
fn dry_run_writes_nothing() {
    let mut f = poisoned_a();
    let mut o = opts(&["sp-a"]);
    o.dry_run = true;
    let (code, out) = run(&o, &mut f);
    assert_eq!(code, EXIT_OK);
    assert!(
        out.starts_with("WOULD sp-a: attempts 3, poisoned=1 — write poison.cleared"),
        "{out}"
    );
    assert_eq!(f.writes(), 0);
}

#[test_id(tzy8o9w)]
#[test]
fn credit_written_before_floor_and_not_counted() {
    let mut f = poisoned_a();
    let mut o = opts(&["sp-a"]);
    o.credit = Some("yield-headless".into());
    o.actor = "operator".into();
    let (code, out) = run(&o, &mut f);
    assert_eq!(code, EXIT_OK, "{out}");
    assert_eq!(
        &f.trail[..2],
        &[
            "event:requeued".to_string(),
            "event:poison.cleared".to_string()
        ]
    );
    assert!(f
        .events
        .iter()
        .any(|e| e.event_type == "requeued"
            && e.new_value.as_deref() == Some("unjudged-yield-headless")));
    // Same second as the floor, so it is floored away and credits nothing later.
    let l = events::fold("sp-a", &f.events);
    assert_eq!((l.attempts, l.legacy_credits), (0, 0));
    assert!(f.notes[0].1.contains("(operator;"), "{:?}", f.notes);

    // A refused bead gets no credit written.
    let mut f = Fake::new()
        .bead("pz3", "in_progress", Some("dwarf-test"), &[])
        .claims("pz3", 3)
        .lc("pz3", BeadState::Working, &[], Some("dwarf-test"));
    let (_, _) = run(&o_with_credit(&["pz3"]), &mut f);
    assert_eq!(f.writes(), 0);
}

fn o_with_credit(b: &[&str]) -> Opts {
    let mut o = opts(b);
    o.credit = Some("x".into());
    o
}

#[test_id(t9w2pxe)]
#[test]
fn several_beads_one_failure_fails_the_run() {
    let mut f = poisoned_a()
        .bead("pz3", "in_progress", Some("dwarf-test"), &[])
        .claims("pz3", 3)
        .lc("pz3", BeadState::Working, &[], Some("dwarf-test"));
    let (code, out) = run(&opts(&["sp-a", "pz3"]), &mut f);
    assert_eq!(code, EXIT_FAILED);
    assert!(
        out.contains("OK   sp-a:") && out.contains("FAIL pz3:"),
        "{out}"
    );
}

#[test_id(tbac286)]
#[test]
fn bounded_cause_strips_quotes_and_bounds() {
    let c = bounded_cause(&format!("it's \"quoted\" \\ and\nnew {}", "x".repeat(400)));
    assert!(!c.contains('\'') && !c.contains('"') && !c.contains('\\') && !c.contains('\n'));
    assert_eq!(c.chars().count(), CAUSE_EVENT_MAX);
    assert!(c.starts_with("its quoted  andnew x"));
}

#[test_id(tm3tvpk)]
#[test]
fn fmt_utc_formats_epoch() {
    assert_eq!(fmt_utc(T0), "2026-09-28T12:00:00Z");
    assert_eq!(fmt_utc(0), "1970-01-01T00:00:00Z");
}

fn fmt_utc(epoch: i64) -> String {
    let days = epoch.div_euclid(86400);
    let secs = epoch.rem_euclid(86400);
    // Howard Hinnant's civil_from_days.
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        secs / 3600,
        secs % 3600 / 60,
        secs % 60
    )
}

// ---------------------------------------------------------------------------------------
// parsing the stores

#[test_id(t9sb8ke)]
#[test]
fn parse_store_outputs() {
    let b = parse_bead("warning: something\n[{\"id\":\"sp-a\",\"status\":\"in_progress\",\"assignee\":\"dwarf-x\",\"labels\":[\"spira\",\"spira-poison\"]}]").unwrap().unwrap();
    assert_eq!(
        (b.status.as_str(), b.assignee.as_deref(), b.labels.len()),
        ("in_progress", Some("dwarf-x"), 2)
    );
    assert_eq!(
        parse_bead(
            "{\"error\": \"no issues found matching the provided IDs\", \"schema_version\": 1}"
        )
        .unwrap(),
        None
    );
    assert_eq!(parse_bead("[]").unwrap(), None);
    assert!(parse_bead("garbage").is_err());

    // dolt string-encodes every column, holds is JSON text
    let r = parse_lc_show(r#"{"bead":{"bead_id":"sp-a","state":"WORKING","holder":"dwarf-x","holds":"[\"poison\"]","version":"12"},"delivery":null}"#).unwrap();
    assert_eq!(
        (r.state, r.version, r.poisoned(), r.holder.as_deref()),
        (BeadState::Working, 12, true, Some("dwarf-x"))
    );
    let r = parse_lc_show(r#"{"bead":{"state":"READY","holds":[],"version":3,"holder":null}}"#)
        .unwrap();
    assert!(!r.poisoned() && r.holder.is_none());
    let r = parse_lc_show(r#"{"bead":{"state":"READY","holds":"","version":"0","holder":""}}"#)
        .unwrap();
    assert!(!r.poisoned() && r.holder.is_none());
    assert!(
        parse_lc_show(r#"{"bead":{"state":"READY","holds":"[]"}}"#).is_err(),
        "no version: cannot tell"
    );

    let a = parse_open_asks(
        "[{\"ask_id\":\"sp-1\",\"title\":\"t\"},{\"ask_id\":\"sp-2\",\"title\":null}]",
    )
    .unwrap();
    assert_eq!(
        a,
        vec![
            AskRow {
                id: "sp-1".into(),
                title: "t".into()
            },
            AskRow {
                id: "sp-2".into(),
                title: String::new()
            }
        ]
    );
    assert!(parse_open_asks("").is_err());
}

#[test_id(t5rzpv0)]
#[test]
fn ids_and_slugs() {
    assert!(valid_id("sp-a.1_x"));
    assert!(!valid_id("sp a") && !valid_id("") && !valid_id("o'hara"));
    assert!(valid_slug("pre-session-death") && !valid_slug("Yield") && !valid_slug(""));
}

// ---------------------------------------------------------------------------------------
// the live world's seams: argv and stdin of the bdq / spira-lc calls

#[test_id(t0v3rfg)]
#[test]
fn an_unreachable_machine_is_a_loud_fail() {
    let mut f = poisoned_a();
    f.fail_lc_read = true;
    let (code, out) = run(&opts(&["sp-a"]), &mut f);
    assert_eq!(code, EXIT_FAILED);
    assert!(out.contains("the machine must answer"), "{out}");
    assert_eq!(f.writes(), 0);
}

/// A worktree occupant's unit is stopped through the `Units` port by name, never by pid or
/// a `systemctl` child.
#[test_id(t9ninm2)]
#[test]
fn stop_occupants_stops_the_occupants_unit_through_the_port() {
    use runtime::units::ScriptedUnits;
    use std::sync::Arc;
    let t = testkit::TempDir::new("spira-claim-stop-port");
    let (proc, run) = (t.path().join("proc"), t.path().join("run"));
    std::fs::create_dir_all(&run).unwrap();
    std::fs::write(run.join("dwarf-builder-sp-a.pid"), "100").unwrap();
    std::fs::write(
        run.join("dwarf-builder-sp-a.lease"),
        (i64::MAX / 2).to_string(),
    )
    .unwrap();
    std::fs::create_dir_all(proc.join("100")).unwrap();
    std::fs::write(proc.join("100/cgroup"), "0::/user.slice/user-1000.slice/user@1000.service/app.slice/spira-dwarf-andvari-sp-a-1.service\n").unwrap();
    let units = Arc::new(ScriptedUnits::new(Arc::new(
        runtime::ports::VirtualClock::new(0),
    )));
    units.install(
        "spira-dwarf-andvari-sp-a-1.service",
        runtime::units::UnitFacts {
            state: runtime::units::UnitState::Active,
            main_pid: Some(100),
            exit: None,
            since_ms: None,
        },
    );
    let port = UnitsPort::Given(units.clone());
    let r = stop_occupants_via(&proc, &run, "sp-a", &port, &|| {});
    assert_eq!(r, Ok(()));
    assert_eq!(units.calls(), ["stop spira-dwarf-andvari-sp-a-1.service"]);
}

/// `Live` over a scripted lifecycle service: `content` answers `content`, `show` answers `show`.
fn live_over(content: spira_store::lc_call::Reply, show: spira_store::lc_call::Reply) -> Live {
    use spira_store::lc_call::{LcClient, Reply, Transport};
    use std::sync::Arc;
    struct Two(Reply, Reply);
    impl Transport for Two {
        fn exchange(
            &self,
            argv: &[String],
            _: Option<&str>,
            _: std::time::Duration,
        ) -> Result<Reply, String> {
            Ok(if argv[0] == "content" {
                self.0.clone()
            } else {
                self.1.clone()
            })
        }
    }
    let store = crate::store::Store {
        lc: LcClient::over(Arc::new(Two(content, show)), true),
        lc_bin: "nonexistent/spira-lc".into(),
        timeout: std::time::Duration::from_secs(1),
        views: None,
        readiness_alert: Default::default(),
    };
    Live {
        store,
        run_dir: PathBuf::new(),
        asked_dir: PathBuf::new(),
        beads_actor: "t".into(),
        own_dwarf: false,
        units: UnitsPort::Host(std::sync::OnceLock::new()),
    }
}

fn reply(code: i32, out: &str) -> spira_store::lc_call::Reply {
    spira_store::lc_call::Reply {
        code,
        out: out.into(),
        err: String::new(),
        read_ended: false,
    }
}

const ROW: &str = r#"{"bead":{"bead_id":"sp-a","state":"READY","holds":[],"version":1}}"#;

#[test_id(tfubiyx)]
#[test]
fn no_lifecycle_row_is_exit_one_whatever_the_machine_printed() {
    let mut w = live_over(reply(0, "[]"), reply(1, "no such bead sp-a"));
    assert_eq!(w.lc_row("sp-a"), Ok(None));
    let mut w = live_over(reply(0, "[]"), reply(2, "{}"));
    assert!(
        w.lc_row("sp-a").is_err(),
        "exit 2 is cannot-tell even when it prints {{}}"
    );
}

#[test_id(t8rnyb1)]
#[test]
fn a_content_failure_is_absence_only_when_the_machine_has_no_row() {
    let mut w = live_over(reply(1, "wording changed: bead missing"), reply(1, ""));
    assert_eq!(w.bead("sp-a"), Ok(None));
    let mut w = live_over(reply(1, "no issue found matching sp-a"), reply(0, ROW));
    assert!(
        w.bead("sp-a").is_err(),
        "a failed read of a bead the machine knows is not absence"
    );
    let mut w = live_over(reply(1, "no issue found matching sp-a"), reply(2, ""));
    assert!(w.bead("sp-a").is_err());
    let mut w = live_over(reply(2, "no issue found matching sp-a"), reply(1, ""));
    assert!(
        w.bead("sp-a").is_err(),
        "only exit 1 can mean absent; a deadline or crash cannot tell"
    );
}

#[test_id(txi3t6w)]
#[test]
fn an_unpoison_note_is_a_door_note_from_the_body() {
    use spira_store::lc_call::{LcClient, Reply, Transport};
    use std::sync::{Arc, Mutex};
    struct Fake(Mutex<Vec<(Vec<String>, Option<String>)>>);
    impl Transport for Fake {
        fn exchange(
            &self,
            argv: &[String],
            stdin: Option<&str>,
            _: std::time::Duration,
        ) -> Result<Reply, String> {
            self.0
                .lock()
                .unwrap()
                .push((argv.to_vec(), stdin.map(String::from)));
            Ok(Reply {
                code: 0,
                out: String::new(),
                err: String::new(),
                read_ended: false,
            })
        }
    }
    let fake = Arc::new(Fake(Mutex::new(Vec::new())));
    let mut w = live_over(reply(0, ""), reply(0, ""));
    w.store.lc = LcClient::over(fake.clone(), true);
    World::note(&mut w, "sp-a", "unpoisoned: why").unwrap();
    let seen = fake.0.lock().unwrap().clone();
    assert_eq!(
        seen,
        [(
            vec![
                "content".to_string(),
                "note".into(),
                "sp-a".into(),
                "--stdin".into(),
                "--writer".into(),
                "spira-claim".into()
            ],
            Some("unpoisoned: why".to_string())
        )]
    );
}

#[test_id(thcm9oq)]
#[test]
fn a_refused_door_note_keeps_the_exit_and_first_stderr_line() {
    let w = live_over(reply(0, ""), reply(0, ""));
    assert!(w.door_note("sp-a", "x").is_ok());
    struct Refuse;
    impl spira_store::lc_call::Transport for Refuse {
        fn exchange(
            &self,
            _: &[String],
            _: Option<&str>,
            _: std::time::Duration,
        ) -> Result<spira_store::lc_call::Reply, String> {
            Ok(spira_store::lc_call::Reply {
                code: 3,
                out: String::new(),
                err: "no such bead\nsecond".into(),
                read_ended: false,
            })
        }
    }
    let mut w = w;
    w.store.lc = spira_store::lc_call::LcClient::over(std::sync::Arc::new(Refuse), true);
    assert_eq!(
        w.door_note("sp-a", "x"),
        Err("content note exit 3: no such bead".to_string())
    );
}
