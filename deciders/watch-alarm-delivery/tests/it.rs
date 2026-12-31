//! `watch.alarm_delivery` through the scheduler's own call path, on a set clock: what Grafana
//! counts in, the one condition out.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use deciders::watch_alarm_delivery::{
    Decide, Snapshot, DOWN_AFTER_MS, EVERY_MS, OBSERVE, QUIET_MS,
};
use runtime::taskrig::TaskRig;
use task_kernel::answers::WATCH_PUBLISH;

use super::registration_with_boot;

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");

const UP: fn(u64, u64) -> Snapshot = |made, failed| Snapshot::Up {
    made,
    failed,
    test_post: None,
};

fn probed(made: u64, failed: u64, taken: bool) -> Snapshot {
    Snapshot::Up {
        made,
        failed,
        test_post: Some(taken),
    }
}

fn down() -> Snapshot {
    Snapshot::Down {
        addr: "192.0.2.7:3000".into(),
    }
}

/// The publishes made by the end of each minute in which Grafana reads as `reads`, in turn.
fn minutes(reads: Vec<Snapshot>) -> Vec<Vec<String>> {
    let (_, reg, (stream, tick)) = registration_with_boot::<Decide>(
        DECLARATION,
        ROW,
        &[
            ("SPIRA_METRICS_GRAFANA_ADDR", "192.0.2.7:3000"),
            ("SPIRA_METRICS_DATA", "data"),
        ],
    );
    let answers: Vec<String> = reads
        .iter()
        .map(|r| serde_json::to_string(r).unwrap())
        .collect();
    let at = Arc::new(AtomicUsize::new(0));
    let mut rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .double(OBSERVE, move |_| {
            Ok(answers[at.fetch_add(1, Ordering::SeqCst).min(answers.len() - 1)].clone())
        })
        .double(WATCH_PUBLISH, |_| Ok("published".into()));
    (0..reads.len())
        .map(|minute| {
            match minute {
                0 => rig.tick(stream, tick.clone()).map(|_| ()).unwrap(),
                _ => rig.advance(EVERY_MS).map(|_| ()).unwrap(),
            }
            rig.requested()
                .iter()
                .filter(|q| q.name == WATCH_PUBLISH)
                .map(|q| q.input.clone())
                .collect()
        })
        .collect()
}

#[test_id(t3kq8vd)]
#[test]
fn a_grafana_that_stays_down_is_said_once_within_ten_minutes_and_cleared_when_it_delivers() {
    let mut reads = vec![down(); 9];
    reads.push(probed(0, 0, true));

    let said = minutes(reads);

    let due = (DOWN_AFTER_MS / EVERY_MS) as usize;
    assert!(due * EVERY_MS as usize <= 600_000);
    assert!(said[due - 1].is_empty(), "a restart is not an outage");
    assert_eq!(said[due].len(), 1, "{:?}", said[due]);
    assert!(
        said[due][0].contains("Grafana is down") && said[due][0].contains("since 19"),
        "{}",
        said[due][0]
    );
    assert_eq!(said[8].len(), 1, "one notice while it stands");
    assert!(
        said[9][1].contains(r#""clear":["all"]"#),
        "{:?}",
        said[9]
    );
}

#[test_id(t9wm4ha)]
#[test]
fn posts_that_fail_with_grafana_up_are_one_notice_until_one_is_taken_and_none_fails_for_a_while() {
    let quiet = (QUIET_MS / EVERY_MS) as usize;
    let mut reads = vec![UP(4, 0), UP(5, 1), UP(9, 5), down(), UP(10, 5), UP(12, 6)];
    let last_lost = reads.len() - 1;
    reads.extend(vec![UP(13, 6); quiet + 1]);

    let said = minutes(reads);

    assert!(said[0].is_empty(), "posts that are taken say nothing");
    assert_eq!(said[1].len(), 1, "the first failed minute says it");
    assert!(
        said[1][0].contains("posts to the alarm receiver are failing"),
        "{}",
        said[1][0]
    );
    assert_eq!(
        said[last_lost + quiet - 1].len(),
        1,
        "more failures, a blip and a success between failures add nothing"
    );
    let cleared = &said[last_lost + quiet];
    assert!(cleared[1].contains(r#""clear":["all"]"#), "{cleared:?}");
}

#[test_id(t6hr2cn)]
#[test]
fn a_restarted_grafanas_counters_are_read_from_nothing_and_failures_beside_successes_count() {
    let said = minutes(vec![UP(50, 0), UP(3, 1)]);

    assert_eq!(said[1].len(), 1, "{:?}", said[1]);
}

#[test_id(t4ze1pb)]
#[test]
fn a_quiet_grafana_that_has_taken_nothing_since_a_failure_keeps_the_notice() {
    let mut reads = vec![UP(0, 0)];
    reads.extend(vec![UP(1, 1); 2 * (QUIET_MS / EVERY_MS) as usize]);

    let said = minutes(reads);

    assert_eq!(said.last().unwrap().len(), 1);
    let old = minutes(vec![UP(9, 1); 2]);
    assert!(old[1].is_empty(), "a failure from before the first read: {old:?}");
}

#[test_id(t7gd4ws)]
#[test]
fn a_refused_test_post_is_told_within_ten_minutes_though_grafana_posted_nothing() {
    let due = (DOWN_AFTER_MS / EVERY_MS) as usize;
    assert!(due * EVERY_MS as usize <= 600_000);

    let said = minutes(vec![probed(0, 0, false); due + 1]);

    assert!(said[due - 1].is_empty(), "a restart is not an outage");
    assert!(
        said[due][0].contains("posts to the alarm receiver are failing"),
        "{:?}",
        said[due]
    );
    let blips = (0..2 * due).map(|i| probed(0, 0, i % 2 == 1)).collect();
    assert!(minutes(blips).last().unwrap().is_empty());
    let mut apart = vec![probed(0, 0, false)];
    apart.extend(vec![down(); due - 1]);
    apart.push(probed(0, 0, false));
    assert!(
        minutes(apart).last().unwrap().is_empty(),
        "an outage between two refusals is not refusal"
    );
}

#[test_id(t2xk9bn)]
#[test]
fn a_taken_test_post_clears_the_notice_with_no_alarm_posted_restarted_or_not() {
    let quiet = (QUIET_MS / EVERY_MS) as usize;
    for (restart, after) in [(false, (9, 5)), (true, (0, 0))] {
        let mut reads = vec![probed(9, 5, false); 2 * quiet];
        let last_refused = reads.len() - 1;
        if restart {
            reads.push(down());
        }
        reads.extend(vec![probed(after.0, after.1, true); quiet + 1]);

        let said = minutes(reads);

        assert_eq!(said[last_refused + quiet - 1].len(), 1, "{restart}");
        let cleared = said.last().unwrap();
        assert!(cleared[1].contains(r#""clear":["all"]"#), "{restart}: {cleared:?}");
    }
}

#[test_id(t8mf3qc)]
#[test]
fn a_restarted_grafana_whose_test_posts_are_still_refused_keeps_the_notice() {
    let quiet = (QUIET_MS / EVERY_MS) as usize;
    let mut reads = vec![probed(9, 5, false); quiet];
    reads.push(down());
    reads.extend(vec![probed(0, 0, false); 2 * quiet]);

    let said = minutes(reads);

    assert_eq!(said.last().unwrap().len(), 1, "raised once and never cleared");

    // Down first, so no post had failed when the outage was told.
    let due = (DOWN_AFTER_MS / EVERY_MS) as usize;
    for (back, text) in [
        (probed(0, 0, false), "posts to the alarm receiver are failing"),
        (UP(0, 0), "no post from it has been taken"),
    ] {
        let mut reads = vec![down(); due + 1];
        reads.extend(vec![back; 2 * quiet]);

        let said = minutes(reads);

        let said = said.last().unwrap();
        assert_eq!(said.len(), 2, "{said:?}");
        assert!(said[1].contains(text) && !said[1].contains(r#""clear":["all"]"#), "{said:?}");
    }
}
