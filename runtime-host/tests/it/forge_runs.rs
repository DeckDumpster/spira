//! A finished dispatched run, from a signed delivery (live or replayed from the delivery log) to
//! the retained `run/<repo>/<workflow>` value on a real broker.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use ports::{SeededRng, VirtualClock};
use ring::hmac;
use runtime::host::Submit;
use runtime::ForgeKind;
use runtime_host::dial::Dial;
use runtime_host::sources::forge_catchup::{CatchUp, DeliveryLog, Entry, Handles, Page};
use runtime_host::sources::forge_hook::{Admit, Counts, ForgeHook, Reason};
use runtime_host::sources::forge_runs::RunReader;
use serde_json::{json, Value};
use spira_pub::{Options, Publisher};
use testkit::broker::{retained, Broker, Subscriber};
use testkit::TempDir;

const FAILSAFE: Duration = Duration::from_secs(30);
const SECRET: &[u8] = b"hook secret";
const TOPIC: &str = "run/widgets/deploy.yml";
const NOW: u64 = 1_000_000;

/// The forge's runs by id; the first `failing` reads do not answer.
#[derive(Default)]
struct Forge {
    runs: Mutex<BTreeMap<u64, Value>>,
    failing: AtomicUsize,
    /// Told the id of each read.
    asked: Mutex<Option<mpsc::Sender<u64>>>,
}

impl RunReader for Forge {
    fn run(&self, slug: &str, run: u64) -> Result<Value, String> {
        assert_eq!(slug, "acme/widgets");
        if let Some(asked) = self.asked.lock().unwrap().as_ref() {
            let _ = asked.send(run);
        }
        let failed = self
            .failing
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1));
        if failed.is_ok() {
            return Err("status code 502".into());
        }
        self.runs
            .lock()
            .unwrap()
            .get(&run)
            .cloned()
            .ok_or_else(|| "status code 404".into())
    }
}

/// GitHub's delivery log, newest first.
#[derive(Default)]
struct Log(Mutex<Vec<(Entry, Vec<u8>)>>);

impl DeliveryLog for Log {
    fn page(&self, _: Option<&str>) -> Result<Page, String> {
        let entries = self.0.lock().unwrap();
        Ok((entries.iter().map(|(e, _)| e.clone()).collect(), None))
    }

    fn payload(&self, id: u64) -> Result<Vec<u8>, String> {
        let entries = self.0.lock().unwrap();
        let found = entries.iter().find(|(e, _)| e.id == id);
        found.map(|(_, b)| b.clone()).ok_or_else(|| "none".into())
    }
}

fn run(id: u64, event: &str, file: &str, minute: u64) -> Value {
    json!({
        "id": id, "event": event, "status": "completed", "conclusion": "failure",
        "html_url": format!("https://forge.test/acme/widgets/actions/runs/{id}"),
        "head_branch": "release", "head_sha": "abc123", "actor": {"login": "someone"},
        "path": format!(".github/workflows/{file}"),
        "updated_at": format!("1970-01-01T00:{minute:02}:00Z"),
    })
}

fn finished(repository: &str, id: u64, event: &str) -> Vec<u8> {
    json!({
        "action": "completed",
        "workflow_run": {"id": id, "event": event},
        "repository": {"full_name": repository},
    })
    .to_string()
    .into_bytes()
}

struct Rig {
    broker: Broker,
    run_dir: TempDir,
    forge: Arc<Forge>,
    log: Arc<Log>,
    counts: Arc<Counts>,
    woken: Arc<Mutex<Vec<String>>>,
    funnel: Handles,
}

impl Rig {
    fn new() -> Rig {
        let run_dir = TempDir::new("forge-runs");
        std::fs::write(run_dir.path().join("secret"), SECRET).unwrap();
        Rig {
            broker: Broker::up(),
            run_dir,
            forge: Arc::default(),
            log: Arc::default(),
            counts: Arc::default(),
            woken: Arc::default(),
            funnel: Handles::default(),
        }
    }

    fn forge_holds(&self, run: Value) {
        let id = run["id"].as_u64().unwrap();
        self.forge.runs.lock().unwrap().insert(id, run);
    }

    fn dial(&self) -> Dial {
        let socket = self.broker.socket().to_path_buf();
        Dial::new(move |name| {
            let mut options = Options::new(
                &socket,
                Arc::new(VirtualClock::new(0)),
                Box::new(SeededRng::new(3)),
            );
            options.connect_deadline = FAILSAFE;
            Publisher::with(name, options)
        })
    }

    fn hook(&self) -> ForgeHook {
        let dir = self.run_dir.path().to_path_buf();
        let secret = dir.join("secret").to_str().unwrap().to_string();
        let run = dir.to_str().unwrap().to_string();
        let cfg = move |k: &str| -> Result<String, String> {
            Ok(match k {
                "SPIRA_FORGE_HOOK_SECRET_FILE" => secret.clone(),
                "SPIRA_RUN" => run.clone(),
                "SPIRA_FORGE_HOOK_PORT" => "8123".into(),
                "SPIRA_FORGE_HOOK_MAX_BYTES" => "65536".into(),
                "SPIRA_FORGE_HOOK_IO_SECS" => "30".into(),
                "SPIRA_FORGE_HOOK_MAX_CONNS" => "4".into(),
                _ => String::new(),
            })
        };
        let clock = Arc::new(VirtualClock::new(NOW * 1000));
        let admit = Admit {
            repos: BTreeSet::from(["acme/widgets".into(), "acme/unlisted".into()]),
            kinds: BTreeSet::from([ForgeKind::Check, ForgeKind::Push]),
            catchup: self.funnel.clone(),
            counts: self.counts.clone(),
            names: BTreeMap::from([("acme/widgets".into(), "widgets".into())]),
            dial: Some(self.dial()),
        };
        let mut hook = ForgeHook::configured(&cfg, admit, clock.clone()).unwrap();
        Arc::get_mut(&mut hook.runs).unwrap().reader = self.forge.clone();
        hook.catchup = Arc::new(CatchUp::new(
            self.log.clone(),
            clock,
            dir,
            self.funnel.clone(),
            FAILSAFE,
        ));
        hook
    }

    /// The source serving on a loopback port until the returned runtime is dropped.
    fn serve(&self) -> (tokio::runtime::Runtime, SocketAddr) {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let listener = rt
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Submit>(8);
        let woken = self.woken.clone();
        rt.spawn(async move {
            while let Some(s) = rx.recv().await {
                woken.lock().unwrap().push(format!("{:?}", s.kind));
                if let Some(reply) = s.reply {
                    let _ = reply.send(Ok(()));
                }
            }
        });
        let hook = self.hook();
        rt.spawn(async move { hook.serve(listener, tx, std::future::pending()).await });
        (rt, addr)
    }

    fn subscriber(&self) -> Subscriber {
        Subscriber::to(self.broker.socket(), &["run/+/+"])
    }

    fn held(&self) -> Vec<(String, Value)> {
        retained(self.broker.socket(), "run/+/+")
            .into_iter()
            .map(|(t, v)| (t, serde_json::from_str(&v).unwrap()))
            .collect()
    }
}

fn deliver(addr: SocketAddr, guid: &str, event: &str, body: &[u8]) {
    let tag = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, SECRET), body);
    let hex: String = tag.as_ref().iter().map(|b| format!("{b:02x}")).collect();
    let head = format!(
        "POST /github HTTP/1.1\r\nX-Hub-Signature-256: sha256={hex}\r\nX-GitHub-Delivery: {guid}\r\n\
         X-GitHub-Event: {event}\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    let mut tcp = TcpStream::connect(addr).unwrap();
    tcp.set_read_timeout(Some(FAILSAFE)).unwrap();
    tcp.write_all(head.as_bytes()).unwrap();
    tcp.write_all(body).unwrap();
    let mut reply = String::new();
    tcp.read_to_string(&mut reply).unwrap();
    assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
}

fn dispatched(addr: SocketAddr, guid: &str, id: u64) {
    let body = finished("Acme/Widgets", id, "workflow_dispatch");
    deliver(addr, guid, "workflow_run", &body);
}

/// The values said on `run/+/+`, up to and including the one of run `last`.
fn said_until(sub: &mut Subscriber, last: u64) -> Vec<(String, Value)> {
    let mut said = Vec::new();
    loop {
        let got = sub.recv();
        let value: Value = serde_json::from_slice(&got.payload).unwrap();
        let done = value["run"] == last;
        said.push((got.topic, value));
        if done {
            return said;
        }
    }
}

fn expected(id: u64) -> Value {
    json!({
        "run": id, "workflow": "deploy.yml", "conclusion": "failure",
        "url": format!("https://forge.test/acme/widgets/actions/runs/{id}"),
        "branch": "release", "sha": "abc123", "actor": "someone", "at": 60,
    })
}

#[test_id(tw5zhyb)]
#[test]
fn a_dispatched_runs_delivery_publishes_its_finish_retained_and_wakes_nothing() {
    let rig = Rig::new();
    rig.forge_holds(run(41, "workflow_dispatch", "deploy.yml", 1));
    let mut sub = rig.subscriber();
    let (_rt, addr) = rig.serve();

    dispatched(addr, "d1", 41);

    assert_eq!(
        said_until(&mut sub, 41),
        [(TOPIC.to_string(), expected(41))]
    );
    assert_eq!(rig.held(), [(TOPIC.to_string(), expected(41))]);
    assert!(rig.woken.lock().unwrap().is_empty());
}

#[test_id(tk0mogg)]
#[test]
fn a_finish_replayed_from_the_delivery_log_publishes_the_same_value() {
    let rig = Rig::new();
    rig.forge_holds(run(41, "workflow_dispatch", "deploy.yml", 1));
    let kept = rig.run_dir.path().join("forge-hook");
    std::fs::create_dir_all(&kept).unwrap();
    std::fs::write(
        kept.join("position"),
        json!({"delivery": "old", "at": NOW - 100}).to_string(),
    )
    .unwrap();
    std::fs::write(kept.join("delivered"), "old\n").unwrap();
    let entry = |id, guid: &str, at| Entry {
        id,
        guid: guid.into(),
        at,
        event: "workflow_run".into(),
    };
    *rig.log.0.lock().unwrap() = vec![
        (
            entry(2, "d1", NOW - 50),
            finished("acme/widgets", 41, "workflow_dispatch"),
        ),
        (entry(1, "old", NOW - 100), Vec::new()),
    ];
    let mut sub = rig.subscriber();
    let (_rt, _) = rig.serve();

    assert_eq!(
        said_until(&mut sub, 41),
        [(TOPIC.to_string(), expected(41))]
    );
    assert_eq!(rig.held(), [(TOPIC.to_string(), expected(41))]);
}

#[test_id(ta2i7nb)]
#[test]
fn other_runs_and_unregistered_repositories_publish_nothing_and_a_pull_request_still_wakes_check() {
    let rig = Rig::new();
    for (id, event) in [(1, "pull_request"), (2, "push"), (3, "schedule")] {
        rig.forge_holds(run(id, event, "gate.yml", 1));
    }
    rig.forge_holds(run(4, "workflow_dispatch", "gate.yml", 1));
    rig.forge_holds(run(5, "pull_request", "gate.yml", 1));
    rig.forge_holds(run(41, "workflow_dispatch", "deploy.yml", 1));
    let mut sub = rig.subscriber();
    let (_rt, addr) = rig.serve();

    for (id, event) in [(1, "pull_request"), (2, "push"), (3, "schedule")] {
        let body = finished("acme/widgets", id, event);
        deliver(addr, &format!("d{id}"), "workflow_run", &body);
    }
    let body = finished("acme/unlisted", 4, "workflow_dispatch");
    deliver(addr, "d4", "workflow_run", &body);
    // The delivery's own word is not enough: the forge's answer decides.
    dispatched(addr, "d5", 5);
    let suite = json!({
        "action": "completed",
        "check_suite": {"pull_requests": [{"number": 7}]},
        "repository": {"full_name": "acme/widgets"},
    });
    deliver(addr, "c1", "check_suite", suite.to_string().as_bytes());
    dispatched(addr, "d6", 41);

    assert_eq!(
        said_until(&mut sub, 41),
        [(TOPIC.to_string(), expected(41))]
    );
    let woken = rig.woken.lock().unwrap().clone();
    assert_eq!(woken.len(), 1, "{woken:?}");
    assert!(
        woken[0].contains("check") && woken[0].contains("7"),
        "{woken:?}"
    );
}

#[test_id(tus2z8n)]
#[test]
fn a_redelivered_or_older_finish_publishes_no_second_value() {
    let rig = Rig::new();
    rig.forge_holds(run(41, "workflow_dispatch", "deploy.yml", 2));
    rig.forge_holds(run(40, "workflow_dispatch", "deploy.yml", 1));
    rig.forge_holds(run(42, "workflow_dispatch", "gate.yml", 3));
    let mut sub = rig.subscriber();
    let (_rt, addr) = rig.serve();

    dispatched(addr, "d1", 41);
    dispatched(addr, "d1", 41);
    dispatched(addr, "d1-again", 41);
    dispatched(addr, "d0", 40);
    dispatched(addr, "d2", 42);

    let runs: Vec<Value> = said_until(&mut sub, 42)
        .into_iter()
        .map(|(_, v)| v["run"].clone())
        .collect();
    assert_eq!(runs, [json!(41), json!(42)]);
}

#[test_id(tll42kb)]
#[test]
fn a_finish_the_forge_does_not_answer_for_is_counted_and_published_on_a_later_delivery() {
    let rig = Rig::new();
    rig.forge_holds(run(41, "workflow_dispatch", "deploy.yml", 1));
    rig.forge.failing.store(1, Ordering::SeqCst);
    let mut sub = rig.subscriber();
    let (_rt, addr) = rig.serve();

    dispatched(addr, "d1", 41);
    let push = json!({"repository": {"full_name": "acme/widgets"}});
    deliver(addr, "p1", "push", push.to_string().as_bytes());

    assert_eq!(
        said_until(&mut sub, 41),
        [(TOPIC.to_string(), expected(41))]
    );
    assert_eq!(rig.counts.of(Reason::RunUnread), 1);
}

#[test_id(tkfhmau)]
#[test]
fn a_run_still_owed_from_the_last_process_is_published_at_start() {
    let rig = Rig::new();
    rig.forge_holds(run(41, "workflow_dispatch", "deploy.yml", 1));
    let kept = rig.run_dir.path().join("forge-hook");
    std::fs::create_dir_all(&kept).unwrap();
    let owed = json!({"repository": "acme/widgets", "run": 41, "delivery": "d1"});
    let ledger = json!({"owed": [owed], "latest": {}});
    std::fs::write(kept.join("runs.json"), ledger.to_string()).unwrap();
    let mut sub = rig.subscriber();
    let (_rt, _) = rig.serve();

    assert_eq!(
        said_until(&mut sub, 41),
        [(TOPIC.to_string(), expected(41))]
    );
}

#[test_id(tf4qi3k)]
#[test]
fn a_funnel_return_tries_an_owed_run_again() {
    let rig = Rig::new();
    rig.forge_holds(run(41, "workflow_dispatch", "deploy.yml", 1));
    rig.forge.failing.store(1, Ordering::SeqCst);
    let (tx, asked) = mpsc::channel();
    *rig.forge.asked.lock().unwrap() = Some(tx);
    let mut sub = rig.subscriber();
    let (_rt, addr) = rig.serve();

    dispatched(addr, "d1", 41);
    assert_eq!(asked.recv_timeout(FAILSAFE), Ok(41));
    rig.funnel.funnel_returned();

    assert_eq!(
        said_until(&mut sub, 41),
        [(TOPIC.to_string(), expected(41))]
    );
}

#[test_id(tyc8np5)]
#[test]
fn a_broker_that_lost_its_values_is_told_them_again_by_the_next_process() {
    let mut rig = Rig::new();
    rig.forge_holds(run(41, "workflow_dispatch", "deploy.yml", 1));
    rig.forge_holds(run(42, "workflow_dispatch", "gate.yml", 2));
    let mut sub = rig.subscriber();
    let (rt, addr) = rig.serve();
    dispatched(addr, "d1", 41);
    dispatched(addr, "d2", 42);
    // Runs are taken one at a time, so 41 is kept once 42 is said.
    said_until(&mut sub, 42);
    drop(rt);

    rig.broker = Broker::up();
    let mut sub = rig.subscriber();
    let (_rt, _) = rig.serve();

    assert_eq!(
        said_until(&mut sub, 41),
        [(TOPIC.to_string(), expected(41))]
    );
}
