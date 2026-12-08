//! The `forge.changed` source through its real listener on a loopback port, into a served
//! scheduler whose row declares the pull-request kind.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use runtime::host::Submit;
use runtime::{
    Command, Ctx, Delivery, Engine, Event, EventKind, EventKindTag, ForgeKind, Handler, MemJournal,
    Projection, Registration, Wake,
};
use spira_runtime::sources::forge_catchup::{CatchUp, DeliveryLog, Entry, Handles, Page, Problem};
use spira_runtime::sources::forge_hook::{Counts, ForgeHook, Reason};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::time::timeout;

const SECRET: &[u8] = b"hook-secret";
const REPO: &str = "acme/widgets";
const WAIT: Duration = Duration::from_secs(30);
const CLOCK_START_MS: u64 = 1_000_000_000_000;

/// A delivery log the test writes: what it lists, what each delivery carries, how often it was read, and whether it answers.
#[derive(Default)]
struct ScriptedLog {
    entries: std::sync::Mutex<Vec<(Entry, Vec<u8>)>>,
    reads: AtomicUsize,
    broken: std::sync::atomic::AtomicBool,
    /// While held, a read of the log blocks until the sender is dropped.
    hold: std::sync::Mutex<Option<std::sync::mpsc::Receiver<()>>>,
}

impl ScriptedLog {
    fn log(&self, guid: &str, at: u64) {
        self.log_event(guid, at, "pull_request");
    }

    fn log_event(&self, guid: &str, at: u64, event: &str) {
        let mut all = self.entries.lock().unwrap();
        let id = all.len() as u64 + 1;
        all.push((
            Entry {
                id,
                guid: guid.into(),
                at,
                event: event.into(),
            },
            pr_body(REPO),
        ));
    }
}

impl DeliveryLog for ScriptedLog {
    fn page(&self, _: Option<&str>) -> Result<Page, String> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        if let Some(held) = self.hold.lock().unwrap().take() {
            let _ = held.recv();
        }
        if self.broken.load(Ordering::SeqCst) {
            return Err("the delivery log answered status code 502".into());
        }
        Ok((
            self.entries
                .lock()
                .unwrap()
                .iter()
                .rev()
                .map(|(e, _)| e.clone())
                .collect(),
            None,
        ))
    }

    fn payload(&self, id: u64) -> Result<Vec<u8>, String> {
        self.entries
            .lock()
            .unwrap()
            .iter()
            .find(|(e, _)| e.id == id)
            .map(|(_, b)| b.clone())
            .ok_or_else(|| "no such delivery".into())
    }
}

struct Row(mpsc::UnboundedSender<()>);

impl Handler for Row {
    fn interests(&self) -> &[EventKindTag] {
        &["pr-row"]
    }

    fn handle(&self, _: &Ctx, _: &Projection, _: &Event) -> Vec<Command> {
        let _ = self.0.send(());
        vec![]
    }
}

fn route(name: &str) -> String {
    format!("/{name}")
}

fn sign(body: &[u8]) -> String {
    let tag = ring::hmac::sign(&ring::hmac::Key::new(ring::hmac::HMAC_SHA256, SECRET), body);
    format!(
        "sha256={}",
        tag.as_ref()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    )
}

fn pr_body(repo: &str) -> Vec<u8> {
    format!(r#"{{"action":"opened","number":9,"pull_request":{{"number":9}},"repository":{{"full_name":"{repo}"}}}}"#).into_bytes()
}

fn signed(delivery: &str, event: &str, body: &[u8]) -> Vec<u8> {
    request(
        "POST",
        &route("github"),
        &[
            ("X-GitHub-Delivery", delivery),
            ("X-GitHub-Event", event),
            ("X-Hub-Signature-256", &sign(body)),
        ],
        body,
    )
}

fn request(method: &str, path: &str, headers: &[(&str, &str)], body: &[u8]) -> Vec<u8> {
    let mut text = format!(
        "{method} {path} HTTP/1.1\r\nHost: x\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (k, v) in headers {
        text.push_str(&format!("{k}: {v}\r\n"));
    }
    text.push_str("\r\n");
    [text.into_bytes(), body.to_vec()].concat()
}

async fn status(addr: std::net::SocketAddr, bytes: &[u8]) -> String {
    let mut tcp = TcpStream::connect(addr).await.unwrap();
    tcp.write_all(bytes).await.unwrap();
    let mut answer = Vec::new();
    timeout(WAIT, tcp.read_to_end(&mut answer))
        .await
        .expect("answered")
        .ok();
    String::from_utf8_lossy(&answer)
        .split("\r\n")
        .next()
        .unwrap_or("")
        .to_string()
}

struct Rig {
    addr: std::net::SocketAddr,
    counts: Arc<Counts>,
    woke: mpsc::UnboundedReceiver<()>,
    forwarded: Arc<AtomicUsize>,
    refuse: Arc<std::sync::atomic::AtomicBool>,
    _dir: testkit::TempDir,
}

fn hook(dir: &std::path::Path, max_bytes: usize) -> ForgeHook {
    hook_over(
        dir,
        max_bytes,
        Arc::new(ScriptedLog::default()),
        Handles::default(),
        Arc::new(runtime::ports::VirtualClock::new(CLOCK_START_MS)),
    )
}

fn hook_over(
    dir: &std::path::Path,
    max_bytes: usize,
    log: Arc<ScriptedLog>,
    handles: Handles,
    clock: Arc<runtime::ports::VirtualClock>,
) -> ForgeHook {
    std::fs::write(
        dir.join("secret"),
        format!("{}\n", std::str::from_utf8(SECRET).unwrap()),
    )
    .unwrap();
    ForgeHook {
        port: None,
        secret_file: dir.join("secret"),
        run_dir: dir.join("run"),
        repos: [REPO.to_string()].into(),
        kinds: BTreeSet::from([ForgeKind::PullRequest]),
        max_bytes,
        io: Duration::from_millis(300),
        max_conns: 4,
        counts: Arc::default(),
        catchup: Arc::new(CatchUp::new(
            log,
            clock,
            dir.join("run"),
            handles,
            Duration::from_millis(300),
        )),
    }
}

/// Serves `hook` on a fresh loopback port, its submissions going to `into` through a forwarder that counts them.
async fn listen(
    hook: ForgeHook,
    into: mpsc::Sender<Submit>,
    forwarded: Arc<AtomicUsize>,
    refuse: Arc<std::sync::atomic::AtomicBool>,
) -> (std::net::SocketAddr, Arc<Counts>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let counts = hook.counts.clone();
    let (tx, mut rx) = mpsc::channel::<Submit>(8);
    tokio::spawn(async move {
        while let Some(s) = rx.recv().await {
            forwarded.fetch_add(1, Ordering::SeqCst);
            if refuse.load(Ordering::SeqCst) {
                if let Some(r) = s.reply {
                    let _ = r.send(Err("the journal refused it".into()));
                }
                continue;
            }
            if into.send(s).await.is_err() {
                return;
            }
        }
    });
    tokio::spawn(async move { hook.serve(listener, tx, std::future::pending()).await });
    (addr, counts)
}

async fn rig() -> Rig {
    let dir = testkit::TempDir::new("forge-hook");
    let (woke_tx, mut woke) = mpsc::unbounded_channel();
    let wake = Wake {
        forge: vec![ForgeKind::PullRequest],
        delivery: Delivery::AtOnce,
        ..Default::default()
    };
    let changes = Arc::new(runtime::changes::ScriptedChanges::default());
    changes.set(1);
    let mut engine = Engine::open(
        MemJournal::new(),
        Arc::new(runtime::ports::WallClock),
        vec![Registration::new("pr-row", Row(woke_tx)).with_wake(wake)],
        1,
    )
    .unwrap()
    .with_sweep(3_600_000, changes)
    .with_forge_repos([REPO.to_string()].into());
    engine.start("pr-row", EventKind::new("pr-row", ""));
    let (host_tx, host_rx) = mpsc::channel(8);
    tokio::spawn(runtime::host::serve_with(
        engine,
        Arc::new(runtime::ports::WallClock),
        Arc::new(NoEffects),
        runtime::pools::PoolCaps::default(),
        host_rx,
        Default::default(),
    ));
    timeout(WAIT, woke.recv())
        .await
        .expect("the boot tick ran")
        .unwrap();
    let (forwarded, refuse) = (
        Arc::new(AtomicUsize::new(0)),
        Arc::new(std::sync::atomic::AtomicBool::new(false)),
    );
    let (addr, counts) = listen(
        hook(dir.path(), 1 << 20),
        host_tx,
        forwarded.clone(),
        refuse.clone(),
    )
    .await;
    Rig {
        addr,
        counts,
        woke,
        forwarded,
        refuse,
        _dir: dir,
    }
}

struct NoEffects;

impl runtime::host::EffectRunner for NoEffects {
    fn run(&self, _: &str, _: &runtime::EffectSpec) -> Result<String, String> {
        Err("no effects".into())
    }
}

#[test_id(t5nruaq)]
#[tokio::test]
async fn a_signed_delivery_is_answered_once_journaled_wakes_the_declaring_row_once_and_a_repeat_wakes_nothing(
) {
    let mut r = rig().await;
    assert_eq!(
        status(r.addr, &signed("d-1", "pull_request", &pr_body(REPO))).await,
        "HTTP/1.1 200 OK"
    );
    timeout(WAIT, r.woke.recv())
        .await
        .expect("the row woke")
        .unwrap();
    assert_eq!(
        status(r.addr, &signed("d-1", "pull_request", &pr_body(REPO))).await,
        "HTTP/1.1 200 OK",
        "a repeat is answered success"
    );
    assert_eq!(
        (
            r.forwarded.load(Ordering::SeqCst),
            r.counts.of(Reason::Duplicate)
        ),
        (1, 1),
        "and submits nothing"
    );
    assert!(r.woke.try_recv().is_err(), "the row woke once");
}

#[test_id(tf7ngty)]
#[tokio::test]
async fn a_pull_request_delivery_makes_every_kept_forge_read_of_hel_stale() {
    let r = rig().await;
    let before = hel::sweep::forge_epoch();
    assert_eq!(
        status(r.addr, &signed("d-e", "pull_request", &pr_body(REPO))).await,
        "HTTP/1.1 200 OK"
    );
    assert!(hel::sweep::forge_epoch() > before);
}

#[test_id(tl7yvta)]
#[tokio::test]
async fn a_repeated_delivery_is_still_answered_and_not_submitted_after_the_scheduler_restarts() {
    let r = rig().await;
    assert_eq!(
        status(r.addr, &signed("d-r", "pull_request", &pr_body(REPO))).await,
        "HTTP/1.1 200 OK"
    );
    let run = r._dir.path().to_path_buf();
    let (forwarded, (tx, _rx)) = (Arc::new(AtomicUsize::new(0)), mpsc::channel(8));
    let (addr, counts) = listen(
        hook(&run, 1 << 20),
        tx,
        forwarded.clone(),
        Default::default(),
    )
    .await;
    assert_eq!(
        status(addr, &signed("d-r", "pull_request", &pr_body(REPO))).await,
        "HTTP/1.1 200 OK"
    );
    assert_eq!(
        (
            forwarded.load(Ordering::SeqCst),
            counts.of(Reason::Duplicate)
        ),
        (0, 1)
    );
}

#[test_id(t3wulrv)]
#[tokio::test]
async fn every_refusal_and_drop_is_answered_and_counted_by_its_reason() {
    let r = rig().await;
    let body = pr_body(REPO);
    let cases: Vec<(Vec<u8>, &str, Reason)> = vec![
        (
            request(
                "POST",
                &route("github"),
                &[
                    ("X-GitHub-Delivery", "u"),
                    ("X-GitHub-Event", "pull_request"),
                ],
                &body,
            ),
            "HTTP/1.1 401 Unauthorized",
            Reason::Signature,
        ),
        (
            request(
                "POST",
                &route("github"),
                &[
                    ("X-GitHub-Delivery", "w"),
                    ("X-GitHub-Event", "pull_request"),
                    ("X-Hub-Signature-256", &sign(b"other")),
                ],
                &body,
            ),
            "HTTP/1.1 401 Unauthorized",
            Reason::Signature,
        ),
        (
            request("GET", &route("github"), &[], b""),
            "HTTP/1.1 405 Method Not Allowed",
            Reason::Method,
        ),
        (
            request("POST", &route("elsewhere"), &[], &body),
            "HTTP/1.1 404 Not Found",
            Reason::Path,
        ),
        (
            request("POST", &route("github"), &[], &vec![b'x'; (1 << 20) + 1]),
            "HTTP/1.1 413 Payload Too Large",
            Reason::TooLarge,
        ),
        (
            signed("d-other", "pull_request", &pr_body("acme/unread")),
            "HTTP/1.1 200 OK",
            Reason::Repository,
        ),
        (
            signed(
                "d-issue",
                "issues",
                br#"{"issue":{"number":1},"repository":{"full_name":"acme/widgets"}}"#,
            ),
            "HTTP/1.1 200 OK",
            Reason::Kind,
        ),
    ];
    let mut expected: std::collections::BTreeMap<&str, u64> = Default::default();
    for (bytes, want, reason) in cases {
        assert_eq!(status(r.addr, &bytes).await, want, "{reason:?}");
        let n = expected.entry(reason.as_str()).or_default();
        *n += 1;
        assert_eq!(r.counts.of(reason), *n, "{reason:?} counted");
    }
    assert_eq!(
        r.forwarded.load(Ordering::SeqCst),
        0,
        "no refusal or drop was submitted"
    );
}

#[test_id(tektvee)]
#[tokio::test]
async fn a_request_that_stalls_past_its_bound_is_cut_and_counted() {
    let r = rig().await;
    let mut tcp = TcpStream::connect(r.addr).await.unwrap();
    tcp.write_all(b"POST /github HTTP/1.1\r\nContent-Le")
        .await
        .unwrap();
    let mut answer = Vec::new();
    timeout(WAIT, tcp.read_to_end(&mut answer))
        .await
        .expect("the server cut the stalled request")
        .ok();
    assert!(String::from_utf8_lossy(&answer).starts_with("HTTP/1.1 408"));
    assert_eq!(r.counts.of(Reason::Stalled), 1);
}

#[test_id(t5n829p)]
#[tokio::test]
async fn a_delivery_the_journal_refuses_is_answered_a_server_error_and_may_be_sent_again() {
    let mut r = rig().await;
    r.refuse.store(true, Ordering::SeqCst);
    assert_eq!(
        status(r.addr, &signed("d-j", "pull_request", &pr_body(REPO))).await,
        "HTTP/1.1 500 Internal Server Error"
    );
    assert_eq!(r.counts.of(Reason::Journal), 1);
    r.refuse.store(false, Ordering::SeqCst);
    assert_eq!(
        status(r.addr, &signed("d-j", "pull_request", &pr_body(REPO))).await,
        "HTTP/1.1 200 OK",
        "a delivery that was not journaled is not remembered"
    );
    timeout(WAIT, r.woke.recv())
        .await
        .expect("the row woke")
        .unwrap();
}

#[test_id(t4cbton)]
#[tokio::test]
async fn connections_past_the_cap_are_answered_busy_while_the_held_ones_are_undisturbed() {
    let dir = testkit::TempDir::new("forge-hook-cap");
    let mut capped = hook(dir.path(), 1 << 20);
    capped.max_conns = 1;
    capped.io = WAIT;
    let (tx, _rx) = mpsc::channel(8);
    let (addr, counts) = listen(capped, tx, Default::default(), Default::default()).await;
    let mut held = TcpStream::connect(addr).await.unwrap();
    held.write_all(b"POST /github HTTP/1.1\r\n").await.unwrap();
    assert_eq!(
        status(addr, b"GET / HTTP/1.1\r\n\r\n").await,
        "HTTP/1.1 503 Service Unavailable"
    );
    assert_eq!(counts.of(Reason::Busy), 1);
}

#[test_id(tt768qo)]
#[test]
fn under_virtual_time_a_scripted_forge_change_wakes_the_declaring_row_once_and_the_real_source_is_refused(
) {
    use runtime::host::VirtualDriver;
    use runtime::ports::{Clock, VirtualClock};
    use runtime::sources::{ScriptedSource, Sources};
    let clock = VirtualClock::new(0);
    let (woke_tx, mut woke) = mpsc::unbounded_channel();
    let pr = Wake {
        forge: vec![ForgeKind::PullRequest],
        delivery: Delivery::AtOnce,
        ..Default::default()
    };
    let changes = Arc::new(runtime::changes::ScriptedChanges::default());
    changes.set(1);
    let c: Arc<dyn Clock> = Arc::new(clock.clone());
    let mut engine = Engine::open(
        MemJournal::new(),
        c,
        vec![Registration::new("pr-row", Row(woke_tx)).with_wake(pr)],
        1,
    )
    .unwrap()
    .with_sweep(3_600_000, changes)
    .with_forge_repos([REPO.to_string()].into());
    engine.start("pr-row", EventKind::new("pr-row", ""));
    let change = |id: &str, repository: &str| {
        let c = runtime::ForgeChanged {
            repository: repository.into(),
            kind: ForgeKind::PullRequest,
            number: Some(1),
        };
        Submit::new(
            &runtime::ForgeChanged::submit_id(id),
            runtime::FORGE_STREAM,
            c.kind(),
        )
    };
    let mut sources = Sources::default();
    sources
        .register(Box::new(ScriptedSource::new(
            "forge.script",
            Arc::new(clock.clone()),
            vec![
                (100, change("a", REPO)),
                (200, change("b", "acme/unregistered")),
            ],
        )))
        .unwrap();
    let mut driver = VirtualDriver::new(engine, clock.clone(), Arc::new(NoEffects))
        .with_sources(sources)
        .unwrap();
    driver.run_until(1_000).unwrap();
    let mut runs = 0;
    while woke.try_recv().is_ok() {
        runs += 1;
    }
    assert_eq!(
        runs, 2,
        "the boot tick, and one wake for the delivery of the registered repository"
    );
    let mut real = Sources::default();
    real.register(Box::new(hook(
        testkit::TempDir::new("forge-hook-virtual").path(),
        1,
    )))
    .unwrap();
    assert!(real
        .into_scripted()
        .err()
        .expect("refused")
        .0
        .contains("forge.changed"));
}

/// A scheduler whose forge source can be stopped and started over the same run directory, journal and log.
struct Restartable {
    dir: testkit::TempDir,
    host: mpsc::Sender<Submit>,
    woke: mpsc::UnboundedReceiver<()>,
    log: Arc<ScriptedLog>,
    clock: Arc<runtime::ports::VirtualClock>,
    handles: Handles,
    forwarded: Arc<AtomicUsize>,
}

struct Listening {
    addr: std::net::SocketAddr,
    stop: tokio::sync::oneshot::Sender<()>,
    task: tokio::task::JoinHandle<()>,
}

impl Listening {
    async fn stopped(self) {
        let _ = self.stop.send(());
        self.task.await.unwrap();
    }
}

async fn restartable() -> Restartable {
    use runtime::ports::VirtualClock;
    let dir = testkit::TempDir::new("forge-catchup");
    let (woke_tx, mut woke) = mpsc::unbounded_channel();
    let wake = Wake {
        forge: vec![ForgeKind::PullRequest],
        delivery: Delivery::AtOnce,
        ..Default::default()
    };
    let changes = Arc::new(runtime::changes::ScriptedChanges::default());
    changes.set(1);
    let mut engine = Engine::open(
        MemJournal::new(),
        Arc::new(runtime::ports::WallClock),
        vec![Registration::new("pr-row", Row(woke_tx)).with_wake(wake)],
        1,
    )
    .unwrap()
    .with_sweep(3_600_000, changes)
    .with_forge_repos([REPO.to_string()].into());
    engine.start("pr-row", EventKind::new("pr-row", ""));
    let (host, host_rx) = mpsc::channel(8);
    tokio::spawn(runtime::host::serve_with(
        engine,
        Arc::new(runtime::ports::WallClock),
        Arc::new(NoEffects),
        runtime::pools::PoolCaps::default(),
        host_rx,
        Default::default(),
    ));
    timeout(WAIT, woke.recv())
        .await
        .expect("the boot tick ran")
        .unwrap();
    Restartable {
        dir,
        host,
        woke,
        log: Arc::default(),
        clock: Arc::new(VirtualClock::new(CLOCK_START_MS)),
        handles: Handles::default(),
        forwarded: Arc::default(),
    }
}

impl Restartable {
    async fn start(&self) -> Listening {
        self.start_counting(Default::default()).await
    }

    async fn start_counting(&self, counts: Arc<Counts>) -> Listening {
        let mut hook = hook_over(
            self.dir.path(),
            1 << 20,
            self.log.clone(),
            self.handles.clone(),
            self.clock.clone(),
        );
        hook.counts = counts;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, mut rx) = mpsc::channel::<Submit>(8);
        let (into, forwarded) = (self.host.clone(), self.forwarded.clone());
        tokio::spawn(async move {
            while let Some(s) = rx.recv().await {
                forwarded.fetch_add(1, Ordering::SeqCst);
                if into.send(s).await.is_err() {
                    return;
                }
            }
        });
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            hook.serve(listener, tx, async {
                let _ = stopped.await;
            })
            .await
        });
        Listening { addr, stop, task }
    }

    async fn direct(&self, at: &Listening, guid: &str) {
        assert_eq!(
            status(at.addr, &signed(guid, "pull_request", &pr_body(REPO))).await,
            "HTTP/1.1 200 OK"
        );
    }

    async fn woke(&mut self) {
        timeout(WAIT, self.woke.recv())
            .await
            .expect("the row woke")
            .unwrap();
    }

    async fn passes(&self, n: u64) {
        timeout(WAIT, self.handles.status.passes().wait_for(|p| *p >= n))
            .await
            .expect("the catch-up finished")
            .unwrap();
    }

    /// Time passing with no cause: the virtual clock moves a day and the loop gets every chance to read.
    async fn a_day_passes(&self) {
        self.clock.advance(86_400_000);
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
    }

    fn reads(&self) -> usize {
        self.log.reads.load(Ordering::SeqCst)
    }

    fn delivered(&self) -> Vec<String> {
        std::fs::read_to_string(
            self.dir
                .path()
                .join("run")
                .join("forge-hook")
                .join("delivered"),
        )
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
    }
}

const T: u64 = CLOCK_START_MS / 1000;

#[test_id(tylmr6q)]
#[tokio::test]
async fn a_delivery_logged_while_the_listener_was_stopped_wakes_its_row_once_after_start_and_nothing_logged_wakes_none(
) {
    let mut r = restartable().await;
    let first = r.start().await;
    r.passes(1).await;
    r.direct(&first, "d-1").await;
    r.woke().await;
    first.stopped().await;
    r.log.log("d-1", T);

    let second = r.start().await;
    r.passes(2).await;
    assert_eq!(
        (r.reads(), r.forwarded.load(Ordering::SeqCst)),
        (1, 1),
        "a start with nothing newly logged submits nothing"
    );
    second.stopped().await;

    r.log.log("d-2", T + 60);
    let third = r.start().await;
    r.woke().await;
    r.passes(3).await;
    r.direct(&third, "d-3").await;
    r.woke().await;
    assert!(
        r.woke.try_recv().is_err(),
        "the missed delivery woke the row once, not again"
    );
    assert_eq!(r.forwarded.load(Ordering::SeqCst), 3);
}

#[test_id(tw1t627)]
#[tokio::test]
async fn a_delivery_both_logged_and_posted_after_start_wakes_its_row_once() {
    let mut r = restartable().await;
    let first = r.start().await;
    r.passes(1).await;
    r.direct(&first, "d-1").await;
    r.woke().await;
    first.stopped().await;
    r.log.log("d-1", T);
    r.log.log("d-2", T + 60);
    let second = r.start().await;
    r.passes(2).await;
    r.woke().await;
    r.direct(&second, "d-2").await;
    r.direct(&second, "d-4").await;
    r.woke().await;
    assert!(r.woke.try_recv().is_err());
    assert_eq!(r.forwarded.load(Ordering::SeqCst), 3, "d-1, d-2 once, d-4");
}

#[test_id(ttijaxh)]
#[tokio::test]
async fn a_funnel_returned_cause_makes_one_read_and_a_day_of_virtual_time_makes_none() {
    let mut r = restartable().await;
    let first = r.start().await;
    r.passes(1).await;
    r.direct(&first, "d-1").await;
    r.woke().await;
    first.stopped().await;
    r.log.log("d-1", T);
    let _second = r.start().await;
    r.passes(2).await;
    assert_eq!(r.reads(), 1);
    r.a_day_passes().await;
    assert_eq!(
        (r.reads(), *r.handles.status.passes().borrow()),
        (1, 2),
        "no timer reads the log"
    );
    r.log.log("d-2", T + 60);
    r.handles.funnel_returned();
    r.passes(3).await;
    assert_eq!(r.reads(), 2, "the cause made one read");
    r.woke().await;
}

#[test_id(ti8zk8k)]
#[tokio::test]
async fn a_delivery_that_failed_while_the_listener_ran_before_a_later_journaled_one_is_journaled_once_by_the_next_start(
) {
    let mut r = restartable().await;
    let first = r.start().await;
    r.passes(1).await;
    r.log.log("d-1", T - 10);
    r.direct(&first, "d-2").await;
    r.woke().await;
    first.stopped().await;
    r.log.log("d-2", T);

    let _second = r.start().await;
    r.woke().await;
    r.passes(2).await;
    assert!(
        r.woke.try_recv().is_err(),
        "d-1 woke the row once and d-2 not again"
    );
    assert_eq!(r.forwarded.load(Ordering::SeqCst), 2);
    let mut delivered = r.delivered();
    delivered.sort();
    assert_eq!(delivered, ["d-1", "d-2"]);
}

#[test_id(te45ldv)]
#[tokio::test]
async fn a_delivery_that_failed_while_the_listener_ran_is_journaled_once_by_the_funnel_returned_cause_alone(
) {
    let mut r = restartable().await;
    let first = r.start().await;
    r.passes(1).await;
    r.log.log("d-1", T - 10);
    r.direct(&first, "d-2").await;
    r.woke().await;
    r.log.log("d-2", T);

    r.handles.funnel_returned();
    r.woke().await;
    r.passes(2).await;
    assert!(r.woke.try_recv().is_err(), "d-1 woke the row once");
    assert_eq!((r.reads(), r.forwarded.load(Ordering::SeqCst)), (1, 2));
    let mut delivered = r.delivered();
    delivered.sort();
    assert_eq!(delivered, ["d-1", "d-2"]);
}

#[test_id(ts6j2b0)]
#[tokio::test]
async fn a_failed_delivery_logged_over_300_seconds_before_the_position_within_what_the_last_catch_up_covered_is_journaled_once(
) {
    let mut r = restartable().await;
    let first = r.start().await;
    r.passes(1).await;
    r.direct(&first, "d-0").await;
    r.woke().await;
    first.stopped().await;
    r.log.log("d-0", T);
    let second = r.start().await;
    r.passes(2).await;
    second.stopped().await;

    r.clock.advance(50_000);
    let third = r.start().await;
    r.passes(3).await;
    r.log.log("d-1", T + 100);
    r.clock.advance(950_000);
    r.direct(&third, "d-2").await;
    r.woke().await;
    r.log.log("d-2", T + 1_000);
    third.stopped().await;

    let _fourth = r.start().await;
    r.woke().await;
    r.passes(4).await;
    assert!(r.woke.try_recv().is_err());
    let mut delivered = r.delivered();
    delivered.sort();
    assert_eq!(delivered, ["d-0", "d-1", "d-2"]);
}

#[test_id(tlgsapq)]
#[tokio::test]
async fn a_failed_delivery_of_a_kind_no_row_declares_logged_before_the_position_wakes_nothing_is_not_recorded_and_is_counted_once(
) {
    let mut r = restartable().await;
    let first = r.start().await;
    r.passes(1).await;
    r.log.log_event("d-push", T - 10, "push");
    r.direct(&first, "d-2").await;
    r.woke().await;
    first.stopped().await;
    r.log.log("d-2", T);

    let counts = Arc::new(Counts::default());
    let _second = r.start_counting(counts.clone()).await;
    r.passes(2).await;
    assert_eq!(
        (counts.of(Reason::Kind), r.forwarded.load(Ordering::SeqCst)),
        (1, 1)
    );
    assert!(r.woke.try_recv().is_err());
    assert_eq!(r.delivered(), ["d-2"]);
}

#[test_id(tpsnput)]
#[tokio::test]
async fn a_missing_position_is_named_wakes_nothing_and_reads_nothing_until_the_next_cause() {
    let mut r = restartable().await;
    r.log.log("d-9", T);
    let _only = r.start().await;
    r.passes(1).await;
    assert_eq!(r.handles.status.problem(), Some(Problem::PositionMissing));
    assert_eq!(
        r.handles.status.document()["problem"]["kind"],
        "position-missing"
    );
    r.a_day_passes().await;
    assert_eq!((r.reads(), r.forwarded.load(Ordering::SeqCst)), (0, 0));
    assert!(r.woke.try_recv().is_err());
}

#[test_id(txfw7jb)]
#[tokio::test]
async fn an_unreadable_position_is_named_apart_from_a_missing_one() {
    let r = restartable().await;
    std::fs::create_dir_all(r.dir.path().join("run").join("forge-hook")).unwrap();
    std::fs::write(
        r.dir.path().join("run").join("forge-hook").join("position"),
        "not json",
    )
    .unwrap();
    let _only = r.start().await;
    r.passes(1).await;
    assert!(matches!(
        r.handles.status.problem(),
        Some(Problem::PositionUnreadable(_))
    ));
    assert_eq!(r.reads(), 0);
}

#[test_id(taqj5yg)]
#[tokio::test]
async fn a_log_that_answers_an_error_is_named_makes_no_second_read_and_is_read_again_on_the_next_cause(
) {
    let mut r = restartable().await;
    let first = r.start().await;
    r.passes(1).await;
    r.direct(&first, "d-1").await;
    r.woke().await;
    first.stopped().await;
    r.log.log("d-1", T);
    r.log.log("d-2", T + 60);
    r.log.broken.store(true, Ordering::SeqCst);
    let _second = r.start().await;
    r.passes(2).await;
    assert!(
        matches!(r.handles.status.problem(), Some(Problem::LogUnreadable(why)) if why.contains("502"))
    );
    r.a_day_passes().await;
    assert_eq!((r.reads(), r.forwarded.load(Ordering::SeqCst)), (1, 1));
    assert!(r.woke.try_recv().is_err());

    r.log.broken.store(false, Ordering::SeqCst);
    r.handles.funnel_returned();
    r.passes(3).await;
    assert_eq!(r.handles.status.problem(), None);
    r.woke().await;
}

#[test_id(tw9wuz9)]
#[tokio::test]
async fn a_position_older_than_the_log_keeps_is_named_and_the_deliveries_the_log_holds_are_still_journaled(
) {
    let mut r = restartable().await;
    let first = r.start().await;
    r.passes(1).await;
    r.direct(&first, "d-1").await;
    r.woke().await;
    first.stopped().await;
    r.log.log("d-5", T + 100_000);
    let _second = r.start().await;
    r.passes(2).await;
    assert_eq!(r.handles.status.problem(), Some(Problem::GapOlderThanLog));
    r.woke().await;
}

#[test_id(ttxiizc)]
#[tokio::test]
async fn a_log_that_does_not_answer_within_its_deadline_is_named_and_read_once() {
    let mut r = restartable().await;
    let first = r.start().await;
    r.passes(1).await;
    r.direct(&first, "d-1").await;
    r.woke().await;
    first.stopped().await;
    r.log.log("d-1", T);
    let (release, held) = std::sync::mpsc::channel();
    *r.log.hold.lock().unwrap() = Some(held);
    let _second = r.start().await;
    r.passes(2).await;
    assert!(
        matches!(r.handles.status.problem(), Some(Problem::LogUnreadable(why)) if why.contains("deadline"))
    );
    r.a_day_passes().await;
    assert_eq!(r.reads(), 1);
    drop(release);
}

#[test_id(tljpo6g)]
#[tokio::test]
async fn one_received_count_is_pushed_per_accepted_delivery_and_one_refused_or_dropped_count_per_refusal_by_reason(
) {
    use spira_otel::metrics::{fixture::Capture, MetricsSink};
    let dir = testkit::TempDir::new("forge-hook-metrics");
    let cap = Capture::start();
    let mut counted = hook(dir.path(), 1 << 20);
    counted.counts = Arc::new(Counts::pushing_to(MetricsSink::new(
        Some(&cap.addr),
        "fixture",
        Duration::from_secs(30),
    )));
    let (tx, mut rx) = mpsc::channel::<Submit>(8);
    tokio::spawn(async move {
        while let Some(s) = rx.recv().await {
            if let Some(r) = s.reply {
                let _ = r.send(Ok(()));
            }
        }
    });
    let (addr, counts) = listen_to(counted, tx).await;
    let body = pr_body(REPO);
    let unsigned = request(
        "POST",
        &route("github"),
        &[
            ("X-GitHub-Delivery", "u"),
            ("X-GitHub-Event", "pull_request"),
        ],
        &body,
    );
    for bytes in [
        signed("m-1", "pull_request", &body),
        signed("m-2", "pull_request", &body),
        unsigned.clone(),
        unsigned,
        signed("m-1", "pull_request", &body),
        signed("m-3", "pull_request", &pr_body("acme/unread")),
    ] {
        status(addr, &bytes).await;
    }
    counts.flush(WAIT);
    let got = cap.settled();
    let of = |name: &str, reason: Option<&str>| {
        got.iter()
            .filter(|s| s.name == name && s.label("reason") == reason)
            .map(|s| s.value as u64)
            .max()
            .unwrap_or(0)
    };
    assert_eq!(
        of(spira_runtime::sources::forge_hook::RECEIVED, None),
        2,
        "{got:?}"
    );
    assert_eq!(
        of(
            spira_runtime::sources::forge_hook::REFUSED,
            Some("signature")
        ),
        2,
        "{got:?}"
    );
    assert_eq!(
        of(
            spira_runtime::sources::forge_hook::DROPPED,
            Some("duplicate")
        ),
        1,
        "{got:?}"
    );
    assert_eq!(
        of(
            spira_runtime::sources::forge_hook::DROPPED,
            Some("repository")
        ),
        1,
        "{got:?}"
    );
    assert_eq!(
        got.iter()
            .filter(|s| s.name == spira_runtime::sources::forge_hook::REFUSED)
            .count(),
        2,
        "every refusal is its own sample"
    );
    let mut signature: Vec<u64> = got
        .iter()
        .filter(|s| {
            s.name == spira_runtime::sources::forge_hook::REFUSED
                && s.label("reason") == Some("signature")
        })
        .map(|s| s.value as u64)
        .collect();
    signature.sort();
    assert_eq!(
        signature,
        [1, 2],
        "each sample of a series is its running total"
    );
}

#[test_id(tfqpf9a)]
#[tokio::test]
async fn n_deliveries_dropped_for_one_reason_read_n_as_the_latest_sample_of_that_series() {
    use spira_otel::metrics::{fixture::Capture, MetricsSink};
    let dir = testkit::TempDir::new("forge-hook-drops");
    let cap = Capture::start();
    let mut counted = hook(dir.path(), 1 << 20);
    counted.counts = Arc::new(Counts::pushing_to(MetricsSink::new(
        Some(&cap.addr),
        "fixture",
        Duration::from_secs(30),
    )));
    let (tx, _rx) = mpsc::channel::<Submit>(8);
    let (addr, counts) = listen_to(counted, tx).await;
    for n in 0..8 {
        let body = br#"{"issue":{"number":1},"repository":{"full_name":"acme/widgets"}}"#;
        assert_eq!(
            status(addr, &signed(&format!("k-{n}"), "issues", body)).await,
            "HTTP/1.1 200 OK"
        );
    }
    counts.flush(WAIT);
    let got = cap.settled();
    let latest = got
        .iter()
        .filter(|s| {
            s.name == spira_runtime::sources::forge_hook::DROPPED
                && s.label("reason") == Some("kind")
        })
        .map(|s| s.value as u64)
        .max();
    assert_eq!(latest, Some(8), "{got:?}");
}

async fn listen_to(
    hook: ForgeHook,
    into: mpsc::Sender<Submit>,
) -> (std::net::SocketAddr, Arc<Counts>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (addr, counts) = (listener.local_addr().unwrap(), hook.counts.clone());
    tokio::spawn(async move { hook.serve(listener, into, std::future::pending()).await });
    (addr, counts)
}

#[test_id(thrdup6)]
#[tokio::test]
async fn a_delivery_recovered_from_the_log_is_pushed_as_one_caught_up_and_not_as_received() {
    use spira_otel::metrics::{fixture::Capture, MetricsSink};
    let mut r = restartable().await;
    let first = r.start().await;
    r.passes(1).await;
    r.direct(&first, "d-1").await;
    r.woke().await;
    first.stopped().await;
    r.log.log("d-1", T);
    r.log.log("d-2", T + 60);
    let cap = Capture::start();
    let counts = Arc::new(Counts::pushing_to(MetricsSink::new(
        Some(&cap.addr),
        "fixture",
        Duration::from_secs(30),
    )));
    let second = r.start_counting(counts.clone()).await;
    r.woke().await;
    r.passes(2).await;
    counts.flush(WAIT);
    let got = cap.settled();
    let total = |name: &str| {
        got.iter()
            .filter(|s| s.name == name)
            .map(|s| s.value as u64)
            .sum::<u64>()
    };
    assert_eq!(
        (
            total(spira_runtime::sources::forge_hook::CAUGHT_UP),
            total(spira_runtime::sources::forge_hook::RECEIVED)
        ),
        (1, 0),
        "{got:?}"
    );
    second.stopped().await;
}

/// The path the listener receives for a request to `mount` when Tailscale forwards it to `target`: the mount path is
/// stripped and what is left is appended to the target's own path, an empty result read as `/`.
fn path_after_funnel_rewrite(mount: &str, target: &str, request_path: &str) -> String {
    let target_path = target
        .trim_start_matches("http://")
        .split_once('/')
        .map_or("", |(_, p)| p);
    let rest = request_path.strip_prefix(mount).unwrap_or(request_path);
    format!("/{}{}", target_path.trim_matches('/'), rest).replace("//", "/")
}

#[test_id(twqofsq)]
#[tokio::test]
async fn every_proxy_target_the_funnel_judge_accepts_delivers_a_signed_delivery_to_the_listeners_github_path(
) {
    let dir = testkit::TempDir::new("forge-hook-funnel");
    let mut served = hook(dir.path(), 1 << 20);
    served.kinds = BTreeSet::from([ForgeKind::Issue]);
    let journaled = Arc::new(AtomicUsize::new(0));
    let (tx, mut rx) = mpsc::channel::<Submit>(8);
    let seen = journaled.clone();
    tokio::spawn(async move {
        while let Some(s) = rx.recv().await {
            seen.fetch_add(1, Ordering::SeqCst);
            if let Some(r) = s.reply {
                let _ = r.send(Ok(()));
            }
        }
    });
    let (addr, _) = listen_to(served, tx).await;
    let port = addr.port();
    let status_doc = serde_json::json!({"BackendState": "Running", "Self": {"DNSName": "box.tail.ts.net.", "CapMap": {"funnel": null}}});
    let body =
        br#"{"action":"opened","issue":{"number":3},"repository":{"full_name":"acme/widgets"}}"#;
    let targets = [
        format!("http://127.0.0.1:{port}"),
        format!("http://127.0.0.1:{port}/"),
        format!("http://localhost:{port}"),
        format!("http://127.0.0.1:{port}/github"),
        format!("http://localhost:{port}/github/"),
    ];
    let mut accepted = 0;
    for (i, target) in targets.iter().enumerate() {
        let serve = serde_json::json!({"TCP": {"8443": {"HTTPS": true}}, "Web": {"box.tail.ts.net:8443": {"Handlers": {"/github": {"Proxy": target}}}}, "AllowFunnel": {"box.tail.ts.net:8443": true}}); // not a path: a serve-config handler key
        if spira_config::funnel::judge(&status_doc, &serve, 8443, port).is_err() {
            continue;
        }
        accepted += 1;
        let path = path_after_funnel_rewrite("/github", target, "/github"); // not a path: the mount and the request URL path
        let guid = format!("f-{i}");
        let bytes = request(
            "POST",
            &path,
            &[
                ("X-GitHub-Delivery", &guid),
                ("X-GitHub-Event", "issues"),
                ("X-Hub-Signature-256", &sign(body)),
            ],
            body,
        );
        assert_eq!(
            status(addr, &bytes).await,
            "HTTP/1.1 200 OK",
            "{target} gave the listener POST {path}"
        );
    }
    assert!(accepted >= 1, "the judge accepts at least one target");
    assert_eq!(
        journaled.load(Ordering::SeqCst),
        accepted,
        "every accepted target's delivery was journaled"
    );
}

fn acking() -> mpsc::Sender<Submit> {
    let (tx, mut rx) = mpsc::channel::<Submit>(8);
    tokio::spawn(async move {
        while let Some(s) = rx.recv().await {
            if let Some(r) = s.reply {
                let _ = r.send(Ok(()));
            }
        }
    });
    tx
}

#[test_id(tbr847b)]
#[tokio::test]
async fn deliveries_journaled_together_are_each_recorded_once_on_a_line_of_their_own_and_all_answered_as_repeats_after_a_restart(
) {
    const N: usize = 48;
    let dir = testkit::TempDir::new("forge-hook-overlap");
    let mut first = hook(dir.path(), 1 << 20);
    first.max_conns = N + 1;
    let (addr, _) = listen_to(first, acking()).await;
    let ids: Vec<String> = (0..N)
        .map(|n| format!("00000000-0000-4000-8000-{n:012}"))
        .collect();
    let gate = Arc::new(tokio::sync::Barrier::new(N));
    let sent: Vec<_> = ids
        .iter()
        .map(|id| {
            let (bytes, gate) = (signed(id, "pull_request", &pr_body(REPO)), gate.clone());
            tokio::spawn(async move {
                gate.wait().await;
                status(addr, &bytes).await
            })
        })
        .collect();
    for s in sent {
        assert_eq!(s.await.unwrap(), "HTTP/1.1 200 OK");
    }
    let text = std::fs::read_to_string(dir.path().join("run").join("forge-hook").join("delivered"))
        .unwrap();
    let mut lines: Vec<&str> = text.lines().collect();
    lines.sort();
    let mut want: Vec<&str> = ids.iter().map(String::as_str).collect();
    want.sort();
    assert_eq!(
        lines, want,
        "each id exactly once on a line of its own, no blank line"
    );
    let (tx, _rx) = mpsc::channel(8);
    let forwarded = Arc::new(AtomicUsize::new(0));
    let (again, counts) = listen(
        hook(dir.path(), 1 << 20),
        tx,
        forwarded.clone(),
        Default::default(),
    )
    .await;
    for id in &ids {
        assert_eq!(
            status(again, &signed(id, "pull_request", &pr_body(REPO))).await,
            "HTTP/1.1 200 OK"
        );
    }
    assert_eq!(
        (
            forwarded.load(Ordering::SeqCst),
            counts.of(Reason::Duplicate)
        ),
        (0, N as u64)
    );
}

#[test_id(t3h5c0g)]
#[tokio::test]
async fn a_delivery_journaled_whose_record_write_fails_is_answered_200_and_counted_under_record() {
    use spira_otel::metrics::{fixture::Capture, MetricsSink};
    let dir = testkit::TempDir::new("forge-hook-record");
    let cap = Capture::start();
    let mut counted = hook(dir.path(), 1 << 20);
    counted.counts = Arc::new(Counts::pushing_to(MetricsSink::new(
        Some(&cap.addr),
        "fixture",
        Duration::from_secs(30),
    )));
    std::fs::create_dir_all(dir.path().join("run").join("forge-hook").join("delivered")).unwrap();
    let (tx, mut rx) = mpsc::channel::<Submit>(8);
    let submitted = Arc::new(AtomicUsize::new(0));
    let seen = submitted.clone();
    tokio::spawn(async move {
        while let Some(s) = rx.recv().await {
            seen.fetch_add(1, Ordering::SeqCst);
            if let Some(r) = s.reply {
                let _ = r.send(Ok(()));
            }
        }
    });
    let (addr, counts) = listen_to(counted, tx).await;
    assert_eq!(
        status(addr, &signed("r-1", "pull_request", &pr_body(REPO))).await,
        "HTTP/1.1 200 OK"
    );
    counts.flush(WAIT);
    assert_eq!(
        (submitted.load(Ordering::SeqCst), counts.of(Reason::Record)),
        (1, 1)
    );
    let got = cap.settled();
    assert!(
        got.iter()
            .any(|s| s.name == spira_runtime::sources::forge_hook::DROPPED
                && s.label("reason") == Some("record")
                && s.value as u64 == 1),
        "{got:?}"
    );
}
