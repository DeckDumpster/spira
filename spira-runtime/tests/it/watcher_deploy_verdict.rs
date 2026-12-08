use std::sync::{Arc, Mutex};

use runtime::event::EventKind;
use runtime::taskrig::TaskRig;
use spira_runtime::tasks::a::kit;
use spira_runtime::watchers::deploy_verdict::*;

fn registration() -> runtime::Registration {
    DeployVerdict {
        deploy_giveup_secs: 100,
    }
    .registration()
}

fn tipped(tip: &str) -> Snapshot {
    Snapshot {
        repos: vec![(
            "r".into(),
            RepoObs {
                tip: Some(tip.into()),
                ..RepoObs::default()
            },
        )],
    }
}

/// A rig that has seen the forge tip move once, so its carry holds a deploy.
fn tip_moved() -> TaskRig {
    let world = Arc::new(Mutex::new(tipped("bdab763500000000")));
    let seen = world.clone();
    let mut r = TaskRig::new(1, registration())
        .unwrap()
        .double(OBSERVE, move |_| {
            Ok(serde_json::to_string(&*seen.lock().unwrap()).unwrap())
        })
        .double(OPERATOR_NOTE, |n| Ok(n.into()));
    r.tick(STREAM, EventKind::new(TICK, "")).unwrap();
    *world.lock().unwrap() = tipped("70bf904e00000000");
    r.clock.advance(1);
    r
}

#[test_id(t6xehpl)]
#[test]
fn the_carry_is_kept_as_rows_and_not_as_one_whole_row() {
    let rows = kit::assert_kept_as_rows(&tip_moved(), NAME);
    assert!(rows.iter().any(|k| k == "repos/r"), "{rows:?}");
}

#[test_id(tv55lxx)]
#[test]
fn a_boot_repeats_no_side_effect_of_a_tip_tracked_before_it_and_misses_nothing() {
    kit::assert_boot_matches_an_unstopped_run(
        tip_moved,
        registration,
        STREAM,
        EventKind::new(TICK, ""),
    );
}
