//! Every row of the service's task table, each given its tick (no sweep runs here to deliver a
//! cause), on a world where
//! nothing moves: after one warm hour, two more virtual hours commit no journal turn but the
//! one act that is real at idle. Only the store's head moves, and only by the runtime's own
//! commits. Its own binary, because it pins the process's config so every task decides.

use std::sync::Arc;

use runtime::host::VirtualDriver;
use runtime::ports::{Clock, VirtualClock};
use runtime::{Engine, MemJournal};
use sim::doubles::Doubles;
use spira_runtime::{registrations, tasks};

#[macro_use]
extern crate spira_test_id;

#[path = "registry_world/mod.rs"]
mod registry_world;
use registry_world::{idle_world, said, Counting};

const HOUR: u64 = 3_600_000;

/// Rows of the table whose quiet answer above must reach their `decide`, which a config that
/// did not resolve or an answer that did not parse would stop: each must commit in the warm hour.
const MUST_SPEAK: &[&str] = &[
    "roundvm.section",
    "content.close",
    "lifecycle.section",
    "watch.tower",
    "concierge.ensure",
    "incident.alarms",
    "incident.probe",
];

/// Panics unless the quiet world's answer to `effect` is a snapshot `S` decodes, which an
/// idle task whose quiet proves nothing would not need.
fn decodes<S: serde::de::DeserializeOwned>(world: &Doubles, effect: &str, input: &str) {
    use runtime::host::EffectRunner;
    let answer = world
        .run("probe", &runtime::EffectSpec::probe(effect, input, 1_000))
        .unwrap_or_else(|e| panic!("{effect}: {e}"));
    if let Err(e) = serde_json::from_str::<S>(&answer) {
        panic!("{effect}: the quiet answer is no snapshot: {e}: {answer}");
    }
}

fn assert_table_rows_are_answered(world: &Doubles) {
    use spira_runtime::tasks::{a, b, c, d, e, g};
    decodes::<e::watch_off_box::Snapshot>(world, e::watch_off_box::OBSERVE, "");
    decodes::<b::incident_alarms::Snapshot>(world, b::incident_alarms::OBSERVE, "");
    decodes::<c::roundvm_section::Snapshot>(world, c::roundvm_section::OBSERVE, "");
    decodes::<b::reconcile_content::Snapshot>(world, b::reconcile_content::OBSERVE, "since:40");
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
    let journal = Arc::new(Counting::new(MemJournal::new()));
    let clock = VirtualClock::new(0);
    let doubles = idle_world(journal.clone(), clock.clone());
    assert_table_rows_are_answered(&doubles);
    let c: Arc<dyn Clock> = Arc::new(clock.clone());
    let mut engine = Engine::open(
        journal.clone(),
        c,
        registrations(
            &spira_runtime::tasks::d::acceptance::pinned_settings(&[])
                .expect("the complete fixture's settings"),
        ),
        7,
    )
    .expect("the service's registrations open");
    for (_, stream, kind) in tasks::all().map(|t| (t.boot)()) {
        engine.start(stream, kind);
    }
    let mut driver = VirtualDriver::new(engine, clock, Arc::new(doubles));
    let began = std::time::Instant::now();
    driver.run_until(HOUR).expect("the warm hour runs");
    let warm = journal.turns().len();
    let spoke: std::collections::BTreeSet<String> = journal.turns()[..warm]
        .iter()
        .flat_map(|t| t.task_names().into_iter().map(str::to_string))
        .collect();
    let silent: Vec<&&str> = MUST_SPEAK.iter().filter(|t| !spoke.contains(**t)).collect();
    assert!(
        silent.is_empty(),
        "rows that never committed, so their quiet below proves nothing: {silent:?}"
    );
    driver.run_until(3 * HOUR).expect("the idle hours run");
    println!("three virtual hours took {:?}", began.elapsed());
    let turns = journal.turns();
    let mut counted = std::collections::BTreeMap::<String, usize>::new();
    let mut unexplained = 0;
    let mut sent = 0;
    for t in &turns[warm..] {
        if t.task_names().into_iter().eq([REAL_AT_IDLE])
            && t.state.is_empty()
            && t.cleared.is_empty()
        {
            sent += t.effects.len();
            continue;
        }
        unexplained += 1;
        for line in said(t) {
            *counted.entry(line).or_default() += 1;
        }
    }
    let report: Vec<String> = counted.iter().map(|(l, n)| format!("{n}x {l}")).collect();
    assert!(
        unexplained == 0,
        "{unexplained} turns committed on an unmoved world:\n{}",
        report.join("\n")
    );
    assert_eq!(sent, 2, "one probe of the delivery path per idle hour");
}
