//! `disk` through the scheduler's own call path: the row composed from its declaration asks
//! `source-host` for free space on the configured paths, answered by the program's double at the
//! boundary, and the prune it decides on reaches the runner as a request.

use std::sync::{Arc, Mutex};

use runtime::host::VirtualDriver;
use runtime::ports::VirtualClock;
use runtime::{Engine, MemJournal};
use sim::doubles::Doubles;
use sim::programs::{ProgramDouble, Step};

use super::registration;

const DECLARATION: &str = include_str!("../task.toml");
const NOW_MS: u64 = 1_000_000;

struct World {
    driver: VirtualDriver,
    program: Arc<ProgramDouble>,
    pruned: Arc<Mutex<Vec<String>>>,
}

fn world(program: ProgramDouble) -> World {
    let (declared, row) = registration::<deciders::disk::Decide>(
        DECLARATION,
        &[
            ("SPIRA_RUNTIME_RECONCILER_BACKSTOP_SECS", "60"),
            ("SPIRA_RECONCILER_INEFFECTUAL_HANDOFF", "3"),
            ("SPIRA_RECONCILER_GRACE_SECS", "600"),
            ("SPIRA_INCIDENT_PRIORITY", "3"),
            ("SPIRA_INCIDENT_LABEL", "incident"),
            ("SPIRA_SCOPE_LABEL", "spira-test"),
            ("SPIRA_DISK_PATHS", "scratch"),
            ("SPIRA_DISK_FLOOR_PCT", "17"),
        ],
    );
    let clock = VirtualClock::new(NOW_MS);
    let engine = Engine::open(MemJournal::new(), Arc::new(clock.clone()), vec![row], 1).unwrap();
    let pruned = Arc::new(Mutex::new(vec![]));
    let said = pruned.clone();
    let runner = Doubles::default()
        .double("host.disk.prune", move |input| {
            said.lock().unwrap().push(input.to_string());
            Ok(String::new())
        })
        .double("store.call", |_| Ok(String::new()));
    let program = Arc::new(program);
    let mut driver =
        VirtualDriver::new(engine, clock, Arc::new(runner)).with_programs(program.clone());
    let (_, stream, tick) = task_kernel::decide::boot(&declared.name);
    driver.engine_mut().start(stream, tick);
    World {
        driver,
        program,
        pruned,
    }
}

fn reading(free_pct: i64) -> String {
    serde_json::json!({
        "paths": [{"path": "scratch", "free_pct": free_pct, "configured": true, "store": false}]
    })
    .to_string()
}

#[test_id(t79pdb3)]
#[test]
fn a_disk_reading_under_the_floor_gets_the_prune_request() {
    let mut w = world(ProgramDouble::new("source-host", "{}").then(Step::Answer(reading(4))));
    w.driver.settle().unwrap();
    let asked = w.program.asked();
    assert_eq!(asked[0].fact, "disk.read");
    let input: serde_json::Value = serde_json::from_str(&asked[0].input).unwrap();
    assert_eq!(input["paths"], serde_json::json!(["scratch"]));
    let pruned = w.pruned.lock().unwrap().clone();
    assert_eq!(pruned.len(), 1, "{pruned:?}");
    let step: serde_json::Value = serde_json::from_str(&pruned[0]).unwrap();
    assert_eq!(step["path"], "scratch");
}

#[test_id(tjvpypv)]
#[test]
fn a_disk_reading_at_the_floor_gets_no_request() {
    let mut w = world(ProgramDouble::new("source-host", "{}").then(Step::Answer(reading(17))));
    w.driver.settle().unwrap();
    assert_eq!(w.program.asked().len(), 1);
    assert!(w.pruned.lock().unwrap().is_empty());
}
