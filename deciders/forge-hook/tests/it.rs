//! `forge-hook` through the scheduler's own call path: the row composed from its directory's
//! declaration alone, hearing the Funnel state the source emits, telling the listener Funnel
//! returned once for each return, and resuming the state the earlier release journaled.

use deciders::forge_hook as fh;
use runtime::taskrig::TaskRig;
use runtime::EventKind;

use super::registration_with_row;

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");

fn registered() -> (task_declaration::Declaration, runtime::event::Registration) {
    registration_with_row::<fh::Decide>(DECLARATION, ROW, &[])
}

fn rig() -> TaskRig {
    TaskRig::new(1, registered().1)
        .expect("the row boots")
        .double(fh::FUNNEL_RETURNED, |_| Ok(String::new()))
        .double("watch.publish", |_| Ok(String::new()))
}

fn state(forwarding: bool, why: &str) -> EventKind {
    let body = fh::FunnelState {
        forwarding,
        unknown: false,
        why: why.into(),
        dormant: String::new(),
    };
    EventKind::new(fh::FUNNEL_STATE, &serde_json::to_string(&body).unwrap())
}

fn asked(rig: &TaskRig, name: &str) -> Vec<String> {
    rig.requested()
        .iter()
        .filter(|q| q.name == name)
        .map(|q| q.key.clone())
        .collect()
}

#[test_id(t1u3gbm)]
#[test]
fn the_directory_alone_declares_the_one_request_and_the_streams_the_row_journals_on() {
    let (declared, _) = registered();
    assert_eq!(declared.name, fh::NAME);
    assert_eq!(declared.effects, [fh::FUNNEL_RETURNED]);
    assert_eq!(declared.stream_name(), fh::STREAM);
    assert_eq!(declared.tick.as_deref(), Some(fh::BOOT));
    assert_eq!(declared.period, None, "a task runs on a cause, not on a period");
    assert!(declared.keys.is_empty() && declared.pools.is_empty());
}

#[test_id(t5t7bsm)]
#[test]
fn the_sources_state_reaches_the_decider_and_its_cause_reaches_the_listener_once_a_return() {
    let mut rig = rig();
    rig.deliver(fh::FUNNEL_STREAM, state(false, "no route")).unwrap();
    assert!(asked(&rig, "watch.publish").len() == 1, "{:?}", rig.requested());
    assert!(rig.requested().iter().any(|q| q.input.contains("no route")));
    rig.deliver(fh::FUNNEL_STREAM, state(true, "")).unwrap();
    assert_eq!(asked(&rig, fh::FUNNEL_RETURNED).len(), 1);
    rig.deliver(fh::FUNNEL_STREAM, state(true, "")).unwrap();
    assert_eq!(asked(&rig, fh::FUNNEL_RETURNED).len(), 1);
}

#[test_id(t27k5cj)]
#[test]
fn the_state_the_earlier_release_journaled_is_resumed_so_the_return_is_keyed_after_the_ones_met() {
    let (declared, reg) = registered();
    let mut rig = TaskRig::new(1, reg)
        .unwrap()
        .double(fh::FUNNEL_RETURNED, |_| Ok(String::new()))
        .double("watch.publish", |_| Ok(String::new()));
    let journaled = fh::Carry {
        forwarding: Some(false),
        returns: 3,
        rev: 4,
        ..fh::Carry::default()
    };
    rig.deliver(
        declared.stream_name().as_str(),
        EventKind::new(fh::STATE_TAG, &serde_json::to_string(&journaled).unwrap()),
    )
    .unwrap();
    rig.deliver(fh::FUNNEL_STREAM, state(true, "")).unwrap();
    assert_eq!(asked(&rig, fh::FUNNEL_RETURNED), ["forge-hook:returned:4"]);
}

#[test_id(t4usoh5)]
#[test]
fn a_return_the_scheduler_failed_to_tell_is_not_told_again_by_the_row_and_one_lost_at_a_restart_is_not_either() {
    let mut failed = TaskRig::new(1, registered().1)
        .unwrap()
        .double(fh::FUNNEL_RETURNED, |_| Err("no forge.changed source is running here".into()))
        .double("watch.publish", |_| Ok(String::new()));
    failed.deliver(fh::FUNNEL_STREAM, state(false, "no route")).unwrap();
    failed.deliver(fh::FUNNEL_STREAM, state(true, "")).unwrap();
    failed.advance(3_600_000).unwrap();
    assert_eq!(asked(&failed, fh::FUNNEL_RETURNED).len(), 1);

    let mut lost = TaskRig::new(1, registered().1)
        .unwrap()
        .hanging(fh::FUNNEL_RETURNED)
        .double("watch.publish", |_| Ok(String::new()));
    lost.deliver(fh::FUNNEL_STREAM, state(false, "no route")).unwrap();
    lost.deliver(fh::FUNNEL_STREAM, state(true, "")).unwrap();
    lost.reopen(registered().1).unwrap();
    lost.boot_again().unwrap();
    assert_eq!(asked(&lost, fh::FUNNEL_RETURNED).len(), 1);
}

#[test_id(tb5r0ey)]
#[test]
fn a_could_not_tell_between_two_forwardings_publishes_nothing_and_tells_no_return() {
    let mut rig = rig();
    rig.deliver(fh::FUNNEL_STREAM, state(true, "")).unwrap();
    let body = fh::FunnelState {
        forwarding: false,
        unknown: true,
        why: "not read".into(),
        dormant: String::new(),
    };
    rig.deliver(
        fh::FUNNEL_STREAM,
        EventKind::new(fh::FUNNEL_STATE, &serde_json::to_string(&body).unwrap()),
    )
    .unwrap();
    rig.deliver(fh::FUNNEL_STREAM, state(true, "")).unwrap();
    assert!(rig.requested().is_empty(), "{:?}", rig.requested());
}

fn listener(dormant: &str) -> EventKind {
    let body = fh::FunnelState {
        forwarding: false,
        unknown: true,
        why: String::new(),
        dormant: dormant.into(),
    };
    EventKind::new(fh::FUNNEL_STATE, &serde_json::to_string(&body).unwrap())
}

#[test_id(t5mr09t)]
#[test]
fn a_dormant_listener_held_before_a_restart_clears_at_the_start_that_finds_it_configured() {
    let mut rig = rig();
    rig.deliver(fh::FUNNEL_STREAM, listener("set spira.forge_hook_port"))
        .unwrap();
    let held = rig.requested().last().unwrap().input.clone();
    assert!(held.contains("set spira.forge_hook_port"), "{held}");

    rig.reopen(registered().1).unwrap();
    rig.boot_again().unwrap();
    rig.deliver(fh::FUNNEL_STREAM, listener("")).unwrap();
    let cleared = rig.requested().last().unwrap().input.clone();
    assert!(cleared.contains(r#""clear":["listener"]"#), "{cleared}");
}
