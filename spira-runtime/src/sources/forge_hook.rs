//! The `forge.changed` source: an HTTP listener on a loopback port that takes GitHub App webhook
//! deliveries on `/github`, reduces each verified one to `{repository, kind, number}` and submits it
//! as one journaled event. A delivery is a wake, never a message: the rest of the payload is dropped.

use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::future::Future;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ring::hmac;
use runtime::host::Submit;
use runtime::sources::{on_pool, Running, Source};
use runtime::{ForgeChanged, ForgeKind, FORGE_STREAM};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio::time::timeout;

pub const NAME: &str = "forge.changed";
pub const ROUTE: &str = "github";
pub const KEYS: &[&str] = &["SPIRA_FORGE_HOOK_PORT", "SPIRA_FORGE_HOOK_MAX_BYTES", "SPIRA_FORGE_HOOK_IO_SECS", "SPIRA_FORGE_HOOK_MAX_CONNS", "SPIRA_FORGE_HOOK_SECRET_FILE"];

const HEAD_CAP: usize = 16 << 10;
const REMEMBERED: usize = 8192;
const LOOPBACK: [u8; 4] = [127, 0, 0, 1];

/// Why a request was refused or a delivery dropped: the label its count is kept under.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    Method,
    Path,
    TooLarge,
    Stalled,
    Malformed,
    Signature,
    Secret,
    Busy,
    Journal,
    Repository,
    Kind,
    Duplicate,
    Ping,
}

impl Reason {
    pub fn as_str(self) -> &'static str {
        match self {
            Reason::Method => "method",
            Reason::Path => "path",
            Reason::TooLarge => "too_large",
            Reason::Stalled => "stalled",
            Reason::Malformed => "malformed",
            Reason::Signature => "signature",
            Reason::Secret => "secret",
            Reason::Busy => "busy",
            Reason::Journal => "journal",
            Reason::Repository => "repository",
            Reason::Kind => "kind",
            Reason::Duplicate => "duplicate",
            Reason::Ping => "ping",
        }
    }

    fn status(self) -> u16 {
        match self {
            Reason::Method => 405,
            Reason::Path => 404,
            Reason::TooLarge => 413,
            Reason::Stalled => 408,
            Reason::Malformed => 400,
            Reason::Signature => 401,
            Reason::Busy => 503,
            Reason::Secret | Reason::Journal => 500,
            Reason::Repository | Reason::Kind | Reason::Duplicate | Reason::Ping => 200,
        }
    }
}

/// Refusals and drops, counted by reason.
#[derive(Default)]
pub struct Counts(Mutex<BTreeMap<&'static str, u64>>);

impl Counts {
    pub fn bump(&self, r: Reason) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()).entry(r.as_str()).or_default() += 1;
    }

    pub fn of(&self, r: Reason) -> u64 {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).get(r.as_str()).copied().unwrap_or(0)
    }
}

/// The signature GitHub sends over the raw body: `sha256=<hex>` of the HMAC-SHA256 under the secret.
pub fn verify_signature(secret: &[u8], header: Option<&str>, body: &[u8]) -> Result<(), Reason> {
    let hex = header.and_then(|h| h.trim().strip_prefix("sha256=")).ok_or(Reason::Signature)?;
    let sent = decode_hex(hex).ok_or(Reason::Signature)?;
    hmac::verify(&hmac::Key::new(hmac::HMAC_SHA256, secret), body, &sent).map_err(|_| Reason::Signature)
}

fn decode_hex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) || !s.is_ascii() {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}

/// What a verified delivery came to.
#[derive(Debug, PartialEq, Eq)]
pub enum Reduced {
    Change(ForgeChanged),
    Dropped(Reason),
}

/// The delivery of GitHub event `event` with raw `body`, reduced to the repository, the kind and the number.
pub fn reduce(event: &str, body: &[u8]) -> Result<Reduced, Reason> {
    if event == "ping" {
        return Ok(Reduced::Dropped(Reason::Ping));
    }
    let v: serde_json::Value = serde_json::from_slice(body).map_err(|_| Reason::Malformed)?;
    let (kind, number) = match event {
        "issues" => (ForgeKind::Issue, v["issue"]["number"].as_u64()),
        "pull_request" => (ForgeKind::PullRequest, v["pull_request"]["number"].as_u64().or_else(|| v["number"].as_u64())),
        "check_suite" if v["action"] == "completed" => (ForgeKind::Check, v["check_suite"]["pull_requests"].as_array().and_then(|p| p.first()).and_then(|p| p["number"].as_u64())),
        "push" => (ForgeKind::Push, None),
        _ => return Ok(Reduced::Dropped(Reason::Kind)),
    };
    if number.is_none() && matches!(kind, ForgeKind::Issue | ForgeKind::PullRequest) {
        return Err(Reason::Malformed);
    }
    let repository = v["repository"]["full_name"].as_str().filter(|r| !r.is_empty()).ok_or(Reason::Malformed)?.to_ascii_lowercase();
    Ok(Reduced::Change(ForgeChanged { repository, kind, number }))
}

/// Delivery ids met, newest last, bounded: a repeat is answered and submits nothing.
#[derive(Default)]
pub struct Dedupe {
    order: VecDeque<String>,
    seen: HashSet<String>,
    open: HashSet<String>,
}

impl Dedupe {
    pub fn from_ids(ids: impl IntoIterator<Item = String>) -> Self {
        let mut d = Dedupe::default();
        ids.into_iter().for_each(|id| d.remember(id));
        d
    }

    /// `true` for the first sight of `id`; it then counts as met until [`Dedupe::release`] or [`Dedupe::remember`].
    pub fn claim(&mut self, id: &str) -> bool {
        !self.seen.contains(id) && self.open.insert(id.to_string())
    }

    pub fn release(&mut self, id: &str) {
        self.open.remove(id);
    }

    pub fn remember(&mut self, id: String) {
        self.open.remove(&id);
        if self.seen.insert(id.clone()) {
            self.order.push_back(id);
            if self.order.len() > REMEMBERED {
                if let Some(old) = self.order.pop_front() {
                    self.seen.remove(&old);
                }
            }
        }
    }
}

/// The ids journaled so far, kept in a file so a restart still answers a repeat without submitting.
fn delivered_file(run_dir: &Path) -> PathBuf {
    run_dir.join("forge-hook").join("delivered")
}

fn load_delivered(run_dir: &Path) -> Dedupe {
    let text = std::fs::read_to_string(delivered_file(run_dir)).unwrap_or_default();
    Dedupe::from_ids(text.lines().map(str::to_string))
}

fn record_delivered(run_dir: &Path, id: &str) -> std::io::Result<()> {
    use std::io::Write;
    let file = delivered_file(run_dir);
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    writeln!(std::fs::OpenOptions::new().create(true).append(true).open(file)?, "{id}")
}

#[derive(Debug)]
struct Request {
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

struct Head {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    length: Option<usize>,
}

fn parse_head(text: &str) -> Result<Head, Reason> {
    let mut lines = text.split("\r\n");
    let mut first = lines.next().unwrap_or("").split(' ');
    let (method, path) = (first.next().unwrap_or(""), first.next().unwrap_or(""));
    if method.is_empty() || path.is_empty() {
        return Err(Reason::Malformed);
    }
    let headers: Vec<(String, String)> = lines.filter_map(|l| l.split_once(':')).map(|(k, v)| (k.trim().to_string(), v.trim().to_string())).collect();
    let length = headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("content-length")).map(|(_, v)| v.parse::<usize>().map_err(|_| Reason::Malformed)).transpose()?;
    if headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("transfer-encoding")) {
        return Err(Reason::Malformed);
    }
    Ok(Head { method: method.into(), path: path.split('?').next().unwrap_or("").into(), headers, length })
}

/// Reads one request, refusing by its head before any body is read.
async fn read_request(tcp: &mut TcpStream, max_bytes: usize) -> Result<Request, Reason> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    let split = loop {
        if let Some(at) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break at;
        }
        if buf.len() > HEAD_CAP {
            return Err(Reason::Malformed);
        }
        match tcp.read(&mut chunk).await {
            Ok(0) | Err(_) => return Err(Reason::Malformed),
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    };
    let head = parse_head(std::str::from_utf8(&buf[..split]).map_err(|_| Reason::Malformed)?)?;
    if head.method != "POST" {
        return Err(Reason::Method);
    }
    if head.path.strip_prefix('/') != Some(ROUTE) {
        return Err(Reason::Path);
    }
    let length = head.length.ok_or(Reason::Malformed)?;
    if length > max_bytes {
        return Err(Reason::TooLarge);
    }
    let mut body = buf.split_off(split + 4);
    while body.len() < length {
        match tcp.read(&mut chunk).await {
            Ok(0) | Err(_) => return Err(Reason::Malformed),
            Ok(n) => body.extend_from_slice(&chunk[..n]),
        }
    }
    body.truncate(length);
    Ok(Request { headers: head.headers, body })
}

/// What the source admits: the repositories the tasks read and the kinds some row declares.
#[derive(Clone, Debug, Default)]
pub struct Admit {
    pub repos: BTreeSet<String>,
    pub kinds: BTreeSet<ForgeKind>,
}

/// Every registered repository with a forge remote, and `SPIRA_GH_INTAKE_REPO`, as lowercase `owner/name` slugs. Reads git config: blocking.
pub fn repositories(cfg: &dyn Fn(&str) -> Result<String, String>) -> Result<BTreeSet<String>, String> {
    use gh_intake::ports::Repo;
    let home = spira_config::resolve::locate_home_for_process()?;
    let registry = spira_config::repos::Registry::from_env(std::env::vars().collect(), &home);
    let repo = gh_intake::real::RealRepo::over(home.to_string_lossy().into_owned(), registry);
    let mut slugs: BTreeSet<String> = repo.all_names().iter().filter_map(|n| repo.forge_slug(n)).map(|s| s.to_ascii_lowercase()).collect();
    let explicit = cfg("SPIRA_GH_INTAKE_REPO")?.trim().to_ascii_lowercase();
    if !explicit.is_empty() {
        slugs.insert(explicit);
    }
    Ok(slugs)
}

/// What a connection needs to answer a delivery.
struct Ctx {
    tx: mpsc::Sender<Submit>,
    secret_file: PathBuf,
    run_dir: PathBuf,
    repos: BTreeSet<String>,
    kinds: BTreeSet<ForgeKind>,
    max_bytes: usize,
    io: Duration,
    counts: Arc<Counts>,
    dedupe: Mutex<Dedupe>,
}

impl Ctx {
    fn ids(&self) -> std::sync::MutexGuard<'_, Dedupe> {
        self.dedupe.lock().unwrap_or_else(|e| e.into_inner())
    }

    async fn secret(&self) -> Result<Vec<u8>, Reason> {
        let file = self.secret_file.clone();
        let read = on_pool("forge hook secret", Arc::new(move || std::fs::read(&file).map(|b| b.trim_ascii().to_vec())));
        match read.await {
            Ok(Ok(s)) if !s.is_empty() => Ok(s),
            _ => Err(Reason::Secret),
        }
    }

    /// Answers one request: `Ok` when the delivery was handled (journaled, repeated or dropped), the refusal otherwise.
    async fn answer(&self, req: Request) -> Result<(), Reason> {
        let secret = self.secret().await?;
        verify_signature(&secret, req.header("x-hub-signature-256"), &req.body)?;
        let id = req.header("x-github-delivery").filter(|d| !d.is_empty() && d.len() <= 128 && !d.contains(['\n', '\r'])).ok_or(Reason::Malformed)?.to_string();
        let event = req.header("x-github-event").ok_or(Reason::Malformed)?.to_string();
        if !self.ids().claim(&id) {
            return Err(Reason::Duplicate);
        }
        let outcome = self.journal(&id, &event, &req.body).await;
        match outcome {
            Ok(()) => self.ids().remember(id),
            Err(_) => self.ids().release(&id),
        }
        outcome
    }

    async fn journal(&self, id: &str, event: &str, body: &[u8]) -> Result<(), Reason> {
        let change = match reduce(event, body)? {
            Reduced::Dropped(r) => return Err(r),
            Reduced::Change(c) => c,
        };
        if !self.repos.contains(&change.repository) {
            return Err(Reason::Repository);
        }
        if !self.kinds.contains(&change.kind) {
            return Err(Reason::Kind);
        }
        let (s, reply) = Submit::with_reply(&ForgeChanged::submit_id(id), FORGE_STREAM, change.kind());
        self.tx.send(s).await.map_err(|_| Reason::Journal)?;
        match timeout(self.io, reply).await {
            Ok(Ok(Ok(()))) => {}
            _ => return Err(Reason::Journal),
        }
        let (run, id) = (self.run_dir.clone(), id.to_string());
        let _ = on_pool("forge hook delivered", Arc::new(move || record_delivered(&run, &id))).await;
        Ok(())
    }
}

async fn respond(tcp: &mut TcpStream, status: u16, io: Duration) {
    let text = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        413 => "Payload Too Large",
        503 => "Service Unavailable",
        _ => "Internal Server Error",
    };
    let wrote = timeout(io, async {
        tcp.write_all(format!("HTTP/1.1 {status} {text}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await?;
        tcp.shutdown().await
    })
    .await;
    drop(wrote);
}

async fn connection(mut tcp: TcpStream, ctx: Arc<Ctx>) {
    let status = match timeout(ctx.io, read_request(&mut tcp, ctx.max_bytes)).await {
        Err(_) => {
            ctx.counts.bump(Reason::Stalled);
            Reason::Stalled.status()
        }
        Ok(Err(r)) => {
            ctx.counts.bump(r);
            r.status()
        }
        Ok(Ok(req)) => match ctx.answer(req).await {
            Ok(()) => 200,
            Err(r) => {
                ctx.counts.bump(r);
                r.status()
            }
        },
    };
    respond(&mut tcp, status, ctx.io).await;
}

pub struct ForgeHook {
    /// `None`: not configured, and the source parks.
    pub port: Option<u16>,
    pub secret_file: PathBuf,
    pub run_dir: PathBuf,
    pub repos: BTreeSet<String>,
    pub kinds: BTreeSet<ForgeKind>,
    pub max_bytes: usize,
    pub io: Duration,
    pub max_conns: usize,
    pub counts: Arc<Counts>,
}

impl ForgeHook {
    pub fn configured(cfg: &dyn Fn(&str) -> Result<String, String>, repos: BTreeSet<String>, kinds: BTreeSet<ForgeKind>) -> Result<Self, String> {
        let num = |k: &str| -> Result<u64, String> { cfg(k)?.trim().parse::<u64>().map_err(|_| format!("{k}: not a number")) };
        let port = match cfg("SPIRA_FORGE_HOOK_PORT")?.trim() {
            "" => None,
            p => Some(p.parse::<u16>().ok().filter(|p| *p > 1024).ok_or_else(|| format!("SPIRA_FORGE_HOOK_PORT: {p} is not a port above 1024"))?),
        };
        let secret_file = cfg("SPIRA_FORGE_HOOK_SECRET_FILE")?.trim().to_string();
        Ok(ForgeHook {
            port: port.filter(|_| !secret_file.is_empty()),
            secret_file: secret_file.into(),
            run_dir: PathBuf::from(cfg("SPIRA_RUN")?),
            repos,
            kinds,
            max_bytes: num("SPIRA_FORGE_HOOK_MAX_BYTES")? as usize,
            io: Duration::from_secs(num("SPIRA_FORGE_HOOK_IO_SECS")?.max(1)),
            max_conns: (num("SPIRA_FORGE_HOOK_MAX_CONNS")? as usize).max(1),
            counts: Arc::default(),
        })
    }

    fn ctx(&self, tx: mpsc::Sender<Submit>, dedupe: Dedupe) -> Arc<Ctx> {
        Arc::new(Ctx { tx, secret_file: self.secret_file.clone(), run_dir: self.run_dir.clone(), repos: self.repos.clone(), kinds: self.kinds.clone(), max_bytes: self.max_bytes, io: self.io, counts: self.counts.clone(), dedupe: Mutex::new(dedupe) })
    }

    async fn run(self, tx: mpsc::Sender<Submit>) {
        let Some(port) = self.port else { return tx.closed().await };
        let listener = match TcpListener::bind(SocketAddr::from((LOOPBACK, port))).await {
            Ok(l) => l,
            Err(e) => {
                let _ = on_pool("source", Arc::new(move || eprintln!("spira-runtime: source {NAME}: bind port {port}: {e}"))).await;
                return tx.closed().await;
            }
        };
        self.serve(listener, tx, std::future::pending()).await
    }

    /// Serves `listener` until `tx` closes or `stop` resolves, at most `max_conns` connections at once.
    pub async fn serve(&self, listener: TcpListener, tx: mpsc::Sender<Submit>, stop: impl Future<Output = ()>) {
        tokio::pin!(stop);
        let run = self.run_dir.clone();
        let dedupe = on_pool("forge hook delivered", Arc::new(move || load_delivered(&run))).await.unwrap_or_default();
        let ctx = self.ctx(tx.clone(), dedupe);
        let mut conns: JoinSet<()> = JoinSet::new();
        loop {
            tokio::select! {
                _ = &mut stop => return,
                _ = tx.closed() => return,
                accepted = listener.accept() => {
                    let Ok((mut tcp, _)) = accepted else { continue };
                    if conns.len() >= self.max_conns {
                        ctx.counts.bump(Reason::Busy);
                        conns.spawn({
                            let io = ctx.io;
                            async move { respond(&mut tcp, Reason::Busy.status(), io).await }
                        });
                        continue;
                    }
                    conns.spawn(connection(tcp, ctx.clone()));
                }
                Some(_) = conns.join_next(), if !conns.is_empty() => {}
            }
        }
    }
}

impl Source for ForgeHook {
    fn name(&self) -> &str {
        NAME
    }

    fn run(self: Box<Self>, tx: mpsc::Sender<Submit>) -> Running {
        Box::pin((*self).run(tx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sign(secret: &[u8], body: &[u8]) -> String {
        let tag = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, secret), body);
        format!("sha256={}", tag.as_ref().iter().map(|b| format!("{b:02x}")).collect::<String>())
    }

    fn change(event: &str, body: &str) -> ForgeChanged {
        match reduce(event, body.as_bytes()).unwrap() {
            Reduced::Change(c) => c,
            other => panic!("{other:?}"),
        }
    }

    #[test_id(toetnh2)]
    #[test]
    fn each_kind_of_recorded_payload_reduces_to_its_repository_kind_and_number() {
        let repo = r#""repository":{"full_name":"Acme/Widgets","id":1,"private":false}"#;
        let issue = change("issues", &format!(r#"{{"action":"opened","issue":{{"number":7,"title":"x","body":"secret text"}},{repo}}}"#));
        assert_eq!(issue, ForgeChanged { repository: "acme/widgets".into(), kind: ForgeKind::Issue, number: Some(7) });
        let pr = change("pull_request", &format!(r#"{{"action":"synchronize","number":12,"pull_request":{{"number":12}},{repo}}}"#));
        assert_eq!((pr.kind, pr.number), (ForgeKind::PullRequest, Some(12)));
        let check = change("check_suite", &format!(r#"{{"action":"completed","check_suite":{{"conclusion":"success","pull_requests":[{{"number":12}}]}},{repo}}}"#));
        assert_eq!((check.kind, check.number), (ForgeKind::Check, Some(12)));
        let bare = change("check_suite", &format!(r#"{{"action":"completed","check_suite":{{"conclusion":"failure","pull_requests":[]}},{repo}}}"#));
        assert_eq!((bare.kind, bare.number), (ForgeKind::Check, None), "a conclusion naming no pull request wakes without a number");
        let push = change("push", &format!(r#"{{"ref":"refs/heads/main","commits":[],{repo}}}"#));
        assert_eq!((push.kind, push.number), (ForgeKind::Push, None));
        let json = serde_json::to_string(&issue).unwrap();
        assert!(!json.contains("secret text"), "nothing of the payload but the three facts survives: {json}");
    }

    #[test_id(tfsss91)]
    #[test]
    fn a_check_suite_not_completed_and_an_unknown_event_are_dropped_and_a_ping_is_named() {
        let body = br#"{"action":"requested","check_suite":{},"repository":{"full_name":"a/b"}}"#;
        assert_eq!(reduce("check_suite", body), Ok(Reduced::Dropped(Reason::Kind)));
        assert_eq!(reduce("star", body), Ok(Reduced::Dropped(Reason::Kind)));
        assert_eq!(reduce("ping", b"{}"), Ok(Reduced::Dropped(Reason::Ping)));
        assert_eq!(reduce("issues", b"not json"), Err(Reason::Malformed));
        assert_eq!(reduce("issues", br#"{"repository":{"full_name":"a/b"}}"#), Err(Reason::Malformed));
    }

    #[test_id(tq8qouz)]
    #[test]
    fn a_correct_signature_verifies_and_a_wrong_missing_or_altered_one_is_refused() {
        let (secret, body) = (b"s3cret".as_slice(), br#"{"a":1}"#.as_slice());
        let good = sign(secret, body);
        assert_eq!(verify_signature(secret, Some(&good), body), Ok(()));
        assert_eq!(verify_signature(secret, Some(&sign(b"other", body)), body), Err(Reason::Signature));
        assert_eq!(verify_signature(secret, None, body), Err(Reason::Signature));
        assert_eq!(verify_signature(secret, Some(&good), br#"{"a":2}"#), Err(Reason::Signature));
        assert_eq!(verify_signature(secret, Some("sha256=zz"), body), Err(Reason::Signature));
        assert_eq!(verify_signature(secret, Some(&good["sha256=".len()..]), body), Err(Reason::Signature));
    }

    #[test_id(tfb8191)]
    #[test]
    fn a_repeated_delivery_id_is_dropped_and_one_that_failed_may_be_tried_again() {
        let mut d = Dedupe::default();
        assert!(d.claim("a"));
        assert!(!d.claim("a"), "in flight");
        d.release("a");
        assert!(d.claim("a"), "a refused one is tried again");
        d.remember("a".into());
        assert!(!d.claim("a"), "journaled");
        let mut loaded = Dedupe::from_ids(["x".to_string()]);
        assert!(!loaded.claim("x"), "ids from before a restart");
    }
}
