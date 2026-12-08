//! Every row of the service's task table on a world where one dwarf works and nothing else moves:
//! the journal commits only what a restart would restore differently.

use std::collections::BTreeMap;
use std::sync::Arc;

use runtime::event::{FileChanged, StoreChanged};
use runtime::host::VirtualDriver;
use runtime::journal::{Journal, Turn};
use runtime::ports::{Clock, VirtualClock};
use runtime::sources::{scripted_file_changes, ScriptedStoreChanges, Sources};
use runtime::{Engine, MemJournal};
use spira_runtime::{registrations, tasks};

#[macro_use]
extern crate spira_test_id;

#[path = "registry_world/mod.rs"]
mod registry_world;
use registry_world::{idle_world, said, Counting};

const MIN: u64 = 60_000;
const HOUR: u64 = 60 * MIN;
const BEAD: &str = "sp-dwarf";
/// The hourly proof of the alarms' delivery path: its act's outcome is a turn of its own.
const REAL_AT_IDLE: &str = "incident.probe";

/// What a source submits, and when.
type Script<T> = Vec<(u64, T)>;

/// A minute of a working dwarf: its renewal and a fact reach the store, and its log and leases are written.
fn activity(
    run: &std::path::Path,
    from: u64,
    until: u64,
) -> (Script<StoreChanged>, Script<FileChanged>) {
    let (mut store, mut files) = (vec![], vec![]);
    let mut rev = 1;
    for (n, at) in (from..until).step_by(MIN as usize).enumerate() {
        let mut changed = |at: u64, keys: Vec<String>| {
            rev += 1;
            store.push((
                at,
                StoreChanged {
                    rev,
                    after: Some(rev - 1),
                    keys,
                    reload: false,
                    ..Default::default()
                },
            ));
        };
        changed(
            at + 1_000,
            vec![
                format!("lifecycle/{BEAD}"),
                format!("locks/lifecycle/{BEAD}"),
                format!("history/{BEAD}/0/{n}"),
            ],
        );
        changed(at + 21_000, vec![format!("facts/{BEAD}/{n}")]);
        let paths = [
            format!("{BEAD}.log"),
            format!("dwarf-builder-{BEAD}.pid"),
            format!("dwarf-builder-{BEAD}.lease"),
            format!("dwarf/{BEAD}.lease"),
        ];
        files.push((
            at + 41_000,
            FileChanged {
                seq: n as u64 + 1,
                paths: paths
                    .iter()
                    .map(|p| run.join(p).display().to_string())
                    .collect(),
                overflow: false,
                ..Default::default()
            },
        ));
    }
    (store, files)
}

/// A wake row without the revision it last ran at.
fn arming(value: &str) -> serde_json::Value {
    let mut row: serde_json::Value = serde_json::from_str(value).unwrap_or_else(|_| value.into());
    if let Some(row) = row.as_object_mut() {
        row.remove("rev");
        row.remove("body");
    }
    row
}

/// The turns after the `warm`th that change nothing a restart restores: no clear, no effect, no
/// schedule row, and no state row that differs from the stored one in more than its revision.
fn needless(turns: &[Turn], warm: usize) -> Vec<&Turn> {
    let mut stored = BTreeMap::new();
    let mut out = vec![];
    for (i, t) in turns.iter().enumerate() {
        let mut moved = !(t.cleared.is_empty() && t.effects.is_empty() && t.schedules.is_empty());
        for r in &t.state {
            let new = arming(&r.value);
            moved |= stored.insert((r.task.clone(), r.skey.clone()), new.clone()) != Some(new);
        }
        if i >= warm && !moved && !t.task_names().into_iter().eq([REAL_AT_IDLE]) {
            out.push(t);
        }
    }
    out
}

/// What the rows that judge a dwarf see of this one: its unit live, its holder standing, its lease renewed each minute.
fn working_world(doubles: sim::doubles::Doubles, clock: VirtualClock) -> sim::doubles::Doubles {
    use spira_runtime::tasks::{a, c};
    let unit = format!("spira-dwarf-builder-{BEAD}.service");
    let call = serde_json::json!({"live_by_rune": {"builder": 1}, "live_units": [unit], "live_dwarves": [{"unit": unit, "rune": "builder", "bead": BEAD, "started_ms": 0}]}).to_string();
    let sweep = serde_json::json!({"repo": "spira", "rows": {BEAD: "WORKING"}, "holders": {BEAD: "dwarf-builder"}, "branches": [{"id": BEAD, "br": format!("spira/{BEAD}"), "tip": "a1", "ahead": 1, "has_own_commit": true}]}).to_string();
    let pass = move |_: &str| {
        let now = clock.now_ms();
        let renewed = now / MIN * MIN;
        Ok(serde_json::json!({"now_ms": now, "world_running": true, "live": [BEAD], "holder_alive": {BEAD: true}, "rows": [{"id": BEAD, "state": "WORKING", "version": renewed / MIN, "holds": [], "holder": "dwarf-builder", "lease_until_ms": renewed + 15 * MIN, "stack": []}]}).to_string())
    };
    doubles
        .double(a::sentinel_call::OBSERVE, move |_| Ok(call.clone()))
        .double(c::hel_sweep::OBSERVE, move |_| Ok(sweep.clone()))
        .double(a::sentinel_pass::OBSERVE, pass)
}

fn assert_the_dwarf_is_seen(world: &sim::doubles::Doubles) {
    use runtime::host::EffectRunner;
    use spira_runtime::tasks::{a, c};
    let answer = |effect: &str| {
        world
            .run("probe", &runtime::EffectSpec::probe(effect, "", 1_000))
            .expect(effect)
    };
    let call: a::sentinel_call::Snapshot =
        serde_json::from_str(&answer(a::sentinel_call::OBSERVE)).expect("sentinel-call's snapshot");
    let pass: a::sentinel_pass::Snapshot =
        serde_json::from_str(&answer(a::sentinel_pass::OBSERVE)).expect("sentinel-pass's snapshot");
    let sweep: c::hel_sweep::Snapshot =
        serde_json::from_str(&answer(c::hel_sweep::OBSERVE)).expect("hel.sweep's snapshot");
    assert_eq!(
        (
            call.live_dwarves.len(),
            pass.rows.map(|r| r.len()),
            sweep.branches.len()
        ),
        (1, Some(1), 1)
    );
}

struct World {
    journal: Arc<Counting>,
    settings: spira_runtime::Settings,
    changes: Arc<runtime::changes::ScriptedChanges>,
    clock: VirtualClock,
}

impl World {
    fn engine(&self, journal: Arc<dyn Journal>) -> Engine {
        let clock: Arc<dyn Clock> = Arc::new(self.clock.clone());
        let engine = Engine::open(journal, clock, registrations(&self.settings), 7)
            .expect("the service's registrations open");
        let mut engine = engine.with_sweep(self.settings.sweep_secs * 1000, self.changes.clone());
        spira_runtime::fixture::start_causes(&mut engine, &self.settings, 1);
        engine
    }
}

#[test_id(tm0dq91)]
#[test]
fn two_hours_of_a_working_dwarf_commit_only_what_changed() {
    let world = World {
        journal: Arc::new(Counting::new(MemJournal::new())),
        settings: tasks::d::acceptance::pinned_settings(&[])
            .expect("the complete fixture's settings"),
        changes: Arc::new(runtime::changes::ScriptedChanges::default()),
        clock: VirtualClock::new(0),
    };
    world.changes.set(1);
    let clock: Arc<dyn Clock> = Arc::new(world.clock.clone());
    let (store, files) = activity(&world.settings.world.run_dir, MIN, 3 * HOUR);
    let mut sources = Sources::default();
    sources
        .register(Box::new(ScriptedStoreChanges::new(
            clock.clone(),
            world.changes.clone(),
            store,
        )))
        .expect("the store.changed source");
    sources
        .register(Box::new(scripted_file_changes(clock, files)))
        .expect("the file.changed source");
    let doubles = working_world(
        idle_world(world.journal.clone(), world.clock.clone()),
        world.clock.clone(),
    );
    assert_the_dwarf_is_seen(&doubles);
    let doubles = Arc::new(doubles);
    let engine = world.engine(world.journal.clone());
    let mut driver = VirtualDriver::new(engine, world.clock.clone(), doubles)
        .with_sources(sources)
        .expect("scripted sources only");
    driver.run_until(HOUR).expect("the warm hour runs");
    let warm = world.journal.turns().len();
    driver.run_until(3 * HOUR).expect("the working hours run");

    let turns = world.journal.turns();
    let working = &turns[warm..];
    let ran: BTreeMap<String, u64> = driver
        .engine()
        .status()
        .tasks
        .iter()
        .map(|t| {
            (
                t.name.clone(),
                t.runs_by_wake.get("signal").copied().unwrap_or(0),
            )
        })
        .collect();
    let silent: Vec<&str> = [
        "hel.sweep",
        "sentinel-call",
        "sentinel-pass",
        "reconciler",
        "cockpit-tier-5s",
    ]
    .into_iter()
    .filter(|t| ran.get(*t).copied().unwrap_or(0) < 60)
    .collect();
    assert!(
        silent.is_empty(),
        "rows the dwarf never woke, so their quiet proves nothing: {silent:?} {ran:?}"
    );

    let needless = needless(&turns, warm);
    let mut counted = BTreeMap::<String, usize>::new();
    for t in &needless {
        for line in said(t) {
            *counted.entry(line).or_default() += 1;
        }
    }
    let report: Vec<String> = counted.iter().map(|(l, n)| format!("{n}x {l}")).collect();
    assert!(
        needless.is_empty(),
        "{} of {} turns changed nothing a restart restores:\n{}",
        needless.len(),
        working.len(),
        report.join("\n")
    );
    assert!(
        working.iter().all(|t| !t.task_names().is_empty()),
        "every turn names its task"
    );

    let held = driver.engine().restorable();
    let now = world.clock.now_ms();
    let restart = Engine::open(
        world.journal.clone(),
        Arc::new(world.clock.clone()),
        registrations(&world.settings),
        7,
    )
    .expect("the journal restores")
    .with_sweep(world.settings.sweep_secs * 1000, world.changes.clone());
    let restored = restart.restorable();
    assert!(
        !held.carries.is_empty() && !held.deadlines.is_empty(),
        "a run that held nothing proves nothing: {held:?}"
    );
    assert_eq!(restored.carries, held.carries);
    let lost: Vec<_> = held
        .deadlines
        .iter()
        .filter(|(key, at)| {
            !restored
                .deadlines
                .get(*key)
                .is_some_and(|r| r.abs_diff((**at).max(now)) <= MIN || r.abs_diff(**at) <= MIN)
        })
        .map(|(key, at)| (key, at, restored.deadlines.get(key)))
        .collect();
    assert!(
        lost.is_empty(),
        "deadlines a restart did not hand back, at {now}: {lost:?}"
    );
    let extra: Vec<_> = restored
        .deadlines
        .iter()
        .filter(|(key, _)| !held.deadlines.contains_key(*key))
        .collect();
    assert!(
        extra.is_empty(),
        "deadlines a restart handed back that the run did not hold, at {now}: {extra:?}"
    );
    println!("{} turns in two working hours", working.len());
}
