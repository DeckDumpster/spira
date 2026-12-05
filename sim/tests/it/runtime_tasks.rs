//! The service's own task table, booted as the service boots it, run for virtual hours in the
//! simulator with every effect answered by the quiet world's doubles: one seed gives one trace,
//! and no process is spawned.

use std::sync::Arc;

use runtime::ports::{CountingProc, Proc, ProcSpec};
use runtime::{Command, Ctx, EffectSpec, Event, EventKindTag, Handler, Projection, Registration};
use sim::Sim;
use spira_runtime::{registrations, tasks};

use crate::common;
use common::settings;

/// Virtual hours, not days: with all 82 rows booted a virtual hour costs about 7 s of wall time
/// in a debug build (every effect outcome is dispatched to every handler interested in its tag,
/// each dispatch building a wide event), so days would take minutes per run.
const HOUR: u64 = 3_600_000;

struct Run {
    trace: Vec<(String, String, String, String, u64)>,
    asked: Vec<String>,
    spawned: u64,
}

fn run(seed: u64, hours: u64, extra: Option<Registration>) -> Run {
    let proc = CountingProc::refusing();
    let forks = proc.clone();
    let doubles = Arc::new(sim::doubles::service().double("fork", move |_| {
        let spec = ProcSpec { prog: "planted".into(), args: vec![], stdin: vec![], deadline: std::time::Duration::from_secs(1) };
        forks.run(&spec).map(|_| String::new())
    }));
    let mut sim = Sim::new(seed);
    for r in registrations(&settings()) {
        sim.add_workflow(r);
    }
    if let Some(r) = extra {
        sim.add_workflow(r);
        sim.submit(HOUR / 2, "plant", "plant", "plant", "");
    }
    sim.set_effects(doubles.clone());
    for (_, stream, kind) in tasks::all().map(|t| (t.tick)()) {
        sim.start_workflow(0, stream, &kind.tag, &kind.body);
    }
    sim.run_until(hours * HOUR);
    assert!(sim.effects_run() > 0);
    Run { trace: sim.workflow_trace(), asked: doubles.asked(), spawned: proc.spawned() }
}

#[test_id(teq4vj2)]
#[test]
fn the_task_table_runs_virtual_hours_deterministically_and_spawns_nothing() {
    let regs = registrations(&settings()).len();
    assert!(regs >= 15, "the service's tasks: {regs}");
    assert_eq!(tasks::all().count(), regs, "every task has a tick");
    let a = run(3, 2, None);
    let b = run(3, 2, None);
    assert_eq!(a.trace, b.trace, "same seed, same journal");
    assert_eq!(a.asked, b.asked, "same seed, same effects in the same order");
    assert!(!a.asked.is_empty());
    let distinct: std::collections::BTreeSet<&String> = a.asked.iter().collect();
    assert!(distinct.len() >= 10, "most tasks reached their observe: {distinct:?}");
    assert_eq!(a.spawned, 0, "no process is spawned for an in-process task");
}

/// The positive control for the count: an effect whose double forks is seen.
struct Plant;
impl Handler for Plant {
    fn interests(&self) -> &[EventKindTag] {
        &["plant"]
    }
    fn handle(&self, _: &Ctx, _: &Projection, _: &Event) -> Vec<Command> {
        vec![Command::Effect(EffectSpec::keyed("fork", "fork", String::new(), 1000))]
    }
}

#[test_id(t6ilr3a)]
#[test]
fn a_double_that_forks_is_counted() {
    let r = run(3, 1, Some(Registration::new("plant", Plant)));
    assert_eq!(r.spawned, 1);
    assert!(r.trace.iter().any(|t| t.2 == runtime::EFFECT_FAILED), "the refused fork is answered as a failure");
}

mod restart {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use runtime::changes::ScriptedChanges;
    use runtime::event::{FileChanged, StoreChanged, FILE_STREAM, STORE_STREAM};
    use runtime::host::VirtualDriver;
    use runtime::host::Submit;
    use runtime::ports::{Clock, VirtualClock};
    use runtime::wide::{MemSink, Value};
    use runtime::{Engine, MemJournal};
    use spira_runtime::{declare_ticks, registrations, tasks, wake};

    use crate::common::settings;

    const WINDOW_MS: u64 = 60_000;

    struct Host {
        clock: VirtualClock,
        changes: Arc<ScriptedChanges>,
        journal: Arc<MemJournal>,
    }

    impl Host {
        fn new() -> Self {
            let changes = Arc::new(ScriptedChanges::default());
            changes.set(1);
            Host { clock: VirtualClock::new(0), changes, journal: MemJournal::new() }
        }

        /// An engine on the shared journal, opened as the service opens it: ticks declared, nothing handed to a task.
        fn open(&self, sink: &Arc<MemSink>) -> VirtualDriver {
            let mut engine = Engine::open(self.journal.clone(), Arc::new(self.clock.clone()), registrations(&settings()), 3).unwrap().with_sink(sink.clone());
            declare_ticks(&mut engine);
            let engine = engine.with_sweep(WINDOW_MS, self.changes.clone());
            VirtualDriver::new(engine, self.clock.clone(), Arc::new(sim::doubles::service()))
        }

        /// A first life in which every task ran once, so each keeps a revision and its timers.
        fn first_life(&self) {
            let sink = MemSink::new();
            let mut d = self.open(&sink);
            for t in tasks::all() {
                let (_, stream, kind) = (t.tick)();
                d.engine_mut().start(stream, kind);
            }
            d.settle().unwrap();
        }
    }

    /// Long enough for every task in `names` to have taken its wake: the longest minimum gap any of them keeps between runs.
    fn settle_after(names: &std::collections::BTreeSet<&str>) -> u64 {
        let s = settings();
        tasks::all().filter(|t| names.contains(t.name)).map(|t| wake(t, &s).min_gap_ms).max().unwrap_or(0) + WINDOW_MS
    }

    /// The tasks that ran under `cause`, each with how many times.
    fn ran_under(sink: &MemSink, cause: &str) -> BTreeMap<String, usize> {
        runs(sink).into_iter().filter_map(|(task, causes)| Some((task, causes.iter().filter(|c| *c == cause).count())).filter(|(_, n)| *n > 0)).collect()
    }

    fn runs(sink: &MemSink) -> BTreeMap<String, Vec<String>> {
        let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for r in sink.records().iter().filter(|r| r.get("unit") == Some(&runtime::engine::RUN_UNIT.into())) {
            let text = |k: &str| match &r[k] {
                Value::Str(s) => s.clone(),
                other => format!("{other:?}"),
            };
            out.entry(text("task")).or_default().push(text("cause"));
        }
        out
    }

    #[test_id(t7qkx3m)]
    #[test]
    fn a_restart_with_no_input_changed_runs_no_task_in_a_minute() {
        let host = Host::new();
        let first = MemSink::new();
        let mut d = host.open(&first);
        d.settle().unwrap();
        drop(d);
        let sink = MemSink::new();
        let mut d = host.open(&sink);
        d.run_until(host.clock.now_ms() + WINDOW_MS).unwrap();
        assert_eq!(runs(&sink), BTreeMap::new(), "a start gives no task a look");
    }

    #[test_id(tbn4w8z)]
    #[test]
    fn a_store_key_moved_while_stopped_runs_exactly_the_tasks_reading_it_once_each() {
        let host = Host::new();
        host.first_life();
        let quiet = MemSink::new();
        let mut d = host.open(&quiet);
        d.settle().unwrap();
        assert_eq!(runs(&quiet), BTreeMap::new(), "control: nothing moved, nothing ran");
        drop(d);

        let s = settings();
        let key = tasks::all().find_map(|t| wake(t, &s).reads.first().map(|p| format!("{p}planted"))).expect("a task reads the store");
        let want: std::collections::BTreeSet<&str> = tasks::all().filter(|t| wake(t, &s).period_ms.is_none() && wake(t, &s).reads.iter().any(|p| key.starts_with(*p))).map(|t| t.name).collect();
        assert!(!want.is_empty());
        host.changes.set(2);
        let sink = MemSink::new();
        let mut d = host.open(&sink);
        d.submit(Submit::new("moved/2", STORE_STREAM, StoreChanged { rev: 2, keys: vec![key.clone()], reload: false, ..Default::default() }.kind())).unwrap();
        d.run_until(host.clock.now_ms() + settle_after(&want)).unwrap();
        let got = ran_under(&sink, "store");
        assert_eq!(got.keys().map(String::as_str).collect::<std::collections::BTreeSet<_>>(), want, "{key}: {:?}", runs(&sink));
        assert!(got.values().all(|n| *n == 1), "{got:?}");
        assert_eq!(runs(&sink).values().flatten().filter(|c| *c != "store" && *c != "period").count(), 0, "{:?}", runs(&sink));
    }

    #[test_id(tj2d9ra)]
    #[test]
    fn a_declared_file_changed_while_stopped_runs_exactly_the_tasks_declaring_it_once_each() {
        let host = Host::new();
        host.first_life();
        let s = settings();
        let path = tasks::all().find_map(|t| wake(t, &s).files.first().cloned()).expect("a task declares a file");
        let want: std::collections::BTreeSet<&str> = tasks::all().filter(|t| wake(t, &s).period_ms.is_none() && wake(t, &s).files.iter().any(|f| path.starts_with(f))).map(|t| t.name).collect();
        let sink = MemSink::new();
        let mut d = host.open(&sink);
        let changed = FileChanged { seq: 1, paths: vec![path.to_string_lossy().into_owned()], overflow: false, ..Default::default() };
        d.submit(Submit::new("file/1", FILE_STREAM, changed.kind())).unwrap();
        d.run_until(host.clock.now_ms() + settle_after(&want)).unwrap();
        let got = ran_under(&sink, "file");
        assert_eq!(got.keys().map(String::as_str).collect::<std::collections::BTreeSet<_>>(), want, "{}: {:?}", path.display(), runs(&sink));
        assert!(got.values().all(|n| *n == 1), "{got:?}");
    }

    #[test_id(tm6pv1c)]
    #[test]
    fn a_timer_armed_before_a_restart_runs_only_the_tasks_that_armed_one_for_that_time() {
        let host = Host::new();
        host.first_life();
        let sink = MemSink::new();
        let mut d = host.open(&sink);
        let at = d.engine().next_timer_at().expect("the first life armed a timer");
        let armed: Vec<String> = d.engine().status().tasks.iter().filter(|t| t.next_due_at == Some(at)).map(|t| t.name.clone()).collect();
        d.run_until(at).unwrap();
        let got = runs(&sink);
        assert!(!got.is_empty(), "the due timer ran its task");
        assert!(got.keys().all(|name| armed.contains(name)), "{got:?} ran, but only {armed:?} were due at {at}");
        assert!(got.values().flatten().all(|c| ["timer", "period", "due"].contains(&c.as_str())), "{got:?}");
    }

        #[test_id(tb8jv0s)]
        #[test]
    fn a_restart_after_every_task_ran_runs_only_what_a_saved_timer_arms() {
        let host = Host::new();
        host.first_life();
        let sink = MemSink::new();
        let mut d = host.open(&sink);
        d.run_until(host.clock.now_ms() + WINDOW_MS).unwrap();
        let got = runs(&sink);
        assert!(!got.is_empty(), "the periods the first life armed came due");
        assert!(got.values().flatten().all(|c| ["period", "timer", "due"].contains(&c.as_str())), "no input moved, so only a time armed may run a task: {got:?}");
    }
}
