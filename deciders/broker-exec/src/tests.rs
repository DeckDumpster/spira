use decider::{Asked, Outcome};
use serde_json::json;

use super::*;

const NOW_MS: u64 = 10_000_000;

fn row(id: &str, bound_ms: u64, started_at: u64) -> Value {
    json!({"id": id, "bound_ms": bound_ms, "started_at": started_at})
}

fn facts(queued: &[Value], running: &[Value]) -> Facts {
    Facts {
        reads: [
            (QUEUED.to_string(), serde_json::to_string(queued).unwrap()),
            (RUNNING.to_string(), serde_json::to_string(running).unwrap()),
        ]
        .into(),
        ..Facts::default()
    }
}

fn turn(event: &Event, facts: Result<&Facts, &str>, now_ms: u64) -> Decision<Option<u32>> {
    Decide::default().decide(&Input {
        event,
        now_ms,
        facts,
        delivered: &[],
        carried: &None,
        config: &(),
    })
}

fn woke(queued: &[Value], running: &[Value]) -> Decision<Option<u32>> {
    turn(&Event::Woke, Ok(&facts(queued, running)), NOW_MS)
}

fn runs(d: &Decision<Option<u32>>) -> Vec<&Request> {
    d.effects
        .iter()
        .map(|e| match e {
            Effect::Request(r) if r.name == RUN => r,
            other => panic!("{other:?}"),
        })
        .collect()
}

fn job(r: &Request) -> Job {
    serde_json::from_str(&r.input).unwrap()
}

/// A running request that went stale `ago_ms` before the turn, under a bound of `bound_ms`.
fn stale(id: &str, bound_ms: u64, ago_ms: u64) -> Value {
    row(id, bound_ms, (NOW_MS - ago_ms - STALE_GRACE_MS - bound_ms) / 1000)
}

#[test_id(tr8fdwo)]
#[test]
fn a_queued_request_is_run_keyed_on_its_id_with_its_bound_plus_the_margin_as_deadline() {
    let d = woke(&[row("r1", 30_000, 0)], &[]);
    let asked = runs(&d);
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].key, "broker.exec:r1");
    assert_eq!(asked[0].deadline_ms, 30_000 + MARGIN_MS);
    assert_eq!(
        job(asked[0]),
        Job { id: "r1".into(), bound_ms: 30_000, ..Job::default() }
    );
    assert_eq!((d.carry, d.next_wake_ms), (None, None));
}

#[test_id(tsjhn5t)]
#[test]
fn a_running_request_past_its_bound_and_the_grace_is_run_as_stale_keyed_apart_with_only_the_margin() {
    let d = woke(&[], &[stale("r2", 900_000, 1)]);
    let asked = runs(&d);
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].key, "broker.exec:r2:stale");
    assert_eq!(asked[0].deadline_ms, MARGIN_MS);
    assert!(job(asked[0]).stale);
    assert_eq!(job(asked[0]).bound_ms, 900_000);
}

#[test_id(tpih8ch)]
#[test]
fn a_request_both_queued_and_stale_gets_two_distinct_keys_and_queued_ones_come_first_in_listed_order() {
    let d = woke(
        &[row("b", 1, 0), row("a", 1, 0)],
        &[stale("c", 1, 1), stale("b", 1, 1)],
    );
    let keys: Vec<&str> = runs(&d).iter().map(|r| r.key.as_str()).collect();
    assert_eq!(
        keys,
        ["broker.exec:b", "broker.exec:a", "broker.exec:c:stale", "broker.exec:b:stale"]
    );
}

#[test_id(tqqctc1)]
#[test]
fn a_running_request_not_yet_stale_is_left_and_the_wake_is_the_earliest_time_one_becomes_so() {
    let soon = row("soon", 100_000, NOW_MS / 1000);
    let later = row("later", 500_000, NOW_MS / 1000);
    let d = woke(&[], &[later, soon]);
    assert!(d.effects.is_empty(), "{:?}", d.effects);
    assert_eq!(d.next_wake_ms, Some(NOW_MS + 100_000 + STALE_GRACE_MS));
}

#[test_id(t6wvzl6)]
#[test]
fn a_request_is_stale_from_the_time_its_bound_and_grace_end_so_the_wake_at_that_time_finds_it_stale() {
    let r = row("edge", 1_000, 0);
    let at = stale_at(&r);
    let running = facts(&[], std::slice::from_ref(&r));
    let early = turn(&Event::Woke, Ok(&running), at - 1);
    assert!(early.effects.is_empty());
    assert_eq!(early.next_wake_ms, Some(at));
    let woken = turn(&Event::Woke, Ok(&running), at);
    assert_eq!(runs(&woken).len(), 1);
    assert_eq!(woken.next_wake_ms, None, "the wake it was woken by is not asked for again");
}

#[test_id(trg52aw)]
#[test]
fn nothing_queued_or_running_asks_nothing_and_wakes_for_nothing() {
    let d = woke(&[], &[]);
    assert_eq!((d.effects, d.next_wake_ms), (vec![], None));
}

#[test_id(tgsmxxr)]
#[test]
fn the_two_lists_are_declared_as_the_stores_queued_and_running_work_requests() {
    let asks = Decide::default().declares().to_vec();
    let argv = |state: &str| ["work-request", "list", "--state", state].map(Arg::text).to_vec();
    assert_eq!(
        asks,
        [Ask::read(QUEUED, argv("queued")), Ask::read(RUNNING, argv("running"))]
    );
    assert_eq!(Decide::min_gap_ms(&()), CADENCE_MS);
}

#[test_id(til2ian)]
#[test]
fn facts_the_store_could_not_give_or_that_are_unreadable_run_nothing_and_ask_again_a_minute_later() {
    let down = turn(&Event::Woke, Err("the store is down"), NOW_MS);
    let unreadable = Facts {
        reads: [
            (QUEUED.to_string(), "not json".to_string()),
            (RUNNING.to_string(), "[]".to_string()),
        ]
        .into(),
        ..Facts::default()
    };
    let garbled = turn(&Event::Woke, Ok(&unreadable), NOW_MS);
    let missing = turn(&Event::Woke, Ok(&Facts::default()), NOW_MS);
    for d in [down, garbled, missing] {
        assert!(d.effects.is_empty());
        assert_eq!((d.carry, d.next_wake_ms), (Some(1), decider::retry_at_ms(1, NOW_MS)));
    }
}

#[test_id(tknz0x7)]
#[test]
fn a_store_that_stays_unreadable_stops_being_retried_and_a_read_starts_the_count_again() {
    let spent = Decide::default().decide(&Input {
        event: &Event::Woke,
        now_ms: NOW_MS,
        facts: Err("the store is down"),
        delivered: &[],
        carried: &Some(decider::RETRIES),
        config: &(),
    });
    assert_eq!(spent.next_wake_ms, None);
    assert_eq!(woke(&[], &[]).carry, None);
}

#[test_id(tbhx417)]
#[test]
fn the_end_of_a_run_changes_nothing_whether_it_failed_timed_out_was_lost_at_a_restart_or_was_shadowed() {
    let held = facts(&[row("r1", 5_000, 0)], &[stale("r2", 5_000, 1)]);
    for outcome in [
        Outcome::Succeeded("r1: ran, exit 0".into()),
        Outcome::Failed("r1: take: store down".into()),
        Outcome::TimedOut { lost_at_restart: false },
        Outcome::TimedOut { lost_at_restart: true },
        Outcome::Shadowed,
    ] {
        let event = Event::Answered {
            asked: Asked { name: RUN.into(), input: "{}".into() },
            outcome: outcome.clone(),
        };
        let d = turn(&event, Ok(&held), NOW_MS);
        assert_eq!((d.effects, d.carry, d.next_wake_ms), (vec![], None, None), "{outcome:?}");
    }
}

#[test_id(tuncf6a)]
#[test]
fn a_run_lost_at_a_restart_leaves_its_request_to_be_finished_stale_at_its_bound_not_run_again() {
    let taken = row("r1", 30_000, NOW_MS / 1000);
    let lost = Event::Answered {
        asked: Asked { name: RUN.into(), input: serde_json::to_string(&entry(&taken)).unwrap() },
        outcome: Outcome::TimedOut { lost_at_restart: true },
    };
    let running = facts(&[], std::slice::from_ref(&taken));
    let after_loss = turn(&lost, Ok(&running), NOW_MS);
    assert!(after_loss.effects.is_empty());

    let wake_at = NOW_MS + 30_000 + STALE_GRACE_MS;
    let before = turn(&Event::Woke, Ok(&running), NOW_MS + 1);
    assert_eq!((before.effects.len(), before.next_wake_ms), (0, Some(wake_at)));
    let at_bound = turn(&Event::Woke, Ok(&running), wake_at + 1);
    let finished = runs(&at_bound);
    assert_eq!(finished.len(), 1);
    assert_eq!(finished[0].key, "broker.exec:r1:stale");
    assert!(job(finished[0]).stale);
}
