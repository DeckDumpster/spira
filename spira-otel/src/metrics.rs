//! Fire-and-forget OTLP metrics, each point a timestamped Gauge sample (the store drops delta sums and histograms), pushed straight to a Prometheus-compatible store (VictoriaMetrics
//! `/opentelemetry/v1/metrics`), protobuf over plain HTTP. Every phase has a deadline; a failed
//! push is counted in `push_failed()`, never returned, and never touches the producer's durable record.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::common::v1::{
    any_value::Value, AnyValue, InstrumentationScope, KeyValue,
};
use opentelemetry_proto::tonic::metrics::v1::{
    metric::Data, number_data_point::Value as Num, Gauge, Metric, NumberDataPoint, ResourceMetrics,
    ScopeMetrics,
};
use opentelemetry_proto::tonic::resource::v1::Resource;
use prost::Message;

pub mod process;

use crate::push::{Bounds, Lost, Push};

static QUEUE_LOST: Lost = Lost::new();
static PUSH_FAILED: AtomicU64 = AtomicU64::new(0);

pub const PATH: &str = "/opentelemetry/v1/metrics"; // not a path: OTLP metrics URL path

/// Pushes pending metrics lost to a connect, write, read or status error since this process started.
pub fn push_failed() -> u64 {
    PUSH_FAILED.load(Ordering::Relaxed) + QUEUE_LOST.total()
}

#[derive(Clone, Copy)]
pub enum Point<'a> {
    /// One event sample of `value` (sum it over a window to count).
    Count { name: &'a str, value: u64 },
    /// One duration sample in seconds.
    Seconds { name: &'a str, value: f64 },
    /// A gauge: the latest value of `name`.
    Gauge { name: &'a str, value: f64 },
}

#[derive(Clone)]
pub struct MetricsSink {
    endpoint: Option<String>,
    service: String,
    deadline: Duration,
}

impl MetricsSink {
    /// `endpoint` is `http://host:port` (or `host:port`); empty or `None` disables the sink.
    pub fn new(endpoint: Option<&str>, service: &str, deadline: Duration) -> MetricsSink {
        let endpoint = endpoint.map(str::trim).filter(|e| !e.is_empty()).map(|e| {
            e.trim_start_matches("http://")
                .trim_end_matches('/')
                .to_string()
        });
        MetricsSink {
            endpoint,
            service: service.to_string(),
            deadline,
        }
    }

    /// A sink for one component's own runs: `component` is the OTLP service name, the deadline short.
    pub fn for_component(endpoint: Option<&str>, component: &str) -> MetricsSink {
        MetricsSink::new(endpoint, component, Duration::from_secs(2))
    }

    /// Pushes `points`, all carrying `labels`; a failure is counted, never returned.
    pub fn push(&self, points: &[Point], labels: &[(&str, &str)]) {
        if self.try_push(points, labels).is_err() {
            PUSH_FAILED.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn try_push(&self, points: &[Point], labels: &[(&str, &str)]) -> std::io::Result<()> {
        let Some(addr) = &self.endpoint else {
            return Ok(());
        };
        post(
            addr,
            PATH,
            &self
                .encode(points, labels, SystemTime::now())
                .encode_to_vec(),
            self.deadline,
        )
    }

    pub fn encode(
        &self,
        points: &[Point],
        labels: &[(&str, &str)],
        now: SystemTime,
    ) -> ExportMetricsServiceRequest {
        let t = now
            .duration_since(UNIX_EPOCH)
            .unwrap_or(Duration::ZERO)
            .as_nanos() as u64;
        let attributes: Vec<KeyValue> = labels.iter().map(|(k, v)| kv(k, v)).collect();
        let metrics = points
            .iter()
            .map(|p| {
                let (name, unit, value) = match p {
                    Point::Count { name, value } => (*name, "", Num::AsInt(*value as i64)),
                    Point::Seconds { name, value } => (*name, "s", Num::AsDouble(*value)),
                    Point::Gauge { name, value } => (*name, "", Num::AsDouble(*value)),
                };
                Metric {
                    name: name.into(),
                    unit: unit.into(),
                    data: Some(Data::Gauge(Gauge {
                        data_points: vec![NumberDataPoint {
                            attributes: attributes.clone(),
                            time_unix_nano: t,
                            value: Some(value),
                            ..Default::default()
                        }],
                    })),
                    ..Default::default()
                }
            })
            .collect();
        ExportMetricsServiceRequest {
            resource_metrics: vec![ResourceMetrics {
                resource: Some(Resource {
                    attributes: vec![kv("service.name", &self.service)],
                    ..Default::default()
                }),
                scope_metrics: vec![ScopeMetrics {
                    scope: Some(InstrumentationScope {
                        name: "spira-otel".into(),
                        ..Default::default()
                    }),
                    metrics,
                    ..Default::default()
                }],
                ..Default::default()
            }],
        }
    }
}

/// The most pushes a [`QueuedMetrics`] holds waiting, and the most one POST carries.
const QUEUE_ITEMS: usize = 1024;
const QUEUE_BATCH: usize = 256;

/// A sink whose pushes leave from one thread behind a bounded queue, for a caller that must
/// not wait on the sink. A push the queue cannot take or deliver counts in [`push_failed`].
pub struct QueuedMetrics {
    sink: MetricsSink,
    queue: Option<Push<ExportMetricsServiceRequest>>,
}

impl MetricsSink {
    pub fn queued(self) -> QueuedMetrics {
        let queue = self.endpoint.clone().map(|addr| {
            let deadline = self.deadline;
            let bounds = Bounds {
                items: Some(QUEUE_ITEMS),
                bytes: None,
                batch: Some(QUEUE_BATCH),
                tick: None,
            };
            Push::new(
                "otel-metric-push",
                bounds,
                Some(&QUEUE_LOST),
                move |requests: Vec<ExportMetricsServiceRequest>| {
                    let resource_metrics = requests
                        .into_iter()
                        .flat_map(|r| r.resource_metrics)
                        .collect();
                    post(
                        &addr,
                        PATH,
                        &ExportMetricsServiceRequest { resource_metrics }.encode_to_vec(),
                        deadline,
                    )
                    .is_ok()
                },
            )
        });
        QueuedMetrics { sink: self, queue }
    }
}

impl QueuedMetrics {
    /// Queues `points`, timed now, and never waits on the sink.
    pub fn push(&self, points: &[Point], labels: &[(&str, &str)]) {
        let Some(queue) = &self.queue else { return };
        let request = self.sink.encode(points, labels, SystemTime::now());
        let size = request.encoded_len();
        queue.emit(request, size);
    }

    /// Blocks until everything queued has been pushed or dropped, or `bound` passes.
    pub fn flush(&self, bound: Duration) {
        if let Some(queue) = &self.queue {
            queue.flush(bound);
        }
    }
}

/// One gauge sample with its own labels and its own timestamp: a producer replaying a record
/// that happened before the push (a row stamped by the producer's clock) keeps its time.
#[derive(Debug, Clone)]
pub struct Series {
    pub name: String,
    pub value: f64,
    pub labels: Vec<(String, String)>,
    pub at: SystemTime,
}

impl MetricsSink {
    /// A failure is returned, for a caller whose record has no other copy.
    pub fn try_push_series(&self, series: &[Series]) -> std::io::Result<()> {
        let Some(addr) = &self.endpoint else {
            return Err(std::io::Error::other("metrics endpoint is not configured"));
        };
        post(
            addr,
            PATH,
            &self.encode_series(series).encode_to_vec(),
            self.deadline,
        )
    }

    pub fn encode_series(&self, series: &[Series]) -> ExportMetricsServiceRequest {
        let metrics = series
            .iter()
            .map(|s| {
                let t =
                    s.at.duration_since(UNIX_EPOCH)
                        .unwrap_or(Duration::ZERO)
                        .as_nanos() as u64;
                let attributes = s.labels.iter().map(|(k, v)| kv(k, v)).collect();
                Metric {
                    name: s.name.clone(),
                    data: Some(Data::Gauge(Gauge {
                        data_points: vec![NumberDataPoint {
                            attributes,
                            time_unix_nano: t,
                            value: Some(Num::AsDouble(s.value)),
                            ..Default::default()
                        }],
                    })),
                    ..Default::default()
                }
            })
            .collect();
        ExportMetricsServiceRequest {
            resource_metrics: vec![ResourceMetrics {
                resource: Some(Resource {
                    attributes: vec![kv("service.name", &self.service)],
                    ..Default::default()
                }),
                scope_metrics: vec![ScopeMetrics {
                    scope: Some(InstrumentationScope {
                        name: "spira-otel".into(),
                        ..Default::default()
                    }),
                    metrics,
                    ..Default::default()
                }],
                ..Default::default()
            }],
        }
    }
}

fn kv(k: &str, v: &str) -> KeyValue {
    KeyValue {
        key: k.into(),
        value: Some(AnyValue {
            value: Some(Value::StringValue(v.into())),
        }),
    }
}

/// The most host lookups left running past their callers' deadlines before a new one is refused.
const MOST_STALLED_LOOKUPS: isize = 4;
static STALLED: AtomicIsize = AtomicIsize::new(0);

type Lookup = fn(&str) -> std::io::Result<Option<SocketAddr>>;

fn system_lookup(addr: &str) -> std::io::Result<Option<SocketAddr>> {
    Ok(addr.to_socket_addrs()?.next())
}

/// `addr`'s socket address within `within`. The resolver takes no deadline, so a name is
/// looked up on its own thread, which a lookup past the deadline outlives and `stalled` counts.
fn resolve(
    addr: &str,
    within: Duration,
    lookup: Lookup,
    stalled: &'static AtomicIsize,
) -> std::io::Result<SocketAddr> {
    if let Ok(numeric) = addr.parse() {
        return Ok(numeric);
    }
    if stalled.load(Ordering::SeqCst) >= MOST_STALLED_LOOKUPS {
        return Err(std::io::Error::other(
            "earlier host lookups are still stalled",
        ));
    }
    // Set by whichever of the two ends first; the one that finds it set settles the count.
    let first_ended = Arc::new(AtomicBool::new(false));
    let returned = first_ended.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    let name = addr.to_string();
    std::thread::Builder::new()
        .name("otel-lookup".into())
        .spawn(move || {
            let found = lookup(&name);
            if returned.swap(true, Ordering::SeqCst) {
                stalled.fetch_sub(1, Ordering::SeqCst);
            }
            let _ = tx.send(found);
        })?;
    let found = rx.recv_timeout(within).map_err(|_| {
        if !first_ended.swap(true, Ordering::SeqCst) {
            stalled.fetch_add(1, Ordering::SeqCst);
        }
        std::io::Error::new(std::io::ErrorKind::TimedOut, "host lookup deadline")
    })?;
    found?.ok_or_else(|| std::io::Error::other("no address"))
}

/// One protobuf POST to `path`, every phase within `deadline`, never retried.
pub(crate) fn post(addr: &str, path: &str, body: &[u8], deadline: Duration) -> std::io::Result<()> {
    post_resolving(system_lookup, addr, path, body, deadline)
}

fn post_resolving(
    lookup: Lookup,
    addr: &str,
    path: &str,
    body: &[u8],
    deadline: Duration,
) -> std::io::Result<()> {
    let end = Instant::now() + deadline;
    let left = || {
        end.checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::TimedOut, "deadline"))
    };
    let target = resolve(addr, left()?, lookup, &STALLED)?;
    let mut s = TcpStream::connect_timeout(&target, left()?)?;
    s.set_write_timeout(Some(left()?))?;
    let head = format!("POST {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/x-protobuf\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
    s.write_all(head.as_bytes())?;
    s.write_all(body)?;
    s.set_read_timeout(Some(left()?))?;
    let mut status = [0u8; 12];
    s.read_exact(&mut status)?;
    match &status[9..12] {
        b"200" | b"202" | b"204" => Ok(()),
        other => Err(std::io::Error::other(format!(
            "status {}",
            String::from_utf8_lossy(other)
        ))),
    }
}

pub const RUN_DEADLINE: Duration = Duration::from_secs(1);

pub const RUNS: &str = "spira_component_invocations";
pub const RUN_DURATION: &str = "spira_component_duration_seconds";
pub const EVENTS: &str = "spira_component_events";

/// One run or unit of work of a component. Ending it pushes [`RUNS`], [`RUN_DURATION`] and any
/// extra points, labelled by component, operation, outcome and, for a failure that has one,
/// `error_class`. Labels stay bounded — an operation is a subcommand or route, never an id.
pub struct Run {
    sink: MetricsSink,
    component: String,
    operation: String,
    start: Instant,
}

impl Run {
    pub fn begin(endpoint: Option<&str>, component: &str, operation: &str) -> Run {
        Run::on(sink_for(endpoint, component), component, operation)
    }

    /// [`Run::begin`] for a caller that built its own sink.
    pub fn on(sink: MetricsSink, component: &str, operation: &str) -> Run {
        Run {
            sink,
            component: component.into(),
            operation: operation.into(),
            start: Instant::now(),
        }
    }

    pub fn sink(&self) -> &MetricsSink {
        &self.sink
    }

    /// For a run whose endpoint only resolves once the work has set up its own environment.
    pub fn set_endpoint(&mut self, endpoint: Option<&str>) {
        self.sink = MetricsSink::for_component(endpoint, &format!("spira-{}", self.component));
    }

    pub fn set_operation(&mut self, operation: &str) {
        self.operation = operation.into();
    }

    pub fn end(self, outcome: &str) {
        self.end_with(outcome, &[]);
    }

    pub fn end_with(self, outcome: &str, extra: &[Point]) {
        self.push(outcome, "", extra);
    }

    /// Ends the run by its exit code, which is returned: `Run::on(..).finish(work())` times `work`.
    pub fn finish(self, code: i32) -> i32 {
        self.push(outcome_of(code), &error_class(code), &[]);
        code
    }

    /// [`Run::finish`] for a `std::process::ExitCode`.
    pub fn finish_exit(self, code: ExitCode) -> ExitCode {
        self.finish(code_of(code));
        code
    }

    fn push(&self, outcome: &str, error_class: &str, extra: &[Point]) {
        let mut points = vec![
            Point::Count {
                name: RUNS,
                value: 1,
            },
            Point::Seconds {
                name: RUN_DURATION,
                value: self.start.elapsed().as_secs_f64(),
            },
        ];
        points.extend_from_slice(extra);
        let mut labels = vec![
            ("component", self.component.as_str()),
            ("operation", self.operation.as_str()),
            ("outcome", outcome),
        ];
        if !error_class.is_empty() {
            labels.push(("error_class", error_class));
        }
        self.sink.push(&points, &labels);
    }

    /// One domain event of this component (a call, a rejection, a rework), `kind` bounded by the caller.
    pub fn event(&self, kind: &str, labels: &[(&str, &str)]) {
        let mut all = vec![("kind", kind)];
        all.extend_from_slice(labels);
        self.count(EVENTS, 1, &all);
    }

    /// A count in the component's own series, carrying the run's component and operation.
    pub fn count(&self, name: &str, value: u64, labels: &[(&str, &str)]) {
        self.extra_point(Point::Count { name, value }, labels);
    }

    /// A duration this component measured itself (claim-to-submit, a call's wall), seconds.
    pub fn seconds(&self, name: &str, value: f64, labels: &[(&str, &str)]) {
        self.extra_point(Point::Seconds { name, value }, labels);
    }

    fn extra_point(&self, point: Point, labels: &[(&str, &str)]) {
        let mut all = vec![
            ("component", self.component.as_str()),
            ("operation", self.operation.as_str()),
        ];
        all.extend_from_slice(labels);
        self.sink.push(&[point], &all);
    }
}

/// `ok` for exit 0, `error` otherwise.
pub fn outcome_of(code: i32) -> &'static str {
    if code == 0 {
        "ok"
    } else {
        "error"
    }
}

/// [`outcome_of`] for a `std::process::ExitCode`.
pub fn outcome_of_exit(code: ExitCode) -> &'static str {
    outcome_of(code_of(code))
}

/// `ExitCode` exposes no accessor or equality: its number is found through its `Debug` form.
fn code_of(code: ExitCode) -> i32 {
    let shown = format!("{code:?}");
    (0..=u8::MAX)
        .find(|n| format!("{:?}", ExitCode::from(*n)) == shown)
        .map_or(1, i32::from)
}

fn error_class(code: i32) -> String {
    if code == 0 {
        String::new()
    } else {
        format!("exit_{code}")
    }
}

/// `arg` when it is one of `allowed`, else `other`: keeps an operation label bounded when it
/// comes from argv.
pub fn operation<'a>(arg: Option<&str>, allowed: &[&'a str]) -> &'a str {
    arg.and_then(|a| allowed.iter().copied().find(|x| *x == a))
        .unwrap_or("other")
}

/// The first argument that is not a flag.
pub fn verb(args: &[String]) -> Option<&str> {
    args.iter()
        .map(String::as_str)
        .find(|a| !a.starts_with('-'))
}

/// The sink for `component`'s runs, under the service name `spira-<component>`; disabled when
/// the endpoint is unset.
pub fn sink_for(endpoint: Option<&str>, component: &str) -> MetricsSink {
    MetricsSink::new(endpoint, &format!("spira-{component}"), RUN_DEADLINE)
}

/// A sink for tests: a local HTTP listener that records every metric pushed to it.
pub mod fixture {
    use super::*;
    use std::collections::BTreeMap;
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    #[derive(Debug, Clone, PartialEq)]
    pub struct Sample {
        pub name: String,
        pub value: f64,
        pub labels: BTreeMap<String, String>,
    }

    /// `bin` under `env -i`, with only the config document in force and the harness home it names.
    /// The caller declares `SPIRA_METRICS_ENDPOINT` in the document (`spira_config::process::fixture_toml`).
    pub fn bare(
        bin: &std::path::Path,
        toml: &std::path::Path,
        home: &std::path::Path,
    ) -> std::process::Command {
        let mut c = std::process::Command::new("env");
        c.arg("-i")
            .arg("PATH=/usr/bin:/bin")
            .arg(format!("SPIRA_HOME={}", home.display()))
            .arg(format!("SPIRA_TOML={}", toml.display()))
            .arg(bin);
        c
    }

    /// A one-shot HTTP sink on a loopback port: returns its address and a handle yielding the request text.
    pub fn fixture_sink() -> (String, std::thread::JoinHandle<String>) {
        let (l, addr) = loopback();
        let h = std::thread::spawn(move || answer_one(l.accept().unwrap().0));
        (addr, h)
    }

    /// [`fixture_sink`] that yields `None` when nothing has connected by `deadline`.
    pub fn fixture_sink_within(
        deadline: Duration,
    ) -> (String, std::thread::JoinHandle<Option<String>>) {
        use std::os::fd::AsRawFd;
        let (l, addr) = loopback();
        let end = Instant::now() + deadline;
        let h = std::thread::spawn(move || loop {
            let left = end.saturating_duration_since(Instant::now());
            let mut fd = libc::pollfd {
                fd: l.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one valid pollfd, and `l` keeps its descriptor open across the call.
            match unsafe { libc::poll(&mut fd, 1, left.as_millis() as libc::c_int) } {
                0 => return None,
                n if n > 0 => return Some(answer_one(l.accept().unwrap().0)),
                _ => assert_eq!(
                    std::io::Error::last_os_error().kind(),
                    std::io::ErrorKind::Interrupted,
                    "poll failed"
                ),
            }
        });
        (addr, h)
    }

    /// A one-shot sink that serves until [`SettledSink::settle`]: a push made before that is
    /// answered however long the caller's run took, and a run that made none yields `None`.
    pub fn fixture_sink_settled() -> (String, SettledSink) {
        use std::os::fd::AsRawFd;
        use std::sync::atomic::{AtomicBool, Ordering};
        let (l, addr) = loopback();
        let settled = std::sync::Arc::new(AtomicBool::new(false));
        let done = settled.clone();
        let handle = std::thread::spawn(move || loop {
            // Read before polling: a push completes only once answered, so after settle nothing is pending.
            let last = done.load(Ordering::SeqCst);
            let mut fd = libc::pollfd {
                fd: l.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one valid pollfd, and `l` keeps its descriptor open across the call.
            match unsafe { libc::poll(&mut fd, 1, 50) } {
                0 if last => return None,
                0 => {}
                n if n > 0 => return Some(answer_one(l.accept().unwrap().0)),
                _ => assert_eq!(
                    std::io::Error::last_os_error().kind(),
                    std::io::ErrorKind::Interrupted,
                    "poll failed"
                ),
            }
        });
        (addr, SettledSink { settled, handle })
    }

    pub struct SettledSink {
        settled: std::sync::Arc<std::sync::atomic::AtomicBool>,
        handle: std::thread::JoinHandle<Option<String>>,
    }

    impl SettledSink {
        /// Call once the run that would push has returned: the request it made, if any.
        pub fn settle(self) -> Option<String> {
            self.settled
                .store(true, std::sync::atomic::Ordering::SeqCst);
            self.handle.join().unwrap()
        }
    }

    fn loopback() -> (std::net::TcpListener, String) {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap().to_string();
        (l, addr)
    }

    fn answer_one(mut c: std::net::TcpStream) -> String {
        use std::io::{Read, Write};
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            let n = c.read(&mut chunk).unwrap();
            if n == 0 {
                return String::from_utf8_lossy(&buf).into_owned();
            }
            buf.extend_from_slice(&chunk[..n]);
            let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
                continue;
            };
            let head = String::from_utf8_lossy(&buf[..i]).to_lowercase();
            let len: usize = head
                .split("content-length: ")
                .nth(1)
                .unwrap()
                .split("\r\n")
                .next()
                .unwrap()
                .parse()
                .unwrap();
            if buf.len() >= i + 4 + len {
                break;
            }
        }
        c.write_all(b"HTTP/1.1 204 No Content\r\n\r\n").unwrap();
        String::from_utf8_lossy(&buf).into_owned()
    }

    impl Sample {
        pub fn label(&self, k: &str) -> Option<&str> {
            self.labels.get(k).map(String::as_str)
        }
    }

    /// Hands `f` a sink aimed at a fresh [`Capture`]; returns `f`'s result and every sample
    /// received once it has returned.
    pub fn capture<R>(f: impl FnOnce(&MetricsSink) -> R) -> (R, Vec<Sample>) {
        let cap = Capture::start();
        let r = f(&MetricsSink::new(
            Some(&cap.addr),
            "fixture",
            Duration::from_secs(30),
        ));
        (r, cap.settled())
    }

    const NO_CONTENT: &[u8] = b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n";

    pub struct Capture {
        pub addr: String,
        seen: Arc<Seen>,
    }

    #[derive(Default)]
    struct Seen {
        held: Mutex<Held>,
        recorded: std::sync::Condvar,
        looked: std::sync::Condvar,
    }

    #[derive(Default)]
    struct Held {
        samples: Vec<Sample>,
        looks: usize,
    }

    impl Capture {
        pub fn start() -> Capture {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = l.local_addr().unwrap().to_string();
            let seen: Arc<Seen> = Arc::default();
            let out = seen.clone();
            std::thread::spawn(move || {
                for c in l.incoming() {
                    let Ok(mut c) = c else { break };
                    let _ = c.set_read_timeout(Some(Duration::from_secs(2)));
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 4096];
                    let body = loop {
                        let Ok(n) = c.read(&mut chunk) else {
                            break None;
                        };
                        if n == 0 {
                            break None;
                        }
                        buf.extend_from_slice(&chunk[..n]);
                        let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
                            continue;
                        };
                        let head = String::from_utf8_lossy(&buf[..i]).to_lowercase();
                        let len: usize = head
                            .split("content-length: ")
                            .nth(1)
                            .and_then(|r| r.split("\r\n").next())
                            .and_then(|v| v.parse().ok())
                            .unwrap_or(0);
                        if buf.len() >= i + 4 + len {
                            break Some(buf[i + 4..i + 4 + len].to_vec());
                        }
                    };
                    let Some(body) = body else {
                        let _ = c.write_all(NO_CONTENT);
                        continue;
                    };
                    let Ok(req) = ExportMetricsServiceRequest::decode(body.as_slice()) else {
                        let _ = c.write_all(NO_CONTENT);
                        continue;
                    };
                    let mut held = out.held.lock().unwrap();
                    let v = &mut held.samples;
                    for rm in req.resource_metrics {
                        for sm in rm.scope_metrics {
                            for m in sm.metrics {
                                let Some(Data::Gauge(g)) = m.data else {
                                    continue;
                                };
                                for dp in g.data_points {
                                    let value = match dp.value {
                                        Some(Num::AsInt(i)) => i as f64,
                                        Some(Num::AsDouble(d)) => d,
                                        None => continue,
                                    };
                                    let labels = dp.attributes.iter().filter_map(|a| {
                                        match a.value.as_ref()?.value.as_ref()? {
                                            Value::StringValue(s) => {
                                                Some((a.key.clone(), s.clone()))
                                            }
                                            _ => None,
                                        }
                                    });
                                    v.push(Sample {
                                        name: m.name.clone(),
                                        value,
                                        labels: labels.collect(),
                                    });
                                }
                            }
                        }
                    }
                    drop(held);
                    out.recorded.notify_all();
                    // Answered only once recorded: a pusher that has its reply may read its samples.
                    let _ = c.write_all(NO_CONTENT);
                }
            });
            Capture { addr, seen }
        }

        /// Samples once the count has stopped growing for three polls, capped at thirty seconds.
        pub fn settled(&self) -> Vec<Sample> {
            let end = Instant::now() + Duration::from_secs(30);
            let (mut last, mut stable) = (0, 0);
            while stable < 3 && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(20));
                let n = self.seen.held.lock().unwrap().samples.len();
                stable = if n > 0 && n == last { stable + 1 } else { 0 };
                last = n;
            }
            self.seen.held.lock().unwrap().samples.clone()
        }

        /// Samples received so far, waiting up to thirty seconds for at least `n`.
        pub fn samples(&self, n: usize) -> Vec<Sample> {
            self.wait_until(|all| all.len() >= n, Duration::from_secs(30))
                .1
        }

        /// Blocks until a wait has read the samples `n` times: how often the fixture looked.
        pub fn looks_reach(&self, n: usize, cap: Duration) -> usize {
            let g = self.seen.held.lock().unwrap();
            let (g, _) = self
                .seen
                .looked
                .wait_timeout_while(g, cap, |h| h.looks < n)
                .unwrap();
            g.looks
        }

        /// Blocks until `done` holds of the samples received, woken by each one recorded, or `cap`
        /// passes; whether it held, and the samples then.
        pub fn wait_until(
            &self,
            done: impl Fn(&[Sample]) -> bool,
            cap: Duration,
        ) -> (bool, Vec<Sample>) {
            let g = self.seen.held.lock().unwrap();
            let (g, _) = self
                .seen
                .recorded
                .wait_timeout_while(g, cap, |h| {
                    h.looks += 1;
                    self.seen.looked.notify_all();
                    !done(&h.samples)
                })
                .unwrap();
            let held = done(&g.samples);
            (held, g.samples.clone())
        }

        /// A run of `component`/`operation` was pushed, whatever its outcome.
        pub fn assert_ran(&self, component: &str, operation: &str) {
            let all = self.samples(2);
            for name in [
                "spira_component_invocations",
                "spira_component_duration_seconds",
            ] {
                assert!(
                    all.iter().any(|s| s.name == name
                        && s.labels.get("component").map(String::as_str) == Some(component)
                        && s.labels.get("operation").map(String::as_str) == Some(operation)
                        && s.labels.contains_key("outcome")),
                    "{name}{{component={component},operation={operation}}} not pushed; got {all:?}"
                );
            }
        }

        /// The standard run metrics for `component`/`operation`/`outcome` were pushed.
        pub fn assert_run(&self, component: &str, operation: &str, outcome: &str) {
            let all = self.samples(2);
            for name in [
                "spira_component_invocations",
                "spira_component_duration_seconds",
            ] {
                assert!(
                    all.iter().any(|s| s.name == name && s.labels.get("component").map(String::as_str) == Some(component) && s.labels.get("operation").map(String::as_str) == Some(operation) && s.labels.get("outcome").map(String::as_str) == Some(outcome)),
                    "{name}{{component={component},operation={operation},outcome={outcome}}} not pushed; got {all:?}"
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn sink(addr: &str) -> MetricsSink {
        MetricsSink::new(Some(addr), "spira-tsd", Duration::from_secs(30))
    }

    fn serve(reply: &'static str) -> (String, std::thread::JoinHandle<Vec<u8>>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap().to_string();
        let h = std::thread::spawn(move || {
            let (mut c, _) = l.accept().unwrap();
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                let n = c.read(&mut chunk).unwrap();
                buf.extend_from_slice(&chunk[..n]);
                let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
                    continue;
                };
                let head = String::from_utf8_lossy(&buf[..i]).to_lowercase();
                let len: usize = head
                    .split("content-length: ")
                    .nth(1)
                    .unwrap()
                    .split("\r\n")
                    .next()
                    .unwrap()
                    .parse()
                    .unwrap();
                if buf.len() >= i + 4 + len {
                    break;
                }
            }
            let _ = c.write_all(reply.as_bytes());
            buf
        });
        (addr, h)
    }

    const LABELS: [(&str, &str); 2] = [("repo", "r"), ("instance_type", "c7a.4xlarge")];

    #[test_id(tm0hgps)]
    #[test]
    fn every_point_encodes_as_a_timestamped_gauge_with_its_labels() {
        let s = sink("127.0.0.1:1");
        let req = s.encode(
            &[
                Point::Seconds {
                    name: "cert_pass_boot_seconds",
                    value: 20.0,
                },
                Point::Count {
                    name: "cert_pass_verdicts",
                    value: 1,
                },
            ],
            &LABELS,
            UNIX_EPOCH + Duration::from_secs(5),
        );
        let back = ExportMetricsServiceRequest::decode(req.encode_to_vec().as_slice()).unwrap();
        let m = &back.resource_metrics[0].scope_metrics[0].metrics;
        let Some(Data::Gauge(g)) = &m[0].data else {
            panic!("gauge")
        };
        let p = &g.data_points[0];
        assert_eq!(p.value, Some(Num::AsDouble(20.0)));
        assert_eq!(p.time_unix_nano, 5_000_000_000);
        assert_eq!(p.attributes[1].key, "instance_type");
        let Some(Data::Gauge(c)) = &m[1].data else {
            panic!("gauge")
        };
        assert_eq!(c.data_points[0].value, Some(Num::AsInt(1)));
        assert_eq!(c.data_points[0].time_unix_nano, 5_000_000_000);
    }

    #[test_id(tbv8z7r)]
    #[test]
    fn a_push_posts_protobuf_to_the_otlp_path() {
        let (addr, h) = serve("HTTP/1.1 204 No Content\r\n\r\n");
        sink(&addr)
            .try_push(
                &[Point::Count {
                    name: "c",
                    value: 2,
                }],
                &LABELS,
            )
            .unwrap();
        let got = h.join().unwrap();
        let text = String::from_utf8_lossy(&got);
        assert!(
            text.starts_with("POST /opentelemetry/v1/metrics HTTP/1.1"),
            "{text}"
        );
        assert!(text.contains("application/x-protobuf"));
        let i = got.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        assert!(ExportMetricsServiceRequest::decode(&got[i..]).is_ok());
    }

    #[test_id(t222tum)]
    #[test]
    fn a_refused_connection_and_a_server_error_are_counted_not_raised() {
        let before = push_failed();
        sink("127.0.0.1:1").push(
            &[Point::Count {
                name: "c",
                value: 1,
            }],
            &[],
        );
        let (addr, h) = serve("HTTP/1.1 500 Internal Server Error\r\n\r\n");
        sink(&addr).push(
            &[Point::Count {
                name: "c",
                value: 1,
            }],
            &[],
        );
        h.join().unwrap();
        assert!(push_failed() >= before + 2);
    }

    #[test_id(tsmhg2s)]
    #[test]
    fn a_host_lookup_that_never_returns_ends_at_the_sinks_deadline() {
        static HELD: std::sync::Mutex<()> = std::sync::Mutex::new(());
        fn stalled(_: &str) -> std::io::Result<Option<std::net::SocketAddr>> {
            drop(HELD.lock());
            Ok(None)
        }
        let held = HELD.lock().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            tx.send(
                post_resolving(
                    stalled,
                    "sink.invalid:1",
                    PATH,
                    b"",
                    Duration::from_millis(20),
                )
                .map_err(|e| e.kind()),
            )
        });
        let got = rx.recv_timeout(Duration::from_secs(30));
        drop(held);
        assert_eq!(
            got.expect("the post outlived its deadline in the lookup"),
            Err(std::io::ErrorKind::TimedOut)
        );
    }

    #[test_id(tkl114p)]
    #[test]
    fn only_lookups_past_their_deadline_count_against_the_cap_and_their_return_frees_it() {
        static GATE: std::sync::RwLock<()> = std::sync::RwLock::new(());
        static COUNT: AtomicIsize = AtomicIsize::new(0);
        fn gated(_: &str) -> std::io::Result<Option<SocketAddr>> {
            drop(GATE.read());
            Ok(Some(([127, 0, 0, 1], 1).into()))
        }
        let ask = |within| resolve("sink.invalid:1", within, gated, &COUNT).map_err(|e| e.kind());
        let long = Duration::from_secs(30);
        std::thread::scope(|s| {
            let healthy: Vec<_> = (0..MOST_STALLED_LOOKUPS * 3)
                .map(|_| s.spawn(move || ask(long)))
                .collect();
            assert!(
                healthy.into_iter().all(|h| h.join().unwrap().is_ok()),
                "healthy concurrent lookups are never refused"
            );
        });
        let shut = GATE.write().unwrap();
        for _ in 0..MOST_STALLED_LOOKUPS {
            assert_eq!(
                ask(Duration::from_millis(1)),
                Err(std::io::ErrorKind::TimedOut)
            );
        }
        assert_eq!(
            ask(long),
            Err(std::io::ErrorKind::Other),
            "refused without starting another thread"
        );
        drop(shut);
        let end = Instant::now() + long;
        while COUNT.load(Ordering::SeqCst) > 0 && Instant::now() < end {
            // clock-safe: a cap on the wait for the lookup threads to return
            std::thread::yield_now();
        }
        assert!(ask(long).is_ok(), "returned lookups free the cap");
    }

    #[test_id(tpf9qt8)]
    #[test]
    fn a_queued_push_returns_while_the_sink_stalls_and_is_delivered_once_it_answers() {
        let sink = crate::fixture::Collector::hanging();
        let queued =
            MetricsSink::new(Some(sink.addr()), "spira-lc", Duration::from_secs(30)).queued();
        queued.push(
            &[Point::Count {
                name: "first",
                value: 1,
            }],
            &[],
        );
        assert!(
            sink.wait_until(|posts| posts.len() == 1, Duration::from_secs(30)),
            "the first push reaches the sink"
        );
        queued.push(
            &[Point::Count {
                name: "second",
                value: 1,
            }],
            &[],
        );
        queued.push(
            &[Point::Count {
                name: "third",
                value: 1,
            }],
            &[],
        );
        sink.release();
        queued.flush(Duration::from_secs(30));
        let posts = sink.posts();
        assert_eq!(
            posts.len(),
            2,
            "what queued behind the stall leaves in one request"
        );
        let sent = ExportMetricsServiceRequest::decode(posts[1].body.as_slice()).unwrap();
        let names: Vec<&str> = sent
            .resource_metrics
            .iter()
            .flat_map(|r| &r.scope_metrics)
            .flat_map(|s| &s.metrics)
            .map(|m| m.name.as_str())
            .collect();
        assert_eq!(names, ["second", "third"]);
    }

    #[test_id(trycq1h)]
    #[test]
    fn samples_returns_on_the_nth_push_from_another_thread_looking_once_before_and_once_after_it() {
        let cap = std::sync::Arc::new(fixture::Capture::start());
        let waiter = {
            let cap = cap.clone();
            std::thread::spawn(move || cap.samples(1))
        };
        assert_eq!(
            cap.looks_reach(1, Duration::from_secs(30)),
            1,
            "the wait never looked"
        );
        assert_eq!(
            cap.looks_reach(2, Duration::from_millis(200)),
            1,
            "a wait with nothing pushed looked again"
        );
        let sink = MetricsSink::new(Some(&cap.addr), "fixture", Duration::from_secs(30));
        sink.push(
            &[Point::Count {
                name: "one",
                value: 1,
            }],
            &[],
        );
        let got = waiter.join().unwrap();
        assert!(got.iter().any(|s| s.name == "one"));
        assert_eq!(
            cap.looks_reach(0, Duration::ZERO),
            2,
            "one look to wait, one when woken"
        );
    }

    #[test_id(tx4rtn1)]
    #[test]
    fn a_run_pushes_invocation_duration_and_extras_labelled_by_component_operation_outcome() {
        let cap = fixture::Capture::start();
        Run::on(
            MetricsSink::new(Some(&cap.addr), "spira-mail", Duration::from_secs(30)),
            "mail",
            "send",
        )
        .end_with(
            "error",
            &[Point::Count {
                name: "spira_mail_sent",
                value: 3,
            }],
        );
        cap.assert_run("mail", "send", "error");
        let all = cap.samples(3);
        assert!(all
            .iter()
            .any(|s| s.name == "spira_mail_sent" && s.value == 3.0));
        assert_eq!(outcome_of(0), "ok");
        assert_eq!(outcome_of(2), "error");
        assert_eq!(outcome_of_exit(std::process::ExitCode::SUCCESS), "ok");
        assert_eq!(outcome_of_exit(std::process::ExitCode::FAILURE), "error");
        assert_eq!(outcome_of_exit(std::process::ExitCode::from(10)), "error");
    }

    #[test_id(tfyv2bj)]
    #[test]
    fn a_process_run_lands_on_the_one_run_series_with_its_error_class() {
        let _slot = process::SLOT_TESTS
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let cap = fixture::Capture::start();
        process::begin(Some(&cap.addr), "groomer", "run");
        process::operation("sweep");
        process::finish(3);
        let all = cap.samples(2);
        for name in [
            "spira_component_invocations",
            "spira_component_duration_seconds",
        ] {
            let s = all
                .iter()
                .find(|s| s.name == name)
                .unwrap_or_else(|| panic!("{name} not pushed; got {all:?}"));
            assert_eq!(
                (
                    s.label("component"),
                    s.label("operation"),
                    s.label("outcome"),
                    s.label("error_class")
                ),
                (
                    Some("groomer"),
                    Some("sweep"),
                    Some("error"),
                    Some("exit_3")
                )
            );
        }
        assert_eq!(all.len(), 2, "{all:?}");
    }

    #[test_id(t5ztvh3)]
    #[test]
    fn an_exit_code_run_keeps_its_code_and_names_it_as_the_error_class() {
        let (code, got) =
            fixture::capture(|s| Run::on(s.clone(), "c", "o").finish_exit(ExitCode::from(7)));
        assert_eq!(format!("{code:?}"), format!("{:?}", ExitCode::from(7)));
        assert!(
            got.iter()
                .all(|s| s.label("outcome") == Some("error")
                    && s.label("error_class") == Some("exit_7")),
            "{got:?}"
        );
        let (_, got) = fixture::capture(|s| Run::on(s.clone(), "c", "o").finish(0));
        assert!(
            got.iter()
                .all(|s| s.label("outcome") == Some("ok") && s.label("error_class").is_none()),
            "{got:?}"
        );
    }

    #[test_id(t9vigwd)]
    #[test]
    fn an_event_and_a_measured_duration_carry_the_runs_component_and_operation() {
        let ((), got) = fixture::capture(|s| {
            let run = Run::on(s.clone(), "dwarf", "run");
            run.event("call", &[("rune", "r")]);
            run.seconds("x_seconds", 2.0, &[("part", "p")]);
        });
        let find = |name: &str| {
            got.iter()
                .find(|s| s.name == name)
                .unwrap_or_else(|| panic!("{name} not pushed; got {got:?}"))
        };
        let event = find("spira_component_events");
        assert_eq!(
            (
                event.label("component"),
                event.label("operation"),
                event.label("kind"),
                event.label("rune")
            ),
            (Some("dwarf"), Some("run"), Some("call"), Some("r"))
        );
        let seconds = find("x_seconds");
        assert_eq!(
            (
                seconds.value,
                seconds.label("component"),
                seconds.label("part")
            ),
            (2.0, Some("dwarf"), Some("p"))
        );
    }

    #[test_id(txwtt5t)]
    #[test]
    fn a_run_given_its_endpoint_after_the_work_pushes_there_under_its_own_service() {
        let (addr, sink) = fixture::fixture_sink_settled();
        let mut run = Run::begin(None, "skew", "check");
        run.set_endpoint(Some(&addr));
        run.finish(3);
        let body = sink.settle().expect("no push reached the late endpoint");
        for want in [RUNS, RUN_DURATION, "spira-skew", "check", "exit_3"] {
            assert!(body.contains(want), "{want} missing from the push");
        }
    }

    /// Names in a dashboard that belong to the run family and that nothing emits.
    fn foreign_run_series(dashboard: &str) -> Vec<String> {
        // No program emits `_bucket` series; the panels that read them are a separate defect.
        let bucket = format!("{RUN_DURATION}_bucket");
        let emitted = [RUNS, RUN_DURATION, EVENTS, bucket.as_str()];
        dashboard
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .filter(|w| w.starts_with("spira_component_") && !emitted.contains(w))
            .map(str::to_string)
            .collect()
    }

    #[test_id(tj165zo)]
    #[test]
    fn every_dashboard_reads_only_run_series_spira_otel_emits() {
        assert_eq!(
            foreign_run_series(r#"{"expr":"sum(spira_component_nosuch{a=\"b\"})"}"#),
            ["spira_component_nosuch"]
        );
        let dir = testkit::manifest_dir().join("../spira/metrics/grafana/dashboards");
        let mut reading = 0;
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let text = std::fs::read_to_string(&path).unwrap();
            serde_json::from_str::<serde_json::Value>(&text)
                .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            assert_eq!(
                foreign_run_series(&text),
                Vec::<String>::new(),
                "{}",
                path.display()
            );
            reading += usize::from(text.contains(RUNS));
        }
        assert!(
            reading > 1,
            "no dashboard read the run series: wrong directory {}",
            dir.display()
        );
    }

    #[test_id(t8kj62y)]
    #[test]
    fn the_product_stewards_row_charts_each_measure_over_the_series_that_carries_it() {
        let dash: serde_json::Value = serde_json::from_str(include_str!(
            "../../spira/metrics/grafana/dashboards/product-stewards.json"
        ))
        .unwrap();
        let panels = dash["panels"].as_array().unwrap();
        assert_eq!(
            (&panels[0]["type"], &panels[0]["title"]),
            (&"row".into(), &"Product stewards".into())
        );
        let verdicts = "spira_steward_verdicts";
        let seconds = "spira_steward_pass_seconds";
        for (title, reads, goal) in [
            (
                "draft passes by verdict",
                &[verdicts, "pass=\"draft\"", "verdict"][..],
                None,
            ),
            (
                "change passes by verdict",
                &[verdicts, "pass=\"change\"", "verdict"],
                None,
            ),
            ("returns overruled", &["spira_steward_overrules"], None),
            (
                "landed user-facing changes with and without captures",
                &["spira_steward_landed", "captures"],
                None,
            ),
            (
                "minutes a draft pass added to an item (goal 3)",
                &[seconds, "pass=\"draft\"", "/ 60"],
                Some(3),
            ),
            (
                "minutes a change pass added to an item (goal 10)",
                &[seconds, "pass=\"change\"", "/ 60"],
                Some(10),
            ),
            (
                "drafts that added a mechanism, by what already existed",
                &[
                    verdicts,
                    "adds_mechanism=\"yes\",product=\"spira\"",
                    "existing",
                ],
                None,
            ),
        ] {
            let panel = panels
                .iter()
                .find(|p| p["title"] == title)
                .unwrap_or_else(|| panic!("no panel {title:?}"));
            let expr = panel["targets"][0]["expr"].as_str().unwrap();
            let template = if expr.contains("product=\"spira\"") {
                "by (product"
            } else {
                "product=~\"$product\""
            };
            for part in reads.iter().chain(&["by (product", template]) {
                assert!(expr.contains(part), "{title}: {part}: {expr}");
            }
            let line = &panel["fieldConfig"]["defaults"];
            assert_eq!(
                line["thresholds"]["steps"][1]["value"].as_u64(),
                goal,
                "{title}"
            );
            assert_eq!(
                line["custom"]["thresholdsStyle"]["mode"] == "line",
                goal.is_some(),
                "{title}"
            );
        }
    }

    #[test_id(t7sc1pz)]
    #[test]
    fn the_product_stewards_row_charts_source_check_verdicts_and_pass_minutes_over_the_series_the_broker_sends(
    ) {
        let dash: serde_json::Value = serde_json::from_str(include_str!(
            "../../spira/metrics/grafana/dashboards/product-stewards.json"
        ))
        .unwrap();
        let panels = dash["panels"].as_array().unwrap();
        for (title, series) in [
            (
                "source-check passes by verdict",
                "spira_source_check_verdicts",
            ),
            (
                "minutes a source-check pass added to a request",
                "spira_source_check_pass_seconds",
            ),
        ] {
            let panel = panels
                .iter()
                .find(|p| p["title"] == title)
                .unwrap_or_else(|| panic!("no panel {title:?}"));
            let expr = panel["targets"][0]["expr"].as_str().unwrap();
            assert!(
                expr.contains(series) && expr.contains("by (verdict)"),
                "{title}: {expr}"
            );
        }
        let broker = include_str!("../../spira-lc/src/source_check.rs");
        for series in [
            "spira_source_check_verdicts",
            "spira_source_check_pass_seconds",
        ] {
            assert!(broker.contains(series), "the broker sends {series}");
        }
    }

    #[test_id(t5ua9wd)]
    #[test]
    fn the_product_stewards_row_charts_open_amendments_their_age_and_broken_pointers_by_product() {
        let dash: serde_json::Value = serde_json::from_str(include_str!(
            "../../spira/metrics/grafana/dashboards/product-stewards.json"
        ))
        .unwrap();
        let panels = dash["panels"].as_array().unwrap();
        for (title, series) in [
            ("open brief amendments", "spira_steward_amendments_open"),
            (
                "age of the oldest open brief amendment",
                "spira_steward_amendment_age_seconds",
            ),
            ("broken brief pointers", "spira_steward_broken_pointers"),
        ] {
            let panel = panels
                .iter()
                .find(|p| p["title"] == title)
                .unwrap_or_else(|| panic!("no panel {title:?}"));
            let expr = panel["targets"][0]["expr"].as_str().unwrap();
            for part in [series, "by (product", "product=~\"$product\""] {
                assert!(expr.contains(part), "{title}: {part}: {expr}");
            }
        }
        let ids: Vec<u64> = panels.iter().filter_map(|p| p["id"].as_u64()).collect();
        let unique: std::collections::BTreeSet<&u64> = ids.iter().collect();
        assert_eq!(unique.len(), ids.len(), "each panel has its own id");
    }

    #[test_id(tyobx53)]
    #[test]
    fn a_settled_sink_yields_the_push_a_run_made_and_none_when_it_made_none() {
        let (addr, sink) = fixture::fixture_sink_settled();
        Run::begin(Some(&addr), "c", "o").finish(0);
        assert!(sink
            .settle()
            .is_some_and(|b| b.contains("spira_component_invocations")));

        let (_addr, sink) = fixture::fixture_sink_settled();
        assert_eq!(sink.settle(), None);
    }

    #[test_id(tmow409)]
    #[test]
    fn a_push_abandoned_before_its_request_settles_instead_of_hanging() {
        let (addr, sink) = fixture::fixture_sink_settled();
        drop(std::net::TcpStream::connect(&addr).unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(sink.settle()).unwrap());
        let got = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("the sink hung on a connection closed before its request");
        assert!(got.is_some_and(|b| b.is_empty()));
    }

    #[test_id(ts8fxsb)]
    #[test]
    fn a_gauge_point_round_trips() {
        let req = MetricsSink::new(None, "s", Duration::from_millis(50)).encode(
            &[Point::Gauge {
                name: "g",
                value: 2.5,
            }],
            &[],
            UNIX_EPOCH,
        );
        let Some(Data::Gauge(g)) = &req.resource_metrics[0].scope_metrics[0].metrics[0].data else {
            panic!()
        };
        assert_eq!(g.data_points[0].value, Some(Num::AsDouble(2.5)));
    }
}
