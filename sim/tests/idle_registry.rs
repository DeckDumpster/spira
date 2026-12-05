//! Every row of the service's task table, booted as the service boots it, on a world where
//! nothing moves: after one warm hour, two more virtual hours commit no journal turn but the
//! one act that is real at idle. Only the store's head moves, and only by the runtime's own
//! commits. Its own binary, because it pins the process's config so every task decides.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use runtime::event::{Event, StreamKey};
use runtime::host::VirtualDriver;
use runtime::journal::{Boot, Journal, Poison, Turn};
use runtime::ports::{Clock, VirtualClock};
use runtime::{Engine, MemJournal};
use sim::doubles::Doubles;
use spira_runtime::{registrations, tasks};

#[macro_use]
extern crate spira_test_id;

const HOUR: u64 = 3_600_000;

/// Counts what reaches the journal, and keeps what each commit held.
struct Counting {
    inner: Arc<MemJournal>,
    commits: AtomicU64,
    turns: Mutex<Vec<Turn>>,
}

impl Journal for Counting {
    fn record(&self, ev: &Event) {
        self.inner.record(ev)
    }
    fn boot(&self) -> runtime::Result<Boot> {
        self.inner.boot()
    }
    fn commit(&self, turn: &Turn) -> runtime::Result<()> {
        self.commits.fetch_add(1, Ordering::SeqCst);
        self.turns.lock().unwrap().push(turn.clone());
        self.inner.commit(turn)
    }
    fn poison(&self, p: &Poison) -> runtime::Result<()> {
        self.inner.poison(p)
    }
    fn poisoned(&self, stream: &StreamKey) -> runtime::Result<Option<Poison>> {
        self.inner.poisoned(stream)
    }
    fn poisoned_all(&self) -> runtime::Result<Vec<Poison>> {
        self.inner.poisoned_all()
    }
}

/// What a committed turn held, one line per row, effect and bare mark, each naming its task.
fn said(turn: &Turn) -> Vec<String> {
    let mut out: Vec<String> = turn.state.iter().map(|r| format!("{} row {} = {:.200}", r.task, r.skey, r.value)).collect();
    out.extend(turn.cleared.iter().map(|(t, k)| format!("{t} cleared {k}")));
    out.extend(turn.effects.iter().map(|e| format!("{} effect {} {:.120}", e.task, e.spec.name, e.spec.input)));
    if out.is_empty() {
        out.extend(turn.task_names().into_iter().map(|t| format!("{t} schedules/resolved/fired only")));
    }
    out
}

/// What a task sees of a quiet host, for each row whose observe has to parse before its
/// `decide` runs: every answer says the same thing every time, except the ages and clocks that
/// move on any host.
fn idle_world(journal: Arc<Counting>, clock: VirtualClock) -> Doubles {
    let ticks = Arc::new(AtomicU64::new(0));
    let (head, now, sweeps, acks) = (journal.clone(), clock.clone(), ticks.clone(), ticks);
    let reading = r#"{"passes":0,"infra_incomplete_share":0.0,"over_cap_share":0.0,"slots_in_use":[["proxmox",0],["ec2",0]]}"#;
    sim::doubles::service()
        .double("watch.off_box.observe", move |_| {
            let head = 1_000 + head.commits.load(Ordering::SeqCst);
            Ok(format!(r#"{{"Seen":{{"head":{head},"oldest_unshipped":{{"rev":{head},"since_ms":{}}},"shipped":{},"shipped_at_ms":0,"last_error":null,"oldest_snapshot_ms":null}}}}"#, now.now_ms(), head - 1))
        })
        .double("roundvm.section.observe", move |_| Ok(reading.into()))
        .double("roundvm.section.publish", move |_| Ok(reading.into()))
        .double("reconcile.section.publish", |_| Ok(r#"{"published":true,"reason":""}"#.into()))
        .double("reconcile.content.observe", |input| Ok(format!(r#"{{"pass":"{}","through_seq":40}}"#, match input { "" => "head", "full" => "full", _ => "since" })))
        .double("sweep.archive.observe", |_| Ok(r#"{"sources":[],"index":{},"projects_dir_exists":true}"#.into()))
        .double("watch.tower.observe", move |_| Ok(format!(r#"{{"halted":false,"draining":false,"failed_units":[],"cpu_throttle":{{}},"counters":{{}},"working":[],"submitted":[],"gate_slow":false,"noverdict":{{}},"runes":{{}},"throttled":false,"lapsed":[],"snap_age_s":{},"filed_incidents":{{}}}}"#, 10 + sweeps.fetch_add(1, Ordering::SeqCst) % 7)))
        .double("concierge.ensure.observe", move |_| Ok(format!(r#"{{"obs":{{"record":null,"holder":{{"invocation":"aaa"}},"settings_mtime_ms":null,"release_target":null}},"unit_result":null,"reading":{{"state":"reading","since_ms":0,"last_ack_ms":{},"unacked":0}},"run_down":false}}"#, 100 + acks.fetch_add(1, Ordering::SeqCst))))
        .double("incident.probe.observe", |_| Ok(r#"{"last_probe":null}"#.into()))
}

/// Rows of the table whose quiet answer above must reach their `decide`, which a config that
/// did not resolve or an answer that did not parse would stop: each must commit in the warm hour.
const MUST_SPEAK: &[&str] = &["roundvm.section", "reconcile.content", "reconcile.section", "watch.tower", "concierge.ensure", "incident.alarms", "incident.probe"];

/// Panics unless the quiet world's answer to `effect` is a snapshot `S` decodes, which an
/// idle task whose quiet proves nothing would not need.
fn decodes<S: serde::de::DeserializeOwned>(world: &Doubles, effect: &str, input: &str) {
    use runtime::host::EffectRunner;
    let answer = world.run("probe", &runtime::EffectSpec::probe(effect, input, 1_000)).unwrap_or_else(|e| panic!("{effect}: {e}"));
    if let Err(e) = serde_json::from_str::<S>(&answer) {
        panic!("{effect}: the quiet answer is no snapshot: {e}: {answer}");
    }
}

fn assert_table_rows_are_answered(world: &Doubles) {
    use spira_runtime::tasks::{a, b, c, d, e, g};
    decodes::<e::watch_off_box::Snapshot>(world, e::watch_off_box::OBSERVE, "");
    decodes::<b::incident_alarms::Snapshot>(world, b::incident_alarms::OBSERVE, "");
    decodes::<c::roundvm_section::Snapshot>(world, c::roundvm_section::OBSERVE, "");
    decodes::<b::reconcile_content::Snapshot>(world, b::reconcile_content::OBSERVE, "full");
    decodes::<b::reconcile_section::Snapshot>(world, b::reconcile_section::PUBLISH, "");
    decodes::<c::sweep_archive::Snapshot>(world, c::sweep_archive::OBSERVE, "");
    decodes::<c::sweep_reclaim::Snapshot>(world, c::sweep_reclaim::OBSERVE, "");
    decodes::<d::watch_tower::Snapshot>(world, d::watch_tower::OBSERVE, "");
    decodes::<e::incident_probe::Snapshot>(world, e::incident_probe::OBSERVE, "");
    decodes::<g::concierge_ensure::Snapshot>(world, g::concierge_ensure::OBSERVE, "");
    decodes::<a::sentinel_call::Snapshot>(world, a::sentinel_call::OBSERVE, "");
}

/// The one act a quiet world still performs: the hourly proof of the alarms' delivery path.
const REAL_AT_IDLE: &str = "incident.probe";

#[test_id(thjal6o)]
#[test]
fn two_idle_hours_of_every_task_commit_no_turn() {
    let journal = Arc::new(Counting { inner: MemJournal::new(), commits: AtomicU64::new(0), turns: Mutex::default() });
    let clock = VirtualClock::new(0);
    let doubles = idle_world(journal.clone(), clock.clone());
    assert_table_rows_are_answered(&doubles);
    let c: Arc<dyn Clock> = Arc::new(clock.clone());
    let mut engine = Engine::open(journal.clone(), c, registrations(&spira_runtime::tasks::d::acceptance::pinned_settings(&[]).expect("the complete fixture's settings")), 7).expect("the service's registrations open");
    for (_, stream, kind) in tasks::all().map(|t| (t.tick)()) {
        engine.start(stream, kind);
    }
    let mut driver = VirtualDriver::new(engine, clock, Arc::new(doubles));
    let began = std::time::Instant::now();
    driver.run_until(HOUR).expect("the warm hour runs");
    let warm = journal.turns.lock().unwrap().len();
    let spoke: std::collections::BTreeSet<String> = journal.turns.lock().unwrap()[..warm].iter().flat_map(|t| t.task_names().into_iter().map(str::to_string)).collect();
    let silent: Vec<&&str> = MUST_SPEAK.iter().filter(|t| !spoke.contains(**t)).collect();
    assert!(silent.is_empty(), "rows that never committed, so their quiet below proves nothing: {silent:?}");
    driver.run_until(3 * HOUR).expect("the idle hours run");
    println!("three virtual hours took {:?}", began.elapsed());
    let turns = journal.turns.lock().unwrap();
    let mut counted = std::collections::BTreeMap::<String, usize>::new();
    let mut unexplained = 0;
    let mut sent = 0;
    for t in &turns[warm..] {
        if t.task_names().into_iter().eq([REAL_AT_IDLE]) && t.state.is_empty() && t.cleared.is_empty() {
            sent += t.effects.len();
            continue;
        }
        unexplained += 1;
        for line in said(t) {
            *counted.entry(line).or_default() += 1;
        }
    }
    let report: Vec<String> = counted.iter().map(|(l, n)| format!("{n}x {l}")).collect();
    assert!(unexplained == 0, "{unexplained} turns committed on an unmoved world:\n{}", report.join("\n"));
    assert_eq!(sent, 2, "one probe of the delivery path per idle hour");
}
