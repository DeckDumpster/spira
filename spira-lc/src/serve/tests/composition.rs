use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use lifecycle::bead::{BeadEvent, BeadEventKind, BeadState};
use runtime::ports::VirtualClock;
use serde_json::json;
use spira_otel::metrics::fixture::Capture;
use spira_otel::metrics::Point;
use state_store::{Config, Contract, Object, Ports, Request, Txn};
use state_store_sqlite::{Options, SqliteBackend};
use testkit::broker::{Broker, Subscriber};
use testkit::TempDir;

use super::super::compose::{compose, BrokerEdge, Edges, Pace, COMPONENTS};
use crate::control::served::StoreEdge;
use crate::control::store::Outcome;
use crate::durability::OffBox;

/// Bounds each wait on a named signal, so a broken edge fails instead of hanging; no run that is
/// merely slow reaches it.
const FAILSAFE: Duration = Duration::from_secs(30);
/// About what production holds: gone records of names resident of no family, sorting before the retired ones.
const GONE_NAMES: usize = 320;
/// The components whose edge is the beads database, which no throwaway instance stands in for yet.
const UNASSERTED: [&str; 4] = [
    "settler",
    "plan mirror",
    "content committer",
    "filing publisher",
];

/// For each pass: the waits it has entered and the waits released.
type Counts = std::collections::BTreeMap<&'static str, (u64, u64)>;

/// Each periodic pass runs when the test steps it, and `step` returns once it has run.
#[derive(Default)]
struct Steps {
    state: Mutex<Counts>,
    changed: Condvar,
    heard: Mutex<BTreeSet<String>>,
    heard_changed: Condvar,
}

impl Pace for Steps {
    fn wait(&self, pass: &'static str, _every: Duration) {
        let mut state = self.state.lock().unwrap();
        let ticket = {
            let counts = state.entry(pass).or_default();
            counts.0 += 1;
            counts.0
        };
        self.changed.notify_all();
        while state[pass].1 < ticket {
            state = self.changed.wait(state).unwrap();
        }
    }

    fn heard(&self, topic: &str) {
        self.heard.lock().unwrap().insert(topic.to_string());
        self.heard_changed.notify_all();
    }
}

impl Steps {
    fn until_heard(&self, topic: &str) {
        let (_heard, timeout) = self
            .heard_changed
            .wait_timeout_while(self.heard.lock().unwrap(), FAILSAFE, |heard| {
                !heard.contains(topic)
            })
            .unwrap();
        assert!(!timeout.timed_out(), "the topic tap never heard {topic}");
    }

    fn until_parked<'a>(
        &self,
        mut state: std::sync::MutexGuard<'a, Counts>,
        pass: &str,
    ) -> std::sync::MutexGuard<'a, Counts> {
        while state
            .get(pass)
            .is_none_or(|(entered, released)| entered <= released)
        {
            let (next, timeout) = self.changed.wait_timeout(state, FAILSAFE).unwrap();
            state = next;
            assert!(!timeout.timed_out(), "the {pass} pass is not parked");
        }
        state
    }

    /// Lets the parked `pass` run once and waits until it has parked again.
    fn step(&self, pass: &'static str) {
        let mut state = self.until_parked(self.state.lock().unwrap(), pass);
        state.get_mut(pass).unwrap().1 += 1;
        self.changed.notify_all();
        drop(self.until_parked(state, pass));
    }
}

fn gone_record(name: &str) -> (String, String) {
    (
        format!("publisher/{name}"),
        json!({"state": "gone"}).to_string(),
    )
}

/// Retained state of production's shape: gone records of retired names that no family has as a
/// resident, a gone `pr-notify`, and `spira-runtime`'s up record announcing `pr/+/+` after them all.
fn production_broker() -> (Broker, Vec<String>, spira_pub::Publisher) {
    let broker = Broker::up();
    let retired: Vec<String> = (0..GONE_NAMES)
        .map(|n| format!("dwarf-sp-{n:06}"))
        .chain(["pr-notify".to_string()])
        .collect();
    testkit::broker::retain(
        broker.socket(),
        &retired.iter().map(|n| gone_record(n)).collect::<Vec<_>>(),
    );
    let mut options = spira_pub::Options::new(
        broker.socket(),
        Arc::new(VirtualClock::new(0)),
        Box::new(ports::SeededRng::new(7)),
    );
    options.connect_deadline = FAILSAFE;
    let runtime = spira_pub::Publisher::with("spira-runtime", options).unwrap();
    runtime.resident_for(&["pr/+/+"]);
    runtime.connect().unwrap();
    (broker, retired, runtime)
}

/// A control store file that already holds `pr/spira/+` resident to the retired `pr-notify`.
fn seeded_store(path: &std::path::Path) {
    let backend = SqliteBackend::open(
        path,
        Options {
            max_read_ms: testkit::LOADED_HOST_MAX_READ_MS,
            ..Options::default()
        },
    )
    .unwrap();
    let clock = VirtualClock::new(1_000);
    let contract = Contract::open(
        backend,
        Ports::virtual_clock(&clock),
        Config {
            min_lock_ttl_ms: 1_000,
        },
    )
    .unwrap();
    let before = json!({
        "family": "pr/spira/+", "retained": true, "mixed": false,
        "first_seen": 1_000, "last_seen": 1_000,
        "publishers": ["pr-notify"], "resident": ["pr-notify"],
    });
    contract
        .txn(
            &Txn::new().put(
                &crate::control::keys::topic("pr/spira/+"),
                Object::new(before),
            ),
            &Request::new("seed/1", "test", "seed"),
        )
        .unwrap();
}

/// The filter for every topic beside `topic`.
fn siblings(topic: &str) -> String {
    format!("{}/+", topic.rsplit_once('/').unwrap().0)
}

/// Reads what `subscriber` is delivered into `held`, each topic's last non-empty payload (an empty
/// one is a clear), until `done` holds of it, or panics naming `what` and the topics it was handed.
fn delivered_until(
    subscriber: &mut Subscriber,
    filter: &str,
    what: &str,
    held: &mut BTreeMap<String, String>,
    done: impl Fn(&BTreeMap<String, String>) -> bool,
) {
    let end = Instant::now() + FAILSAFE;
    while !done(held) {
        let left = end.saturating_duration_since(Instant::now());
        let Some(message) = subscriber.recv_within(left) else {
            let topics: Vec<&String> = held.keys().take(8).collect();
            panic!(
                "{what}: the retained topics seen under {filter}: {} (first {topics:?})",
                held.len(),
            );
        };
        match String::from_utf8_lossy(&message.payload).into_owned() {
            payload if payload.is_empty() => held.remove(&message.topic),
            payload => held.insert(message.topic, payload),
        };
    }
}

/// Waits for `topic` to be retained, as a subscriber to its siblings is handed it.
fn retained_until_delivered(broker: &Broker, topic: &str) {
    let filter = siblings(topic);
    let mut subscriber = Subscriber::to(broker.socket(), &[&filter]);
    delivered_until(
        &mut subscriber,
        &filter,
        topic,
        &mut BTreeMap::new(),
        |held| held.contains_key(topic),
    );
}

/// Waits for a sample the metrics endpoint is pushed that satisfies `named`.
fn pushed(metrics: &Capture, what: &str, named: impl Fn(&str) -> bool) {
    let (held, all) = metrics.wait_until(|all| all.iter().any(|s| named(&s.name)), FAILSAFE);
    let names: BTreeSet<&str> = all.iter().map(|s| s.name.as_str()).collect();
    assert!(held, "{what} not pushed; the metrics seen: {names:?}");
}

#[test_id(tieoquq)]
#[test]
fn every_effect_a_hosted_component_declares_reaches_its_edge_through_the_composition_serve_builds()
{
    let _env = testkit::env_read();
    let dir = TempDir::new("lc-compose");
    let run = dir.join("run");
    std::fs::create_dir_all(&run).unwrap();
    let store_file = dir.join("control.db");
    seeded_store(&store_file);
    let (broker, retired, _runtime) = production_broker();
    let collector = spira_otel::fixture::Collector::start();
    let metrics = Capture::start();
    let off_box = dir.join("off-box");
    let ship_dir = dir.join("ship");
    let steps = Arc::new(Steps::default());
    let handed: Arc<std::sync::Mutex<Option<std::os::fd::OwnedFd>>> = Default::default();
    let clock = VirtualClock::new(1_000);
    // This installation held the lease when its lc-serve last stopped.
    let s3 = crate::lease::tests::StandIn::start();
    let boot = spira_provider_sdk::process::boot_id().expect("a boot id");
    std::fs::write(run.join("installation-id"), "me\n").unwrap();
    std::fs::write(
        run.join("lease-holding.json"),
        json!({ "boot": boot, "nonces": ["n"] }).to_string(),
    )
    .unwrap();
    s3.plant(br#"{"installation":"me","nonce":"n","backed_up_to":0}"#);
    let edges = Edges {
        lease: Some(crate::lease::served::Edge {
            url: "s3://b/lease/active.json".to_string(),
            key_file: s3.key_file(dir.path()).display().to_string(),
        }),
        tap: (Duration::from_millis(20), Duration::from_millis(100)),
        collector: collector.addr().to_string(),
        ledger_ttl: Duration::from_secs(600),
        limits: crate::slow::Limits {
            answer_ms: 100,
            waiting: vec!["watch".to_string()],
        },
        deadlines: super::super::Deadlines::of(Duration::from_secs(3)),
        metrics_endpoint: Some(metrics.addr.clone()),
        run_dir: Ok(run.clone()),
        store: Some(StoreEdge {
            path: store_file.display().to_string(),
            history_bytes: 1 << 20,
            wal_line_bytes: 1 << 20,
            change_values: true,
            max_read_ms: testkit::LOADED_HOST_MAX_READ_MS,
            slow_query: Duration::from_secs(1),
            lock_floor_ms: 1_000,
            lock_clock_file: String::new(),
            logs_url: "http://127.0.0.1:9".to_string(),
            metrics_endpoint: Some(metrics.addr.clone()),
            serving: true,
            run_dir: Ok(run.clone()),
        }),
        off_box: Some(Ok(OffBox {
            url: format!("file://{}", off_box.display()),
            ship_dir: ship_dir.clone(),
            every_secs: 1,
            snapshot_secs: 3_600,
            max_age_secs: 60,
        })),
        broker: Ok(BrokerEdge {
            socket: broker.socket().to_path_buf(),
            seed: 11,
            connect_deadline: Ok(FAILSAFE),
            clock: Arc::new(VirtualClock::new(0)),
        }),
        clock: Arc::new(clock),
        pace: steps.clone(),
        fdstore: Some(super::super::record::FdStore {
            stored: None,
            deposit: {
                let handed = handed.clone();
                Box::new(move |fd| {
                    *handed.lock().unwrap() = Some(fd.try_clone().map_err(|e| e.to_string())?);
                    Ok(())
                })
            },
        }),
    };
    let mut phases = Vec::new();
    let mut publishers = Subscriber::to(broker.socket(), &["publisher/+"]);
    let store = compose(edges, &crate::control::served::process(), &mut |phase| {
        phases.push(phase)
    })
    .expect("the composition builds")
    .expect("the control store is configured");
    let code = super::super::CODE
        .get()
        .expect("the start recorded the code hold");
    assert!(code.bytes > 0, "{code:?}");
    assert_eq!(code.held_bytes, ports::code_hold::vm_lck().expect("VmLck"));

    let mut asserted: BTreeSet<(&str, &str)> = BTreeSet::new();
    let mut assert_effect = |name: &'static str, effect: &'static str, held: &mut dyn FnMut()| {
        let c = COMPONENTS
            .iter()
            .find(|c| c.name == name)
            .unwrap_or_else(|| panic!("{name} is not a hosted component"));
        assert!(
            c.effects.contains(&effect),
            "{name}: {effect} is checked but not declared"
        );
        if let Err(why) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(&mut *held)) {
            let why = why
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| why.downcast_ref::<&str>().map(|s| s.to_string()))
                .unwrap_or_default();
            panic!("{name}: {effect}: did not arrive: {why}");
        }
        asserted.insert((name, effect));
    };

    // One request through the server's own handler, and one answer through its ledger.
    let answered = {
        use std::io::{Read, Write};
        let (client, server) = std::os::unix::net::UnixStream::pair().unwrap();
        (&client).write_all(b"[\"no-such-verb\"]\n").unwrap();
        super::super::handle(
            &crate::control::served::process(),
            server,
            std::time::Instant::now(),
        );
        let mut got = String::new();
        (&client).read_to_string(&mut got).unwrap();
        got
    };
    assert!(answered.starts_with("{\"exit_code\""), "{answered}");
    let ledger = super::super::LEDGER.get().unwrap();
    ledger
        .answer_in_time("compose-1", FAILSAFE, &mut false, || {
            crate::callers::Answer::out(0, "kept".to_string())
        })
        .unwrap();
    // Sent with the connect's republish, so what commits after it reaches the broker as a commit.
    retained_until_delivered(
        &broker,
        &format!("publisher/{}", crate::control::bridge::PUBLISHER),
    );
    store
        .create(
            "sp-a",
            Some("spira"),
            None,
            100,
            &Request::new("compose/bead", "test", "test.create"),
        )
        .unwrap();
    // A birth commits no audit, so the claim is what the bridge has to publish.
    let born = store
        .record("sp-a")
        .unwrap()
        .expect("sp-a was created")
        .value;
    let claim = BeadEvent {
        expect: BeadState::Ready,
        version: born.row.version,
        kind: BeadEventKind::Claim {
            holder: "dwarf-1".into(),
            lease_until: 1_000,
            stack: Default::default(),
            stack_depth: 0,
            stack_max_depth: 4,
            persona: None,
            directed: None,
            account: None,
            launch: None,
        },
        actor: "test".into(),
        at: Some(100),
    };
    let (claimed, _fence) = store
        .claim(
            "sp-a",
            &claim,
            &Request::new("compose/claim", "test", "test.claim"),
        )
        .unwrap();
    assert!(
        matches!(claimed, Outcome::Applied { .. }),
        "the claim that the bridge is asserted on: {claimed:?}"
    );

    assert_effect(
        "request-span sink",
        "posts a request span to the OTLP collector",
        &mut || {
            super::super::SPANS.get().unwrap().flush();
            let seen = collector.wait_until(
                |posts| !spira_otel::fixture::spans_in(posts).is_empty(),
                FAILSAFE,
            );
            assert!(
                seen,
                "no request span at the collector; posts: {}",
                collector.posts().len()
            );
        },
    );
    assert_effect(
        "lease holder",
        "extends the lease object at lease_url",
        &mut || {
            let end = Instant::now() + FAILSAFE;
            while s3.puts() == 0 {
                assert!(Instant::now() < end, "no extension reached S3");
                std::thread::sleep(Duration::from_millis(20));
            }
        },
    );
    assert_effect(
        "lease holder",
        "writes what it refuses to lease.log in the run directory",
        &mut || {
            // A request with no holder behind it is refused and logged.
            let (_, _) = crate::lease::served::verb(&["outside".into(), "a push".into()]);
            let log = run.join(crate::lease::served::LOG);
            let end = Instant::now() + FAILSAFE;
            loop {
                let said = std::fs::read_to_string(&log).unwrap_or_default();
                if said.contains("holding the lease") {
                    return;
                }
                assert!(Instant::now() < end, "lease.log says: {said:?}");
                crate::disk::flush();
                std::thread::sleep(Duration::from_millis(20));
            }
        },
    );
    assert_effect(
        "lease holder",
        "pushes spira_lease_lacking to the metrics endpoint",
        &mut || {
            s3.plant(br#"{"installation":"other","nonce":"x","backed_up_to":0}"#);
            steps.step("lease");
            pushed(&metrics, "spira_lease_lacking", |n| {
                n == "spira_lease_lacking"
            });
        },
    );
    assert_effect(
        "request ledger",
        "keeps an answer in the memory record handed to the descriptor store",
        &mut || {
            use std::os::unix::fs::FileExt;
            let fd = handed
                .lock()
                .unwrap()
                .take()
                .expect("no record was handed over");
            let mut held = vec![0u8; 4096];
            let n = std::fs::File::from(fd).read_at(&mut held, 0).unwrap();
            let held = String::from_utf8_lossy(&held[..n]);
            assert!(held.contains("compose-1"), "the record holds: {held}");
        },
    );

    assert_effect(
        "metrics handoff",
        "delivers a queued metric push to the metrics endpoint",
        &mut || {
            // A sink with no endpoint of its own: only the queue compose installed reaches one.
            let sink =
                spira_otel::metrics::MetricsSink::new(None, "spira-lc", Duration::from_secs(1));
            crate::metrics_handoff::push(
                &sink,
                &[Point::Gauge {
                    name: "spira_lc_reads_ended",
                    value: 1.0,
                }],
                &[],
            );
            crate::metrics_handoff::flush(FAILSAFE);
            pushed(&metrics, "spira_lc_reads_ended", |n| {
                n == "spira_lc_reads_ended"
            });
        },
    );
    assert_effect(
        "metrics thread",
        "pushes spira_lc_rss_bytes to the metrics endpoint",
        &mut || {
            steps.step("metrics");
            pushed(&metrics, "spira_lc_rss_bytes", |n| {
                n == "spira_lc_rss_bytes"
            });
        },
    );

    assert_effect(
        "shipper",
        "stages a snapshot in the ship directory",
        &mut || {
            steps.step("snapshot");
            let staged = ship_dir.join("queue").join("snapshot");
            assert!(
                std::fs::read_dir(&staged).is_ok_and(|d| d.flatten().next().is_some()),
                "no snapshot staged in {}",
                staged.display()
            );
        },
    );
    assert_effect(
        "shipper",
        "pushes the oldest-unshipped gauge to the metrics endpoint",
        &mut || {
            steps.step("durability");
            pushed(&metrics, crate::durability::GAUGE, |n| {
                n == crate::durability::GAUGE
            });
        },
    );

    assert_effect(
        "store bridge",
        crate::serve::compose::PUBLISHES_STATE,
        &mut || {
            let topic = spira_pub::topics::bead_state("sp-a");
            retained_until_delivered(&broker, &topic);
        },
    );

    assert_effect(
        "store bridge",
        crate::serve::compose::PUBLISHES_SESSIONS,
        &mut || {
            let topic = crate::control::bridge::sessions_topic("sp-a");
            retained_until_delivered(&broker, &topic);
        },
    );

    assert_effect(
        "topic tap",
        "clears retained publisher/<name> of a gone non-resident name",
        &mut || {
            let present = |held: &BTreeMap<String, String>| {
                retired
                    .iter()
                    .filter(|n| held.contains_key(&format!("publisher/{n}")))
                    .count()
            };
            let mut held = BTreeMap::new();
            let all_present = std::cell::Cell::new(false);
            delivered_until(
                &mut publishers,
                "publisher/+",
                &format!(
                    "the clear of {} retained publisher/<name> records",
                    retired.len()
                ),
                &mut held,
                |held| {
                    all_present.set(all_present.get() || present(held) == retired.len());
                    all_present.get() && present(held) == 0
                },
            );
        },
    );
    assert_effect(
        "topic tap",
        "records topic family pr/spira/+ with resident spira-runtime alone in the control store",
        &mut || {
            let resident = || {
                store
                    .contract()
                    .get(&crate::control::keys::topic("pr/spira/+"))
                    .unwrap()
                    .map(|i| i.value.data["resident"].clone())
            };
            steps.until_heard("publisher/spira-runtime");
            steps.step("topic-flush");
            assert_eq!(
                resident(),
                Some(json!(["spira-runtime"])),
                "pr/spira/+ recorded after the tap heard the runtime's up record"
            );
        },
    );

    assert_effect(
        "sweep",
        "writes latency alarm lines to lc-latency.log in the run directory",
        &mut || {
            crate::slow::sample("compose-probe", "compose-test", Duration::from_millis(900));
            steps.step("sweep");
            crate::disk::flush();
            let log = run.join("lc-latency.log");
            let text = std::fs::read_to_string(&log).unwrap_or_default();
            assert!(
                text.contains("compose-probe"),
                "no alarm line in {}: {text:?}",
                log.display()
            );
        },
    );

    assert_eq!(
        phases,
        [
            "config",
            "control-store",
            "shipper",
            "plan",
            "watermark",
            "content-check",
            "writer-grants",
            "policy"
        ],
        "the start-up phases serve writes before it binds"
    );
    let checked_count = asserted.len();
    assert!(checked_count > 0, "no effect was checked");
    let silent: Vec<&str> = COMPONENTS
        .iter()
        .filter(|c| c.effects.is_empty())
        .map(|c| c.name)
        .collect();
    assert_eq!(silent, ["control store", "store gc"]);
    eprintln!("components declaring no effect: {silent:?}");
    for c in COMPONENTS {
        for effect in c.effects {
            let held = asserted.contains(&(c.name, *effect));
            let unasserted = UNASSERTED.contains(&c.name);
            assert!(
                held != unasserted,
                "{}: {effect}: {}",
                c.name,
                if held {
                    "asserted although listed as composed but unasserted"
                } else {
                    "declared and neither asserted nor listed as unasserted"
                }
            );
        }
    }
}
