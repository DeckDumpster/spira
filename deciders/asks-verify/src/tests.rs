use decider::Facts;
use serde_json::json;

use super::*;

const NOW: u64 = 1_000;
const CADENCE_MS: u64 = 900_000;

fn config() -> Config {
    Config {
        gap_ms: CADENCE_MS,
        label: "ask".into(),
        timeout_secs: 7,
    }
}

fn turn(carried: &Carry, event: &Event, facts: Result<&Facts, &str>) -> Decision<Carry> {
    Decide::labelled("ask").decide(&Input {
        event,
        now_ms: NOW,
        facts,
        delivered: &[],
        carried,
        config: &config(),
    })
}

fn listing(rows: serde_json::Value) -> Facts {
    Facts {
        reads: [(ASKS.to_string(), rows.to_string())].into(),
        ..Facts::default()
    }
}

fn row(id: &str, works: &[&str], cmd: &str) -> serde_json::Value {
    let mut labels = vec!["ask".to_string()];
    labels.extend(works.iter().map(|w| format!("work-bead:{w}")));
    json!({"id": id, "issue_type": "task", "labels": labels, "description": format!("VERIFY: {cmd}")})
}

fn woke(carried: &Carry, rows: serde_json::Value) -> Decision<Carry> {
    turn(carried, &Event::Woke, Ok(&listing(rows)))
}

fn ask(id: &str, works: &[&str], cmd: &str) -> AskRow {
    AskRow {
        id: id.into(),
        works: works.iter().map(|w| w.to_string()).collect(),
        cmd: cmd.into(),
    }
}

fn carry(phases: &[(&str, Phase)]) -> Carry {
    Carry {
        asks: phases.iter().map(|(i, p)| (i.to_string(), *p)).collect(),
        ..Carry::default()
    }
}

fn answer(name: &str, input: &Job, outcome: Outcome) -> Event {
    Event::Answered {
        asked: Asked {
            name: name.into(),
            input: serde_json::to_string(input).unwrap(),
        },
        outcome,
    }
}

fn check_job(id: &str) -> Job {
    Job {
        id: id.into(),
        cmd: "x".into(),
        timeout_secs: 7,
        ..Job::default()
    }
}

fn checked(carried: &Carry, id: &str, rc: i32) -> Decision<Carry> {
    let body = json!({"id": id, "rc": rc, "output": "out"}).to_string();
    turn(
        carried,
        &answer(CHECK, &check_job(id), Outcome::Succeeded(body)),
        Ok(&Facts::default()),
    )
}

fn answered(carried: &Carry, name: &str, id: &str, work: &str, outcome: Outcome) -> Decision<Carry> {
    let job = Job {
        id: id.into(),
        work: work.into(),
        ..Job::default()
    };
    turn(carried, &answer(name, &job, outcome), Ok(&Facts::default()))
}

fn requested(d: &Decision<Carry>) -> Vec<(&str, &str)> {
    d.effects
        .iter()
        .map(|e| match e {
            Effect::Request(r) | Effect::Probe(r) => (r.name.as_str(), r.key.as_str()),
            other => panic!("{other:?}"),
        })
        .collect()
}

fn job_of(effect: &Effect) -> Job {
    match effect {
        Effect::Request(r) | Effect::Probe(r) => serde_json::from_str(&r.input).unwrap(),
        other => panic!("{other:?}"),
    }
}

#[test_id(tyilc3n)]
#[test]
fn a_wake_declares_the_open_asks_under_the_configured_label() {
    let asks = Decide::labelled("ask").declares().to_vec();
    assert_eq!(
        asks,
        [Ask::read(
            ASKS,
            ["content", "list", "--limit", "0", "--json", "--label-any", "ask"]
                .map(Arg::text)
                .to_vec()
        )]
    );
}

#[test_id(tdgbrey)]
#[test]
fn a_listed_ask_is_checked_with_one_unjournaled_probe_under_the_configured_timeout() {
    let d = woke(&Carry::default(), json!([row("a1", &["w1"], "true")]));
    assert_eq!(d.carry.asks["a1"], Phase::Checking);
    assert_eq!(d.carry.checks["a1"], ask("a1", &["w1"], "true"));
    let [Effect::Probe(p)] = &d.effects[..] else {
        panic!("{:?}", d.effects)
    };
    assert_eq!((p.name.as_str(), p.deadline_ms), (CHECK, 7_000));
    assert!(p.key.starts_with("a1/") && p.key.ends_with("/1000"), "{}", p.key);
    assert_eq!(job_of(&d.effects[0]).timeout_secs, 7);
    assert_eq!(d.next_wake_ms, None);
}

#[test_id(t4fbjbm)]
#[test]
fn an_unset_or_unreadable_timeout_is_two_minutes() {
    let configured = |value: &str| {
        let key = "SPIRA_VERIFY_TIMEOUT";
        Decide::configure(&Values::of([
            (CADENCE_KEY, "900"),
            (LABEL_KEY, "ask"),
            (key, value),
        ]))
        .unwrap()
    };
    assert_eq!(configured("7").timeout_secs, 7);
    assert_eq!(configured("soon").timeout_secs, 120);
    let unset = Decide::configure(&Values::of([(CADENCE_KEY, "900"), (LABEL_KEY, "ask")])).unwrap();
    assert_eq!(unset.timeout_secs, 120);
    assert_eq!(unset.gap_ms, CADENCE_MS);
}

#[test_id(tahtcpq)]
#[test]
fn a_wake_with_no_listing_or_an_unreadable_one_changes_nothing() {
    let held = carry(&[("a", Phase::StillOpen)]);
    for facts in [Err("the store is down"), Ok(&Facts::default())] {
        let d = turn(&held, &Event::Woke, facts);
        assert_eq!((d.carry, d.effects), (held.clone(), vec![]));
    }
    let junk = Facts {
        reads: [(ASKS.to_string(), "not json".to_string())].into(),
        ..Facts::default()
    };
    let d = turn(&held, &Event::Woke, Ok(&junk));
    assert_eq!((d.carry, d.effects), (held, vec![]));
}

#[test_id(tqxhgcn)]
#[test]
fn an_ask_already_satisfied_or_closed_is_not_checked_again() {
    let held = carry(&[("s", Phase::Satisfied), ("c", Phase::Closed)]);
    let d = woke(&held, json!([row("s", &[], "x"), row("c", &[], "x")]));
    assert!(d.effects.is_empty());
    assert_eq!(d.carry.asks, held.asks);
}

#[test_id(tz73fxf)]
#[test]
fn an_ask_still_open_is_checked_again_without_a_state_change() {
    let held = carry(&[("a", Phase::StillOpen), ("b", Phase::Checking)]);
    let d = woke(&held, json!([row("a", &[], "x"), row("b", &[], "y")]));
    assert_eq!(requested(&d).iter().map(|r| r.0).collect::<Vec<_>>(), [CHECK, CHECK]);
    assert_eq!(d.carry.asks, held.asks);
}

#[test_id(tzzjygo)]
#[test]
fn an_ask_the_store_no_longer_lists_is_forgotten_unless_it_is_satisfied_or_closed() {
    let held = carry(&[("gone", Phase::StillOpen), ("sat", Phase::Satisfied), ("cl", Phase::Closed)]);
    let d = woke(&held, json!([]));
    assert!(!d.carry.asks.contains_key("gone"));
    assert!(d.carry.asks.contains_key("sat") && d.carry.asks.contains_key("cl"));
}

#[test_id(t1u4bb3)]
#[test]
fn a_mislabelled_epic_is_held_as_a_condition_until_it_loses_the_label() {
    let epic = json!({"id": "e1", "issue_type": "epic", "labels": ["ask"], "title": "T"});
    let d = woke(&Carry::default(), json!([epic]));
    let [Effect::Publish(change)] = &d.effects[..] else {
        panic!("{:?}", d.effects)
    };
    assert_eq!((change.prefix.as_str(), change.set.keys().map(String::as_str).collect::<Vec<_>>()), ("watch/asks.verify", vec!["e1"]));
    assert!(change.set["e1"].text.contains("MISLABELLED e1 (epic) — T"));
    let gone = woke(&d.carry, json!([]));
    let [Effect::Publish(cleared)] = &gone.effects[..] else {
        panic!("{:?}", gone.effects)
    };
    assert_eq!(cleared.clear, ["e1"]);
}

#[test_id(tts8w2t)]
#[test]
fn a_check_that_passes_satisfies_the_ask_and_asks_for_the_close_quoting_its_command() {
    let mut held = carry(&[("a", Phase::Checking)]);
    held.checks.insert("a".into(), ask("a", &["w"], "make ok"));
    let d = checked(&held, "a", 0);
    assert_eq!(d.carry.asks["a"], Phase::Satisfied);
    assert_eq!(requested(&d), [(CLOSE, "a/close")]);
    assert!(matches!(&d.effects[0], Effect::Request(r) if r.deadline_ms == 15_000));
    assert_eq!(job_of(&d.effects[0]).reason, close_reason("make ok", "out"));
}

#[test_id(twuefia)]
#[test]
fn a_check_that_fails_leaves_the_ask_open_and_is_asked_again_a_cadence_later() {
    let d = checked(&carry(&[("a", Phase::Checking)]), "a", 1);
    assert_eq!(d.carry.asks["a"], Phase::StillOpen);
    assert!(d.effects.is_empty());
    assert_eq!(d.next_wake_ms, Some(NOW + CADENCE_MS));
    let again = checked(&carry(&[("a", Phase::StillOpen)]), "a", 2);
    assert_eq!(again.carry.asks["a"], Phase::StillOpen);
    assert_eq!(again.next_wake_ms, Some(NOW + CADENCE_MS));
}

#[test_id(tnmvv2f)]
#[test]
fn a_check_that_times_out_leaves_the_ask_open_and_is_asked_again_a_cadence_later() {
    let held = carry(&[("a", Phase::Checking)]);
    let timed_out = Outcome::TimedOut { lost_at_restart: false };
    let d = turn(&held, &answer(CHECK, &check_job("a"), timed_out), Ok(&Facts::default()));
    assert_eq!((d.carry.clone(), d.effects.len()), (held.clone(), 0));
    assert_eq!(d.next_wake_ms, Some(NOW + CADENCE_MS));
    let ran_out = json!({"id": "a", "rc": 124, "output": "bounded"}).to_string();
    let d = turn(&held, &answer(CHECK, &check_job("a"), Outcome::Succeeded(ran_out)), Ok(&Facts::default()));
    assert_eq!(d.carry.asks["a"], Phase::StillOpen);
    assert!(d.effects.is_empty());
}

#[test_id(t6sfdds)]
#[test]
fn a_check_lost_at_a_restart_changes_nothing_and_arms_no_wake() {
    let held = carry(&[("a", Phase::Checking)]);
    let lost = Outcome::TimedOut { lost_at_restart: true };
    let d = turn(&held, &answer(CHECK, &check_job("a"), lost), Ok(&Facts::default()));
    assert_eq!((d.carry, d.effects, d.next_wake_ms), (held, vec![], None));
}

#[test_id(tywklaa)]
#[test]
fn a_check_answer_for_an_ask_that_is_not_being_checked_changes_nothing() {
    let held = carry(&[("a", Phase::Closed)]);
    let d = checked(&held, "a", 0);
    assert_eq!((d.carry, d.effects), (held, vec![]));
}

#[test_id(t4g86sn)]
#[test]
fn a_failed_or_unreadable_check_answer_changes_nothing() {
    let held = carry(&[("a", Phase::Satisfied)]);
    let failed = answer(CHECK, &check_job("a"), Outcome::Failed("no bash".into()));
    let d = turn(&held, &failed, Ok(&Facts::default()));
    assert_eq!((d.carry, d.effects), (held.clone(), vec![]));
    let junk = answer(CHECK, &check_job("a"), Outcome::Succeeded("not json".into()));
    let d = turn(&held, &junk, Ok(&Facts::default()));
    assert_eq!((d.carry, d.effects), (held, vec![]));
}

#[test_id(tihsurl)]
#[test]
fn a_close_reads_the_states_of_the_work_beads_the_ask_names_before_it_withdraws() {
    let mut held = carry(&[("a", Phase::Satisfied)]);
    held.checks.insert("a".into(), ask("a", &["w1", "w2"], "x"));
    let d = answered(&held, CLOSE, "a", "", Outcome::Succeeded("a".into()));
    assert_eq!(d.carry.asks["a"], Phase::Closed);
    let [Effect::Probe(p)] = &d.effects[..] else {
        panic!("{:?}", d.effects)
    };
    assert_eq!(p.name, STORE_CALL);
    assert_eq!(decider::store_argv(&p.input), Some(vec!["list".into(), "--ids".into(), "w1,w2".into()]));
}

fn states(held: &Carry, rows: serde_json::Value) -> Decision<Carry> {
    let read = Request::store_call("k", &["list", "--ids", "w1,w2"], 1);
    turn(
        held,
        &Event::Answered {
            asked: Asked {
                name: STORE_CALL.into(),
                input: read.input,
            },
            outcome: Outcome::Succeeded(rows.to_string()),
        },
        Ok(&Facts::default()),
    )
}

fn closed_over(works: &[&str]) -> Carry {
    let mut held = carry(&[("a", Phase::Closed)]);
    held.checks.insert("a".into(), ask("a", works, "x"));
    held
}

#[test_id(t8m2qdg)]
#[test]
fn the_ask_is_withdrawn_from_each_work_bead_that_is_not_past_the_builder() {
    let d = states(
        &closed_over(&["w1", "w2"]),
        json!([{"bead_id": "w1", "state": "WORKING"}, {"bead_id": "w2", "state": "LANDED"}]),
    );
    assert_eq!(requested(&d), [(WITHDRAW, "w1/withdraw/a")]);
    assert_eq!(job_of(&d.effects[0]).work, "w1");
    assert_eq!(d.carry.asks["a"], Phase::Withdrawn);
    let unknown = states(&closed_over(&["w1", "w2"]), json!([]));
    assert_eq!(requested(&unknown), [(WITHDRAW, "w1/withdraw/a"), (WITHDRAW, "w2/withdraw/a")]);
}

#[test_id(tpt0ur8)]
#[test]
fn an_ask_whose_work_beads_are_all_past_the_builder_is_forgotten_with_no_withdraw() {
    let d = states(
        &closed_over(&["w1", "w2"]),
        json!([{"bead_id": "w1", "state": "DONE"}, {"bead_id": "w2", "state": "DROPPED"}]),
    );
    assert!(d.effects.is_empty() && d.carry.asks.is_empty() && d.carry.checks.is_empty());
}

#[test_id(tb28n30)]
#[test]
fn work_states_that_cannot_be_read_withdraw_from_every_work_bead() {
    let read = Request::store_call("k", &["list", "--ids", "w1,w2"], 1);
    for outcome in [Outcome::Failed("down".into()), Outcome::TimedOut { lost_at_restart: false }] {
        let asked = Asked { name: STORE_CALL.into(), input: read.input.clone() };
        let d = turn(&closed_over(&["w1", "w2"]), &Event::Answered { asked, outcome }, Ok(&Facts::default()));
        assert_eq!(requested(&d).len(), 2);
    }
    let asked = Asked { name: STORE_CALL.into(), input: read.input };
    let lost = Event::Answered { asked, outcome: Outcome::TimedOut { lost_at_restart: true } };
    let d = turn(&closed_over(&["w1", "w2"]), &lost, Ok(&Facts::default()));
    assert!(matches!(&d.effects[..], [Effect::Probe(p)] if p.name == STORE_CALL));
}

#[test_id(twbnc7z)]
#[test]
fn work_states_read_for_an_ask_not_closed_change_nothing() {
    let mut held = closed_over(&["w1", "w2"]);
    held.asks.insert("a".into(), Phase::Satisfied);
    let d = states(&held, json!([]));
    assert_eq!((d.carry, d.effects), (held, vec![]));
}

#[test_id(t9fiato)]
#[test]
fn a_close_with_no_work_bead_to_withdraw_from_forgets_the_ask() {
    let mut held = carry(&[("a", Phase::Satisfied)]);
    held.checks.insert("a".into(), ask("a", &[], "x"));
    let d = answered(&held, CLOSE, "a", "", Outcome::Succeeded("a".into()));
    assert!(d.effects.is_empty() && d.carry.asks.is_empty() && d.carry.checks.is_empty());
}

#[test_id(tqp7muf)]
#[test]
fn a_failed_close_reopens_the_ask_and_a_close_out_of_turn_changes_nothing() {
    let d = answered(&carry(&[("a", Phase::Satisfied)]), CLOSE, "a", "", Outcome::Failed("a: no".into()));
    assert_eq!(d.carry.asks["a"], Phase::StillOpen);
    assert!(d.effects.is_empty());
    let early = carry(&[("a", Phase::Checking)]);
    let d = answered(&early, CLOSE, "a", "", Outcome::Succeeded("a".into()));
    assert_eq!((d.carry, d.effects), (early, vec![]));
}

#[test_id(tyv3viz)]
#[test]
fn a_close_lost_at_a_restart_is_asked_again_as_it_was() {
    let lost = Outcome::TimedOut { lost_at_restart: true };
    let d = answered(&carry(&[("a", Phase::Satisfied)]), CLOSE, "a", "", lost);
    assert_eq!(requested(&d), [(CLOSE, "a/close")]);
}

#[test_id(taa5aby)]
#[test]
fn a_withdraw_after_the_states_were_read_forgets_the_ask_and_one_before_the_close_changes_nothing() {
    let mut held = carry(&[("a", Phase::Withdrawn)]);
    held.checks.insert("a".into(), ask("a", &["w"], "x"));
    let d = answered(&held, WITHDRAW, "a", "w", Outcome::Succeeded("a/w".into()));
    assert!(d.carry.asks.is_empty() && d.carry.checks.is_empty());
    let failed = answered(&held, WITHDRAW, "a", "w", Outcome::Failed("a/w: no".into()));
    assert!(failed.carry.asks.is_empty());
    let early = carry(&[("a", Phase::Satisfied)]);
    let d = answered(&early, WITHDRAW, "a", "w", Outcome::Succeeded("a/w".into()));
    assert_eq!((d.carry, d.effects), (early, vec![]));
}

#[test_id(t8dd02d)]
#[test]
fn a_withdraw_lost_at_a_restart_is_asked_again_as_it_was() {
    let lost = Outcome::TimedOut { lost_at_restart: true };
    let d = answered(&carry(&[("a", Phase::Withdrawn)]), WITHDRAW, "a", "w", lost);
    assert_eq!(requested(&d), [(WITHDRAW, "w/withdraw/a")]);
}

#[test_id(ttd5m2n)]
#[test]
fn a_foreign_answer_and_a_heard_event_change_nothing() {
    let held = carry(&[("a", Phase::Checking)]);
    let d = answered(&held, "other", "a", "", Outcome::Succeeded(String::new()));
    assert_eq!((d.carry, d.effects), (held.clone(), vec![]));
    let heard = Event::Heard { tag: "x".into(), body: String::new() };
    let d = turn(&held, &heard, Ok(&Facts::default()));
    assert_eq!((d.carry, d.effects, d.next_wake_ms), (held, vec![], None));
}

#[test_id(tvyi951)]
#[test]
fn the_close_reason_cuts_the_evidence_at_400_bytes_on_a_char_boundary() {
    let r = close_reason("c", &"é".repeat(300));
    assert_eq!(r.split("Evidence: ").nth(1).unwrap().len(), 400);
    assert!(close_reason("c", "short").ends_with("Evidence: short"));
    assert!(close_reason("cmd x", "").contains("cmd x → exit 0"));
}

#[test_id(tb8ojtt)]
#[test]
fn the_verify_command_is_the_first_nonempty_verify_line() {
    assert_eq!(verify_cmd("text\n  VERIFY: git log\nVERIFY: other"), Some("git log".into()));
    assert_eq!(verify_cmd("VERIFY:   \nVERIFY: ok"), Some("ok".into()));
    assert_eq!(verify_cmd("no check here"), None);
}

#[test_id(tipgy1n)]
#[test]
fn listed_rows_split_into_checkable_asks_and_mislabelled_epics() {
    let doc = json!([
        {"id":"a1","issue_type":"task","labels":["ask","work-bead:w1","work-bead:"],"description":"VERIFY: true"},
        {"id":"a2","issue_type":"task","labels":["ask"],"description":"no verify"},
        {"id":"a3","issue_type":"task","labels":["other"],"description":"VERIFY: true"},
        {"id":"e1","issue_type":"epic","labels":["ask"],"title":"An epic","description":"VERIFY: true"},
    ]);
    let (asks, bogus) = parse_rows(&doc, "ask");
    assert_eq!(asks, [ask("a1", &["w1"], "true")]);
    assert_eq!(bogus, [("e1".into(), "epic".into(), "An epic".into())]);
    assert_eq!(parse_rows(&json!({"issues": doc}), "ask").0.len(), 1);
    assert!(parse_rows(&json!("x"), "ask").0.is_empty());
}
