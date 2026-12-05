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
pub const KEYS: &[&str] = &["SPIRA_TAILSCALE_SOCKET", "SPIRA_FORGE_HOOK_FUNNEL_PORT", "SPIRA_FORGE_HOOK_PORT", "SPIRA_FORGE_HOOK_SECRET_FILE", "SPIRA_FORGE_HOOK_IO_SECS"];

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
        if last.as_ref().is_some_and(|l| l.forwarding == now.forwarding) {
            continue;
        }
        said += 1;
        let submit = Submit::new(&format!("{FUNNEL_STREAM}/{said}"), FUNNEL_STREAM, now.kind());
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
        let funnel_port = cfg("SPIRA_FORGE_HOOK_FUNNEL_PORT")?.trim().parse::<u16>().map_err(|_| "SPIRA_FORGE_HOOK_FUNNEL_PORT: not a port".to_string())?;
        let io = cfg("SPIRA_FORGE_HOOK_IO_SECS")?.trim().parse::<u64>().map_err(|_| "SPIRA_FORGE_HOOK_IO_SECS: not a number".to_string())?.max(1);
        let hook_port = hook.trim().parse::<u16>().unwrap_or(0);
        let live = hook_port != 0 && !secret.trim().is_empty() && !socket.trim().is_empty();
        Ok(Funnel { socket: live.then(|| PathBuf::from(socket.trim())), funnel_port, hook_port, io: Duration::from_secs(io) })
    }
}

impl Source for Funnel {
    fn name(&self) -> &str {
        NAME
    }

    fn run(self: Box<Self>, tx: mpsc::Sender<Submit>) -> Running {
        Box::pin(async move {
            let Some(socket) = self.socket.clone() else { return tx.closed().await };
            let watch = super::watch::platform().ok();
            follow(LocalApi::new(socket, self.funnel_port, self.hook_port, self.io, watch), tx).await
        })
    }
}

/// The notification stream: the response body read as lines, and the connection that carries it.
struct Bus {
    body: Incoming,
    conn: Pin<Box<dyn Future<Output = Result<(), hyper::Error>> + Send>>,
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
                f = self.body.frame() => f,
                c = &mut self.conn => return Err(c.err().map_or_else(|| "the connection closed".into(), |e| e.to_string())),
            };
            match frame {
                None => return Err("the stream ended".into()),
                Some(Err(e)) => return Err(e.to_string()),
                Some(Ok(f)) => {
                    if let Ok(mut data) = f.into_data() {
                        self.buf.extend_from_slice(&data.copy_to_bytes(data.remaining()));
                        if self.buf.len() > MAX_BODY {
                            return Err("a message past the size bound".into());
                        }
                    }
                }
            }
        }
    }
}

async fn request(socket: &Path, target: &str) -> Result<(Incoming, Pin<Box<dyn Future<Output = Result<(), hyper::Error>> + Send>>), String> {
    let stream = UnixStream::connect(socket).await.map_err(|e| format!("{}: {e}", socket.display()))?;
    let (mut sender, conn) = hyper::client::conn::http1::handshake::<_, Empty<Bytes>>(hyper_util::rt::TokioIo::new(stream)).await.map_err(|e| e.to_string())?;
    let req = hyper::Request::get(target).header(hyper::header::HOST, LOCAL_HOST).body(Empty::<Bytes>::new()).map_err(|e| e.to_string())?;
    let mut conn: Pin<Box<dyn Future<Output = Result<(), hyper::Error>> + Send>> = Box::pin(conn);
    let resp = tokio::select! {
        r = sender.send_request(req) => r.map_err(|e| e.to_string())?,
        c = &mut conn => return Err(c.err().map_or_else(|| "the connection closed".into(), |e| e.to_string())),
    };
    if !resp.status().is_success() {
        return Err(format!("{target}: status {}", resp.status()));
    }
    Ok((resp.into_body(), conn))
}

async fn get_json(socket: &Path, target: &str) -> Result<Value, String> {
    let (mut body, mut conn) = request(socket, target).await?;
    let mut all = Vec::new();
    loop {
        let frame = tokio::select! {
            f = body.frame() => f,
            _ = &mut conn => None,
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
    let read = async { Ok::<_, String>((get_json(socket, "/localapi/v0/status").await?, get_json(socket, "/localapi/v0/serve-config").await?)) };
    match tokio::time::timeout(io, read).await {
        Ok(Ok((status, serve))) => match judge(&status, &serve, funnel_port, hook_port) {
            Ok(()) => FunnelState { forwarding: true, why: String::new() },
            Err(gap) => FunnelState { forwarding: false, why: gap.to_string() },
        },
        Ok(Err(e)) => FunnelState { forwarding: false, why: format!("tailscaled's state cannot be read: {e}") },
        Err(_) => FunnelState { forwarding: false, why: "tailscaled's state was not read within its deadline".into() },
    }
}

pub struct LocalApi {
    socket: PathBuf,
    funnel_port: u16,
    hook_port: u16,
    io: Duration,
    watch: Option<Box<dyn Watch>>,
    bus: Option<Bus>,
    /// A connection failed, so the next try waits for something to happen in the socket's directory.
    parked: bool,
}

impl LocalApi {
    pub fn new(socket: PathBuf, funnel_port: u16, hook_port: u16, io: Duration, mut watch: Option<Box<dyn Watch>>) -> Self {
        if let (Some(w), Some(dir)) = (watch.as_mut(), socket.parent()) {
            if w.add_all(dir).is_err() {
                watch = None;
            }
        }
        LocalApi { socket, funnel_port, hook_port, io, watch, bus: None, parked: false }
    }

    fn judged(&self) -> impl Future<Output = FunnelState> + Send + 'static {
        let (socket, io, funnel_port, hook_port) = (self.socket.clone(), self.io, self.funnel_port, self.hook_port);
        async move { judged(&socket, io, funnel_port, hook_port).await }
    }

    async fn away(&mut self) {
        match self.watch.as_mut() {
            Some(w) => {
                let _ = w.changed().await;
            }
            None => std::future::pending().await,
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
                        return FunnelState { forwarding: false, why: format!("tailscaled's notification stream ended: {why}") };
                    }
                }
            }
            if self.parked {
                self.away().await;
            }
            let opened = tokio::time::timeout(self.io, request(&self.socket, &format!("/localapi/v0/watch-ipn-bus?mask={BUS_MASK}"))).await;
            match opened {
                Ok(Ok((body, conn))) => {
                    self.bus = Some(Bus { body, conn, buf: Vec::new() });
                    self.parked = false;
                    self.judged().await
                }
                Ok(Err(e)) => {
                    self.parked = true;
                    FunnelState { forwarding: false, why: format!("tailscaled is not running: {e}") }
                }
                Err(_) => {
                    self.parked = true;
                    FunnelState { forwarding: false, why: "tailscaled did not answer within its deadline".into() }
                }
            }
        })
    }
}
