// The overrides engine path: its row, composed by the service from the directory's declaration, is
// heard by the landing unit's end inside its gap, which a plain wake is held back by.

use runtime::event::{EventKind, TopicChanged, TOPIC_STREAM};
use runtime::taskrig::TaskRig;

fn rig() -> TaskRig {
    let settings = crate::settings();
    let reg = spira_runtime::registrations(&settings)
        .into_iter()
        .find(|r| r.name == deciders::overrides::NAME)
        .expect("overrides is a row of the service");
    let mut rig = TaskRig::new(1, reg)
        .unwrap()
        .with_sweep()
        .double(deciders::overrides::APPLY, |_| Ok(String::new()))
        .double(decider::PUBLISH, |_| Ok(String::new()));
    rig.tick("watch.overrides", EventKind::new("overrides.tick", ""))
        .unwrap();
    rig
}

fn ended(unit: &str) -> TopicChanged {
    TopicChanged {
        topic: format!("unit/{unit}/ran"),
        payload: "{}".into(),
    }
}

fn applied(rig: &TaskRig) -> Vec<(String, bool)> {
    rig.requested()
        .iter()
        .filter(|q| q.name == deciders::overrides::APPLY)
        .map(|q| (q.key.clone(), q.journaled))
        .collect()
}

#[test_id(t78i8ud)]
#[test]
fn the_end_of_the_land_leg_is_applied_at_once_though_the_boot_pass_began_a_moment_before() {
    let mut rig = rig();
    assert_eq!(applied(&rig).len(), 1, "{:?}", applied(&rig));
    rig.advance(1_000).unwrap();
    rig.deliver(
        TOPIC_STREAM,
        ended(deciders::overrides::LANDING_RUN_UNIT).kind(),
    )
    .unwrap();
    rig.advance(1_000).unwrap();
    let passes = applied(&rig);
    assert_eq!(passes.len(), 2, "{passes:?}");
    assert!(
        passes[1].0.starts_with("overrides:land:") && passes[1].1,
        "{passes:?}"
    );
}

#[test_id(trhraxv)]
#[test]
fn the_end_of_any_other_unit_inside_the_gap_asks_for_nothing() {
    let mut rig = rig();
    rig.advance(1_000).unwrap();
    rig.deliver(TOPIC_STREAM, ended("some-other.service").kind())
        .unwrap();
    rig.advance(1_000).unwrap();
    assert_eq!(applied(&rig).len(), 1, "{:?}", applied(&rig));
}
