use std::io;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use runtime::programs::{Journaled, Request, Response};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, UnixStream};
use tokio::sync::{broadcast, mpsc};

use super::*;
use crate::wake::{Held, Holder, Kernel, Pending, Report, LAPSE_SLACK};

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn fixture(name: &str) -> std::path::PathBuf {
    testkit::manifest_dir()
        .join("../spira-submission/tests/fixtures")
        .join(name)
}

fn config(port: u16) -> spira_submission::Config {
    spira_submission::Config {
        addr: "127.0.0.1".parse().unwrap(),
        port,
        cert: fixture("test-cert.pem"),
        key: fixture("test-key.pem"),
        password_file: "unused".into(),
        user: "operator".into(),
        from: "me@example.org".into(),
        rcpt_domain: "spira".into(),
    }
}

const FAST: Timing = Timing {
    io: Duration::from_secs(5),
};

/// The scheduler's end of a served program: asks one message at a time and reads its answer.
struct Scheduler {
    to: tokio::net::unix::OwnedWriteHalf,
    from: tokio::io::Lines<BufReader<tokio::net::unix::OwnedReadHalf>>,
    ids: u64,
}

impl Scheduler {
    async fn ask(&mut self, fact: &str, input: &str) -> Result<String, String> {
        self.ids += 1;
        let request = Request {
            id: self.ids,
            fact: fact.into(),
            input: input.into(),
            now_ms: 0,
            deadline_ms: 5_000,
            because: None,
        };
        let line = serde_json::to_string(&request).unwrap();
        self.to
            .write_all(format!("{line}\n").as_bytes())
            .await
            .unwrap();
        let said = self.from.next_line().await.unwrap().expect("an answer");
        let response: Response = serde_json::from_str(&said).unwrap();
        assert_eq!(response.id, request.id);
        response.ok.ok_or_else(|| response.err.unwrap_or_default())
    }
}

type Program = tokio::task::JoinHandle<std::io::Result<()>>;

fn serving(read: impl Fn() -> Round + Send + Sync + 'static) -> (Scheduler, Program) {
    served(read, vec![], Arc::new(Kernel))
}

fn served(
    read: impl Fn() -> Round + Send + Sync + 'static,
    config_files: Vec<PathBuf>,
    host: Arc<dyn Host>,
) -> (Scheduler, Program) {
    let (ours, theirs) = UnixStream::pair().unwrap();
    let ports = Ports {
        read: Arc::new(read),
        config_files: Ok(config_files),
        host,
    };
    let program = tokio::spawn(serve(theirs, ports, FAST));
    let (from, to) = ours.into_split();
    (
        Scheduler {
            to,
            from: BufReader::new(from).lines(),
            ids: 0,
        },
        program,
    )
}

/// `probe` asked again until it answers; the thing waited on is the program's own task, so only
/// its answer ends the wait.
async fn eventually(what: &str, mut probe: impl FnMut() -> bool) {
    for _ in 0..6000 {
        if probe() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await; // clock-safe: a 30 s cap on the program's task doing what the test waits for
    }
    panic!("{what}");
}

fn held(port: u16) -> bool {
    std::net::TcpListener::bind(("127.0.0.1", port)).is_err()
}

fn answers(port: u16) -> bool {
    std::net::TcpStream::connect(("127.0.0.1", port)).is_ok()
}

/// Runs out every timer the program could hold, for a day of them.
async fn a_day_passes() {
    tokio::time::pause();
    tokio::time::sleep(Duration::from_secs(86_400)).await; // clock-safe: virtual, the runtime is paused
    tokio::time::resume();
}

/// A reader of one config, counting its reads; `enabled` decides whether it is there yet.
fn counted(
    port: u16,
    cert: PathBuf,
    key: PathBuf,
    enabled: impl Fn() -> bool + Send + Sync + 'static,
) -> (Arc<AtomicUsize>, impl Fn() -> Round + Send + Sync + 'static) {
    let reads = Arc::new(AtomicUsize::new(0));
    let count = reads.clone();
    let read = move || {
        count.fetch_add(1, Ordering::SeqCst);
        let mut c = config(port);
        (c.cert, c.key) = (cert.clone(), key.clone());
        Round {
            config: Ok(enabled().then_some(c)),
            delivery: None,
        }
    };
    (reads, read)
}

/// The kernel as the program meets it, watched: binds are counted, and each report the program
/// has finished with is handed on. `absent` stands for the address not being on the host, with
/// address reports sent by the test.
struct Watched {
    binds: Arc<AtomicUsize>,
    handled: mpsc::UnboundedSender<Report>,
    bound: Option<mpsc::UnboundedSender<SocketAddr>>,
    absent: Arc<AtomicBool>,
    added: broadcast::Sender<Report>,
    refuses_sockets: bool,
    /// Stands for the port being taken while set.
    taken: Arc<AtomicBool>,
    /// What the sockets are listed as, in place of the kernel's own list.
    listed: Option<Vec<Holder>>,
}

struct Seen {
    inner: Box<dyn Reports>,
    last: Option<Report>,
    handled: mpsc::UnboundedSender<Report>,
}

impl Reports for Seen {
    fn next(&mut self) -> Pending<'_, Result<Report, String>> {
        Box::pin(async move {
            if let Some(report) = self.last.take() {
                let _ = self.handled.send(report);
            }
            let report = self.inner.next().await?;
            self.last = Some(report.clone());
            Ok(report)
        })
    }
}

struct Sent(broadcast::Receiver<Report>);

impl Reports for Sent {
    fn next(&mut self) -> Pending<'_, Result<Report, String>> {
        Box::pin(async move { self.0.recv().await.map_err(|e| e.to_string()) })
    }
}

impl Watched {
    fn new() -> (Watched, mpsc::UnboundedReceiver<Report>) {
        let (handled, heard) = mpsc::unbounded_channel();
        let watched = Watched {
            binds: Arc::default(),
            handled,
            bound: None,
            absent: Arc::default(),
            added: broadcast::channel(16).0,
            refuses_sockets: false,
            taken: Arc::default(),
            listed: None,
        };
        (watched, heard)
    }

    fn seen(&self, inner: Box<dyn Reports>) -> Box<dyn Reports> {
        Box::new(Seen {
            inner,
            last: None,
            handled: self.handled.clone(),
        })
    }
}

impl Host for Watched {
    fn destroyed_sockets(&self) -> Result<Box<dyn Reports>, String> {
        if self.refuses_sockets {
            return Err("no netlink here".into());
        }
        Kernel.destroyed_sockets().map(|r| self.seen(r))
    }

    fn added_addresses(&self) -> Result<Box<dyn Reports>, String> {
        Ok(self.seen(Box::new(Sent(self.added.subscribe()))))
    }

    fn holders(&self) -> Result<Vec<Holder>, String> {
        if self.refuses_sockets {
            return Err("no netlink here".into());
        }
        self.listed.clone().map_or_else(|| Kernel.holders(), Ok)
    }

    fn bind(&self, addr: SocketAddr) -> Pending<'_, io::Result<TcpListener>> {
        self.binds.fetch_add(1, Ordering::SeqCst);
        if self.taken.load(Ordering::SeqCst) {
            return Box::pin(async { Err(io::ErrorKind::AddrInUse.into()) });
        }
        if self.absent.load(Ordering::SeqCst) {
            return Box::pin(async { Err(io::ErrorKind::AddrNotAvailable.into()) });
        }
        let bound = self.bound.clone();
        Box::pin(async move {
            let tcp = Kernel.bind(addr).await?;
            if let (Some(bound), Ok(at)) = (bound, tcp.local_addr()) {
                let _ = bound.send(at);
            }
            Ok(tcp)
        })
    }
}

/// A listener asked to listen on a port `blocker` holds, then left a day; the blocker is
/// dropped with nothing sent, and the program takes the port on its second bind.
async fn takes_the_port_once_freed(blocker: std::net::TcpListener) {
    let port = blocker.local_addr().unwrap().port();
    assert!(held(port), "the blocker holds the IPv4 port");
    let (host, _heard) = Watched::new();
    let binds = host.binds.clone();
    let read = move || Round {
        config: Ok(Some(config(port))),
        delivery: None,
    };
    let (mut scheduler, _program) = served(read, vec![], Arc::new(host));
    let why = scheduler.ask(LISTEN, "").await.unwrap_err();
    assert!(
        why.contains("bind") && why.contains(&port.to_string()),
        "{why}"
    );
    a_day_passes().await;
    assert_eq!(binds.load(Ordering::SeqCst), 1);
    drop(blocker);
    eventually("the listener took the freed address", || answers(port)).await;
    assert_eq!(binds.load(Ordering::SeqCst), 2);
}

#[test_id(taz5vj8)]
#[tokio::test]
async fn a_program_takes_no_address_until_it_is_told_to_listen_and_a_probe_is_only_refused() {
    let port = free_port();
    let (mut scheduler, _) = serving(move || Round {
        config: Ok(Some(config(port))),
        delivery: None,
    });
    let why = scheduler.ask("release.verify.probe", "").await.unwrap_err();
    assert!(why.contains("publishes no fact"), "{why}");
    assert!(!held(port));
    let said = scheduler.ask(LISTEN, "").await.unwrap();
    assert!(said.contains(&format!("127.0.0.1:{port}")), "{said}");
    assert!(held(port));
}

#[test_id(tp8gj00)]
#[tokio::test]
async fn an_unconfigured_program_is_dormant_and_listens_once_a_config_is_written_with_no_reload() {
    let port = free_port();
    let dir = testkit::TempDir::new("submission-config");
    let written = dir.path().join("settings");
    let file = written.clone();
    let (reads, read) = counted(
        port,
        fixture("test-cert.pem"),
        fixture("test-key.pem"),
        move || file.exists(),
    );
    let (mut scheduler, _program) = served(read, vec![written.clone()], Arc::new(Kernel));
    let said = scheduler.ask(LISTEN, "").await.unwrap();
    assert!(said.contains("dormant"), "{said}");
    assert!(!held(port));
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    std::fs::write(&written, "").unwrap();
    eventually("the listener took the address", || answers(port)).await;
    assert_eq!(reads.load(Ordering::SeqCst), 2);
}

/// A program dormant because `key` is not a file, with the certificate in place.
async fn dormant_for_want_of(key: &Path, port: u16) -> (Scheduler, Program, Arc<AtomicUsize>) {
    let (reads, read) = counted(port, fixture("test-cert.pem"), key.into(), || true);
    let (mut scheduler, program) = served(read, vec![], Arc::new(Kernel));
    let said = scheduler.ask(LISTEN, "").await.unwrap();
    assert!(said.contains("certificate or key is not a file"), "{said}");
    assert!(!held(port));
    (scheduler, program, reads)
}

#[test_id(tpm3lmn)]
#[tokio::test]
async fn a_program_dormant_for_want_of_its_key_listens_once_the_key_is_written() {
    let port = free_port();
    let dir = testkit::TempDir::new("submission-key");
    let key = dir.path().join("key.pem");
    let (_scheduler, _program, reads) = dormant_for_want_of(&key, port).await;
    std::fs::write(&key, std::fs::read(fixture("test-key.pem")).unwrap()).unwrap();
    eventually("the listener took the address", || answers(port)).await;
    assert_eq!(reads.load(Ordering::SeqCst), 2);
}

#[test_id(tf2k82j)]
#[tokio::test]
async fn a_key_in_a_directory_that_did_not_exist_is_seen_when_it_arrives() {
    let port = free_port();
    let dir = testkit::TempDir::new("submission-tls");
    let key = dir.path().join("tls/live/key.pem");
    let (_scheduler, _program, _) = dormant_for_want_of(&key, port).await;
    std::fs::create_dir_all(key.parent().unwrap()).unwrap();
    std::fs::write(&key, "key").unwrap();
    eventually("the listener took the address", || answers(port)).await;
}

#[test_id(tg8sgbt)]
#[tokio::test]
async fn a_key_that_is_a_link_is_seen_when_what_it_points_at_is_written() {
    let port = free_port();
    let dir = testkit::TempDir::new("submission-link");
    std::fs::create_dir(dir.path().join("archive")).unwrap();
    let key = dir.path().join("key.pem");
    std::os::unix::fs::symlink("archive/key1.pem", &key).unwrap();
    let (_scheduler, _program, _) = dormant_for_want_of(&key, port).await;
    std::fs::write(dir.path().join("archive/key1.pem"), "key").unwrap();
    eventually("the listener took the address", || answers(port)).await;
}

#[test_id(tnwkuem)]
#[tokio::test]
async fn a_dormant_program_given_no_write_reads_its_config_no_second_time() {
    let port = free_port();
    let dir = testkit::TempDir::new("submission-quiet");
    let (_scheduler, _program, reads) =
        dormant_for_want_of(&dir.path().join("key.pem"), port).await;
    a_day_passes().await;
    assert_eq!(reads.load(Ordering::SeqCst), 1);
}

#[test_id(t4lzf0i)]
#[tokio::test]
async fn a_bind_that_fails_is_answered_with_its_error_and_tried_again_until_the_address_is_free() {
    let blocker = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = blocker.local_addr().unwrap().port();
    let (mut scheduler, _) = serving(move || Round {
        config: Ok(Some(config(port))),
        delivery: None,
    });
    let why = scheduler.ask(LISTEN, "").await.unwrap_err();
    assert!(
        why.contains("bind") && why.contains(&port.to_string()),
        "{why}"
    );
    drop(blocker);
    eventually("the listener took the freed address", || {
        std::net::TcpStream::connect(("127.0.0.1", port)).is_ok()
    })
    .await;
}

#[test_id(to3l8dn)]
#[cfg_attr(
    not(target_os = "linux"),
    ignore = "without netlink no closed socket is reported and the listener looks again on a timer"
)]
#[tokio::test]
async fn a_held_port_is_bound_again_when_its_holder_is_destroyed_and_not_before() {
    takes_the_port_once_freed(std::net::TcpListener::bind("127.0.0.1:0").unwrap()).await;
}

#[test_id(totf1kn)]
#[cfg_attr(
    not(target_os = "linux"),
    ignore = "without netlink no closed socket is reported and the listener looks again on a timer"
)]
#[tokio::test]
async fn an_ipv4_port_held_by_a_dual_stack_listener_is_bound_again_when_that_is_destroyed() {
    takes_the_port_once_freed(std::net::TcpListener::bind("[::]:0").unwrap()).await;
}

#[test_id(tzf2pdu)]
#[cfg_attr(
    not(target_os = "linux"),
    ignore = "without netlink no closed socket is reported and the listener looks again on a timer"
)]
#[tokio::test]
async fn a_socket_destroyed_on_another_port_leaves_the_program_waiting() {
    let blocker = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = blocker.local_addr().unwrap().port();
    let (host, mut heard) = Watched::new();
    let binds = host.binds.clone();
    let read = move || Round {
        config: Ok(Some(config(port))),
        delivery: None,
    };
    let (mut scheduler, _program) = served(read, vec![], Arc::new(host));
    scheduler.ask(LISTEN, "").await.unwrap_err();
    let other = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let gone = other.local_addr().unwrap();
    drop(other);
    while heard.recv().await.expect("a report") != Report::Destroyed(gone) {}
    assert_eq!(binds.load(Ordering::SeqCst), 1);
}

#[test_id(tnqljje)]
#[tokio::test]
async fn an_absent_address_is_bound_again_when_that_address_is_added_and_for_no_other() {
    let (mut host, mut heard) = Watched::new();
    let (bound_tx, mut bound) = mpsc::unbounded_channel();
    host.bound = Some(bound_tx);
    let (binds, absent, added) = (host.binds.clone(), host.absent.clone(), host.added.clone());
    absent.store(true, Ordering::SeqCst);
    let read = move || Round {
        config: Ok(Some(config(0))),
        delivery: None,
    };
    let (mut scheduler, _program) = served(read, vec![], Arc::new(host));
    let why = scheduler.ask(LISTEN, "").await.unwrap_err();
    assert!(why.contains("bind"), "{why}");
    let other: IpAddr = "192.0.2.9".parse().unwrap();
    added.send(Report::Added(other)).unwrap();
    assert_eq!(heard.recv().await, Some(Report::Added(other)));
    a_day_passes().await;
    assert_eq!(binds.load(Ordering::SeqCst), 1);
    absent.store(false, Ordering::SeqCst);
    added.send(Report::Added(config(0).addr)).unwrap();
    let at = bound
        .recv()
        .await
        .expect("the listener took the added address");
    assert_eq!(at.ip(), config(0).addr);
    assert!(answers(at.port()));
    assert_eq!(binds.load(Ordering::SeqCst), 2);
}

/// A program told to listen on a port that is taken, its sockets listed as `held`.
async fn deaf_to_a_port_listed_as(
    held: &[Held],
) -> (Scheduler, Program, Arc<AtomicUsize>, Arc<AtomicBool>, u16) {
    let port = free_port();
    let (mut host, _heard) = Watched::new();
    let at = SocketAddr::new(config(port).addr, port);
    host.listed = Some(held.iter().map(|&held| Holder { at, held }).collect());
    let (binds, taken) = (host.binds.clone(), host.taken.clone());
    taken.store(true, Ordering::SeqCst);
    let read = move || Round {
        config: Ok(Some(config(port))),
        delivery: None,
    };
    let (mut scheduler, program) = served(read, vec![], Arc::new(host));
    scheduler.ask(LISTEN, "").await.unwrap_err();
    (scheduler, program, binds, taken, port)
}

#[test_id(t1tm4cl)]
#[cfg_attr(
    not(target_os = "linux"),
    ignore = "without netlink no closed socket is reported and the listener looks again on a timer"
)]
#[tokio::test]
async fn a_port_held_only_by_expiring_sockets_is_bound_when_they_expire_and_not_before() {
    let left = Duration::from_secs(30);
    let (_scheduler, _program, binds, taken, port) =
        deaf_to_a_port_listed_as(&[Held::Expiring(left)]).await;
    tokio::time::pause();
    tokio::time::sleep(left).await; // clock-safe: virtual, the runtime is paused
    assert_eq!(binds.load(Ordering::SeqCst), 1);
    taken.store(false, Ordering::SeqCst);
    tokio::time::sleep(LAPSE_SLACK + Duration::from_secs(1)).await; // clock-safe: virtual, the runtime is paused
    tokio::time::resume();
    eventually("the listener took the expired address", || answers(port)).await;
    assert_eq!(binds.load(Ordering::SeqCst), 2);
}

#[test_id(t21g9fz)]
#[cfg_attr(
    not(target_os = "linux"),
    ignore = "without netlink no closed socket is reported and the listener looks again on a timer"
)]
#[tokio::test]
async fn expiring_sockets_beside_a_live_listener_leave_the_program_waiting_for_its_destruction() {
    let (_scheduler, _program, binds, _, _) = deaf_to_a_port_listed_as(&[
        Held::Listening { v6only: false },
        Held::Expiring(Duration::from_secs(30)),
    ])
    .await;
    a_day_passes().await;
    assert_eq!(binds.load(Ordering::SeqCst), 1);
}

/// The listing against the kernel's own bytes: a port whose holder closed first and is gone.
#[test_id(t7w8pan)]
#[cfg_attr(
    not(target_os = "linux"),
    ignore = "without netlink no closed socket is reported and the listener looks again on a timer"
)]
#[tokio::test]
async fn the_kernel_lists_the_expiring_socket_that_still_holds_a_port() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let at = listener.local_addr().unwrap();
    assert!(Kernel.holders().unwrap().contains(&Holder {
        at,
        held: Held::Listening { v6only: false }
    }));
    // std sets SO_REUSEADDR on a listener, which lets the next bind pass an expiring socket.
    let off: libc::c_int = 0;
    // SAFETY: the option value is one c_int and its length says so.
    let set = unsafe {
        libc::setsockopt(
            std::os::fd::AsRawFd::as_raw_fd(&listener),
            libc::SOL_SOCKET,
            libc::SO_REUSEADDR,
            (&off as *const libc::c_int).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    assert_eq!(set, 0);
    let expiring = || {
        let listed = Kernel.holders().unwrap();
        let ours: Vec<_> = listed.into_iter().filter(|h| h.at == at).collect();
        ours.iter()
            .filter(|h| !matches!(h.held, Held::Listening { .. }))
            .map(|h| h.held)
            .collect::<Vec<_>>()
    };
    let mut gone = Kernel.destroyed_sockets().unwrap();
    let mut client = std::net::TcpStream::connect(at).unwrap();
    drop(listener.accept().unwrap());
    assert_eq!(std::io::Read::read(&mut client, &mut [0]).unwrap(), 0);
    // Reported once the closed end is left as only its timer, the peer still open.
    while gone.next().await.unwrap() != Report::Destroyed(at) {}
    let waiting = expiring();
    assert!(matches!(waiting[..], [Held::Expiring(_)]), "{waiting:?}");
    drop(client);
    drop(listener);
    assert!(held(at.port()), "the closed connection holds the port");
    let ours = expiring();
    assert!(
        matches!(ours[..], [Held::Expiring(left)]
            if !left.is_zero() && left <= Duration::from_secs(60)),
        "{ours:?}"
    );
}

#[test_id(tvy9sly)]
#[cfg_attr(
    not(target_os = "linux"),
    ignore = "without netlink no closed socket is reported and the listener looks again on a timer"
)]
#[tokio::test]
async fn the_kernel_says_which_listeners_leave_ipv4_alone() {
    let on: libc::c_int = 1;
    // SAFETY: socket() returns a new descriptor that nothing else owns; the option value is one
    // c_int and its length says so.
    let socket = unsafe {
        let raw = libc::socket(libc::AF_INET6, libc::SOCK_STREAM, 0);
        assert!(raw >= 0);
        let socket = <std::net::TcpListener as std::os::fd::FromRawFd>::from_raw_fd(raw);
        let set = libc::setsockopt(
            raw,
            libc::IPPROTO_IPV6,
            libc::IPV6_V6ONLY,
            (&on as *const libc::c_int).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        );
        assert_eq!((set, libc::listen(raw, 1)), (0, 0));
        socket
    };
    let at = socket.local_addr().unwrap();
    assert!(Kernel.holders().unwrap().contains(&Holder {
        at,
        held: Held::Listening { v6only: true }
    }));
}

#[test_id(t7da303)]
#[tokio::test]
async fn a_deaf_program_listens_when_a_write_moves_it_off_the_held_port() {
    let blocker = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let (taken, free) = (blocker.local_addr().unwrap().port(), free_port());
    let dir = testkit::TempDir::new("submission-moved");
    let written = dir.path().join("settings");
    let file = written.clone();
    let read = move || Round {
        config: Ok(Some(config(if file.exists() { free } else { taken }))),
        delivery: None,
    };
    let (mut scheduler, _program) = served(read, vec![written.clone()], Arc::new(Kernel));
    scheduler.ask(LISTEN, "").await.unwrap_err();
    std::fs::write(&written, "").unwrap();
    eventually("the listener took the other port", || answers(free)).await;
}

#[test_id(t5ua4fw)]
#[tokio::test]
async fn a_kernel_report_that_cannot_be_subscribed_to_is_named_in_the_answer() {
    let blocker = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = blocker.local_addr().unwrap().port();
    let (mut host, _heard) = Watched::new();
    host.refuses_sockets = true;
    let read = move || Round {
        config: Ok(Some(config(port))),
        delivery: None,
    };
    let (mut scheduler, _program) = served(read, vec![], Arc::new(host));
    let why = scheduler.ask(LISTEN, "").await.unwrap_err();
    assert!(
        why.contains("cannot watch destroyed sockets: no netlink here"),
        "{why}"
    );
    assert!(
        why.contains("cannot list the sockets on the address: no netlink here"),
        "{why}"
    );
}

#[test_id(tsmg31h)]
#[tokio::test]
async fn a_file_that_cannot_be_watched_is_named_in_the_answer() {
    use std::os::unix::fs::PermissionsExt;
    let dir = testkit::TempDir::new("submission-locked");
    let locked = dir.path().join("locked");
    std::fs::create_dir(&locked).unwrap();
    let mode = |m| std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(m)).unwrap();
    mode(0o000);
    let read = || Round {
        config: Ok(None),
        delivery: None,
    };
    let file = locked.join("settings");
    let (mut scheduler, _program) = served(read, vec![file.clone()], Arc::new(Kernel));
    let said = scheduler.ask(LISTEN, "").await.unwrap();
    mode(0o700);
    assert!(
        said.contains(&format!("cannot watch {}", file.display())),
        "{said}"
    );
}

#[test_id(toi5n2z)]
#[tokio::test]
async fn a_reload_of_a_source_this_program_does_not_hold_is_refused_naming_it() {
    let (mut scheduler, _) = serving(|| Round {
        config: Ok(None),
        delivery: None,
    });
    let why = scheduler.ask(RELOAD, "mail.arrived").await.unwrap_err();
    assert!(why.contains("mail.arrived"), "{why}");
}

#[test_id(tey3k11)]
#[tokio::test]
async fn the_program_ends_when_the_schedulers_end_of_the_socket_closes() {
    let (scheduler, program) = serving(|| Round {
        config: Ok(None),
        delivery: None,
    });
    drop(scheduler);
    assert!(program.await.unwrap().is_ok());
}

#[test_id(tav1fpb)]
#[tokio::test]
async fn the_word_that_an_event_was_journaled_is_heard_while_a_message_waits_unanswered() {
    let (ours, theirs) = UnixStream::pair().unwrap();
    let (from, to) = theirs.into_split();
    let link = Arc::new(Link::new(to, FAST.io));
    let (requests, mut unanswered) = mpsc::unbounded_channel();
    tokio::spawn(read_lines(from, link.clone(), requests));
    let (read, mut write) = ours.into_split();
    let held = Request {
        id: 1,
        fact: LISTEN.into(),
        input: String::new(),
        now_ms: 0,
        deadline_ms: 5_000,
        because: None,
    };
    let line = serde_json::to_string(&held).unwrap();
    write
        .write_all(format!("{line}\n").as_bytes())
        .await
        .unwrap();
    let publishing = tokio::spawn({
        let link = link.clone();
        async move {
            link.publish(
                "submission/<m>",
                "submission",
                runtime::event::EventKind::new("submission.accepted", "{}"),
                true,
                Duration::from_secs(5),
            )
            .await
        }
    });
    let mut lines = BufReader::new(read).lines();
    let said = lines.next_line().await.unwrap().expect("the event line");
    let published: serde_json::Value = serde_json::from_str(&said).unwrap();
    let event = published["published"]["event"].as_u64().unwrap();
    let journaled = serde_json::to_string(&Journaled { event, err: None }).unwrap();
    write
        .write_all(format!("{journaled}\n").as_bytes())
        .await
        .unwrap();
    assert_eq!(publishing.await.unwrap(), Ok(()));
    assert_eq!(unanswered.recv().await.map(|r| r.id), Some(1));
}
