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
use runtime::ports::Clock;
use runtime::sources::{on_pool, Running, Source};
use runtime::{ForgeChanged, ForgeKind, FORGE_STREAM};
use spira_otel::metrics::{MetricsSink, Point, QueuedMetrics};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio::time::timeout;

use super::forge_catchup::{CatchUp, GithubLog, Handles, Problem, Scan, Step, MAX_PAGES};

pub const NAME: &str = "forge.changed";
pub const ROUTE: &str = "github";
/// The GitHub events [`reduce`] turns into a change.
pub const EVENTS: &[&str] = &[
    "issues",
    "pull_request",
    "check_suite",
    "push",
    "workflow_job",
];
pub const KEYS: &[&str] = &[
    "SPIRA_FORGE_HOOK_PORT",
    "SPIRA_FORGE_HOOK_MAX_BYTES",
    "SPIRA_FORGE_HOOK_IO_SECS",
    "SPIRA_FORGE_HOOK_MAX_CONNS",
    "SPIRA_FORGE_HOOK_SECRET_FILE",
    "SPIRA_GH_API",
    "SPIRA_GH_APP_ID",
    "SPIRA_GH_APP_KEY",
];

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
    Record,
    Repository,
    Kind,
    Duplicate,
    InFlight,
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
            Reason::Record => "record",
            Reason::Repository => "repository",
            Reason::Kind => "kind",
            Reason::Duplicate => "duplicate",
            Reason::InFlight => "in_flight",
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
            Reason::Busy | Reason::InFlight => 503,
            Reason::Secret | Reason::Journal => 500,
            Reason::Repository
            | Reason::Kind
            | Reason::Duplicate
            | Reason::Ping
            | Reason::Record => 200,
        }
    }
}

pub const RECEIVED: &str = "spira_forge_changed_received";
pub const REFUSED: &str = "spira_forge_changed_refused";
pub const DROPPED: &str = "spira_forge_changed_dropped";
pub const CAUGHT_UP: &str = "spira_forge_changed_caught_up";

/// A received delivery is counted at the metrics endpoint.
pub fn declared() -> Vec<crate::compose::Declared> {
    use crate::compose::{Declared, Delivery};
    vec![Declared {
        delivers: Delivery::Metric(RECEIVED),
        drive: |hosted, drive| {
            let run = drive.settings.world.run_dir.display().to_string();
            let cfg = |k: &str| match k {
                "SPIRA_FORGE_HOOK_PORT"
                | "SPIRA_FORGE_HOOK_SECRET_FILE"
                | "SPIRA_GH_API"
                | "SPIRA_GH_APP_ID"
                | "SPIRA_GH_APP_KEY" => Ok(String::new()),
                "SPIRA_FORGE_HOOK_IO_SECS"
                | "SPIRA_FORGE_HOOK_MAX_BYTES"
                | "SPIRA_FORGE_HOOK_MAX_CONNS" => Ok("1".into()),
                "SPIRA_RUN" => Ok(run.clone()),
                other => Err(format!("{other} is not a key the hook reads")),
            };
            ForgeHook::configured(
                &cfg,
                hosted.forge_admit(drive.settings, Default::default()),
                hosted.clock.clone(),
            )?
            .counts
            .received();
            Ok(())
        },
    }]
}

/// Refusals and drops, counted by reason, and every count pushed as OTLP when a sink is held.
#[derive(Default)]
pub struct Counts {
    by_reason: Mutex<BTreeMap<&'static str, u64>>,
    pushed: Mutex<BTreeMap<String, u64>>,
    metrics: Option<QueuedMetrics>,
}

impl std::fmt::Debug for Counts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Counts")
            .field("by_reason", &self.by_reason)
            .finish_non_exhaustive()
    }
}

impl Counts {
    pub fn pushing_to(sink: MetricsSink) -> Self {
        Counts {
            by_reason: Mutex::default(),
            pushed: Mutex::default(),
            metrics: Some(sink.queued()),
        }
    }

    pub async fn note(&self, r: Reason) {
        self.bump(r);
        say(self, r).await;
    }

    /// A refusal answers with an error status; a drop is answered success and submits nothing.
    pub fn bump(&self, r: Reason) {
        *self
            .by_reason
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(r.as_str())
            .or_default() += 1;
        let name = if r.status() >= 400 { REFUSED } else { DROPPED };
        self.push(name, &[("reason", r.as_str())]);
    }

    pub fn received(&self) {
        self.push(RECEIVED, &[]);
    }

    /// `n` deliveries recovered that were never sent; the source has no recovery path yet and starts the series at none.
    pub fn caught_up(&self, n: u64) {
        self.push_by(CAUGHT_UP, &[], n);
    }

    fn push(&self, name: &str, labels: &[(&str, &str)]) {
        self.push_by(name, labels, 1);
    }

    /// Pushes the series' running total: the store keeps one sample per series per interval, so a push of `n` alone would read as 1 however many arrived.
    fn push_by(&self, name: &str, labels: &[(&str, &str)], n: u64) {
        if let Some(m) = &self.metrics {
            let series = format!("{name}{labels:?}");
            let total = {
                let mut pushed = self.pushed.lock().unwrap_or_else(|e| e.into_inner());
                let t = pushed.entry(series).or_default();
                *t += n;
                *t
            };
            m.push(&[Point::Count { name, value: total }], labels);
        }
    }

    pub fn flush(&self, bound: Duration) {
        if let Some(m) = &self.metrics {
            m.flush(bound);
        }
    }

    pub fn of(&self, r: Reason) -> u64 {
        self.by_reason
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(r.as_str())
            .copied()
            .unwrap_or(0)
    }
}

/// The signature GitHub sends over the raw body: `sha256=<hex>` of the HMAC-SHA256 under the secret.
pub fn verify_signature(secret: &[u8], header: Option<&str>, body: &[u8]) -> Result<(), Reason> {
    let hex = header
        .and_then(|h| h.trim().strip_prefix("sha256="))
        .ok_or(Reason::Signature)?;
    let sent = decode_hex(hex).ok_or(Reason::Signature)?;
    hmac::verify(&hmac::Key::new(hmac::HMAC_SHA256, secret), body, &sent)
        .map_err(|_| Reason::Signature)
}

fn decode_hex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) || !s.is_ascii() {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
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
        "pull_request" => (
            ForgeKind::PullRequest,
            v["pull_request"]["number"]
                .as_u64()
                .or_else(|| v["number"].as_u64()),
        ),
        "check_suite" if v["action"] == "completed" => (
            ForgeKind::Check,
            v["check_suite"]["pull_requests"]
                .as_array()
                .and_then(|p| p.first())
                .and_then(|p| p["number"].as_u64()),
        ),
        "push" => (ForgeKind::Push, None),
        "workflow_job" => match v["action"].as_str() {
            Some("queued") => (ForgeKind::JobQueued, v["workflow_job"]["id"].as_u64()),
            Some("in_progress" | "completed") => {
                (ForgeKind::JobLeftQueue, v["workflow_job"]["id"].as_u64())
            }
            _ => return Ok(Reduced::Dropped(Reason::Kind)),
        },
        _ => return Ok(Reduced::Dropped(Reason::Kind)),
    };
    if number.is_none()
        && matches!(
            kind,
            ForgeKind::Issue
                | ForgeKind::PullRequest
                | ForgeKind::JobQueued
                | ForgeKind::JobLeftQueue
        )
    {
        return Err(Reason::Malformed);
    }
    let repository = v["repository"]["full_name"]
        .as_str()
        .filter(|r| !r.is_empty())
        .ok_or(Reason::Malformed)?
        .to_ascii_lowercase();
    Ok(Reduced::Change(ForgeChanged {
        repository,
        kind,
        number,
    }))
}

#[derive(Debug, PartialEq, Eq)]
pub enum Claim {
    New,
    Journaled,
    Open,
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

    /// What `id` is: new (now claimed until [`Dedupe::release`] or [`Dedupe::remember`]), journaled, or being journaled by another request.
    pub fn claim(&mut self, id: &str) -> Claim {
        if self.seen.contains(id) {
            Claim::Journaled
        } else if self.open.insert(id.to_string()) {
            Claim::New
        } else {
            Claim::Open
        }
    }

    pub fn journaled(&self, id: &str) -> bool {
        self.seen.contains(id)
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
    let file = delivered_file(run_dir);
    let text = std::fs::read_to_string(&file).unwrap_or_default();
    let ids: Vec<&str> = text.lines().collect();
    let ids = &ids[ids.len().saturating_sub(REMEMBERED)..];
    if ids.len() < text.lines().count() {
        let staged = file.with_extension("tmp");
        let _ = std::fs::write(
            &staged,
            ids.iter().map(|id| format!("{id}\n")).collect::<String>(),
        )
        .and_then(|()| std::fs::rename(&staged, &file));
    }
    Dedupe::from_ids(ids.iter().map(|id| id.to_string()))
}

fn record_delivered(run_dir: &Path, id: &str) -> std::io::Result<()> {
    use std::io::Write;
    let file = delivered_file(run_dir);
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)?
        .write_all(format!("{id}\n").as_bytes())
}

#[derive(Debug)]
struct Request {
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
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
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect();
    let length = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .map(|(_, v)| v.parse::<usize>().map_err(|_| Reason::Malformed))
        .transpose()?;
    if headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("transfer-encoding"))
    {
        return Err(Reason::Malformed);
    }
    Ok(Head {
        method: method.into(),
        path: path.split('?').next().unwrap_or("").into(),
        headers,
        length,
    })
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
    Ok(Request {
        headers: head.headers,
        body,
    })
}

/// What the source admits: the repositories the tasks read and the kinds some row declares.
#[derive(Clone, Debug, Default)]
pub struct Admit {
    pub repos: BTreeSet<String>,
    pub kinds: BTreeSet<ForgeKind>,
    pub catchup: Handles,
    pub counts: Arc<Counts>,
}

/// Every registered repository with a forge remote, and `SPIRA_GH_INTAKE_REPO`, as lowercase `owner/name` slugs. Reads git config: blocking.
pub fn repositories(
    cfg: &dyn Fn(&str) -> Result<String, String>,
) -> Result<BTreeSet<String>, String> {
    use gh_intake::ports::Repo;
    let home = spira_config::resolve::locate_home_for_process()?;
    let registry = spira_config::repos::Registry::from_env(std::env::vars().collect(), &home);
    let repo = gh_intake::real::RealRepo::over(home.to_string_lossy().into_owned(), registry);
    let mut slugs: BTreeSet<String> = repo
        .all_names()
        .iter()
        .filter_map(|n| repo.forge_slug(n))
        .map(|s| s.to_ascii_lowercase())
        .collect();
    let explicit = cfg("SPIRA_GH_INTAKE_REPO")?.trim().to_ascii_lowercase();
    if !explicit.is_empty() {
        slugs.insert(explicit);
    }
    Ok(slugs)
}

/// A claimed delivery id: remembered once journaled, released on any other end, a cancelled one included.
struct Held<'a> {
    ctx: &'a Ctx,
    id: &'a str,
    done: bool,
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        let mut ids = self.ctx.ids();
        if self.done {
            ids.remember(self.id.to_string());
        } else {
            ids.release(self.id);
        }
    }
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
    catchup: Arc<CatchUp>,
    reading: tokio::sync::Mutex<()>,
}

impl Ctx {
    fn ids(&self) -> std::sync::MutexGuard<'_, Dedupe> {
        self.dedupe.lock().unwrap_or_else(|e| e.into_inner())
    }

    async fn secret(&self) -> Result<Vec<u8>, Reason> {
        let file = self.secret_file.clone();
        let read = on_pool(
            "forge hook secret",
            Arc::new(move || std::fs::read(&file).map(|b| b.trim_ascii().to_vec())),
        );
        match read.await {
            Ok(Ok(s)) if !s.is_empty() => Ok(s),
            _ => Err(Reason::Secret),
        }
    }

    /// Answers one request: `Ok` when the delivery was handled (journaled, repeated or dropped), the refusal otherwise.
    async fn answer(&self, req: Request) -> Result<(), Reason> {
        let secret = self.secret().await?;
        verify_signature(&secret, req.header("x-hub-signature-256"), &req.body)?;
        let id = req
            .header("x-github-delivery")
            .filter(|d| !d.is_empty() && d.len() <= 128 && !d.contains(['\n', '\r']))
            .ok_or(Reason::Malformed)?
            .to_string();
        let event = req
            .header("x-github-event")
            .ok_or(Reason::Malformed)?
            .to_string();
        self.deliver(&id, &event, &req.body, self.catchup.now_secs())
            .await
    }

    /// Journals a delivery not yet met; `at` is when it was made, kept as the position once it is journaled.
    async fn deliver(&self, id: &str, event: &str, body: &[u8], at: u64) -> Result<(), Reason> {
        match self.ids().claim(id) {
            Claim::New => {}
            Claim::Journaled => return Err(Reason::Duplicate),
            Claim::Open => return Err(Reason::InFlight),
        }
        let mut held = Held {
            ctx: self,
            id,
            done: false,
        };
        self.journal(id, event, body, at).await?;
        held.done = true;
        Ok(())
    }

    async fn journal(&self, id: &str, event: &str, body: &[u8], at: u64) -> Result<(), Reason> {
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
        if change.kind == ForgeKind::PullRequest {
            hel::sweep::note_pull_request();
        }
        let (s, reply) =
            Submit::with_reply(&ForgeChanged::submit_id(id), FORGE_STREAM, change.kind());
        self.tx.send(s).await.map_err(|_| Reason::Journal)?;
        match reply.await {
            Ok(Ok(())) => {}
            _ => return Err(Reason::Journal),
        }
        let (run, owned, catchup) = (self.run_dir.clone(), id.to_string(), self.catchup.clone());
        let recorded = on_pool(
            "forge hook delivered",
            Arc::new(move || (record_delivered(&run, &owned), catchup.moved(&owned, at))),
        )
        .await;
        let (record, moved) = match recorded {
            Ok((record, moved)) => (
                record.err().map(|e| e.to_string()),
                moved.err().map(|e| e.to_string()),
            ),
            Err(e) => (Some(e.to_string()), None),
        };
        for (what, why) in [("not recorded", &record), ("position not moved", &moved)] {
            if let Some(why) = why {
                let line = format!(
                    "spira-runtime: source {NAME}: delivery {id} journaled but {what}: {why}"
                );
                let _ = on_pool("source", Arc::new(move || eprintln!("{line}"))).await;
            }
        }
        if record.is_some() {
            self.counts.note(Reason::Record).await;
        }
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
        tcp.write_all(
            format!("HTTP/1.1 {status} {text}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .await?;
        tcp.shutdown().await
    })
    .await;
    drop(wrote);
}

async fn connection(mut tcp: TcpStream, ctx: Arc<Ctx>) {
    let status = match timeout(ctx.io, read_request(&mut tcp, ctx.max_bytes)).await {
        Err(_) => {
            ctx.counts.note(Reason::Stalled).await;
            Reason::Stalled.status()
        }
        Ok(Err(r)) => {
            ctx.counts.note(r).await;
            r.status()
        }
        Ok(Ok(req)) => match timeout(ctx.io, ctx.answer(req)).await {
            Ok(Ok(())) => {
                ctx.counts.received();
                200
            }
            Ok(Err(r)) => {
                ctx.counts.note(r).await;
                r.status()
            }
            Err(_) => {
                ctx.counts.note(Reason::Journal).await;
                Reason::Journal.status()
            }
        },
    };
    respond(&mut tcp, status, ctx.io).await;
}

/// Says a refusal or drop with its running count, so the counts are read where the scheduler's log is.
async fn say(counts: &Counts, r: Reason) {
    let line = format!(
        "spira-runtime: source {NAME}: {} (count {})",
        r.as_str(),
        counts.of(r)
    );
    let _ = on_pool("source", Arc::new(move || eprintln!("{line}"))).await;
}

/// Reads GitHub's delivery log for what this scheduler did not hear and journals it. Runs once per call: on start and when Funnel returns.
async fn catch_up(ctx: Arc<Ctx>) {
    let _one_at_a_time = ctx.reading.lock().await;
    let outcome = read_log(&ctx).await;
    ctx.catchup.finish(outcome.clone());
    if let Some(p) = outcome {
        let line = crate::stamped(&format!(
            "spira-runtime: source {NAME}: catch-up: {}: {}",
            p.kind(),
            p.detail()
        ));
        let _ = on_pool("source", Arc::new(move || eprintln!("{line}"))).await;
    }
}

async fn read_log(ctx: &Ctx) -> Option<Problem> {
    let cu = ctx.catchup.clone();
    let began = cu.now_secs();
    let (pos, covered) = match on_pool(
        "forge catch-up position",
        Arc::new({
            let cu = cu.clone();
            move || Ok::<_, String>((cu.position()?, cu.covered()?))
        }),
    )
    .await
    {
        Ok(Ok((Some(p), covered))) => (p, covered),
        Ok(Ok((None, _))) => return Some(Problem::PositionMissing),
        Ok(Err(why)) => return Some(Problem::PositionUnreadable(why)),
        Err(e) => return Some(Problem::PositionUnreadable(e.to_string())),
    };
    let mut scan = Scan::new(pos, covered);
    let mut cursor: Option<String> = None;
    let (entries, reaches) = loop {
        let page = timeout(
            ctx.io,
            on_pool(
                "forge catch-up log",
                Arc::new({
                    let (cu, cursor) = (cu.clone(), cursor.clone());
                    move || cu.page(cursor.as_deref())
                }),
            ),
        )
        .await;
        let page = match page {
            Ok(Ok(Ok(page))) => page,
            Ok(Ok(Err(why))) => return Some(Problem::LogUnreadable(why)),
            Ok(Err(e)) => return Some(Problem::LogUnreadable(e.to_string())),
            Err(_) => {
                return Some(Problem::LogUnreadable(
                    "the delivery log did not answer within its deadline".into(),
                ))
            }
        };
        match scan.feed(page) {
            Step::More(next) => cursor = Some(next),
            Step::Done(found, reaches) => break (found, reaches),
            Step::Overrun => {
                return Some(Problem::LogUnreadable(format!(
                    "the delivery log runs past {MAX_PAGES} pages"
                )))
            }
        }
    };
    let mut met = HashSet::new();
    let mut retry = false;
    for e in entries.into_iter().filter(|e| {
        CatchUp::wanted(e) && !ctx.ids().journaled(&e.guid) && met.insert(e.guid.clone())
    }) {
        let id = e.id;
        let fetched = timeout(
            ctx.io,
            on_pool(
                "forge catch-up payload",
                Arc::new({
                    let cu = cu.clone();
                    move || cu.log.payload(id)
                }),
            ),
        )
        .await;
        let body = match fetched {
            Ok(Ok(Ok(b))) => b,
            Ok(Ok(Err(why))) => return Some(Problem::LogUnreadable(why)),
            Ok(Err(err)) => return Some(Problem::LogUnreadable(err.to_string())),
            Err(_) => {
                return Some(Problem::LogUnreadable(format!(
                    "delivery {id} did not answer within its deadline"
                )))
            }
        };
        match ctx.deliver(&e.guid, &e.event, &body, e.at).await {
            Ok(()) => ctx.counts.caught_up(1),
            Err(r) => {
                ctx.counts.bump(r);
                if r == Reason::Journal {
                    return Some(Problem::LogUnreadable(
                        "the journal refused a delivery".into(),
                    ));
                }
                retry |= r == Reason::InFlight;
            }
        }
    }
    if retry {
        return (!reaches).then_some(Problem::GapOlderThanLog);
    }
    let kept = on_pool(
        "forge catch-up covered",
        Arc::new({
            let cu = cu.clone();
            move || cu.cover(began)
        }),
    )
    .await;
    if let Some(why) = kept
        .map_err(|e| e.to_string())
        .and_then(|r| r.map_err(|e| e.to_string()))
        .err()
    {
        return Some(Problem::LogUnreadable(format!(
            "the covered point was not kept: {why}"
        )));
    }
    (!reaches).then_some(Problem::GapOlderThanLog)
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
    pub catchup: Arc<CatchUp>,
}

impl ForgeHook {
    pub fn configured(
        cfg: &dyn Fn(&str) -> Result<String, String>,
        admit: Admit,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, String> {
        let Admit {
            repos,
            kinds,
            catchup: handles,
            counts,
        } = admit;
        let num = |k: &str| -> Result<u64, String> {
            cfg(k)?
                .trim()
                .parse::<u64>()
                .map_err(|_| format!("{k}: not a number"))
        };
        let port =
            match cfg("SPIRA_FORGE_HOOK_PORT")?.trim() {
                "" => None,
                p => Some(p.parse::<u16>().ok().filter(|p| *p > 1024).ok_or_else(|| {
                    format!("SPIRA_FORGE_HOOK_PORT: {p} is not a port above 1024")
                })?),
            };
        let secret_file = cfg("SPIRA_FORGE_HOOK_SECRET_FILE")?.trim().to_string();
        let io = Duration::from_secs(num("SPIRA_FORGE_HOOK_IO_SECS")?.max(1));
        let run_dir = PathBuf::from(cfg("SPIRA_RUN")?);
        let log = GithubLog {
            api: cfg("SPIRA_GH_API")?,
            app_id: cfg("SPIRA_GH_APP_ID")?.trim().to_string(),
            key_file: cfg("SPIRA_GH_APP_KEY")?.trim().into(),
            io,
            clock: clock.clone(),
        };
        let catchup = Arc::new(CatchUp::new(
            Arc::new(log),
            clock,
            run_dir.clone(),
            handles,
            io,
        ));
        Ok(ForgeHook {
            port: port.filter(|_| !secret_file.is_empty()),
            secret_file: secret_file.into(),
            run_dir,
            repos,
            kinds,
            max_bytes: num("SPIRA_FORGE_HOOK_MAX_BYTES")? as usize,
            io,
            max_conns: (num("SPIRA_FORGE_HOOK_MAX_CONNS")? as usize).max(1),
            counts,
            catchup,
        })
    }

    fn ctx(&self, tx: mpsc::Sender<Submit>, dedupe: Dedupe) -> Arc<Ctx> {
        Arc::new(Ctx {
            tx,
            secret_file: self.secret_file.clone(),
            run_dir: self.run_dir.clone(),
            repos: self.repos.clone(),
            kinds: self.kinds.clone(),
            max_bytes: self.max_bytes,
            io: self.io,
            counts: self.counts.clone(),
            dedupe: Mutex::new(dedupe),
            catchup: self.catchup.clone(),
            reading: Default::default(),
        })
    }

    async fn run(self, tx: mpsc::Sender<Submit>) {
        let Some(port) = self.port else {
            return tx.closed().await;
        };
        let listener = match TcpListener::bind(SocketAddr::from((LOOPBACK, port))).await {
            Ok(l) => l,
            Err(e) => {
                let _ = on_pool(
                    "source",
                    Arc::new(move || {
                        eprintln!("spira-runtime: source {NAME}: bind port {port}: {e}")
                    }),
                )
                .await;
                return tx.closed().await;
            }
        };
        self.serve(listener, tx, std::future::pending()).await
    }

    /// Serves `listener` until `tx` closes or `stop` resolves, at most `max_conns` connections at once.
    pub async fn serve(
        &self,
        listener: TcpListener,
        tx: mpsc::Sender<Submit>,
        stop: impl Future<Output = ()>,
    ) {
        tokio::pin!(stop);
        let run = self.run_dir.clone();
        let dedupe = on_pool(
            "forge hook delivered",
            Arc::new(move || load_delivered(&run)),
        )
        .await
        .unwrap_or_default();
        let ctx = self.ctx(tx.clone(), dedupe);
        ctx.counts.caught_up(0);
        let mut conns: JoinSet<()> = JoinSet::new();
        let mut reads: JoinSet<()> = JoinSet::new();
        reads.spawn(catch_up(ctx.clone()));
        loop {
            tokio::select! {
                _ = &mut stop => return,
                _ = tx.closed() => return,
                _ = self.catchup.handles.returned() => { reads.spawn(catch_up(ctx.clone())); }
                Some(_) = reads.join_next(), if !reads.is_empty() => {}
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
        format!(
            "sha256={}",
            tag.as_ref()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        )
    }

    fn change(event: &str, body: &str) -> ForgeChanged {
        match reduce(event, body.as_bytes()).unwrap() {
            Reduced::Change(c) => c,
            other => panic!("{other:?}"),
        }
    }

    #[test_id(tq3r4pj)]
    #[test]
    fn each_kind_of_recorded_payload_reduces_to_its_repository_kind_and_number() {
        let repo = r#""repository":{"full_name":"Acme/Widgets","id":1,"private":false}"#;
        let issue = change(
            "issues",
            &format!(
                r#"{{"action":"opened","issue":{{"number":7,"title":"x","body":"secret text"}},{repo}}}"#
            ),
        );
        assert_eq!(
            issue,
            ForgeChanged {
                repository: "acme/widgets".into(),
                kind: ForgeKind::Issue,
                number: Some(7)
            }
        );
        let pr = change(
            "pull_request",
            &format!(
                r#"{{"action":"synchronize","number":12,"pull_request":{{"number":12}},{repo}}}"#
            ),
        );
        assert_eq!((pr.kind, pr.number), (ForgeKind::PullRequest, Some(12)));
        let check = change(
            "check_suite",
            &format!(
                r#"{{"action":"completed","check_suite":{{"conclusion":"success","pull_requests":[{{"number":12}}]}},{repo}}}"#
            ),
        );
        assert_eq!((check.kind, check.number), (ForgeKind::Check, Some(12)));
        let bare = change(
            "check_suite",
            &format!(
                r#"{{"action":"completed","check_suite":{{"conclusion":"failure","pull_requests":[]}},{repo}}}"#
            ),
        );
        assert_eq!(
            (bare.kind, bare.number),
            (ForgeKind::Check, None),
            "a conclusion naming no pull request wakes without a number"
        );
        let push = change(
            "push",
            &format!(r#"{{"ref":"refs/heads/main","commits":[],{repo}}}"#),
        );
        assert_eq!((push.kind, push.number), (ForgeKind::Push, None));
        let json = serde_json::to_string(&issue).unwrap();
        assert!(
            !json.contains("secret text"),
            "nothing of the payload but the three facts survives: {json}"
        );
    }

    #[test_id(tjb0q1e)]
    #[test]
    fn a_workflow_job_delivery_reduces_to_its_repository_a_queued_or_left_queue_kind_and_the_job_id(
    ) {
        let job = |action: &str| {
            change(
                "workflow_job",
                &format!(
                    r#"{{"action":"{action}","workflow_job":{{"id":4242,"name":"build","labels":["ci-r-1"]}},"repository":{{"full_name":"Acme/Widgets"}}}}"#
                ),
            )
        };
        for (action, kind) in [
            ("queued", ForgeKind::JobQueued),
            ("in_progress", ForgeKind::JobLeftQueue),
            ("completed", ForgeKind::JobLeftQueue),
        ] {
            assert_eq!(
                job(action),
                ForgeChanged {
                    repository: "acme/widgets".into(),
                    kind,
                    number: Some(4242)
                },
                "{action}"
            );
        }
        let waiting =
            br#"{"action":"waiting","workflow_job":{"id":1},"repository":{"full_name":"a/b"}}"#;
        assert_eq!(
            reduce("workflow_job", waiting),
            Ok(Reduced::Dropped(Reason::Kind))
        );
        assert_eq!(
            reduce(
                "workflow_job",
                br#"{"action":"queued","workflow_job":{},"repository":{"full_name":"a/b"}}"#
            ),
            Err(Reason::Malformed),
            "a job delivery naming no job cannot arm or disarm one"
        );
    }

    #[test_id(tx0ueqx)]
    #[test]
    fn a_check_suite_not_completed_and_an_unknown_event_are_dropped_and_a_ping_is_named() {
        let body = br#"{"action":"requested","check_suite":{},"repository":{"full_name":"a/b"}}"#;
        assert_eq!(
            reduce("check_suite", body),
            Ok(Reduced::Dropped(Reason::Kind))
        );
        assert_eq!(reduce("star", body), Ok(Reduced::Dropped(Reason::Kind)));
        assert_eq!(reduce("ping", b"{}"), Ok(Reduced::Dropped(Reason::Ping)));
        assert_eq!(reduce("issues", b"not json"), Err(Reason::Malformed));
        assert_eq!(
            reduce("issues", br#"{"repository":{"full_name":"a/b"}}"#),
            Err(Reason::Malformed)
        );
    }

    #[test_id(t08bw6v)]
    #[test]
    fn a_correct_signature_verifies_and_a_wrong_missing_or_altered_one_is_refused() {
        let (secret, body) = (b"s3cret".as_slice(), br#"{"a":1}"#.as_slice());
        let good = sign(secret, body);
        assert_eq!(verify_signature(secret, Some(&good), body), Ok(()));
        assert_eq!(
            verify_signature(secret, Some(&sign(b"other", body)), body),
            Err(Reason::Signature)
        );
        assert_eq!(verify_signature(secret, None, body), Err(Reason::Signature));
        assert_eq!(
            verify_signature(secret, Some(&good), br#"{"a":2}"#),
            Err(Reason::Signature)
        );
        assert_eq!(
            verify_signature(secret, Some("sha256=zz"), body),
            Err(Reason::Signature)
        );
        assert_eq!(
            verify_signature(secret, Some(&good["sha256=".len()..]), body),
            Err(Reason::Signature)
        );
    }

    #[test_id(tsou9qh)]
    #[test]
    fn a_repeated_delivery_id_is_dropped_and_one_that_failed_may_be_tried_again() {
        let mut d = Dedupe::default();
        assert_eq!(d.claim("a"), Claim::New);
        assert_eq!(
            d.claim("a"),
            Claim::Open,
            "being journaled by another request: not yet a success to give"
        );
        d.release("a");
        assert_eq!(d.claim("a"), Claim::New, "a refused one is tried again");
        d.remember("a".into());
        assert_eq!(d.claim("a"), Claim::Journaled);
        let mut loaded = Dedupe::from_ids(["x".to_string()]);
        assert_eq!(
            loaded.claim("x"),
            Claim::Journaled,
            "ids from before a restart"
        );
    }

    fn cfg<'a>(port: &'a str, secret: &'a str) -> impl Fn(&str) -> Result<String, String> + 'a {
        move |k: &str| {
            Ok(match k {
                "SPIRA_FORGE_HOOK_PORT" => port.into(),
                "SPIRA_FORGE_HOOK_SECRET_FILE" => secret.into(),
                "SPIRA_FORGE_HOOK_MAX_BYTES" => "100".into(),
                "SPIRA_FORGE_HOOK_IO_SECS" => "3".into(),
                "SPIRA_FORGE_HOOK_MAX_CONNS" => "2".into(),
                "SPIRA_RUN" => "run".into(),
                _ => String::new(),
            })
        }
    }

    #[test_id(tacwjji)]
    #[test]
    fn the_source_is_dormant_while_the_port_or_the_secret_file_is_empty_and_a_bad_port_is_refused()
    {
        let hook = |port, secret| {
            ForgeHook::configured(
                &cfg(port, secret),
                Default::default(),
                Arc::new(runtime::ports::VirtualClock::new(0)),
            )
        };
        assert_eq!(hook("", "s").unwrap().port, None);
        assert_eq!(hook("8123", "").unwrap().port, None);
        let live = hook("8123", "s").unwrap();
        assert_eq!(
            (live.port, live.max_bytes, live.io, live.max_conns),
            (Some(8123), 100, Duration::from_secs(3), 2)
        );
        assert!(hook("80", "s").is_err() && hook("many", "s").is_err());
    }

    #[test_id(tzdnkmz)]
    #[tokio::test]
    async fn a_dormant_source_binds_nothing_and_returns_once_its_channel_closes() {
        let hook = ForgeHook::configured(
            &cfg("", ""),
            Default::default(),
            Arc::new(runtime::ports::VirtualClock::new(0)),
        )
        .unwrap();
        let (tx, rx) = mpsc::channel::<Submit>(1);
        drop(rx);
        Box::new(hook).run(tx).await;
    }

    #[test_id(t1vj6ip)]
    #[test]
    fn a_delivered_file_longer_than_the_memory_is_cut_to_it_on_load() {
        let dir = testkit::TempDir::new("forge-hook-delivered");
        for i in 0..REMEMBERED + 5 {
            record_delivered(dir.path(), &format!("id-{i}")).unwrap();
        }
        let mut loaded = load_delivered(dir.path());
        assert_eq!(loaded.claim("id-0"), Claim::New, "the oldest is forgotten");
        assert_eq!(
            loaded.claim(&format!("id-{}", REMEMBERED + 4)),
            Claim::Journaled
        );
        assert_eq!(
            std::fs::read_to_string(delivered_file(dir.path()))
                .unwrap()
                .lines()
                .count(),
            REMEMBERED,
            "and the file is cut"
        );
    }
}
