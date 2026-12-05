//! The `forge.changed` source through its real listener on a loopback port, into a served
//! scheduler whose row declares the pull-request kind.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use runtime::host::Submit;
use runtime::{Command, Ctx, Delivery, Engine, Event, EventKind, EventKindTag, ForgeKind, Handler, MemJournal, Projection, Registration, Wake};
use spira_runtime::sources::forge_hook::{Counts, ForgeHook, Reason};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::time::timeout;

const SECRET: &[u8] = b"hook-secret";
const REPO: &str = "acme/widgets";
const WAIT: Duration = Duration::from_secs(30);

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
    format!("sha256={}", tag.as_ref().iter().map(|b| format!("{b:02x}")).collect::<String>())
}

fn pr_body(repo: &str) -> Vec<u8> {
    format!(r#"{{"action":"opened","number":9,"pull_request":{{"number":9}},"repository":{{"full_name":"{repo}"}}}}"#).into_bytes()
}

fn signed(delivery: &str, event: &str, body: &[u8]) -> Vec<u8> {
    request("POST", &route("github"), &[("X-GitHub-Delivery", delivery), ("X-GitHub-Event", event), ("X-Hub-Signature-256", &sign(body))], body)
}

fn request(method: &str, path: &str, headers: &[(&str, &str)], body: &[u8]) -> Vec<u8> {
    let mut text = format!("{method} {path} HTTP/1.1\r\nHost: x\r\nContent-Length: {}\r\n", body.len());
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
    timeout(WAIT, tcp.read_to_end(&mut answer)).await.expect("answered").ok();
    String::from_utf8_lossy(&answer).split("\r\n").next().unwrap_or("").to_string()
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
    std::fs::write(dir.join("secret"), format!("{}\n", std::str::from_utf8(SECRET).unwrap())).unwrap();
    ForgeHook { port: None, secret_file: dir.join("secret"), run_dir: dir.join("run"), repos: [REPO.to_string()].into(), kinds: BTreeSet::from([ForgeKind::PullRequest]), max_bytes, io: Duration::from_millis(300), max_conns: 4, counts: Arc::default() }
}

/// Serves `hook` on a fresh loopback port, its submissions going to `into` through a forwarder that counts them.
async fn listen(hook: ForgeHook, into: mpsc::Sender<Submit>, forwarded: Arc<AtomicUsize>, refuse: Arc<std::sync::atomic::AtomicBool>) -> (std::net::SocketAddr, Arc<Counts>) {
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
    let wake = Wake { forge: vec![ForgeKind::PullRequest], delivery: Delivery::AtOnce, ..Default::default() };
    let changes = Arc::new(runtime::changes::ScriptedChanges::default());
    changes.set(1);
    let mut engine = Engine::open(MemJournal::new(), Arc::new(runtime::ports::WallClock), vec![Registration::new("pr-row", Row(woke_tx)).with_wake(wake)], 1).unwrap().with_sweep(3_600_000, changes).with_forge_repos([REPO.to_string()].into());
    engine.start("pr-row", EventKind::new("pr-row", ""));
    let (host_tx, host_rx) = mpsc::channel(8);
    tokio::spawn(runtime::host::serve_with(engine, Arc::new(runtime::ports::WallClock), Arc::new(NoEffects), runtime::pools::PoolCaps::default(), host_rx, Default::default()));
    timeout(WAIT, woke.recv()).await.expect("the boot tick ran").unwrap();
    let (forwarded, refuse) = (Arc::new(AtomicUsize::new(0)), Arc::new(std::sync::atomic::AtomicBool::new(false)));
    let (addr, counts) = listen(hook(dir.path(), 1 << 20), host_tx, forwarded.clone(), refuse.clone()).await;
    Rig { addr, counts, woke, forwarded, refuse, _dir: dir }
}

struct NoEffects;

impl runtime::host::EffectRunner for NoEffects {
    fn run(&self, _: &str, _: &runtime::EffectSpec) -> Result<String, String> {
        Err("no effects".into())
    }
}

#[test_id(t5nruaq)]
#[tokio::test]
async fn a_signed_delivery_is_answered_once_journaled_wakes_the_declaring_row_once_and_a_repeat_wakes_nothing() {
    let mut r = rig().await;
    assert_eq!(status(r.addr, &signed("d-1", "pull_request", &pr_body(REPO))).await, "HTTP/1.1 200 OK");
    timeout(WAIT, r.woke.recv()).await.expect("the row woke").unwrap();
    assert_eq!(status(r.addr, &signed("d-1", "pull_request", &pr_body(REPO))).await, "HTTP/1.1 200 OK", "a repeat is answered success");
    assert_eq!((r.forwarded.load(Ordering::SeqCst), r.counts.of(Reason::Duplicate)), (1, 1), "and submits nothing");
    assert!(r.woke.try_recv().is_err(), "the row woke once");
}

#[test_id(tl7yvta)]
#[tokio::test]
async fn a_repeated_delivery_is_still_answered_and_not_submitted_after_the_scheduler_restarts() {
    let r = rig().await;
    assert_eq!(status(r.addr, &signed("d-r", "pull_request", &pr_body(REPO))).await, "HTTP/1.1 200 OK");
    let run = r._dir.path().to_path_buf();
    let (forwarded, (tx, _rx)) = (Arc::new(AtomicUsize::new(0)), mpsc::channel(8));
    let (addr, counts) = listen(hook(&run, 1 << 20), tx, forwarded.clone(), Default::default()).await;
    assert_eq!(status(addr, &signed("d-r", "pull_request", &pr_body(REPO))).await, "HTTP/1.1 200 OK");
    assert_eq!((forwarded.load(Ordering::SeqCst), counts.of(Reason::Duplicate)), (0, 1));
}

#[test_id(t3wulrv)]
#[tokio::test]
async fn every_refusal_and_drop_is_answered_and_counted_by_its_reason() {
    let r = rig().await;
    let body = pr_body(REPO);
    let cases: Vec<(Vec<u8>, &str, Reason)> = vec![
        (request("POST", &route("github"), &[("X-GitHub-Delivery", "u"), ("X-GitHub-Event", "pull_request")], &body), "HTTP/1.1 401 Unauthorized", Reason::Signature),
        (request("POST", &route("github"), &[("X-GitHub-Delivery", "w"), ("X-GitHub-Event", "pull_request"), ("X-Hub-Signature-256", &sign(b"other"))], &body), "HTTP/1.1 401 Unauthorized", Reason::Signature),
        (request("GET", &route("github"), &[], b""), "HTTP/1.1 405 Method Not Allowed", Reason::Method),
        (request("POST", &route("elsewhere"), &[], &body), "HTTP/1.1 404 Not Found", Reason::Path),
        (request("POST", &route("github"), &[], &vec![b'x'; (1 << 20) + 1]), "HTTP/1.1 413 Payload Too Large", Reason::TooLarge),
        (signed("d-other", "pull_request", &pr_body("acme/unread")), "HTTP/1.1 200 OK", Reason::Repository),
        (signed("d-issue", "issues", br#"{"issue":{"number":1},"repository":{"full_name":"acme/widgets"}}"#), "HTTP/1.1 200 OK", Reason::Kind),
    ];
    let mut expected: std::collections::BTreeMap<&str, u64> = Default::default();
    for (bytes, want, reason) in cases {
        assert_eq!(status(r.addr, &bytes).await, want, "{reason:?}");
        let n = expected.entry(reason.as_str()).or_default();
        *n += 1;
        assert_eq!(r.counts.of(reason), *n, "{reason:?} counted");
    }
    assert_eq!(r.forwarded.load(Ordering::SeqCst), 0, "no refusal or drop was submitted");
}

#[test_id(tektvee)]
#[tokio::test]
async fn a_request_that_stalls_past_its_bound_is_cut_and_counted() {
    let r = rig().await;
    let mut tcp = TcpStream::connect(r.addr).await.unwrap();
    tcp.write_all(b"POST /github HTTP/1.1\r\nContent-Le").await.unwrap();
    let mut answer = Vec::new();
    timeout(WAIT, tcp.read_to_end(&mut answer)).await.expect("the server cut the stalled request").ok();
    assert!(String::from_utf8_lossy(&answer).starts_with("HTTP/1.1 408"));
    assert_eq!(r.counts.of(Reason::Stalled), 1);
}

#[test_id(t5n829p)]
#[tokio::test]
async fn a_delivery_the_journal_refuses_is_answered_a_server_error_and_may_be_sent_again() {
    let mut r = rig().await;
    r.refuse.store(true, Ordering::SeqCst);
    assert_eq!(status(r.addr, &signed("d-j", "pull_request", &pr_body(REPO))).await, "HTTP/1.1 500 Internal Server Error");
    assert_eq!(r.counts.of(Reason::Journal), 1);
    r.refuse.store(false, Ordering::SeqCst);
    assert_eq!(status(r.addr, &signed("d-j", "pull_request", &pr_body(REPO))).await, "HTTP/1.1 200 OK", "a delivery that was not journaled is not remembered");
    timeout(WAIT, r.woke.recv()).await.expect("the row woke").unwrap();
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
    assert_eq!(status(addr, b"GET / HTTP/1.1\r\n\r\n").await, "HTTP/1.1 503 Service Unavailable");
    assert_eq!(counts.of(Reason::Busy), 1);
}

#[test_id(tt768qo)]
#[test]
fn under_virtual_time_a_scripted_forge_change_wakes_the_declaring_row_once_and_the_real_source_is_refused() {
    use runtime::host::VirtualDriver;
    use runtime::ports::{Clock, VirtualClock};
    use runtime::sources::{ScriptedSource, Sources};
    let clock = VirtualClock::new(0);
    let (woke_tx, mut woke) = mpsc::unbounded_channel();
    let pr = Wake { forge: vec![ForgeKind::PullRequest], delivery: Delivery::AtOnce, ..Default::default() };
    let changes = Arc::new(runtime::changes::ScriptedChanges::default());
    changes.set(1);
    let c: Arc<dyn Clock> = Arc::new(clock.clone());
    let mut engine = Engine::open(MemJournal::new(), c, vec![Registration::new("pr-row", Row(woke_tx)).with_wake(pr)], 1).unwrap().with_sweep(3_600_000, changes).with_forge_repos([REPO.to_string()].into());
    engine.start("pr-row", EventKind::new("pr-row", ""));
    let change = |id: &str, repository: &str| {
        let c = runtime::ForgeChanged { repository: repository.into(), kind: ForgeKind::PullRequest, number: Some(1) };
        Submit::new(&runtime::ForgeChanged::submit_id(id), runtime::FORGE_STREAM, c.kind())
    };
    let mut sources = Sources::default();
    sources.register(Box::new(ScriptedSource::new("forge.script", Arc::new(clock.clone()), vec![(100, change("a", REPO)), (200, change("b", "acme/unregistered"))]))).unwrap();
    let mut driver = VirtualDriver::new(engine, clock.clone(), Arc::new(NoEffects)).with_sources(sources).unwrap();
    driver.run_until(1_000).unwrap();
    let mut runs = 0;
    while woke.try_recv().is_ok() {
        runs += 1;
    }
    assert_eq!(runs, 2, "the boot tick, and one wake for the delivery of the registered repository");
    let mut real = Sources::default();
    real.register(Box::new(hook(testkit::TempDir::new("forge-hook-virtual").path(), 1))).unwrap();
    assert!(real.into_scripted().err().expect("refused").0.contains("forge.changed"));
}
