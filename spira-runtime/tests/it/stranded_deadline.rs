//! The stranded-runner check under virtual time: a scripted `forge.changed` source into the real
//! reconciler row, whose observation a stub forge answers and counts.

use std::sync::{Arc, Mutex};

use reconciler_engine::table::Parts;
use runtime::changes::ScriptedChanges;
use runtime::host::{EffectRunner, Submit, VirtualDriver};
use runtime::journal::Journal;
use runtime::ports::{Clock, VirtualClock};
use runtime::sources::{ScriptedSource, Sources};
use runtime::{EffectSpec, Engine, ForgeChanged, ForgeKind, MemJournal, FORGE_STREAM};
use spira_runtime::row_host::{PassIn, PassOut, RowSource};
use spira_runtime::settings::fixture;
use spira_runtime::tasks;
use spira_runtime::watchers::reconciler::NAME;
use spira_runtime::watchers::reconciler_rows::PASS;

const MIN_AGE_MS: u64 = 17_000;
const DAY_MS: u64 = 24 * 3_600_000;
const REPO: &str = "acme/widgets";

/// The stub forge: what the reconciler's observation asks it about, when, and the reruns that followed.
#[derive(Default)]
struct Forge {
    clock: Mutex<Option<VirtualClock>>,
    reads: Mutex<Vec<(u64, String)>>,
    reruns: Mutex<Vec<(u64, String)>>,
    failing: std::sync::atomic::AtomicBool,
}

impl Forge {
    fn now(&self) -> u64 {
        self.clock.lock().unwrap().as_ref().unwrap().now_ms()
    }
}

impl EffectRunner for Forge {
    fn run(&self, _key: &str, spec: &EffectSpec) -> Result<String, String> {
        match spec.name.as_str() {
            PASS => {
                let asked: PassIn = serde_json::from_str(&spec.input).unwrap();
                for repo in &asked.stranded {
                    self.reads.lock().unwrap().push((self.now(), repo.clone()));
                    self.reruns.lock().unwrap().push((
                        self.now(),
                        format!("forge workflow-rerun {repo} 77 --wait-cancel 120"),
                    ));
                }
                if !asked.stranded.is_empty()
                    && self
                        .failing
                        .swap(false, std::sync::atomic::Ordering::SeqCst)
                {
                    return Err("the forge did not answer".into());
                }
                Ok(serde_json::to_string(&PassOut {
                    stranded_settled: true,
                    ..PassOut::default()
                })
                .unwrap())
            }
            _ => Ok(String::new()),
        }
    }
}

fn job(id: u64, kind: ForgeKind, number: u64) -> Submit {
    Submit::new(
        &ForgeChanged::submit_id(&id.to_string()),
        FORGE_STREAM,
        ForgeChanged {
            repository: REPO.into(),
            kind,
            number: Some(number),
        }
        .kind(),
    )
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
        Scheduler {
            journal: MemJournal::new(),
            clock,
            forge,
        }
    }

    /// One scheduler lifetime: `script` arrives at its times and the row runs until `until`.
    fn run(&self, script: Vec<(u64, Submit)>, until: u64) {
        let mut s = fixture();
        s.task_modes.insert(NAME.into(), runtime::Mode::Act);
        s.reconciler_rows = RowSource::new(|| {
            let row = Parts::named("kept")
                .desired(|| None)
                .observe(|| reconciler_engine::table::Observation::Unknown("none".into()))
                .gap(|_, _| 0.0)
                .step("kept", |_| unreachable!())
                .judge(|_, _| reconciler_engine::table::Judgement::Effective)
                .reads(reconciler_engine::table::Reads::backstop_only());
            row.build().into_iter().collect()
        });
        let row = tasks::all().find(|t| t.name == NAME).unwrap();
        let c: Arc<dyn Clock> = Arc::new(self.clock.clone());
        let mut engine = Engine::open(
            self.journal.clone(),
            c,
            vec![spira_runtime::registration(row, &s)],
            1,
        )
        .unwrap()
        .with_sweep(s.sweep_secs * 1000, Arc::new(ScriptedChanges::default()));
        let (_, stream, kind) = (row.boot)();
        engine.start(stream, kind);
        let mut sources = Sources::default();
        sources
            .register(Box::new(ScriptedSource::new(
                "forge.script",
                Arc::new(self.clock.clone()),
                script,
            )))
            .unwrap();
        let mut driver = VirtualDriver::new(engine, self.clock.clone(), self.forge.clone())
            .with_sources(sources)
            .unwrap();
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
fn a_queued_job_with_no_further_delivery_is_read_and_rerun_at_its_queued_time_plus_the_min_age_and_not_before(
) {
    let s = Scheduler::new();
    let queued = 60_000;
    s.run(
        vec![(queued, job(1, ForgeKind::JobQueued, 9))],
        queued + MIN_AGE_MS - 1,
    );
    assert_eq!(s.reads(), vec![], "not one millisecond before the deadline");
    s.run(vec![], queued + MIN_AGE_MS + 1_000);
    assert_eq!(
        s.reads(),
        vec![(queued + MIN_AGE_MS, REPO.to_string())],
        "the forge is read once, at the deadline"
    );
    let reruns = s.reruns();
    assert_eq!(reruns.len(), 1, "{reruns:?}");
    assert!(
        reruns[0].1.contains("workflow-rerun") && reruns[0].1.contains("--wait-cancel"),
        "{reruns:?}"
    );
}

#[test_id(t4tfvju)]
#[test]
fn a_job_that_started_or_completed_before_its_deadline_is_never_read() {
    let s = Scheduler::new();
    s.run(
        vec![
            (60_000, job(1, ForgeKind::JobQueued, 9)),
            (60_000 + MIN_AGE_MS / 2, job(2, ForgeKind::JobLeftQueue, 9)),
        ],
        60_000 + 3 * MIN_AGE_MS,
    );
    assert_eq!((s.reads(), s.reruns()), (vec![], vec![]));
}

#[test_id(tlezk9k)]
#[test]
fn a_deadline_armed_before_a_scheduler_restart_still_falls_due_after_it() {
    let s = Scheduler::new();
    let queued = 60_000;
    s.run(
        vec![(queued, job(1, ForgeKind::JobQueued, 9))],
        queued + 1_000,
    );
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
    s.run(
        vec![
            (60_000, job(1, ForgeKind::JobQueued, 1)),
            (61_000, job(2, ForgeKind::JobQueued, 2)),
            (62_000, job(3, ForgeKind::JobLeftQueue, 1)),
        ],
        60_000 + 2 * MIN_AGE_MS,
    );
    assert_eq!(s.reads(), vec![(61_000 + MIN_AGE_MS, REPO.to_string())]);
}

#[test_id(tamjlvi)]
#[test]
fn a_fired_deadline_is_read_once_and_a_later_pass_asks_the_forge_nothing() {
    let s = Scheduler::new();
    let queued = 60_000;
    s.run(
        vec![(queued, job(1, ForgeKind::JobQueued, 9))],
        queued + 3 * MIN_AGE_MS,
    );
    assert_eq!(s.reads(), vec![(queued + MIN_AGE_MS, REPO.to_string())]);
}

#[test_id(teohk09)]
#[test]
fn a_deadline_whose_pass_failed_is_read_again_by_a_later_pass_and_then_forgotten() {
    let s = Scheduler::new();
    s.forge
        .failing
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let queued = 60_000;
    s.run(vec![(queued, job(1, ForgeKind::JobQueued, 9))], DAY_MS);
    let reads = s.reads();
    assert_eq!(reads.len(), 2, "the failed read and one more: {reads:?}");
    assert_eq!(reads[0], (queued + MIN_AGE_MS, REPO.to_string()));
    assert!(reads[1].0 > reads[0].0);
}
