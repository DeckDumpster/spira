//! The scheduler's hot reads answered from the projection the store's watch keeps current: a
//! state change shows within one watch round-trip, a cut watch makes every reader refuse, and
//! none of it touches the store's socket. One test: the projection is installed once per process.
//! The watch is driven by `poll()` on the test's own thread, so each step has applied when it returns.

#[macro_use]
extern crate spira_test_id;
use std::os::unix::net::UnixListener;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use spira_store::lc_call::{LcClient, Reply, Transport};
use spira_runtime::tasks::a::czar::{certified_pool, Read};
use store_view::Projection;

struct Store {
    rows: Vec<Value>,
}

struct Double {
    store: Arc<Mutex<Store>>,
    deliveries: Mutex<VecDeque<String>>,
    cut: Arc<AtomicBool>,
}

fn bead(id: &str, state: &str, holds: &str) -> Value {
    json!({ "bead_id": id, "state": state, "holds": holds, "express": "0", "repo": "alpha", "updated_at": 4_000_000_000_i64 })
}

fn open_round() -> Value {
    let data = json!({
        "batch_id": "b-open", "repo": "alpha", "state": "Open", "parent": null, "head": "h1", "base": "b0", "run": null,
        "reason": null, "pass": 0, "phase": null, "version": 1, "members": [{ "bead_id": "a-1", "tip": "t1" }], "opened_at": 1_700_000_000_i64,
    });
    json!({ "key": "batches/alpha/b-open", "value": { "metadata": {}, "data": data }, "mod_rev": { "main": 3, "sub": 0 }, "create_rev": { "main": 3, "sub": 0 }, "lock_expires_at_ms": null })
}

impl Transport for Double {
    fn exchange(&self, argv: &[String], _: Option<&str>, _: Duration) -> Result<Reply, String> {
        let ok = |out: String| Ok(Reply { code: 0, out, err: String::new(), read_ended: false });
        match argv[0].as_str() {
            "rc" => ok(json!({ "ok": { "items": [open_round()], "list_rev": 5 } }).to_string()),
            "list" => {
                let rows = self.store.lock().unwrap().rows.clone();
                let ids: Option<Vec<&str>> = argv.iter().position(|a| a == "--ids").map(|i| argv[i + 1].split(',').collect());
                let kept: Vec<Value> = rows.into_iter().filter(|r| ids.as_ref().is_none_or(|ids| ids.contains(&r["bead_id"].as_str().unwrap()))).collect();
                ok(Value::Array(kept).to_string())
            }
            "watch" if self.cut.load(Ordering::SeqCst) => Err("the watch is cut".into()),
            "watch" => ok(self.deliveries.lock().unwrap().pop_front().unwrap_or_else(|| json!({ "progress_rev": 5 }).to_string())),
            other => Err(format!("unscripted {other}")),
        }
    }
}

#[test_id(tdif1cu)]
#[test]
fn hot_reads_follow_the_watch_refuse_when_it_is_cut_and_never_ask_the_store() {
    let dir = testkit::TempDir::new("store-hot-reads");
    let sock = dir.path().join("lc.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    let asked = Arc::new(AtomicUsize::new(0));
    let counted = asked.clone();
    std::thread::spawn(move || {
        for _ in listener.incoming() {
            counted.fetch_add(1, Ordering::SeqCst);
        }
    });

    let store = Arc::new(Mutex::new(Store { rows: vec![bead("a-1", "SUBMITTED", "[]"), bead("a-2", "SUBMITTED", "[]"), bead("a-3", "SUBMITTED", "[\"ask\"]"), bead("a-9", "CERTIFIED", "[]")] }));
    let cut = Arc::new(AtomicBool::new(false));
    let double = Arc::new(Double { store: store.clone(), deliveries: Mutex::default(), cut: cut.clone() });
    let now = Arc::new(Mutex::new(Instant::now()));
    let clock = now.clone();
    let views = Arc::new(Projection::new(LcClient::over(double.clone(), true), Duration::from_millis(400), Arc::new(move || *clock.lock().unwrap())));
    assert!(Arc::ptr_eq(&store_view::install(views.clone()), &views), "the first install stands");
    views.load().unwrap();

    let lc = LcClient::socket(&sock);
    assert_eq!(certified_pool(&lc, "alpha"), Read::Observed(vec!["a-9".to_string()]));

    store.lock().unwrap().rows[0] = bead("a-1", "CERTIFIED", "[]");
    double.deliveries.lock().unwrap().push_back(json!({ "events": [{ "key": "lifecycle/a-1", "rev": { "main": 6, "sub": 0 }, "value": {}, "create_rev": null, "prev_mod_rev": null }], "through": 6 }).to_string());
    views.poll().unwrap();
    assert_eq!(certified_pool(&lc, "alpha"), Read::Observed(vec!["a-1".to_string(), "a-9".to_string()]));

    let second = Arc::new(Projection::new(LcClient::over(Arc::new(Double { store, deliveries: Mutex::default(), cut: cut.clone() }), true), Duration::from_secs(1), Arc::new(Instant::now)));
    assert!(!Arc::ptr_eq(&store_view::install(second.clone()), &second), "a second projection never replaces the one readers hold");

    cut.store(true, Ordering::SeqCst);
    assert!(views.poll().is_err(), "the cut watch refused");
    *now.lock().unwrap() += Duration::from_secs(1);
    assert!(matches!(certified_pool(&lc, "alpha"), Read::Unobservable(why) if why.contains("the watch is lost")));
    assert_eq!(asked.load(Ordering::SeqCst), 0, "no hot read reached the store's socket, cut or not");
}
