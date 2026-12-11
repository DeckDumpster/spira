//! One OTLP log record per unit of work, sent to the local Collector over OTLP/HTTP from a bounded
//! queue. The attributes are an open set the caller supplies; nothing here names a key.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::common::v1::{
    any_value::Value, AnyValue, ArrayValue, InstrumentationScope, KeyValue,
};
use opentelemetry_proto::tonic::logs::v1::{LogRecord, ResourceLogs, ScopeLogs, SeverityNumber};
use opentelemetry_proto::tonic::resource::v1::Resource;
use prost::Message;

use crate::push::{Bounds, Lost, Push};

static QUEUE_DROPPED: AtomicU64 = AtomicU64::new(0);

static PUSH_LOST: Lost = Lost::new();

/// Records refused by a full or closed queue (`LogQueue` or `LogPush`) since this process started.
pub fn queue_dropped() -> u64 {
    QUEUE_DROPPED.load(Ordering::Relaxed) + PUSH_LOST.refused()
}

/// Records a `LogPush` could not deliver since this process started.
pub fn push_failed() -> u64 {
    PUSH_LOST.failed()
}

/// How many records one request carries at most.
const BATCH: usize = 512;

/// An OTLP attribute value: a scalar or an array of one scalar type.
#[derive(Clone, Debug, PartialEq)]
pub enum Attr {
    Str(String),
    Int(i64),
    Float(f64),
    Bool(bool),
    Strs(Vec<String>),
    Ints(Vec<i64>),
    Floats(Vec<f64>),
    Bools(Vec<bool>),
}

fn any(v: Value) -> AnyValue {
    AnyValue { value: Some(v) }
}

fn array<T>(items: &[T], f: impl Fn(&T) -> Value) -> Value {
    Value::ArrayValue(ArrayValue {
        values: items.iter().map(|i| any(f(i))).collect(),
    })
}

impl Attr {
    fn value(&self) -> Value {
        match self {
            Attr::Str(s) => Value::StringValue(s.clone()),
            Attr::Int(i) => Value::IntValue(*i),
            Attr::Float(f) => Value::DoubleValue(*f),
            Attr::Bool(b) => Value::BoolValue(*b),
            Attr::Strs(v) => array(v, |s| Value::StringValue(s.clone())),
            Attr::Ints(v) => array(v, |i| Value::IntValue(*i)),
            Attr::Floats(v) => array(v, |f| Value::DoubleValue(*f)),
            Attr::Bools(v) => array(v, |b| Value::BoolValue(*b)),
        }
    }
}

/// What a sink waits at process exit for its queued records to reach the Collector.
const EXIT_BOUND: Duration = Duration::from_secs(2);
const SINK_DEADLINE: Duration = Duration::from_secs(2);
const SINK_QUEUE: usize = 4096;

type Pushes = Vec<((String, String), Arc<LogPush>)>;

static PUSHES: Mutex<Pushes> = Mutex::new(Vec::new());
static EXIT_HOOK: Once = Once::new();

extern "C" fn drain_at_exit() {
    drain(EXIT_BOUND);
}

/// The process's one push queue for this endpoint and service; `None` where the endpoint is empty.
fn push_for(endpoint: &str, service: &str) -> Option<Arc<LogPush>> {
    let endpoint = endpoint.trim();
    if endpoint.is_empty() {
        return None;
    }
    EXIT_HOOK.call_once(|| {
        // SAFETY: `drain_at_exit` is an `extern "C" fn()` that touches only statics.
        unsafe { libc::atexit(drain_at_exit) };
    });
    let mut all = PUSHES.lock().unwrap_or_else(|e| e.into_inner());
    let key = (endpoint.to_string(), service.to_string());
    if let Some((_, p)) = all.iter().find(|(k, _)| *k == key) {
        return Some(p.clone());
    }
    let p = Arc::new(LogPush::new(endpoint, service, SINK_DEADLINE, SINK_QUEUE));
    all.push((key, p.clone()));
    Some(p)
}

/// Waits at most `bound` for every record a sink has queued to be delivered or dropped. A process
/// that emits and ends calls it last; the exit of one that does not calls it with a bound of its own.
pub fn drain(bound: Duration) {
    let all: Vec<_> = PUSHES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .map(|(_, p)| p.clone())
        .collect();
    let end = std::time::Instant::now() + bound;
    for p in all {
        p.flush(end.saturating_duration_since(std::time::Instant::now()));
    }
}

/// Sends records for one service to the Collector at `endpoint`; an empty endpoint sends nothing.
pub struct LogSink {
    endpoint: String,
    service: String,
}

impl LogSink {
    pub fn new(endpoint: &str, service: &str) -> LogSink {
        LogSink {
            endpoint: endpoint.to_string(),
            service: service.to_string(),
        }
    }

    /// Moves the writes to one thread behind a queue of `cap` records.
    pub fn queue(self, cap: usize) -> LogQueue {
        self.queue_then(cap, |_, _| {})
    }

    /// As `queue`, and `then` runs on the writer thread after each record is written.
    pub fn queue_then(
        self,
        cap: usize,
        then: impl Fn(&str, &[(String, Attr)]) + Send + 'static,
    ) -> LogQueue {
        let (tx, rx) = sync_channel::<Queued>(cap);
        let spawned = std::thread::Builder::new()
            .name("otel-log-writer".into())
            .spawn(move || {
                while let Ok(Queued {
                    body,
                    mut attrs,
                    write,
                }) = rx.recv()
                {
                    if write {
                        let lost = queue_dropped() + push_failed();
                        attrs.push((
                            "telemetry.dropped".into(),
                            Attr::Int(i64::try_from(lost).unwrap_or(i64::MAX)),
                        ));
                        self.emit(&body, &attrs);
                    }
                    then(&body, &attrs);
                }
            });
        if spawned.is_err() {
            QUEUE_DROPPED.fetch_add(1, Ordering::Relaxed);
        }
        LogQueue {
            tx,
            writer: spawned.ok(),
        }
    }

    /// Queues one record at the current time; never blocks, and a record lost is counted.
    pub fn emit(&self, body: &str, attrs: &[(String, Attr)]) {
        self.write(body, attrs, SystemTime::now());
    }

    pub fn write(&self, body: &str, attrs: &[(String, Attr)], now: SystemTime) {
        if let Some(push) = push_for(&self.endpoint, &self.service) {
            push.emit_at(body, attrs, now);
        }
    }
}

fn request(
    service: &str,
    body: &str,
    attrs: &[(String, Attr)],
    now: SystemTime,
) -> ExportLogsServiceRequest {
    let t = now
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_nanos() as u64;
    let attributes = attrs
        .iter()
        .map(|(k, v)| KeyValue {
            key: k.clone(),
            value: Some(any(v.value())),
        })
        .collect();
    export(service, vec![record(body, attributes, t)])
}

/// One info record at `time_unix_nano`.
pub(crate) fn record(body: &str, attributes: Vec<KeyValue>, time_unix_nano: u64) -> LogRecord {
    LogRecord {
        time_unix_nano,
        observed_time_unix_nano: time_unix_nano,
        severity_number: SeverityNumber::Info as i32,
        body: Some(any(Value::StringValue(body.into()))),
        attributes,
        ..Default::default()
    }
}

pub(crate) fn export(service: &str, log_records: Vec<LogRecord>) -> ExportLogsServiceRequest {
    ExportLogsServiceRequest {
        resource_logs: vec![ResourceLogs {
            resource: Some(Resource {
                attributes: vec![crate::kv_str("service.name", service)],
                ..Default::default()
            }),
            scope_logs: vec![ScopeLogs {
                scope: Some(InstrumentationScope {
                    name: "spira-otel".into(),
                    ..Default::default()
                }),
                log_records,
                ..Default::default()
            }],
            ..Default::default()
        }],
    }
}

struct Queued {
    body: String,
    attrs: Vec<(String, Attr)>,
    write: bool,
}

/// A `LogSink` behind a bounded queue: `emit` never blocks, and a record it cannot take is counted.
pub struct LogQueue {
    tx: SyncSender<Queued>,
    writer: Option<std::thread::JoinHandle<()>>,
}

impl LogQueue {
    /// Stops taking records and returns once every queued one is written.
    pub fn close(self) {
        drop(self.tx);
        if let Some(w) = self.writer {
            let _ = w.join();
        }
        drain(EXIT_BOUND);
    }

    pub fn emit(&self, body: &str, attrs: &[(String, Attr)]) {
        self.send(body, attrs, true);
    }

    /// Hands the record to the writer thread's `then` hook alone: it is not written.
    pub fn pass_on(&self, body: &str, attrs: &[(String, Attr)]) {
        self.send(body, attrs, false);
    }

    fn send(&self, body: &str, attrs: &[(String, Attr)], write: bool) {
        let record = Queued {
            body: body.into(),
            attrs: attrs.to_vec(),
            write,
        };
        if let Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) = self.tx.try_send(record)
        {
            QUEUE_DROPPED.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Records pushed to the local OpenTelemetry Collector over OTLP/HTTP from one thread behind a
/// bounded queue. `emit` never blocks; a record that cannot be queued or delivered is counted.
pub struct LogPush {
    queue: Option<Push<ExportLogsServiceRequest>>,
    service: String,
}

impl LogPush {
    /// `endpoint` is `http://host:port` (or `host:port`); empty disables the sink. `deadline`
    /// bounds one request, `cap` the records waiting for the writer.
    pub fn new(endpoint: &str, service: &str, deadline: Duration, cap: usize) -> LogPush {
        let addr = crate::vlogs::host_port(endpoint.trim());
        let queue = (!addr.is_empty()).then(|| {
            let bounds = Bounds {
                items: Some(cap),
                bytes: None,
                batch: Some(BATCH),
                tick: None,
            };
            Push::new("otel-log-push", bounds, Some(&PUSH_LOST), move |records| {
                merged(records).is_none_or(|request| {
                    crate::metrics::post(
                        &addr,
                        crate::LOGS_PATH,
                        &request.encode_to_vec(),
                        deadline,
                    )
                    .is_ok()
                })
            })
        });
        LogPush {
            queue,
            service: service.to_string(),
        }
    }

    pub fn emit(&self, body: &str, attrs: &[(String, Attr)]) {
        self.emit_at(body, attrs, SystemTime::now());
    }

    pub fn emit_at(&self, body: &str, attrs: &[(String, Attr)], at: SystemTime) {
        let Some(queue) = &self.queue else { return };
        let request = request(&self.service, body, attrs, at);
        let len = request.encoded_len();
        queue.emit(request, len);
    }

    /// Returns once what is queued has been sent or dropped, or `bound` passes.
    pub fn flush(&self, bound: Duration) {
        if let Some(queue) = &self.queue {
            queue.flush(bound);
        }
    }

    /// Stops taking records, waits at most `bound` for the queue to drain, and returns how many
    /// emitted records were not delivered.
    pub fn close(self, bound: Duration) -> u64 {
        self.queue.map_or(0, |queue| queue.close(bound))
    }
}

/// One request carrying the records of every request given, in order.
fn merged(requests: Vec<ExportLogsServiceRequest>) -> Option<ExportLogsServiceRequest> {
    requests.into_iter().reduce(|mut batch, next| {
        let records = next
            .resource_logs
            .into_iter()
            .flat_map(|r| r.scope_logs)
            .flat_map(|s| s.log_records);
        if let Some(scope) = batch
            .resource_logs
            .first_mut()
            .and_then(|r| r.scope_logs.first_mut())
        {
            scope.log_records.extend(records);
        }
        batch
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(txklxml)]
    #[test]
    fn every_file_tailing_receiver_polls_every_ten_seconds() {
        let paths = crate::test_yaml::paths(include_str!("../../spira/metrics/collector.yaml"));
        let tailing: Vec<&str> = paths
            .iter()
            .filter_map(|(k, _)| k.strip_prefix("receivers."))
            .filter(|r| r.starts_with("otlpjsonfile") && !r.contains('.'))
            .collect();
        assert_eq!(tailing.len(), 1, "{tailing:?}");
        for name in tailing {
            assert!(
                paths.contains(&(format!("receivers.{name}.poll_interval"), "10s".to_string())),
                "{name}"
            );
        }
    }

    #[test_id(tuzwc75)]
    #[test]
    fn a_record_carries_every_attribute_it_was_given_with_its_type() {
        let fake = crate::fixture::Collector::start();
        let s = LogSink::new(fake.addr(), "svc");
        s.write(
            "dispatch",
            &[
                ("a.b".into(), Attr::Int(3)),
                ("c".into(), Attr::Strs(vec!["x".into()])),
                ("e".into(), Attr::Bool(true)),
            ],
            SystemTime::now(),
        );
        drain(CAP);
        let r = fake.events();
        assert_eq!(r.len(), 1);
        assert_eq!(
            (r[0].service.as_str(), r[0].body.as_str()),
            ("svc", "dispatch")
        );
        assert_eq!(r[0].attr("a.b"), Some(&Attr::Int(3)));
        assert_eq!(r[0].attr("c"), Some(&Attr::Strs(vec!["x".into()])));
        assert_eq!(r[0].attr("e"), Some(&Attr::Bool(true)));
    }

    #[test_id(tkd3o9a)]
    #[test]
    fn a_sink_with_an_empty_endpoint_sends_nothing() {
        let fake = crate::fixture::Collector::start();
        LogSink::new("", "svc").write("x", &[], SystemTime::now());
        drain(CAP);
        assert!(fake.events().is_empty());
    }

    /// A cap on a wait for the fixture's own signal.
    const CAP: Duration = Duration::from_secs(30);

    fn attrs_of(n: i64) -> Vec<(String, Attr)> {
        vec![
            ("n".into(), Attr::Int(n)),
            ("s".into(), Attr::Str(format!("v{n}"))),
            ("f".into(), Attr::Float(1.5)),
            ("b".into(), Attr::Bool(true)),
            ("e".into(), Attr::Str(String::new())),
        ]
    }

    #[test_id(t8o9ige)]
    #[test]
    fn the_push_sink_delivers_every_record_with_every_attribute() {
        let fake = crate::fixture::Collector::start();
        let sink = LogPush::new(fake.addr(), "svc", CAP, 4096);
        for n in 0..700 {
            sink.emit("ev", &attrs_of(n));
        }
        assert_eq!(sink.close(CAP), 0);
        let got = fake.events();
        assert_eq!(got.len(), 700, "more than one batch arrives whole");
        for (n, r) in got.iter().enumerate() {
            assert_eq!((r.service.as_str(), r.body.as_str()), ("svc", "ev"));
            assert_eq!(r.attrs, attrs_of(n as i64));
        }
    }

    #[test_id(thc8sx6)]
    #[test]
    fn a_collector_that_never_answers_costs_the_caller_nothing_and_counts_the_loss() {
        let silent = crate::fixture::Collector::hanging();
        // A request deadline past the test's own: an `emit` that waited on it would never return.
        let patient = LogPush::new(silent.addr(), "svc", Duration::from_secs(3600), 16);
        patient.emit("ev", &attrs_of(1));
        assert!(
            silent.wait_until(|p| !p.is_empty(), CAP),
            "positive control: the request is on the wire"
        );
        assert_eq!(
            patient.close(Duration::from_millis(10)),
            1,
            "close is bounded too, and what it left is lost"
        );
        let failed = push_failed();
        let hurried = LogPush::new(silent.addr(), "svc", Duration::from_millis(20), 16);
        hurried.emit("ev", &attrs_of(2));
        assert_eq!(hurried.close(CAP), 1);
        assert!(push_failed() > failed);
    }

    #[test_id(tot2cuf)]
    #[test]
    fn a_full_queue_drops_and_counts() {
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let sink = LogPush::new(
            &silent.local_addr().unwrap().to_string(),
            "svc",
            Duration::from_millis(100),
            1,
        );
        let before = queue_dropped();
        for n in 0..2000 {
            sink.emit("ev", &attrs_of(n));
        }
        assert!(queue_dropped() > before);
        assert_eq!(
            sink.close(Duration::from_secs(5)),
            2000,
            "every record was lost, none twice"
        );
    }

    #[test_id(t1sae8v)]
    #[test]
    fn an_empty_endpoint_sends_nothing_and_loses_nothing() {
        let sink = LogPush::new("  ", "svc", Duration::from_millis(50), 1);
        sink.emit("ev", &[]);
        sink.emit("ev", &[]);
        assert_eq!(sink.close(Duration::from_millis(50)), 0);
    }
}
