//! `queue.step` and `batcher.forge` act on a forge delivery and look at the forge at no other time:
//! a fake forge whose check turns, a scripted `forge.changed`, and virtual time, through the real engine and host.

use std::sync::{Arc, Mutex};

use runtime::host::{EffectRunner, VirtualDriver};
use runtime::ports::{Clock, VirtualClock};
use runtime::sources::{ScriptedSource, Sources};
use runtime::{EffectSpec, ForgeChanged, ForgeKind, MemJournal, MemSink, NullMarker};
use spira_runtime::settings::fixture;
use spira_runtime::tasks::a::{batcher_forge, queue_step};
use spira_runtime::tasks::e::watch_off_box::{Snapshot, OBSERVE as OFF_BOX_OBSERVE};
use spira_runtime::{open_engine, start_tasks};

const NOW: u64 = 1_794_294_300_000;
const REPO: &str = "acme/widgets";
const DAY_MS: u64 = 86_400_000;
/// The end of the gap after queue.step's boot run, which the engine begins one boot stagger per earlier task in.
fn first_run() -> u64 {
    let at = spira_runtime::tasks::all()
        .position(|t| t.name == queue_step::NAME)
        .expect("queue.step is registered") as u64;
    NOW + at * spira_runtime::BOOT_STAGGER_MS + queue_step::CADENCE_MS
}
const CONCLUDES_AT: u64 = NOW + 45_000;

struct Forge {
    clock: VirtualClock,
    check: queue_step::Check,
    asked: Mutex<Vec<(u64, String)>>,
}

impl Forge {
    fn times(&self, effect: &str) -> Vec<u64> {
        self.asked
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, n)| n == effect)
            .map(|(at, _)| *at)
            .collect()
    }
}

impl EffectRunner for Forge {
    fn run(&self, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let now = self.clock.now_ms();
        self.asked.lock().unwrap().push((now, spec.name.clone()));
        if spec.name == queue_step::OBSERVE {
            let check = if now >= CONCLUDES_AT {
                self.check
            } else {
                queue_step::Check::Pending
            };
            let batch = queue_step::OpenBatch {
                id: "batch-7".into(),
                version: 3,
                pr: Some(88),
                branch: "spira/batch-7".into(),
                sealed_head: "h7".into(),
                members: vec!["sp-a".into()],
                batcher_owned: true,
                owner: "batcher".into(),
                flip: queue_step::Flip::No,
                judged: false,
                fail: String::new(),
            };
            let repo = queue_step::Repo {
                mode: "queue.local".into(),
                lc_ok: true,
                base_sha: "b1".into(),
                open_batch: Some(batch),
                pr_state: queue_step::PrState::Open,
                check,
                sealed_base: Some("b1".into()),
                ..queue_step::Repo::default()
            };
            return Ok(serde_json::to_string(&queue_step::Snapshot {
                repos: [("spira".to_string(), repo)].into(),
                world_running: true,
                batches_on_store: true,
            })
            .unwrap());
        }
        if spec.name == batcher_forge::OBSERVE {
            return Ok(serde_json::to_string(&batcher_forge::Snapshot::default()).unwrap());
        }
        if spec.name == OFF_BOX_OBSERVE {
            return Ok(serde_json::to_string(&Snapshot::Seen {
                head: 1,
                oldest_unshipped: None,
                shipped: 1,
                shipped_at_ms: 0,
                last_error: None,
                oldest_snapshot_ms: None,
            })
            .unwrap());
        }
        Ok(String::new())
    }
}

fn delivery(id: &str, kind: ForgeKind) -> runtime::host::Submit {
    delivery_for(id, REPO, kind)
}

fn delivery_for(id: &str, repository: &str, kind: ForgeKind) -> runtime::host::Submit {
    let c = ForgeChanged {
        repository: repository.into(),
        kind,
        number: Some(88),
    };
    runtime::host::Submit::new(
        &ForgeChanged::submit_id(id),
        runtime::FORGE_STREAM,
        c.kind(),
    )
}

fn run(
    check: queue_step::Check,
    deliveries: Vec<(u64, runtime::host::Submit)>,
    until: u64,
) -> Arc<Forge> {
    drive(check, deliveries, until).0
}

fn drive(
    check: queue_step::Check,
    deliveries: Vec<(u64, runtime::host::Submit)>,
    until: u64,
) -> (Arc<Forge>, VirtualDriver) {
    let (forge, d, _) = drive_with_files(check, deliveries, vec![], until);
    (forge, d)
}

fn drive_with_files(
    check: queue_step::Check,
    deliveries: Vec<(u64, runtime::host::Submit)>,
    files: Vec<(u64, std::path::PathBuf)>,
    until: u64,
) -> (Arc<Forge>, VirtualDriver, Arc<MemSink>) {
    let clock = VirtualClock::new(NOW);
    let forge = Arc::new(Forge {
        clock: clock.clone(),
        check,
        asked: Mutex::new(vec![]),
    });
    let sink = MemSink::new();
    let changes = Arc::new(runtime::changes::ScriptedChanges::default());
    changes.set(1);
    let mut engine = open_engine(
        &fixture(),
        MemJournal::new(),
        Arc::new(clock.clone()),
        Arc::new(NullMarker),
        sink.clone(),
        vec![],
        std::time::Duration::from_secs(10),
    )
    .unwrap()
    .with_sink(sink.clone())
    .with_sweep(3_600_000, changes)
    .with_forge_repos([REPO.to_string()].into());
    start_tasks(&mut engine);
    let mut sources = Sources::default();
    sources
        .register(Box::new(ScriptedSource::new(
            "forge.script",
            Arc::new(clock.clone()),
            deliveries,
        )))
        .unwrap();
    let script = files
        .into_iter()
        .enumerate()
        .map(|(i, (at, path))| {
            (
                at,
                runtime::FileChanged {
                    seq: i as u64 + 1,
                    paths: vec![path.to_string_lossy().into_owned()],
                    ..Default::default()
                },
            )
        })
        .collect();
    sources
        .register(Box::new(runtime::sources::scripted_file_changes(
            Arc::new(clock.clone()),
            script,
        )))
        .unwrap();
    let mut d = VirtualDriver::new(engine, clock, forge.clone())
        .with_sources(sources)
        .unwrap();
    d.run_until(until).unwrap();
    (forge, d, sink)
}

#[test_id(tnwtkhc)]
#[test]
fn a_green_check_delivery_lands_the_batch_within_a_cadence_of_the_conclusion() {
    let forge = run(
        queue_step::Check::Green,
        vec![(CONCLUDES_AT + 1_000, delivery("green", ForgeKind::Check))],
        CONCLUDES_AT + queue_step::CADENCE_MS,
    );
    let landed = forge.times(queue_step::LAND);
    let at = *landed.first().unwrap_or_else(|| {
        panic!(
            "the batch was not landed: {:?}",
            forge.asked.lock().unwrap()
        )
    });
    assert!(
        at - CONCLUDES_AT < queue_step::CADENCE_MS,
        "landed {} ms after the conclusion",
        at - CONCLUDES_AT
    );
}

#[test_id(tvuy2x3)]
#[test]
fn a_red_check_delivery_produces_the_verdict_within_a_cadence_of_the_conclusion() {
    let forge = run(
        queue_step::Check::Red,
        vec![(CONCLUDES_AT + 1_000, delivery("red", ForgeKind::Check))],
        CONCLUDES_AT + queue_step::CADENCE_MS,
    );
    let at = *forge
        .times(queue_step::JUDGEMENT)
        .first()
        .unwrap_or_else(|| panic!("no verdict leg: {:?}", forge.asked.lock().unwrap()));
    assert!(
        at - CONCLUDES_AT < queue_step::CADENCE_MS,
        "judged {} ms after the conclusion",
        at - CONCLUDES_AT
    );
}

#[test_id(ta1jlyg)]
#[test]
fn a_pending_batch_check_with_no_delivery_is_not_looked_at_over_a_day() {
    let forge = run(queue_step::Check::Pending, vec![], NOW + DAY_MS);
    let looks = forge.times(queue_step::OBSERVE);
    assert_eq!(looks.len(), 1, "only the boot tick looks: {looks:?}");
}

#[test_id(t15oea7)]
#[test]
fn a_red_leg_is_not_followed_by_a_spacing_look_before_its_judgement_cap() {
    let forge = run(
        queue_step::Check::Red,
        vec![(CONCLUDES_AT + 1_000, delivery("red", ForgeKind::Check))],
        CONCLUDES_AT + queue_step::CADENCE_MS + queue_step::JUDGEMENT_CAP_MS,
    );
    let leg = forge.times(queue_step::JUDGEMENT)[0];
    let between: Vec<u64> = forge
        .times(queue_step::OBSERVE)
        .into_iter()
        .filter(|at| *at > leg && *at < leg + queue_step::JUDGEMENT_CAP_MS)
        .collect();
    assert!(
        between.is_empty(),
        "looked at {:?} after the leg at {leg}",
        between
    );
}

#[test_id(t2rci1f)]
#[test]
fn a_pull_request_delivery_wakes_batcher_forge_once() {
    let forge = run(
        queue_step::Check::Pending,
        vec![(NOW + 10_000, delivery("pr", ForgeKind::PullRequest))],
        NOW + DAY_MS,
    );
    assert_eq!(
        forge.times(batcher_forge::OBSERVE).len(),
        2,
        "the boot tick and the delivery"
    );
}

#[test_id(t1lh2po)]
#[test]
fn a_check_delivery_leaves_batcher_forge_asleep() {
    let forge = run(
        queue_step::Check::Pending,
        vec![(NOW + 10_000, delivery("check", ForgeKind::Check))],
        NOW + DAY_MS,
    );
    assert_eq!(
        forge.times(batcher_forge::OBSERVE).len(),
        1,
        "only the boot tick"
    );
    assert_eq!(
        forge.times(queue_step::OBSERVE).len(),
        2,
        "queue.step's boot tick and the delivery"
    );
}

#[test_id(tcx1cpv)]
#[test]
fn a_delivery_for_another_repository_wakes_neither_task() {
    let other = delivery_for("other", "acme/elsewhere", ForgeKind::PullRequest);
    let forge = run(
        queue_step::Check::Pending,
        vec![(NOW + 10_000, other)],
        NOW + DAY_MS,
    );
    assert_eq!(
        (
            forge.times(batcher_forge::OBSERVE).len(),
            forge.times(queue_step::OBSERVE).len()
        ),
        (1, 1)
    );
}

fn queue_step_causes(sink: &MemSink) -> Vec<String> {
    sink.records()
        .iter()
        .filter(|r| {
            r.get("unit") == Some(&"task.run".into())
                && r.get("task") == Some(&queue_step::NAME.into())
        })
        .map(|r| match r.get("cause") {
            Some(runtime::Value::Str(s)) => s.clone(),
            other => panic!("{other:?}"),
        })
        .collect()
}

/// A file wake of queue.step is armed for the end of its gap when `kind` is delivered 5 s after its run.
fn delivery_during_a_file_armed_gap(kind: ForgeKind) -> (Vec<u64>, Vec<String>) {
    let file = fixture().world.run_dir.join("queue-step-input");
    let gap = queue_step::CADENCE_MS;
    let first = first_run();
    let files = vec![(NOW + 10_000, file.clone()), (first + 1_000, file)];
    let (forge, _, sink) = drive_with_files(
        queue_step::Check::Pending,
        vec![(first + 5_000, delivery("d", kind))],
        files,
        first + 2 * gap,
    );
    (forge.times(queue_step::OBSERVE), queue_step_causes(&sink))
}

#[test_id(tfq3d7m)]
#[test]
fn a_check_delivery_runs_queue_step_before_the_file_wake_armed_for_the_end_of_the_gap() {
    let (looks, causes) = delivery_during_a_file_armed_gap(ForgeKind::Check);
    let first = first_run();
    assert_eq!(
        looks[1], first,
        "the file change ran it at the end of the gap: {looks:?}"
    );
    assert!(
        looks[2] < first + queue_step::CADENCE_MS,
        "the delivery waited out the gap: {looks:?}"
    );
    assert_eq!(causes[2], "forge", "{causes:?}");
}

#[test_id(tq9z4wk)]
#[test]
fn a_pull_request_delivery_runs_queue_step_before_the_file_wake_armed_for_the_end_of_the_gap() {
    let (looks, causes) = delivery_during_a_file_armed_gap(ForgeKind::PullRequest);
    assert_eq!(
        looks[1],
        first_run(),
        "the file change ran it at the end of the gap: {looks:?}"
    );
    assert!(
        looks[2] < first_run() + queue_step::CADENCE_MS,
        "the delivery waited out the gap: {looks:?}"
    );
    assert_eq!(causes[2], "forge", "{causes:?}");
}

#[test_id(tr8c1vn)]
#[test]
fn a_file_change_five_seconds_after_a_run_still_waits_out_the_gap() {
    let file = fixture().world.run_dir.join("queue-step-input");
    let first = first_run();
    let files = vec![(NOW + 10_000, file.clone()), (first + 5_000, file)];
    let (forge, _, sink) = drive_with_files(
        queue_step::Check::Pending,
        vec![],
        files,
        first + 2 * queue_step::CADENCE_MS,
    );
    let looks = forge.times(queue_step::OBSERVE);
    assert_eq!(looks[2], first + queue_step::CADENCE_MS, "{looks:?}");
    assert_eq!(queue_step_causes(&sink)[2], "file");
}

/// Every task row that re-arms on a period, with that period in ms (one entry per row). The
/// instants a day may visit are at most one per period of each, plus the hourly sweeps.
const PERIODS_MS: &[(&str, u64)] = &[
    ("reconciler", 600_000),
    ("flow.watch", 600_000),
    ("heartbeat", 7_000),
    ("watch.unit_usage", 60_000),
    ("watch.dwarf_usage", 60_000),
    ("incident.alarms republish", 300_000),
    ("watch.perf", 300_000),
    ("intake.kit_bump", 600_000),
    ("intake.filings", 600_000),
    ("incident.probe", 3_600_000),
    ("sweep", 3_600_000),
    ("boot", DAY_MS),
];

#[test_id(tbq8n2w)]
#[test]
fn a_day_with_no_delivery_visits_no_more_instants_than_the_declared_periods_arm() {
    let (_, d) = drive(queue_step::Check::Pending, vec![], NOW + DAY_MS);
    let bound: u64 = PERIODS_MS
        .iter()
        .map(|(_, period)| DAY_MS.div_ceil(*period))
        .sum();
    assert!(
        d.instants() <= bound,
        "{} instants in a day; the declared periods arm at most {bound}",
        d.instants()
    );
    assert!(
        d.instants() > bound / 2,
        "the day must reach the periodic rows ({} instants of {bound})",
        d.instants()
    );
}
