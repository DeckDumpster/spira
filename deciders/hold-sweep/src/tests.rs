//! The hold sweep decides as the contract says: each test calls the decider with an event, a
//! time and the facts it declared, and plays the scheduler for the requests it asks, answering
//! each as the test says.

use std::collections::{BTreeMap, VecDeque};

use decider::{Asked, Facts};
use serde_json::{json, Value};

use super::delivered::{Looked, Question};
use super::*;

const NOW: u64 = 10_000_000;
const H: u64 = 3600;

fn values(shadow: &str, claims: &str, window: &str, fallback: &str) -> Values {
    Values::of([
        (SHADOW_KEY, shadow),
        (CLAIMS_KEY, claims),
        (WINDOW_KEY, window),
        (DEADLINE_KEY, "900"),
        (FALLBACK_KEY, fallback),
        (HOME_REPO_KEY, "home-repo"),
        (MATCH_DEADLINE_KEY, "600"),
    ])
}

fn config() -> Config {
    Decide::configure(&values("", "4", "180", "1")).unwrap()
}

/// An event of a bead's history as the store prints it.
fn event(name: &str, kind: &str, detail: &str, actor: &str, at: u64) -> Value {
    json!({
        "event": name, "applied": "1", "actor": actor, "at": at.to_string(),
        "to_state": "READY", "lc_key": "?",
        "evidence": { name: {"kind": kind, "detail": detail} },
    })
}

fn placed(kind: &str, detail: &str, actor: &str, at: u64) -> Vec<Value> {
    vec![event("Hold", kind, detail, actor, at)]
}

/// A wait whose claims ended without progress at the minutes given.
fn exits_at(mins: &[u64]) -> Vec<Value> {
    mins.iter()
        .map(|m| {
            event(
                "Hold",
                "Wait",
                &format!("snooze-until:100 no-progress: exit at {m}"),
                "dwarf",
                NOW + m * 60,
            )
        })
        .collect()
}

#[derive(Default)]
struct Store {
    holds: Vec<(Kind, String)>,
    history: BTreeMap<String, Vec<Value>>,
    rows: BTreeMap<String, String>,
    issues: BTreeMap<String, String>,
    asks: Option<String>,
    down: Option<String>,
}

impl Store {
    fn with(mut self, kind: Kind, bead: &str, events: Vec<Value>) -> Store {
        self.holds.push((kind, bead.to_string()));
        self.history.entry(bead.to_string()).or_default().extend(events);
        self
    }

    fn asks(mut self, rows: Value) -> Store {
        self.asks = Some(rows.to_string());
        self
    }

    fn facts(&self, cursor: &str) -> Result<Facts, String> {
        if let Some(why) = &self.down {
            return Err(why.clone());
        }
        let mut reads = BTreeMap::new();
        for (kind, fact) in HOLD_FACTS {
            let listed: Vec<Value> = self
                .holds
                .iter()
                .filter(|(k, _)| *k == kind)
                .map(|(_, b)| json!({"bead_id": b}))
                .collect();
            reads.insert(fact.to_string(), json!(listed).to_string());
        }
        reads.insert(ASKS.into(), self.asks.clone().unwrap_or("[]".into()));
        reads.insert(
            HISTORY.into(),
            json!(self.history.get(cursor).cloned().unwrap_or_default()).to_string(),
        );
        let row = self.rows.get(cursor).cloned().unwrap_or_else(|| {
            match self.history.contains_key(cursor) {
                true => json!([{"bead_id": cursor, "repo": "spira"}]).to_string(),
                false => "[]".into(),
            }
        });
        reads.insert(ROW.into(), row);
        let issue = self.issues.get(cursor).cloned();
        reads.insert(ISSUE.into(), issue.unwrap_or_else(|| match self.history.contains_key(cursor) {
            true => json!([{"id": cursor}]).to_string(),
            false => "[]".into(),
        }));
        Ok(Facts {
            reads,
            ..Facts::default()
        })
    }
}

/// What the scheduler would have been asked, in order.
#[derive(Default)]
struct Pass {
    asked: Vec<Request>,
    wake: Option<u64>,
}

impl Pass {
    fn names(&self) -> Vec<&str> {
        self.asked.iter().map(|r| r.name.as_str()).collect()
    }

    fn named(&self, name: &str) -> Vec<&Request> {
        self.asked.iter().filter(|r| r.name == name).collect()
    }

    fn mails(&self) -> Vec<Mail> {
        self.named(MAIL)
            .iter()
            .map(|r| serde_json::from_str(&r.input).unwrap())
            .collect()
    }

    fn stores(&self) -> Vec<Vec<String>> {
        self.named(decider::STORE_CALL)
            .iter()
            .map(|r| decider::store_argv(&r.input).unwrap())
            .collect()
    }

    fn cases(&self) -> Vec<CaseCall> {
        self.named(CASE)
            .iter()
            .map(|r| serde_json::from_str(&r.input).unwrap())
            .collect()
    }

    fn record(&self) -> Option<Record> {
        self.named(RECORD)
            .first()
            .map(|r| serde_json::from_str(&r.input).unwrap())
    }

    fn log(&self) -> String {
        self.record().map(|r| r.log.join("\n")).unwrap_or_default()
    }
}

/// The scheduler and the world around one decider: the store's facts, what the observe reads,
/// and the carry between turns.
struct Run {
    store: Store,
    observed: Observed,
    cfg: Config,
    carry: Carry,
}

fn run(store: Store) -> Run {
    Run {
        store,
        observed: Observed::default(),
        cfg: config(),
        carry: Carry::default(),
    }
}

fn ok(_: &Request) -> Result<String, String> {
    Ok(String::new())
}

impl Run {
    /// Wakes the decider at `now` seconds and answers each request it asks with `answer`, until it
    /// asks for nothing more at once.
    fn pass(&mut self, now: u64, mut answer: impl FnMut(&Request) -> Result<String, String>) -> Pass {
        let now_ms = now * 1000;
        let mut event = Event::Woke;
        let mut again;
        let mut out = Pass::default();
        let mut queue: VecDeque<Request> = VecDeque::new();
        for _ in 0..400 {
            let facts = self.store.facts(&self.carry.cursor);
            let got = Decide::default().decide(&Input {
                event: &event,
                now_ms,
                facts: facts.as_ref().map_err(String::as_str),
                delivered: &[],
                carried: &self.carry,
                config: &self.cfg,
            });
            self.carry = got.carry;
            again = got.next_wake_ms == Some(now_ms);
            if got.next_wake_ms.is_some() && !again {
                out.wake = got.next_wake_ms;
            }
            for effect in got.effects {
                if let Effect::Request(r) | Effect::Probe(r) = effect {
                    queue.push_back(r.clone());
                    out.asked.push(r);
                }
            }
            event = match queue.pop_front() {
                Some(r) => {
                    let outcome = match r.name == OBSERVE {
                        true => Ok(json!(self.observed).to_string()),
                        false => answer(&r),
                    };
                    Event::Answered {
                        asked: Asked {
                            name: r.name.clone(),
                            input: r.input.clone(),
                        },
                        outcome: outcome.map_or_else(Outcome::Failed, Outcome::Succeeded),
                    }
                }
                None if again => Event::Woke,
                None => return out,
            };
        }
        panic!("the pass did not end: {:?}", out.names());
    }
}

fn silent_ask() -> Store {
    Store::default().with(Kind::Ask, "sp-a", placed("Ask", "May I?", "concierge", NOW - 4 * 24 * H))
}

fn case_view(deadline: u64, answer: Option<Answer>, done: &[&str]) -> CaseView {
    CaseView {
        case: Ok(CaseState {
            session: "sp-diag".into(),
            deadline,
            done: done.iter().map(|d| d.to_string()).collect(),
        }),
        answer: Ok(answer),
    }
}

fn verdict(kind: VerdictKind) -> Answer {
    Answer {
        kind,
        detail: "the detail\nmore".into(),
        default: "drop it".into(),
        diagnosis: "why".into(),
        evidence: "notes".into(),
    }
}

fn tripped() -> Store {
    Store::default().with(Kind::Wait, "sp-x", exits_at(&[0, 1, 2, 3]))
}

/// The case the tripped wait's trip is kept under: named by the last exit's end.
fn trip_stem() -> String {
    stem("sp-x", "breaker", &(NOW + 3 * 60).to_string())
}

#[test_id(tuzya2m)]
#[test]
fn a_silent_ask_is_raised_to_the_concierge_once_and_not_again_inside_the_resurface_window() {
    let mut run = run(silent_ask());
    let first = run.pass(NOW, ok);
    let mails = first.mails();
    assert_eq!(mails.len(), 1, "{:?}", first.names());
    assert_eq!(mails[0].mailbox, "concierge");
    assert!(mails[0].subject.contains("sp-a is held on an ask that was never delivered"));
    assert!(mails[0].body.contains("held for 96h"), "{}", mails[0].body);
    assert_eq!(run.carry.sweep.acted.get("holds:sp-a:ask"), Some(&NOW));
    let again = run.pass(NOW + 600, ok);
    assert!(again.mails().is_empty(), "{:?}", again.names());
    let later = run.pass(NOW + 24 * H, ok);
    assert_eq!(later.mails().len(), 1, "raised again once the window is out");
}

#[test_id(tf6a51i)]
#[test]
fn a_delivered_ask_is_resurfaced_once_after_24h_and_not_before() {
    let asks = |at: u64| json!([{"ask_id": "a1", "work_bead": "sp-a", "opened_at": at.to_string()}]);
    let store = |at: u64| {
        Store::default()
            .with(Kind::Ask, "sp-a", placed("Ask", "May I?", "concierge", NOW - 5 * 24 * H))
            .asks(asks(at))
    };
    let mut early = run(store(NOW - 23 * H));
    let none = early.pass(NOW, ok);
    assert!(none.mails().is_empty(), "{:?}", none.names());
    assert_eq!(none.wake, Some((NOW + H) * 1000), "it wakes when the 24 hours are out");
    let mut due = run(store(NOW - 25 * H));
    let sent = due.pass(NOW, ok);
    let mails = sent.mails();
    assert_eq!(mails.len(), 1);
    assert_eq!(
        (mails[0].mailbox.as_str(), mails[0].subject.as_str()),
        ("operator", "HOLD SWEEP: sp-a has waited 25h for an answer")
    );
    assert!(due.pass(NOW + 600, ok).mails().is_empty(), "one reminder");
}

#[test_id(tu3p19m)]
#[test]
fn an_ask_with_no_open_time_is_resurfaced_at_once_and_once_per_hold() {
    let store = Store::default()
        .with(Kind::Ask, "sp-a", placed("Ask", "q", "concierge", NOW - H))
        .asks(json!([{"ask_id": "a1", "work_bead": "sp-a", "opened_at": null}]));
    let mut run = run(store);
    let first = run.pass(NOW, ok);
    assert_eq!(first.mails().len(), 1);
    assert!(first.mails()[0].subject.contains("no recorded open time"));
    assert!(run.pass(NOW + 600, ok).mails().is_empty());
}

#[test_id(t9uzcno)]
#[test]
fn a_manual_hold_is_reminded_past_72h_to_its_placer_when_it_has_a_mailbox_and_again_every_72h() {
    let store = |actor: &str| {
        Store::default().with(Kind::Operator, "sp-m", placed("Operator", "why", actor, NOW - 100 * H))
    };
    let mut run_a = run(store("ryan"));
    run_a.observed.mailboxes = vec!["ryan".into()];
    let sent = run_a.pass(NOW, ok);
    assert_eq!(sent.mails()[0].mailbox, "ryan");
    assert!(sent.mails()[0].subject.contains("manual hold on sp-m is 100h old"));
    assert!(run_a.pass(NOW + H, ok).mails().is_empty());
    assert_eq!(run_a.pass(NOW + 72 * H, ok).mails().len(), 1, "again every 72 hours");
    let mut nobody = run(store("ryan"));
    assert_eq!(nobody.pass(NOW, ok).mails()[0].mailbox, "concierge");
    let mut young = run(Store::default().with(Kind::Operator, "sp-m", placed("Operator", "why", "ryan", NOW - 71 * H)));
    let waiting = young.pass(NOW, ok);
    assert!(waiting.mails().is_empty());
    assert_eq!(waiting.wake, Some((NOW + H) * 1000));
}

#[test_id(tas8vul)]
#[test]
fn a_wait_past_its_expiry_is_left_to_the_lift_decider_and_so_is_one_with_no_timed_expiry() {
    for detail in ["snooze-until:100", "blocked on sp-y", ""] {
        let store = Store::default().with(Kind::Wait, "sp-w", placed("Wait", detail, "operator", NOW - 5 * H));
        let mut run = run(store);
        let got = run.pass(NOW, ok);
        assert_eq!(got.names(), [OBSERVE], "{detail}");
        assert_eq!(got.wake, None);
    }
}

#[test_id(thzh4cd)]
#[test]
fn the_sweep_visits_every_kind_and_acts_on_the_ones_at_threshold() {
    let store = Store::default()
        .with(Kind::Wait, "w-due", placed("Wait", &format!("snooze-until:{}", NOW - 1), "operator", 0))
        .with(Kind::Wait, "w-early", placed("Wait", &format!("snooze-until:{}", NOW + 60), "operator", 0))
        .with(Kind::Ask, "a-silent", placed("Ask", "q", "concierge", 0))
        .with(Kind::Poison, "p-old", placed("Poison", "bad", "reconciler", NOW - 2 * 24 * H))
        .with(Kind::Poison, "p-new", placed("Poison", "bad", "reconciler", NOW - H))
        .with(Kind::Operator, "m-old", placed("Operator", "why", "ryan", NOW - 4 * 24 * H));
    let mut run = run(store);
    let got = run.pass(NOW, |r| {
        if r.name == START {
            return Err("no agent here".into());
        }
        Ok(String::new())
    });
    let mut subjects: Vec<String> = got.mails().into_iter().map(|m| m.subject).collect();
    subjects.sort();
    assert_eq!(subjects.len(), 4, "{subjects:?}");
    assert!(subjects[0].contains("a-silent"), "{subjects:?}");
    assert!(subjects.iter().any(|s| s.contains("m-old")));
    assert!(subjects.iter().any(|s| s.contains("p-new")) && subjects.iter().any(|s| s.contains("p-old")));
    assert_eq!(run.carry.sweep.last_pass, NOW);
    assert!(run.carry.sweep.acted.contains_key("holds:p-old:poison"));
    let log = got.log();
    assert!(log.contains("holds: visited 6, acted 4"), "{log}");
    assert!(log.contains("reconciler: holds:a-silent:ask → remedy: raise-ask a-silent"), "{log}");
}

#[test_id(tqp7yjy)]
#[test]
fn a_second_pass_does_not_repeat_what_the_first_did_and_a_failed_step_is_tried_again() {
    let store = Store::default()
        .with(Kind::Ask, "a-silent", placed("Ask", "q", "concierge", 0))
        .with(Kind::Poison, "p-old", placed("Poison", "bad", "reconciler", NOW - 2 * 24 * H));
    let mut run = run(store);
    let down = |r: &Request| match r.name == MAIL {
        true => Err("mail down".to_string()),
        false => Err("no agent here".into()),
    };
    let first = run.pass(NOW, down);
    assert!(run.carry.sweep.acted.is_empty(), "a failed step is not recorded as taken");
    assert!(first.log().contains("raise-ask a-silent failed: mail down"), "{}", first.log());
    let second = run.pass(NOW + 600, |r| match r.name == START {
        true => Err("no agent here".into()),
        false => Ok(String::new()),
    });
    assert_eq!(second.mails().len(), 2, "both are sent now it answers");
    let third = run.pass(NOW + 1200, ok);
    assert!(third.mails().is_empty(), "{:?}", third.names());
}

#[test_id(t766mjc)]
#[test]
fn asks_that_cannot_be_read_skip_the_ask_holds_instead_of_raising_every_one() {
    let mut store = Store::default()
        .with(Kind::Ask, "a-1", placed("Ask", "q", "concierge", 0))
        .with(Kind::Poison, "p-old", placed("Poison", "bad", "reconciler", NOW - 2 * 24 * H));
    store.asks = Some("not json".into());
    let mut run = run(store);
    let got = run.pass(NOW, |r| match r.name == START {
        true => Err("no agent here".into()),
        false => Ok(String::new()),
    });
    let subjects: Vec<String> = got.mails().into_iter().map(|m| m.subject).collect();
    assert_eq!(subjects.len(), 1, "{subjects:?}");
    assert!(subjects[0].contains("p-old"));
    assert!(got.log().contains("skipped holds:a-1:ask: asks unreadable"), "{}", got.log());
}

#[test_id(tnk33k6)]
#[test]
fn a_store_that_cannot_be_read_fails_the_sweep_and_acts_on_nothing_and_keeps_the_time_last_armed() {
    let mut run = run(silent_ask());
    run.carry.sweep.next_due = Some(NOW + 500);
    run.carry.seeded = true;
    run.store.down = Some("store unavailable: refused".into());
    let got = run.pass(NOW, ok);
    assert_eq!(got.names(), [OBSERVE, RECORD]);
    assert!(
        got.log().contains("cannot tell, nothing acted on: store unavailable: refused"),
        "{}",
        got.log()
    );
    assert_eq!(got.wake, Some((NOW + 500) * 1000));
    assert_eq!(run.carry.sweep.next_due, Some(NOW + 500));
    assert_eq!(run.carry.sweep.last_pass, NOW);
}

#[test_id(tzq0b5x)]
#[test]
fn a_shadowed_sweep_records_the_step_and_takes_none_of_it_and_starts_no_session() {
    let mut run = run(silent_ask().with(Kind::Wait, "sp-x", exits_at(&[0, 1, 2, 3])));
    run.cfg = Decide::configure(&values("holds", "4", "180", "1")).unwrap();
    let got = run.pass(NOW, ok);
    assert_eq!(got.names(), [OBSERVE, RECORD]);
    let record = got.record().unwrap();
    assert!(record.log.iter().any(|l| l.contains("remedy held (shadow): raise-ask sp-a")), "{:?}", record.log);
    assert!(record.log.iter().any(|l| l.contains("remedy held (shadow): trip-breaker sp-x")));
    assert!(record.events.iter().all(|e| e.event == "shadow"));
    assert!(run.carry.sweep.acted.is_empty());
}

#[test_id(tvngo87)]
#[test]
fn state_for_a_hold_that_is_gone_is_forgotten_and_an_earlier_releases_file_is_adopted_once() {
    let mut run = run(Store::default());
    run.observed.seed = Some(Sweep {
        last_pass: 5,
        acted: [("holds:sp-gone:poison".to_string(), 5)].into(),
        next_due: None,
    });
    run.pass(NOW, ok);
    assert!(run.carry.sweep.acted.is_empty(), "{:?}", run.carry.sweep);
    assert_eq!(run.carry.sweep.last_pass, NOW);
    run.observed.seed = Some(Sweep {
        last_pass: 1,
        acted: [("holds:sp-old:ask".to_string(), 1)].into(),
        next_due: None,
    });
    run.store = Store::default().with(Kind::Ask, "sp-old", placed("Ask", "q", "concierge", 0));
    let got = run.pass(NOW + 10, ok);
    assert_eq!(got.mails().len(), 1, "the file is adopted at the first pass only");
}

#[test_id(t7tvx84)]
#[test]
fn what_the_sweep_carries_comes_back_whole_through_json_and_an_old_carry_reads_as_a_fresh_one() {
    let mut run = run(silent_ask());
    run.pass(NOW, ok);
    let body = serde_json::to_string(&run.carry).unwrap();
    let back: Carry = serde_json::from_str(&body).unwrap();
    assert_eq!(back, run.carry);
    assert_eq!(serde_json::from_str::<Carry>("{}").unwrap(), Carry::default());
    assert_eq!(Carry::default().cursor, NO_BEAD);
}

#[test_id(ths1z24)]
#[test]
fn the_breaker_trips_on_the_nth_exit_and_not_the_one_before_and_only_inside_its_window() {
    let trips = |mins: &[u64]| {
        let mut run = run(Store::default().with(Kind::Wait, "sp-x", exits_at(mins)));
        run.pass(NOW, |r| match r.name == START {
            true => Ok("sp-diag".into()),
            false => Ok(String::new()),
        })
        .named(START)
        .len()
    };
    assert_eq!(trips(&[0, 2, 4]), 0);
    assert_eq!(trips(&[0, 2, 4, 6]), 1);
    assert_eq!(trips(&[0, 60, 120, 181]), 0, "spread over more than the window");
    assert_eq!(trips(&[0, 60, 120, 180]), 1);
    assert_eq!(trips(&[0, 500, 1000, 1001, 1002, 1003]), 1, "a dense run in a long history");
}

#[test_id(tvilvbz)]
#[test]
fn a_breaker_with_no_claims_or_no_window_is_refused_and_each_wait_is_skipped_but_other_holds_are_swept() {
    for (claims, window) in [("0", "180"), ("4", "0"), ("x", "180")] {
        let cfg = Decide::configure(&values("", claims, window, "1")).unwrap();
        assert!(cfg.breaker.is_err(), "{claims} {window}");
    }
    let store = Store::default()
        .with(Kind::Wait, "w-due", placed("Wait", &format!("snooze-until:{}", NOW - 1), "operator", 0))
        .with(Kind::Ask, "a-silent", placed("Ask", "q", "concierge", NOW - 4 * 24 * H));
    let mut run = run(store);
    run.cfg = Decide::configure(&values("", "0", "180", "1")).unwrap();
    let got = run.pass(NOW, ok);
    assert_eq!(got.mails().len(), 1);
    let log = got.log();
    assert!(log.contains("no-progress breaker unconfigured, waits not lifted: no-progress breaker needs"), "{log}");
    assert!(log.contains("skipped holds:w-due:wait: no-progress breaker unconfigured, wait not lifted"), "{log}");
}

#[test_id(t193uvn)]
#[test]
fn a_tripped_wait_gets_a_session_even_when_its_snooze_has_expired_and_an_untripped_one_does_not() {
    let mut run = run(tripped());
    let got = run.pass(NOW, |r| match r.name == START {
        true => Ok("sp-diag".into()),
        false => Ok(String::new()),
    });
    let start: Start = serde_json::from_str(&got.named(START)[0].input).unwrap();
    assert_eq!(
        (start.case.stem(), start.repo.as_str(), start.breaker, start.deadline),
        (trip_stem(), "spira", true, NOW + 900)
    );
    assert!(start.reason.contains("exit at 3"), "{}", start.reason);
    assert!(start.history.contains("no-progress"));
    let mut quiet = super::tests::run(Store::default().with(Kind::Wait, "sp-x", exits_at(&[0, 1, 2])));
    assert_eq!(quiet.pass(NOW, ok).names(), [OBSERVE]);
}

#[test_id(t7hj08h)]
#[test]
fn a_session_just_started_is_reported_and_waited_for_and_a_live_one_acts_on_nothing() {
    let mut run = run(tripped());
    let started = run.pass(NOW, |r| match r.name == START {
        true => Ok("sp-diag".into()),
        false => Ok(String::new()),
    });
    assert_eq!(started.names(), [OBSERVE, START, RECORD]);
    assert!(run.carry.sweep.acted.is_empty());
    assert_eq!(started.wake, Some((NOW + 901) * 1000), "it wakes for the deadline");
    let record = started.record().unwrap();
    assert_eq!(
        record.events,
        [EventRow { event: "diagnose".into(), key: "holds:sp-x:wait".into(), action: "sp-diag".into() }]
    );
    run.observed.cases.insert(trip_stem(), case_view(NOW + 900, None, &[]));
    let waiting = run.pass(NOW + 600, ok);
    assert_eq!(waiting.names(), [OBSERVE], "nothing is asked while the session is live");
    assert_eq!(waiting.wake, Some((NOW + 901) * 1000));
    assert!(run.carry.sweep.acted.is_empty());
}

#[test_id(tsniqsu)]
#[test]
fn an_answered_trip_executes_each_verdict_step_by_step_and_is_not_tripped_again() {
    let cases = [
        (VerdictKind::Split, "groomer"),
        (VerdictKind::Rewrite, "skuld"),
    ];
    for (kind, persona) in cases {
        let mut run = run(tripped());
        run.observed.cases.insert(trip_stem(), case_view(NOW + 900, Some(verdict(kind)), &[]));
        let got = run.pass(NOW + 1000, ok);
        assert_eq!(got.names(), [OBSERVE, decider::STORE_CALL, CASE, decider::STORE_CALL, CASE, CASE, RECORD], "{kind:?}");
        let stores = got.stores();
        assert_eq!(stores[0][..4], ["work", "-", "note-on", "sp-x"].map(String::from));
        assert!(stores[0][4].starts_with("hold diagnosis (breaker, 10000180): "), "{stores:?}");
        assert_eq!(stores[1][..2], ["work", "-"]);
        assert_eq!(stores[1][2], "file");
        assert_eq!(stores[1][4..8], ["--for", persona, "--repo", "spira"].map(String::from));
        let stated = if persona == "skuld" { vec!["--no-issue".to_string()] } else { vec![] };
        assert_eq!(stores[1][8..8 + stated.len()], stated[..], "{stores:?}");
        let cases = got.cases();
        assert_eq!(cases[0].op, CaseOp::Mark("note".into()));
        assert_eq!(cases[1].op, CaseOp::Mark("filing".into()));
        assert_eq!(cases[2].op, CaseOp::Close);
        assert_eq!(run.carry.sweep.acted.get("holds:sp-x:wait"), Some(&(NOW + 1000)));
        assert!(got.log().contains(&format!("remedy: execute-{} sp-x", kind_word(kind))), "{}", got.log());
        run.observed.cases.clear();
        let again = run.pass(NOW + 1600, ok);
        assert_eq!(again.names(), [OBSERVE], "the handled trip is not tripped or started again");
    }
}

#[test_id(tsh0u82)]
#[test]
fn a_rewrite_request_for_an_item_with_an_issue_states_that_issue() {
    let mut store = tripped();
    store.issues.insert("sp-x".into(), json!([{"id": "sp-x", "external_ref": "github:o/r#7"}]).to_string());
    let mut run = run(store);
    run.observed.cases.insert(trip_stem(), case_view(NOW + 900, Some(verdict(VerdictKind::Rewrite)), &[]));
    let got = run.pass(NOW + 1000, ok);
    let stores = got.stores();
    assert_eq!(stores[1][8..10], ["--issue", "github:o/r#7"].map(String::from), "{stores:?}");
}

#[test_id(tih0n3e)]
#[test]
fn the_idle_cursor_reads_every_fact_as_the_store_answers_an_unknown_bead() {
    let facts = Store::default().facts(NO_BEAD).expect("facts");
    for fact in [HISTORY, ROW, ISSUE] {
        facts.read(fact).unwrap_or_else(|e| panic!("{fact}: {e}"));
    }
    assert_eq!(facts.read(ISSUE), Ok("[]"));
}

#[test_id(tis0e4f)]
#[test]
fn a_held_bead_the_store_does_not_list_has_no_readable_issue() {
    let diag = Diag { history: String::new(), row: String::new(), issue: "[]".into() };
    assert!(diag.github_ref("sp-x").unwrap_err().contains("not listed"));
}

fn kind_word(kind: VerdictKind) -> &'static str {
    kind.word()
}

#[test_id(tllwniw)]
#[test]
fn a_harness_verdict_files_for_skuld_and_a_missing_input_one_asks_the_operator_and_holds() {
    let mut store = tripped();
    store.issues.insert("sp-x".into(), json!([{"id": "sp-x", "external_ref": "github:o/r#7"}]).to_string());
    let mut run = run(store);
    run.observed.cases.insert(trip_stem(), case_view(NOW + 900, Some(verdict(VerdictKind::Harness)), &[]));
    let got = run.pass(NOW + 1000, ok);
    assert_eq!(got.names(), [OBSERVE, decider::STORE_CALL, CASE, decider::STORE_CALL, CASE, CASE, RECORD]);
    assert!(got.named("hold-sweep.file").is_empty());
    let filing = &got.stores()[1];
    assert_eq!(filing[..3], ["work", "-", "file"].map(String::from));
    assert!(filing[3].starts_with("sp-x held by its breaker: harness defect — the detail"), "{filing:?}");
    assert_eq!(filing[4..11], ["--for", "skuld", "--repo", "home-repo", "--no-issue", "--body-file", "-"].map(String::from));
    let body = &filing[12];
    assert!(body.starts_with("item: sp-x\n") && body.contains("the detail\nmore") && body.contains("why"), "{body}");
    let mut retried = super::tests::run(tripped());
    retried.observed.cases.insert(trip_stem(), case_view(NOW + 900, Some(verdict(VerdictKind::Harness)), &["note", "filing"]));
    assert!(retried.pass(NOW + 1000, ok).stores().is_empty(), "a filing the case records is not made again");
    let mut ask = super::tests::run(tripped());
    ask.observed.cases.insert(trip_stem(), case_view(NOW + 900, Some(verdict(VerdictKind::MissingInput)), &[]));
    let got = ask.pass(NOW + 1000, ok);
    assert_eq!(got.names(), [OBSERVE, decider::STORE_CALL, CASE, MAIL, CASE, decider::STORE_CALL, CASE, RECORD]);
    let mail = &got.mails()[0];
    assert_eq!((mail.mailbox.as_str(), mail.class.as_deref(), mail.default.as_deref()), ("operator", Some("design"), Some("drop it")));
    assert_eq!(got.stores()[1][..4], ["hold", "sp-x", "ask", "the detail\nmore"].map(String::from));
}

#[test_id(tx7m81p)]
#[test]
fn a_step_that_fails_stops_its_act_and_the_steps_after_it_and_names_the_hold_that_was_not_applied() {
    let mut run = run(tripped());
    run.observed.cases.insert(trip_stem(), case_view(NOW + 900, Some(verdict(VerdictKind::MissingInput)), &["note"]));
    let got = run.pass(NOW + 1000, |r| match r.name == MAIL {
        true => Err("mail down".into()),
        false => Ok(String::new()),
    });
    assert_eq!(got.names(), [OBSERVE, MAIL, RECORD], "the note is recorded taken, so it is not asked again");
    assert!(run.carry.sweep.acted.is_empty());
    assert!(got.log().contains("execute-missing-input sp-x failed: mail down"), "{}", got.log());
    let mut held = super::tests::run(tripped());
    held.observed.cases.insert(trip_stem(), case_view(NOW + 900, Some(verdict(VerdictKind::MissingInput)), &["note", "question"]));
    let got = held.pass(NOW + 1000, |r| match r.name == decider::STORE_CALL {
        true => Err("store down".into()),
        false => Ok(String::new()),
    });
    assert_eq!(got.names(), [OBSERVE, decider::STORE_CALL, RECORD]);
    assert!(
        got.log().contains("the diagnosis question WAS delivered, but the ask hold on sp-x was not applied (the retry places only the hold): store down"),
        "{}",
        got.log()
    );
}

#[test_id(ttuq96s)]
#[test]
fn a_poison_hold_is_given_to_the_agent_at_its_first_sighting_and_once_per_hold() {
    let store = Store::default().with(Kind::Poison, "sp-x", placed("Poison", "bad tip", "reconciler", NOW - 10));
    let mut run = run(store);
    let got = run.pass(NOW, |r| match r.name == START {
        true => Ok("sp-diag".into()),
        false => Ok(String::new()),
    });
    let start: Start = serde_json::from_str(&got.named(START)[0].input).unwrap();
    assert_eq!(
        (start.case.stem(), start.breaker, start.reason.as_str()),
        (stem("sp-x", "poison", &(NOW - 10).to_string()), false, "bad tip")
    );
    assert!(got.mails().is_empty());
    run.observed.cases.insert(start.case.stem(), case_view(NOW + 900, Some(verdict(VerdictKind::Harness)), &[]));
    let acted = run.pass(NOW + 100, ok);
    assert_eq!(acted.stores()[1][4..6], ["--for", "skuld"].map(String::from), "the verdict is carried out");
    assert!(run.pass(NOW + 200, ok).named(START).is_empty(), "done is done");
}

#[test_id(t50sb9h)]
#[test]
fn no_verdict_sends_todays_message_with_the_reason_records_the_fallback_and_marks_it_once() {
    let mut run = run(tripped());
    run.observed.cases.insert(trip_stem(), case_view(NOW + 900, None, &[]));
    let got = run.pass(NOW + 901, ok);
    assert_eq!(got.names(), [OBSERVE, MAIL, CASE, decider::STORE_CALL, CASE, RECORD]);
    let mail = &got.mails()[0];
    assert_eq!(mail.mailbox, "concierge");
    assert!(mail.subject.starts_with("NO-PROGRESS BREAKER: sp-x had 4 claims end without progress inside 180m"));
    assert!(
        mail.body.contains("No agent verdict was read: no verdict by the deadline (900s after the session was called) (diagnosing session sp-diag)."),
        "{}",
        mail.body
    );
    assert_eq!(got.cases()[0].op, CaseOp::Mark("fallback-question".into()));
    assert_eq!(got.stores()[0][..3], ["hold", "sp-x", "ask"].map(String::from));
    let record = got.record().unwrap();
    assert!(record.events.iter().any(|e| e.event == "fallback" && e.key == "holds:sp-x:wait"), "{:?}", record.events);
    let mut marked = super::tests::run(tripped());
    marked.observed.cases.insert(trip_stem(), case_view(NOW + 900, None, &["fallback-question"]));
    let retry = marked.pass(NOW + 901, ok);
    assert!(retry.mails().is_empty(), "the question that was delivered is not asked again: {:?}", retry.names());
    assert_eq!(retry.stores().len(), 1);
}

#[test_id(tad6cgk)]
#[test]
fn an_unreadable_case_or_verdict_is_no_verdict_and_says_why() {
    let mut run = run(tripped());
    run.observed.cases.insert(trip_stem(), CaseView { case: Err("not a case".into()), answer: Ok(None) });
    let got = run.pass(NOW, ok);
    assert!(got.mails()[0].body.contains("No agent verdict was read: the case could not be read: not a case."), "{}", got.mails()[0].body);
    run.observed.cases.insert(
        trip_stem(),
        CaseView { case: Ok(CaseState { session: "sp-diag".into(), deadline: NOW + 900, done: vec![] }), answer: Err("not an answer".into()) },
    );
    run.carry.sweep.acted.clear();
    let got = run.pass(NOW + 10, ok);
    assert!(
        got.mails()[0].body.contains("the verdict could not be read: not an answer (diagnosing session sp-diag)"),
        "{}",
        got.mails()[0].body
    );
}

#[test_id(tih1a2n)]
#[test]
fn with_the_fallback_off_no_verdict_is_a_fault_and_nothing_is_sent() {
    let mut run = run(tripped());
    run.cfg = Decide::configure(&values("", "4", "180", "0")).unwrap();
    run.observed.cases.insert(trip_stem(), case_view(NOW + 900, None, &[]));
    let got = run.pass(NOW + 901, ok);
    assert_eq!(got.names(), [OBSERVE, RECORD]);
    assert!(run.carry.sweep.acted.is_empty());
    let record = got.record().unwrap();
    assert!(record.log.iter().any(|l| l.contains("no-verdict-fault sp-x failed: No agent verdict was read")), "{:?}", record.log);
    assert_eq!(record.events.iter().map(|e| e.event.as_str()).collect::<Vec<_>>(), ["fault"]);
    let none = super::tests::run(tripped()).pass(NOW, |r| match r.name == START {
        true => Err("no session".into()),
        false => Ok(String::new()),
    });
    assert_eq!(none.stores().len(), 1, "a session that cannot be started falls back: {:?}", none.names());
}

#[test_id(tkil692)]
#[test]
fn a_poison_note_carries_the_last_events_and_the_row() {
    let mut events = placed("Poison", "bad tip", "reconciler", NOW - 2 * 24 * H);
    events.insert(0, event("Claim", "", "", "dwarf", 1));
    let mut run = run(Store::default().with(Kind::Poison, "sp-x", events));
    run.store.rows.insert("sp-x".into(), json!([{"bead_id": "sp-x", "repo": "spira", "state": "POISONED"}]).to_string());
    let got = run.pass(NOW, |r| match r.name == START {
        true => Err("no agent".into()),
        false => Ok(String::new()),
    });
    let mail = &got.mails()[0];
    assert_eq!(mail.mailbox, "concierge");
    assert!(mail.subject.contains("sp-x poisoned for 48h with no new tip — diagnose"), "{}", mail.subject);
    for part in ["No agent verdict was read: the diagnosing session could not be started: no agent.", "poisoned by reconciler", "reason: bad tip", "last 8 lifecycle events:", "# Hold ->READY applied=1 actor=reconciler", "\"state\": \"POISONED\"", "Unpoison it (spira-lc unhold sp-x poison)"] {
        assert!(mail.body.contains(part), "{part}: {}", mail.body);
    }
}

#[test_id(tjsy9x5)]
#[test]
fn a_hold_the_history_shows_ended_in_a_terminal_state_is_not_the_sweeps_to_act_on() {
    let mut events = placed("Ask", "q", "concierge", NOW - 4 * 24 * H);
    events.push(json!({"event": "Land", "applied": "1", "to_state": "LANDED", "at": "5"}));
    let mut run = run(Store::default().with(Kind::Ask, "sp-done", events));
    let got = run.pass(NOW, ok);
    assert_eq!(got.names(), [OBSERVE]);
    assert_eq!(run.carry.sweep.last_pass, NOW);
}

#[test_id(tp89dzj)]
#[test]
fn the_next_wake_is_the_first_second_a_hold_would_be_acted_on_and_none_when_time_alone_changes_nothing() {
    let wake = |kind: Kind, since: Option<u64>, asks: Option<Value>, acted: Option<u64>| {
        let mut store = Store::default().with(kind, "sp-a", match since {
            Some(at) => placed(kind.as_str(), "q", "concierge", at),
            None => vec![],
        });
        if let Some(a) = asks {
            store = store.asks(a);
        }
        let mut run = run(store);
        run.carry.seeded = true;
        if let Some(t) = acted {
            run.carry.sweep.acted.insert(format!("holds:sp-a:{}", kind.as_str()), t);
        }
        run.pass(NOW, ok).wake
    };
    let opened = |at: u64| Some(json!([{"ask_id": "a", "work_bead": "sp-a", "opened_at": at.to_string()}]));
    assert_eq!(wake(Kind::Ask, Some(NOW - 5 * H), None, Some(NOW - H)), Some((NOW + 23 * H) * 1000));
    assert_eq!(wake(Kind::Ask, Some(NOW - 5 * H), opened(NOW - H), None), Some((NOW + 23 * H) * 1000));
    assert_eq!(wake(Kind::Ask, Some(NOW - 5 * H), opened(NOW - H), Some(NOW)), None);
    assert_eq!(wake(Kind::Operator, Some(NOW - H), None, None), Some((NOW + 71 * H) * 1000));
    assert_eq!(wake(Kind::Operator, Some(NOW - 100 * H), None, Some(NOW - H)), Some((NOW + 71 * H) * 1000));
    assert_eq!(wake(Kind::Operator, None, None, None), None);
    assert_eq!(wake(Kind::Poison, Some(NOW - H), None, Some(NOW)), None);
}

#[test_id(t6xa1yt)]
#[test]
fn a_halted_world_asks_nothing_more_and_a_lost_or_junk_observe_ends_the_pass_with_nothing_asked() {
    let mut run = run(silent_ask());
    run.observed.halted = true;
    let got = run.pass(NOW, ok);
    assert_eq!(got.names(), [OBSERVE]);
    assert_eq!(got.wake, None);
    assert_eq!(run.carry, Carry::default(), "a halted world is neither recorded nor acted on");
    let lost = |outcome: Outcome| {
        let mut carry = Carry::default();
        let begun = Decide::default().decide(&Input {
            event: &Event::Woke,
            now_ms: 1,
            facts: Ok(&Facts::default()),
            delivered: &[],
            carried: &carry,
            config: &config(),
        });
        carry = begun.carry;
        let done = Decide::default().decide(&Input {
            event: &Event::Answered { asked: Asked { name: OBSERVE.into(), input: String::new() }, outcome },
            now_ms: 2,
            facts: Ok(&Facts::default()),
            delivered: &[],
            carried: &carry,
            config: &config(),
        });
        (done.effects, done.carry.pass)
    };
    for outcome in [
        Outcome::Failed("boom".into()),
        Outcome::Succeeded("junk".into()),
        Outcome::TimedOut { lost_at_restart: true },
    ] {
        let (effects, pass) = lost(outcome);
        assert_eq!((effects, pass), (vec![Effect::CarryUnjournaled], None));
    }
}

#[test_id(tb361mh)]
#[test]
fn a_turn_in_the_middle_of_a_pass_keeps_its_carry_unjournaled_and_the_ending_one_journals_it() {
    let mut run = run(silent_ask());
    let mut turns: Vec<(bool, bool)> = vec![];
    let mut event = Event::Woke;
    for _ in 0..8 {
        let facts = run.store.facts(&run.carry.cursor).unwrap();
        let got = Decide::default().decide(&Input {
            event: &event,
            now_ms: NOW * 1000,
            facts: Ok(&facts),
            delivered: &[],
            carried: &run.carry,
            config: &run.cfg,
        });
        turns.push((got.effects.contains(&Effect::CarryUnjournaled), got.carry.pass.is_some()));
        let asked = got.effects.iter().find_map(|e| match e {
            Effect::Request(r) | Effect::Probe(r) => Some(r.clone()),
            _ => None,
        });
        run.carry = got.carry;
        event = match asked {
            Some(r) => Event::Answered {
                asked: Asked { name: r.name.clone(), input: r.input.clone() },
                outcome: Outcome::Succeeded(match r.name == OBSERVE {
                    true => json!(run.observed).to_string(),
                    false => String::new(),
                }),
            },
            None if got.next_wake_ms == Some(NOW * 1000) => Event::Woke,
            None => break,
        };
    }
    assert!(turns.iter().all(|(unjournaled, midway)| unjournaled == midway), "{turns:?}");
    assert!(turns.iter().any(|(_, midway)| *midway) && turns.iter().any(|(_, midway)| !midway), "{turns:?}");
}

#[test_id(tuu33dy)]
#[test]
fn the_decider_declares_the_holds_of_each_kind_the_open_asks_and_one_beads_history_and_row_by_the_carried_cursor() {
    let asks = Decide::default().declares().to_vec();
    let named = |fact: &str| {
        asks.iter()
            .find_map(|a| match a {
                Ask::Read { fact: f, argv } if f == fact => Some(argv.clone()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("{fact} is not declared"))
    };
    for (kind, fact) in HOLD_FACTS {
        assert_eq!(named(fact), ["list", "--hold", kind.as_str(), "--live"].map(Arg::text).to_vec());
    }
    assert_eq!(named(ASKS), ["list-asks", "--state", "OPEN"].map(Arg::text).to_vec());
    let cursor = Arg::carried("/cursor", NO_BEAD); // not a path: a JSON pointer into the carry
    assert_eq!(named(HISTORY)[1], cursor);
    assert_eq!(named(ROW)[2], cursor);
    assert_eq!(named(ISSUE)[6], cursor);
    assert!(!named(ISSUE).contains(&Arg::text("show")), "an unknown bead is an error from content show, and the cursor is none between beads");
    assert_eq!(asks.len(), 9);
}

#[test_id(to76bxc)]
#[test]
fn the_config_reads_the_kill_switch_the_breaker_the_deadline_and_the_fallback_from_the_declared_keys() {
    let cfg = Decide::configure(&values("disk holds", "3", "90", "1")).unwrap();
    assert_eq!(cfg, Config { shadow: true, breaker: Breaker::new(3, 90), deadline_secs: 900, fallback: true, home_repo: "home-repo".into(), match_deadline_secs: 600 });
    assert!(Decide::configure(&values("*", "3", "90", "0")).unwrap().shadow);
    let other = Decide::configure(&values("disk", "3", "90", " 0 ")).unwrap();
    assert_eq!((other.shadow, other.fallback), (false, false));
    let why = Decide::configure(&Values::of([(SHADOW_KEY, ""), (CLAIMS_KEY, "1"), (WINDOW_KEY, "1"), (DEADLINE_KEY, "soon"), (FALLBACK_KEY, "1"), (MATCH_DEADLINE_KEY, "1")])).unwrap_err();
    assert!(why.contains(DEADLINE_KEY), "{why}");
}

#[test_id(tfzb4qc)]
#[test]
fn a_hold_is_acted_on_at_the_second_it_armed_for_and_not_the_second_before() {
    let asks = |at: u64| json!([{"ask_id": "a", "work_bead": "sp-a", "opened_at": at.to_string()}]);
    let cases: [(&str, Store); 3] = [
        (
            "a delivered ask",
            Store::default()
                .with(Kind::Ask, "sp-a", placed("Ask", "q", "concierge", 0))
                .asks(asks(NOW - 20 * H)),
        ),
        (
            "a manual hold",
            Store::default().with(Kind::Operator, "sp-a", placed("Operator", "why", "ryan", NOW - 60 * H)),
        ),
        (
            "a poison hold already diagnosed",
            Store::default().with(Kind::Poison, "sp-a", placed("Poison", "bad", "reconciler", NOW - H)),
        ),
    ];
    for (what, store) in cases {
        let mut early = run(store);
        let armed = early.pass(NOW, |r| match r.name == START {
            true => Err("no agent".into()),
            false => Ok(String::new()),
        });
        let Some(wake_ms) = armed.wake else {
            assert_eq!(what, "a poison hold already diagnosed", "{what} armed nothing");
            continue;
        };
        let at = wake_ms / 1000;
        let before = early.pass(at - 1, ok);
        assert!(before.mails().is_empty(), "{what} acted a second early: {:?}", before.names());
        let due = early.pass(at, ok);
        assert_eq!(due.mails().len(), 1, "{what} did not act at the second it armed for");
    }
}

#[test_id(tcx1a91)]
#[test]
fn a_hold_with_no_recorded_start_is_acted_on_at_once_or_left_never_waited_for() {
    let mut manual = run(Store::default().with(Kind::Operator, "sp-m", vec![]));
    let got = manual.pass(NOW, ok);
    assert!(got.mails().is_empty());
    assert_eq!(got.wake, None, "a hold with no start has no time to wait for");
    let mut poison = run(Store::default().with(Kind::Poison, "sp-p", vec![]));
    let got = poison.pass(NOW, |r| match r.name == START {
        true => Err("no agent".into()),
        false => Ok(String::new()),
    });
    assert_eq!(got.wake, None);
}

fn question(bead: &str, at: u64, answered_at: Option<u64>) -> Question {
    Question {
        bead: bead.into(),
        at,
        answered_at,
    }
}

/// An ask hold placed at `since` with no open ask record, and what the Concierge's mail holds.
fn held_with_mail(since: u64, questions: Vec<Question>) -> Run {
    let store = Store::default().with(Kind::Ask, "sp-a", placed("Ask", "May I?", "dwarf", since));
    let mut run = run(store);
    run.observed.concierge = Looked {
        questions,
        ..Looked::default()
    };
    run
}

#[test_id(tz4iajp)]
#[test]
fn a_question_delivered_to_the_concierge_is_waited_for_and_reminded_once_after_24h() {
    let mut run = held_with_mail(NOW, vec![question("sp-a", NOW, None)]);
    let at_once = run.pass(NOW, ok);
    assert!(at_once.mails().is_empty(), "{:?}", at_once.mails());
    assert_eq!(at_once.wake, Some((NOW + 24 * H) * 1000));
    let before = run.pass(NOW + 23 * H, ok);
    assert!(before.mails().is_empty(), "{:?}", before.mails());
    let due = run.pass(NOW + 24 * H, ok);
    let mails = due.mails();
    assert_eq!(mails.len(), 1, "{:?}", due.names());
    assert_eq!(
        (mails[0].mailbox.as_str(), mails[0].subject.as_str()),
        ("concierge", "HOLD SWEEP: sp-a has waited 24h for an answer")
    );
    assert!(run.pass(NOW + 25 * H, ok).mails().is_empty());
    assert!(run.pass(NOW + 60 * H, ok).mails().is_empty());
}

#[test_id(tc3oa6f)]
#[test]
fn an_ask_whose_mail_failed_is_never_delivered_whatever_older_question_the_concierge_holds() {
    let old = NOW - 3 * 24 * H;
    for older in [question("sp-a", old, Some(old + 60)), question("sp-a", old, None)] {
        let mut run = held_with_mail(NOW - H, vec![older]);
        let got = run.pass(NOW, ok);
        let subjects: Vec<String> = got.mails().into_iter().map(|m| m.subject).collect();
        assert_eq!(subjects, ["HOLD SWEEP: sp-a is held on an ask that was never delivered"]);
    }
}

#[test_id(t6m42vr)]
#[test]
fn a_hold_whose_question_is_answered_and_not_yet_lifted_is_not_chased() {
    let mut run = held_with_mail(NOW - 30 * H, vec![question("sp-a", NOW - 30 * H, Some(NOW - 60))]);
    let got = run.pass(NOW, ok);
    assert!(got.mails().is_empty(), "{:?}", got.mails());
}

#[test_id(tknhmf5)]
#[test]
fn concierge_mail_that_cannot_be_read_skips_the_ask_holds() {
    let mut run = held_with_mail(NOW - H, vec![]);
    run.observed.concierge.unreadable = Some("no mail root".into());
    let got = run.pass(NOW, ok);
    assert!(got.mails().is_empty(), "{:?}", got.mails());
    assert!(got.log().contains("skipped holds:sp-a:ask: asks unreadable: concierge questions: no mail root"), "{}", got.log());
}

#[test_id(t0hnh6g)]
#[test]
fn a_hold_placed_as_the_pass_began_is_judged_by_the_next_pass_not_this_one() {
    let mut run = held_with_mail(NOW, vec![]);
    let got = run.pass(NOW, ok);
    assert!(got.mails().is_empty(), "{:?}", got.mails());
    assert_eq!(got.wake, Some((NOW + 1) * 1000));
    assert_eq!(run.pass(NOW + 1, ok).mails().len(), 1);
}

/// `sp-a`, submitted at [`NOW`] and held for its issue's images, its item as `issue` lists it.
fn held_for_match(tip: &str, issue: Value) -> Run {
    let mut store = Store::default().with(
        Kind::Match,
        "sp-a",
        vec![event("Submit", "", "", "builder", NOW)],
    );
    store.rows.insert(
        "sp-a".into(),
        json!([{"bead_id": "sp-a", "repo": "spira", "tip": tip}]).to_string(),
    );
    store.issues.insert("sp-a".into(), issue.to_string());
    run(store)
}

fn filing() -> Vec<String> {
    ["work", "sp-a", "issue-match", "file", "--actor", "reconciler"]
        .map(String::from)
        .to_vec()
}

#[test_id(t3ncdkb)]
#[test]
fn a_tip_with_no_match_verdict_by_its_deadline_is_reported_once_naming_item_and_tip() {
    let tip = "a".repeat(40);
    let mut r = held_for_match(&tip, json!([{"id": "sp-a"}]));

    let early = r.pass(NOW + 119, ok);
    assert!(early.mails().is_empty() && early.stores().is_empty());
    assert_eq!(early.wake, Some((NOW + 120) * 1000));
    let unfiled = r.pass(NOW + 120, ok);
    assert_eq!(unfiled.stores(), [filing()]);
    assert!(unfiled.mails().is_empty(), "{:?}", unfiled.mails());

    let due = r.pass(NOW + 600, ok).mails();
    assert_eq!(due.len(), 1, "{due:?}");
    assert_eq!(due[0].mailbox, "concierge");
    assert!(due[0].subject.contains("sp-a"), "{}", due[0].subject);
    assert!(due[0].body.contains(&tip), "{}", due[0].body);
    let after = r.pass(NOW + 10_000, ok);
    assert!(after.mails().is_empty() && after.stores().is_empty());

    let moved = event("Submit", "", "", "builder", NOW + 20_000);
    r.store.history.get_mut("sp-a").unwrap().push(moved);
    assert!(r.pass(NOW + 20_001, ok).mails().is_empty());
    assert_eq!(r.pass(NOW + 20_600, ok).mails().len(), 1);
}

#[test_id(tkwg92j)]
#[test]
fn a_tip_that_could_not_be_checked_is_not_reported_as_having_no_verdict() {
    let tip = "a".repeat(40);
    let said = json!([{"id": "sp-a", "metadata": {"issue_match_verdict": format!("cannot-check {tip}")}}]);
    let mut r = held_for_match(&tip, said);
    let due = r.pass(NOW + 600, ok);
    assert!(due.mails().is_empty() && due.stores().is_empty());
}
