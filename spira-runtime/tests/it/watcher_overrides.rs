use runtime::event::{EffectSpec, EventKind, StreamKey};
use runtime::journal::{EffectRow, Journal, Turn};
use runtime::taskrig::TaskRig;
use spira_runtime::tasks::a::kit;
use spira_runtime::watchers::overrides::*;
use spira_runtime::watchers::WATCH_PUBLISH;

fn registration() -> runtime::Registration {
    Overrides {
        interval_ms: 60_000,
    }
    .registration()
}

fn a_failed_pass_already_said() -> TaskRig {
    let mut r = TaskRig::new(1, registration())
        .unwrap()
        .double(APPLY, |_| {
            Err("overrides: ghost: bead sp-x is not in the store".into())
        })
        .double(WATCH_PUBLISH, |l| Ok(l.into()));
    r.tick(STREAM, EventKind::new(TICK, "")).unwrap();
    assert!(
        r.requested().iter().any(|q| q.name == WATCH_PUBLISH),
        "the scenario must have published the failure"
    );
    r.clock.advance(1);
    r
}

#[test_id(t5xx9ks)]
#[test]
fn the_carry_is_kept_as_rows_and_not_as_one_whole_row() {
    let rows = kit::assert_kept_as_rows(&a_failed_pass_already_said(), NAME);
    assert!(rows.iter().any(|k| k == "watch"), "{rows:?}");
}

#[test_id(ts76zkb)]
#[test]
fn a_boot_does_not_publish_the_same_failed_pass_again() {
    kit::assert_boot_matches_an_unstopped_run(
        a_failed_pass_already_said,
        registration,
        STREAM,
        EventKind::new(TICK, ""),
    );
}

#[test_id(tuw9ksy)]
#[test]
fn an_apply_lost_at_a_restart_publishes_no_failure() {
    let mut rig = TaskRig::new(1, registration())
        .unwrap()
        .double(WATCH_PUBLISH, |l| Ok(l.into()));
    // The tick's pass is a probe, so only an earlier release can have left its row open.
    let spec = EffectSpec::keyed(APPLY, "overrides:apply:0", "0", 120_000);
    let row = EffectRow {
        task: NAME.into(),
        ekey: spec.key.clone(),
        request_id: "earlier/apply".into(),
        stream: StreamKey(STREAM.into()),
        spec,
        requested_at: 0,
        deadline_at: 120_000,
    };
    rig.journal
        .commit(&Turn {
            effects: vec![row],
            ..Default::default()
        })
        .unwrap();
    rig.reopen(registration()).unwrap();
    rig.run_until_idle().unwrap();
    let said: Vec<&str> = rig
        .requested()
        .iter()
        .filter(|q| q.name == WATCH_PUBLISH)
        .map(|q| q.input.as_str())
        .collect();
    assert!(said.is_empty(), "{said:?}");
    assert!(!rig.wide_set("overrides.failed"));
}
