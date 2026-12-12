use super::*;
use decider::Facts;
use serde_json::json;

const NOW: u64 = 1_000_000;
const INTERVAL_MS: u64 = 61_000;
const LABEL: &str = "needs-someone";

fn config() -> Config {
    Config {
        interval_ms: INTERVAL_MS,
        ask_label: LABEL.into(),
    }
}

/// A carry that has read the states of `ids`.
fn carry(ids: &str) -> Carry {
    Carry {
        label: LABEL.into(),
        ids: ids.into(),
        ..Carry::default()
    }
}

/// An open ask on `items`, its description being `description`.
fn ask(id: &str, items: &[&str], description: &str) -> Value {
    let labels: Vec<String> = items.iter().map(|i| format!("work-bead:{i}")).collect();
    json!({"id": id, "labels": labels, "description": description})
}

fn facts(asks: &[Value], states: &[(&str, &str)]) -> Facts {
    let states: Vec<Value> = states
        .iter()
        .map(|(id, st)| json!({"bead_id": id, "state": st}))
        .collect();
    Facts {
        reads: [
            (
                ASKS.to_string(),
                json!({"watermark": 1, "items": asks}).to_string(),
            ),
            (STATES.to_string(), Value::from(states).to_string()),
        ]
        .into(),
        ..Facts::default()
    }
}

fn turn(
    event: &Event,
    facts: Result<&Facts, &str>,
    carried: &Carry,
    now_ms: u64,
) -> Decision<Carry> {
    Decide::default().decide(&Input {
        event,
        now_ms,
        facts,
        delivered: &[],
        carried,
        config: &config(),
    })
}

fn said(d: &Decision<Carry>) -> (Vec<String>, Vec<String>) {
    let mut set = vec![];
    let mut clear = vec![];
    for e in &d.effects {
        if let Effect::Publish(c) = e {
            set.extend(c.set.values().map(|v| v.text.clone()));
            clear.extend(c.clear.clone());
        }
    }
    (set, clear)
}

#[test_id(t7czjtq)]
#[test]
fn an_open_ask_whose_item_is_terminal_is_held_with_the_resolve_command() {
    let f = facts(&[ask("ask-1", &["sp-x"], "")], &[("sp-x", "LANDED")]);
    let d = turn(&Event::Woke, Ok(&f), &carry("sp-x"), NOW);
    let (set, _) = said(&d);
    assert_eq!(
        set,
        ["MOOT ASK ask-1: resolve ask-1 \"<what decided it>\" — its item sp-x is LANDED"]
    );
}

#[test_id(tcv4yd5)]
#[test]
fn an_open_ask_whose_item_is_still_going_is_not_held() {
    let open = [ask("ask-1", &["sp-x"], "")];
    let going = facts(&open, &[("sp-x", "WORKING")]);
    let d = turn(&Event::Woke, Ok(&going), &carry("sp-x"), NOW);
    assert_eq!(said(&d), (vec![], vec![]));
    let over = facts(&open, &[("sp-x", "DONE")]);
    let d = turn(&Event::Woke, Ok(&over), &carry("sp-x"), NOW);
    assert_eq!(said(&d).0.len(), 1);
}

#[test_id(tsoeecm)]
#[test]
fn an_approved_design_an_ask_names_as_read_settles_nothing() {
    let asked = "## Question\nApprove the mechanism, or ask for a design first?\n\n## What was read\n- wiki/projects/p/designs/a.md (approved): does not answer it.\n";
    let open = [ask("ask-1", &["sp-x"], asked)];
    let going = facts(&open, &[("sp-x", "WORKING")]);
    let d = turn(&Event::Woke, Ok(&going), &carry("sp-x"), NOW);
    assert_eq!(said(&d), (vec![], vec![]));
    assert!(d.carry.watch.held.is_empty());
    let over = facts(&open, &[("sp-x", "LANDED")]);
    let d = turn(&Event::Woke, Ok(&over), &carry("sp-x"), NOW);
    assert_eq!(said(&d).0.len(), 1, "the same ask is settled by its item");
}

fn standing_for(ask: &str, fact: &str) -> Standing {
    Standing {
        id: format!("{ask} {fact}"),
        subject: format!("{ask}-{:016x}", fnv1a(fact)),
        line: moot_line(ask, fact),
    }
}

#[test_id(tn67ni4)]
#[test]
fn a_condition_held_for_an_approved_design_is_cleared_while_its_ask_is_open() {
    let design = standing_for(
        "ask-1",
        "its design wiki/projects/p/designs/a.md is status approved",
    );
    let item = standing_for("ask-1", "its item sp-x is LANDED");
    let mut journaled = carry("sp-x");
    journaled
        .watch
        .pass(NAME, vec![design.clone(), item.clone()], NOW);
    let open = facts(&[ask("ask-1", &["sp-x"], "")], &[]);
    let d = turn(&Event::Woke, Ok(&open), &journaled, NOW + 1);
    assert_eq!(said(&d), (vec![], vec![design.subject]));
    assert_eq!(d.carry.watch.held, vec![item]);
}

#[test_id(t7uuy3i)]
#[test]
fn a_fact_about_an_ask_that_is_not_open_is_ignored() {
    let states = [("sp-x", "LANDED")];
    let named = ask("ask-1", &["sp-x"], "");
    let held = turn(
        &Event::Woke,
        Ok(&facts(std::slice::from_ref(&named), &states)),
        &carry("sp-x"),
        NOW,
    );
    assert_eq!(said(&held).0.len(), 1, "the ask, open, is settled by the item");
    let other = ask("ask-2", &[], "");
    let d = turn(&Event::Woke, Ok(&facts(&[other], &states)), &carry("sp-x"), NOW);
    assert_eq!(said(&d), (vec![], vec![]));
    let stale = [("ask-1".to_string(), "its item sp-x is LANDED".to_string())];
    assert!(standing(&Watching::default(), &["ask-2".to_string()].into(), &stale).is_empty());
}

#[test_id(tst2idm)]
#[test]
fn a_line_is_cut_in_the_fact_never_in_the_command() {
    let line = moot_line("ask-1", &"x".repeat(500));
    assert_eq!(line.chars().count(), LINE_CHARS);
    assert!(line.starts_with("MOOT ASK ask-1: resolve ask-1 \"<what decided it>\" — "));
    let item = format!("sp-{}", "x".repeat(500));
    let long_item = facts(&[ask("ask-1", &[&item], "")], &[(&item, "LANDED")]);
    let d = turn(&Event::Woke, Ok(&long_item), &carry(&item), NOW);
    let (set, _) = said(&d);
    assert_eq!(set[0].chars().count(), LINE_CHARS, "{set:?}");
    assert!(set[0].starts_with("MOOT ASK ask-1: resolve ask-1 \"<what decided it>\" — its item sp-xxx"));
}

#[test_id(t1bd3sf)]
#[test]
fn a_condition_stays_held_while_its_ask_is_open_and_the_fact_is_gone() {
    let open = ask("ask-1", &["sp-x"], "");
    let first = turn(
        &Event::Woke,
        Ok(&facts(std::slice::from_ref(&open), &[("sp-x", "LANDED")])),
        &carry("sp-x"),
        NOW,
    );
    let second = turn(
        &Event::Woke,
        Ok(&facts(&[open], &[])),
        &first.carry,
        NOW + 1,
    );
    assert_eq!(said(&second), (vec![], vec![]));
    assert_eq!(second.carry.watch.held.len(), 1);
}

#[test_id(tw4xbph)]
#[test]
fn the_condition_clears_when_its_ask_is_no_longer_open() {
    let first = turn(
        &Event::Woke,
        Ok(&facts(&[ask("ask-1", &["sp-x"], "")], &[("sp-x", "LANDED")])),
        &carry("sp-x"),
        NOW,
    );
    let second = turn(
        &Event::Woke,
        Ok(&facts(&[], &[])),
        &first.carry,
        NOW + 1,
    );
    let (set, clear) = said(&second);
    assert!(set.is_empty());
    assert_eq!(clear.len(), 1, "{clear:?}");
    assert!(second.carry.watch.held.is_empty());
}

#[test_id(thxo6dv)]
#[test]
fn an_unreadable_read_changes_nothing() {
    let held = turn(
        &Event::Woke,
        Ok(&facts(&[ask("ask-1", &["sp-x"], "")], &[("sp-x", "LANDED")])),
        &carry("sp-x"),
        NOW,
    )
    .carry;
    let readable = facts(&[ask("ask-1", &["sp-x"], "")], &[("sp-x", "LANDED")]);
    let control = turn(&Event::Woke, Ok(&readable), &carry("sp-x"), NOW + 1);
    assert_eq!(control.carry.watch.held.len(), 1, "readable, the same turn holds it");
    let mut malformed = facts(&[], &[]);
    malformed.reads.insert(ASKS.into(), "no list here".into());
    let mut states = facts(&[], &[]);
    states.reads.insert(STATES.into(), "not json".into());
    let refused = turn(&Event::Woke, Err("refused"), &held, NOW + 1);
    let asks = turn(&Event::Woke, Ok(&malformed), &held, NOW + 1);
    let state = turn(&Event::Woke, Ok(&states), &held, NOW + 1);
    for d in [refused, asks, state] {
        assert!(d.effects.is_empty());
        assert_eq!((d.carry, d.next_wake_ms), (held.clone(), None));
    }
}

#[test_id(tuvk30t)]
#[test]
fn new_work_bead_ids_are_carried_and_a_wake_at_once_is_asked_for() {
    let f = facts(&[ask("ask-1", &["sp-x", "sp-y"], "")], &[]);
    let d = turn(&Event::Woke, Ok(&f), &carry(""), NOW);
    assert_eq!(d.carry.ids, "sp-x,sp-y");
    assert_eq!(d.next_wake_ms, Some(NOW));
    let again = turn(&Event::Woke, Ok(&f), &d.carry, NOW + 1);
    assert_eq!(again.next_wake_ms, None, "ids already carried ask for nothing");
}

#[test_id(ttsbyvp)]
#[test]
fn an_item_whose_state_has_not_been_read_settles_nothing_until_it_is() {
    let open = ask("ask-1", &["sp-x"], "");
    let d = turn(&Event::Woke, Ok(&facts(std::slice::from_ref(&open), &[])), &carry(""), NOW);
    assert_eq!(said(&d), (vec![], vec![]));
    let read = turn(
        &Event::Woke,
        Ok(&facts(&[open], &[("sp-x", "DROPPED")])),
        &d.carry,
        NOW + 1,
    );
    assert_eq!(said(&read).0.len(), 1);
}

#[test_id(t7vj5o3)]
#[test]
fn a_wake_decides_from_the_store_reads_and_asks_the_host_program_nothing() {
    let f = facts(&[ask("ask-1", &["sp-x"], "")], &[("sp-x", "LANDED")]);
    let d = turn(&Event::Woke, Ok(&f), &carry("sp-x"), NOW);
    assert!(
        matches!(&d.effects[..], [Effect::Publish(_)]),
        "no {} request: {:?}",
        crate::design_asks::OBSERVE,
        d.effects
    );
    assert_eq!(d.next_wake_ms, None);
}

#[test_id(t3m5ev1)]
#[test]
fn a_wake_before_the_ask_label_is_carried_carries_it_and_asks_to_wake_at_once() {
    let d = turn(&Event::Woke, Err("refused"), &Carry::default(), NOW);
    assert!(d.effects.is_empty());
    assert_eq!(d.carry.label, LABEL);
    assert_eq!(d.next_wake_ms, Some(NOW));
}

#[test_id(touz68i)]
#[test]
fn a_carry_journaled_before_the_label_and_ids_were_kept_still_holds_its_condition_and_says_nothing_again() {
    let f = facts(&[ask("ask-1", &["sp-x"], "")], &[("sp-x", "LANDED")]);
    let fresh = turn(&Event::Woke, Ok(&f), &carry("sp-x"), NOW);
    assert_eq!(said(&fresh).0.len(), 1, "a carry holding nothing says it");
    let before = serde_json::json!({"watch": fresh.carry.watch}).to_string();
    let journaled: Carry = serde_json::from_str(&before).unwrap();
    assert_eq!((journaled.label.as_str(), journaled.ids.as_str()), ("", ""));
    let d = turn(&Event::Woke, Ok(&f), &carry_of(&journaled, "sp-x"), NOW + 1);
    assert_eq!(said(&d), (vec![], vec![]));
    assert_eq!(d.carry.watch, fresh.carry.watch);
}

fn carry_of(journaled: &Carry, ids: &str) -> Carry {
    Carry {
        label: LABEL.into(),
        ids: ids.into(),
        watch: journaled.watch.clone(),
    }
}


#[test_id(toul0br)]
#[test]
fn a_state_that_is_not_one_of_the_terminal_names_whole_settles_nothing() {
    let open = [ask("ask-1", &["sp-x"], "")];
    for state in ["LANDED (unlanded)", "LANDED-ish", "landed", "WORKING"] {
        let f = facts(&open, &[("sp-x", state)]);
        let d = turn(&Event::Woke, Ok(&f), &carry("sp-x"), NOW);
        assert_eq!(said(&d), (vec![], vec![]), "{state}");
    }
    for state in ["LANDED", "SUPERSEDED", "DROPPED", "DONE"] {
        let f = facts(&open, &[("sp-x", state)]);
        let d = turn(&Event::Woke, Ok(&f), &carry("sp-x"), NOW);
        assert_eq!(said(&d).0.len(), 1, "{state}");
    }
}


#[test_id(tr8wgj9)]
#[test]
fn an_ask_whose_labels_are_not_a_list_changes_nothing() {
    let good = ask("ask-1", &["sp-x"], "");
    let held = turn(
        &Event::Woke,
        Ok(&facts(std::slice::from_ref(&good), &[("sp-x", "LANDED")])),
        &carry("sp-x"),
        NOW,
    );
    assert_eq!(said(&held).0.len(), 1);
    let bad = json!({"id": "ask-2", "labels": "work-bead:sp-x", "description": ""});
    let f = facts(&[good, bad], &[("sp-x", "LANDED")]);
    let d = turn(&Event::Woke, Ok(&f), &held.carry, NOW + 1);
    assert!(d.effects.is_empty());
    assert_eq!((d.carry, d.next_wake_ms), (held.carry, None));
}
