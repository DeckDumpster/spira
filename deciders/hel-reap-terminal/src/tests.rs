use std::collections::BTreeMap;

use decider::{Asked, Decider, Decision, Effect, Event, Facts, Input, Outcome, Request, Values};

use super::*;

const NOW: u64 = 1_700_000_000_000;
const HOUR: u64 = 3_600;
const MAX_AGE_H: u64 = 24;

fn values(calendar: &str, jitter: &str, max_age: &str) -> Values {
    Values::of(KEYS.iter().map(|k| {
        let v = match *k {
            CALENDAR_KEY => calendar,
            JITTER_KEY => jitter,
            MAX_AGE_KEY => max_age,
            _ => "x",
        };
        (*k, v)
    }))
}

fn config() -> Config {
    Decide::configure(&values("*-*-* *:20:00", "120", "24")).unwrap()
}

fn facts(live: &[&str], rows: &[(&str, &str)]) -> Facts {
    let live: Vec<serde_json::Value> = live
        .iter()
        .map(|id| serde_json::json!({ "bead_id": id, "state": "WORKING" }))
        .collect();
    let rows: Vec<serde_json::Value> = rows
        .iter()
        .map(|(id, state)| serde_json::json!({ "bead_id": id, "state": state }))
        .collect();
    Facts {
        reads: [
            (LIVE.to_string(), serde_json::to_string(&live).unwrap()),
            (STATES.to_string(), serde_json::to_string(&rows).unwrap()),
        ]
        .into(),
        ..Facts::default()
    }
}

fn turn(carried: &Carry, event: Event, facts: Result<&Facts, &str>) -> Decision<Carry> {
    turn_with(&config(), carried, event, facts)
}

fn turn_with(
    config: &Config,
    carried: &Carry,
    event: Event,
    facts: Result<&Facts, &str>,
) -> Decision<Carry> {
    Decide::default().decide(&Input {
        event: &event,
        now_ms: NOW,
        facts,
        delivered: &[],
        carried,
        config,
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

fn rows_input(pairs: &[(&str, &str)]) -> String {
    let rows = pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    serde_json::to_string(&ObserveIn { rows: Some(rows) }).unwrap()
}

fn entry(name: &str, repo: Option<&str>, age_secs: u64) -> Entry {
    Entry {
        name: name.into(),
        is_dir: true,
        is_git: repo.is_some(),
        repo: repo.map(String::from),
        unsaved: Unsaved::No,
        age_secs,
        held: None,
    }
}

fn scanned(carried: &Carry, pairs: &[(&str, &str)], entries: Vec<Entry>) -> Decision<Carry> {
    let body = serde_json::to_string(&Snapshot { entries }).unwrap();
    turn(
        carried,
        answered(OBSERVE, &rows_input(pairs), Outcome::Succeeded(body)),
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

fn reaping(open: &[&str], roots: &[(&str, &str)]) -> Carry {
    Carry {
        phase: Phase::Reaping,
        last_fired: Some(7),
        open: open.iter().map(|s| s.to_string()).collect(),
        roots: roots
            .iter()
            .map(|(n, r)| (n.to_string(), r.to_string()))
            .collect(),
        ..Carry::default()
    }
}

fn listing(halted: bool, names: &[&str]) -> String {
    serde_json::to_string(&Listing {
        halted,
        names: names.iter().map(|s| s.to_string()).collect(),
    })
    .unwrap()
}

fn listed(carried: &Carry, body: String) -> Decision<Carry> {
    let input = serde_json::to_string(&ObserveIn::default()).unwrap();
    turn(
        carried,
        answered(OBSERVE, &input, Outcome::Succeeded(body)),
        Ok(&Facts::default()),
    )
}

#[test_id(t2p8wn8)]
#[test]
fn a_wake_asks_for_the_listing_and_arms_the_next_slot_of_the_calendar_inside_its_jitter() {
    let d = turn(&Carry::default(), Event::Woke, Ok(&facts(&["sp-a"], &[])));
    let [Effect::Probe(p)] = &d.effects[..] else {
        panic!("{:?}", d.effects)
    };
    assert_eq!((p.name.as_str(), p.deadline_ms), (OBSERVE, 120_000));
    assert_eq!(
        serde_json::from_str::<ObserveIn>(&p.input).unwrap().rows,
        None
    );
    let slot = config().calendar.next_after(NOW);
    let wake = d.next_wake_ms.expect("the next slot is armed");
    assert!((slot..slot + 120_000).contains(&wake), "{wake} for {slot}");
    assert_eq!(d.carry, Carry::default());
    let again = turn(&Carry::default(), Event::Woke, Ok(&facts(&[], &[])));
    assert_eq!(
        again.next_wake_ms, d.next_wake_ms,
        "a slot is armed at one time however often"
    );
}

#[test_id(th08veb)]
#[test]
fn a_calendar_with_no_jitter_fires_on_its_slot_and_one_that_is_not_a_calendar_refuses_the_decider()
{
    let exact = Decide::configure(&values("*-*-* *:20:00", "0", "24")).unwrap();
    let d = turn_with(&exact, &Carry::default(), Event::Woke, Ok(&facts(&[], &[])));
    assert_eq!(d.next_wake_ms, Some(exact.calendar.next_after(NOW)));
    for bad in [
        ("monthly", "0"),
        ("*-*-* *:20:00", "x"),
        ("*-*-* *:20:00", "-1"),
    ] {
        let why = Decide::configure(&values(bad.0, bad.1, "24")).unwrap_err();
        assert!(
            why.contains("SPIRA_RUNTIME_HEL_REAP_TERMINAL"),
            "{bad:?}: {why}"
        );
    }
}

#[test_id(tmh3fyl)]
#[test]
fn a_wake_in_a_reaping_pass_still_asks_for_the_listing() {
    let d = turn(
        &reaping(&["sp-a"], &[]),
        Event::Woke,
        Ok(&facts(&["sp-a"], &[])),
    );
    assert!(matches!(&d.effects[..], [Effect::Probe(_)]));
    assert_eq!(d.carry, reaping(&["sp-a"], &[]));
}

#[test_id(t7ux22t)]
#[test]
fn a_listing_of_names_is_carried_unjournaled_for_their_rows_and_wakes_again_at_once() {
    let d = listed(&Carry::default(), listing(false, &["sp-a", ".harness"]));
    assert_eq!(d.carry.ids, "sp-a,.harness");
    assert!(d.carry.listed);
    assert_eq!(d.next_wake_ms, Some(NOW + 1_000));
    assert_eq!(d.effects, vec![Effect::CarryUnjournaled]);
    let empty = listed(&Carry::default(), listing(false, &[]));
    assert_eq!(
        (empty.carry.listed, empty.carry.ids.as_str()),
        (true, NO_IDS)
    );
}

#[test_id(tu78yc2)]
#[test]
fn a_halted_world_leaves_the_carry_and_a_listing_in_a_reaping_pass_ends_that_pass() {
    let held = Carry {
        phase: Phase::Refused,
        ..Carry::default()
    };
    let d = listed(&held, listing(true, &[]));
    assert_eq!((d.carry, d.effects.len()), (held, 0));
    let d = listed(&reaping(&["x"], &[("x", "r")]), listing(false, &["sp-a"]));
    assert_eq!(
        d.carry,
        Carry {
            last_fired: Some(7),
            ..Carry::default()
        }
    );
}

#[test_id(tk1pbhm)]
#[test]
fn the_next_wake_is_handed_the_rows_and_asks_for_the_scan_with_them() {
    let carried = Carry {
        listed: true,
        ids: "sp-a,sp-b".into(),
        ..Carry::default()
    };
    let d = turn(
        &carried,
        Event::Woke,
        Ok(&facts(&["sp-b"], &[("sp-a", "DONE"), ("sp-b", "WORKING")])),
    );
    let [Effect::Probe(p), Effect::CarryUnjournaled] = &d.effects[..] else {
        panic!("{:?}", d.effects)
    };
    let asked = serde_json::from_str::<ObserveIn>(&p.input)
        .unwrap()
        .rows
        .unwrap();
    assert_eq!(asked.get("sp-a").map(String::as_str), Some("DONE"));
    assert_eq!(asked.len(), 2);
    assert_eq!((d.carry.listed, d.carry.ids.as_str()), (false, NO_IDS));
}

#[test_id(t30x4n0)]
#[test]
fn a_store_with_no_live_row_or_one_that_did_not_answer_refuses_the_pass_and_removes_nothing() {
    let carried = Carry {
        listed: true,
        ids: "sp-a".into(),
        last_fired: Some(7),
        ..Carry::default()
    };
    for facts in [
        Ok(facts(&[], &[("sp-a", "DONE")])),
        Err("the store did not answer".to_string()),
    ] {
        let d = turn(
            &carried,
            Event::Woke,
            facts.as_ref().map_err(String::as_str),
        );
        assert_eq!(
            d.carry,
            Carry {
                phase: Phase::Refused,
                last_fired: Some(7),
                ..Carry::default()
            }
        );
        assert!(
            requests(&d).is_empty() && !d.effects.iter().any(|e| matches!(e, Effect::Probe(_)))
        );
    }
}

#[test_id(tpmmi3o)]
#[test]
fn a_terminal_or_old_unclaimed_entry_is_asked_to_be_removed_and_a_live_young_or_kept_one_is_not() {
    let mut keep_marker = entry("held", Some("r"), 99 * HOUR);
    keep_marker.held = Some("keep marker".into());
    let d = scanned(
        &Carry::default(),
        &[("done", "DONE"), ("live", "WORKING"), ("held", "DONE")],
        vec![
            entry("done", Some("r"), 0),
            entry("live", Some("r"), 99 * HOUR),
            entry("loose", None, (MAX_AGE_H + 1) * HOUR),
            entry("young", None, HOUR),
            entry(".harness", None, 99 * HOUR),
            keep_marker,
        ],
    );
    let asked = requests(&d);
    let keys: Vec<_> = asked
        .iter()
        .map(|r| (r.name.as_str(), r.key.as_str()))
        .collect();
    assert_eq!(
        keys,
        [
            (DESTROY_WORKTREE, "done:destroy"),
            (REMOVE_SCRATCH, "loose")
        ]
    );
    assert_eq!(
        (asked[0].deadline_ms, asked[1].deadline_ms),
        (120_000, 60_000)
    );
    let destroy: Destroy = serde_json::from_str(&asked[0].input).unwrap();
    assert_eq!(
        (destroy.root.as_str(), destroy.why.as_str()),
        ("r", "reap-terminal: terminal")
    );
    assert_eq!(asked[1].input, "loose");
    assert_eq!(d.carry.phase, Phase::Reaping);
    assert_eq!(d.carry.open, ["done", "loose"]);
    assert_eq!(d.carry.roots.get("done").map(String::as_str), Some("r"));
    assert_eq!(d.carry.last_fired, Some(NOW));
}

#[test_id(tvt6pww)]
#[test]
fn an_entry_whose_holder_cannot_be_read_is_not_asked_to_be_removed_whatever_its_row_says() {
    let mut unread = entry("sp-u", Some("r"), 99 * HOUR);
    unread.held = Some("holder records unreadable".into());
    let d = scanned(&Carry::default(), &[("sp-u", "DONE")], vec![unread]);
    assert!(requests(&d).is_empty(), "{:?}", d.effects);
    assert_eq!(d.carry.phase, Phase::Idle);
}

#[test_id(t50bpoj)]
#[test]
fn a_checkout_with_unsaved_commits_or_whose_repository_does_not_resolve_is_kept() {
    let mut unsaved = entry("a", Some("r"), 0);
    unsaved.unsaved = Unsaved::Yes;
    let mut unknown = entry("b", Some("r"), 0);
    unknown.unsaved = Unsaved::Unknown;
    let no_repo = Entry {
        is_git: true,
        ..entry("c", None, 0)
    };
    let d = scanned(
        &Carry::default(),
        &[("a", "DONE"), ("b", "DONE"), ("c", "DONE")],
        vec![unsaved, unknown, no_repo],
    );
    assert!(requests(&d).is_empty());
    assert_eq!((d.carry.phase, d.carry.open.len()), (Phase::Idle, 0));
}

#[test_id(tol91y4)]
#[test]
fn a_scan_arriving_in_a_reaping_pass_ends_that_pass_and_acts_on_nothing() {
    let d = scanned(
        &reaping(&["x"], &[]),
        &[("d", "DONE")],
        vec![entry("d", Some("r"), 0)],
    );
    assert!(requests(&d).is_empty());
    assert_eq!(
        d.carry,
        Carry {
            last_fired: Some(7),
            ..Carry::default()
        }
    );
}

#[test_id(tbafuei)]
#[test]
fn a_scratch_age_that_is_not_a_whole_number_of_hours_refuses_the_scan() {
    for bad in ["x", "", "-1"] {
        let config = Decide::configure(&values("*-*-* *:20:00", "0", bad)).unwrap();
        assert!(
            config
                .max_age
                .as_ref()
                .unwrap_err()
                .contains("whole number of hours"),
            "{bad}"
        );
        let carried = Carry::default();
        let body = serde_json::to_string(&Snapshot {
            entries: vec![entry("d", Some("r"), 0)],
        })
        .unwrap();
        let d = turn_with(
            &config,
            &carried,
            answered(
                OBSERVE,
                &rows_input(&[("d", "DONE")]),
                Outcome::Succeeded(body),
            ),
            Ok(&Facts::default()),
        );
        assert_eq!((d.carry, d.effects.len()), (carried, 0), "{bad}");
    }
}

#[test_id(t1rf5yy)]
#[test]
fn an_answered_removal_leaves_open_and_the_last_one_prunes_each_repository_that_lost_a_worktree() {
    let carried = reaping(
        &["a", "b", "c"],
        &[("a", "r1"), ("b", "r1"), ("c", "r2")],
    );
    let ok = |name: &str| answered(DESTROY_WORKTREE, "{}", Outcome::Succeeded(name.into()));
    let first = turn(&carried, ok("a"), Ok(&Facts::default()));
    assert_eq!(
        (first.carry.open.clone(), first.effects.len()),
        (vec!["b".into(), "c".into()], 0)
    );
    let second = turn(&first.carry, ok("b"), Ok(&Facts::default()));
    let last = turn(&second.carry, ok("c"), Ok(&Facts::default()));
    let pruned: Vec<_> = requests(&last)
        .iter()
        .map(|r| {
            (
                r.name.as_str(),
                r.key.as_str(),
                r.input.as_str(),
                r.deadline_ms,
            )
        })
        .collect();
    assert_eq!(
        pruned,
        [
            (PRUNE, "prune:r1", "r1", 30_000),
            (PRUNE, "prune:r2", "r2", 30_000)
        ]
    );
    assert_eq!(
        last.carry,
        Carry {
            last_fired: Some(7),
            ..Carry::default()
        }
    );
}

#[test_id(tuuwsx3)]
#[test]
fn a_failed_timed_out_or_lost_removal_leaves_open_and_prunes_nothing_for_its_repository() {
    for outcome in [
        Outcome::Failed("x not removed, see the log".into()),
        Outcome::TimedOut {
            lost_at_restart: false,
        },
        Outcome::TimedOut {
            lost_at_restart: true,
        },
    ] {
        let carried = reaping(&["x"], &[("x", "r")]);
        let d = turn(
            &carried,
            answered(REMOVE_SCRATCH, "x", outcome),
            Ok(&Facts::default()),
        );
        assert!(requests(&d).is_empty());
        assert_eq!(
            d.carry,
            Carry {
                last_fired: Some(7),
                ..Carry::default()
            }
        );
    }
}

#[test_id(thw38wf)]
#[test]
fn a_shadowed_removal_changes_nothing_and_an_answer_after_the_pass_ended_or_a_stray_one_is_let_pass(
) {
    let carried = reaping(&["x"], &[]);
    let d = turn(
        &carried,
        answered(DESTROY_WORKTREE, "{}", Outcome::Shadowed),
        Ok(&Facts::default()),
    );
    assert_eq!((d.carry, d.effects.len()), (carried, 0));
    for effect in [PRUNE, DESTROY_WORKTREE, REMOVE_SCRATCH, "other"] {
        let d = turn(
            &Carry::default(),
            answered(effect, "x", Outcome::Succeeded("x".into())),
            Ok(&Facts::default()),
        );
        assert_eq!(
            (d.carry, d.effects.len()),
            (Carry::default(), 0),
            "{effect}"
        );
    }
}

#[test_id(tll4iuj)]
#[test]
fn a_listing_or_scan_that_failed_or_is_not_one_changes_nothing() {
    let carried = reaping(&["x"], &[]);
    for outcome in [
        Outcome::Failed("no".into()),
        Outcome::TimedOut {
            lost_at_restart: true,
        },
        Outcome::Succeeded("not json".into()),
    ] {
        for input in [
            serde_json::to_string(&ObserveIn::default()).unwrap(),
            rows_input(&[]),
        ] {
            let d = turn(
                &carried,
                answered(OBSERVE, &input, outcome.clone()),
                Ok(&Facts::default()),
            );
            assert_eq!(
                (d.carry, d.effects.len(), d.next_wake_ms),
                (carried.clone(), 0, None)
            );
        }
    }
}

#[test_id(tc8lcb3)]
#[test]
fn the_next_wake_is_the_slot_or_the_soonest_moment_a_kept_entry_stops_being_kept() {
    let slot = config().calendar.next_after(NOW);
    let slot = slot..slot + 120_000;
    let rows: BTreeMap<String, String> = [("live".to_string(), "WORKING".to_string())].into();
    let snap = |entries| Snapshot { entries };
    let ageing = snap(vec![
        entry("loose", None, MAX_AGE_H * HOUR - 60),
        entry("live", None, 0),
    ]);
    assert_eq!(due(&config(), &ageing, &rows, NOW), Some(NOW + 60_000));
    let d = scanned(&Carry::default(), &[("live", "WORKING")], ageing.entries);
    assert_eq!(d.next_wake_ms, Some(NOW + 60_000));
    let quiet = scanned(
        &Carry::default(),
        &[("live", "WORKING")],
        vec![entry("live", None, 0)],
    );
    assert!(slot.contains(&quiet.next_wake_ms.unwrap()));
    let mut held = entry("h", None, 0);
    held.held = Some("a live holder record".into());
    assert_eq!(
        due(&config(), &snap(vec![held]), &BTreeMap::new(), NOW),
        Some(NOW + config().calendar.next_after(0))
    );
    assert_eq!(
        due(
            &config(),
            &snap(vec![entry(".h", None, 0), entry("live", None, 0)]),
            &rows,
            NOW
        ),
        None
    );
}

#[test_id(tv41c2b)]
#[test]
fn a_carry_a_release_before_journaled_is_read_whole_and_a_scan_in_its_reaping_phase_ends_it() {
    let old: Carry = serde_json::from_str(
        r#"{"phase":"reaping","last_fired":7,"open":["sp-a"],"roots":{"sp-a":"r"},"prune":["q"]}"#,
    )
    .unwrap();
    assert_eq!(
        old,
        Carry {
            prune: vec!["q".into()],
            ..reaping(&["sp-a"], &[("sp-a", "r")])
        }
    );
    assert_eq!(
        persisted(&Carry {
            listed: true,
            ids: "x".into(),
            ..old.clone()
        }),
        old
    );
    let d = scanned(
        &old,
        &[("sp-a", "DONE")],
        vec![entry("sp-a", Some("r"), 0)],
    );
    assert!(requests(&d).is_empty());
    assert_eq!(
        d.carry,
        Carry {
            last_fired: Some(7),
            ..Carry::default()
        }
    );
}

#[test_id(tjhomrp)]
#[test]
fn every_carry_field_survives_the_declared_rows() {
    let carry = Carry {
        phase: Phase::Reaping,
        last_fired: Some(7),
        open: vec!["sp-a".into()],
        roots: BTreeMap::from([("sp-a".to_string(), "r".to_string())]),
        prune: vec!["r".into()],
        listed: true,
        ids: "sp-a,sp-b".into(),
    };
    let body = serde_json::to_string(&carry).unwrap();
    let rows = task_kernel::decide::split::<Decide>(&body);
    let back: Carry = serde_json::from_str(&task_kernel::decide::join::<Decide>(&rows)).unwrap();
    assert_eq!(back, carry);
}
