use super::*;
use decider::Asked as Answered;

fn store(head: u64, moved: &[&str], states: serde_json::Value) -> Facts {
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
            (STATES.to_string(), states.to_string()),
        ]
        .into(),
        ..Facts::default()
    }
}

fn turn(event: Event, carry: &Carry, facts: Result<&Facts, &str>, now_ms: u64) -> Decision<Carry> {
    Decide::default().decide(&Input {
        event: &event,
        now_ms,
        facts,
        delivered: &[],
        carried: carry,
        config: &Config,
    })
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

fn looked(snap: &Snapshot, carry: &Carry) -> Decision<Carry> {
    let body = serde_json::to_string(snap).unwrap();
    turn(
        answered(OBSERVE, "", Outcome::Succeeded(body)),
        carry,
        Ok(&Facts::default()),
        1_000,
    )
}

fn landed_row(id: &str) -> serde_json::Value {
    serde_json::json!({ "bead_id": id, "state": "LANDED", "tip": "abc123" })
}

/// A carry whose read names `ids`, as the turn after the store moved them has it.
fn carrying(ids: &[&str]) -> Carry {
    Carry {
        through: Some(5),
        moved: ids.iter().map(|s| s.to_string()).collect(),
        ..Carry::default()
    }
    .with_reads()
}

fn asked_of(d: &Decision<Carry>) -> Vec<Asked> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Probe(r) if r.name == OBSERVE => serde_json::from_str(&r.input).ok(),
            _ => None,
        })
        .collect()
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

fn amendment(key: &str, text: Option<&str>) -> Amendment {
    Amendment {
        kind: "pointer".into(),
        key: key.into(),
        subject: key.into(),
        why: "w".into(),
        text: text.map(str::to_string),
        covers: vec![],
    }
}

fn pass(amendments: Vec<Amendment>, judge: &[&str]) -> Pass {
    Pass {
        repo: "r".into(),
        head: "h1".into(),
        items: vec!["sp-a".into()],
        amendments,
        judge: judge.iter().map(|s| s.to_string()).collect(),
        ..Pass::default()
    }
}

#[test_id(tpb4s7e)]
#[test]
fn a_landed_row_is_put_to_the_observe_and_a_row_in_any_other_state_is_not() {
    let facts = store(
        9,
        &[],
        serde_json::json!([landed_row("sp-a"), {"bead_id": "sp-b", "state": "SUBMITTED"}]),
    );
    let d = turn(Event::Woke, &carrying(&["sp-a", "sp-b"]), Ok(&facts), 1_000);
    let asked = asked_of(&d);
    assert_eq!(asked.len(), 1);
    assert_eq!(
        asked[0].landed.iter().map(|r| r.bead_id.as_str()).collect::<Vec<_>>(),
        ["sp-a"]
    );
    assert!(d.carry.observing);
    assert!(acts(&d).is_empty(), "a turn that only read the landing writes nothing");
}

#[test_id(tg6hv2c)]
#[test]
fn landings_that_arrive_while_a_pass_runs_go_out_as_one_pass_when_it_answers() {
    let first = store(9, &[], serde_json::json!([landed_row("sp-a")]));
    let one = turn(Event::Woke, &carrying(&["sp-a"]), Ok(&first), 1_000);
    let second = store(10, &[], serde_json::json!([landed_row("sp-b")]));
    let two = turn(
        Event::Woke,
        &Carry { moved: vec!["sp-b".into()], ..one.carry.clone() }.with_reads(),
        Ok(&second),
        2_000,
    );
    assert!(asked_of(&two).is_empty(), "no second pass while the first runs");
    let third = store(11, &[], serde_json::json!([landed_row("sp-c")]));
    let three = turn(
        Event::Woke,
        &Carry { moved: vec!["sp-c".into()], ..two.carry.clone() }.with_reads(),
        Ok(&third),
        3_000,
    );
    assert!(asked_of(&three).is_empty());
    let done = looked(&Snapshot::default(), &three.carry);
    let asked = asked_of(&done);
    assert_eq!(asked.len(), 1, "one pass over what waited");
    let ids: Vec<&str> = asked[0].landed.iter().map(|r| r.bead_id.as_str()).collect();
    assert_eq!(ids, ["sp-b", "sp-c"]);
    assert!(done.carry.observing && done.carry.waiting.is_empty());
}

#[test_id(tw3x9ka)]
#[test]
fn each_amendment_with_text_is_one_ask_keyed_by_the_amendment_and_one_without_goes_to_a_session() {
    let p = pass(
        vec![amendment("pointer:a", Some("t")), amendment("pointer:b", None)],
        &[],
    );
    let d = looked(&Snapshot { passes: vec![p], ..Snapshot::default() }, &carrying(&[]));
    let keys: Vec<String> = acts(&d).into_iter().map(|(k, _)| k).collect();
    assert_eq!(
        keys,
        [
            "steward-upkeep:amend:r:pointer:a",
            "steward-upkeep:session:r:h1",
            "steward-upkeep:settle:r:h1"
        ]
    );
    assert_eq!(d.carry.seen.get("r").map(String::as_str), Some("h1"));
    assert!(!d.carry.observing);
}

#[test_id(tr5c1ud)]
#[test]
fn a_pass_that_found_no_candidate_dispatches_no_session_and_asks_nothing() {
    let d = looked(
        &Snapshot { passes: vec![pass(vec![], &[])], ..Snapshot::default() },
        &carrying(&[]),
    );
    let all = acts(&d);
    assert_eq!(all.len(), 1, "{all:?}");
    assert!(matches!(all[0].1, Action::Settle(_)));
}

#[test_id(th8e2nb)]
#[test]
fn a_ruling_to_judge_dispatches_one_session_and_no_ask() {
    let d = looked(
        &Snapshot { passes: vec![pass(vec![], &["a ruling the landing touched"])], ..Snapshot::default() },
        &carrying(&[]),
    );
    let all = acts(&d);
    assert!(all.iter().any(|(_, a)| matches!(a, Action::Session(_))));
    assert!(!all.iter().any(|(_, a)| matches!(a, Action::Amend { .. })));
}

#[test_id(tj1m7fz)]
#[test]
fn an_observe_that_did_not_answer_asks_nothing_and_puts_its_rows_again_at_the_cadence() {
    let asked = serde_json::to_string(&Asked {
        landed: vec![Row { bead_id: "sp-a".into(), tip: None }],
        ..Asked::default()
    })
    .unwrap();
    let carry = Carry { observing: true, ..carrying(&[]) };
    let d = turn(
        answered(OBSERVE, &asked, Outcome::Failed("git".into())),
        &carry,
        Ok(&Facts::default()),
        10_000,
    );
    assert!(acts(&d).is_empty() && asked_of(&d).is_empty());
    assert!(!d.carry.observing);
    assert_eq!(d.carry.waiting.len(), 1);
    assert_eq!(d.next_wake_ms, Some(10_000 + CADENCE_MS));
}
