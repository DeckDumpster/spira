//! The `funnel.state` source: follows `tailscaled`'s own state notifications (its LocalAPI
//! `watch-ipn-bus` stream) and submits, as a memory-only event, whether Funnel forwards `/github`
//! to the `forge.changed` listener. It judges on the stream's first message and on each message after,
//! says only when the judgement changes, and reads nothing on a timer. While `tailscaled` is away the
//! source waits on the socket's directory for the socket to come back.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::time::Duration;

use bytes::{Buf, Bytes};
use http_body_util::{BodyExt, Empty};
use hyper::body::Incoming;
use runtime::host::Submit;
use runtime::sources::{Running, Source};
use runtime::{FunnelState, FUNNEL_STREAM};
use serde_json::Value;
use spira_config::funnel::judge;
use tokio::net::UnixStream;
use tokio::sync::mpsc;

use super::watch::Watch;

pub const NAME: &str = "funnel.state";
pub const KEYS: &[&str] = &[
    "SPIRA_TAILSCALE",
    "SPIRA_TAILSCALE_SOCKET",
    "SPIRA_FORGE_HOOK_FUNNEL_PORT",
    "SPIRA_FORGE_HOOK_PORT",
    "SPIRA_FORGE_HOOK_SECRET_FILE",
    "SPIRA_FORGE_HOOK_IO_SECS",
];

/// `NotifyInitialState` and `NotifyNoPrivateKeys`: a first message at once, and no keys in any.
const BUS_MASK: u8 = 2 | 16;
const LOCAL_HOST: &str = "local-tailscaled.sock";
const MAX_BODY: usize = 8 << 20;

type Heard<'a> = Pin<Box<dyn Future<Output = FunnelState> + Send + 'a>>;

/// What `tailscaled` says, as the judgement of Funnel it comes to.
pub trait Tailnet: Send {
    /// Resolves with the judgement after the next thing `tailscaled` says, or after it goes away or returns. It may repeat the last.
    fn heard(&mut self) -> Heard<'_>;
}

/// Submits each change of judgement from `tailnet` until `tx` closes.
pub async fn follow(mut tailnet: impl Tailnet, tx: mpsc::Sender<Submit>) {
    let mut last: Option<FunnelState> = None;
    let mut said = 0u64;
    loop {
        let now = tokio::select! {
            _ = tx.closed() => return,
            now = tailnet.heard() => now,
        };
        if last
            .as_ref()
            .is_some_and(|l| (l.forwarding, l.unknown) == (now.forwarding, now.unknown))
        {
            continue;
        }
        said += 1;
        let submit = Submit::new(
            &format!("{FUNNEL_STREAM}/{said}"),
            FUNNEL_STREAM,
            now.kind(),
        );
        if tx.send(submit).await.is_err() {
            return;
        }
        last = Some(now);
    }
}

pub struct Funnel {
    /// `None`: not configured, and the source parks.
    pub socket: Option<PathBuf>,
    pub funnel_port: u16,
    pub hook_port: u16,
    pub io: Duration,
    /// `spira_config::funnel::dormancy`'s line, empty when it has none.
    pub dormant: String,
}

impl Funnel {
    pub fn configured(
        cfg: &dyn Fn(&str) -> Result<String, String>,
        github_registered: bool,
    ) -> Result<Self, String> {
        let tailscale = spira_config::funnel::tailscale_on(&cfg("SPIRA_TAILSCALE")?)?;
        let hook = cfg("SPIRA_FORGE_HOOK_PORT")?;
        let secret = cfg("SPIRA_FORGE_HOOK_SECRET_FILE")?;
        let socket = cfg("SPIRA_TAILSCALE_SOCKET")?;
        let io = cfg("SPIRA_FORGE_HOOK_IO_SECS")?
            .trim()
            .parse::<u64>()
            .map_err(|_| "SPIRA_FORGE_HOOK_IO_SECS: not a number".to_string())?
            .max(1);
        let hook_port = hook.trim().parse::<u16>().unwrap_or(0);
        let live = tailscale && hook_port != 0 && !secret.trim().is_empty();
        if live && socket.trim().is_empty() {
            return Err(
                "SPIRA_TAILSCALE_SOCKET is empty while the forge.changed listener is configured"
                    .into(),
            );
        }
        let funnel_port = if live {
            cfg("SPIRA_FORGE_HOOK_FUNNEL_PORT")?
                .trim()
                .parse::<u16>()
                .map_err(|_| "SPIRA_FORGE_HOOK_FUNNEL_PORT: not a port".to_string())?
        } else {
            0
        };
        Ok(Funnel {
            socket: live.then(|| PathBuf::from(socket.trim())),
            funnel_port,
            hook_port,
            io: Duration::from_secs(io),
            dormant: spira_config::funnel::dormancy(cfg, github_registered)?.unwrap_or_default(),
        })
    }
}

impl Source for Funnel {
    fn name(&self) -> &str {
        NAME
    }

    fn run(self: Box<Self>, tx: mpsc::Sender<Submit>) -> Running {
        Box::pin(async move {
            let Some(socket) = self.socket.clone() else {
                // Said at every start, so a condition held before a restart clears.
                let mut now = FunnelState::could_not_tell("");
                now.dormant = self.dormant;
                let submit = Submit::new(
                    &format!("{FUNNEL_STREAM}/listener"),
                    FUNNEL_STREAM,
                    now.kind(),
                );
                let _ = tx.send(submit).await;
                return tx.closed().await;
            };
            let watch = super::watch::platform();
            follow(
                LocalApi::new(socket, self.funnel_port, self.hook_port, self.io, watch),
                tx,
            )
            .await
        })
    }
}

/// The connection that carries a response, polled for its end once.
struct Conn {
    fut: Pin<Box<dyn Future<Output = Result<(), hyper::Error>> + Send>>,
    done: bool,
}

impl Conn {
    async fn closed(&mut self) -> Result<(), hyper::Error> {
        if self.done {
            std::future::pending().await
        }
        let r = (&mut self.fut).await;
        self.done = true;
        r
    }
}

/// The notification stream: the response body read as lines, and the connection that carries it.
struct Bus {
    body: Incoming,
    conn: Conn,
    buf: Vec<u8>,
}

impl Bus {
    /// Resolves at the next message, or with why the stream ended.
    async fn message(&mut self) -> Result<(), String> {
        loop {
            if let Some(end) = self.buf.iter().position(|b| *b == b'\n') {
                self.buf.drain(..=end);
                return Ok(());
            }
            let frame = tokio::select! {
                biased;
                f = self.body.frame() => f,
                c = self.conn.closed() => return Err(c.err().map_or_else(|| "the connection closed".into(), |e| e.to_string())),
            };
            match frame {
                None => return Err("the stream ended".into()),
                Some(Err(e)) => return Err(e.to_string()),
                Some(Ok(f)) => {
                    if let Ok(mut data) = f.into_data() {
                        self.buf
                            .extend_from_slice(&data.copy_to_bytes(data.remaining()));
                        if self.buf.len() > MAX_BODY {
                            return Err("a message past the size bound".into());
                        }
                    }
                }
            }
        }
    }
}

async fn request(socket: &Path, target: &str, io: Duration) -> Result<(Incoming, Conn), String> {
    let connecting = tokio::time::timeout(io, UnixStream::connect(socket)); // loop-safe: tokio's async socket, bounded by this timeout
    let stream = connecting
        .await
        .map_err(|_| format!("{}: no answer within the deadline", socket.display()))?
        .map_err(|e| format!("{}: {e}", socket.display()))?;
    let (mut sender, conn) = hyper::client::conn::http1::handshake::<_, Empty<Bytes>>(
        hyper_util::rt::TokioIo::new(stream),
    )
    .await
    .map_err(|e| e.to_string())?;
    let req = hyper::Request::get(target)
        .header(hyper::header::HOST, LOCAL_HOST)
        .body(Empty::<Bytes>::new())
        .map_err(|e| e.to_string())?;
    let mut conn = Conn {
        fut: Box::pin(conn),
        done: false,
    };
    let sent = sender.send_request(req);
    tokio::pin!(sent);
    let resp = tokio::select! {
        biased;
        r = &mut sent => r.map_err(|e| e.to_string())?,
        c = conn.closed() => match c {
            Err(e) => return Err(e.to_string()),
            Ok(()) => sent.await.map_err(|e| e.to_string())?,
        },
    };
    if !resp.status().is_success() {
        return Err(format!("{target}: status {}", resp.status()));
    }
    Ok((resp.into_body(), conn))
}

async fn get_json(socket: &Path, target: &str, io: Duration) -> Result<Value, String> {
    let (mut body, mut conn) = request(socket, target, io).await?;
    let mut all = Vec::new();
    loop {
        let frame = tokio::select! {
            biased;
            f = body.frame() => f,
            c = conn.closed() => match c {
                Err(e) => return Err(e.to_string()),
                Ok(()) => continue,
            },
        };
        match frame {
            None => break,
            Some(Err(e)) => return Err(e.to_string()),
            Some(Ok(f)) => {
                if let Ok(data) = f.into_data() {
                    all.extend_from_slice(&data);
                    if all.len() > MAX_BODY {
                        return Err(format!("{target}: answer past the size bound"));
                    }
                }
            }
        }
    }
    serde_json::from_slice(&all).map_err(|e| format!("{target}: {e}"))
}

async fn judged(socket: &Path, io: Duration, funnel_port: u16, hook_port: u16) -> FunnelState {
    let read = async {
        Ok::<_, String>((
            get_json(socket, "/localapi/v0/status", io).await?,
            get_json(socket, "/localapi/v0/serve-config", io).await?,
        ))
    }; // not a path: a LocalAPI route
    match tokio::time::timeout(io, read).await {
        Ok(Ok((status, serve))) => match judge(&status, &serve, funnel_port, hook_port) {
            Ok(()) => FunnelState {
                forwarding: true,
                unknown: false,
                why: String::new(),
                dormant: String::new(),
            },
            Err(gap) => FunnelState {
                forwarding: false,
                unknown: false,
                why: gap.to_string(),
                dormant: String::new(),
            },
        },
        Ok(Err(e)) => FunnelState {
            forwarding: false,
            unknown: false,
            why: format!("tailscaled's state cannot be read: {e}"),
            dormant: String::new(),
        },
        Err(_) => {
            FunnelState::could_not_tell("tailscaled's state was not read within its deadline")
        }
    }
}

pub struct LocalApi {
    socket: PathBuf,
    funnel_port: u16,
    hook_port: u16,
    io: Duration,
    watch: Option<Box<dyn Watch>>,
    /// Why the socket's directory cannot be watched, until it is said.
    unwatched: Option<String>,
    bus: Option<Bus>,
    /// A connection failed, so the next try waits for something to happen in the socket's directory.
    parked: bool,
}

impl LocalApi {
    pub fn new(
        socket: PathBuf,
        funnel_port: u16,
        hook_port: u16,
        io: Duration,
        watch: Result<Box<dyn Watch>, String>,
    ) -> Self {
        let (mut watch, mut unwatched) = match watch {
            Ok(watch) => (Some(watch), None),
            Err(why) => (None, Some(why)),
        };
        if let (Some(w), Some(dir)) = (watch.as_mut(), socket.parent()) {
            if let Err(e) = w.add_all(dir) {
                unwatched = Some(e);
                watch = None;
            }
        }
        LocalApi {
            socket,
            funnel_port,
            hook_port,
            io,
            watch,
            unwatched,
            bus: None,
            parked: false,
        }
    }

    fn judged(&self) -> impl Future<Output = FunnelState> + Send + 'static {
        let (socket, io, funnel_port, hook_port) = (
            self.socket.clone(),
            self.io,
            self.funnel_port,
            self.hook_port,
        );
        async move { judged(&socket, io, funnel_port, hook_port).await }
    }

    /// Resolves when something happens in the socket's directory. Without a watch it says why once, and then never.
    async fn away(&mut self) -> Option<FunnelState> {
        match self.watch.as_mut() {
            Some(w) => {
                let _ = w.changed().await;
                None
            }
            None => match self.unwatched.take() {
                Some(why) => Some(FunnelState {
                    forwarding: false,
                    unknown: false,
                    why: format!("tailscaled's return cannot be heard: {why}"),
                    dormant: String::new(),
                }),
                None => std::future::pending().await,
            },
        }
    }
}

impl Tailnet for LocalApi {
    fn heard(&mut self) -> Heard<'_> {
        Box::pin(async move {
            if let Some(bus) = self.bus.as_mut() {
                match bus.message().await {
                    Ok(()) => return self.judged().await,
                    Err(why) => {
                        self.bus = None;
                        self.parked = true;
                        return FunnelState {
                            forwarding: false,
                            unknown: false,
                            why: format!("tailscaled's notification stream ended: {why}"),
                            dormant: String::new(),
                        };
                    }
                }
            }
            if self.parked {
                if let Some(deaf) = self.away().await {
                    return deaf;
                }
            }
            let opened = tokio::time::timeout(
                self.io,
                request(
                    &self.socket,
                    &format!("/localapi/v0/watch-ipn-bus?mask={BUS_MASK}"),
                    self.io,
                ),
            )
            .await; // not a path: a LocalAPI route
            match opened {
                Ok(Ok((body, conn))) => {
                    self.bus = Some(Bus {
                        body,
                        conn,
                        buf: Vec::new(),
                    });
                    self.parked = false;
                    self.judged().await
                }
                Ok(Err(e)) => {
                    self.parked = true;
                    FunnelState {
                        forwarding: false,
                        unknown: false,
                        why: format!("tailscaled is not running: {e}"),
                        dormant: String::new(),
                    }
                }
                Err(_) => {
                    self.parked = true;
                    FunnelState::could_not_tell("tailscaled did not answer within its deadline")
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    struct Scripted(
        VecDeque<FunnelState>,
        Option<tokio::sync::oneshot::Sender<()>>,
    );

    impl Tailnet for Scripted {
        fn heard(&mut self) -> Heard<'_> {
            Box::pin(async move {
                match self.0.pop_front() {
                    Some(s) => s,
                    None => {
                        if let Some(done) = self.1.take() {
                            let _ = done.send(());
                        }
                        std::future::pending().await
                    }
                }
            })
        }
    }

    fn state(forwarding: bool, why: &str) -> FunnelState {
        FunnelState {
            forwarding,
            unknown: false,
            why: why.into(),
            dormant: String::new(),
        }
    }

    async fn submitted(script: Vec<FunnelState>) -> Vec<(String, FunnelState)> {
        let (tx, mut rx) = mpsc::channel(16);
        let (done, dry) = tokio::sync::oneshot::channel();
        let source = tokio::spawn(follow(Scripted(script.into(), Some(done)), tx));
        dry.await.unwrap();
        source.abort();
        let mut out = vec![];
        while let Ok(s) = rx.try_recv() {
            out.push((s.id, FunnelState::parse(&s.kind.body).unwrap()));
        }
        out
    }

    #[test_id(t911ty2)]
    #[tokio::test(start_paused = true)]
    async fn the_first_judgement_is_said_whatever_it_is() {
        let said = submitted(vec![state(false, "down")]).await;
        assert_eq!(said, [("funnel.state/1".to_string(), state(false, "down"))]);
    }

    #[test_id(tw3s7v5)]
    #[tokio::test(start_paused = true)]
    async fn a_repeated_judgement_is_not_said_again_even_if_its_reason_differs() {
        let said = submitted(vec![state(true, ""), state(true, ""), state(true, "x")]).await;
        assert_eq!(said.len(), 1);
    }

    #[test_id(tysp06m)]
    #[tokio::test(start_paused = true)]
    async fn a_change_of_judgement_is_said_with_the_next_number() {
        let said = submitted(vec![state(true, ""), state(false, "gone"), state(true, "")]).await;
        let ids: Vec<&str> = said.iter().map(|(i, _)| i.as_str()).collect();
        assert_eq!(ids, ["funnel.state/1", "funnel.state/2", "funnel.state/3"]);
        assert_eq!(said[1].1, state(false, "gone"));
    }

    /// A tailscaled that opens the notification stream (or never answers it) and answers nothing else.
    /// Paused time advances whenever the runtime idles, so after opening the stream it keeps the runtime
    /// busy until the client's next connection arrives: the deadline then runs on a read that gets no answer.
    fn silent_tailscaled(dir: &Path, opens_stream: bool) -> PathBuf {
        use std::sync::atomic::{AtomicBool, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let path = dir.join("tailscaled.sock");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        tokio::spawn(async move {
            let mut held = vec![];
            let next_connected = std::sync::Arc::new(AtomicBool::new(false));
            while let Ok((mut conn, _)) = listener.accept().await {
                next_connected.store(true, Ordering::SeqCst);
                let mut buf = [0u8; 1024];
                let n = conn.read(&mut buf).await.unwrap_or(0);
                if opens_stream && buf[..n].starts_with(b"GET /localapi/v0/watch-ipn-bus") {
                    next_connected.store(false, Ordering::SeqCst);
                    let head = "HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n3\r\n{}\n\r\n";
                    conn.write_all(head.as_bytes()).await.unwrap();
                    let seen = next_connected.clone();
                    tokio::spawn(async move {
                        while !seen.load(Ordering::SeqCst) {
                            tokio::task::yield_now().await;
                        }
                    });
                }
                held.push(conn);
            }
        });
        path
    }

    async fn heard_once(socket: PathBuf) -> FunnelState {
        let mut api = LocalApi::new(
            socket,
            8443,
            8123,
            Duration::from_secs(5),
            Err("unwatched".into()),
        );
        api.heard().await
    }

    #[test_id(tdh4q7x)]
    #[tokio::test(start_paused = true)]
    async fn a_status_read_that_never_answers_is_could_not_tell_not_funnel_off() {
        let dir = testkit::TempDir::new("funnel-read");
        let said = heard_once(silent_tailscaled(dir.path(), true)).await;
        assert_eq!(
            said,
            FunnelState::could_not_tell("tailscaled's state was not read within its deadline")
        );
    }

    #[test_id(t8m2wzc)]
    #[tokio::test(start_paused = true)]
    async fn a_stream_request_that_never_answers_is_could_not_tell_not_funnel_off() {
        let dir = testkit::TempDir::new("funnel-open");
        let said = heard_once(silent_tailscaled(dir.path(), false)).await;
        assert_eq!(
            said,
            FunnelState::could_not_tell("tailscaled did not answer within its deadline")
        );
    }

    #[test_id(tq9vn3e)]
    #[tokio::test(start_paused = true)]
    async fn a_could_not_tell_is_said_once_as_its_own_value_between_two_judgements() {
        let tell = || FunnelState::could_not_tell("slow");
        let said = submitted(vec![state(true, ""), tell(), tell(), state(true, "")]).await;
        let ids: Vec<&str> = said.iter().map(|(i, _)| i.as_str()).collect();
        assert_eq!(ids, ["funnel.state/1", "funnel.state/2", "funnel.state/3"]);
        assert!(said[1].1.unknown && !said[1].1.forwarding);
        let off = submitted(vec![state(false, "gone"), tell(), state(false, "gone")]).await;
        assert_eq!(off.len(), 3);
    }

    fn cfg(
        pairs: &'static [(&'static str, &'static str)],
    ) -> impl Fn(&str) -> Result<String, String> {
        move |k| {
            pairs
                .iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| v.to_string())
                .ok_or_else(|| format!("{k}: unset"))
        }
    }

    const LIVE: &[(&str, &str)] = &[
        ("SPIRA_TAILSCALE", "true"),
        ("SPIRA_FORGE_HOOK_PORT", "8123"),
        ("SPIRA_FORGE_HOOK_SECRET_FILE", "s"),
        ("SPIRA_TAILSCALE_SOCKET", " ts.sock "),
        ("SPIRA_FORGE_HOOK_IO_SECS", "7"),
        ("SPIRA_FORGE_HOOK_FUNNEL_PORT", "8443"),
    ];

    #[test_id(tpskfd4)]
    #[test]
    fn a_configured_listener_follows_the_socket_with_the_ports_and_io_bound_given() {
        let f = Funnel::configured(&cfg(LIVE), false).unwrap();
        assert_eq!(f.socket, Some(PathBuf::from("ts.sock")));
        assert_eq!(
            (f.funnel_port, f.hook_port, f.io),
            (8443, 8123, Duration::from_secs(7))
        );
    }

    #[test_id(t38xd81)]
    #[test]
    fn a_listener_with_no_hook_port_has_no_socket_and_no_funnel_port() {
        let f = Funnel::configured(
            &cfg(&[
                ("SPIRA_TAILSCALE", "true"),
                ("SPIRA_FORGE_HOOK_PORT", "0"),
                ("SPIRA_FORGE_HOOK_SECRET_FILE", "s"),
                ("SPIRA_TAILSCALE_SOCKET", "ts"),
                ("SPIRA_FORGE_HOOK_IO_SECS", "7"),
            ]),
            false,
        )
        .unwrap();
        assert_eq!((f.socket, f.funnel_port), (None, 0));
    }

    #[test_id(tvn8wkp)]
    #[test]
    fn a_listener_with_an_empty_socket_is_refused() {
        let e = Funnel::configured(
            &cfg(&[
                ("SPIRA_TAILSCALE", "true"),
                ("SPIRA_FORGE_HOOK_PORT", "8123"),
                ("SPIRA_FORGE_HOOK_SECRET_FILE", "s"),
                ("SPIRA_TAILSCALE_SOCKET", " "),
                ("SPIRA_FORGE_HOOK_IO_SECS", "7"),
            ]),
            false,
        )
        .err()
        .unwrap();
        assert!(e.contains("SPIRA_TAILSCALE_SOCKET"), "{e}");
    }

    #[test_id(tpy7is3)]
    #[test]
    fn a_listener_with_tailscale_off_needs_no_socket_and_follows_none() {
        let f = Funnel::configured(
            &cfg(&[
                ("SPIRA_TAILSCALE", "false"),
                ("SPIRA_FORGE_HOOK_PORT", "8123"),
                ("SPIRA_FORGE_HOOK_SECRET_FILE", "s"),
                ("SPIRA_TAILSCALE_SOCKET", ""),
                ("SPIRA_FORGE_HOOK_IO_SECS", "7"),
            ]),
            false,
        )
        .unwrap();
        assert_eq!((f.socket, f.funnel_port), (None, 0));
    }

    #[test_id(t2fhiwz)]
    #[test]
    fn an_unset_tailscale_switch_is_refused_by_name() {
        let e = Funnel::configured(
            &cfg(&[
                ("SPIRA_TAILSCALE", ""),
                ("SPIRA_FORGE_HOOK_PORT", "0"),
                ("SPIRA_FORGE_HOOK_SECRET_FILE", ""),
                ("SPIRA_TAILSCALE_SOCKET", ""),
                ("SPIRA_FORGE_HOOK_IO_SECS", "7"),
            ]),
            false,
        )
        .err()
        .unwrap();
        assert!(e.contains("SPIRA_TAILSCALE"), "{e}");
    }

    #[test_id(tr4zjp2)]
    #[test]
    fn an_io_bound_of_zero_is_held_to_one_second() {
        let f = Funnel::configured(
            &cfg(&[
                ("SPIRA_TAILSCALE", "true"),
                ("SPIRA_FORGE_HOOK_PORT", "0"),
                ("SPIRA_FORGE_HOOK_SECRET_FILE", ""),
                ("SPIRA_TAILSCALE_SOCKET", ""),
                ("SPIRA_FORGE_HOOK_IO_SECS", "0"),
            ]),
            false,
        )
        .unwrap();
        assert_eq!(f.io, Duration::from_secs(1));
    }

    #[test_id(tzcyegs)]
    #[test]
    fn an_io_bound_that_is_not_a_number_is_refused() {
        let e = Funnel::configured(
            &cfg(&[
                ("SPIRA_TAILSCALE", "true"),
                ("SPIRA_FORGE_HOOK_PORT", "0"),
                ("SPIRA_FORGE_HOOK_SECRET_FILE", ""),
                ("SPIRA_TAILSCALE_SOCKET", ""),
                ("SPIRA_FORGE_HOOK_IO_SECS", "soon"),
            ]),
            false,
        )
        .err()
        .unwrap();
        assert!(e.contains("not a number"), "{e}");
    }

    async fn said_at_start(f: Funnel) -> FunnelState {
        let (tx, mut rx) = mpsc::channel(1);
        let running = tokio::spawn(Box::new(f).run(tx));
        let said = rx.recv().await.unwrap();
        running.abort();
        FunnelState::parse(&said.kind.body).unwrap()
    }

    #[test_id(tvoe660)]
    #[tokio::test]
    async fn a_listener_left_dormant_says_so_at_start_only_when_deliveries_are_expected() {
        fn with(
            port: &'static str,
            secret: &'static str,
            app: &'static str,
        ) -> impl Fn(&str) -> Result<String, String> {
            move |k| {
                Ok(match k {
                    "SPIRA_TAILSCALE" => "false",
                    "SPIRA_FORGE_HOOK_PORT" => port,
                    "SPIRA_FORGE_HOOK_SECRET_FILE" => secret,
                    "SPIRA_GH_APP_ID" | "SPIRA_GH_APP_KEY" => app,
                    "SPIRA_FORGE_HOOK_IO_SECS" => "7",
                    _ => "",
                }
                .to_string())
            }
        }
        for (port, secret, app, registered, dormant) in [
            ("", "s", "1", true, "set spira.forge_hook_port"),
            ("8123", "", "1", true, "set spira.forge_hook_secret_file"),
            ("8123", "s", "1", true, ""),
            ("", "", "", true, ""),
            ("", "", "1", false, ""),
        ] {
            let f = Funnel::configured(&with(port, secret, app), registered).unwrap();
            let said = said_at_start(f).await;
            assert_eq!(said.dormant.is_empty(), dormant.is_empty(), "{said:?}");
            assert!(said.dormant.ends_with(dormant), "{said:?}");
        }
    }
}
