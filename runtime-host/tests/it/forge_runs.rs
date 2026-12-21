//! A finished run, from a signed delivery (live or replayed from the delivery log) to the retained
//! `run/<repo>/<workflow>` value on a real broker and the tier times pushed to a metrics store.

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
use runtime_host::sources::forge_timings;
use serde_json::{json, Value};
use spira_pub::{Options, Publisher};
use testkit::broker::{retained, Broker, Subscriber};
use testkit::TempDir;

const FAILSAFE: Duration = Duration::from_secs(30);
const SECRET: &[u8] = b"hook secret";
const TOPIC: &str = "run/widgets/deploy.yml";
const NOW: u64 = 1_000_000;

/// The forge's runs by id, their jobs by run id, annotations and logs by job id, and its tags; the
/// first `failing` run reads do not answer, nor does a read listed in `unreadable` (`jobs`, `log`,
/// and `annotations`, which fails once).
#[derive(Default)]
struct Forge {
    runs: Mutex<BTreeMap<u64, Value>>,
    jobs: Mutex<BTreeMap<u64, Value>>,
    annotations: Mutex<BTreeMap<u64, Value>>,
    logs: Mutex<BTreeMap<u64, String>>,
    tags: Mutex<BTreeSet<String>>,
    /// The `ci-timings` zip of a run, by run id, which is its artifact id too.
    zips: Mutex<BTreeMap<u64, Vec<u8>>>,
    /// Workflow texts by path.
    files: Mutex<BTreeMap<String, String>>,
    unreadable: Mutex<BTreeSet<&'static str>>,
    failing: AtomicUsize,
    /// Told the id of each read.
    asked: Mutex<Option<mpsc::Sender<u64>>>,
}

impl RunReader for Forge {
    fn jobs(&self, _: &str, run: u64) -> Result<Value, String> {
        if self.unreadable.lock().unwrap().contains("jobs") {
            return Err("status code 502".into());
        }
        let jobs = self.jobs.lock().unwrap().get(&run).cloned();
        Ok(json!({"jobs": jobs.unwrap_or(json!([]))}))
    }

    fn annotations(&self, _: &str, job: u64) -> Result<Value, String> {
        if self.unreadable.lock().unwrap().remove("annotations") {
            return Err("status code 502".into());
        }
        let held = self.annotations.lock().unwrap().get(&job).cloned();
        Ok(held.unwrap_or(json!([])))
    }

    fn log(&self, _: &str, job: u64) -> Result<String, String> {
        if self.unreadable.lock().unwrap().contains("log") {
            return Err("status code 502".into());
        }
        let log = self.logs.lock().unwrap().get(&job).cloned();
        log.ok_or_else(|| "status code 404".into())
    }

    fn is_tag(&self, _: &str, name: &str) -> Result<bool, String> {
        Ok(self.tags.lock().unwrap().contains(name))
    }

    fn artifacts(&self, _: &str, run: u64, name: &str) -> Result<Value, String> {
        let held = self.zips.lock().unwrap().contains_key(&run);
        let at = "1970-01-01T00:00:10Z";
        let listed =
            held.then(|| json!({"id": run, "name": name, "expired": false, "created_at": at}));
        Ok(json!({"artifacts": listed.into_iter().collect::<Vec<_>>()}))
    }

    fn download(&self, _: &str, artifact: u64) -> Result<Vec<u8>, String> {
        let zip = self.zips.lock().unwrap().get(&artifact).cloned();
        zip.ok_or_else(|| "status code 404".into())
    }

    fn file(&self, _: &str, path: &str, _: &str) -> Result<Option<String>, String> {
        Ok(self.files.lock().unwrap().get(path).cloned())
    }

    fn run(&self, slug: &str, run: u64) -> Result<Value, String> {
        assert!(slug.starts_with("acme/"), "{slug}");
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
    metrics: Option<Metrics>,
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
            metrics: None,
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
            repos: BTreeSet::from([
                "acme/widgets".into(),
                "acme/gadgets".into(),
                "acme/unlisted".into(),
            ]),
            kinds: BTreeSet::from([ForgeKind::Check, ForgeKind::Push]),
            catchup: self.funnel.clone(),
            counts: self.counts.clone(),
            names: BTreeMap::from([
                ("acme/widgets".into(), "widgets".into()),
                ("acme/gadgets".into(), "gadgets".into()),
            ]),
            dial: Some(self.dial()),
            metrics_endpoint: self.metrics.as_ref().map(|m| m.endpoint.clone()),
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

    fn releases(&self) -> Subscriber {
        Subscriber::to(self.broker.socket(), &["release-run/+/+"])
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

// ---- release runs ----

/// A run of `file` that finished `conclusion`, started by `event` on `branch`.
fn finished_run(id: u64, event: &str, file: &str, branch: &str, conclusion: &str) -> Value {
    let mut v = run(id, event, file, id % 50);
    v["head_branch"] = json!(branch);
    v["conclusion"] = json!(conclusion);
    v
}

fn step(name: &str, conclusion: &str) -> Value {
    json!({"name": name, "conclusion": conclusion})
}

fn job(id: u64, name: &str, conclusion: &str, steps: Vec<Value>) -> Value {
    json!({"id": id, "name": name, "conclusion": conclusion, "steps": steps})
}

fn notice(says: Value) -> Value {
    json!({"annotation_level": "notice", "title": "spira-release", "message": says.to_string()})
}

fn failure(message: &str) -> Value {
    json!({"annotation_level": "failure", "title": "", "message": message})
}

const EXIT: &str = "Process completed with exit code 1.";

impl Rig {
    fn jobs_of(&self, run: u64, jobs: Vec<Value>) {
        self.forge.jobs.lock().unwrap().insert(run, json!(jobs));
    }

    fn annotated(&self, job: u64, annotations: Vec<Value>) {
        let mut held = self.forge.annotations.lock().unwrap();
        held.insert(job, json!(annotations));
    }

    fn deliver_run(&self, addr: SocketAddr, repository: &str, id: u64, event: &str) {
        let body = finished(repository, id, event);
        deliver(addr, &format!("g{id}"), "workflow_run", &body);
    }
}

fn only(said: Vec<(String, Value)>, topic: &str) -> Value {
    assert_eq!(said.len(), 1, "{said:?}");
    assert_eq!(said[0].0, topic);
    said[0].1.clone()
}

#[test_id(tdhcyt2)]
#[test]
fn a_failed_run_on_a_pushed_release_tag_says_its_job_step_and_the_error_from_the_steps_log() {
    let rig = Rig::new();
    rig.forge_holds(finished_run(
        50,
        "push",
        "acceptance.yml",
        "widgets-0.1.31",
        "failure",
    ));
    rig.forge
        .tags
        .lock()
        .unwrap()
        .insert("widgets-0.1.31".into());
    rig.jobs_of(
        50,
        vec![
            job(501, "guard", "success", vec![]),
            job(
                502,
                "accept",
                "failure",
                vec![
                    step("Set up job", "success"),
                    step("Fetch the asset", "failure"),
                ],
            ),
        ],
    );
    rig.annotated(502, vec![failure(EXIT)]);
    rig.forge.logs.lock().unwrap().insert(
        502,
        "2026-12-15T15:16:00.1Z ##[group]Run fetch\n\
         2026-12-15T15:16:01.1Z acceptance: no asset on widgets-0.1.31\n\
         2026-12-15T15:16:01.2Z ##[error]Process completed with exit code 1.\n"
            .into(),
    );
    let mut sub = rig.releases();
    let (_rt, addr) = rig.serve();

    rig.deliver_run(addr, "acme/widgets", 50, "push");

    let event = only(
        said_until(&mut sub, 50),
        "release-run/widgets/acceptance.yml",
    );
    for (k, v) in [
        ("repository", "widgets"),
        ("workflow", "acceptance.yml"),
        ("conclusion", "failure"),
        ("version", "widgets-0.1.31"),
        ("outcome", "failed"),
        ("job", "accept"),
        ("step", "Fetch the asset"),
        ("error", "acceptance: no asset on widgets-0.1.31"),
    ] {
        assert_eq!(event[k], v, "{k}: {event}");
    }
    assert_eq!(event["run"], 50);
    assert_eq!(
        event["url"],
        "https://forge.test/acme/widgets/actions/runs/50"
    );
    assert_eq!(event["unread"], json!([]));
}

#[test_id(tqrrosu)]
#[test]
fn a_cut_whose_publish_job_failed_says_the_job_step_error_and_version_the_workflow_stated() {
    let rig = Rig::new();
    rig.forge_holds(finished_run(
        60,
        "workflow_dispatch",
        "gate.yml",
        "main",
        "failure",
    ));
    rig.jobs_of(
        60,
        vec![
            job(601, "select", "success", vec![]),
            job(602, "cut", "success", vec![]),
            job(
                603,
                "publish / release",
                "failure",
                vec![
                    step("Build", "success"),
                    step("Name the fixture", "failure"),
                ],
            ),
        ],
    );
    rig.annotated(601, vec![notice(json!({"kind": "cut"}))]);
    rig.annotated(
        602,
        vec![notice(
            json!({"version": "widgets-0.1.31", "done": "drafted"}),
        )],
    );
    rig.annotated(
        603,
        vec![
            failure("release: cannot read the fixture\n{\"history\": []}"),
            failure(EXIT),
        ],
    );
    let mut sub = rig.releases();
    let (_rt, addr) = rig.serve();

    rig.deliver_run(addr, "acme/widgets", 60, "workflow_dispatch");

    let event = only(said_until(&mut sub, 60), "release-run/widgets/gate.yml");
    assert_eq!(event["version"], "widgets-0.1.31");
    assert_eq!(event["kind"], "cut");
    assert_eq!(event["job"], "publish / release");
    assert_eq!(event["step"], "Name the fixture");
    assert_eq!(event["error"], "release: cannot read the fixture");
    let summary = event["summary"].as_str().unwrap();
    assert!(!summary.contains("history"), "{summary}");
    assert_eq!(
        rig.held()
            .iter()
            .map(|(t, _)| t.as_str())
            .collect::<Vec<_>>(),
        ["run/widgets/gate.yml"],
        "the dispatched run keeps its own value"
    );
}

#[test_id(t7r2slw)]
#[test]
fn a_cut_that_failed_before_making_a_tag_says_it_has_no_version() {
    let rig = Rig::new();
    rig.forge_holds(finished_run(
        61,
        "workflow_dispatch",
        "gate.yml",
        "main",
        "failure",
    ));
    rig.jobs_of(
        61,
        vec![
            job(611, "select", "success", vec![]),
            job(
                612,
                "cut",
                "failure",
                vec![step("Assert gate check", "failure")],
            ),
            job(613, "publish / release", "skipped", vec![]),
        ],
    );
    rig.annotated(611, vec![notice(json!({"kind": "cut"}))]);
    rig.annotated(
        612,
        vec![failure("cut: no green gate check"), failure(EXIT)],
    );
    let mut sub = rig.releases();
    let (_rt, addr) = rig.serve();

    rig.deliver_run(addr, "acme/widgets", 61, "workflow_dispatch");

    let event = only(said_until(&mut sub, 61), "release-run/widgets/gate.yml");
    assert_eq!(event["version"], Value::Null);
    assert_eq!(event["job"], "cut");
    assert_eq!(event["error"], "cut: no green gate check");
    let summary = event["summary"].as_str().unwrap();
    assert!(summary.contains("no version"), "{summary}");
}

#[test_id(t2q96zu)]
#[test]
fn a_cancelled_or_timed_out_release_run_names_the_job_that_did_not_succeed() {
    let rig = Rig::new();
    let mut sub = rig.releases();
    let (_rt, addr) = rig.serve();
    for (id, conclusion) in [(70, "cancelled"), (71, "timed_out")] {
        rig.forge_holds(finished_run(
            id,
            "workflow_dispatch",
            "gate.yml",
            "main",
            conclusion,
        ));
        rig.jobs_of(
            id,
            vec![
                job(id * 10 + 1, "select", "success", vec![]),
                job(
                    id * 10 + 2,
                    "cut",
                    conclusion,
                    vec![step("Cut release tag", conclusion)],
                ),
            ],
        );
        rig.annotated(id * 10 + 1, vec![notice(json!({"kind": "cut"}))]);
        rig.forge
            .logs
            .lock()
            .unwrap()
            .insert(id * 10 + 2, "the last thing it said\n".into());
        rig.deliver_run(addr, "acme/widgets", id, "workflow_dispatch");
        let event = only(said_until(&mut sub, id), "release-run/widgets/gate.yml");
        assert_eq!(event["conclusion"], conclusion);
        assert_eq!(event["job"], "cut");
        assert_eq!(event["step"], "Cut release tag");
        assert_eq!(event["error"], "the last thing it said");
    }
}

#[test_id(teme0xb)]
#[test]
fn a_green_cut_and_a_green_acceptance_name_the_version_and_one_that_did_no_work_does_not_read_as_a_pass(
) {
    let rig = Rig::new();
    let mut sub = rig.releases();
    let (_rt, addr) = rig.serve();
    rig.forge
        .tags
        .lock()
        .unwrap()
        .insert("widgets-0.1.31".into());
    let cases = [
        (
            80,
            "workflow_dispatch",
            "gate.yml",
            "main",
            json!({"version": "widgets-0.1.31", "done": "drafted"}),
        ),
        (
            81,
            "push",
            "acceptance.yml",
            "widgets-0.1.31",
            json!({"done": "passed and published"}),
        ),
        (
            82,
            "workflow_dispatch",
            "gate.yml",
            "main",
            json!({"kind": "cut", "idle": "nothing landed since the last tag"}),
        ),
        (
            83,
            "push",
            "acceptance.yml",
            "widgets-0.1.31",
            json!({"idle": "the release is already published"}),
        ),
    ];
    let mut said = Vec::new();
    for (id, event, file, branch, marker) in cases {
        rig.forge_holds(finished_run(id, event, file, branch, "success"));
        rig.jobs_of(id, vec![job(id * 10, "only", "success", vec![])]);
        rig.annotated(id * 10, vec![notice(marker)]);
        rig.deliver_run(addr, "acme/widgets", id, event);
        said.push(only(
            said_until(&mut sub, id),
            &format!("release-run/widgets/{file}"),
        ));
    }
    assert_eq!(said[0]["outcome"], "passed");
    assert_eq!(said[0]["version"], "widgets-0.1.31");
    assert_eq!(said[0]["done"], "drafted");
    assert_eq!(said[1]["outcome"], "passed");
    assert_eq!(said[1]["version"], "widgets-0.1.31");
    assert_eq!(said[1]["done"], "passed and published");
    assert_eq!(said[2]["outcome"], "did-nothing");
    assert_eq!(said[2]["version"], Value::Null);
    assert_eq!(said[3]["outcome"], "did-nothing");
    assert_eq!(said[3]["idle"], "the release is already published");
    for e in &said[2..] {
        assert!(e["summary"].as_str().unwrap().contains("not a pass"), "{e}");
    }
}

#[test_id(tmbjhdt)]
#[test]
fn a_failed_run_whose_jobs_or_log_the_forge_does_not_answer_for_still_says_what_it_could_not_read()
{
    let rig = Rig::new();
    rig.forge
        .tags
        .lock()
        .unwrap()
        .insert("widgets-0.1.32".into());
    rig.forge_holds(finished_run(
        90,
        "push",
        "acceptance.yml",
        "widgets-0.1.32",
        "failure",
    ));
    rig.forge_holds(finished_run(
        91,
        "push",
        "acceptance.yml",
        "widgets-0.1.32",
        "failure",
    ));
    rig.jobs_of(
        91,
        vec![job(911, "accept", "failure", vec![step("Test", "failure")])],
    );
    let mut sub = rig.releases();
    let (_rt, addr) = rig.serve();

    rig.forge.unreadable.lock().unwrap().insert("jobs");
    rig.deliver_run(addr, "acme/widgets", 90, "push");
    let event = only(
        said_until(&mut sub, 90),
        "release-run/widgets/acceptance.yml",
    );
    assert_eq!(event["version"], "widgets-0.1.32");
    assert_eq!(event["job"], Value::Null);
    let unread = event["unread"].to_string();
    assert!(
        unread.contains("the jobs") && unread.contains("502"),
        "{unread}"
    );

    rig.forge.unreadable.lock().unwrap().clear();
    rig.forge.unreadable.lock().unwrap().insert("log");
    rig.deliver_run(addr, "acme/widgets", 91, "push");
    let event = only(
        said_until(&mut sub, 91),
        "release-run/widgets/acceptance.yml",
    );
    assert_eq!(event["job"], "accept");
    assert_eq!(event["error"], Value::Null);
    let unread = event["unread"].to_string();
    assert!(
        unread.contains("the log of the job") && unread.contains("502"),
        "{unread}"
    );
}

#[test_id(tafmskc)]
#[test]
fn a_release_run_of_a_second_registered_repository_with_other_names_is_published_for_it() {
    let rig = Rig::new();
    rig.forge.tags.lock().unwrap().insert("v2.0.0".into());
    rig.forge_holds(finished_run(95, "push", "ship.yml", "v2.0.0", "failure"));
    rig.jobs_of(
        95,
        vec![job(
            951,
            "build-and-upload",
            "failure",
            vec![step("Upload", "failure")],
        )],
    );
    rig.annotated(951, vec![failure("upload refused"), failure(EXIT)]);
    let mut sub = rig.releases();
    let (_rt, addr) = rig.serve();

    rig.deliver_run(addr, "Acme/Gadgets", 95, "push");

    let event = only(said_until(&mut sub, 95), "release-run/gadgets/ship.yml");
    assert_eq!(event["repository"], "gadgets");
    assert_eq!(event["version"], "v2.0.0");
    assert_eq!(event["job"], "build-and-upload");
    assert_eq!(event["error"], "upload refused");
}

#[test_id(teigis9)]
#[test]
fn a_redelivered_or_replayed_release_run_adds_no_second_event_and_a_later_rerun_adds_one() {
    let rig = Rig::new();
    rig.forge
        .tags
        .lock()
        .unwrap()
        .insert("widgets-0.1.31".into());
    rig.forge_holds(finished_run(
        100,
        "push",
        "acceptance.yml",
        "widgets-0.1.31",
        "failure",
    ));
    rig.forge_holds(finished_run(
        101,
        "push",
        "acceptance.yml",
        "widgets-0.1.31",
        "success",
    ));
    let mut sub = rig.releases();
    let (_rt, addr) = rig.serve();

    for guid in ["r1", "r1", "r1-again"] {
        deliver(
            addr,
            guid,
            "workflow_run",
            &finished("acme/widgets", 100, "push"),
        );
    }
    deliver(
        addr,
        "r2",
        "workflow_run",
        &finished("acme/widgets", 101, "push"),
    );

    let runs: Vec<Value> = said_until(&mut sub, 101)
        .into_iter()
        .map(|(_, v)| v["run"].clone())
        .collect();
    assert_eq!(runs, [json!(100), json!(101)]);
}

#[test_id(t6ipylx)]
#[test]
fn a_release_run_replayed_from_the_delivery_log_publishes_its_event() {
    let rig = Rig::new();
    rig.forge
        .tags
        .lock()
        .unwrap()
        .insert("widgets-0.1.31".into());
    rig.forge_holds(finished_run(
        110,
        "push",
        "acceptance.yml",
        "widgets-0.1.31",
        "failure",
    ));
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
            finished("acme/widgets", 110, "push"),
        ),
        (entry(1, "old", NOW - 100), Vec::new()),
    ];
    let mut sub = rig.releases();
    let (_rt, _) = rig.serve();

    let event = only(
        said_until(&mut sub, 110),
        "release-run/widgets/acceptance.yml",
    );
    assert_eq!(event["version"], "widgets-0.1.31");
}

#[test_id(tmm73oi)]
#[test]
fn a_suites_dispatch_and_a_branch_push_publish_no_release_event() {
    let rig = Rig::new();
    rig.forge_holds(finished_run(
        120,
        "workflow_dispatch",
        "gate.yml",
        "main",
        "failure",
    ));
    rig.jobs_of(
        120,
        vec![job(
            1201,
            "suites",
            "failure",
            vec![step("Suites", "failure")],
        )],
    );
    rig.annotated(1201, vec![failure("a suite failed")]);
    rig.forge_holds(finished_run(121, "push", "gate.yml", "main", "failure"));
    rig.forge_holds(finished_run(
        122,
        "push",
        "acceptance.yml",
        "widgets-0.1.31",
        "failure",
    ));
    rig.forge
        .tags
        .lock()
        .unwrap()
        .insert("widgets-0.1.31".into());
    let mut sub = rig.releases();
    let (_rt, addr) = rig.serve();

    rig.deliver_run(addr, "acme/widgets", 120, "workflow_dispatch");
    rig.deliver_run(addr, "acme/widgets", 121, "push");
    rig.deliver_run(addr, "acme/widgets", 122, "push");

    let runs: Vec<Value> = said_until(&mut sub, 122)
        .into_iter()
        .map(|(_, v)| v["run"].clone())
        .collect();
    assert_eq!(runs, [json!(122)], "only the tag's run is a release run");
    assert_eq!(
        rig.held()
            .iter()
            .map(|(t, _)| t.as_str())
            .collect::<Vec<_>>(),
        ["run/widgets/gate.yml"],
        "the suites dispatch keeps its own value"
    );
}

#[test_id(tz0v5aj)]
#[test]
fn a_release_run_the_forge_cannot_be_read_for_stays_owed_and_is_published_once_on_a_later_delivery()
{
    let rig = Rig::new();
    rig.forge_holds(finished_run(
        130,
        "workflow_dispatch",
        "gate.yml",
        "main",
        "failure",
    ));
    rig.jobs_of(
        130,
        vec![job(1301, "cut", "failure", vec![step("Cut", "failure")])],
    );
    rig.annotated(
        1301,
        vec![notice(json!({"kind": "cut"})), failure("cut refused")],
    );
    rig.forge.unreadable.lock().unwrap().insert("annotations");
    let mut sub = rig.releases();
    let (_rt, addr) = rig.serve();

    rig.deliver_run(addr, "acme/widgets", 130, "workflow_dispatch");
    let push = json!({"repository": {"full_name": "acme/widgets"}});
    deliver(addr, "p1", "push", push.to_string().as_bytes());
    deliver(addr, "p2", "push", push.to_string().as_bytes());

    let event = only(said_until(&mut sub, 130), "release-run/widgets/gate.yml");
    assert_eq!(event["error"], "cut refused");
    assert_eq!(rig.counts.of(Reason::RunUnread), 1);
}

// ---- tier times ----

/// A metrics store that answers every push and hands on its body.
struct Metrics {
    endpoint: String,
    refusing: Arc<AtomicUsize>,
    pushes: mpsc::Receiver<Vec<u8>>,
}

impl Metrics {
    fn up() -> Metrics {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = listener.local_addr().unwrap().to_string();
        let (tx, pushes) = mpsc::channel();
        let refusing = Arc::new(AtomicUsize::new(0));
        let refuse = refusing.clone();
        std::thread::spawn(move || {
            for mut c in listener.incoming().flatten() {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let n = c.read(&mut chunk).unwrap();
                    buf.extend_from_slice(&chunk[..n]);
                    let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
                        continue;
                    };
                    let head = String::from_utf8_lossy(&buf[..i]).to_lowercase();
                    let length = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .map_or(0, |v| v.trim().parse::<usize>().unwrap());
                    if buf.len() >= i + 4 + length {
                        break;
                    }
                }
                let refused = refuse
                    .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
                    .is_ok();
                let status = if refused { "500 No" } else { "200 OK" };
                if !refused {
                    let i = buf.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
                    let _ = tx.send(buf.split_off(i + 4));
                }
                let answer =
                    format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                c.write_all(answer.as_bytes()).unwrap();
            }
        });
        Metrics {
            endpoint,
            refusing,
            pushes,
        }
    }

    fn next(&self) -> String {
        let body = self.pushes.recv_timeout(FAILSAFE).unwrap();
        String::from_utf8_lossy(&body).into_owned()
    }
}

/// A zip holding `text` as the deflated member `name`, its sizes only in the central directory, as
/// a streamed upload leaves them.
fn zipped(name: &str, text: &str) -> Vec<u8> {
    let packed = miniz_oxide::deflate::compress_to_vec(text.as_bytes(), 6);
    let size = (packed.len() as u32).to_le_bytes();
    let (whole, len) = ((text.len() as u32).to_le_bytes(), name.len() as u16);
    let mut zip = b"PK\x03\x04".to_vec();
    zip.extend([20, 0, 8, 0, 8, 0]);
    zip.extend([0; 16]);
    zip.extend(len.to_le_bytes());
    zip.extend([0; 2]);
    zip.extend(name.as_bytes());
    zip.extend(&packed);
    let central = zip.len() as u32;
    zip.extend(b"PK\x01\x02");
    zip.extend([20, 0, 20, 0, 8, 0, 8, 0]);
    zip.extend([0; 8]);
    zip.extend([size, whole].concat());
    zip.extend(len.to_le_bytes());
    zip.extend([0; 16]);
    zip.extend(name.as_bytes());
    zip.extend(b"PK\x05\x06");
    zip.extend([0, 0, 0, 0, 1, 0, 1, 0, 0, 0, 0, 0]);
    zip.extend(central.to_le_bytes());
    zip.extend([0; 2]);
    zip
}

const UPLOADS: &str =
    "steps:\n  - uses: actions/upload-artifact@v4\n    with:\n      name: ci-timings\n";

impl Rig {
    fn timed() -> Rig {
        let mut rig = Rig::new();
        rig.metrics = Some(Metrics::up());
        let mut files = rig.forge.files.lock().unwrap();
        files.insert(".github/workflows/ci.yml".into(), UPLOADS.into());
        files.insert(".github/workflows/deploy.yml".into(), "steps: []\n".into());
        drop(files);
        rig
    }

    fn pushed(&self) -> String {
        self.metrics.as_ref().unwrap().next()
    }
}

#[test_id(t6q2m9x)]
#[test]
fn a_red_pull_request_run_pushes_each_tier_with_its_own_outcome_and_publishes_no_topic() {
    let rig = Rig::timed();
    rig.forge_holds(run(61, "pull_request", "ci.yml", 1));
    let lines = "{\"tier\":\"lint\",\"outcome\":\"pass\",\"seconds\":12}\n\
                 {\"tier\":\"unit\",\"outcome\":\"fail\",\"seconds\":340}\n";
    let zip = zipped("tiers.jsonl", lines);
    rig.forge.zips.lock().unwrap().insert(61, zip);
    let (_rt, addr) = rig.serve();

    rig.deliver_run(addr, "acme/widgets", 61, "pull_request");

    let body = rig.pushed();
    for word in [
        "spira_ci_tier_seconds",
        "widgets",
        "ci.yml",
        "lint",
        "pass",
        "unit",
        "fail",
    ] {
        assert!(body.contains(word), "{word}: {body}");
    }
    assert!(!body.contains("spira_ci_timings_missing"), "{body}");
    assert!(rig.held().is_empty());
}

#[test_id(t3h8v4k)]
#[test]
fn a_run_with_no_artifact_is_missing_only_where_its_workflow_uploads_one() {
    let rig = Rig::timed();
    rig.forge_holds(run(62, "workflow_dispatch", "deploy.yml", 1));
    rig.forge_holds(run(63, "pull_request", "ci.yml", 2));
    let (_rt, addr) = rig.serve();

    rig.deliver_run(addr, "acme/widgets", 62, "workflow_dispatch");
    rig.deliver_run(addr, "acme/widgets", 63, "pull_request");

    let body = rig.pushed();
    assert!(
        body.contains("spira_ci_timings_missing") && body.contains("ci.yml"),
        "{body}"
    );
    assert!(!body.contains("deploy.yml"), "{body}");
}

/// Each sample as (name, value, labels after `repo` and `workflow`, seconds since the epoch).
fn sampled(rig: &Rig, run: &Value) -> Vec<(String, f64, Vec<String>, u64)> {
    forge_timings::samples(rig.forge.as_ref(), "acme/widgets", "widgets", run)
        .unwrap()
        .into_iter()
        .map(|s| {
            assert_eq!(s.labels[0], ("repo".into(), "widgets".into()));
            assert_eq!(s.labels[1], ("workflow".into(), "ci.yml".into()));
            let more = s.labels[2..].iter().map(|(_, v)| v.clone()).collect();
            let at = s.at.duration_since(std::time::UNIX_EPOCH).unwrap();
            (s.name, s.value, more, at.as_secs())
        })
        .collect()
}

fn missing() -> Vec<(String, f64, Vec<String>, u64)> {
    vec![("spira_ci_timings_missing".into(), 1.0, vec![], 60)]
}

#[test_id(t9w4c7n)]
#[test]
fn each_tier_line_is_a_sample_of_its_seconds_and_outcome_at_the_runs_finish() {
    let rig = Rig::timed();
    let lines = "{\"tier\":\"lint\",\"outcome\":\"pass\",\"seconds\":12}\n\
                 {\"tier\":\"unit\",\"outcome\":\"fail\",\"seconds\":340}\n";
    let zip = zipped("tiers.jsonl", lines);
    rig.forge.zips.lock().unwrap().insert(64, zip);
    let tier = |seconds, tier: &str, outcome: &str| {
        let labels = vec![tier.to_string(), outcome.to_string()];
        ("spira_ci_tier_seconds".to_string(), seconds, labels, 60)
    };
    assert_eq!(
        sampled(&rig, &run(64, "pull_request", "ci.yml", 1)),
        [tier(12.0, "lint", "pass"), tier(340.0, "unit", "fail")]
    );
}

#[test_id(t2p6r3d)]
#[test]
fn an_artifact_with_no_readable_tier_or_from_an_earlier_attempt_counts_as_missing() {
    let rig = Rig::timed();
    let line = "{\"tier\":\"lint\",\"outcome\":\"pass\",\"seconds\":1}\n";
    let mut zips = rig.forge.zips.lock().unwrap();
    zips.insert(65, b"not a zip".to_vec());
    zips.insert(66, zipped("progress.jsonl", line));
    zips.insert(67, zipped("tiers.jsonl", "cut off{\n"));
    zips.insert(68, zipped("tiers.jsonl", line));
    drop(zips);
    for id in [65, 66, 67] {
        assert_eq!(
            sampled(&rig, &run(id, "pull_request", "ci.yml", 1)),
            missing(),
            "{id}"
        );
    }
    let mut again = run(68, "pull_request", "ci.yml", 1);
    again["run_started_at"] = json!("1970-01-01T00:00:30Z");
    assert_eq!(sampled(&rig, &again), missing());
}

#[test_id(t5k1f8b)]
#[test]
fn a_run_whose_push_the_store_refuses_stays_owed_and_is_pushed_later() {
    let rig = Rig::timed();
    rig.forge_holds(run(69, "pull_request", "ci.yml", 1));
    let metrics = rig.metrics.as_ref().unwrap();
    metrics.refusing.store(1, Ordering::SeqCst);
    let (tx, asked) = mpsc::channel();
    *rig.forge.asked.lock().unwrap() = Some(tx);
    let (_rt, addr) = rig.serve();

    rig.deliver_run(addr, "acme/widgets", 69, "pull_request");
    assert_eq!(asked.recv_timeout(FAILSAFE), Ok(69));
    rig.funnel.funnel_returned();

    assert!(rig.pushed().contains("spira_ci_timings_missing"));
}
