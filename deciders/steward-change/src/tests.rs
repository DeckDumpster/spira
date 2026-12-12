use super::*;
use decider::Asked as Answered;

const TIP: &str = "abcdef0123456789";

fn store(head: u64, moved: &[&str], flying: serde_json::Value, states: serde_json::Value) -> Facts {
    Facts {
        reads: [
            (
                HEAD.to_string(),
                serde_json::json!({ "seq": head, "keys": [] }).to_string(),
            ),
            (
                MOVED.to_string(),
                serde_json::json!({ "seq": head, "keys": moved }).to_string(),
            ),
            (FLYING.to_string(), flying.to_string()),
            (STATES.to_string(), states.to_string()),
        ]
        .into(),
        ..Facts::default()
    }
}

fn quiet(head: u64) -> Facts {
    store(head, &[], serde_json::json!([]), serde_json::json!([]))
}

fn turn(event: Event, carry: &Carry, facts: Result<&Facts, &str>, now_ms: u64) -> Decision<Carry> {
    turn_under(&Config::default(), event, carry, facts, now_ms)
}

fn turn_under(
    config: &Config,
    event: Event,
    carry: &Carry,
    facts: Result<&Facts, &str>,
    now_ms: u64,
) -> Decision<Carry> {
    Decide::default().decide(&Input {
        event: &event,
        now_ms,
        facts,
        delivered: &[],
        carried: carry,
        config,
    })
}

fn woke(carry: &Carry, facts: &Facts, now_ms: u64) -> Decision<Carry> {
    turn(Event::Woke, carry, Ok(facts), now_ms)
}

fn answered(name: &str, input: &str, outcome: Outcome) -> Event {
    Event::Answered {
        asked: Answered {
            name: name.into(),
            input: input.into(),
        },
        outcome,
    }
}

/// A turn answered by `snap`, with no grace for a failed read.
fn looked(snap: &Snapshot, carry: &Carry, now_ms: u64) -> Decision<Carry> {
    looked_under(&Config::default(), snap, carry, now_ms)
}

fn looked_under(config: &Config, snap: &Snapshot, carry: &Carry, now_ms: u64) -> Decision<Carry> {
    let body = serde_json::to_string(snap).unwrap();
    let facts = Facts::default();
    turn_under(
        config,
        answered(OBSERVE, "", Outcome::Succeeded(body)),
        carry,
        Ok(&facts),
        now_ms,
    )
}

fn item(id: &str) -> Item {
    Item {
        id: id.into(),
        tip: TIP.into(),
        base: "b".into(),
        repo: "r".into(),
        title: "do P1 thing".into(),
        priority: 1,
        due_ms: 1_000,
        ..Item::default()
    }
}

fn snap(items: Vec<Item>) -> Snapshot {
    Snapshot {
        items,
        ..Snapshot::default()
    }
}

fn carried(through: u64) -> Carry {
    Carry {
        through: Some(through),
        ..Carry::default()
    }
    .with_reads()
}

fn observe_input(d: &Decision<Carry>) -> String {
    d.effects
        .iter()
        .find_map(|e| match e {
            Effect::Probe(r) if r.name == OBSERVE => Some(r.input.clone()),
            _ => None,
        })
        .expect("the observe is asked")
}

fn asked(d: &Decision<Carry>) -> Asked {
    serde_json::from_str(&observe_input(d)).unwrap()
}

fn acts(d: &Decision<Carry>) -> Vec<(String, Action)> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Request(r) if r.name == ACT => {
                Some((r.key.clone(), serde_json::from_str(&r.input).unwrap()))
            }
            _ => None,
        })
        .collect()
}

fn published(d: &Decision<Carry>) -> Vec<Change> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Publish(c) => Some(c.clone()),
            _ => None,
        })
        .collect()
}

fn unjournaled(d: &Decision<Carry>) -> bool {
    d.effects.contains(&Effect::CarryUnjournaled)
}

#[test_id(ty0ajb5)]
#[test]
fn the_first_wake_reads_through_the_head_asks_about_each_in_flight_tip_and_journals_its_carry() {
    let flying = serde_json::json!([
        {"bead_id": "sp-a", "state": "SUBMITTED", "tip": TIP, "since": "100", "express": 0},
        {"bead_id": "sp-b", "state": "CERTIFIED", "tip": "", "since": 5, "express": "true"},
        {"bead_id": "sp-c", "state": "IN_DELIVERY", "tip": "c1", "express": true},
    ]);
    let d = woke(
        &Carry::default(),
        &store(42, &["ignored"], flying, serde_json::json!([])),
        0,
    );
    let ask = asked(&d);
    assert_eq!(
        ask.flying
            .iter()
            .map(|r| (r.bead_id.as_str(), r.since, r.express))
            .collect::<Vec<_>>(),
        [("sp-a", Some(100), false), ("sp-c", None, true)],
        "a row with no tip is not asked about"
    );
    assert!(ask.landed.is_empty());
    assert_eq!(d.carry.through, Some(42));
    assert!(d.carry.moved.is_empty(), "the first read is the head alone");
    assert_eq!(
        (d.carry.since.as_str(), d.carry.until.as_str()),
        ("42", "10042")
    );
    assert!(!unjournaled(&d), "the first carry is journaled");
    assert_eq!(d.next_wake_ms, None);
    let declared: Vec<String> = Decide::default()
        .declares()
        .iter()
        .map(|a| format!("{a:?}"))
        .collect();
    assert!(
        declared
            .iter()
            .any(|a| a.contains("/since") && a.contains("/until")),
        "{declared:?}"
    );
    assert!(declared
        .iter()
        .any(|a| a.contains("SUBMITTED,CERTIFIED,IN_DELIVERY")));
    assert!(declared.iter().any(|a| a.contains("/ids")));
}

#[test_id(thjtmsw)]
#[test]
fn what_moved_is_carried_unjournaled_to_have_its_state_read_at_once() {
    let flying = serde_json::json!([{"bead_id": "sp-f", "state": "SUBMITTED", "tip": "t"}]);
    let mut carry = carried(10);
    carry.owing = vec!["sp-o".into()];
    let carry = carry.with_reads();
    let d = woke(
        &carry,
        &store(20, &["sp-m", "sp-f"], flying, serde_json::json!([])),
        7_000,
    );
    assert_eq!(
        d.carry.moved,
        ["sp-m"],
        "an in-flight id is read as in flight"
    );
    assert_eq!(d.carry.ids, "sp-m,sp-o");
    assert_eq!((d.carry.through, d.carry.since.as_str()), (Some(20), "20"));
    assert!(unjournaled(&d), "a moved head alone is not journaled");
    assert_eq!(d.next_wake_ms, Some(7_000));
}

#[test_id(t5s0fek)]
#[test]
fn a_landed_row_among_the_ids_read_is_asked_about_and_the_rest_are_done_with() {
    let mut carry = carried(20);
    carry.moved = vec!["sp-l".into(), "sp-r".into()];
    let carry = carry.with_reads();
    let states = serde_json::json!([
        {"bead_id": "sp-l", "state": "LANDED", "tip": TIP},
        {"bead_id": "sp-r", "state": "READY"},
        {"bead_id": "sp-x", "state": "LANDED"},
    ]);
    let d = woke(&carry, &store(20, &[], serde_json::json!([]), states), 0);
    assert_eq!(
        asked(&d)
            .landed
            .iter()
            .map(|r| r.bead_id.as_str())
            .collect::<Vec<_>>(),
        ["sp-l"],
        "only an id it asked about, and only a landed one"
    );
    assert!(d.carry.moved.is_empty() && d.carry.ids.is_empty());
    assert_eq!(d.next_wake_ms, None);
}

#[test_id(tv89fc7)]
#[test]
fn a_submitted_tip_with_no_pass_or_verdict_is_dispatched_under_a_key_naming_item_and_tip() {
    let d = looked(&snap(vec![item("a")]), &carried(7), 0);
    let acts = acts(&d);
    assert_eq!(acts.len(), 1);
    assert_eq!(acts[0].0, format!("steward-change:pass:a:{TIP}"));
    assert_eq!(acts[0].1, Action::Dispatch(item("a")));
    assert_eq!(
        d.next_wake_ms,
        Some(1_000),
        "it wakes at the pass's deadline"
    );
}

#[test_id(tcedrbo)]
#[test]
fn a_tip_with_a_pass_filed_or_a_verdict_or_an_express_item_is_owed_nothing() {
    let mut filed = item("a");
    filed.pass = Some("p".into());
    let mut judged = item("b");
    judged.judged = true;
    let mut express = item("c");
    express.express = true;
    let d = looked(
        &snap(vec![filed, judged, express, item("d")]),
        &carried(7),
        0,
    );
    assert_eq!(
        acts(&d).iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(),
        [format!("steward-change:pass:d:{TIP}")]
    );
}

#[test_id(t55sbi4)]
#[test]
fn a_landed_item_is_recorded_and_owed_journaled_until_it_is() {
    let mut landed = item("a");
    landed.landed = true;
    landed.express = true;
    let d = looked(&snap(vec![landed.clone()]), &carried(7), 0);
    assert_eq!(
        acts(&d),
        vec![(
            format!("steward-change:landed:a:{TIP}"),
            Action::Landed(landed.clone())
        )]
    );
    assert_eq!(d.carry.owing, ["a"]);
    assert_eq!(d.carry.ids, "a");
    assert!(!unjournaled(&d), "what is owed is journaled");
    landed.recorded = true;
    let d = looked(&snap(vec![landed]), &d.carry, 0);
    assert!(acts(&d).is_empty() && d.carry.owing.is_empty());
}

#[test_id(tzfgpe5)]
#[test]
fn a_landed_item_read_after_it_lands_is_owed_a_pass() {
    let mut landed = item("a");
    landed.landed = true;
    landed.express = true;
    landed.read_after = true;
    landed.recorded = true;
    let d = looked(&snap(vec![landed.clone()]), &carried(7), 0);
    assert_eq!(acts(&d)[0].1, Action::Dispatch(landed));
    assert_eq!(d.carry.owing, ["a"]);
}

#[test_id(t6c09aa)]
#[test]
fn a_tip_past_its_deadline_with_no_verdict_is_held_overdue_with_the_priority_word_masked() {
    let d = looked(&snap(vec![item("a")]), &carried(7), 1_000);
    let set = &published(&d)[0].set;
    let line = &set["a"].text;
    assert!(
        line.contains("OVERDUE") && line.contains("do P- thing"),
        "{line}"
    );
    assert!(line.contains("none filed"));
    assert_eq!(d.next_wake_ms, None);
    let inside = looked(&snap(vec![item("a")]), &carried(7), 999);
    assert!(published(&inside).is_empty() && inside.carry.watch.held.is_empty());
}

#[test_id(thwarxu)]
#[test]
fn a_judged_tip_past_its_deadline_is_not_held_and_its_condition_clears() {
    let held = looked(&snap(vec![item("a")]), &carried(7), 1_000).carry;
    let mut judged = item("a");
    judged.judged = true;
    let d = looked(&snap(vec![judged]), &held, 5_000);
    assert!(d.carry.watch.held.is_empty());
    assert_eq!(published(&d)[0].clear, ["a"]);
}

#[test_id(t5qa3sp)]
#[test]
fn an_unreadable_in_flight_tip_is_held_once_its_deadline_passes_and_stays_owing_before() {
    let mut s = snap(vec![]);
    s.unreadable = vec!["u".into()];
    s.blind = vec![Blind {
        id: "u".into(),
        tip: "t".into(),
        due_ms: 500,
        error: "refused".into(),
    }];
    let grace = Config { grace_ms: 1_000 };
    let early = looked_under(&grace, &s, &carried(7), 100);
    assert!(published(&early).is_empty());
    assert_eq!(early.carry.owing, ["u"]);
    assert_eq!(early.next_wake_ms, Some(1_100));
    let due = looked_under(&grace, &s, &early.carry, 500);
    assert!(published(&due).is_empty(), "the grace still runs");
    assert_eq!(due.next_wake_ms, Some(1_100));
    let late = looked_under(&grace, &s, &due.carry, 1_100);
    assert!(late.carry.watch.held[0].line.contains("could not be read"));
    assert_eq!(published(&late).len(), 1);
    let kept = looked_under(&grace, &s, &late.carry, 1_200);
    assert_eq!(kept.carry.watch.held.len(), 1);
    assert!(kept.carry.owing.is_empty());
}

#[test_id(t3y8354)]
#[test]
fn an_unreadable_tips_line_quotes_the_read_error_and_says_the_verdict_owed_is_unknown() {
    let s: Snapshot = serde_json::from_value(serde_json::json!({
        "unreadable": ["u"],
        "blind": [{"id": "u", "tip": "t", "due_ms": 500, "error": "dial 3307:\n refused P1"}],
    }))
    .unwrap();
    let late = looked(&s, &carried(7), 500);
    let line = &late.carry.watch.held[0].line;
    assert!(line.contains("dial 3307: refused P-"), "{line}");
    assert!(line.contains("tip t could not be read"), "{line}");
    assert!(line.contains("owes a steward verdict is not known"), "{line}");
    assert!(
        !line.contains("OVERDUE") && !line.contains("out of landing"),
        "{line}"
    );
}

#[test_id(t7g38hg)]
#[test]
fn the_tips_not_selected_are_carried_and_asked_with_again() {
    let mut s = snap(vec![]);
    s.unselected = vec!["a t".into()];
    let d = looked(&s, &carried(7), 0);
    assert_eq!(d.carry.unselected, s.unselected);
    assert!(unjournaled(&d), "an unselected pair alone is not journaled");
    let again = woke(&d.carry, &quiet(7), 0);
    assert_eq!(asked(&again).unselected, s.unselected);
}

#[test_id(t0koxab)]
#[test]
fn an_observe_that_failed_has_its_landed_rows_read_again_a_cadence_later() {
    let ask = Asked {
        landed: vec![Row {
            bead_id: "sp-l".into(),
            state: "LANDED".into(),
            ..Row::default()
        }],
        ..Asked::default()
    };
    let input = serde_json::to_string(&ask).unwrap();
    let facts = Facts::default();
    for outcome in [
        Outcome::Failed("down".into()),
        Outcome::TimedOut {
            lost_at_restart: false,
        },
    ] {
        let d = turn(
            answered(OBSERVE, &input, outcome),
            &carried(7),
            Ok(&facts),
            1_000,
        );
        assert_eq!(d.carry.moved, ["sp-l"]);
        assert_eq!(d.carry.ids, "sp-l");
        assert_eq!(d.next_wake_ms, None);
        assert!(acts(&d).is_empty());
    }
}

#[test_id(tmmd1xh)]
#[test]
fn facts_the_scheduler_could_not_fetch_change_nothing_but_the_reads_and_wake_a_cadence_later() {
    let journaled_before = Carry {
        through: Some(9),
        owing: vec!["sp-o".into()],
        ..Carry::default()
    };
    let d = turn(Event::Woke, &journaled_before, Err("store down"), 2_000);
    assert!(
        d.effects.iter().all(|e| *e == Effect::CarryUnjournaled),
        "{:?}",
        d.effects
    );
    assert_eq!(
        (d.carry.since.as_str(), d.carry.ids.as_str()),
        ("9", "sp-o")
    );
    assert_eq!(d.next_wake_ms, None);
    let mut broken = quiet(3);
    broken.reads.insert(FLYING.into(), "not json".into());
    let d = woke(&carried(3), &broken, 2_000);
    assert_eq!(d.next_wake_ms, None);
    assert!(d.effects.is_empty());
}

#[test_id(tww8vda)]
#[test]
fn a_publish_lost_at_restart_is_said_again_for_what_is_still_held() {
    let d = looked(&snap(vec![item("a")]), &carried(7), 1_000);
    let lost = serde_json::to_string(&published(&d)[0]).unwrap();
    let facts = Facts::default();
    let again = turn(
        answered(
            PUBLISH,
            &lost,
            Outcome::TimedOut {
                lost_at_restart: true,
            },
        ),
        &d.carry,
        Ok(&facts),
        1_001,
    );
    assert_eq!(published(&again)[0].set.keys().collect::<Vec<_>>(), ["a"]);
    assert_eq!(again.carry, d.carry);
}

#[test_id(tfuw2ix)]
#[test]
fn the_observe_is_asked_with_what_the_row_published_and_an_unparsable_answer_changes_nothing() {
    let held = looked(&snap(vec![item("a")]), &carried(7), 1_000).carry;
    let input = observe_input(&woke(&held, &quiet(7), 0));
    let watch: conditions::Carried<serde_json::Value> = serde_json::from_str(&input).unwrap();
    assert_eq!(watch.prefix, "watch/steward-change");
    assert!(watch.published["a"].is_object());
    let facts = Facts::default();
    let d = turn(
        answered(OBSERVE, "", Outcome::Succeeded("nope".into())),
        &held,
        Ok(&facts),
        2_000,
    );
    assert_eq!(
        (d.effects.len(), &d.carry, d.next_wake_ms),
        (0, &held, None)
    );
}

#[test_id(t6w6w29)]
#[test]
fn a_turn_that_reads_nothing_inside_the_grace_keeps_the_wake_at_its_end() {
    let grace = Config { grace_ms: 1_000 };
    let carry = Carry {
        unread_since: [("u t".to_string(), 100)].into(),
        ..carried(7)
    };
    let facts = Facts::default();
    let failed = |now| {
        let event = answered(OBSERVE, "", Outcome::Failed("down".into()));
        turn_under(&grace, event, &carry, Ok(&facts), now)
    };
    let unfetched = |now| turn_under(&grace, Event::Woke, &carry, Err("store down"), now);
    for read_nothing in [&failed as &dyn Fn(u64) -> _, &unfetched] {
        assert_eq!(read_nothing(500).next_wake_ms, Some(1_100));
        assert!(published(&read_nothing(500)).is_empty());
        assert_eq!(read_nothing(1_100).next_wake_ms, None, "never re-armed once past");
    }
}
