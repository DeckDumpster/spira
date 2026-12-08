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
            .is_some_and(|l| l.forwarding == now.forwarding)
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
}

impl Funnel {
    pub fn configured(cfg: &dyn Fn(&str) -> Result<String, String>) -> Result<Self, String> {
        let hook = cfg("SPIRA_FORGE_HOOK_PORT")?;
        let secret = cfg("SPIRA_FORGE_HOOK_SECRET_FILE")?;
        let socket = cfg("SPIRA_TAILSCALE_SOCKET")?;
        let io = cfg("SPIRA_FORGE_HOOK_IO_SECS")?
            .trim()
            .parse::<u64>()
            .map_err(|_| "SPIRA_FORGE_HOOK_IO_SECS: not a number".to_string())?
            .max(1);
        let hook_port = hook.trim().parse::<u16>().unwrap_or(0);
        let live = hook_port != 0 && !secret.trim().is_empty();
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
                return tx.closed().await;
            };
            let watch = super::watch::platform().ok();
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
                why: String::new(),
            },
            Err(gap) => FunnelState {
                forwarding: false,
                why: gap.to_string(),
            },
        },
        Ok(Err(e)) => FunnelState {
            forwarding: false,
            why: format!("tailscaled's state cannot be read: {e}"),
        },
        Err(_) => FunnelState {
            forwarding: false,
            why: "tailscaled's state was not read within its deadline".into(),
        },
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
        mut watch: Option<Box<dyn Watch>>,
    ) -> Self {
        let mut unwatched = watch
            .is_none()
            .then(|| "this host has no directory watch".to_string());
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
                    why: format!("tailscaled's return cannot be heard: {why}"),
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
                            why: format!("tailscaled's notification stream ended: {why}"),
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
                        why: format!("tailscaled is not running: {e}"),
                    }
                }
                Err(_) => {
                    self.parked = true;
                    FunnelState {
                        forwarding: false,
                        why: "tailscaled did not answer within its deadline".into(),
                    }
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::UnixListener;
    use tokio::time::timeout;

    use super::*;

    const WAIT: Duration = Duration::from_secs(30);

    struct Script(Vec<FunnelState>);

    impl Tailnet for Script {
        fn heard(&mut self) -> Heard<'_> {
            Box::pin(async move {
                if self.0.is_empty() {
                    std::future::pending().await
                }
                self.0.remove(0)
            })
        }
    }

    fn state(forwarding: bool) -> FunnelState {
        FunnelState {
            forwarding,
            why: if forwarding {
                String::new()
            } else {
                "down".into()
            },
        }
    }

    #[test_id(tfoqw28)]
    #[tokio::test]
    async fn only_a_change_of_judgement_is_submitted_and_the_first_is_always_said() {
        let (tx, mut rx) = mpsc::channel(8);
        let told = tokio::spawn(follow(
            Script([false, false, true, true, false].map(state).to_vec()),
            tx,
        ));
        let mut said = vec![];
        for _ in 0..3 {
            said.push(timeout(WAIT, rx.recv()).await.unwrap().unwrap().kind.body);
        }
        assert_eq!(
            said.iter()
                .map(|b| FunnelState::parse(b).unwrap().forwarding)
                .collect::<Vec<_>>(),
            [false, true, false]
        );
        drop(rx);
        timeout(WAIT, told).await.unwrap().unwrap();
    }

    /// A tailscaled that answers status and serve-config from the test's values and holds the notification stream open.
    struct FakeTailscaled {
        status: Arc<Mutex<Value>>,
        serve: Arc<Mutex<Value>>,
        notify: mpsc::UnboundedSender<()>,
        stop: tokio::sync::watch::Sender<bool>,
    }

    fn fake_tailscaled(socket: &Path) -> FakeTailscaled {
        let listener = UnixListener::bind(socket).unwrap();
        let status = Arc::new(Mutex::new(
            json!({"BackendState": "Running", "Self": {"DNSName": "box.tail.ts.net.", "CapMap": {"funnel": null}}}),
        ));
        let serve = Arc::new(Mutex::new(
            json!({"TCP": {"8443": {"HTTPS": true}}, "AllowFunnel": {"box.tail.ts.net:8443": true}, "Web": {"box.tail.ts.net:8443": {"Handlers": {"/github": {"Proxy": "http://127.0.0.1:9123/github"}}}}}),
        )); // not a path: a serve-config handler key
        let (notify, notified) = mpsc::unbounded_channel::<()>();
        let (stop, stopped) = tokio::sync::watch::channel(false);
        let (s, v) = (status.clone(), serve.clone());
        let notified = Arc::new(tokio::sync::Mutex::new(notified));
        tokio::spawn(async move {
            let mut stopped_accept = stopped.clone();
            loop {
                let mut conn = tokio::select! {
                    c = listener.accept() => c.unwrap().0,
                    _ = stopped_accept.changed() => return,
                };
                let (s, v, notified, mut stopped) =
                    (s.clone(), v.clone(), notified.clone(), stopped.clone());
                tokio::spawn(async move {
                    let mut head = vec![0u8; 2048];
                    let n = conn.read(&mut head).await.unwrap();
                    let head = String::from_utf8_lossy(&head[..n]).to_string();
                    let path = head.split_whitespace().nth(1).unwrap_or("").to_string();
                    if path.starts_with("/localapi/v0/watch-ipn-bus") {
                        // not a path: a LocalAPI route
                        conn.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n").await.unwrap();
                        let message = b"{\"State\":6}\n";
                        let chunk = format!(
                            "{:x}\r\n{}\r\n",
                            message.len(),
                            String::from_utf8_lossy(message)
                        );
                        conn.write_all(chunk.as_bytes()).await.unwrap();
                        loop {
                            tokio::select! {
                                got = async { notified.lock().await.recv().await } => {
                                    if got.is_none() { return }
                                    conn.write_all(chunk.as_bytes()).await.unwrap();
                                }
                                _ = stopped.changed() => return,
                            }
                        }
                    }
                    let body = if path.ends_with("/status") {
                        s.lock().unwrap().to_string()
                    } else {
                        v.lock().unwrap().to_string()
                    }; // not a path: a LocalAPI route
                    conn.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
                });
            }
        });
        FakeTailscaled {
            status,
            serve,
            notify,
            stop,
        }
    }

    async fn next(api: &mut LocalApi) -> FunnelState {
        timeout(WAIT, api.heard())
            .await
            .expect("tailscaled said something")
    }

    #[test_id(tswj15q)]
    #[tokio::test]
    async fn the_local_api_judges_on_each_notification_and_names_a_tailscaled_that_goes_away_and_returns(
    ) {
        let dir = testkit::TempDir::new("funnel-localapi");
        let socket = dir.path().join("tailscaled.sock");
        let watch = crate::sources::watch::platform().ok();
        let mut api = LocalApi::new(socket.clone(), 8443, 9123, Duration::from_secs(10), watch);
        let absent = next(&mut api).await;
        assert!(
            !absent.forwarding && absent.why.contains("tailscaled is not running"),
            "{absent:?}"
        );

        let fake = fake_tailscaled(&socket);
        let up = next(&mut api).await;
        assert!(up.forwarding, "{up:?}");

        fake.serve
            .lock()
            .unwrap()
            .as_object_mut()
            .unwrap()
            .remove("AllowFunnel");
        fake.notify.send(()).unwrap();
        let mut off = next(&mut api).await;
        while off.forwarding {
            off = next(&mut api).await;
        }
        assert!(off.why.contains("Funnel is not enabled"), "{off:?}");

        fake.status.lock().unwrap()["BackendState"] = json!("Stopped");
        fake.notify.send(()).unwrap();
        let stopped = next(&mut api).await;
        assert!(
            !stopped.forwarding && stopped.why.contains("Stopped"),
            "{stopped:?}"
        );

        fake.stop.send(true).unwrap();
        let mut ended = next(&mut api).await;
        while !ended.why.contains("notification stream ended") {
            assert!(!ended.forwarding, "{ended:?}");
            ended = next(&mut api).await;
        }
    }

    #[test_id(tx0rqe3)]
    #[tokio::test]
    async fn a_host_that_cannot_watch_the_socket_directory_says_so_once_and_the_condition_stays_raised(
    ) {
        let dir = testkit::TempDir::new("funnel-unwatched");
        let mut api = LocalApi::new(
            dir.path().join("tailscaled.sock"),
            8443,
            9123,
            Duration::from_secs(10),
            None,
        );
        let absent = next(&mut api).await;
        assert!(
            absent.why.contains("tailscaled is not running"),
            "{absent:?}"
        );
        let deaf = next(&mut api).await;
        assert!(
            !deaf.forwarding && deaf.why.contains("cannot be heard"),
            "{deaf:?}"
        );
        assert!(
            timeout(Duration::from_millis(200), api.heard())
                .await
                .is_err(),
            "nothing more is said"
        );
    }
}
