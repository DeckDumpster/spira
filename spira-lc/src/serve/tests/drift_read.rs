use super::*;

use std::sync::atomic::{AtomicU64, Ordering};

use runtime::ports::VirtualClock;
use state_store::{events_key, Backend, Config, Contract, Ports, Rev, Write};
use state_store_sqlite::{Options, SqliteBackend};

use crate::control::store::Store;

/// Event rows one request may read before it is held past its deadline.
const BUDGET: u64 = 600;
/// Events behind the cursor: more than one slice, and more than the budget.
const EVENTS: u64 = 700;

/// The events from the control store on SQLite, everything else from the world's double.
struct Machines<'a> {
    store: &'a Store<SqliteBackend>,
    world: &'a World,
}

impl Machine for Machines<'_> {
    fn call(&mut self, args: &[String]) -> (i32, String) {
        match args.first().map(String::as_str) {
            Some("event-seq") => crate::control::verbs::run(self.store, args, 0),
            _ => {
                let mut world = self.world;
                world.call(args)
            }
        }
    }
}

#[test_id(tdq3x8n)]
#[test]
fn a_drift_read_far_behind_the_head_answers_inside_the_default_deadline() {
    let _env = testkit::env_read();
    let dir = testkit::TempDir::new("lc-serve-drift");
    let rows = Arc::new(AtomicU64::new(0));
    let seen = Arc::clone(&rows);
    let backend = SqliteBackend::open(
        &dir.path().join("control.db"),
        Options {
            max_read_ms: testkit::LOADED_HOST_MAX_READ_MS,
            dated_read_probe: Some(Arc::new(move || {
                if seen.fetch_add(1, Ordering::SeqCst) == BUDGET {
                    std::thread::sleep(2 * test_deadlines().default);
                }
            })),
            ..Options::default()
        },
    )
    .unwrap();
    for main in 1..=EVENTS {
        let put = Write::Put {
            key: events_key(main),
            value: b"{}".to_vec(),
            create_rev: Rev::new(main, 0),
            prev: None,
        };
        assert_eq!(backend.commit(main - 1, &[put]).unwrap(), main);
    }
    let contract = Contract::open(
        backend,
        Ports::virtual_clock(&VirtualClock::new(0)),
        Config {
            min_lock_ttl_ms: 1_000,
        },
    )
    .unwrap();
    let store = Arc::new(Store::new(contract, 1_000));
    let held = Arc::clone(&store);
    let world = Arc::new(Mutex::new(World::new()));
    let work: super::super::Work = Arc::new(move |req| {
        let world = world.lock().unwrap();
        let mut m = Machines {
            store: &held,
            world: &world,
        };
        let mut b = &*world;
        super::super::answer(
            req,
            &mut m,
            &mut b,
            &Content::default(),
            &|| Err("no run dir here".to_string()),
            crate::control::served::process().now(),
        )
    });
    let door = Arc::new(super::super::Door {
        ledger: super::super::Ledger::new(Duration::from_secs(60)),
        work,
        deadlines: test_deadlines(),
        task_reads: None,
        host: crate::control::served::process(),
    });
    rows.store(0, Ordering::SeqCst);
    let (code, out) = send(&door, &["reconcile-content", "--since-seq", "0"], None);
    assert_eq!(code, 0, "{out}");
    let read = rows.load(Ordering::SeqCst);
    assert!(
        read <= BUDGET,
        "one request read {read} event rows, past {BUDGET}"
    );
    let through = crate::reconcile_content::EVENTS_PER_PASS as u64;
    assert!(through < EVENTS);
    assert!(
        out.contains(&format!("through-seq: {through}\nmore-events: true\n")),
        "{out}"
    );
}
