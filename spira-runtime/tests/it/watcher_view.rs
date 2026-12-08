use std::sync::{Arc, Mutex};

use runtime::event::EventKind;
use runtime::taskrig::TaskRig;
use spira_runtime::tasks::a::kit;
use spira_runtime::watchers::view::*;

fn registration() -> runtime::Registration {
    View {
        interval_ms: 3000,
        forget_secs: 99,
        enabled: true,
    }
    .registration()
}

fn dismissed_a() -> Dismissed {
    Dismissed {
        ids: vec!["a".into()],
        absent: Default::default(),
    }
}

fn a_review_seeded_then_ended() -> TaskRig {
    let live = Arc::new(Mutex::new(vec!["s".to_string()]));
    let seen = live.clone();
    let mut r = TaskRig::new(1, registration())
        .unwrap()
        .double(OBSERVE, move |input| {
            let snap = Snapshot {
                seed: input == SEED,
                live: Some(seen.lock().unwrap().clone()),
                error: None,
                dismissed: dismissed_a(),
            };
            Ok(serde_json::to_string(&snap).unwrap())
        })
        .double(FLIP, |to| Ok(to.into()))
        .double(FORGET, |f| Ok(f.into()));
    r.advance(1_000_000).unwrap();
    let (_, stream, boot) = View::boot();
    r.tick(stream, boot).unwrap();
    r.advance(50_000).unwrap();
    live.lock().unwrap().clear();
    r
}

#[test_id(txlarfw)]
#[test]
fn the_carry_is_kept_as_rows_and_not_as_one_whole_row() {
    let rows = kit::assert_kept_as_rows(&a_review_seeded_then_ended(), NAME);
    for k in ["want", "absent/a"] {
        assert!(rows.iter().any(|r| r == k), "{k} missing from {rows:?}");
    }
}

#[test_id(tuhvtfz)]
#[test]
fn a_boot_flips_the_cockpit_when_the_review_it_was_showing_ends_and_keeps_the_absence_clock() {
    kit::assert_boot_matches_an_unstopped_run(
        a_review_seeded_then_ended,
        registration,
        STREAM,
        EventKind::new(TICK, ""),
    );
}

fn asks_over_ten_minutes(live: Vec<String>) -> usize {
    asks_after(0, move |_| Some(live.clone()))
}

/// How many times the daemon is asked in the ten minutes after its `skip`th answer; `answer` is given the ask's number from 1 and `None` is a daemon that did not answer.
fn asks_after(
    skip: usize,
    answer: impl Fn(usize) -> Option<Vec<String>> + Send + Sync + 'static,
) -> usize {
    let asked = Arc::new(Mutex::new(0usize));
    let counted = asked.clone();
    let mut rig = TaskRig::new(
        1,
        spira_runtime::waking(
            spira_runtime::tasks::all()
                .find(|t| t.name == NAME)
                .unwrap(),
            &spira_runtime::settings::fixture(),
            registration(),
        ),
    )
    .unwrap()
    .with_sweep()
    .double(OBSERVE, move |input| {
        let n = {
            let mut n = counted.lock().unwrap();
            *n += 1;
            *n
        };
        let live = answer(n);
        let snap = Snapshot {
            seed: input == SEED,
            error: live.is_none().then(|| "no daemon answered".to_string()),
            live,
            dismissed: Default::default(),
        };
        Ok(serde_json::to_string(&snap).unwrap())
    })
    .double(FLIP, |to| Ok(to.into()))
    .double(FORGET, |f| Ok(f.into()));
    let (_, stream, boot) = View::boot();
    rig.tick(stream, boot).unwrap();
    while *asked.lock().unwrap() < skip {
        rig.advance(1_000).unwrap();
    }
    let before = *asked.lock().unwrap();
    rig.advance(600_000).unwrap();
    let n = *asked.lock().unwrap() - before.min(skip);
    n
}

#[test_id(tj35rga)]
#[test]
fn the_view_asks_the_review_daemon_again_only_while_a_review_is_live() {
    assert_eq!(
        asks_over_ten_minutes(vec![]),
        1,
        "no review live: the one look at boot, then the files wake it"
    );
    assert!(
        asks_over_ten_minutes(vec!["s".into()]) > 10,
        "a review live is looked at every interval"
    );
}

#[test_id(ty0lph4)]
#[test]
fn a_daemon_that_does_not_answer_is_asked_again_only_while_a_review_was_open() {
    assert_eq!(
        asks_after(0, |_| None),
        1,
        "no review and no daemon: the one look at boot, then the files wake it"
    );
    assert!(
        asks_after(2, |n| (n <= 2).then(|| vec!["s".to_string()])) > 10,
        "a review was open when the daemon stopped answering: it must still be seen to end"
    );
}
