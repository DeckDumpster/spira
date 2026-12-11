//! `deploy.verdict` through the scheduler's own call path: the row composed from its directory's
//! declaration alone, woken by the causes it declares, asking `worker-github` for the deploy runs
//! and the surfaces program for the operator's note, and resuming the state the earlier release
//! journaled.

use std::sync::{Arc, Mutex};

use deciders::deploy_verdict::{
    Carry, Decide, Deploy, DeployRun, RepoCarry, RepoObs, Run, Snapshot, GIVEUP_KEY, NAME, OBSERVE,
    OPERATOR_NOTE, STATE, STREAM,
};
use runtime::event::Registration;
use runtime::taskrig::TaskRig;
use runtime::EventKind;

use super::registration_with_row;

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");

fn registered() -> (task_declaration::Declaration, Registration) {
    registration_with_row::<Decide>(DECLARATION, ROW, &[(GIVEUP_KEY, "4000")])
}

fn boot() -> (&'static str, EventKind) {
    let declared = registered().0;
    let (_, stream, tick) = task_kernel::decide::boot_on(
        &declared.name,
        declared.stream.as_deref(),
        declared.tick.as_deref(),
    );
    (stream, tick)
}

fn queued() -> Carry {
    Carry {
        repos: [(
            "app".to_string(),
            RepoCarry {
                deploys: vec![Deploy { sha: "abc".into(), at: 1 }],
                tip: "abc".into(),
                ..RepoCarry::default()
            },
        )]
        .into(),
        ..Carry::default()
    }
}

fn answer(conclusion: &str) -> String {
    let run = DeployRun::Completed(Run { conclusion: conclusion.into(), url: "run-1".into(), id: 1, ..Run::default() });
    let obs = RepoObs {
        runs: [("abc".to_string(), run)].into(),
        slug: "org/app".into(),
        tip: Some("abc".into()),
        ..RepoObs::default()
    };
    serde_json::to_string(&Snapshot { repos: vec![("app".into(), obs)] }).unwrap()
}

fn rig(observed: Arc<Mutex<Vec<String>>>, said: Arc<Mutex<String>>) -> TaskRig {
    TaskRig::new(1, registered().1)
        .expect("the row boots")
        .double(OBSERVE, move |input| {
            observed.lock().unwrap().push(input.to_string());
            Ok(said.lock().unwrap().clone())
        })
        .double(OPERATOR_NOTE, |_| Ok("sent".into()))
        .double("watch.publish", |_| Ok(String::new()))
}

fn asked(rig: &TaskRig, name: &str) -> usize {
    rig.requested().iter().filter(|q| q.name == name).count()
}

#[test_id(twu6yey)]
#[test]
fn the_directory_alone_declares_the_two_requests_their_pools_the_halt_signal_and_the_stream() {
    let (declared, _) = registered();
    assert_eq!(declared.name, NAME);
    assert_eq!(declared.stream.as_deref(), Some(STREAM));
    assert_eq!(declared.effects, [OBSERVE, OPERATOR_NOTE]);
    assert_eq!(declared.signal, [OPERATOR_NOTE]);
    assert_eq!(declared.pools.get(OBSERVE), Some(&task_declaration::Pool::Forge));
    assert_eq!(declared.pools.get(OPERATOR_NOTE), Some(&task_declaration::Pool::Store));
    assert_eq!(declared.period, None, "a task runs on a cause, not on a period");
    assert_eq!(
        <Decide as decider::Decider>::FORGE,
        [decider::ForgeKind::Push, decider::ForgeKind::Check]
    );
}

#[test_id(t1ya4ld)]
#[test]
fn a_failed_deploy_the_earlier_release_queued_is_judged_once_with_one_note_to_the_operator() {
    let (stream, tick) = boot();
    let observed = Arc::new(Mutex::new(vec![]));
    let mut rig = rig(observed.clone(), Arc::new(Mutex::new(answer("failure"))));
    rig.deliver(stream, EventKind::new(STATE, &serde_json::to_string(&queued()).unwrap())).unwrap();
    rig.tick(stream, tick).unwrap();
    rig.advance(3 * 60_000).unwrap();
    assert!(observed.lock().unwrap()[0].contains("\"sha\":\"abc\""), "the journaled queue is what the read is given");
    assert_eq!(asked(&rig, OPERATOR_NOTE), 1, "{:?}", rig.requested());
    assert!(rig.requested().iter().any(|q| q.name == "watch.publish"), "the failed deploy is held as a condition");
}

#[test_id(t81ojhh)]
#[test]
fn a_green_deploy_is_told_nowhere_and_a_read_that_failed_or_timed_out_judges_nothing() {
    let (stream, tick) = boot();
    let mut green = rig(Arc::default(), Arc::new(Mutex::new(answer("success"))));
    green.deliver(stream, EventKind::new(STATE, &serde_json::to_string(&queued()).unwrap())).unwrap();
    green.tick(stream, tick.clone()).unwrap();
    assert_eq!(asked(&green, OPERATOR_NOTE), 0);

    let mut down = TaskRig::new(1, registered().1).unwrap().double(OBSERVE, |_| Err("worker-github exited".into()));
    down.deliver(stream, EventKind::new(STATE, &serde_json::to_string(&queued()).unwrap())).unwrap();
    down.tick(stream, tick.clone()).unwrap();
    assert_eq!(asked(&down, OPERATOR_NOTE), 0);

    let mut late = TaskRig::new(1, registered().1).unwrap().timing_out();
    late.deliver(stream, EventKind::new(STATE, &serde_json::to_string(&queued()).unwrap())).unwrap();
    late.tick(stream, tick).unwrap();
    assert_eq!(asked(&late, OPERATOR_NOTE), 0);
}
