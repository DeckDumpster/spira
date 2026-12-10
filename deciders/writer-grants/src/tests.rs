use super::*;
use decider::{Asked, Facts};

const INTERVAL_MS: u64 = 60_000;
const NOW_MS: u64 = 1_000_000;

fn config() -> Config {
    Config {
        interval_ms: INTERVAL_MS,
    }
}

fn snap(f: impl FnOnce(&mut Snapshot)) -> Snapshot {
    let mut s = Snapshot {
        checked_at: Some(1),
        writer: true,
        ..Snapshot::default()
    };
    f(&mut s);
    s
}

fn woke(verdict: &Snapshot, carry: &Carry, now_ms: u64) -> Decision<Carry> {
    let facts = Facts {
        reads: [(VERDICT.to_string(), serde_json::to_string(verdict).unwrap())].into(),
        ..Facts::default()
    };
    Decide::default().decide(&Input {
        event: &Event::Woke,
        now_ms,
        facts: Ok(&facts),
        delivered: &[],
        carried: carry,
        config: &config(),
    })
}

fn answered(event: Event, carry: &Carry, now_ms: u64) -> Decision<Carry> {
    let facts = Facts::default();
    Decide::default().decide(&Input {
        event: &event,
        now_ms,
        facts: Ok(&facts),
        delivered: &[],
        carried: carry,
        config: &config(),
    })
}

fn changes(d: &Decision<Carry>) -> Vec<&conditions::Change> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Publish(c) => Some(c),
            _ => None,
        })
        .collect()
}

fn probes(d: &Decision<Carry>) -> Vec<&Request> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Probe(r) => Some(r),
            _ => None,
        })
        .collect()
}

/// The decision for a verdict that carries an error, once the probe beside it is answered.
fn beside_activation(verdict: &Snapshot, carry: &Carry, activating: bool) -> Decision<Carry> {
    let asked = woke(verdict, carry, NOW_MS);
    let probe = probes(&asked)[0].clone();
    answered(
        Event::Answered {
            asked: Asked {
                name: probe.name,
                input: probe.input,
            },
            outcome: Outcome::Succeeded(activating.to_string()),
        },
        carry,
        NOW_MS + 1,
    )
}

#[test_id(tm4fm5x)]
#[test]
fn a_missing_grant_is_held_naming_the_table() {
    let d = woke(
        &snap(|s| s.missing = vec!["beads".into()]),
        &Carry::default(),
        NOW_MS,
    );
    let held = changes(&d);
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].prefix, "watch/writer-grants");
    assert_eq!(held[0].set.keys().collect::<Vec<_>>(), ["all"]);
    assert!(held[0].set["all"]
        .text
        .contains("lacks write grants on beads"));
    assert_eq!(d.carry.watch.held.len(), 1);
}

#[test_id(t54db2x)]
#[test]
fn each_table_without_a_grant_is_a_condition_of_its_own() {
    let d = woke(
        &snap(|s| s.missing = vec!["beads".into(), "events".into()]),
        &Carry::default(),
        NOW_MS,
    );
    let ids: Vec<_> = d.carry.watch.held.iter().map(|h| h.id.as_str()).collect();
    assert_eq!(ids, ["missing:beads", "missing:events"]);
}

#[test_id(tf8o946)]
#[test]
fn an_unreadable_grant_list_is_asked_beside_the_activation_and_held_as_cannot_check() {
    let verdict = snap(|s| s.error = Some("boom".into()));
    let asked = woke(&verdict, &Carry::default(), NOW_MS);
    assert!(changes(&asked).is_empty());
    assert_eq!(probes(&asked).len(), 1);
    assert_eq!(probes(&asked)[0].name, OBSERVE);
    let d = beside_activation(&verdict, &Carry::default(), false);
    let held = changes(&d);
    assert!(held[0].set["all"].text.contains("cannot check"), "{held:?}");
    assert!(held[0].set["all"].text.contains("boom"));
}

#[test_id(tbpv0za)]
#[test]
fn an_unreadable_list_during_an_activation_holds_nothing() {
    let verdict = snap(|s| s.error = Some("restarting".into()));
    let d = beside_activation(&verdict, &Carry::default(), true);
    assert!(d.effects.is_empty());
    assert_eq!(d.carry, Carry::default());
}

#[test_id(tbr0j70)]
#[test]
fn an_unreadable_list_during_an_activation_leaves_what_stands_held() {
    let held = woke(
        &snap(|s| s.missing = vec!["t".into()]),
        &Carry::default(),
        NOW_MS,
    );
    let verdict = snap(|s| s.error = Some("restarting".into()));
    let d = beside_activation(&verdict, &held.carry, true);
    assert!(d.effects.is_empty());
    assert_eq!(d.carry, held.carry);
}

#[test_id(tlyxjz2)]
#[test]
fn nothing_is_held_before_the_servers_startup_check() {
    let d = woke(&Snapshot::default(), &Carry::default(), NOW_MS);
    assert!(d.effects.is_empty());
    let checked = Snapshot {
        checked_at: Some(1),
        missing: vec!["beads".into()],
        ..Snapshot::default()
    };
    assert_eq!(changes(&woke(&checked, &Carry::default(), NOW_MS)).len(), 1);
    let errored = Snapshot {
        error: Some("not yet".into()),
        ..Snapshot::default()
    };
    let d = woke(&errored, &Carry::default(), NOW_MS);
    assert!(d.effects.is_empty() && d.carry == Carry::default());
}

#[test_id(tc4t4i2)]
#[test]
fn a_clean_verdict_after_a_missing_grant_clears_the_condition() {
    let held = woke(
        &snap(|s| s.missing = vec!["t".into()]),
        &Carry::default(),
        NOW_MS,
    );
    let d = woke(&snap(|_| {}), &held.carry, NOW_MS + INTERVAL_MS);
    assert_eq!(changes(&d)[0].clear, ["all"]);
    assert!(d.carry.watch.held.is_empty());
}

#[test_id(tr2oqr8)]
#[test]
fn a_verdict_that_changes_nothing_publishes_nothing() {
    let held = woke(
        &snap(|s| s.missing = vec!["t".into()]),
        &Carry::default(),
        NOW_MS,
    );
    assert_eq!(changes(&held).len(), 1);
    let d = woke(
        &snap(|s| s.missing = vec!["t".into()]),
        &held.carry,
        NOW_MS + INTERVAL_MS,
    );
    assert!(d.effects.is_empty());
}

#[test_id(tsxzcts)]
#[test]
fn an_unreadable_fact_or_answer_changes_nothing_and_the_wake_is_still_armed() {
    let held = woke(
        &snap(|s| s.missing = vec!["t".into()]),
        &Carry::default(),
        NOW_MS,
    );
    let refused = Decide::default().decide(&Input {
        event: &Event::Woke,
        now_ms: NOW_MS,
        facts: Err("the store is down"),
        delivered: &[],
        carried: &held.carry,
        config: &config(),
    });
    assert!(refused.effects.is_empty() && refused.carry == held.carry);
    assert_eq!(refused.next_wake_ms, Some(NOW_MS + INTERVAL_MS));
    let facts = Facts {
        reads: [(VERDICT.to_string(), "not a verdict".to_string())].into(),
        ..Facts::default()
    };
    let garbled = Decide::default().decide(&Input {
        event: &Event::Woke,
        now_ms: NOW_MS,
        facts: Ok(&facts),
        delivered: &[],
        carried: &held.carry,
        config: &config(),
    });
    assert!(garbled.effects.is_empty() && garbled.carry == held.carry);
}

#[test_id(t7j3ayd)]
#[test]
fn a_failed_probe_changes_nothing() {
    let verdict = snap(|s| s.error = Some("boom".into()));
    let asked = woke(&verdict, &Carry::default(), NOW_MS);
    let probe = probes(&asked)[0].clone();
    let d = answered(
        Event::Answered {
            asked: Asked {
                name: probe.name,
                input: probe.input,
            },
            outcome: Outcome::Failed("no record".into()),
        },
        &Carry::default(),
        NOW_MS,
    );
    assert!(d.effects.is_empty() && d.carry == Carry::default());
    assert_eq!(d.next_wake_ms, None);
}

#[test_id(txvcy1z)]
#[test]
fn a_wake_asks_again_a_period_later_and_an_answer_arms_none() {
    let d = woke(&snap(|_| {}), &Carry::default(), NOW_MS);
    assert_eq!(d.next_wake_ms, Some(NOW_MS + INTERVAL_MS));
    let verdict = snap(|s| s.error = Some("boom".into()));
    assert_eq!(beside_activation(&verdict, &Carry::default(), false).next_wake_ms, None);
}

#[test_id(tw49d2y)]
#[test]
fn the_probe_carries_what_is_held_so_a_restarted_publisher_says_it_again() {
    let held = woke(
        &snap(|s| s.missing = vec!["t".into()]),
        &Carry::default(),
        NOW_MS,
    );
    let verdict = snap(|s| s.error = Some("boom".into()));
    let asked = woke(&verdict, &held.carry, NOW_MS);
    let input: serde_json::Value = serde_json::from_str(&probes(&asked)[0].input).unwrap();
    assert_eq!(input["prefix"], "watch/writer-grants");
    assert!(input["published"]["all"]["text"]
        .as_str()
        .unwrap()
        .contains("lacks write grants on t"));
}

#[test_id(tis1u77)]
#[test]
fn a_publish_lost_with_a_stopping_process_is_said_again_while_still_held() {
    let held = woke(
        &snap(|s| s.missing = vec!["t".into()]),
        &Carry::default(),
        NOW_MS,
    );
    let lost = changes(&held)[0].clone();
    let timed_out = Event::Answered {
        asked: Asked {
            name: PUBLISH.into(),
            input: serde_json::to_string(&lost).unwrap(),
        },
        outcome: Outcome::TimedOut {
            lost_at_restart: true,
        },
    };
    assert_eq!(changes(&answered(timed_out.clone(), &held.carry, NOW_MS)).len(), 1);
    assert!(changes(&answered(timed_out, &Carry::default(), NOW_MS)).is_empty());
}

#[test_id(tl8zuqa)]
#[test]
fn the_decider_asks_the_stores_verdict_and_wakes_at_the_interval_of_its_declared_key() {
    assert_eq!(
        Decide::default().declares(),
        [Ask::read(VERDICT, vec![Arg::text("writer-grants")])]
    );
    let config = Decide::configure(&Values::of([(INTERVAL_KEY, "90")])).unwrap();
    assert_eq!(config, Config { interval_ms: 90_000 });
    assert!(Decide::configure(&Values::of([(INTERVAL_KEY, "0")])).is_err());
    let facts = Facts {
        reads: [(VERDICT.to_string(), serde_json::to_string(&snap(|_| {})).unwrap())].into(),
        ..Facts::default()
    };
    let d = Decide::default().decide(&Input {
        event: &Event::Woke,
        now_ms: NOW_MS,
        facts: Ok(&facts),
        delivered: &[],
        carried: &Carry::default(),
        config: &config,
    });
    assert_eq!(d.next_wake_ms, Some(NOW_MS + 90_000));
}
