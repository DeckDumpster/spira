//! `lc-orphans` through the scheduler's own call path: the row composed from its declaration, the
//! engine fetching the store's dry run, the host program's live rounds answered at its boundary,
//! and the requeue it requests reaching the store with the live round spared.

use std::sync::{Arc, Mutex};

use runtime::taskrig::TaskRig;

use super::registration;

const DECLARATION: &str = include_str!("../task.toml");

struct DryRun;

impl runtime::facts::FactSource for DryRun {
    fn fetch(&self, _: &str, _: &[decider::Ask]) -> Result<decider::Facts, String> {
        Ok(decider::Facts {
            reads: [(
                "dry-run".to_string(),
                r#"{"orphans":["sp-a"],"repos":{"b1":"r"}}"#.to_string(),
            )]
            .into(),
            ..decider::Facts::default()
        })
    }
}

fn run(live: Result<&'static str, &'static str>) -> Vec<Vec<String>> {
    let (declared, reg) = registration::<deciders::lc_orphans::Decide>(
        DECLARATION,
        &[
            ("SPIRA_RUNTIME_RECONCILER_BACKSTOP_SECS", "60"),
            ("SPIRA_RECONCILER_INEFFECTUAL_HANDOFF", "3"),
            ("SPIRA_RECONCILER_GRACE_SECS", "600"),
            ("SPIRA_INCIDENT_PRIORITY", "3"),
            ("SPIRA_INCIDENT_LABEL", "incident"),
            ("SPIRA_SCOPE_LABEL", "spira-test"),
        ],
    );
    let (_, stream, tick) = task_kernel::decide::boot(&declared.name);
    let applied = Arc::new(Mutex::new(vec![]));
    let record = applied.clone();
    let mut rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .with_facts(Arc::new(DryRun))
        .double("unit.live_rounds", move |_| {
            live.map(str::to_string).map_err(str::to_string)
        })
        .double("store.call", move |input| {
            record
                .lock()
                .unwrap()
                .push(decider::store_argv(input).unwrap_or_default());
            Ok(String::new())
        });
    rig.tick(stream, tick).expect("the tick runs");
    rig.advance(0).expect("the turn runs");
    let got = applied.lock().unwrap().clone();
    got
}

#[test_id(t95gg8n)]
#[test]
fn an_orphan_is_requeued_with_the_round_the_host_program_says_is_live_spared() {
    let applied = run(Ok(r#"{"rounds":[{"batch":"b1","live":true}]}"#));
    assert_eq!(
        applied,
        [[
            "requeue-orphans",
            "--actor",
            "reconciler",
            "--apply",
            "--only",
            "sp-a",
            "--live-round",
            "b1"
        ]
        .map(String::from)
        .to_vec()]
    );
}

#[test_id(tib7ul8)]
#[test]
fn a_round_the_host_program_could_not_speak_for_is_spared_too() {
    let applied = run(Err("worker-host is not running"));
    assert_eq!(applied.len(), 1, "{applied:?}");
    assert!(applied[0].ends_with(&["--live-round".to_string(), "b1".to_string()]));
}
