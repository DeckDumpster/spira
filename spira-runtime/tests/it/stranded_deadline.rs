//! The stranded-runner check under virtual time: a scripted `forge.changed` source into the real
//! reconciler row, whose observation a stub forge answers and counts.

use std::sync::{Arc, Mutex};

use reconciler::{Check, Group, Observation, Remedy};
use reconciler_engine::core::RawStatus;
use runtime::changes::ScriptedChanges;
use runtime::host::{EffectRunner, Submit, VirtualDriver};
use runtime::journal::Journal;
use runtime::ports::{Clock, VirtualClock};
use runtime::sources::{ScriptedSource, Sources};
use runtime::{EffectSpec, Engine, ForgeChanged, ForgeKind, MemJournal, FORGE_STREAM};
use spira_runtime::settings::fixture;
use spira_runtime::tasks;
use spira_runtime::watchers::reconciler::{ObserveIn, NAME, OBSERVE, REMEDY};

const MIN_AGE_MS: u64 = 17_000;
const DAY_MS: u64 = 24 * 3_600_000;
const REPO: &str = "acme/widgets";

/// The stub forge: what the reconciler's observation asks it about, when, and the reruns that followed.
#[derive(Default)]
struct Forge {
    clock: Mutex<Option<VirtualClock>>,
    reads: Mutex<Vec<(u64, String)>>,
    reruns: Mutex<Vec<(u64, String)>>,
}

impl Forge {
    fn now(&self) -> u64 {
        self.clock.lock().unwrap().as_ref().unwrap().now_ms()
    }
}

impl EffectRunner for Forge {
    fn run(&self, _key: &str, spec: &EffectSpec) -> Result<String, String> {
        match spec.name.as_str() {
            OBSERVE => {
                let asked: ObserveIn = serde_json::from_str(&spec.input).unwrap();
                let mut checks = vec![];
                for repo in &asked.stranded {
                    self.reads.lock().unwrap().push((self.now(), repo.clone()));
                    checks.push(Check {
                        key: format!("queue-stranded-run:{repo}:77"),
                        raw: RawStatus::Gap { desired: "runner online".into(), observed: "queued, runner gone".into(), since_hint: Some(0) },
                        remedy: Remedy::Noted { note: "n".into(), program: "forge".into(), args: vec!["workflow-rerun".into(), repo.clone(), "77".into(), "--wait-cancel".into(), "120".into()] },
                    });
                }
                let groups = vec![Group { name: "queue-stranded-runs".into(), checks }];
                Ok(serde_json::to_string(&Observation { now_secs: self.now() / 1000, groups, ..Observation::default() }).unwrap())
            }
            REMEDY => {
                self.reruns.lock().unwrap().push((self.now(), spec.input.clone()));
                Ok(String::new())
            }
            _ => Ok(String::new()),
        }
    }
}

fn job(id: u64, kind: ForgeKind, number: u64) -> Submit {
    Submit::new(&ForgeChanged::submit_id(&id.to_string()), FORGE_STREAM, ForgeChanged { repository: REPO.into(), kind, number: Some(number) }.kind())
}

struct Scheduler {
    journal: Arc<dyn Journal>,
    clock: VirtualClock,
    forge: Arc<Forge>,
}

impl Scheduler {
    fn new() -> Scheduler {
        let forge = Arc::new(Forge::default());
        let clock = VirtualClock::new(1_000);
        *forge.clock.lock().unwrap() = Some(clock.clone());
        Scheduler { journal: MemJournal::new(), clock, forge }
    }

    /// One scheduler lifetime: `script` arrives at its times and the row runs until `until`.
    fn run(&self, script: Vec<(u64, Submit)>, until: u64) {
        let s = fixture();
        let row = tasks::all().find(|t| t.name == NAME).unwrap();
        let c: Arc<dyn Clock> = Arc::new(self.clock.clone());
        let mut engine = Engine::open(self.journal.clone(), c, vec![spira_runtime::registration(row, &s)], 1).unwrap().with_sweep(s.sweep_secs * 1000, Arc::new(ScriptedChanges::default()));
        let (_, stream, kind) = (row.boot)();
        engine.start(stream, kind);
        let mut sources = Sources::default();
        sources.register(Box::new(ScriptedSource::new("forge.script", Arc::new(self.clock.clone()), script))).unwrap();
        let mut driver = VirtualDriver::new(engine, self.clock.clone(), self.forge.clone()).with_sources(sources).unwrap();
        driver.run_until(until).unwrap();
    }

    fn reads(&self) -> Vec<(u64, String)> {
        self.forge.reads.lock().unwrap().clone()
    }

    fn reruns(&self) -> Vec<(u64, String)> {
        self.forge.reruns.lock().unwrap().clone()
    }
}

#[test_id(tzanqj1)]
#[test]
fn a_queued_job_with_no_further_delivery_is_read_and_rerun_at_its_queued_time_plus_the_min_age_and_not_before() {
    let s = Scheduler::new();
    let queued = 60_000;
    s.run(vec![(queued, job(1, ForgeKind::JobQueued, 9))], queued + MIN_AGE_MS - 1);
    assert_eq!(s.reads(), vec![], "not one millisecond before the deadline");
    s.run(vec![], queued + MIN_AGE_MS + 1_000);
    assert_eq!(s.reads(), vec![(queued + MIN_AGE_MS, REPO.to_string())], "the forge is read once, at the deadline");
    let reruns = s.reruns();
    assert_eq!(reruns.len(), 1, "{reruns:?}");
    assert!(reruns[0].1.contains("workflow-rerun") && reruns[0].1.contains("--wait-cancel"), "{reruns:?}");
}

#[test_id(t4tfvju)]
#[test]
fn a_job_that_started_or_completed_before_its_deadline_is_never_read() {
    let s = Scheduler::new();
    s.run(vec![(60_000, job(1, ForgeKind::JobQueued, 9)), (60_000 + MIN_AGE_MS / 2, job(2, ForgeKind::JobLeftQueue, 9))], 60_000 + 3 * MIN_AGE_MS);
    assert_eq!((s.reads(), s.reruns()), (vec![], vec![]));
}

#[test_id(tlezk9k)]
#[test]
fn a_deadline_armed_before_a_scheduler_restart_still_falls_due_after_it() {
    let s = Scheduler::new();
    let queued = 60_000;
    s.run(vec![(queued, job(1, ForgeKind::JobQueued, 9))], queued + 1_000);
    assert_eq!(s.reads(), vec![]);
    s.run(vec![], queued + MIN_AGE_MS + 1_000);
    assert_eq!(s.reads(), vec![(queued + MIN_AGE_MS, REPO.to_string())]);
}

#[test_id(txbw00o)]
#[test]
fn a_day_of_reconciler_periods_with_no_job_delivery_reads_the_forge_for_the_check_zero_times() {
    let s = Scheduler::new();
    s.run(vec![], DAY_MS);
    assert_eq!((s.reads(), s.reruns()), (vec![], vec![]));
}

#[test_id(tjhqkdx)]
#[test]
fn a_job_disarmed_while_another_stays_queued_reads_the_forge_once_for_the_one_left() {
    let s = Scheduler::new();
    s.run(vec![(60_000, job(1, ForgeKind::JobQueued, 1)), (61_000, job(2, ForgeKind::JobQueued, 2)), (62_000, job(3, ForgeKind::JobLeftQueue, 1))], 60_000 + 2 * MIN_AGE_MS);
    assert_eq!(s.reads(), vec![(61_000 + MIN_AGE_MS, REPO.to_string())]);
}
