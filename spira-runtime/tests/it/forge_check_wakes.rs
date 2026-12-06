//! `queue.step` and `batcher.forge` act on a forge delivery and look at the forge at no other time:
//! a fake forge whose check turns, a scripted `forge.changed`, and virtual time, through the real engine and host.

use std::sync::{Arc, Mutex};

use runtime::host::{EffectRunner, VirtualDriver};
use runtime::ports::{Clock, VirtualClock};
use runtime::sources::{ScriptedSource, Sources};
use runtime::{EffectSpec, ForgeChanged, ForgeKind, MemJournal, NullMarker, NullSink};
use spira_runtime::settings::fixture;
use spira_runtime::tasks::a::{batcher_forge, queue_step};
use spira_runtime::tasks::e::watch_off_box::{Snapshot, OBSERVE as OFF_BOX_OBSERVE};
use spira_runtime::{open_engine, start_tasks};

const NOW: u64 = 1_794_294_300_000;
const REPO: &str = "acme/widgets";
const DAY_MS: u64 = 86_400_000;
const CONCLUDES_AT: u64 = NOW + 45_000;

struct Forge {
    clock: VirtualClock,
    check: queue_step::Check,
    asked: Mutex<Vec<(u64, String)>>,
}

impl Forge {
    fn times(&self, effect: &str) -> Vec<u64> {
        self.asked.lock().unwrap().iter().filter(|(_, n)| n == effect).map(|(at, _)| *at).collect()
    }
}

impl EffectRunner for Forge {
    fn run(&self, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let now = self.clock.now_ms();
        self.asked.lock().unwrap().push((now, spec.name.clone()));
        if spec.name == queue_step::OBSERVE {
            let check = if now >= CONCLUDES_AT { self.check } else { queue_step::Check::Pending };
            let batch = queue_step::OpenBatch { id: "batch-7".into(), version: 3, pr: Some(88), branch: "spira/batch-7".into(), sealed_head: "h7".into(), members: vec!["sp-a".into()], batcher_owned: true, owner: "batcher".into(), flip: queue_step::Flip::No, judged: false, fail: String::new() };
            let repo = queue_step::Repo { mode: "queue.local".into(), lc_ok: true, base_sha: "b1".into(), open_batch: Some(batch), pr_state: queue_step::PrState::Open, check, sealed_base: Some("b1".into()), ..queue_step::Repo::default() };
            return Ok(serde_json::to_string(&queue_step::Snapshot { repos: [("spira".to_string(), repo)].into(), world_running: true, batches_on_store: true }).unwrap());
        }
        if spec.name == batcher_forge::OBSERVE {
            return Ok(serde_json::to_string(&batcher_forge::Snapshot::default()).unwrap());
        }
        if spec.name == OFF_BOX_OBSERVE {
            return Ok(serde_json::to_string(&Snapshot::Seen { head: 1, oldest_unshipped: None, shipped: 1, shipped_at_ms: 0, last_error: None, oldest_snapshot_ms: None }).unwrap());
        }
        Ok(String::new())
    }
}

fn delivery(id: &str, kind: ForgeKind) -> runtime::host::Submit {
    delivery_for(id, REPO, kind)
}

fn delivery_for(id: &str, repository: &str, kind: ForgeKind) -> runtime::host::Submit {
    let c = ForgeChanged { repository: repository.into(), kind, number: Some(88) };
    runtime::host::Submit::new(&ForgeChanged::submit_id(id), runtime::FORGE_STREAM, c.kind())
}

fn run(check: queue_step::Check, deliveries: Vec<(u64, runtime::host::Submit)>, until: u64) -> Arc<Forge> {
    drive(check, deliveries, until).0
}

fn drive(check: queue_step::Check, deliveries: Vec<(u64, runtime::host::Submit)>, until: u64) -> (Arc<Forge>, VirtualDriver) {
    let clock = VirtualClock::new(NOW);
    let forge = Arc::new(Forge { clock: clock.clone(), check, asked: Mutex::new(vec![]) });
    let changes = Arc::new(runtime::changes::ScriptedChanges::default());
    changes.set(1);
    let mut engine = open_engine(&fixture(), MemJournal::new(), Arc::new(clock.clone()), Arc::new(NullMarker), Arc::new(NullSink), vec![], std::time::Duration::from_secs(10)).unwrap().with_sweep(3_600_000, changes).with_forge_repos([REPO.to_string()].into());
    start_tasks(&mut engine);
    let mut sources = Sources::default();
    sources.register(Box::new(ScriptedSource::new("forge.script", Arc::new(clock.clone()), deliveries))).unwrap();
    let mut d = VirtualDriver::new(engine, clock, forge.clone()).with_sources(sources).unwrap();
    d.run_until(until).unwrap();
    (forge, d)
}

#[test_id(tnwtkhc)]
#[test]
fn a_green_check_delivery_lands_the_batch_within_a_cadence_of_the_conclusion() {
    let forge = run(queue_step::Check::Green, vec![(CONCLUDES_AT + 1_000, delivery("green", ForgeKind::Check))], CONCLUDES_AT + queue_step::CADENCE_MS);
    let landed = forge.times(queue_step::LAND);
    let at = *landed.first().unwrap_or_else(|| panic!("the batch was not landed: {:?}", forge.asked.lock().unwrap()));
    assert!(at - CONCLUDES_AT < queue_step::CADENCE_MS, "landed {} ms after the conclusion", at - CONCLUDES_AT);
}

#[test_id(tvuy2x3)]
#[test]
fn a_red_check_delivery_produces_the_verdict_within_a_cadence_of_the_conclusion() {
    let forge = run(queue_step::Check::Red, vec![(CONCLUDES_AT + 1_000, delivery("red", ForgeKind::Check))], CONCLUDES_AT + queue_step::CADENCE_MS);
    let at = *forge.times(queue_step::JUDGEMENT).first().unwrap_or_else(|| panic!("no verdict leg: {:?}", forge.asked.lock().unwrap()));
    assert!(at - CONCLUDES_AT < queue_step::CADENCE_MS, "judged {} ms after the conclusion", at - CONCLUDES_AT);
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
    let forge = run(queue_step::Check::Red, vec![(CONCLUDES_AT + 1_000, delivery("red", ForgeKind::Check))], CONCLUDES_AT + queue_step::CADENCE_MS + queue_step::JUDGEMENT_CAP_MS);
    let leg = forge.times(queue_step::JUDGEMENT)[0];
    let between: Vec<u64> = forge.times(queue_step::OBSERVE).into_iter().filter(|at| *at > leg && *at < leg + queue_step::JUDGEMENT_CAP_MS).collect();
    assert!(between.is_empty(), "looked at {:?} after the leg at {leg}", between);
}

#[test_id(t2rci1f)]
#[test]
fn a_pull_request_delivery_wakes_batcher_forge_once() {
    let forge = run(queue_step::Check::Pending, vec![(NOW + 10_000, delivery("pr", ForgeKind::PullRequest))], NOW + DAY_MS);
    assert_eq!(forge.times(batcher_forge::OBSERVE).len(), 2, "the boot tick and the delivery");
}

#[test_id(t1lh2po)]
#[test]
fn a_check_delivery_leaves_batcher_forge_asleep() {
    let forge = run(queue_step::Check::Pending, vec![(NOW + 10_000, delivery("check", ForgeKind::Check))], NOW + DAY_MS);
    assert_eq!(forge.times(batcher_forge::OBSERVE).len(), 1, "only the boot tick");
    assert_eq!(forge.times(queue_step::OBSERVE).len(), 2, "queue.step's boot tick and the delivery");
}

#[test_id(tcx1cpv)]
#[test]
fn a_delivery_for_another_repository_wakes_neither_task() {
    let other = delivery_for("other", "acme/elsewhere", ForgeKind::PullRequest);
    let forge = run(queue_step::Check::Pending, vec![(NOW + 10_000, other)], NOW + DAY_MS);
    assert_eq!((forge.times(batcher_forge::OBSERVE).len(), forge.times(queue_step::OBSERVE).len()), (1, 1));
}

/// Every task row that re-arms on a period, with that period in ms (one entry per row). The
/// instants a day may visit are at most one per period of each, plus the hourly sweeps.
const PERIODS_MS: &[(&str, u64)] = &[
    ("reconciler", 600_000),
    ("reconciler-flow", 600_000),
    ("heartbeat", 7_000),
    ("watch.unit_usage", 60_000),
    ("watch.dwarf_usage", 60_000),
    ("incident.alarms", 60_000),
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
    let bound: u64 = PERIODS_MS.iter().map(|(_, period)| DAY_MS.div_ceil(*period)).sum();
    assert!(d.instants() <= bound, "{} instants in a day; the declared periods arm at most {bound}", d.instants());
    assert!(d.instants() > bound / 2, "the day must reach the periodic rows ({} instants of {bound})", d.instants());
}
