use decider::{Asked, Decider, Decision, Effect, Event, Facts, Input, Outcome, Request, Values};

use super::*;

const NOW: u64 = 5_000_000;
const HOUR: u64 = 3_600;

fn config() -> Config {
    let value = |k: &str| match k {
        CADENCE_KEY => "600",
        IDLE_HOURS_KEY => "10",
        _ => "x",
    };
    Decide::configure(&Values::of(KEYS.iter().map(|k| (*k, value(k))))).unwrap()
}

fn rows(rows: &[(&str, &str)]) -> Facts {
    let listed: Vec<serde_json::Value> = rows
        .iter()
        .map(|(id, state)| serde_json::json!({ "bead_id": id, "state": state }))
        .collect();
    Facts {
        reads: [(STATES.to_string(), serde_json::to_string(&listed).unwrap())].into(),
        ..Facts::default()
    }
}

fn turn(carried: &Carry, event: Event, facts: Result<&Facts, &str>) -> Decision<Carry> {
    Decide::default().decide(&Input {
        event: &event,
        now_ms: NOW,
        facts,
        delivered: &[],
        carried,
        config: &config(),
    })
}

fn answered(name: &str, input: &str, outcome: Outcome) -> Event {
    Event::Answered {
        asked: Asked {
            name: name.into(),
            input: input.into(),
        },
        outcome,
    }
}

fn rows_input(listed: &[&str], pairs: &[(&str, &str)]) -> String {
    let rows = pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    serde_json::to_string(&ObserveIn {
        ids: listed.iter().map(|s| s.to_string()).collect(),
        rows: Some(rows),
    })
    .unwrap()
}

fn tree(id: &str, idle_secs: u64) -> Worktree {
    Worktree {
        id: id.into(),
        path: format!("w/{id}"),
        branch: format!("b/{id}"),
        idle_secs,
        ..Worktree::default()
    }
}

fn snapshot(trees: Vec<Worktree>) -> Snapshot {
    Snapshot {
        halted: false,
        repos: vec![Repo {
            name: "r".into(),
            root: "root".into(),
            worktrees: trees,
        }],
    }
}

/// The turn that judges `s` against `pairs`, the rows asked for it.
fn scanned(carried: &Carry, pairs: &[(&str, &str)], s: &Snapshot) -> Decision<Carry> {
    let body = serde_json::to_string(s).unwrap();
    let listed: Vec<&str> = s
        .repos
        .iter()
        .flat_map(|r| r.worktrees.iter().map(|t| t.id.as_str()))
        .collect();
    turn(
        carried,
        answered(
            OBSERVE,
            &rows_input(&listed, pairs),
            Outcome::Succeeded(body),
        ),
        Ok(&Facts::default()),
    )
}

fn requests(d: &Decision<Carry>) -> Vec<&Request> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Request(r) => Some(r),
            _ => None,
        })
        .collect()
}

fn reaping() -> Carry {
    Carry {
        phase: Phase::Reaping,
        ..Carry::default()
    }
}

#[test_id(txbdf27)]
#[test]
fn a_wake_asks_for_the_listing_with_a_probe_and_carries_nothing() {
    let d = turn(&Carry::default(), Event::Woke, Ok(&rows(&[])));
    let [Effect::Probe(p)] = &d.effects[..] else {
        panic!("{:?}", d.effects)
    };
    assert_eq!((p.name.as_str(), p.deadline_ms), (OBSERVE, 120_000));
    assert_eq!(
        serde_json::from_str::<ObserveIn>(&p.input).unwrap().rows,
        None
    );
    assert_eq!((d.carry, d.next_wake_ms), (Carry::default(), None));
}

#[test_id(trxg7yv)]
#[test]
fn a_listing_of_trees_is_carried_unjournaled_for_their_rows_and_wakes_again_at_once() {
    let body = serde_json::to_string(&Listing {
        halted: false,
        ids: vec!["sp-a".into(), "sp-b".into()],
    })
    .unwrap();
    let d = turn(
        &Carry::default(),
        answered(
            OBSERVE,
            &serde_json::to_string(&ObserveIn::default()).unwrap(),
            Outcome::Succeeded(body),
        ),
        Ok(&Facts::default()),
    );
    assert_eq!(d.carry.ids, "sp-a,sp-b");
    assert_eq!(d.next_wake_ms, Some(NOW + 1_000));
    assert_eq!(d.effects, vec![Effect::CarryUnjournaled]);
}

#[test_id(t4lakr9)]
#[test]
fn the_next_wake_is_handed_the_rows_of_the_listed_trees_and_asks_for_the_scan_with_them() {
    let carried = Carry {
        ids: "sp-a,sp-b".into(),
        ..Carry::default()
    };
    let d = turn(&carried, Event::Woke, Ok(&rows(&[("sp-a", "DONE")])));
    let [Effect::Probe(p), Effect::CarryUnjournaled] = &d.effects[..] else {
        panic!("{:?}", d.effects)
    };
    let asked: ObserveIn = serde_json::from_str(&p.input).unwrap();
    assert_eq!(
        asked.rows.unwrap().get("sp-a").map(String::as_str),
        Some("DONE")
    );
    assert_eq!(d.carry.ids, NO_IDS);
}

#[test_id(tjbupl2)]
#[test]
fn rows_the_store_did_not_give_end_the_look_and_ask_for_nothing() {
    let carried = Carry {
        ids: "sp-a".into(),
        ..Carry::default()
    };
    let d = turn(&carried, Event::Woke, Err("the store did not answer"));
    assert_eq!(d.effects, vec![Effect::CarryUnjournaled]);
    assert_eq!(d.carry.ids, NO_IDS);
}

#[test_id(t3dmtab)]
#[test]
fn a_listing_in_a_reaping_pass_ends_that_pass_and_a_halted_or_empty_one_stops_there() {
    let listing = |halted: bool, ids: &[&str]| {
        serde_json::to_string(&Listing {
            halted,
            ids: ids.iter().map(|s| s.to_string()).collect(),
        })
        .unwrap()
    };
    let input = serde_json::to_string(&ObserveIn::default()).unwrap();
    let ask = |carried: &Carry, body: String| {
        turn(
            carried,
            answered(OBSERVE, &input, Outcome::Succeeded(body)),
            Ok(&Facts::default()),
        )
    };
    let d = ask(&reaping(), listing(false, &["sp-a"]));
    assert_eq!((d.carry, d.next_wake_ms), (Carry::default(), None));
    let d = ask(&Carry::default(), listing(true, &[]));
    assert_eq!(d.carry.phase, Phase::Halted);
    let d = ask(
        &Carry {
            phase: Phase::Halted,
            ..Carry::default()
        },
        listing(false, &[]),
    );
    assert_eq!((d.carry.phase, d.effects.len()), (Phase::Idle, 0));
}

#[test_id(toybg2k)]
#[test]
fn a_finished_or_unnamed_idle_tree_is_asked_to_be_removed_and_an_open_or_held_one_never() {
    let mut held = tree("h", 999_999);
    held.holder = Some("a live holder record".into());
    let d = scanned(
        &Carry::default(),
        &[
            ("done", "DONE"),
            ("ready", "READY"),
            ("working", "WORKING"),
            ("h", "DONE"),
        ],
        &snapshot(vec![
            tree("done", 0),
            tree("ready", 999_999),
            tree("working", 999_999),
            tree("loose", UNBEADED_IDLE_SECS),
            held,
        ]),
    );
    let asked = requests(&d);
    let keys: Vec<_> = asked.iter().map(|r| r.key.as_str()).collect();
    assert_eq!(keys, ["done:w/done", "loose:w/loose"]);
    assert!(asked
        .iter()
        .all(|r| r.name == DESTROY_WORKTREE && r.deadline_ms == 120_000));
    let first: Destroy = serde_json::from_str(&asked[0].input).unwrap();
    assert_eq!(
        (first.root.as_str(), first.why.as_str()),
        ("root", "reaper: bead is DONE")
    );
    assert_eq!(d.carry.phase, Phase::Reaping);
}

#[test_id(tkw3n8d)]
#[test]
fn a_tree_that_was_not_listed_for_its_row_is_not_judged() {
    let body = serde_json::to_string(&snapshot(vec![tree("late", 999_999)])).unwrap();
    let d = turn(
        &Carry::default(),
        answered(OBSERVE, &rows_input(&[], &[]), Outcome::Succeeded(body)),
        Ok(&Facts::default()),
    );
    assert!(requests(&d).is_empty(), "{:?}", d.effects);
}

#[test_id(tu3qfpy)]
#[test]
fn a_tree_whose_holder_cannot_be_read_is_not_asked_to_be_removed_whatever_its_row_says() {
    let mut unread = tree("u", 999_999);
    unread.holder = Some("holder records unreadable".into());
    let d = scanned(&Carry::default(), &[("u", "DONE")], &snapshot(vec![unread]));
    assert!(requests(&d).is_empty(), "{:?}", d.effects);
    assert_eq!(d.carry.phase, Phase::Idle);
}

#[test_id(t8vuted)]
#[test]
fn a_tree_with_no_row_idles_out_at_the_shorter_window() {
    let loose = snapshot(vec![tree("loose", UNBEADED_IDLE_SECS)]);
    assert_eq!(requests(&scanned(&Carry::default(), &[], &loose)).len(), 1);
    let beaded = scanned(&Carry::default(), &[("loose", "WORKING")], &loose);
    assert!(requests(&beaded).is_empty());
}

#[test_id(tt38xi8)]
#[test]
fn a_scan_with_nothing_to_remove_ends_idle_and_a_halted_world_halts() {
    let d = scanned(
        &Carry::default(),
        &[("a", "WORKING")],
        &snapshot(vec![tree("a", 1)]),
    );
    assert_eq!((d.carry.phase, d.effects.len()), (Phase::Idle, 0));
    let halted = Snapshot {
        halted: true,
        repos: vec![],
    };
    let d = scanned(&Carry::default(), &[], &halted);
    assert_eq!(
        (d.carry.phase, d.effects.len(), d.next_wake_ms),
        (Phase::Halted, 0, None)
    );
}

#[test_id(ttu8dgp)]
#[test]
fn a_scan_arriving_in_a_reaping_pass_ends_that_pass_and_acts_on_nothing() {
    let d = scanned(&reaping(), &[("d", "DONE")], &snapshot(vec![tree("d", 0)]));
    assert_eq!((d.carry.phase, d.effects.len()), (Phase::Idle, 0));
}

#[test_id(tf9qi95)]
#[test]
fn an_idle_window_that_is_not_a_positive_number_of_hours_refuses_the_scan() {
    for bad in ["0", "x", ""] {
        let values = Values::of(KEYS.iter().map(|k| {
            (
                *k,
                if *k == IDLE_HOURS_KEY {
                    bad
                } else if *k == CADENCE_KEY {
                    "600"
                } else {
                    "x"
                },
            )
        }));
        let config = Decide::configure(&values).unwrap();
        assert!(
            config
                .idle_secs
                .as_ref()
                .unwrap_err()
                .contains("positive whole number"),
            "{bad}"
        );
        let carried = reaping_without_pass();
        let event = answered(
            OBSERVE,
            &rows_input(&["d"], &[("d", "DONE")]),
            Outcome::Succeeded(serde_json::to_string(&snapshot(vec![tree("d", 0)])).unwrap()),
        );
        let d = Decide::default().decide(&Input {
            event: &event,
            now_ms: NOW,
            facts: Ok(&Facts::default()),
            delivered: &[],
            carried: &carried,
            config: &config,
        });
        assert_eq!((d.carry, d.effects.len()), (carried, 0), "{bad}");
    }
}

fn reaping_without_pass() -> Carry {
    Carry::default()
}

#[test_id(tm5qwfk)]
#[test]
fn a_cadence_that_is_not_a_positive_number_of_seconds_is_a_minimum_gap_of_zero(
) {
    let values = Values::of(
        KEYS.iter()
            .map(|k| (*k, if *k == CADENCE_KEY { "0" } else { "10" })),
    );
    assert_eq!(Decide::min_gap_ms(&Decide::configure(&values).unwrap()), 0);
    assert_eq!(Decide::min_gap_ms(&config()), 600_000);
}

#[test_id(txt555q)]
#[test]
fn a_removed_tree_asks_for_a_prune_and_a_refused_timed_out_or_lost_one_asks_for_nothing() {
    let destroyed = |outcome| answered(DESTROY_WORKTREE, "{}", outcome);
    let d = turn(
        &reaping(),
        destroyed(Outcome::Succeeded("id1".into())),
        Ok(&Facts::default()),
    );
    let asked = requests(&d);
    assert_eq!(
        (asked.len(), asked[0].name.as_str(), asked[0].key.as_str()),
        (1, PRUNE, "prune:id1")
    );
    assert_eq!(asked[0].deadline_ms, 30_000);
    assert_eq!(d.carry.phase, Phase::Reaping);
    for outcome in [
        Outcome::Succeeded(format!("id1{REFUSED}held")),
        Outcome::Failed("not removed".into()),
        Outcome::TimedOut {
            lost_at_restart: false,
        },
        Outcome::TimedOut {
            lost_at_restart: true,
        },
        Outcome::Shadowed,
    ] {
        let d = turn(&reaping(), destroyed(outcome), Ok(&Facts::default()));
        assert_eq!((d.carry.phase, d.effects.len()), (Phase::Reaping, 0));
    }
}

#[test_id(tgrxzk3)]
#[test]
fn a_prune_ends_the_pass_whatever_its_outcome_and_a_stray_answer_changes_nothing() {
    for outcome in [
        Outcome::Succeeded(String::new()),
        Outcome::Failed("no".into()),
        Outcome::TimedOut {
            lost_at_restart: true,
        },
    ] {
        let d = turn(
            &reaping(),
            answered(PRUNE, "id", outcome),
            Ok(&Facts::default()),
        );
        assert_eq!((d.carry, d.effects.len()), (Carry::default(), 0));
    }
    let d = turn(
        &reaping(),
        answered("other", "", Outcome::Succeeded(String::new())),
        Ok(&Facts::default()),
    );
    assert_eq!((d.carry, d.effects.len()), (reaping(), 0));
}

#[test_id(ta4n0tx)]
#[test]
fn a_listing_or_scan_that_failed_or_is_not_one_changes_nothing() {
    for outcome in [
        Outcome::Failed("no".into()),
        Outcome::TimedOut {
            lost_at_restart: false,
        },
        Outcome::Succeeded("not json".into()),
    ] {
        for input in [
            serde_json::to_string(&ObserveIn::default()).unwrap(),
            rows_input(&[], &[]),
        ] {
            let d = turn(
                &reaping(),
                answered(OBSERVE, &input, outcome.clone()),
                Ok(&Facts::default()),
            );
            assert_eq!(
                (d.carry, d.effects.len(), d.next_wake_ms),
                (reaping(), 0, None)
            );
        }
    }
}

#[test_id(tjy5tyt)]
#[test]
fn the_next_look_is_when_the_soonest_unnamed_tree_idles_out_and_a_tree_with_a_row_arms_none() {
    let none = BTreeMap::new();
    let s = snapshot(vec![tree("a", 3_000), tree("b", UNBEADED_IDLE_SECS - 100)]);
    assert_eq!(due(&config(), &s, &none, NOW), Some(NOW + 100_000));
    let working: BTreeMap<String, String> = [("a".to_string(), "WORKING".to_string())].into();
    let s = snapshot(vec![tree("a", 3_000)]);
    assert_eq!(due(&config(), &s, &working, NOW), None);
    let d = scanned(&Carry::default(), &[], &s);
    assert_eq!(
        d.next_wake_ms,
        Some(NOW + (UNBEADED_IDLE_SECS - 3_000) * 1000)
    );
}

#[test_id(tt9320c)]
#[test]
fn a_held_tree_arms_no_time_and_a_finished_or_halted_one_never() {
    let mut held = tree("h", 0);
    held.holder = Some("keep marker".into());
    let none = BTreeMap::new();
    assert_eq!(due(&config(), &snapshot(vec![held]), &none, NOW), None);
    let done: BTreeMap<String, String> = [("d".to_string(), "DONE".to_string())].into();
    assert_eq!(
        due(&config(), &snapshot(vec![tree("d", 0)]), &done, NOW),
        None
    );
    let mut halted = snapshot(vec![tree("a", 0)]);
    halted.halted = true;
    assert_eq!(due(&config(), &halted, &none, NOW), None);
}

#[test_id(ty6obmd)]
#[test]
fn a_carry_a_release_before_journaled_is_read_whole_and_acts_on_that_phase() {
    let old: Carry = serde_json::from_str(r#"{"phase":"reaping"}"#).unwrap();
    assert_eq!(old, reaping());
    assert_eq!(
        persisted(&Carry {
            ids: "sp-a".into(),
            ..old.clone()
        }),
        old
    );
    let d = scanned(&old, &[("d", "DONE")], &snapshot(vec![tree("d", 0)]));
    assert_eq!((d.carry.phase, d.effects.len()), (Phase::Idle, 0));
}

use std::collections::BTreeMap;

#[test_id(teienvx)]
#[test]
fn every_carry_field_survives_the_declared_rows() {
    let carry = Carry {
        phase: Phase::Reaping,
        ids: "sp-a,sp-b".into(),
    };
    let body = serde_json::to_string(&carry).unwrap();
    let rows = task_kernel::decide::split::<Decide>(&body);
    let back: Carry = serde_json::from_str(&task_kernel::decide::join::<Decide>(&rows)).unwrap();
    assert_eq!(back, carry);
}
