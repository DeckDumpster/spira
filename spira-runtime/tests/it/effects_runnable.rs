//! T4: every effect a task declares has a real runner in the service's router and a double in
//! the simulator's quiet world, so a task never asks the sim for something it cannot answer.
//! `effects_runnable` refuses a planted unknown name first (its positive control).

use runtime::taskrig::{effects_runnable, TaskRig, PLANTED_UNKNOWN};
use spira_runtime::tasks;
use spira_runtime::watch_topics::Change;
use spira_runtime::watchers::WATCH_PUBLISH;

#[test_id(t2z7g08)]
#[test]
fn every_declared_effect_has_a_real_runner_and_a_sim_double() {
    let declared: Vec<&str> = tasks::all()
        .flat_map(|t| t.effects.iter().copied())
        .collect();
    assert!(
        declared.len() >= 20,
        "the scan must see the task table: {declared:?}"
    );
    let real: Vec<&str> = tasks::routes().keys().copied().collect();
    let doubles = sim::doubles::service().names();
    let sim: Vec<&str> = doubles.iter().map(String::as_str).collect();
    assert!(
        !sim.contains(&PLANTED_UNKNOWN),
        "the planted name must stay unknown to the sim"
    );
    assert_eq!(effects_runnable(&declared, &real, &sim), Ok(()));
}

#[test_id(tcfolgp)]
#[test]
fn no_task_named_sweep_repo_contract_is_registered() {
    assert!(!tasks::all().any(|t| t.name == "sweep.repo_contract"));
}

#[test_id(tft1a70)]
#[test]
fn no_task_named_watch_warm_full_is_registered() {
    assert!(!tasks::all().any(|t| t.name == "watch.warm_full"));
}

#[test_id(tji9hsn)]
#[test]
fn no_task_named_sweep_nix_gc_is_registered() {
    assert!(!tasks::all().any(|t| t.name == "sweep.nix_gc"));
}

#[test_id(tji0dwq)]
#[test]
fn the_unit_install_starts_to_collect_nix_garbage_belongs_to_no_task() {
    let ran = runtime::units::UnitRan {
        handle: runtime::units::UnitHandle::of(install::NIX_GC_UNIT_TASK, "rel1").unwrap(),
        exit: runtime::units::Exit::Code(0),
        duration_ms: 1,
    };
    assert!(
        ran.key_for(install::NIX_GC_UNIT_TASK).is_some(),
        "control: the key reads back for the task name the unit carries"
    );
    assert!(
        tasks::all().all(|t| ran.key_for(t.name).is_none()),
        "a task would take the collection's end as its own"
    );
}

/// Fires `registration` on `world` with every topic publish hanging, restarts, and requires the
/// publish lost with the old process to be asked for again.
fn a_lost_publish_is_asked_again(
    registration: impl Fn() -> runtime::event::Registration,
    boot: (&str, &str, runtime::event::EventKind),
    observe: &str,
    world: String,
    after_ms: u64,
) {
    let mut rig = TaskRig::new(1, registration())
        .unwrap()
        .double(observe, move |_| Ok(world.clone()))
        .hanging(WATCH_PUBLISH);
    rig.tick(boot.1, boot.2).unwrap();
    rig.advance(after_ms).unwrap();
    let sets = |rig: &TaskRig| {
        rig.requested()
            .iter()
            .filter(|q| q.name == WATCH_PUBLISH)
            .map(|q| {
                serde_json::from_str::<Change>(&q.input)
                    .unwrap()
                    .set
                    .into_keys()
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>()
    };
    let first = sets(&rig);
    assert_eq!(first.len(), 1, "{observe}: {first:?}");
    rig.reopen(registration()).unwrap();
    rig.run_until_idle().unwrap();
    assert_eq!(
        sets(&rig),
        [first[0].clone(), first[0].clone()],
        "{observe}"
    );
}

#[test_id(tnb9uce)]
#[test]
fn every_handler_shape_asks_again_for_a_publish_lost_with_a_stopping_process() {
    use spira_runtime::tasks::b::asks_verify;
    use spira_runtime::tasks::e::watch_store_unit as store_unit;
    use spira_runtime::tasks::f::intake_gh;
    use spira_runtime::watchers::writer_grants as grants;

    let missing = grants::Snapshot {
        checked_at: Some(1),
        writer: true,
        missing: vec!["beads".into()],
        error: None,
        activating: false,
    };
    let core = || {
        grants::WriterGrants {
            interval_ms: 3_600_000,
        }
        .registration()
    };
    a_lost_publish_is_asked_again(
        core,
        grants::WriterGrants::boot(),
        grants::OBSERVE,
        serde_json::to_string(&missing).unwrap(),
        0,
    );

    let epic = asks_verify::Snapshot {
        mislabelled: vec![("sp-e".into(), "epic".into(), "t".into())],
        ..Default::default()
    };
    let kit = || {
        spira_runtime::tasks::b::kit::testing::handler::<asks_verify::AsksVerify>(&[(
            asks_verify::CADENCE_KEY,
            "900",
        )])
        .registration()
    };
    a_lost_publish_is_asked_again(
        kit,
        asks_verify::AsksVerify::boot(),
        asks_verify::OBSERVE,
        serde_json::to_string(&epic).unwrap(),
        0,
    );

    let down = store_unit::Snapshot::Unit {
        unit: "u".into(),
        up: false,
        state: "failed".into(),
    };
    let pattern = || store_unit::WatchStoreUnit.registration();
    a_lost_publish_is_asked_again(
        pattern,
        store_unit::WatchStoreUnit::boot(),
        store_unit::OBSERVE,
        serde_json::to_string(&down).unwrap(),
        0,
    );

    let target = intake_gh::Target {
        slug: "o/r".into(),
        bead_repo: "r".into(),
        root_ok: false,
        existing_issues: None,
    };
    let bad = intake_gh::Snapshot {
        halted: false,
        targets: vec![target],
        store: vec![],
        now: 1,
        pages: Default::default(),
        accept: vec![],
        contributor_hidden: vec![],
        reopens: vec![],
        closed: vec![],
        offline: false,
    };
    let cycle = || {
        intake_gh::IntakeGh {
            config: Default::default(),
        }
        .registration()
    };
    a_lost_publish_is_asked_again(
        cycle,
        intake_gh::IntakeGh::boot(),
        intake_gh::OBSERVE,
        serde_json::to_string(&bad).unwrap(),
        0,
    );
}
