use super::*;

use state_store::{Config, Contract, MemBackend, Object, Ports, Request as Write, Txn};

struct Rig {
    store: Arc<crate::control::store::Store<MemBackend>>,
    door: super::Door,
}

impl Rig {
    fn new(reads: &'static [&'static str]) -> Rig {
        let clock = runtime::ports::VirtualClock::new(1_000);
        let contract = Contract::open(
            MemBackend::new(),
            Ports::virtual_clock(&clock),
            Config {
                min_lock_ttl_ms: 1_000,
            },
        )
        .unwrap();
        let store = Arc::new(crate::control::store::Store::new(contract, 1_000));
        let seed = Txn::new()
            .put("lifecycle/sp-1", Object::new(serde_json::json!({})))
            .put("planning/watermark", Object::new(serde_json::json!({})));
        store
            .contract()
            .txn(&seed, &Write::new("seed", "t", "seed"))
            .unwrap();
        let (served, seen) = (
            store.clone(),
            Arc::new(crate::task_reads::TaskReads::default()),
        );
        let sink: super::TaskReadsSink = Arc::new({
            let served = served.clone();
            move |task, prefixes| seen.note(&served, task, prefixes).unwrap()
        });
        let work: super::Work = Arc::new(move |_| {
            for key in reads {
                served.contract().get(key).unwrap();
            }
            crate::callers::Answer::out(0, String::new())
        });
        let door = super::Door {
            ledger: super::Ledger::new(std::time::Duration::from_secs(60)),
            work,
            deadlines: test_deadlines(),
            task_reads: Some(sink),
            host: crate::control::served::process(),
        };
        Rig { store, door }
    }

    fn call(&self, task: Option<&str>) {
        self.call_verb(task, "list");
    }

    fn call_verb(&self, task: Option<&str>, verb: &str) {
        self.call_argv(task, &[verb]);
    }

    fn call_argv(&self, task: Option<&str>, argv: &[&str]) {
        let req = super::Request {
            argv: argv.iter().map(|a| a.to_string()).collect(),
            stdin: None,
            caller: Default::default(),
            task: task.map(str::to_string),
            request_id: None,
            because: None,
        };
        let now = std::time::Instant::now();
        super::call_request(
            req,
            super::Peer {
                pid: None,
                uid: None,
            },
            &self.door,
            now,
            now,
        );
    }

    fn set(&self, task: &str) -> Option<(Vec<String>, u64)> {
        let item = self
            .store
            .contract()
            .get(&crate::control::keys::task_reads(task))
            .unwrap()?;
        let prefixes = item.value.data["prefixes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p.as_str().unwrap().to_string())
            .collect();
        Some((prefixes, item.mod_rev.main))
    }
}

#[test_id(tf3gkxn)]
#[test]
fn a_tasks_first_read_of_a_prefix_is_written_to_its_set_and_a_repeat_writes_nothing() {
    let rig = Rig::new(&["lifecycle/sp-1", "planning/watermark"]);
    rig.call(Some("t"));
    let (prefixes, rev) = rig.set("t").expect("the first read is written");
    assert_eq!(prefixes, ["lifecycle/", "planning/"]);
    rig.call(Some("t"));
    assert_eq!(
        rig.set("t").unwrap().1,
        rev,
        "the same read again writes nothing"
    );
}

#[test_id(t8cwq2e)]
#[test]
fn a_request_with_no_task_or_from_the_stores_own_watch_or_the_journal_writes_nothing() {
    let rig = Rig::new(&["lifecycle/sp-1"]);
    rig.call(None);
    rig.call(Some("store-watch"));
    rig.call_verb(Some("t"), "journal");
    assert_eq!(
        rig.store
            .contract()
            .list(&["task-reads/"], &state_store::Selector::Everything)
            .unwrap()
            .0
            .len(),
        0
    );
}

#[test_id(tb6nimc)]
#[test]
fn a_write_records_none_of_its_own_store_reads_and_a_read_still_does() {
    let rig = Rig::new(&["requests/call:1-2-3/x", "locks/lifecycle/sp-1"]);
    rig.call_argv(Some("t"), &["close", "sp-1"]);
    assert_eq!(rig.set("t"), None, "a write's reads are the store's own");
    let rig = Rig::new(&["lifecycle/sp-1"]);
    rig.call_argv(Some("t"), &["list"]);
    assert_eq!(rig.set("t").unwrap().0, ["lifecycle/"]);
}

#[test_id(tzgredc)]
#[test]
fn the_dry_run_of_requeue_orphans_records_its_reads_and_the_apply_records_none() {
    let rig = Rig::new(&["lifecycle/sp-1"]);
    rig.call_argv(
        Some("t"),
        &[
            "requeue-orphans",
            "--actor",
            "reconciler",
            "--apply",
            "--only",
            "sp-1",
        ],
    );
    assert_eq!(
        rig.set("t"),
        None,
        "an apply writes, and a write's reads are the store's own"
    );
    rig.call_argv(Some("t"), &["requeue-orphans", "--actor", "reconciler"]);
    assert_eq!(rig.set("t").unwrap().0, ["lifecycle/"]);
}
