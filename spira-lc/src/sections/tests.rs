use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};

use runtime::ports::{Clock, VirtualClock};
use serde_json::{json, Value};
use spira_desired_state::compose::{compose, publish_specs};
use spira_desired_state::producer::parse_fragment;
use spira_otel::metrics::MetricsSink;
use state_store::{
    Backend, Config, Contract, LogEntry, MemBackend, Object, Ports, Request, Rev, Txn, Version,
    Write,
};

use super::{run, Call, Heard};

mod alarms_pass;
mod dwarf_fleet;
mod gate;
mod host;
mod supply;
mod unchanged;
mod vm_pool;

const FLOOR_MS: u64 = 1_000;
/// 2026-10-31T19:40:00Z.
const T0: u64 = 1_793_475_600_000;
const NOW: &str = "2026-10-31T19:40:00Z";
const MIN: u64 = 60_000;
const HOUR: u64 = 60 * MIN;

struct Rig<B: Backend> {
    store: Contract<B>,
    clock: VirtualClock,
    n: Cell<u32>,
    sink: MetricsSink,
    heard: Heard,
}

fn rig_on<B: Backend>(b: B) -> Rig<B> {
    let clock = VirtualClock::new(T0);
    let c = Contract::open(
        b,
        Ports::virtual_clock(&clock),
        Config {
            min_lock_ttl_ms: FLOOR_MS,
        },
    )
    .unwrap();
    Rig {
        store: c,
        clock,
        n: Cell::new(0),
        heard: Default::default(),
        sink: MetricsSink::new(None, "test", std::time::Duration::from_millis(1)),
    }
}

fn rig() -> Rig<MemBackend> {
    rig_on(MemBackend::new())
}

impl<B: Backend> Rig<B> {
    fn call_with(&self, sink: &MetricsSink, argv: &[&str], body: Option<&Value>) -> (i32, Value) {
        self.n.set(self.n.get() + 1);
        let request = format!("t/{}", self.n.get());
        let mut args: Vec<String> = argv.iter().map(|s| s.to_string()).collect();
        if let Some(b) = body {
            args.push("--json".into());
            args.push(b.to_string());
        }
        let call = Call {
            heard: &self.heard,
            now_ms: self.clock.now_ms(),
            request: &request,
            metrics: sink,
        };
        let (code, out) = run(&self.store, &args, &call);
        let v = serde_json::from_str(&out)
            .unwrap_or_else(|e| panic!("{argv:?} answered non-JSON {out:?}: {e}"));
        (code, v)
    }

    fn call(&self, argv: &[&str], body: Option<&Value>) -> (i32, Value) {
        self.call_with(&self.sink, argv, body)
    }

    fn ok(&self, argv: &[&str], body: Option<&Value>) -> Value {
        let (code, v) = self.call(argv, body);
        assert_eq!(code, 0, "{argv:?}: {v}");
        v
    }

    fn refused(&self, argv: &[&str], body: Option<&Value>) -> String {
        let (code, v) = self.call(argv, body);
        assert_eq!(code, 3, "{argv:?} was not refused: {v}");
        v["refused"]["field"].as_str().unwrap().to_string()
    }

    fn head(&self) -> u64 {
        self.store.head().unwrap()
    }

    fn rev_of(&self, r: &str) -> String {
        let (code, v) = self.call(&["section", "get", r], None);
        if code == 1 {
            return "0".into();
        }
        v["section"]["metadata"]["resourceVersion"]
            .as_str()
            .unwrap()
            .to_string()
    }

    fn publish(&self, body: &Value) -> Value {
        let rev = self.rev_of(&format!(
            "Probe/{}",
            body["metadata"]["name"].as_str().unwrap()
        ));
        self.ok(
            &[
                "section",
                "publish-status",
                "--actor",
                "probe",
                "--expect-rev",
                &rev,
            ],
            Some(body),
        )
    }

    fn apply_spec(&self, doc: &Value) -> Value {
        self.ok(&["section", "apply-spec", "--actor", "compose"], Some(doc))
    }

    fn put_record(&self, key: &str, v: Value) {
        let t = Txn::new().put(key, Object::new(v));
        assert!(
            self.store
                .txn(
                    &t,
                    &Request::new(&format!("record/{key}/{}", self.head()), "test", "t")
                )
                .unwrap()
                .succeeded
        );
    }
}

/// A Probe section the schema admits, observed at `at`.
fn status(name: &str, observed_generation: u64, at: &str) -> Value {
    json!({
        "apiVersion": "spira/v1",
        "kind": "Probe",
        "metadata": { "name": name, "owner": "probe", "observedAt": at, "target_latency": "5m", "max_age": "15m" },
        "status": {
            "observedGeneration": observed_generation,
            "depth": { "value": 3.0, "window": "level" },
            "wedged": { "value": 1.0, "window": "1h" },
            "depth_24h": { "value": 40.0, "window": "24h" },
            "conditions": [{ "type": "Deep", "status": "True", "reason": "3 deep", "lastTransitionTime": NOW }],
        },
        "flow": { "consumes": ["vm-pool/slots"], "produces": ["lifecycle/landed"] },
        "distance": { "fn": "max(0, depth) / 5 + wedged", "open": 1.0, "close": 0.5 },
        "actions": [{
            "name": "drain", "class": "local", "step": "one item", "moves": "depth",
            "addresses": ["Deep"], "expected_effect": -1.0, "horizon": "10m",
        }],
    })
}

fn spec(name: &str, depth_max: f64) -> Value {
    json!({
        "apiVersion": "spira/v1", "kind": "Probe", "metadata": { "name": name },
        "spec": { "depth_max": { "value": depth_max, "statute": "law-x" } },
    })
}

#[test_id(tqn60ez)]
#[test]
fn only_the_owner_writes_status_and_only_compose_writes_spec() {
    let r = rig();
    let head = r.head();
    assert_eq!(
        r.refused(
            &[
                "section",
                "publish-status",
                "--actor",
                "intruder",
                "--expect-rev",
                "0"
            ],
            Some(&status("a", 0, NOW))
        ),
        "actor"
    );
    assert_eq!(
        r.refused(
            &["section", "apply-spec", "--actor", "probe"],
            Some(&spec("a", 4.0))
        ),
        "actor"
    );
    assert_eq!(r.head(), head);

    r.apply_spec(&spec("a", 4.0));
    let mut owner_spec = status("a", 1, NOW);
    owner_spec["spec"] = json!({ "depth_max": { "value": 9.0, "statute": "law-x" } });
    let rev = r.rev_of("Probe/a");
    assert_eq!(
        r.refused(
            &[
                "section",
                "publish-status",
                "--actor",
                "probe",
                "--expect-rev",
                &rev
            ],
            Some(&owner_spec)
        ),
        "spec"
    );
    assert_eq!(
        r.refused(
            &[
                "section",
                "publish-status",
                "--actor",
                "probe",
                "--expect-rev",
                "999"
            ],
            Some(&status("a", 1, NOW))
        ),
        "--expect-rev"
    );
    r.publish(&status("a", 1, NOW));
    let got = r.ok(&["section", "get", "Probe/a"], None);
    assert_eq!(
        got["section"]["spec"]["depth_max"]["value"], 4.0,
        "the owner's publish keeps compose's spec"
    );
}

#[test_id(t2we50h)]
#[test]
fn freshness_is_age_against_max_age_and_generation_lag_reads_apart() {
    let r = rig();
    r.publish(&status("a", 0, NOW));
    let got = r.ok(&["section", "get", "Probe/a"], None);
    assert_eq!(got["freshness"]["state"], "Fresh");
    r.clock.advance(16 * MIN);
    let got = r.ok(&["section", "get", "Probe/a"], None);
    assert_eq!(got["freshness"]["state"], "Stale");
    assert!(
        got["freshness"]["reason"]
            .as_str()
            .unwrap()
            .contains("max_age"),
        "{got}"
    );

    let fresh_at = spira_desired_state::store::format_rfc3339(r.clock.now_ms() / 1000);
    assert_eq!(
        r.apply_spec(&spec("a", 4.0))["generation"],
        1,
        "a section published before any spec is at generation 0"
    );
    r.publish(&status("a", 1, &fresh_at));
    assert_eq!(
        r.apply_spec(&spec("a", 4.0))["applied"],
        false,
        "an unchanged spec writes nothing"
    );
    assert_eq!(
        r.apply_spec(&spec("a", 5.0))["generation"],
        2,
        "a spec change bumps generation"
    );
    let v = r.publish(&status("a", 1, &fresh_at));
    assert_eq!(v["generation"], 2, "a status write does not");
    let got = r.ok(&["section", "get", "Probe/a"], None);
    assert_eq!(
        (
            got["freshness"]["state"].as_str(),
            got["caught_up"].as_bool()
        ),
        (Some("Fresh"), Some(false))
    );
    let rev = r.rev_of("Probe/a");
    assert_eq!(
        r.refused(
            &[
                "section",
                "publish-status",
                "--actor",
                "probe",
                "--expect-rev",
                &rev
            ],
            Some(&status("a", 3, &fresh_at))
        ),
        "status.observedGeneration"
    );
    let ahead = spira_desired_state::store::format_rfc3339(r.clock.now_ms() / 1000 + 120);
    assert_eq!(
        r.refused(
            &[
                "section",
                "publish-status",
                "--actor",
                "probe",
                "--expect-rev",
                &rev
            ],
            Some(&status("a", 1, &ahead))
        ),
        "metadata.observedAt",
        "a future stamp would read fresh until the clock caught up"
    );
}

/// A backend that lands one commit the moment the snapshot reaches the sections prefix.
struct Interleave {
    inner: MemBackend,
    fired: AtomicBool,
}

impl Backend for Interleave {
    fn head(&self) -> state_store::Result<u64> {
        self.inner.head()
    }
    fn due(&self, now: u64, limit: usize, at: u64) -> state_store::Result<Vec<String>> {
        self.inner.due(now, limit, at)
    }

    fn owned_by(
        &self,
        owner: &str,
        after: Option<&str>,
        limit: usize,
        at: u64,
    ) -> state_store::Result<Vec<String>> {
        self.inner.owned_by(owner, after, limit, at)
    }
    fn get(&self, key: &str, at: u64) -> state_store::Result<Option<Version>> {
        self.inner.get(key, at)
    }
    fn range(
        &self,
        prefix: &str,
        after: Option<&str>,
        limit: usize,
        at: u64,
    ) -> state_store::Result<Vec<(String, Version)>> {
        if prefix == spira_desired_state::section::SECTIONS_PREFIX
            && !self.fired.swap(true, Ordering::SeqCst)
        {
            let head = self.inner.head()?;
            let late = |key: &str, v: Value, sub: u32| Write::Put {
                key: key.into(),
                value: Object::new(v).with_ttl(60).encode(),
                create_rev: Rev::new(head + 1, sub),
                prev: None,
            };
            self.inner.commit(
                head,
                &[late(
                    "telemetry/sections/Probe/late",
                    status("late", 0, NOW),
                    0,
                )],
            )?;
        }
        self.inner.range(prefix, after, limit, at)
    }
    fn commit(&self, expect: u64, batch: &[Write]) -> state_store::Result<u64> {
        self.inner.commit(expect, batch)
    }
    fn log(&self, from: u64, max_mains: usize) -> state_store::Result<Vec<LogEntry>> {
        self.inner.log(from, max_mains)
    }
    fn compact(&self, rev: u64) -> state_store::Result<()> {
        self.inner.compact(rev)
    }
    fn compacted(&self) -> state_store::Result<u64> {
        self.inner.compacted()
    }
}

#[test_id(tnvdyss)]
#[test]
fn snapshot_reads_every_section_at_one_list_rev() {
    let r = rig_on(Interleave {
        inner: MemBackend::new(),
        fired: AtomicBool::new(true),
    });
    r.publish(&status("a", 0, NOW));
    let before = r.head();
    r.store.backend().fired.store(false, Ordering::SeqCst);
    let snap = r.ok(&["section", "snapshot"], None);
    assert!(
        r.head() > before,
        "a commit landed while the snapshot was listing"
    );
    assert_eq!(snap["list_rev"], before);
    let names: Vec<_> = snap["sections"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["section"]["metadata"]["name"].clone())
        .collect();
    assert_eq!(names, [json!("a")], "the late section is past the snapshot");

    let later = r.ok(&["section", "snapshot"], None);
    assert_eq!(later["sections"].as_array().unwrap().len(), 2);
}

const FRAGMENT: &str = r#"
[producer]
producer = "operator"
version = "1"
time = "2026-10-31T00:00:00Z"

[[resources]]
apiVersion = "spira/v1"
kind = "Probe"
[resources.metadata]
name = "a"
[resources.spec]
depth_max = { value = 4.0, statute = "law-x" }
"#;

#[test_id(t02wnkl)]
#[test]
fn compose_publishes_a_section_kinds_spec_and_nothing_without_one() {
    let r = rig();
    let mut apply = |body: &Value| {
        let (code, v) = r.call(&["section", "apply-spec", "--actor", "compose"], Some(body));
        if code == 0 {
            Ok(())
        } else {
            Err(v.to_string())
        }
    };
    let composite = compose(&[parse_fragment(FRAGMENT).unwrap()]).unwrap();
    assert_eq!(publish_specs(&composite, &mut apply).unwrap(), 1);
    let got = r.ok(&["section", "get", "Probe/a"], None);
    assert_eq!(
        got["section"]["spec"]["depth_max"],
        json!({ "value": 4.0, "statute": "law-x" })
    );
    assert_eq!(got["section"]["metadata"]["owner"], "probe");
    assert_eq!(
        got["freshness"]["state"], "Stale",
        "no status is published yet"
    );

    let head = r.head();
    let default =
        parse_fragment(include_str!("../../../desired-state/examples/default.toml")).unwrap();
    let composite = compose(&[default]).unwrap();
    assert_eq!(publish_specs(&composite, &mut apply).unwrap(), 0);
    assert_eq!(
        r.head(),
        head,
        "with no section kind, compose writes nothing"
    );
}

#[test_id(t5yh80f)]
#[test]
fn every_answer_is_json_and_list_filters_by_kind() {
    let r = rig();
    for argv in [
        &["section", "get", "nope"][..],
        &["section", "frob"],
        &["lock", "acquire", "reconciler"],
    ] {
        let (code, v) = r.call(argv, None);
        assert_eq!(code, 2, "{argv:?}: {v}");
        assert!(v["cannot_tell"].is_string(), "{argv:?}: {v}");
    }
    assert_eq!(r.call(&["section", "get", "Probe/none"], None).0, 1);
    assert_eq!(
        r.call(&["section", "get", "Andon/cord"], None).0,
        1,
        "an unregistered kind reads as absent"
    );
    assert_eq!(
        r.refused(
            &[
                "lock",
                "acquire",
                &crate::keys::claim_resource("sp-a"),
                "--ttl",
                "60",
                "--holder",
                "h"
            ],
            None
        ),
        "resource"
    );
    r.publish(&status("a", 0, NOW));
    assert_eq!(
        r.ok(&["section", "list", "--kind", "Probe"], None)["sections"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        r.ok(&["section", "list", "--kind", "Other"], None)["sections"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    let bad = Txn::new().put(
        "telemetry/sections/Probe/bad",
        Object::new(json!({ "kind": "Probe" })).with_ttl(60),
    );
    assert!(
        r.store
            .txn(&bad, &Request::new("bad", "test", "t"))
            .unwrap()
            .succeeded
    );
    let listed = r.ok(&["section", "list"], None);
    assert_eq!(
        listed["sections"].as_array().unwrap().len(),
        1,
        "one bad record does not blind the rest: {listed}"
    );
    assert_eq!(
        listed["undecodable"],
        json!(["telemetry/sections/Probe/bad"])
    );
}

#[test_id(tznec9x)]
#[test]
fn lock_show_names_a_round_leases_token_ttl_and_the_holder_its_record_names() {
    let r = rig();
    let lock = "round/spira/b-1";
    assert_eq!(
        r.call(&["lock", "show", lock], None).0,
        1,
        "nothing holds it yet"
    );
    let held = r.ok(
        &["lock", "acquire", lock, "--ttl", "300", "--holder", "rc"],
        None,
    );
    let token = held["token"].as_str().unwrap().to_string();
    let (main, sub) = token.split_once('.').unwrap();
    let last = json!({ "main": main.parse::<u64>().unwrap(), "sub": sub.parse::<u32>().unwrap() });
    r.put_record(
        "batches/spira/b-1",
        json!({ "state": "OPEN", "lease_holder": "round-recert", "last_lease_token": last }),
    );
    r.clock.advance(60_000);
    let v = r.ok(&["lock", "show", lock], None);
    assert_eq!(
        (
            v["token"].as_str(),
            v["holder"].as_str(),
            v["ttl_left_secs"].as_u64()
        ),
        (Some(token.as_str()), Some("round-recert"), Some(240))
    );
    let other = json!({ "main": main.parse::<u64>().unwrap() + 1000, "sub": 0 });
    r.put_record(
        "batches/spira/b-1",
        json!({ "state": "OPEN", "lease_holder": "old", "last_lease_token": other }),
    );
    assert_eq!(
        r.ok(&["lock", "show", lock], None)["holder"],
        Value::Null,
        "a record naming another token names no holder"
    );
    r.clock.advance(241_000);
    assert_eq!(
        r.call(&["lock", "show", lock], None).0,
        1,
        "a lapsed lease holds nothing"
    );
}
