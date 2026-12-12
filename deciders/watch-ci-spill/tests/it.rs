//! `watch.ci_spill` through the scheduler's own call path: the row composed from its directory's
//! declaration alone, woken by a cause it declares, asking `worker-git` for the refs and
//! workflows, and resuming the state the earlier release journaled.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use deciders::watch_ci_spill::{Repo, Snapshot, CADENCE_MS, OBSERVE};
use runtime::event::Registration;
use runtime::taskrig::TaskRig;
use runtime::EventKind;

use super::registration_with_row;

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");
const PUBLISH: &str = "watch.publish";
const JOURNALED_STATE: &str = "watch.ci_spill.state";
const BAD: &str = "jobs:\n  b:\n    steps:\n      - uses: o/provision@v1\n        with:\n          spill: ec2\n";

fn config() -> Vec<(&'static str, &'static str)> {
    vec![("SPIRA_REPO_MAP", "repos.map")]
}

fn registered() -> (task_declaration::Declaration, Registration) {
    registration_with_row::<deciders::watch_ci_spill::Decide>(DECLARATION, ROW, &config())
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

fn repo(sha: &str, workflows: Option<&str>) -> Repo {
    Repo {
        name: "r1".into(),
        ref_: Some("refs/landing".into()),
        sha: Some(sha.into()),
        workflows: workflows.map(|t| vec![(".github/workflows/w.yml".into(), t.into())]),
    }
}

fn answer(repos: Vec<Repo>) -> String {
    serde_json::to_string(&Snapshot { repos }).unwrap()
}

/// A rig whose observe answers `said` and records what it was asked.
fn rig(said: Arc<Mutex<String>>, asked: Arc<Mutex<Vec<String>>>) -> TaskRig {
    TaskRig::new(1, registered().1)
        .expect("the row boots")
        .double(OBSERVE, move |input| {
            asked.lock().unwrap().push(input.to_string());
            Ok(said.lock().unwrap().clone())
        })
        .double(PUBLISH, |_| Ok(String::new()))
}

fn published(rig: &TaskRig) -> Vec<String> {
    rig.requested()
        .iter()
        .filter(|q| q.name == PUBLISH)
        .map(|q| q.input.clone())
        .collect()
}

#[test_id(t1l6ozd)]
#[test]
fn the_directory_alone_declares_the_stream_and_that_the_observe_runs_in_the_git_pool() {
    let (declared, _) = registered();
    assert_eq!(declared.name, "watch.ci_spill");
    assert_eq!(declared.stream.as_deref(), Some("watch.ci_spill"));
    assert_eq!(declared.period, None, "a task runs on a cause, not on a period");
    assert_eq!(declared.pools.get(OBSERVE), Some(&task_declaration::Pool::Git));
    assert_eq!(declared.pools.len(), 1);
    assert_eq!(declared.effects, [OBSERVE, PUBLISH]);
}

#[test_id(tyq29uq)]
#[test]
fn a_wake_asks_the_workflows_and_a_violation_is_published_once_across_the_wakes_after_it() {
    let said = Arc::new(Mutex::new(answer(vec![repo("s1", Some(BAD))])));
    let asked = Arc::new(Mutex::new(vec![]));
    let mut rig = rig(said.clone(), asked.clone());
    let (stream, tick) = boot();
    rig.tick(stream, tick).unwrap();
    let lines = published(&rig);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("CI SPILL") && lines[0].contains("r1:.github/workflows/w.yml:6"), "{}", lines[0]);
    *said.lock().unwrap() = answer(vec![repo("s1", None)]);
    rig.advance(CADENCE_MS).unwrap();
    rig.tick(stream, boot().1).unwrap();
    assert_eq!(published(&rig).len(), 1);
    let asked = asked.lock().unwrap();
    assert_eq!(asked[0], "{}");
    assert!(asked[1].contains("\"seen\"") && asked[1].contains("s1"), "{asked:?}");
}

#[test_id(tpjxdy4)]
#[test]
fn what_the_earlier_release_journaled_is_resumed_so_a_held_violation_is_neither_asked_for_nor_filed_again() {
    let held = "CI SPILL: law-buy-capacity-rather-than-wait: r1:.github/workflows/w.yml:6: provision spill: ec2; override: spill: ec2-only (at refs/landing)";
    let journaled = serde_json::json!({
        "seen": {"r1": "s1"},
        "watch": {
            "held": [{"id": "r1:.github/workflows/w.yml:6: provision spill: ec2; override: spill: ec2-only", "subject": "r1", "line": held}],
            "published": {"r1": {"level": "P2", "text": held, "since": 1, "at": 1}},
            "seeded": true,
        },
    });
    let said = Arc::new(Mutex::new(answer(vec![repo("s1", None)])));
    let asked = Arc::new(Mutex::new(vec![]));
    let mut rig = rig(said, asked.clone());
    let (stream, tick) = boot();
    rig.deliver(stream, EventKind::new(JOURNALED_STATE, &journaled.to_string())).unwrap();
    rig.tick(stream, tick).unwrap();
    let asked = asked.lock().unwrap();
    assert_eq!(asked.len(), 1);
    assert!(asked[0].contains("\"r1\":\"s1\"") && asked[0].contains("published"), "the seen sha is handed to the read: {}", asked[0]);
    assert!(published(&rig).is_empty(), "{:?}", published(&rig));
}

#[test_id(tnqtxjj)]
#[test]
fn an_observe_that_failed_timed_out_or_was_lost_at_a_restart_publishes_nothing_and_is_asked_again() {
    let (stream, tick) = boot();
    let mut failed = TaskRig::new(1, registered().1).unwrap().double(OBSERVE, |_| Err("git failed".into()));
    failed.tick(stream, tick.clone()).unwrap();
    failed.advance(CADENCE_MS).unwrap();
    failed.tick(stream, tick.clone()).unwrap();
    let count = |r: &TaskRig, name: &str| r.requested().iter().filter(|q| q.name == name).count();
    assert_eq!((count(&failed, OBSERVE), count(&failed, PUBLISH)), (2, 0));

    let mut late = TaskRig::new(1, registered().1).unwrap().timing_out();
    late.tick(stream, tick.clone()).unwrap();
    assert_eq!(count(&late, PUBLISH), 0);

    let mut lost = TaskRig::new(1, registered().1).unwrap().hanging(OBSERVE);
    lost.tick(stream, tick).unwrap();
    lost.reopen(registered().1).unwrap();
    lost.boot_again().unwrap();
    lost.advance(CADENCE_MS).unwrap();
    assert!(count(&lost, OBSERVE) >= 2);
    assert_eq!(count(&lost, PUBLISH), 0);
}

struct Pins {
    config: BTreeMap<String, String>,
}

impl task_kernel::Settings for Pins {
    fn task_config(&self) -> &BTreeMap<String, String> {
        &self.config
    }
    fn run_dir(&self) -> &Path {
        Path::new("")
    }
    fn queue_dir(&self) -> &Path {
        Path::new("")
    }
    fn repo_map(&self) -> &Path {
        Path::new("repos.map")
    }
    fn wiki(&self) -> &Path {
        Path::new("")
    }
    fn observing(&self, _: &str) -> bool {
        false
    }
}

#[test_id(tjtgb7v)]
#[test]
fn the_row_wakes_on_the_repository_map_and_on_a_landing_ref_moving() {
    let pins = Pins { config: BTreeMap::new() };
    assert_eq!(
        task_kernel::decide::watched::<deciders::watch_ci_spill::Decide, _>(&pins),
        [Path::new("repos.map").to_path_buf()]
    );
    assert_eq!(
        <deciders::watch_ci_spill::Decide as task_kernel::decide::Decider>::TOPICS,
        [task_kernel::topics::LAND_REF_TOPICS]
    );
}
