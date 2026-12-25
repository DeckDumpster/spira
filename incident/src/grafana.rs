//! Grafana's webhook notifications held as one retained `alarm/grafana/<rule uid>` per firing rule.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use spira_pub::{Class, Ended, Publisher};

/// The rule label each provisioned rule carries its uid in: the webhook names a rule nowhere else.
pub const RULE_LABEL: &str = "spira_rule";
pub const FAMILY: &str = "alarm/grafana/+";
/// What is firing, so a restart forgets nothing.
pub const STATE_FILE: &str = "grafana-alarms.json";
/// Under the metrics data directory: the bearer token the launcher gives Grafana.
pub const CREDENTIAL_FILE: &str = "grafana-alarm.credential";
pub const ADDR_KEY: &str = "SPIRA_METRICS_ALARM_ADDR";
pub const GRAFANA_ADDR_KEY: &str = "SPIRA_METRICS_GRAFANA_ADDR";
/// Under the metrics data directory: the admin password of the Grafana the launcher starts.
pub const GRAFANA_CREDENTIAL_FILE: &str = "grafana.credential";
const RULES_PATH: &str = "/api/prometheus/grafana/api/v1/rules"; // not a path: a URL path
const RECONCILE_EVERY: Duration = Duration::from_secs(60);

const HEAD_MAX: u64 = 16 << 10;
const BODY_MAX: usize = 4 << 20;
/// From accepting a post to its last publish.
const REQUEST_DEADLINE: Duration = Duration::from_secs(3);

#[derive(Debug, Deserialize)]
pub struct Notification {
    pub alerts: Vec<Alert>,
}

#[derive(Debug, Deserialize)]
pub struct Alert {
    pub status: Status,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    #[serde(default)]
    pub annotations: BTreeMap<String, String>,
    #[serde(rename = "startsAt")]
    pub starts_at: String,
    /// Names one label set of the rule.
    pub fingerprint: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Firing,
    Resolved,
}

/// One firing rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule {
    title: String,
    /// The SOP the firing rule names.
    #[serde(default)]
    runbook: String,
    since: i64,
    /// When the firing label sets last changed.
    at: i64,
    /// Summary by label set, frozen at first sight: a summary carries readings.
    sets: BTreeMap<String, String>,
}

pub type Held = BTreeMap<String, Rule>;

/// What one notification did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Applied {
    /// Rule uids whose topic must be said again, firing or cleared.
    pub touched: BTreeSet<String>,
    /// Alerts that name no rule.
    pub unlabelled: usize,
}

pub fn apply(held: &mut Held, notification: &Notification, now: i64) -> Applied {
    let mut applied = Applied::default();
    for alert in &notification.alerts {
        let Some(uid) = alert.labels.get(RULE_LABEL).filter(|u| !u.is_empty()) else {
            applied.unlabelled += 1;
            continue;
        };
        applied.touched.insert(uid.clone());
        match alert.status {
            Status::Firing => fire(held, uid, alert, now),
            Status::Resolved => {
                let Some(rule) = held.get_mut(uid) else {
                    continue;
                };
                if rule.sets.remove(&alert.fingerprint).is_some() {
                    rule.at = now;
                }
                if rule.sets.is_empty() {
                    held.remove(uid);
                }
            }
        }
    }
    applied
}

fn fire(held: &mut Held, uid: &str, alert: &Alert, now: i64) {
    // An evaluation error's alertname is Grafana's own; `rulename` is then the rule's title.
    let title = ["rulename", "alertname"]
        .iter()
        .find_map(|l| alert.labels.get(*l))
        .map_or(uid, String::as_str);
    let started = epoch(&alert.starts_at).unwrap_or(now);
    let rule = held.entry(uid.to_string()).or_insert_with(|| Rule {
        title: title.to_string(),
        runbook: String::new(),
        since: started,
        at: now,
        sets: BTreeMap::new(),
    });
    if let Some(runbook) = alert.annotations.get("runbook").filter(|r| !r.is_empty()) {
        rule.runbook.clone_from(runbook);
    }
    if !rule.sets.contains_key(&alert.fingerprint) {
        rule.sets
            .insert(alert.fingerprint.clone(), summary(alert, title));
        rule.at = now;
    }
}

/// The alert's summary. An evaluation error renders the rule's template over no reading.
fn summary(alert: &Alert, title: &str) -> String {
    let annotation = |name: &str| alert.annotations.get(name).filter(|s| !s.is_empty());
    if alert.labels.get("alertname").map(String::as_str) == Some("DatasourceError") {
        let why = annotation("Error").map_or("no reason given", String::as_str);
        return format!("the rule could not be evaluated: {why}");
    }
    annotation("summary")
        .map_or(title, String::as_str)
        .to_string()
}

/// An RFC 3339 instant, with any fraction and offset, as epoch seconds.
fn epoch(instant: &str) -> Option<i64> {
    let civil = instant.get(..19)?;
    let zone = instant
        .get(19..)?
        .trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    let offset = match zone {
        "Z" => 0,
        _ => {
            let sign = match zone.get(..1)? {
                "+" => 1,
                "-" => -1,
                _ => return None,
            };
            let (h, m) = zone.get(1..)?.split_once(':')?;
            sign * (h.parse::<i64>().ok()? * 3600 + m.parse::<i64>().ok()? * 60)
        }
    };
    let utc = spira_desired_state::section::parse_rfc3339(&format!("{civil}Z"))?;
    Some(i64::try_from(utc).ok()? - offset)
}

pub fn topic(uid: &str) -> String {
    format!("alarm/grafana/{}", spira_pub::segment(uid))
}

/// The retained value of a firing rule.
pub fn value(rule: &Rule) -> Value {
    let summary = rule
        .sets
        .values()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join("; ");
    let mut value = json!({
        "text": format!("{}: {summary}", rule.title),
        "title": rule.title,
        "summary": summary,
        "state": "firing",
        "since": rule.since,
        "at": rule.at,
    });
    if !rule.runbook.is_empty() {
        value["runbook"] = json!(rule.runbook);
    }
    value
}

/// What Grafana says of one rule it holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Seen {
    pub firing: bool,
    /// Grafana has evaluated the rule since it started.
    pub evaluated: bool,
}

/// Grafana's rules by `spira_rule` label (the rule uid when it has none).
pub fn read_rules(body: &Value) -> Result<BTreeMap<String, Seen>, String> {
    let groups = body["data"]["groups"]
        .as_array()
        .ok_or("no rule groups in Grafana's answer")?;
    let mut seen = BTreeMap::new();
    for rule in groups
        .iter()
        .flat_map(|g| g["rules"].as_array().into_iter().flatten())
    {
        let Some(uid) = rule["labels"][RULE_LABEL]
            .as_str()
            .or_else(|| rule["uid"].as_str())
        else {
            continue;
        };
        let evaluated = rule["lastEvaluation"]
            .as_str()
            .is_some_and(|t| epoch(t).is_some_and(|e| e > 0));
        seen.insert(
            uid.to_string(),
            Seen {
                firing: rule["state"].as_str() == Some("firing"),
                evaluated,
            },
        );
    }
    Ok(seen)
}

/// Held rules Grafana reports gone, or evaluated and not firing.
pub fn ended(held: &Held, seen: &BTreeMap<String, Seen>) -> Vec<String> {
    held.keys()
        .filter(|uid| seen.get(*uid).is_none_or(|s| s.evaluated && !s.firing))
        .cloned()
        .collect()
}

fn fetch_rules(addr: &str, password: &str) -> Result<Value, String> {
    use base64::Engine as _;
    let login = base64::engine::general_purpose::STANDARD.encode(format!("admin:{password}"));
    ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(10))
        .build()
        .get(&format!("http://{addr}{RULES_PATH}"))
        .set("Authorization", &format!("Basic {login}"))
        .call()
        .map_err(|e| format!("Grafana at {addr}: {e}"))?
        .into_string()
        .map_err(|e| e.to_string())
        .and_then(|b| serde_json::from_str(&b).map_err(|e| e.to_string()))
        .map_err(|e| format!("Grafana at {addr}: {e}"))
}

/// Reads that all end at one instant, however slowly the bytes come.
struct Until<'a>(&'a TcpStream, Instant);

impl Read for Until<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let left = self.1.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        self.0.set_read_timeout(Some(left))?;
        self.0.read(buf)
    }
}

/// An HTTP status and why.
type Refusal = (u16, String);

pub struct Receiver {
    held: Mutex<Held>,
    /// What [`Publisher::on_connect`] says again; never held across a publish.
    said: Arc<Mutex<Held>>,
    state_path: PathBuf,
    credential: PathBuf,
    publisher: Publisher,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Receiver {
    pub fn new(
        publisher: Publisher,
        state_path: PathBuf,
        credential: PathBuf,
    ) -> Result<Receiver, String> {
        let held = load(&state_path)?;
        let said = Arc::new(Mutex::new(held.clone()));
        publisher.resident_for(&[FAMILY]);
        publisher.ended_values(Ended::Clears, &[FAMILY]);
        let again = said.clone();
        publisher.on_connect(move |out| {
            for (uid, rule) in lock(&again).iter() {
                if let Err(e) = out.publish(Class::State, &topic(uid), &value(rule)) {
                    eprintln!("grafana-alarms: {uid} not said again: {e}");
                }
            }
        });
        // A broker that is down is connected to once it is back.
        let _ = publisher.connect();
        Ok(Receiver {
            held: Mutex::new(held),
            said,
            state_path,
            credential,
            publisher,
        })
    }

    /// Publishes what `body` changes. Nothing is remembered that the broker did not take, so
    /// Grafana's retry says it again.
    fn deliver(&self, body: &[u8], now: i64, end: Instant) -> Result<(), Refusal> {
        let notification: Notification = serde_json::from_slice(body)
            .map_err(|e| (400, format!("not a Grafana notification: {e}")))?;
        let mut held = lock(&self.held);
        let mut next = held.clone();
        let applied = apply(&mut next, &notification, now);
        for uid in &applied.touched {
            if Instant::now() >= end {
                return Err((503, "out of time before every rule was published".into()));
            }
            let value = next.get(uid).map(value);
            spira_pub::report::retain_on(&self.publisher, &topic(uid), value.as_ref())
                .map_err(|e| (503, format!("{} not published: {e}", topic(uid))))?;
        }
        save(&self.state_path, &next).map_err(|e| (503, e))?;
        *lock(&self.said) = next.clone();
        *held = next;
        if applied.unlabelled > 0 {
            return Err((
                400,
                format!(
                    "{} alert(s) carry no {RULE_LABEL} label and reached no topic",
                    applied.unlabelled
                ),
            ));
        }
        Ok(())
    }

    /// Clears every held rule Grafana no longer reports firing. Nothing is dropped that the broker
    /// did not take.
    pub fn drop_ended(&self, seen: &BTreeMap<String, Seen>) -> Result<usize, String> {
        let mut held = lock(&self.held);
        let gone = ended(&held, seen);
        if gone.is_empty() {
            return Ok(0);
        }
        let mut next = held.clone();
        for uid in &gone {
            spira_pub::report::retain_on(&self.publisher, &topic(uid), None)
                .map_err(|e| format!("{} not cleared: {e}", topic(uid)))?;
            next.remove(uid);
        }
        save(&self.state_path, &next)?;
        *lock(&self.said) = next.clone();
        *held = next;
        Ok(gone.len())
    }

    fn reconcile(&self, grafana: &str, password_file: &Path) -> Result<usize, String> {
        let password = std::fs::read_to_string(password_file)
            .map_err(|e| format!("{}: {e}", password_file.display()))?;
        let seen = read_rules(&fetch_rules(grafana, password.trim())?)?;
        self.drop_ended(&seen)
    }

    fn token(&self) -> Result<String, Refusal> {
        match std::fs::read_to_string(&self.credential) {
            Ok(t) if !t.trim().is_empty() => Ok(t.trim().to_string()),
            Ok(_) => Err((503, format!("{} is empty", self.credential.display()))),
            Err(e) => Err((503, format!("{}: {e}", self.credential.display()))),
        }
    }

    fn request(&self, stream: &TcpStream, now: i64, end: Instant) -> Result<(), Refusal> {
        let bad = |why: &str| (400, why.to_string());
        let mut reader = BufReader::new(Until(stream, end));
        let mut head = (&mut reader).take(HEAD_MAX);
        let mut line = String::new();
        head.read_line(&mut line)
            .map_err(|_| bad("unreadable request"))?;
        if !line.starts_with("POST ") {
            return Err((405, "only POST".into()));
        }
        let (mut length, mut bearer) = (None, None);
        loop {
            line.clear();
            head.read_line(&mut line)
                .map_err(|_| bad("unreadable headers"))?;
            if line == "\r\n" || line == "\n" {
                break;
            }
            let Some((name, v)) = line.split_once(':') else {
                return Err(bad("unterminated or malformed headers"));
            };
            match name.to_ascii_lowercase().as_str() {
                "content-length" => length = v.trim().parse::<usize>().ok(),
                "authorization" => bearer = v.trim().strip_prefix("Bearer ").map(str::to_string),
                _ => {}
            }
        }
        if bearer != Some(self.token()?) {
            return Err((401, "no valid bearer token".into()));
        }
        let length = length
            .filter(|n| *n <= BODY_MAX)
            .ok_or_else(|| bad("no usable content-length"))?;
        let mut body = vec![0; length];
        reader
            .read_exact(&mut body)
            .map_err(|_| bad("short body"))?;
        self.deliver(&body, now, end)
    }

    fn answer(&self, mut stream: TcpStream) {
        let end = Instant::now() + REQUEST_DEADLINE;
        if let Err(e) = stream.set_write_timeout(Some(REQUEST_DEADLINE)) {
            eprintln!("grafana-alarms: {e}");
            return;
        }
        let now = spira_config::vtime::now_epoch() as i64;
        let status = match self.request(&stream, now, end) {
            Ok(()) => 200,
            Err((status, why)) => {
                eprintln!("grafana-alarms: {status}: {why}");
                status
            }
        };
        let reply =
            format!("HTTP/1.1 {status} -\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        if let Err(e) = stream.write_all(reply.as_bytes()) {
            eprintln!("grafana-alarms: reply not sent: {e}");
        }
        // Closing over unread bytes resets the connection, and the sender loses the status.
        let _ = stream.shutdown(Shutdown::Write);
        let _ = std::io::copy(&mut Until(&stream, end), &mut std::io::sink());
    }
}

fn load(path: &Path) -> Result<Held, String> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Held::new()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

fn save(path: &Path, held: &Held) -> Result<(), String> {
    let next = path.with_extension("tmp");
    let why = |e: std::io::Error| format!("{}: {e}", path.display());
    std::fs::write(&next, json!(held).to_string()).map_err(why)?;
    std::fs::rename(&next, path).map_err(why)
}

/// `spec` (`ip:port`, or `auto:PORT` for this host's routed address) as the address to bind.
pub fn listen_addr(spec: &str) -> Result<String, String> {
    if spec.trim().is_empty() {
        return Err(format!("{ADDR_KEY} is empty (auto:PORT, or ip:port)"));
    }
    let addr = spira_config::hostaddr::resolve_hostport(spec)?;
    let host = addr.rsplit_once(':').map_or("", |(host, _)| host);
    if ["", "0.0.0.0", "::", "[::]", "*"].contains(&host) {
        return Err(format!(
            "{ADDR_KEY}={spec:?} is a wildcard or names no host"
        ));
    }
    if addr
        .rsplit_once(':')
        .is_none_or(|(_, p)| p.parse::<u16>().is_err())
    {
        return Err(format!("{ADDR_KEY}={spec:?} has no numeric port"));
    }
    Ok(addr)
}

/// A socket that reads once for each change of an address or route.
#[cfg(not(target_os = "linux"))]
fn address_events() -> std::io::Result<OwnedFd> {
    let socket = spira_provider_sdk::host::address_changes()?;
    // SAFETY: clears the flags of a descriptor this frame owns; `next_event` waits in `recv`.
    match unsafe { libc::fcntl(socket.as_raw_fd(), libc::F_SETFL, 0) } {
        -1 => Err(std::io::Error::last_os_error()),
        _ => Ok(socket),
    }
}

/// A netlink socket that reads once for each change of an IPv4 address or route.
#[cfg(target_os = "linux")]
fn address_events() -> std::io::Result<OwnedFd> {
    // SAFETY: socket(2) returns a descriptor nothing else owns, or -1.
    let fd = unsafe {
        libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_RAW | libc::SOCK_CLOEXEC,
            libc::NETLINK_ROUTE,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: fd is the open descriptor just returned.
    let socket: OwnedFd = unsafe { std::os::fd::FromRawFd::from_raw_fd(fd) };
    // SAFETY: sockaddr_nl is plain data, valid zeroed; bind reads exactly its size.
    let bound = unsafe {
        let mut at: libc::sockaddr_nl = std::mem::zeroed();
        at.nl_family = libc::AF_NETLINK as libc::sa_family_t;
        at.nl_groups = (libc::RTMGRP_IPV4_IFADDR | libc::RTMGRP_IPV4_ROUTE) as u32;
        libc::bind(
            socket.as_raw_fd(),
            std::ptr::addr_of!(at).cast(),
            std::mem::size_of_val(&at) as libc::socklen_t,
        )
    };
    if bound < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(socket)
}

fn next_event(socket: &OwnedFd) -> std::io::Result<()> {
    let mut buf = [0u8; 4096];
    // SAFETY: recv writes at most buf.len() bytes into buf.
    let n = unsafe { libc::recv(socket.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), 0) };
    if n < 0 {
        let e = std::io::Error::last_os_error();
        // A burst that overran the socket is itself a change.
        if e.raw_os_error() != Some(libc::ENOBUFS) {
            return Err(e);
        }
    }
    Ok(())
}

/// Returns why `bound` must be given up: `resolve` now answers another address. A host between
/// addresses resolves nothing, which is waited out.
fn until_moved(
    bound: &str,
    resolve: impl Fn() -> Result<String, String>,
    mut next: impl FnMut() -> std::io::Result<()>,
) -> String {
    loop {
        match resolve() {
            Ok(now) if now != bound => {
                return format!("this host's address moved from {bound} to {now}")
            }
            _ => {}
        }
        if let Err(e) = next() {
            return format!("address changes cannot be watched: {e}");
        }
    }
}

/// Serves Grafana's notifications until the process is stopped, or, for an `auto` address, until
/// it moves: the restart that follows rebinds, and takes Grafana with it to re-read the target.
pub fn serve(cfg: &dyn Fn(&str) -> Result<String, String>) -> Result<(), String> {
    let spec = cfg(ADDR_KEY)?;
    // Subscribed before resolving, so no change falls between the two.
    let events = match spec.trim().starts_with(spira_config::hostaddr::AUTO) {
        true => Some(address_events().map_err(|e| format!("address changes: {e}"))?),
        false => None,
    };
    let addr = listen_addr(&spec)?;
    let dir = |key: &str| match cfg(key)? {
        d if d.is_empty() => Err(format!("{key} is empty")),
        d => Ok(PathBuf::from(d)),
    };
    let publisher = Publisher::from_config("grafana-alarms", cfg).map_err(|e| e.to_string())?;
    let receiver = Arc::new(Receiver::new(
        publisher,
        dir("SPIRA_RUN")?.join(STATE_FILE),
        dir("SPIRA_METRICS_DATA")?.join(CREDENTIAL_FILE),
    )?);
    let grafana = cfg(GRAFANA_ADDR_KEY)?;
    if !grafana.trim().is_empty() {
        let password = dir("SPIRA_METRICS_DATA")?.join(GRAFANA_CREDENTIAL_FILE);
        let receiver = receiver.clone();
        std::thread::spawn(move || loop {
            match receiver.reconcile(grafana.trim(), &password) {
                Ok(0) => {}
                Ok(n) => eprintln!("grafana-alarms: {n} ended alarm(s) cleared"),
                Err(e) => eprintln!("grafana-alarms: not reconciled: {e}"),
            }
            std::thread::sleep(RECONCILE_EVERY);
        });
    }
    let listener = TcpListener::bind(&addr).map_err(|e| format!("{ADDR_KEY}={addr}: {e}"))?;
    let bound = listener.local_addr().map_err(|e| e.to_string())?;
    println!("grafana-alarms: listening on {bound}");
    let accept = move || {
        for stream in listener.incoming() {
            match stream {
                Ok(stream) => {
                    let receiver = receiver.clone();
                    std::thread::spawn(move || receiver.answer(stream));
                }
                Err(e) => eprintln!("grafana-alarms: accept: {e}"),
            }
        }
    };
    let Some(events) = events else {
        accept();
        return Ok(());
    };
    std::thread::spawn(accept);
    Err(until_moved(
        &addr,
        || listen_addr(&spec),
        || next_event(&events),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(status: &str, starts_at: &str, summary: &str) -> Notification {
        serde_json::from_value(json!({"alerts": [{
            "status": status,
            "labels": {RULE_LABEL: "r", "alertname": "T"},
            "annotations": {"summary": summary},
            "startsAt": starts_at,
            "fingerprint": "f",
        }]}))
        .unwrap()
    }

    #[test_id(typ9nve)]
    #[test]
    fn a_repeat_keeps_the_first_reading_and_time() {
        let mut held = Held::new();
        apply(
            &mut held,
            &note("firing", "1970-01-01T00:01:00Z", "90s"),
            100,
        );
        let first = value(&held["r"]);
        apply(
            &mut held,
            &note("firing", "1970-01-01T00:09:00Z", "95s"),
            900,
        );
        assert_eq!(value(&held["r"]), first);
        assert_eq!(
            (first["since"].as_i64(), first["summary"].as_str()),
            (Some(60), Some("90s"))
        );
    }

    #[test_id(t7n678i)]
    #[test]
    fn a_rule_that_could_not_be_evaluated_says_so_and_not_its_empty_template() {
        let errored = serde_json::from_value(json!({"alerts": [{
            "status": "firing",
            "labels": {RULE_LABEL: "r", "alertname": "DatasourceError", "rulename": "T"},
            "annotations": {"summary": "took %!f(<nil>)s", "Error": "data source not found"},
            "startsAt": "1970-01-01T00:01:00Z",
            "fingerprint": "f",
        }]}))
        .unwrap();
        let mut held = Held::new();
        apply(&mut held, &errored, 100);
        let value = value(&held["r"]);
        assert_eq!(value["title"], "T");
        assert_eq!(
            value["summary"],
            "the rule could not be evaluated: data source not found"
        );
    }

    #[test_id(tod5uxy)]
    #[test]
    fn an_instant_with_a_fraction_and_offset_is_read_as_utc() {
        assert_eq!(epoch("1970-01-01T02:00:00.123456789+02:00"), Some(0));
        assert_eq!(epoch("1969-12-31T23:00:00-01:00"), None);
        assert_eq!(epoch("1970-01-01T00:00:00-01:00"), Some(3600));
        assert_eq!(epoch("yesterday"), None);
    }

    #[test_id(t1bkudd)]
    #[test]
    fn a_wildcard_or_missing_address_is_refused_by_the_key() {
        for spec in ["", "0.0.0.0:9433", "[::]:9433", "*:9433", ":9433"] {
            assert!(listen_addr(spec).unwrap_err().contains(ADDR_KEY), "{spec}");
        }
        assert_eq!(listen_addr("192.0.2.7:9433").unwrap(), "192.0.2.7:9433");
    }

    #[test_id(tukzh0u)]
    #[test]
    fn a_moved_address_is_given_up_and_a_host_between_addresses_is_waited_out() {
        let answers = std::cell::RefCell::new(vec![
            Ok("192.0.2.2:1".to_string()),
            Err("no route".to_string()),
            Ok("192.0.2.1:1".to_string()),
        ]);
        let why = until_moved(
            "192.0.2.1:1",
            || answers.borrow_mut().pop().unwrap(),
            || Ok(()),
        );
        assert!(why.contains("to 192.0.2.2:1"), "{why}");
        assert!(answers.borrow().is_empty());
    }

    fn rules(rule: Value) -> Value {
        json!({"status": "success", "data": {"groups": [{"rules": [rule]}]}})
    }

    fn rule(state: &str, evaluated: &str) -> Value {
        json!({"uid": "u", "labels": {RULE_LABEL: "r"}, "state": state, "lastEvaluation": evaluated})
    }

    #[test_id(tg9endx)]
    #[test]
    fn a_held_rule_is_ended_only_on_grafanas_word_that_it_is_not_firing() {
        let mut held = Held::new();
        apply(&mut held, &note("firing", "1970-01-01T00:01:00Z", "s"), 100);
        let ended_by = |body: Value| ended(&held, &read_rules(&body).unwrap());
        let now = "2026-12-20T00:00:00Z";

        assert_eq!(ended_by(rules(rule("inactive", now))), ["r"]);
        assert_eq!(ended_by(json!({"data": {"groups": []}})), ["r"]);
        assert!(ended_by(rules(rule("firing", now))).is_empty());
        assert!(ended_by(rules(rule("inactive", "0001-01-01T00:00:00Z"))).is_empty());
        assert!(read_rules(&json!({"status": "error"})).is_err());
    }

    #[test_id(tn3ejkf)]
    #[test]
    fn the_receiver_declares_its_alarms_cleared_when_the_rule_ends() {
        let dir = testkit::TempDir::new("grafana-declares");
        let publisher = Publisher::offline("grafana-alarms").unwrap();
        let receiver =
            Receiver::new(publisher, dir.join("state.json"), dir.join("credential")).unwrap();
        assert_eq!(
            receiver.publisher.up_record()["ended"],
            json!({FAMILY: "clears"}),
        );
    }
}
