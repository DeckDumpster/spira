//! Grafana's webhook notifications held as one retained `alarm/grafana/<rule uid>` per firing rule.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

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

const HEAD_MAX: u64 = 16 << 10;
const BODY_MAX: usize = 4 << 20;
const CLIENT_DEADLINE: Duration = Duration::from_secs(10);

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
        since: started,
        at: now,
        sets: BTreeMap::new(),
    });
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
    json!({
        "text": format!("{}: {summary}", rule.title),
        "title": rule.title,
        "summary": summary,
        "state": "firing",
        "since": rule.since,
        "at": rule.at,
    })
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
    pub fn deliver(&self, body: &[u8], now: i64) -> Result<(), Refusal> {
        let notification: Notification = serde_json::from_slice(body)
            .map_err(|e| (400, format!("not a Grafana notification: {e}")))?;
        let mut held = lock(&self.held);
        let mut next = held.clone();
        let applied = apply(&mut next, &notification, now);
        for uid in &applied.touched {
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

    fn token(&self) -> Result<String, Refusal> {
        match std::fs::read_to_string(&self.credential) {
            Ok(t) if !t.trim().is_empty() => Ok(t.trim().to_string()),
            Ok(_) => Err((503, format!("{} is empty", self.credential.display()))),
            Err(e) => Err((503, format!("{}: {e}", self.credential.display()))),
        }
    }

    fn request(&self, stream: &TcpStream, now: i64) -> Result<(), Refusal> {
        let bad = |why: &str| (400, why.to_string());
        let mut reader = BufReader::new(stream);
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
        self.deliver(&body, now)
    }

    fn answer(&self, mut stream: TcpStream) {
        let timed = stream
            .set_read_timeout(Some(CLIENT_DEADLINE))
            .and_then(|()| stream.set_write_timeout(Some(CLIENT_DEADLINE)));
        if let Err(e) = timed {
            eprintln!("grafana-alarms: {e}");
            return;
        }
        let now = spira_config::vtime::now_epoch() as i64;
        let status = match self.request(&stream, now) {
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
    Ok(addr)
}

/// Serves Grafana's notifications until the process is stopped.
pub fn serve(cfg: &dyn Fn(&str) -> Result<String, String>) -> Result<(), String> {
    let addr = listen_addr(&cfg(ADDR_KEY)?)?;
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
    let listener = TcpListener::bind(&addr).map_err(|e| format!("{ADDR_KEY}={addr}: {e}"))?;
    let bound = listener.local_addr().map_err(|e| e.to_string())?;
    println!("grafana-alarms: listening on {bound}");
    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                let receiver = receiver.clone();
                std::thread::spawn(move || receiver.answer(stream));
            }
            Err(e) => eprintln!("grafana-alarms: accept: {e}"),
        }
    }
    Ok(())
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
}
