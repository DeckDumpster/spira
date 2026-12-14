//! `incident.alarms` through the scheduler's own call path: the row composed from its directory's
//! declaration alone, woken by the causes it declares, asking a program for the attempt record and
//! the pages, and the store for the section's publish; and resuming the state the earlier release
//! journaled.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use decider::{Ask, Decider, Facts};
use deciders::incident_alarms::{Decide, ATTEMPT, CADENCE_KEY, NAME, OBSERVE, PAGE, PUBLISH, SECTIONS};
use runtime::event::*;
use runtime::journal::{Journal, StateRow, Turn};
use runtime::taskrig::TaskRig;

use super::registration_with_row;

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");

fn config() -> Vec<(&'static str, &'static str)> {
    vec![(CADENCE_KEY, "45")]
}

fn row() -> Registration {
    registration_with_row::<Decide>(DECLARATION, ROW, &config()).1
}

fn boot() -> (&'static str, EventKind) {
    let declared = registration_with_row::<Decide>(DECLARATION, ROW, &config()).0;
    let (_, stream, tick) = task_kernel::decide::boot_on(
        &declared.name,
        declared.stream.as_deref(),
        declared.tick.as_deref(),
    );
    (stream, tick)
}

/// The store's section snapshot: the Alarms section as last published, and the sections it is
/// given besides.
struct Sections {
    published: Arc<Mutex<Option<serde_json::Value>>>,
    besides: Vec<serde_json::Value>,
}

impl runtime::facts::FactSource for Sections {
    fn fetch(&self, task: &str, asks: &[Ask]) -> Result<Facts, String> {
        assert_eq!((task, asks), (NAME, Decide::default().declares()));
        let sections: Vec<serde_json::Value> = self
            .published
            .lock()
            .unwrap()
            .iter()
            .chain(&self.besides)
            .map(|s| serde_json::json!({ "section": s, "freshness": {"state": "Fresh"} }))
            .collect();
        Ok(Facts {
            reads: [(
                SECTIONS.to_string(),
                serde_json::json!({ "sections": sections }).to_string(),
            )]
            .into(),
            ..Facts::default()
        })
    }
}

fn wedged() -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "spira/v1",
        "kind": "Probe",
        "metadata": {"name": "p", "owner": "x", "observedAt": "2026-01-01T00:00:00Z", "target_latency": "5m", "max_age": "15m"},
        "status": {"conditions": [{
            "type": "Wedged", "status": "True", "reason": "r", "lastTransitionTime": "2026-01-01T00:00:00Z",
        }]},
    })
}

fn below_floor() -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "spira/v1",
        "kind": "Lifecycle",
        "metadata": {"name": "all", "owner": "x", "observedAt": "2026-01-01T00:00:00Z", "target_latency": "5m", "max_age": "15m"},
        "status": {"conditions": [{
            "type": "BelowFloor", "status": "True", "reason": "r", "lastTransitionTime": "2026-01-01T00:00:00Z",
        }]},
    })
}

/// The row over a store whose Alarms section is what its publish wrote: the observe answers an
/// empty attempt record, a page is answered as sent, a publish is a store call.
fn rig_over(reg: Registration, besides: Vec<serde_json::Value>) -> TaskRig {
    let store = Arc::new(Mutex::new(None));
    let held = store.clone();
    TaskRig::new(1, reg)
        .expect("the row boots")
        .with_facts(Arc::new(Sections { published: store, besides }))
        .double(OBSERVE, |_| {
            serde_json::to_string(&incident_pure::alarms_pass::AttemptReading::default()).map_err(|e| e.to_string())
        })
        .double(PAGE, |_| Ok("paged".into()))
        .double(PUBLISH, move |input| {
            let argv = decider::store_argv(input).ok_or("no argv")?;
            let mut body: serde_json::Value = serde_json::from_str(&argv[7]).map_err(|e| e.to_string())?;
            body["metadata"]["resourceVersion"] = serde_json::json!("1");
            *held.lock().unwrap() = Some(body);
            Ok("{}".into())
        })
}

fn rig(reg: Registration) -> TaskRig {
    rig_over(reg, vec![])
}

fn requested(rig: &TaskRig, name: &str) -> Vec<(String, bool)> {
    rig.requested()
        .iter()
        .filter(|r| r.name == name)
        .map(|r| (r.key.clone(), r.journaled))
        .collect()
}

/// Every effect row the journal holds: the observe is a probe, so these are the publish's.
fn journaled_effects(rig: &TaskRig) -> Vec<String> {
    rig.journaled()
        .iter()
        .filter(|e| e.kind.tag.starts_with("effect."))
        .map(|e| e.kind.tag.to_string())
        .collect()
}

/// Boots the row, then lets its clock reach the deadline its first pass armed: the second after
/// the Alarms section reaches its target latency.
fn first_pass_and_the_standing_one(rig: &mut TaskRig) {
    let (stream, tick) = boot();
    rig.tick(stream, tick).expect("the first pass runs");
    rig.advance((incident_pure::alarms_pass::TARGET_LATENCY_S + 1) * 1000)
        .expect("the standing pass runs");
}

#[test_id(tv0csmz)]
#[test]
fn the_directory_alone_declares_the_stream_the_wakes_the_pools_and_what_runs_through_a_halt() {
    let (declared, _) = registration_with_row::<Decide>(DECLARATION, ROW, &config());
    assert_eq!(declared.name, NAME);
    assert_eq!(declared.stream.as_deref(), Some("task.incident.alarms"));
    assert_eq!(declared.wakes, ["telemetry/sections/"]);
    assert_eq!(declared.period, None, "a task runs on a cause, not on a period");
    assert_eq!(declared.signal, [PAGE]);
    assert_eq!(declared.effects, [OBSERVE, PAGE, ATTEMPT, "store.call"]);
    assert_eq!(declared.pools.get(PAGE), Some(&task_declaration::Pool::Store));
    assert_eq!(declared.pools.get(OBSERVE), Some(&task_declaration::Pool::Store));
    assert_eq!(declared.pools.get(ATTEMPT), None, "the attempt record runs in the host pool");
}

#[test_id(te9urk8)]
#[test]
fn the_row_wakes_on_the_alarm_attempt_record() {
    struct Pins(BTreeMap<String, String>, std::path::PathBuf);
    impl task_kernel::Settings for Pins {
        fn task_config(&self) -> &BTreeMap<String, String> {
            &self.0
        }
        fn run_dir(&self) -> &std::path::Path {
            &self.1
        }
        fn queue_dir(&self) -> &std::path::Path {
            std::path::Path::new("")
        }
        fn repo_map(&self) -> &std::path::Path {
            std::path::Path::new("")
        }
        fn wiki(&self) -> &std::path::Path {
            std::path::Path::new("")
        }
        fn observing(&self, _: &str) -> bool {
            false
        }
    }
    let run = testkit::TempDir::new("alarms-watch");
    let pins = Pins(BTreeMap::new(), run.path().to_path_buf());
    assert_eq!(
        task_kernel::decide::watched::<Decide, _>(&pins),
        [run.path().join("tsd/alarm-attempt.jsonl")]
    );
}

#[test_id(tlxilig)]
#[test]
fn under_act_a_changed_status_is_journaled_and_the_standing_republish_runs_unjournaled() {
    let mut rig = rig(row());
    first_pass_and_the_standing_one(&mut rig);
    let publishes = requested(&rig, PUBLISH);
    assert_eq!(publishes.iter().map(|p| p.1).collect::<Vec<_>>(), [true, false]);
    assert_eq!(
        journaled_effects(&rig),
        [EFFECT_REQUESTED, EFFECT_SUCCEEDED],
        "only the changed status is journaled"
    );
    assert_eq!(publishes[1].0, "incident.alarms:publish:1");
    let standing = &rig.requested().iter().filter(|r| r.name == PUBLISH).collect::<Vec<_>>()[1];
    let argv = decider::store_argv(&standing.input).unwrap();
    assert_eq!(argv[5], "1", "the standing republish expects the revision the first one wrote");
}

#[test_id(tsgqr8m)]
#[test]
fn under_observe_the_changed_status_is_shadowed_and_the_standing_republish_is_dropped() {
    let mut rig = rig(row().with_mode(Mode::Observe));
    first_pass_and_the_standing_one(&mut rig);
    assert_eq!(requested(&rig, OBSERVE).len(), 2, "both passes ran");
    assert!(requested(&rig, PUBLISH).is_empty());
    assert_eq!(journaled_effects(&rig), [EFFECT_SHADOWED]);
}

#[test_id(teu937f)]
#[test]
fn under_a_halt_the_publish_is_held_and_the_page_still_runs() {
    let mut rig = rig_over(row(), vec![wedged()]);
    rig.deliver(HALT_STREAM, EventKind::new(SCHEDULER_HALTED, "test")).unwrap();
    first_pass_and_the_standing_one(&mut rig);
    assert_eq!(requested(&rig, OBSERVE).len(), 2, "both passes ran");
    assert!(requested(&rig, PUBLISH).is_empty(), "the publish is held while the plane is halted");
    assert_eq!(requested(&rig, PAGE).len(), 1, "the page runs through the halt");
    assert!(journaled_effects(&rig).contains(&EFFECT_HELD.to_string()));
}

#[test_id(tj9h39x)]
#[test]
fn a_journal_holding_the_earlier_releases_floor_rows_resumes_and_asks_nothing_of_them() {
    let (stream, tick) = boot();
    let mut resumed = rig_over(row(), vec![below_floor()]);
    resumed
        .journal
        .commit(&Turn {
            state: vec![StateRow {
                task: NAME.into(),
                skey: "floors/BelowFloor".into(),
                value: r#"{"key":"BelowFloor","value":"asked"}"#.into(),
                at: 0,
            }],
            tasks: [NAME.to_string()].into(),
            ..Turn::default()
        })
        .expect("the carry is stored");
    resumed.reopen(row()).expect("the runtime restarts");
    resumed.tick(stream, tick).expect("the pass runs");
    assert_eq!(requested(&resumed, OBSERVE).len(), 1, "the pass ran");
    assert_eq!(requested(&resumed, PUBLISH).len(), 1);
    assert_eq!(
        resumed.requested().iter().filter(|r| r.name != OBSERVE && r.name != PUBLISH).count(),
        0
    );
}
