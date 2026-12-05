//! Catch-up for `forge.changed`: GitHub does not retry a failed delivery, so a delivery made while the
//! scheduler was stopped or Funnel was down is read from the App's delivery log. The log is read on two
//! causes only, the listener starting and Funnel returning; nothing here keeps a timer or retries.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use ring::rand::SystemRandom;
use ring::signature::{RsaKeyPair, RSA_PKCS1_SHA256};
use runtime::ports::Clock;
use serde_json::Value;
use tokio::sync::Notify;

/// Deliveries within this many seconds before the saved position are read again: the position's time is
/// this host's clock for a delivery that arrived directly, and the repeat is dropped by its id.
const SKEW_SECS: u64 = 300;
/// Pages of the log one catch-up reads before it calls the log unreadable.
pub const MAX_PAGES: usize = 30;
const PER_PAGE: usize = 100;
const EVENTS: &[&str] = &["issues", "pull_request", "check_suite", "push"];

/// One line of GitHub's delivery log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub id: u64,
    /// The `X-GitHub-Delivery` id a direct delivery carries.
    pub guid: String,
    pub at: u64,
    pub event: String,
}

/// One page of the log, newest first, and the cursor of the next.
pub type Page = (Vec<Entry>, Option<String>);

/// The App's delivery log. Blocking: callers run it on the offload pool under a deadline.
pub trait DeliveryLog: Send + Sync {
    fn page(&self, cursor: Option<&str>) -> Result<Page, String>;
    fn payload(&self, id: u64) -> Result<Vec<u8>, String>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    LogUnreadable(String),
    GapOlderThanLog,
    PositionMissing,
    PositionUnreadable(String),
}

impl Problem {
    pub fn kind(&self) -> &'static str {
        match self {
            Problem::LogUnreadable(_) => "log-unreadable",
            Problem::GapOlderThanLog => "gap-older-than-log",
            Problem::PositionMissing => "position-missing",
            Problem::PositionUnreadable(_) => "position-unreadable",
        }
    }

    pub fn detail(&self) -> String {
        match self {
            Problem::LogUnreadable(why) | Problem::PositionUnreadable(why) => why.clone(),
            Problem::GapOlderThanLog => "the saved position is older than the delivery log keeps; deliveries in the gap are lost".into(),
            Problem::PositionMissing => "no delivery has been journaled yet; redrive with `world scheduler-look`".into(),
        }
    }
}

/// What the last catch-up came to, for `scheduler status`.
#[derive(Debug)]
pub struct CatchUpStatus {
    last: Mutex<Option<(u64, Problem)>>,
    passes: tokio::sync::watch::Sender<u64>,
}

impl Default for CatchUpStatus {
    fn default() -> Self {
        CatchUpStatus { last: Mutex::new(None), passes: tokio::sync::watch::channel(0).0 }
    }
}

impl CatchUpStatus {
    fn finish(&self, at_ms: u64, p: Option<Problem>) {
        *self.last.lock().unwrap_or_else(|e| e.into_inner()) = p.map(|p| (at_ms, p));
        self.passes.send_modify(|n| *n += 1);
    }

    pub fn problem(&self) -> Option<Problem> {
        self.last.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|(_, p)| p.clone())
    }

    /// The number of catch-up passes finished, as a value that can be waited on.
    pub fn passes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.passes.subscribe()
    }

    pub fn document(&self) -> Value {
        let passes = *self.passes.borrow();
        match self.last.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            Some((at, p)) => serde_json::json!({ "passes": passes, "problem": { "kind": p.kind(), "detail": p.detail(), "at": at } }),
            None => serde_json::json!({ "passes": passes, "problem": null }),
        }
    }
}

/// What the owner of the source holds to reach it: its report and the Funnel-returned cause.
#[derive(Clone, Debug, Default)]
pub struct Handles {
    pub status: Arc<CatchUpStatus>,
    returned: Arc<Notify>,
}

impl Handles {
    /// Funnel is reachable again: the source reads the log once.
    pub fn funnel_returned(&self) {
        self.returned.notify_one();
    }

    pub(crate) async fn returned(&self) {
        self.returned.notified().await
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Position {
    pub guid: String,
    pub at: u64,
}

fn position_file(run_dir: &Path) -> PathBuf {
    run_dir.join("forge-hook").join("position")
}

fn read_position(run_dir: &Path) -> Result<Option<Position>, String> {
    let text = match std::fs::read_to_string(position_file(run_dir)) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    let v: Value = serde_json::from_str(&text).map_err(|e| format!("the saved position does not parse: {e}"))?;
    match (v["delivery"].as_str().filter(|d| !d.is_empty()), v["at"].as_u64()) {
        (Some(guid), Some(at)) => Ok(Some(Position { guid: guid.into(), at })),
        _ => Err("the saved position lacks a delivery id or a time".into()),
    }
}

pub struct CatchUp {
    pub log: Arc<dyn DeliveryLog>,
    pub clock: Arc<dyn Clock>,
    pub run_dir: PathBuf,
    pub handles: Handles,
    pub io: Duration,
    writing: Mutex<()>,
}

impl CatchUp {
    pub fn new(log: Arc<dyn DeliveryLog>, clock: Arc<dyn Clock>, run_dir: PathBuf, handles: Handles, io: Duration) -> Self {
        CatchUp { log, clock, run_dir, handles, io, writing: Mutex::new(()) }
    }

    pub fn now_secs(&self) -> u64 {
        self.clock.now_ms() / 1000
    }

    /// Keeps `guid` at `at` as the last delivery journaled, unless a newer one is kept. Blocking.
    pub fn moved(&self, guid: &str, at: u64) -> std::io::Result<()> {
        let _held = self.writing.lock().unwrap_or_else(|e| e.into_inner());
        if read_position(&self.run_dir).ok().flatten().is_some_and(|p| p.at > at) {
            return Ok(());
        }
        let file = position_file(&self.run_dir);
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let staged = file.with_extension("tmp");
        std::fs::write(&staged, serde_json::json!({ "delivery": guid, "at": at }).to_string())?;
        std::fs::rename(staged, file)
    }

    pub fn position(&self) -> Result<Option<Position>, String> {
        read_position(&self.run_dir)
    }

    /// The deliveries logged after `pos`, oldest first, and whether the log reaches back to it.
    pub fn newer_than(&self, pos: &Position) -> Result<(Vec<Entry>, bool), String> {
        let mut found: Vec<Entry> = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let (entries, next) = self.log.page(cursor.as_deref())?;
            for e in entries {
                if e.guid == pos.guid || e.at < pos.at.saturating_sub(SKEW_SECS) {
                    found.reverse();
                    return Ok((found, true));
                }
                found.push(e);
            }
            match next {
                Some(c) => cursor = Some(c),
                None => {
                    let reaches = found.is_empty();
                    found.reverse();
                    return Ok((found, reaches));
                }
            }
        }
        Err(format!("the delivery log runs past {MAX_PAGES} pages"))
    }

    pub fn wanted(e: &Entry) -> bool {
        EVENTS.contains(&e.event.as_str())
    }

    pub fn finish(&self, p: Option<Problem>) {
        self.handles.status.finish(self.clock.now_ms(), p);
    }
}

/// The GitHub App's delivery log over its REST endpoints, authenticated by the App's own JWT.
pub struct GithubLog {
    pub api: String,
    pub app_id: String,
    pub key_file: PathBuf,
    pub io: Duration,
    pub clock: Arc<dyn Clock>,
}

fn pem_der(pem: &str) -> Result<(Vec<u8>, bool), String> {
    let body: String = pem.lines().filter(|l| !l.starts_with("-----")).collect();
    let der = base64::engine::general_purpose::STANDARD.decode(body.trim()).map_err(|_| "the App key file is not a PEM".to_string())?;
    Ok((der, pem.contains("BEGIN RSA PRIVATE KEY")))
}

fn b64url(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

impl GithubLog {
    fn jwt(&self) -> Result<String, String> {
        if self.app_id.is_empty() || self.key_file.as_os_str().is_empty() {
            return Err("no App credentials: SPIRA_GH_APP_ID and SPIRA_GH_APP_KEY are not set".into());
        }
        let pem = std::fs::read_to_string(&self.key_file).map_err(|e| format!("the App key file cannot be read: {e}"))?;
        let (der, pkcs1) = pem_der(&pem)?;
        let key = if pkcs1 { RsaKeyPair::from_der(&der) } else { RsaKeyPair::from_pkcs8(&der) }.map_err(|_| "the App key file holds no usable RSA key".to_string())?;
        let now = self.clock.now_ms() / 1000;
        let input = format!("{}.{}", b64url(br#"{"alg":"RS256","typ":"JWT"}"#), b64url(format!(r#"{{"iat":{},"exp":{},"iss":"{}"}}"#, now.saturating_sub(60), now + 540, self.app_id).as_bytes()));
        let mut sig = vec![0u8; key.public().modulus_len()];
        key.sign(&RSA_PKCS1_SHA256, &SystemRandom::new(), input.as_bytes(), &mut sig).map_err(|_| "the App key could not sign".to_string())?;
        Ok(format!("{input}.{}", b64url(&sig)))
    }

    fn get(&self, path: &str) -> Result<(Value, Option<String>), String> {
        let jwt = self.jwt()?;
        let url = format!("{}{path}", self.api.trim_end_matches('/'));
        let agent = ureq::AgentBuilder::new().timeout(self.io).build();
        let reply = agent.get(&url).set("Accept", "application/vnd.github+json").set("User-Agent", "spira-runtime").set("Authorization", &format!("Bearer {jwt}")).call().map_err(|e| match e {
            ureq::Error::Status(code, _) => format!("{path}: status code {code}"),
            e => format!("{path}: {e}"),
        })?;
        let next = reply.header("Link").and_then(next_cursor);
        let mut body = String::new();
        reply.into_reader().take(16 << 20).read_to_string(&mut body).map_err(|e| format!("{path}: {e}"))?;
        Ok((serde_json::from_str(&body).map_err(|e| format!("{path}: {e}"))?, next))
    }
}

fn next_cursor(link: &str) -> Option<String> {
    let part = link.split(',').find(|p| p.contains("rel=\"next\""))?;
    let url = part.split('<').nth(1)?.split('>').next()?;
    url.split(['?', '&']).find_map(|kv| kv.strip_prefix("cursor=")).map(str::to_string)
}

impl DeliveryLog for GithubLog {
    fn page(&self, cursor: Option<&str>) -> Result<Page, String> {
        let path = match cursor {
            Some(c) => format!("/app/hook/deliveries?per_page={PER_PAGE}&cursor={c}"), // not a path: a GitHub API route
            None => format!("/app/hook/deliveries?per_page={PER_PAGE}"), // not a path: a GitHub API route
        };
        let (v, next) = self.get(&path)?;
        let rows = v.as_array().ok_or_else(|| format!("{path}: not a list"))?;
        let mut entries = Vec::new();
        for r in rows {
            let at = r["delivered_at"].as_str().and_then(reconciler_engine::clock::epoch_of_iso).ok_or_else(|| format!("{path}: a delivery without a time"))?;
            match (r["id"].as_u64(), r["guid"].as_str(), r["event"].as_str()) {
                (Some(id), Some(guid), Some(event)) => entries.push(Entry { id, guid: guid.into(), at, event: event.into() }),
                _ => return Err(format!("{path}: a delivery without an id, guid or event")),
            }
        }
        Ok((entries, next))
    }

    fn payload(&self, id: u64) -> Result<Vec<u8>, String> {
        let (v, _) = self.get(&format!("/app/hook/deliveries/{id}"))?; // not a path: a GitHub API route
        serde_json::to_vec(&v["request"]["payload"]).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tjbfbhc)]
    #[test]
    fn the_next_cursor_is_read_from_the_link_header() {
        let link = r#"<https://api.github.com/app/hook/deliveries?per_page=100&cursor=v1_77>; rel="next", <https://api.github.com/app/hook/deliveries?per_page=100>; rel="first""#;
        assert_eq!(next_cursor(link).as_deref(), Some("v1_77"));
        assert_eq!(next_cursor(r#"<https://x/y?cursor=a>; rel="prev""#), None);
    }

    #[test_id(t3gowgo)]
    #[test]
    fn a_log_without_credentials_says_so_and_names_no_secret() {
        let log = GithubLog { api: "http://127.0.0.1:1".into(), app_id: String::new(), key_file: PathBuf::new(), io: Duration::from_secs(1), clock: Arc::new(runtime::ports::VirtualClock::new(0)) };
        assert!(log.page(None).unwrap_err().starts_with("no App credentials"));
    }
}
