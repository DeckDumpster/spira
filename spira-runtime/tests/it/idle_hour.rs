//! A virtual idle hour of every registration, booted the way `main.rs` boots it, with no store
//! change: what the scheduler asks of its journal, and which tasks run.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use runtime::changes::ScriptedChanges;
use runtime::engine::StatusBoard;
use runtime::host::{EffectRunner, Submit, VirtualDriver};
use runtime::journal::{Boot, Journal, Poison, Turn};
use runtime::ports::{Clock, VirtualClock};
use runtime::sources::UNITS_STREAM;
use runtime::units::{Exit, UnitHandle, UnitRan};
use runtime::{
    EffectSpec, Event, EventId, FileChanged, MemJournal, NullMarker, NullSink, StoreChanged,
    StreamKey, TopicChanged, TOPIC_STREAM,
};
use spira_runtime::settings::fixture;
use spira_runtime::tasks::{
    self,
    c::lc_ship,
    d::broker_exec,
    d::watch_tower::{self, Snapshot},
    e::watch_off_box,
};
use spira_runtime::{open_engine, start_tasks};

const HOUR_MS: u64 = 3_600_000;
const UNDECLARED_UNIT: &str = "undeclared-timer.service";
const WATCHDOG_UNIT: &str = "spira-watchdog-prod.service";
const MINUTE_MS: u64 = 60_000;
/// Past the boot stagger of every task.
const SETTLE_MS: u64 = 600_000;
/// One poison read per five minutes.
const POISON_READS_AN_HOUR: usize = 12;
/// The one row that owes a standing deadline: it republishes a section on its target latency.
const REPUBLISHER: &str = spira_runtime::tasks::b::incident_alarms::NAME;
const REPUBLISHES_AN_HOUR: usize =
    (HOUR_MS / ((incident::alarms_pass::TARGET_LATENCY_S + 1) * 1000) + 1) as usize;

#[derive(Default)]
struct Asked {
    runs: Mutex<Vec<(String, String)>>,
    /// The revlog files lc-serve has staged and no drain has shipped.
    staged: AtomicUsize,
    drains: AtomicUsize,
}

struct Recording(Arc<Asked>, VirtualClock);

/// The tower's observe at idle as production reads it: the cockpit writer on time (overdue 0), no failed unit, nothing queued, and the readings the sweep carries, each with the time its clock alone crosses it.
fn nominal_sweep(now_ms: u64) -> String {
    use watchtower::sweep::dues::{named, Readings};
    let now = (now_ms / 1000) as i64;
    let readings = Readings {
        now,
        snap_age: Some(0),
        snap_stale_s: 60,
        drain_mins: None,
        drain_warn_mins: 15,
        unsent_oldest_h: Some(0),
        unsent_warn_h: 24,
        closed_oldest_h: Some(0),
        closed_warn_h: 48,
        gate_queued: vec![],
        gate_silence_window_s: 3600,
        gate_slow_flips_at: None,
        noverdict_mtimes: vec![],
        noverdict_window_s: 7200,
    };
    let snap = Snapshot {
        snap_age_s: Some(0),
        failed_units: Some(vec![]),
        due_at: named(&readings),
        ..Snapshot::default()
    };
    serde_json::to_string(&snap).unwrap()
}

impl EffectRunner for Recording {
    fn run(&self, _: &str, _: &EffectSpec) -> Result<String, String> {
        unreachable!("the driver names the task")
    }
    fn run_for_task(&self, task: &str, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let asked = &self.0;
        asked
            .runs
            .lock()
            .unwrap()
            .push((task.into(), spec.name.clone()));
        let now = self.1.now_ms();
        Ok(match spec.name.as_str() {
            n if n == watch_tower::OBSERVE => nominal_sweep(now),
            n if n == lc_ship::OBSERVE => serde_json::to_string(&lc_ship::Snapshot {
                dir: "ship".into(),
                revlog: lc_ship::Queue {
                    queued: asked.staged.load(Ordering::SeqCst) as u64,
                    oldest: "x".into(),
                },
                ..Default::default()
            })
            .unwrap(),
            n if n == lc_ship::DRAIN => {
                asked.staged.store(0, Ordering::SeqCst);
                asked.drains.fetch_add(1, Ordering::SeqCst);
                "1 object(s) uploaded".into()
            }
            n if n == watch_off_box::OBSERVE => {
                serde_json::to_string(&watch_off_box::Snapshot::Seen {
                    head: 1,
                    oldest_unshipped: None,
                    shipped: 1,
                    shipped_at_ms: now,
                    last_error: None,
                    oldest_snapshot_ms: None,
                })
                .unwrap()
            }
            _ => "{}".into(),
        })
    }
}

impl Asked {
    fn take(&self) -> Vec<(String, String)> {
        std::mem::take(&mut self.runs.lock().unwrap())
    }
}

struct Counting {
    inner: Arc<MemJournal>,
    poison_reads: AtomicUsize,
}

impl Counting {
    fn reads(&self) -> usize {
        self.poison_reads.load(Ordering::SeqCst)
    }
}

impl Journal for Counting {
    fn record(&self, ev: &Event) {
        self.inner.record(ev)
    }
    fn boot(&self) -> runtime::Result<Boot> {
        self.inner.boot()
    }
    fn commit(&self, turn: &Turn) -> runtime::Result<()> {
        self.inner.commit(turn)
    }
    fn poison(&self, p: &Poison) -> runtime::Result<()> {
        self.inner.poison(p)
    }
    fn poisoned(&self, stream: &StreamKey) -> runtime::Result<Option<Poison>> {
        self.poison_reads.fetch_add(1, Ordering::SeqCst);
        self.inner.poisoned(stream)
    }
    fn poisoned_all(&self) -> runtime::Result<Vec<Poison>> {
        self.poison_reads.fetch_add(1, Ordering::SeqCst);
        self.inner.poisoned_all()
    }
}

struct World {
    d: VirtualDriver,
    clock: VirtualClock,
    journal: Arc<Counting>,
    asked: Arc<Asked>,
    changes: Arc<ScriptedChanges>,
    board: Arc<StatusBoard>,
    rev: u64,
    fed_commits: usize,
    units_every_ms: Option<u64>,
    next_unit_at: u64,
    watchdog_every_ms: Option<u64>,
    next_watchdog_at: u64,
    outside: Option<Outside>,
    churn: Option<Churn>,
    ship_loop: Option<ShipLoop>,
}

/// lc-serve and the shipper as the box runs them: each store commit stages a revlog file, and each drain rewrites `shipped` and `last-drain.json`.
struct ShipLoop {
    revlog_queue: std::path::PathBuf,
    marks: Vec<String>,
    files: u64,
    drains_seen: usize,
}

impl ShipLoop {
    fn new() -> ShipLoop {
        let s = fixture();
        let revlog_queue = tasks::all()
            .find(|t| t.name == lc_ship::NAME)
            .map(|t| (t.files)(&s))
            .unwrap()
            .into_iter()
            .find(|p| p.ends_with("queue/revlog"))
            .unwrap();
        let marks = watch_off_box::files(&s)
            .into_iter()
            .take(2)
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        ShipLoop {
            revlog_queue,
            marks,
            files: 0,
            drains_seen: 0,
        }
    }
}

const HOST_KEY: &str = "telemetry/sections/Host/host";
const HOST_EVERY_MS: u64 = 120_000;
const SHIP_EVERY_MS: u64 = 30_000;

/// What the box writes at idle that no task has anything to do for: the Host section rewritten with its decision fields as they were, and the ship queue's revlog files arriving and being shipped.
struct Outside {
    revlog_queue: std::path::PathBuf,
    next_host_at: u64,
    next_ship_at: u64,
    revlog_files: u64,
    arrived_at: Vec<u64>,
}

impl Outside {
    fn new() -> Outside {
        let s = fixture();
        let revlog_queue = tasks::all()
            .find(|t| t.name == lc_ship::NAME)
            .map(|t| (t.files)(&s))
            .unwrap()
            .into_iter()
            .find(|p| p.ends_with("queue/revlog"))
            .unwrap();
        Outside {
            revlog_queue,
            next_host_at: 0,
            next_ship_at: 0,
            revlog_files: 0,
            arrived_at: Vec::new(),
        }
    }
}

/// The run directory files the watchdog and the reconciler rewrite with new content at production's cadence.
struct Churn {
    files: Vec<(std::path::PathBuf, u64, u64)>,
    writes: u64,
}

impl Churn {
    fn cockpit_env() -> Churn {
        Churn {
            files: vec![(
                fixture().world.run_dir.join(tasks::a::COCKPIT_ENV),
                5_000,
                0,
            )],
            writes: 0,
        }
    }

    fn new() -> Churn {
        let run = fixture().world.run_dir;
        let files = [(run.join(watchdog::RESTARTS_FILE), 150_000)];
        Churn {
            files: files.into_iter().map(|(p, every)| (p, every, 0)).collect(),
            writes: 0,
        }
    }
}

impl World {
    fn feed_churn(&mut self) {
        let now = self.clock.now_ms();
        let Some(mut c) = self.churn.take() else {
            return;
        };
        for (path, every, next) in &mut c.files {
            if now >= *next {
                *next = now + *every;
                c.writes += 1;
                self.submit_files(
                    3_000_000 + c.writes,
                    FileChanged {
                        paths: vec![path.to_string_lossy().into_owned()],
                        ..Default::default()
                    },
                );
            }
        }
        self.churn = Some(c);
    }

    fn boot(poisoned: &[&str]) -> World {
        let s = fixture();
        let journal = Arc::new(Counting {
            inner: MemJournal::new(),
            poison_reads: Default::default(),
        });
        for stream in poisoned {
            let p = Poison {
                stream: StreamKey((*stream).into()),
                event: EventId(format!("earlier/{stream}")),
                handler: "planted".into(),
                message: "left by the run before".into(),
            };
            journal.inner.poison(&p).unwrap();
        }
        let clock = VirtualClock::new(1_000);
        let c: Arc<dyn Clock> = Arc::new(clock.clone());
        let mut engine = open_engine(
            &s,
            journal.clone(),
            c,
            Arc::new(NullMarker),
            Arc::new(NullSink),
            vec![],
            std::time::Duration::from_secs(10),
        )
        .unwrap();
        start_tasks(&mut engine);
        let changes = Arc::new(ScriptedChanges::default());
        changes.set(1);
        let board = Arc::new(StatusBoard::default());
        let engine = engine
            .with_sweep(s.sweep_secs * 1000, changes.clone())
            .with_status_board(board.clone());
        let asked = Arc::new(Asked::default());
        let d = VirtualDriver::new(
            engine,
            clock.clone(),
            Arc::new(Recording(asked.clone(), clock.clone())),
        );
        World {
            d,
            clock,
            journal,
            asked,
            changes,
            board,
            rev: 1,
            fed_commits: 0,
            units_every_ms: None,
            next_unit_at: 0,
            watchdog_every_ms: None,
            next_watchdog_at: 0,
            outside: None,
            churn: None,
            ship_loop: None,
        }
    }

    fn run_for(&mut self, ms: u64) {
        self.d.run_until(self.clock.now_ms() + ms).unwrap();
    }

    /// The store keys one committed turn writes.
    fn keys_of(turn: &Turn) -> Vec<String> {
        let state = turn
            .state
            .iter()
            .map(|r| format!("runtime/state/{}/{}", r.task, r.skey));
        let effects = turn
            .effects
            .iter()
            .map(|e| format!("runtime/effects/{}/{}", e.task, e.ekey));
        let schedules = turn
            .schedules
            .iter()
            .map(|r| format!("runtime/schedule/{}", r.id));
        state.chain(effects).chain(schedules).collect()
    }

    /// Runs `ms` a second at a time. After each second the store reads what the scheduler's own commits wrote, as a `store.changed` at a new revision, and with `units_every_ms` set a unit no row declared ends on that cadence. Nothing else arrives.
    fn run_feeding_the_store(&mut self, ms: u64) {
        for _ in 0..ms / 1000 {
            self.run_for(1000);
            let fresh = self.journal.inner.commits_from(self.fed_commits);
            let keys: Vec<String> = fresh.iter().flat_map(Self::keys_of).collect();
            self.fed_commits += fresh.len();
            let fresh_turns = fresh.clone();
            if !keys.is_empty() {
                self.rev += 1;
                self.changes.set(self.rev);
                self.d
                    .submit(
                        StoreChanged {
                            rev: self.rev,
                            keys,
                            reload: false,
                            ..Default::default()
                        }
                        .submit(),
                    )
                    .unwrap();
            }
            if let Some(every) = self
                .units_every_ms
                .filter(|_| self.clock.now_ms() >= self.next_unit_at)
            {
                self.next_unit_at = self.clock.now_ms() + every;
                let ran = UnitRan {
                    handle: UnitHandle::named(UNDECLARED_UNIT),
                    exit: Exit::Code(0),
                    duration_ms: 1,
                };
                let at = self.clock.now_ms();
                self.d
                    .submit(Submit::new(
                        &format!("unit.ran/undeclared/{at}"),
                        UNITS_STREAM,
                        ran.event_kind(),
                    ))
                    .unwrap();
            }
            if let Some(every) = self
                .watchdog_every_ms
                .filter(|_| self.clock.now_ms() >= self.next_watchdog_at)
            {
                self.next_watchdog_at = self.clock.now_ms() + every;
                let ran = UnitRan {
                    handle: UnitHandle::named(WATCHDOG_UNIT),
                    exit: Exit::Code(0),
                    duration_ms: 1,
                };
                let at = self.clock.now_ms();
                self.d
                    .submit(Submit::new(
                        &format!("unit.ran/watchdog/{at}"),
                        UNITS_STREAM,
                        ran.event_kind(),
                    ))
                    .unwrap();
            }
            self.feed_ship_loop(&fresh_turns);
            self.feed_outside();
            self.feed_churn();
        }
    }

    fn feed_ship_loop(&mut self, fresh: &[Turn]) {
        let Some(mut l) = self.ship_loop.take() else {
            return;
        };
        for _ in fresh.iter().filter(|t| !t.is_empty()) {
            l.files += 1;
            self.asked.staged.fetch_add(1, Ordering::SeqCst);
            let file = l
                .revlog_queue
                .join(format!("{:020}", l.files))
                .to_string_lossy()
                .into_owned();
            self.submit_files(
                5_000_000 + l.files,
                FileChanged {
                    paths: vec![file],
                    ..Default::default()
                },
            );
        }
        let drains = self.asked.drains.load(Ordering::SeqCst);
        if drains > l.drains_seen {
            l.drains_seen = drains;
            l.files += 1;
            self.submit_files(
                5_000_000 + l.files,
                FileChanged {
                    paths: l.marks.clone(),
                    ..Default::default()
                },
            );
        }
        self.ship_loop = Some(l);
    }

    fn submit_store(&mut self, keys: &[&str], unmoved: &[&str]) {
        self.rev += 1;
        self.changes.set(self.rev);
        let (keys, unmoved) = (
            keys.iter().map(|k| k.to_string()).collect(),
            unmoved.iter().map(|k| k.to_string()).collect(),
        );
        self.d
            .submit(
                StoreChanged {
                    rev: self.rev,
                    keys,
                    unmoved,
                    ..Default::default()
                }
                .submit(),
            )
            .unwrap();
    }

    fn submit_files(&mut self, seq: u64, change: FileChanged) {
        self.d
            .submit(FileChanged { seq, ..change }.submit())
            .unwrap();
    }

    fn feed_outside(&mut self) {
        let now = self.clock.now_ms();
        let Some(mut o) = self.outside.take() else {
            return;
        };
        if now >= o.next_host_at {
            o.next_host_at = now + HOST_EVERY_MS;
            self.submit_store(&[HOST_KEY], &[HOST_KEY]);
        }
        if now >= o.next_ship_at {
            o.next_ship_at = now + SHIP_EVERY_MS;
            o.revlog_files += 1;
            o.arrived_at.push(now);
            let file = o
                .revlog_queue
                .join(format!("{:020}-{:020}", o.revlog_files, o.revlog_files))
                .to_string_lossy()
                .into_owned();
            self.submit_files(
                2_000_000 + 2 * o.revlog_files,
                FileChanged {
                    paths: vec![file.clone()],
                    ..Default::default()
                },
            );
            self.run_for(1000);
            self.submit_files(
                2_000_001 + 2 * o.revlog_files,
                FileChanged {
                    paths: vec![file.clone()],
                    gone: vec![file],
                    ..Default::default()
                },
            );
        }
        self.outside = Some(o);
    }

    /// What began each run in the last `ms`, by task and cause.
    fn causes(&self, ms: u64) -> BTreeMap<(String, &'static str), u64> {
        let f = self.board.firings(ms, self.clock.now_ms());
        f.tasks
            .iter()
            .flat_map(|(task, t)| {
                t.by_kind
                    .iter()
                    .map(move |(cause, n)| ((task.clone(), *cause), *n))
            })
            .collect()
    }
}

fn store_only() -> BTreeSet<&'static str> {
    tasks::all()
        .filter(|t| !t.reads.prefixes().is_empty() && t.period.is_none())
        .map(|t| t.name)
        .collect()
}

/// How many of `turns` carry rows of each task.
fn turns_by_task(turns: &[Turn]) -> BTreeMap<String, usize> {
    let mut out = BTreeMap::new();
    for t in turns {
        let names = t.task_names();
        assert!(!names.is_empty(), "a journaled turn names no task: {t:?}");
        for name in names {
            *out.entry(name.to_string()).or_default() += 1;
        }
    }
    out
}

#[test_id(t5n8jt7)]
#[test]
fn an_idle_hour_reads_poison_at_most_twelve_times_and_runs_no_store_only_task() {
    let mut w = World::boot(&[]);
    w.run_for(SETTLE_MS);
    let only = store_only();
    let booted: BTreeSet<String> = w.asked.take().into_iter().map(|(task, _)| task).collect();
    assert!(!only.is_empty() && only.iter().all(|t| booted.contains(*t)), "each store-only task is seen to ask at boot, so its silence below means something: {only:?} of {booted:?}");
    let (reads, turns) = (w.journal.reads(), w.journal.inner.commits().len());
    assert!(
        reads <= POISON_READS_AN_HOUR,
        "the boot and settle read poison {reads} times"
    );

    w.run_for(HOUR_MS);

    let hour_reads = w.journal.reads() - reads;
    assert!(
        hour_reads <= POISON_READS_AN_HOUR,
        "an idle hour read poison {hour_reads} times"
    );
    let asked = w.asked.take();
    let republishes = asked
        .iter()
        .filter(|(task, effect)| {
            task == REPUBLISHER && effect == spira_runtime::tasks::b::incident_alarms::OBSERVE
        })
        .count();
    assert!(
        (1..=REPUBLISHES_AN_HOUR).contains(&republishes),
        "{REPUBLISHER} looked {republishes} times"
    );
    let ran: Vec<&(String, String)> = asked
        .iter()
        .filter(|(task, _)| only.contains(task.as_str()) && task != REPUBLISHER)
        .collect();
    assert!(
        ran.is_empty(),
        "a store-only task ran with no store change: {ran:?}"
    );
    let per_task = turns_by_task(&w.journal.inner.commits()[turns..]);
    println!("journaled turns per task in one idle hour (poison reads: boot and settle {reads}, hour {hour_reads}):");
    for (task, n) in &per_task {
        println!("{n:6} {task}");
    }
}

/// Every task stream quarantined: the cost must not grow with the number of them.
#[test_id(tdz7b42)]
#[test]
fn an_idle_hour_with_every_task_stream_quarantined_still_reads_poison_at_most_twelve_times() {
    let streams: Vec<&str> = tasks::all().map(|t| t.stream()).collect();
    assert!(streams.len() > POISON_READS_AN_HOUR);
    let mut w = World::boot(&streams);
    w.run_for(SETTLE_MS);
    let reads = w.journal.reads();

    w.run_for(HOUR_MS);

    let hour_reads = w.journal.reads() - reads;
    println!(
        "poison reads with {} quarantined streams: boot and settle {reads}, hour {hour_reads}",
        streams.len()
    );
    assert!(hour_reads >= 1, "a standing quarantine is rechecked");
    assert!(
        hour_reads <= POISON_READS_AN_HOUR,
        "an idle hour read poison {hour_reads} times for {} streams",
        streams.len()
    );
    assert_eq!(w.asked.take(), vec![], "no quarantined stream runs");
}

#[test_id(ts0yav0)]
#[test]
fn a_work_request_change_in_an_idle_hour_wakes_broker_exec_exactly_once() {
    let mut w = World::boot(&[]);
    w.run_for(SETTLE_MS);
    w.run_for(HOUR_MS / 2);
    w.asked.take();

    let change = StoreChanged {
        rev: 2,
        keys: vec!["work-requests/wr-1".into()],
        reload: false,
        ..Default::default()
    };
    w.d.submit(change.submit()).unwrap();
    w.run_for(HOUR_MS / 2);

    let broker: Vec<String> = w
        .asked
        .take()
        .into_iter()
        .filter(|(task, _)| task == broker_exec::NAME)
        .map(|(_, effect)| effect)
        .collect();
    assert_eq!(broker, [broker_exec::OBSERVE]);
}

fn period_rows() -> BTreeSet<&'static str> {
    tasks::all()
        .filter(|t| t.period.is_some_and(|p| !p.why.trim().is_empty()))
        .map(|t| t.name)
        .collect()
}

/// Settles the boot, then lets one idle hour pass with the store following the scheduler's own writes.
fn an_idle_hour_of_every_row() -> World {
    let mut w = World::boot(&[]);
    w.units_every_ms = Some(60_000);
    w.run_feeding_the_store(SETTLE_MS);
    w.run_feeding_the_store(HOUR_MS);
    w
}

#[test_id(tbt5dk4)]
#[test]
fn an_idle_hour_runs_a_task_only_on_a_period_with_a_stated_duty_or_a_timer_it_armed() {
    let w = an_idle_hour_of_every_row();
    let causes = w.causes(HOUR_MS);
    println!("runs in one idle hour by task and cause:");
    for ((task, cause), n) in &causes {
        println!("{n:6} {task} {cause}");
    }
    let duty = period_rows();
    let named = |bad: &dyn Fn(&str, &str) -> bool| {
        causes
            .iter()
            .filter(|((t, c), _)| bad(t, c))
            .map(|((t, c), n)| format!("{t} {c} x{n}"))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        named(&|_, c| c == "store" || c == "sweep"),
        Vec::<String>::new(),
        "the scheduler's own writes or the sweep started a run"
    );
    let settings = fixture();
    let hears_it = |task: &str| {
        tasks::all().any(|t| {
            t.name == task
                && (t.units)(&settings)
                    .iter()
                    .any(|u| runtime::units::glob_match(u, UNDECLARED_UNIT))
        })
    };
    assert_eq!(
        named(&|t, c| matches!(c, "unit" | "event" | "file") && !hears_it(t)),
        Vec::<String>::new(),
        "an undeclared unit's end started a run"
    );
    assert_eq!(
        named(&|t, c| c == "period" && !duty.contains(t)),
        Vec::<String>::new(),
        "a period with no stated duty ran"
    );
    let mut timed: BTreeMap<&str, u64> = BTreeMap::new();
    for ((task, cause), n) in &causes {
        if !duty.contains(task.as_str()) && !hears_it(task) {
            *timed.entry(task).or_default() += n;
            assert_eq!(*cause, "timer", "{task} ran on {cause} with no period");
        }
    }
    let often: Vec<String> = timed
        .iter()
        .filter(|(t, n)| {
            **n > if **t == REPUBLISHER {
                REPUBLISHES_AN_HOUR as u64
            } else {
                1
            }
        })
        .map(|(t, n)| format!("{t} x{n}"))
        .collect();
    assert_eq!(
        often,
        Vec::<String>::new(),
        "a row with no period ran more than once on its own timer"
    );
}

#[test_id(trf60r6)]
#[test]
fn an_outside_lifecycle_change_after_an_idle_hour_runs_each_row_declaring_lifecycle_once_and_no_other(
) {
    let settings = fixture();
    let totals = |w: &World| -> BTreeMap<String, u64> {
        let mut out = BTreeMap::new();
        for ((task, _), n) in w.causes(HOUR_MS) {
            *out.entry(task).or_default() += n;
        }
        out
    };
    let mut changed = an_idle_hour_of_every_row();
    let mut control = an_idle_hour_of_every_row();
    for w in [&mut changed, &mut control] {
        w.units_every_ms = None;
        w.run_feeding_the_store(SETTLE_MS);
    }
    changed.rev += 1;
    changed.changes.set(changed.rev);
    changed
        .d
        .submit(
            StoreChanged {
                rev: changed.rev,
                keys: vec!["lifecycle/sp-outside".into()],
                reload: false,
                ..Default::default()
            }
            .submit(),
        )
        .unwrap();
    for w in [&mut changed, &mut control] {
        w.run_feeding_the_store(HOUR_MS);
    }

    let (with, without) = (totals(&changed), totals(&control));
    let extra: BTreeMap<String, u64> = with
        .iter()
        .map(|(t, n)| (t.clone(), n - without.get(t).copied().unwrap_or(0)))
        .filter(|(_, n)| *n > 0)
        .collect();
    let owns_a_timer = |t: &tasks::Task| t.period.is_some();
    let waits_past_the_hour = |t: &tasks::Task| (t.cadence_ms)(&settings) > HOUR_MS;
    let once: BTreeMap<String, u64> = tasks::all()
        .filter(|t| {
            t.reads.prefixes().contains(&"lifecycle/")
                && !owns_a_timer(t)
                && !waits_past_the_hour(t)
        })
        .map(|t| (t.name.to_string(), 1))
        .collect();
    assert!(
        once.len() > 10,
        "the rows declaring lifecycle/ are seen: {once:?}"
    );
    let declaring: BTreeSet<&str> = tasks::all()
        .filter(|t| t.reads.prefixes().contains(&"lifecycle/"))
        .map(|t| t.name)
        .collect();
    let strangers: Vec<&String> = extra
        .keys()
        .filter(|t| !declaring.contains(t.as_str()))
        .collect();
    assert_eq!(
        strangers,
        Vec::<&String>::new(),
        "a row that does not declare lifecycle/ ran for it"
    );
    let counted: BTreeMap<String, u64> = extra
        .into_iter()
        .filter(|(t, _)| once.contains_key(t) || !declaring.contains(t.as_str()))
        .collect();
    assert_eq!(counted, once, "each row declaring lifecycle/ ran once for the change (a row with a period keeps its own timer; one whose gap is past the hour waits it out)");
}

fn runs_of(w: &World, task: &str) -> u64 {
    w.causes(HOUR_MS)
        .iter()
        .filter(|((t, _), _)| t == task)
        .map(|(_, n)| n)
        .sum()
}

#[test_id(t4fw5uf)]
#[test]
fn an_idle_hour_of_the_production_minute_cadence_starts_no_run_on_the_watchdogs_end() {
    let mut w = World::boot(&[]);
    w.watchdog_every_ms = Some(MINUTE_MS);
    w.run_feeding_the_store(SETTLE_MS);
    w.run_feeding_the_store(HOUR_MS);

    let causes = w.causes(HOUR_MS);
    let on_unit: Vec<String> = causes
        .iter()
        .filter(|((_, c), _)| *c == "unit")
        .map(|((t, c), n)| format!("{t} {c} x{n}"))
        .collect();
    assert_eq!(
        on_unit,
        Vec::<String>::new(),
        "the watchdog's routine end started a run"
    );
    let tower = runs_of(&w, "watch.tower");
    assert!(tower <= 2, "watch.tower ran {tower} times in an idle hour");
    let tower_causes: Vec<&str> = causes
        .iter()
        .filter(|((t, _), _)| t == "watch.tower")
        .map(|((_, c), _)| *c)
        .collect();
    assert!(
        tower_causes.iter().all(|c| *c == "timer"),
        "watch.tower ran on {tower_causes:?}"
    );
}

#[test_id(t3jrpaj)]
#[test]
fn a_failed_watchdog_run_or_any_other_unit_ending_still_starts_each_cockpit_tier() {
    let tiers = ["cockpit-tier-5s", "cockpit-tier-60s", "cockpit-tier-600s"];
    for (unit, exit) in [
        (WATCHDOG_UNIT, Exit::Code(1)),
        (UNDECLARED_UNIT, Exit::Code(0)),
        ("spira-dwarf-x.service", Exit::Code(0)),
    ] {
        let mut w = World::boot(&[]);
        w.run_feeding_the_store(SETTLE_MS);
        w.run_feeding_the_store(HOUR_MS);
        let before: Vec<u64> = tiers.iter().map(|t| runs_of(&w, t)).collect();
        let at = w.clock.now_ms();
        let ran = UnitRan {
            handle: UnitHandle::named(unit),
            exit,
            duration_ms: 1,
        };
        w.d.submit(Submit::new(
            &format!("unit.ran/{unit}/{at}"),
            UNITS_STREAM,
            ran.event_kind(),
        ))
        .unwrap();
        w.run_feeding_the_store(60_000);
        let unit_runs: Vec<u64> = tiers
            .iter()
            .map(|t| {
                w.causes(60_000)
                    .iter()
                    .filter(|((task, c), _)| task == t && *c == "unit")
                    .map(|(_, n)| *n)
                    .sum()
            })
            .collect();
        assert_eq!(
            unit_runs,
            [1, 1, 1],
            "{unit} ending ({exit:?}) must start each tier (runs before: {before:?})"
        );
    }
}

/// Settles the boot, then lets one idle hour pass with the box writing what no task has anything to do for.
fn an_idle_hour_with_the_box_writing() -> World {
    let mut w = World::boot(&[]);
    w.run_feeding_the_store(SETTLE_MS);
    w.outside = Some(Outside::new());
    w.run_feeding_the_store(HOUR_MS);
    w
}

#[test_id(tkw2h3n)]
#[test]
fn an_idle_hour_of_host_rewrites_and_shipped_revlog_files_runs_only_lc_ship_once_per_file() {
    let w = an_idle_hour_with_the_box_writing();
    let causes = w.causes(HOUR_MS);
    let by = |task: &str, cause: &str| {
        causes
            .get(&(
                task.to_string(),
                match cause {
                    "store" => "store",
                    "file" => "file",
                    "sweep" => "sweep",
                    _ => unreachable!(),
                },
            ))
            .copied()
            .unwrap_or(0)
    };
    for task in [
        "heimdall.watch",
        "sentinel-pass",
        "sentinel-call",
        "batcher.local",
    ] {
        let woken: Vec<String> = ["store", "file", "sweep"]
            .iter()
            .filter(|c| by(task, c) > 0)
            .map(|c| format!("{task} {c} x{}", by(task, c)))
            .collect();
        assert_eq!(
            woken,
            Vec::<String>::new(),
            "a rewrite that carried nothing new started a run"
        );
    }
    let now = w.clock.now_ms();
    let shipped = w
        .outside
        .as_ref()
        .unwrap()
        .arrived_at
        .iter()
        .filter(|at| **at + HOUR_MS > now)
        .count() as u64;
    assert!(
        shipped >= 100,
        "the hour is seen to ship revlog files: {shipped}"
    );
    assert_eq!(
        by(lc_ship::NAME, "file"),
        shipped,
        "lc.ship runs once for each revlog file, not again when the file is shipped away"
    );
}

#[test_id(tbelemu)]
#[test]
fn an_idle_hour_of_watchdog_rewrites_and_a_write_of_a_stop_file_start_no_row_and_world_state_starts_each_once(
) {
    let mut w = World::boot(&[]);
    w.run_feeding_the_store(SETTLE_MS);
    w.churn = Some(Churn::new());
    w.run_feeding_the_store(HOUR_MS);

    let rows = [
        "sentinel-pass",
        "sentinel-call",
        "batcher.local",
        "queue.step",
        "publish",
    ];
    let file_runs = |w: &World, task: &str| {
        w.causes(HOUR_MS)
            .get(&(task.to_string(), "file"))
            .copied()
            .unwrap_or(0)
    };
    let woken: Vec<String> = rows
        .iter()
        .filter(|t| file_runs(&w, t) > 0)
        .map(|t| format!("{t} file x{}", file_runs(&w, t)))
        .collect();
    assert_eq!(
        woken,
        Vec::<String>::new(),
        "a rewrite of a file no row decides from started a run"
    );
    assert!(
        w.churn.as_ref().unwrap().writes >= 20,
        "the hour is seen to rewrite the files"
    );

    w.churn = None;
    w.run_feeding_the_store(HOUR_MS);
    let run = fixture().world.run_dir;
    let written: Vec<String> = [
        "world.halted",
        "world.halted.observability",
        "world.draining",
        "world.reboot-drain",
        "capacity-pause",
        "capacity-pause.d/builder@own",
        "scoped-stops/repo-spira.json",
        "holds/standing/overload-sp-a-1.json",
    ]
    .iter()
    .map(|f| run.join(f).to_string_lossy().into_owned())
    .collect();
    // Past every row's gap, so a run the write caused has had its turn.
    w.submit_files(
        4_000_000,
        FileChanged {
            paths: written,
            ..Default::default()
        },
    );
    w.run_feeding_the_store(HOUR_MS);
    let on_the_write: Vec<(String, &str)> = w
        .causes(HOUR_MS)
        .into_keys()
        .filter(|(_, cause)| *cause == "file")
        .collect();
    assert_eq!(on_the_write, Vec::<(String, &str)>::new());

    w.d.submit(Submit::new(
        "topic.changed/1",
        TOPIC_STREAM,
        TopicChanged {
            topic: spira_pub::topics::WORLD_STATE.into(),
            payload: r#"{"state":"halted"}"#.into(),
        }
        .kind(),
    ))
    .unwrap();
    w.run_feeding_the_store(HOUR_MS);
    let causes = w.causes(HOUR_MS);
    for row in rows {
        assert_eq!(
            causes.get(&(row.to_string(), "topic")),
            Some(&1),
            "{row}: {causes:?}"
        );
    }
}

#[test_id(tjd6zf2)]
#[test]
fn an_idle_hour_of_cockpit_env_rewrites_starts_no_file_run_of_a_row_that_does_not_decide_from_it() {
    let mut w = World::boot(&[]);
    w.run_feeding_the_store(SETTLE_MS);
    w.churn = Some(Churn::cockpit_env());
    w.run_feeding_the_store(HOUR_MS);

    let rows = [
        "sentinel-pass",
        "sentinel-call",
        "batcher.local",
        "queue.step",
        "publish",
        "cockpit-tier-5s",
    ];
    let file_runs = |task: &str| {
        w.causes(HOUR_MS)
            .get(&(task.to_string(), "file"))
            .copied()
            .unwrap_or(0)
    };
    let woken: Vec<String> = rows
        .iter()
        .filter(|t| file_runs(t) > 0)
        .map(|t| format!("{t} file x{}", file_runs(t)))
        .collect();
    assert_eq!(
        woken,
        Vec::<String>::new(),
        "a cockpit.env rewrite started a run"
    );
    assert!(
        w.churn.as_ref().unwrap().writes >= 700,
        "the hour is seen to rewrite the file"
    );
    assert!(
        file_runs("watch.tower") > 0,
        "positive control: the row that decides from cockpit.env still wakes on it"
    );
}

/// 12-03's idle hour: 2.55 MB in 1800 s, and 241 process starts in 1800 s.
const BYTES_AN_HOUR: usize = 5_100_000;
const STARTS_AN_HOUR: usize = 482;

/// Effects that run inside the scheduler's process: they read files, call the store's socket or an HTTP endpoint, and start no program.
const IN_PROCESS: &[&str] = &[
    "heartbeat.ping",
    lc_ship::OBSERVE,
    lc_ship::DRAIN,
    lc_ship::DRAIN_SNAPSHOT,
];

/// Each committed row is stored as the row, its event and its request, and each of the three goes through three write-ahead logs.
const STORED_COPIES: usize = 3 * 3;

/// What the scheduler wrote to the store and which effects it asked for in one stretch of an idle hour.
struct Spent {
    turns: usize,
    bytes: usize,
    launching: usize,
}

fn bytes_of(turn: &Turn) -> usize {
    serde_json::to_string(turn).unwrap().len()
}

/// An effect may start a program unless it is one of the in-process ones; a store effect goes over the lifecycle socket.
fn may_launch(effect: &str) -> bool {
    !IN_PROCESS.contains(&effect)
        && spira_runtime::classes::class_of(effect)
            .is_some_and(|c| c != runtime::pools::EffectClass::Store)
}

impl World {
    fn spent_since(&self, turns: usize, runs: &[(String, String)]) -> Spent {
        let committed = &self.journal.inner.commits()[turns..];
        Spent {
            turns: committed.len(),
            bytes: committed.iter().map(bytes_of).sum::<usize>() * STORED_COPIES,
            launching: runs.iter().filter(|(_, effect)| may_launch(effect)).count(),
        }
    }

    /// Settles the boot, then one idle hour of everything the box does at idle: the unit ends, the watchdog and the cockpit writer, the reconciler's rewrites, and lc-serve staging a revlog file for each store commit with the shipper writing its marks after each drain.
    fn an_idle_hour_of_the_whole_box() -> (World, Spent) {
        let mut w = World::boot(&[]);
        w.units_every_ms = Some(MINUTE_MS);
        w.watchdog_every_ms = Some(MINUTE_MS);
        w.run_feeding_the_store(SETTLE_MS);
        w.outside = Some(Outside::new());
        w.churn = Some(Churn::new());
        w.ship_loop = Some(ShipLoop::new());
        w.asked.take();
        let turns = w.journal.inner.commits().len();
        w.run_feeding_the_store(HOUR_MS);
        let runs = w.asked.take();
        let spent = w.spent_since(turns, &runs);
        println!(
            "an idle hour of the whole box: {} turns, {} bytes, {} runs that may start a program",
            spent.turns, spent.bytes, spent.launching
        );
        (w, spent)
    }
}

#[test_id(taovtoo)]
#[test]
fn the_counters_see_a_planted_turn_and_a_planted_launching_effect() {
    let planted = Turn {
        state: vec![runtime::journal::StateRow {
            task: "t".into(),
            skey: "k".into(),
            value: "v".repeat(100),
            at: 1,
        }],
        ..Turn::default()
    };
    assert!(bytes_of(&planted) > 100);
    assert!(
        may_launch("brain-dirty.observe"),
        "a git effect may start a program"
    );
    assert!(
        !may_launch(lc_ship::DRAIN) && !may_launch("heartbeat.ping") && !may_launch("asks.observe"),
        "an in-process effect and a store effect start none"
    );
}

#[test_id(tconxmq)]
#[test]
fn an_idle_hour_of_every_registration_writes_no_more_bytes_and_starts_no_more_processes_than_on_12_03(
) {
    let (_, spent) = World::an_idle_hour_of_the_whole_box();
    assert!(
        spent.bytes <= BYTES_AN_HOUR,
        "the scheduler's commits wrote {} bytes to disk in an idle hour, over {BYTES_AN_HOUR}",
        spent.bytes
    );
    assert!(
        spent.launching <= STARTS_AN_HOUR,
        "{} effect runs that may start a program in an idle hour, over {STARTS_AN_HOUR}",
        spent.launching
    );
}

#[test_id(tyg8291)]
#[test]
fn a_store_commit_staging_a_revlog_file_for_the_shipper_starts_no_commit_the_idle_box_would_not_make_without_it(
) {
    let (_, with_box) = World::an_idle_hour_of_the_whole_box();
    let mut quiet = World::boot(&[]);
    quiet.units_every_ms = Some(MINUTE_MS);
    quiet.watchdog_every_ms = Some(MINUTE_MS);
    quiet.run_feeding_the_store(SETTLE_MS);
    quiet.outside = Some(Outside::new());
    quiet.churn = Some(Churn::new());
    quiet.asked.take();
    let turns = quiet.journal.inner.commits().len();
    quiet.run_feeding_the_store(HOUR_MS);
    let without = quiet.spent_since(turns, &quiet.asked.take());
    assert!(
        with_box.turns <= without.turns + 2,
        "shipping the revlog made {} commits in an idle hour, against {} without it",
        with_box.turns,
        without.turns
    );
}
