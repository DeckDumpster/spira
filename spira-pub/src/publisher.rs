//! One publisher, one connection, one thread that owns it.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use ports::{Clock, Rng, SeededRng, VirtualClock, WallClock};
use rumqttc::v5::mqttbytes::v5::{Packet, PublishProperties};
use rumqttc::v5::mqttbytes::QoS;
use rumqttc::v5::{Client, Connection, Event};
use rumqttc::Outgoing;
use serde_json::{json, Value};
use spira_otel::metrics::MetricsSink;

use crate::link::{gone, sleep_until_readable, Dial};
use crate::socket_watch::SocketWatch;
use crate::telemetry::{Sample, Telemetry};
use crate::topics::{Class, Ended};
use crate::{PubError, PUBLISHER_PROPERTY, RESIDENT_PROPERTY};

/// The most a publish waits for a connection, unless [`Options::connect_deadline`] replaces it.
pub const CONNECT_DEADLINE: Duration = Duration::from_secs(1);
/// How long a wanted publisher stays down before it dials again unprompted; under spira-sub's gone grace.
pub const REDIAL: Duration = Duration::from_secs(10);
/// The most dropping a publisher waits to deliver what it has queued, or its connect deadline if longer.
const FLUSH_DEADLINE: Duration = Duration::from_secs(1);
/// The most messages a publisher holds that the broker has not taken.
const QUEUE: usize = 1024;
/// The client's channel: the queue, plus room for everything an `on_connect` hook republishes.
const CHANNEL: usize = 1 << 16;
pub const MAX_PAYLOAD: usize = 256 << 10;

pub type Log = Arc<dyn Fn(&str) + Send + Sync>;
type Hook = Arc<dyn Fn(&mut Republish) + Send + Sync>;

/// How a publisher is built when the caller supplies what [`Publisher::new`] reads from the
/// configuration.
pub struct Options {
    pub socket: PathBuf,
    pub clock: Arc<dyn Clock>,
    pub rng: Box<dyn Rng>,
    pub log: Log,
    pub queue: usize,
    pub metrics: Option<MetricsSink>,
    /// Bounds both a publish's wait for a connection and the connect itself.
    pub connect_deadline: Duration,
    /// How long a wanted publisher stays down before it dials again with nothing to prompt it.
    pub redial: Duration,
}

impl Options {
    pub fn new(socket: impl Into<PathBuf>, clock: Arc<dyn Clock>, rng: Box<dyn Rng>) -> Options {
        Options {
            socket: socket.into(),
            clock,
            rng,
            log: Arc::new(|line| eprintln!("{line}")),
            queue: QUEUE,
            metrics: None,
            connect_deadline: CONNECT_DEADLINE,
            redial: REDIAL,
        }
    }
}

struct Message {
    topic: String,
    class: Class,
    payload: Vec<u8>,
    expires_s: Option<u32>,
}

/// Whether `topic` names one topic a broker will take: a filter, or nothing at all, does not.
pub fn check_topic(topic: &str) -> Result<(), PubError> {
    if topic.is_empty() || topic.contains(['+', '#', '\0']) {
        return Err(PubError::BadTopic(topic.to_string()));
    }
    Ok(())
}

fn message(topic: &str, class: Class, payload: &Value) -> Result<Message, PubError> {
    built(topic, class, payload.to_string().into_bytes())
}

/// The zero-byte message that makes the broker forget a topic's retained value.
fn clearing(topic: &str) -> Result<Message, PubError> {
    built(topic, Class::State, Vec::new())
}

fn built(topic: &str, class: Class, payload: Vec<u8>) -> Result<Message, PubError> {
    check_topic(topic)?;
    if payload.len() > MAX_PAYLOAD {
        return Err(PubError::TooLarge {
            topic: topic.to_string(),
            bytes: payload.len(),
        });
    }
    Ok(Message {
        topic: topic.to_string(),
        class,
        payload,
        expires_s: None,
    })
}

/// What an `on_connect` hook publishes: sent right after `publisher/<name>` = up, ahead of
/// anything queued later.
#[derive(Default)]
pub struct Republish(Vec<Message>);

impl Republish {
    pub fn publish(&mut self, class: Class, topic: &str, payload: &Value) -> Result<(), PubError> {
        self.0.push(message(topic, class, payload)?);
        Ok(())
    }

    /// [`Publisher::clear`], said on this connect.
    pub fn clear(&mut self, topic: &str) -> Result<(), PubError> {
        self.0.push(clearing(topic)?);
        Ok(())
    }
}

enum Phase {
    Down,
    Connecting,
    Up(Client),
}

struct Shared {
    phase: Phase,
    resident: bool,
    /// A connection has been asked for, so a broker that comes back is connected to.
    wanted: bool,
    requested: bool,
    closing: bool,
    stopped: bool,
    /// Connect attempts that have ended, either way.
    attempts: u64,
    failure: String,
    /// Messages handed to the client that the broker has not taken yet.
    pending: usize,
    /// Messages dropped with a lost connection, until a flush reports them.
    lost: usize,
}

impl Shared {
    fn up(&self) -> bool {
        matches!(self.phase, Phase::Up(_))
    }
}

struct Inner {
    name: String,
    client_id: String,
    socket: PathBuf,
    connect_deadline: Duration,
    redial: Duration,
    queue: usize,
    clock: Arc<dyn Clock>,
    log: Log,
    shared: Mutex<Shared>,
    families: Mutex<Vec<String>>,
    ended: Mutex<BTreeMap<String, Ended>>,
    changed: Condvar,
    hook: Mutex<Option<Hook>>,
    telemetry: Telemetry,
}

pub struct Publisher {
    inner: Arc<Inner>,
    wake: UnixStream,
    worker: Option<JoinHandle<()>>,
}

/// `SPIRA_BROKER_SOCKET` as `cfg` declares it; refused, naming the key, when it does not.
pub fn configured_socket(cfg: &dyn Fn(&str) -> Result<String, String>) -> Result<String, PubError> {
    use spira_config::broker::{socket_path, SOCKET_KEY};
    let refuse =
        |why: String| PubError::Config(format!("cannot find the broker ({SOCKET_KEY}): {why}"));
    cfg(SOCKET_KEY).map_err(refuse)?;
    let run = cfg("SPIRA_RUN").map_err(refuse)?;
    socket_path(&run, cfg).map_err(refuse)
}

/// `SPIRA_PUB_CONNECT_DEADLINE_MS` as `cfg` declares it; refused, naming the key, when it does not.
pub fn configured_connect_deadline(
    cfg: &dyn Fn(&str) -> Result<String, String>,
) -> Result<Duration, PubError> {
    const KEY: &str = "SPIRA_PUB_CONNECT_DEADLINE_MS";
    let value = cfg(KEY).map_err(|why| PubError::Config(format!("cannot read {KEY}: {why}")))?;
    match value.trim().parse::<u64>() {
        Ok(ms) if ms > 0 => Ok(Duration::from_millis(ms)),
        _ => Err(PubError::Config(format!(
            "{KEY} is not a positive number of milliseconds: {value:?}"
        ))),
    }
}

/// `SPIRA_SEED` as `cfg` declares it; declared empty asks `os`.
pub fn configured_seed(
    cfg: &dyn Fn(&str) -> Result<String, String>,
    os: &dyn Fn() -> Result<u64, String>,
) -> Result<u64, PubError> {
    let value = cfg("SPIRA_SEED")
        .map_err(|why| PubError::Config(format!("cannot read SPIRA_SEED: {why}")))?;
    ports::declared_seed(&value, os).map_err(PubError::Config)
}

impl Publisher {
    /// The publisher called `name`, on the broker the configuration names. Nothing is connected
    /// until the first [`publish`](Publisher::publish) or [`connect`](Publisher::connect).
    pub fn new(name: &str) -> Result<Publisher, PubError> {
        Publisher::from_config(name, &spira_config::process::cfg)
    }

    /// [`new`](Publisher::new) for a caller that already holds its resolved configuration.
    pub fn from_config(
        name: &str,
        cfg: &dyn Fn(&str) -> Result<String, String>,
    ) -> Result<Publisher, PubError> {
        let socket = configured_socket(cfg)?;
        let clock: Arc<dyn Clock> = match spira_config::vtime::override_epoch() {
            Some(secs) => Arc::new(VirtualClock::new(secs.saturating_mul(1000))),
            None => Arc::new(WallClock),
        };
        let seed = configured_seed(cfg, &ports::os_seed)?;
        let mut options = Options::new(socket, clock, Box::new(SeededRng::new(seed)));
        options.connect_deadline = configured_connect_deadline(cfg)?;
        // Metrics are not worth refusing a publish over: an unreadable endpoint is logged.
        let endpoint = cfg("SPIRA_METRICS_ENDPOINT")
            .inspect_err(|why| (options.log)(&format!("spira-pub[{name}]: no metrics: {why}")))
            .ok();
        options.metrics = Some(MetricsSink::for_component(endpoint.as_deref(), "spira-pub"));
        Publisher::with(name, options)
    }

    pub fn with(name: &str, mut options: Options) -> Result<Publisher, PubError> {
        if name.is_empty() || name.contains(['/', '+', '#', '\0']) {
            return Err(PubError::BadName(name.to_string()));
        }
        // The broker drops the older of two clients sharing an id, publishing its will: two
        // processes publishing under one name must never share one.
        let client_id = format!(
            "spira-pub-{name}-{}-{:016x}",
            std::process::id(),
            options.rng.next_u64()
        );
        let telemetry = Telemetry::start(options.metrics, name);
        let inner = Arc::new(Inner {
            name: name.to_string(),
            client_id,
            socket: options.socket,
            connect_deadline: options.connect_deadline,
            redial: options.redial,
            queue: options.queue,
            clock: options.clock,
            log: options.log,
            shared: Mutex::new(Shared {
                phase: Phase::Down,
                resident: false,
                wanted: false,
                requested: false,
                closing: false,
                stopped: false,
                attempts: 0,
                failure: String::new(),
                pending: 0,
                lost: 0,
            }),
            families: Mutex::new(Vec::new()),
            ended: Mutex::new(BTreeMap::new()),
            changed: Condvar::new(),
            hook: Mutex::new(None),
            telemetry,
        });
        let start = |e: std::io::Error| PubError::Unreachable {
            why: format!("cannot start the client thread: {e}"),
        };
        let (wake, woken) = UnixStream::pair().map_err(start)?;
        wake.set_nonblocking(true).map_err(start)?;
        woken.set_nonblocking(true).map_err(start)?;
        let on_thread = inner.clone();
        let worker = std::thread::Builder::new()
            .name("spira-pub".into())
            .spawn(move || on_thread.run(woken))
            .map_err(start)?;
        Ok(Publisher {
            inner,
            wake,
            worker: Some(worker),
        })
    }

    /// The broker socket this publisher dials.
    pub fn socket(&self) -> &std::path::Path {
        &self.inner.socket
    }

    /// Declares that this publisher lives as long as what it publishes, and says so on every
    /// later message. Call it before the first publish: a connection's last will is fixed
    /// when it is made.
    pub fn resident(&self) {
        lock(&self.inner.shared).resident = true;
    }

    /// Names the topic families this publisher is the resident source of, in the `up` record it
    /// says at every connect. Call it before the first publish.
    pub fn resident_for(&self, families: &[&str]) {
        *lock(&self.inner.families) = families.iter().map(|f| f.to_string()).collect();
        self.resident();
    }

    /// Declares, in the `up` record it says at every connect, what becomes of a retained value of
    /// each of `families` (filters) when the thing it describes ends. Call it before the first
    /// publish; a family declared again takes the later kind.
    pub fn ended_values(&self, kind: Ended, families: &[&str]) {
        lock(&self.inner.ended).extend(families.iter().map(|f| (f.to_string(), kind)));
    }

    /// A publisher that has dialled nothing: for reading what it would say once it does.
    pub fn offline(name: &str) -> Result<Publisher, PubError> {
        let rng = Box::new(SeededRng::new(1));
        Publisher::with(
            name,
            Options::new(PathBuf::new(), Arc::new(VirtualClock::new(0)), rng),
        )
    }

    /// The `publisher/<name>` record this publisher says at every connect.
    pub fn up_record(&self) -> Value {
        self.inner.up_record()
    }

    /// Runs `hook` on every connect, so this publisher's current state survives a broker that
    /// keeps nothing. Set it before the first publish. It runs on the client thread while
    /// publishers wait: it must not take a lock a caller holds across a publish.
    pub fn on_connect(&self, hook: impl Fn(&mut Republish) + Send + Sync + 'static) {
        *lock(&self.inner.hook) = Some(Arc::new(hook));
    }

    /// Connects now rather than at the first publish: a long-lived publisher's way to be seen
    /// as up before it has anything to say.
    pub fn connect(&self) -> Result<(), PubError> {
        let connected = self.connected().map(drop);
        connected.inspect_err(|e| self.inner.failed(e, "connect"))
    }

    /// Queues `payload` for `topic`, retained when `class` is state. `Err` means it will not
    /// arrive; it is already logged.
    pub fn publish(&self, class: Class, topic: &str, payload: &Value) -> Result<(), PubError> {
        self.send(topic, message(topic, class, payload))
    }

    /// [`publish`](Publisher::publish) of a value the broker drops `secs` from now.
    pub fn publish_expiring(
        &self,
        class: Class,
        topic: &str,
        payload: &Value,
        secs: u32,
    ) -> Result<(), PubError> {
        let built = message(topic, class, payload).map(|m| Message {
            expires_s: Some(secs),
            ..m
        });
        self.send(topic, built)
    }

    /// Queues the removal of `topic`'s retained value: a later subscriber is handed nothing
    /// for it. Fails and is logged as [`publish`](Publisher::publish) does.
    pub fn clear(&self, topic: &str) -> Result<(), PubError> {
        self.send(topic, clearing(topic))
    }

    fn send(&self, topic: &str, built: Result<Message, PubError>) -> Result<(), PubError> {
        let sent = built.and_then(|m| {
            let mut shared = self.connected()?;
            if shared.pending >= self.inner.queue {
                return Err(PubError::QueueFull { topic: m.topic });
            }
            self.inner.enqueue(&mut shared, m)?;
            Ok(shared.pending)
        });
        match sent {
            Ok(depth) => {
                self.inner.telemetry.record(Sample::Published { depth });
                Ok(())
            }
            Err(e) => {
                self.inner.failed(&e, topic);
                Err(e)
            }
        }
    }

    /// The shared state with the connection up, after at most one attempt to bring it up.
    fn connected(&self) -> Result<MutexGuard<'_, Shared>, PubError> {
        let mut shared = lock(&self.inner.shared);
        if shared.up() {
            return Ok(shared);
        }
        let before = shared.attempts;
        shared.wanted = true;
        if matches!(shared.phase, Phase::Down) {
            shared.requested = true;
            self.wake_worker();
        }
        let started = Instant::now();
        let shared = self.inner.wait(shared, self.inner.connect_deadline, |s| {
            !s.up() && s.attempts == before
        });
        if shared.up() {
            Ok(shared)
        // The dial's own deadline starts after this one: an attempt it ended is a Timeout too,
        // however late this thread wakes.
        } else if shared.attempts != before && started.elapsed() < self.inner.connect_deadline {
            Err(PubError::Unreachable {
                why: shared.failure.clone(),
            })
        } else {
            Err(PubError::Timeout)
        }
    }

    pub(crate) fn connect_deadline(&self) -> Duration {
        self.inner.connect_deadline
    }

    /// Waits until the broker has taken everything queued. `Err` when something never will, or
    /// has not within `deadline`. Dropping a publisher flushes it.
    pub fn flush(&self, deadline: Duration) -> Result<(), PubError> {
        let shared = lock(&self.inner.shared);
        let mut shared = self
            .inner
            .wait(shared, deadline, |s| s.up() && s.pending > 0);
        match std::mem::take(&mut shared.lost) {
            0 if shared.pending == 0 => Ok(()),
            0 => Err(PubError::Timeout),
            lost => Err(PubError::Undelivered(lost)),
        }
    }

    /// Waits for the client to see its connection gone; false if it is still up at `deadline`.
    pub fn wait_disconnected(&self, deadline: Duration) -> bool {
        let shared = lock(&self.inner.shared);
        !self.inner.wait(shared, deadline, Shared::up).up()
    }

    fn wake_worker(&self) {
        // A full pipe already holds a wake-up.
        let _ = (&self.wake).write(&[1]);
    }
}

impl Drop for Publisher {
    fn drop(&mut self) {
        let topic = format!("publisher/{}", self.inner.name);
        let goodbye = {
            let mut shared = lock(&self.inner.shared);
            // A clean DISCONNECT discards the will, so this says what it would have.
            shared.up().then(|| {
                message(&topic, Class::State, &gone())
                    .and_then(|m| self.inner.enqueue(&mut shared, m))
            })
        };
        if goodbye.is_some() {
            if let Err(e) = self.flush(FLUSH_DEADLINE.max(self.inner.connect_deadline)) {
                self.inner.failed(&e, "flush");
            }
        }
        {
            let mut shared = lock(&self.inner.shared);
            shared.closing = true;
            if let (Phase::Up(client), 0) = (&shared.phase, shared.pending) {
                let _ = client.try_disconnect();
            }
        }
        self.wake_worker();
        let shared = lock(&self.inner.shared);
        // A thread still on a connection that took nothing is left behind: its socket closes
        // with the process, and the broker's will says gone.
        let stopped = self
            .inner
            .wait(shared, FLUSH_DEADLINE, |s| !s.stopped)
            .stopped;
        if let (true, Some(worker)) = (stopped, self.worker.take()) {
            let _ = worker.join();
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The user properties every message and the last will carry.
fn stamp(name: &str, resident: bool) -> Vec<(String, String)> {
    vec![
        (PUBLISHER_PROPERTY.to_string(), name.to_string()),
        (RESIDENT_PROPERTY.to_string(), resident.to_string()),
    ]
}

/// A state message is acknowledged by the broker; chatter is sent once and forgotten.
fn delivery(class: Class) -> (QoS, bool) {
    match class {
        Class::State => (QoS::AtLeastOnce, true),
        Class::Chatter => (QoS::AtMostOnce, false),
    }
}

impl Inner {
    fn wait<'a>(
        &self,
        shared: MutexGuard<'a, Shared>,
        deadline: Duration,
        mut still: impl FnMut(&Shared) -> bool,
    ) -> MutexGuard<'a, Shared> {
        self.changed
            .wait_timeout_while(shared, deadline, |s| still(s))
            .unwrap_or_else(|e| e.into_inner())
            .0
    }

    /// Hands `m` to the client without blocking. The lock is held, so the order of these calls
    /// is the order the broker sees.
    fn enqueue(&self, shared: &mut Shared, m: Message) -> Result<(), PubError> {
        let Phase::Up(client) = &shared.phase else {
            return Err(PubError::Unreachable {
                why: shared.failure.clone(),
            });
        };
        let (qos, retain) = delivery(m.class);
        let topic = m.topic.clone();
        let properties = PublishProperties {
            user_properties: stamp(&self.name, shared.resident),
            message_expiry_interval: m.expires_s,
            ..PublishProperties::default()
        };
        client
            .try_publish_with_properties(m.topic, qos, retain, m.payload, properties)
            .map_err(|_| PubError::QueueFull { topic })?;
        shared.pending += 1;
        Ok(())
    }

    fn say(&self, line: &str) {
        (self.log)(&format!("spira-pub[{}]: {line}", self.name));
    }

    fn failed(&self, e: &PubError, what: &str) {
        self.say(&format!("publish failed ({what}): {e}"));
        self.telemetry.record(Sample::Failed {
            reason: e.reason(),
            count: 1,
        });
    }

    /// The client thread: asleep until a caller asks for a connection, the broker makes its
    /// socket, or a wanted publisher has been down for `redial`; inside the connection while
    /// there is one.
    fn run(&self, woken: UnixStream) {
        let mut watch = SocketWatch::new(&self.socket);
        let mut redial_at: Option<Instant> = None;
        loop {
            let (closing, requested, wanted) = {
                let mut s = lock(&self.shared);
                (s.closing, std::mem::take(&mut s.requested), s.wanted)
            };
            if closing {
                break;
            }
            let due = wanted && redial_at.is_some_and(|at| Instant::now() >= at);
            if requested {
                self.dial_and_rejoin(&mut watch, false);
            } else if watch.drain() && wanted {
                self.dial_and_rejoin(&mut watch, true);
            } else if due {
                self.dial_and_rejoin(&mut watch, false);
            } else {
                let wait = redial_at
                    .filter(|_| wanted)
                    .map(|at| at.saturating_duration_since(Instant::now()));
                sleep_until_readable([Some(woken.as_raw_fd()), watch.fd()], wait);
                let mut buf = [0u8; 64];
                while matches!((&woken).read(&mut buf), Ok(n) if n > 0) {}
                continue;
            }
            redial_at = Some(Instant::now() + self.redial);
        }
        lock(&self.shared).stopped = true;
        self.changed.notify_all();
    }

    /// A session, and after a connection it held ends, one more on the loss alone. Whatever
    /// ends that rejoin, the next dial waits for a new cause.
    fn dial_and_rejoin(&self, watch: &mut SocketWatch, announced: bool) {
        if self.session(watch, announced, false) {
            self.session(watch, false, true);
        }
    }

    /// One connection, from the attempt to its end; true when one was held and its owner did
    /// not close it. `announced` says the broker's socket has
    /// just appeared, so a refusal is waited out until the deadline.
    fn session(&self, watch: &mut SocketWatch, announced: bool, rejoin: bool) -> bool {
        lock(&self.shared).phase = Phase::Connecting;
        if let Err(why) = watch.arm() {
            self.say(&format!(
                "{why}; a restarted broker is reconnected to at the next publish"
            ));
        }
        // A create drained here is not seen again, so this attempt must wait the listen out.
        let announced = watch.drain() || announced;
        let dial = Dial {
            client_id: &self.client_id,
            socket: &self.socket,
            will_topic: format!("publisher/{}", self.name),
            capacity: CHANNEL,
            deadline: self.connect_deadline,
        };
        let will_properties = stamp(&self.name, lock(&self.shared).resident);
        let (client, mut connection) = match dial.connect_v5(announced, &will_properties) {
            Ok(open) => open,
            Err(lost) => {
                if announced {
                    self.say(&format!("reconnect failed: {}", lost.why));
                }
                if rejoin {
                    self.say(&format!(
                        "rejoining the broker failed: {}; waiting for the next publish, connect \
                         or the broker's socket to appear",
                        lost.why
                    ));
                }
                let mut s = lock(&self.shared);
                s.phase = Phase::Down;
                s.failure = lost.why;
                s.attempts += 1;
                self.changed.notify_all();
                return false;
            }
        };
        let greeting = self.greeting();
        {
            let mut s = lock(&self.shared);
            s.attempts += 1;
            if s.closing {
                s.phase = Phase::Down;
                return false;
            }
            s.phase = Phase::Up(client);
            for m in greeting {
                if let Err(e) = self.enqueue(&mut s, m) {
                    self.failed(&e, "on connect");
                }
            }
        }
        self.changed.notify_all();
        let why = self.serve(&mut connection);
        let mut s = lock(&self.shared);
        s.phase = Phase::Down;
        let dropped = std::mem::take(&mut s.pending);
        s.lost += dropped;
        let closing = s.closing;
        s.failure = why.clone();
        drop(s);
        if !closing {
            self.say(&format!(
                "lost the broker with {dropped} message(s) undelivered: {why} (at {}, client {})",
                utc(self.clock.now_ms()),
                self.client_id
            ));
        }
        if dropped > 0 {
            self.telemetry.record(Sample::Failed {
                reason: PubError::Undelivered(dropped).reason(),
                count: dropped,
            });
        }
        self.changed.notify_all();
        if rejoin && !closing {
            self.say(&format!(
                "the rejoined connection ended ({why}); waiting for the next publish, connect or \
                 the broker's socket to appear"
            ));
        }
        !closing
    }

    /// `publisher/<name>` = up, then whatever the hook republishes.
    fn up_record(&self) -> Value {
        let mut up = json!({"state": "up", "since_ms": self.clock.now_ms()});
        let families = lock(&self.families).clone();
        if !families.is_empty() {
            up["families"] = json!(families);
        }
        let ended = lock(&self.ended).clone();
        if !ended.is_empty() {
            up["ended"] = json!(ended);
        }
        up
    }

    fn greeting(&self) -> Vec<Message> {
        let mut out = Republish::default();
        let up = self.up_record();
        if let Err(e) = out.publish(Class::State, &format!("publisher/{}", self.name), &up) {
            self.failed(&e, "on connect");
        }
        let hook = lock(&self.hook).clone();
        if let Some(hook) = hook {
            let mut again = Republish::default();
            match catch_unwind(AssertUnwindSafe(|| hook(&mut again))) {
                Ok(()) => out.0.append(&mut again.0),
                Err(_) => self.say("the on_connect hook panicked; nothing of it was republished"),
            }
        }
        out.0
    }

    /// Drives the connection until it ends, and says why.
    fn serve(&self, connection: &mut Connection) -> String {
        loop {
            match connection.recv() {
                Ok(Ok(
                    Event::Incoming(Packet::PubAck(_)) | Event::Outgoing(Outgoing::Publish(0)),
                )) => {
                    let mut s = lock(&self.shared);
                    s.pending = s.pending.saturating_sub(1);
                    drop(s);
                    self.changed.notify_all();
                }
                Ok(Ok(Event::Outgoing(Outgoing::Disconnect))) => return "disconnected".to_string(),
                Ok(Ok(_)) => {}
                Ok(Err(e)) => return e.to_string(),
                Err(_) => return "the client closed".to_string(),
            }
        }
    }
}

fn utc(ms: u64) -> String {
    let (days, secs) = ((ms / 86_400_000) as i64, ms / 1000 % 86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        secs / 3600,
        secs / 60 % 60,
        secs % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t6cit7z)]
    #[test]
    fn the_up_record_names_each_family_declared_with_its_kind_and_a_later_declaration_wins() {
        let p = Publisher::offline("a").unwrap();
        assert!(p.up_record().get("ended").is_none());
        p.ended_values(Ended::Keeps, &["pr/+/+", "ask/#"]);
        p.ended_values(Ended::Clears, &["ask/#"]);
        assert_eq!(
            p.up_record()["ended"],
            json!({"pr/+/+": "keeps", "ask/#": "clears"})
        );
    }

    #[test_id(tbbt35e)]
    #[test]
    fn a_config_that_does_not_name_the_broker_is_refused_naming_the_key() {
        let why = configured_socket(&|k| Err(format!("{k} is not declared"))).unwrap_err();
        assert!(
            matches!(why, PubError::Config(_)) && why.to_string().contains("SPIRA_BROKER_SOCKET"),
            "{why}"
        );
        let empty = configured_socket(&|k| {
            Ok(if k == "SPIRA_RUN" {
                "run".into()
            } else {
                String::new()
            })
        })
        .unwrap_err();
        assert!(empty.to_string().contains("SPIRA_BROKER_SOCKET"), "{empty}");
        let found = configured_socket(&|k| {
            Ok(if k == "SPIRA_RUN" {
                "run".into()
            } else {
                "b.sock".into()
            })
        });
        assert_eq!(found.unwrap(), "run/b.sock");
    }

    #[test_id(tmq7ost)]
    #[test]
    fn only_a_declared_empty_seed_asks_the_os_and_a_bad_one_is_refused_by_name() {
        let seed = |v: &'static str| configured_seed(&|_| Ok(v.to_string()), &|| Ok(4242));
        assert_eq!(seed("").unwrap(), 4242);
        assert_eq!(seed("7").unwrap(), 7);
        let bad = seed("seven").unwrap_err().to_string();
        assert!(bad.contains("SPIRA_SEED") && bad.contains("seven"), "{bad}");
        let refused = configured_seed(&|k| Err(format!("{k} is not declared")), &|| Ok(4242))
            .unwrap_err()
            .to_string();
        assert!(refused.contains("SPIRA_SEED is not declared"), "{refused}");
    }

    #[test_id(titzs6b)]
    #[test]
    fn the_configured_connect_deadline_is_read_in_milliseconds_and_a_bad_one_is_refused_by_name() {
        let deadline = |v: &'static str| configured_connect_deadline(&|_| Ok(v.to_string()));
        assert_eq!(deadline("2500").unwrap(), Duration::from_millis(2500));
        for bad in ["", "0", "1s", "-5"] {
            let why = deadline(bad).unwrap_err();
            assert!(
                matches!(why, PubError::Config(_))
                    && why.to_string().contains("SPIRA_PUB_CONNECT_DEADLINE_MS"),
                "{bad:?}: {why}"
            );
        }
        let refused = configured_connect_deadline(&|k| Err(format!("{k} is not declared")))
            .unwrap_err()
            .to_string();
        assert!(
            refused.contains("SPIRA_PUB_CONNECT_DEADLINE_MS is not declared"),
            "{refused}"
        );
    }

    #[test_id(txvn0d0)]
    #[test]
    fn two_publishers_of_one_name_on_a_named_socket_never_share_a_client_id() {
        let bus = crate::report::Bus::At("no-such-broker.sock".into());
        let (a, b) = (
            bus.publisher("twin").unwrap(),
            bus.publisher("twin").unwrap(),
        );
        assert_ne!(a.inner.client_id, b.inner.client_id);
    }

    #[test_id(tqbh325)]
    #[test]
    fn the_class_sets_retain() {
        assert_eq!(delivery(Class::State), (QoS::AtLeastOnce, true));
        assert_eq!(delivery(Class::Chatter), (QoS::AtMostOnce, false));
    }

    /// One accepted connection of the in-process broker: only as much MQTT 5 as these tests use.
    struct Wire(UnixStream);

    struct Got {
        topic: String,
        payload: Value,
        pkid: u16,
    }

    // clock-safe: only ends a hung wait; every wait below is for a packet or a connection.
    const HUNG: Duration = Duration::from_secs(10);

    impl Wire {
        fn packet(&mut self) -> Option<(u8, Vec<u8>)> {
            let mut first = [0u8];
            self.0.read_exact(&mut first).ok()?;
            let (mut len, mut shift) = (0usize, 0);
            loop {
                let mut b = [0u8];
                self.0.read_exact(&mut b).ok()?;
                len |= usize::from(b[0] & 0x7f) << shift;
                shift += 7;
                if b[0] & 0x80 == 0 {
                    break;
                }
            }
            let mut body = vec![0; len];
            self.0.read_exact(&mut body).ok()?;
            Some((first[0], body))
        }

        fn accept(listener: &std::os::unix::net::UnixListener) -> Wire {
            let (stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(HUNG)).unwrap();
            let mut wire = Wire(stream);
            assert_eq!(wire.packet().unwrap().0, 0x10, "a CONNECT");
            wire.0.write_all(&[0x20, 3, 0, 0, 0]).unwrap();
            wire
        }

        fn next_publish(&mut self) -> Option<Got> {
            loop {
                let (head, body) = self.packet()?;
                match head >> 4 {
                    3 => {
                        let n = usize::from(u16::from_be_bytes([body[0], body[1]]));
                        let topic = String::from_utf8(body[2..2 + n].to_vec()).unwrap();
                        let mut at = 2 + n;
                        let pkid = u16::from_be_bytes([body[at], body[at + 1]]);
                        at += 2;
                        while body[at] & 0x80 != 0 {
                            at += 1;
                        }
                        let props = usize::from(body[at]);
                        let payload = serde_json::from_slice(&body[at + 1 + props..]).unwrap();
                        return Some(Got {
                            topic,
                            payload,
                            pkid,
                        });
                    }
                    14 => return None,
                    _ => {}
                }
            }
        }

        fn ack(&mut self, got: &Got) {
            let [hi, lo] = got.pkid.to_be_bytes();
            self.0.write_all(&[0x40, 2, hi, lo]).unwrap();
        }

        fn take_until(&mut self, last: &str) {
            while let Some(got) = self.next_publish() {
                self.ack(&got);
                if got.topic == last {
                    return;
                }
            }
        }

        fn relay(&mut self, seen: &std::sync::mpsc::Sender<(String, Value)>) {
            while let Some(got) = self.next_publish() {
                self.ack(&got);
                let _ = seen.send((got.topic, got.payload));
            }
        }
    }

    type Lines = std::sync::mpsc::Receiver<String>;

    fn publisher_on(
        dir: &testkit::TempDir,
    ) -> (std::os::unix::net::UnixListener, Publisher, Lines) {
        let socket = dir.path().join("broker.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let (said, lines) = std::sync::mpsc::channel();
        let said = Mutex::new(said);
        let mut options = Options::new(
            socket,
            Arc::new(VirtualClock::new(0)),
            Box::new(SeededRng::new(3)),
        );
        // The default is a real second, which a loaded host can spend before the broker answers.
        options.connect_deadline = HUNG;
        options.redial = HUNG;
        options.log = Arc::new(move |line| {
            let _ = lock(&said).send(line.to_string());
        });
        let publisher = Publisher::with("rejoiner", options).unwrap();
        publisher.on_connect(|again| {
            again
                .publish(Class::State, "kept/value", &json!({"n": 7}))
                .unwrap();
        });
        (listener, publisher, lines)
    }

    #[test_id(tr3j01n)]
    #[test]
    fn a_publisher_whose_connection_the_broker_closes_joins_again_and_says_up_with_its_hook() {
        let dir = testkit::TempDir::new("rejoin-up");
        let (listener, publisher, _lines) = publisher_on(&dir);
        let (seen, arrived) = std::sync::mpsc::channel();
        let broker = std::thread::spawn(move || {
            Wire::accept(&listener).take_until("first/value");
            Wire::accept(&listener).relay(&seen);
        });
        publisher
            .publish(Class::State, "first/value", &json!(1))
            .unwrap();
        let mut got = BTreeMap::new();
        while got.len() < 2 {
            let (topic, payload) = arrived
                .recv_timeout(HUNG)
                .expect("a second connection carrying the up record and the hook's value");
            got.insert(topic, payload);
        }
        assert_eq!(got["publisher/rejoiner"]["state"], "up");
        assert_eq!(got["kept/value"], json!({"n": 7}));
        drop(publisher);
        broker.join().unwrap();
    }

    #[test_id(tr3j02f)]
    #[test]
    fn a_rejoin_the_broker_ends_before_it_acknowledges_anything_is_the_last_until_the_next_publish()
    {
        let dir = testkit::TempDir::new("rejoin-fallback");
        let (listener, publisher, lines) = publisher_on(&dir);
        let (seen, arrived) = std::sync::mpsc::channel();
        let broker = std::thread::spawn(move || {
            Wire::accept(&listener).take_until("first/value");
            let mut refused = Wire::accept(&listener);
            let _ = refused.next_publish();
            drop(refused);
            Wire::accept(&listener).relay(&seen);
        });
        publisher
            .publish(Class::State, "first/value", &json!(1))
            .unwrap();
        let mut waiting = Vec::new();
        while waiting.is_empty() {
            let line = lines.recv_timeout(HUNG).expect("a line naming the wait");
            if line.contains("waiting for the next publish") {
                waiting.push(line);
            }
        }
        publisher
            .publish(Class::State, "second/value", &json!(2))
            .unwrap();
        loop {
            let (topic, _) = arrived.recv_timeout(HUNG).expect("a third connection");
            if topic == "second/value" {
                break;
            }
        }
        drop(publisher);
        broker.join().unwrap();
        waiting.extend(
            lines
                .try_iter()
                .filter(|l| l.contains("waiting for the next publish")),
        );
        assert_eq!(waiting.len(), 1, "{waiting:?}");
    }

    #[test_id(tr3j03a)]
    #[test]
    fn a_rejoin_the_broker_ends_after_acknowledging_is_still_the_last_until_the_next_publish() {
        let dir = testkit::TempDir::new("rejoin-acked");
        let (listener, publisher, lines) = publisher_on(&dir);
        let asked = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (seen, arrived) = std::sync::mpsc::channel();
        let broker = std::thread::spawn({
            let asked = asked.clone();
            move || {
                Wire::accept(&listener).take_until("first/value");
                Wire::accept(&listener).take_until("kept/value");
                let mut third = Wire::accept(&listener);
                let caller_asked = asked.load(std::sync::atomic::Ordering::SeqCst);
                third.relay(&seen);
                caller_asked
            }
        });
        publisher
            .publish(Class::State, "first/value", &json!(1))
            .unwrap();
        loop {
            let line = lines.recv_timeout(HUNG).expect("a line naming the wait");
            if line.contains("waiting for the next publish") {
                break;
            }
        }
        asked.store(true, std::sync::atomic::Ordering::SeqCst);
        publisher
            .publish(Class::State, "second/value", &json!(2))
            .unwrap();
        loop {
            let (topic, _) = arrived.recv_timeout(HUNG).expect("a third connection");
            if topic == "second/value" {
                break;
            }
        }
        drop(publisher);
        assert!(
            broker.join().unwrap(),
            "a dial came with no publish to cause it"
        );
    }

    #[test_id(t5ewadx)]
    #[test]
    fn a_rejoin_that_finds_the_new_socket_not_yet_listening_waits_the_refusal_out() {
        let dir = testkit::TempDir::new("rejoin-unready");
        let socket = dir.path().join("broker.sock");
        let (listener, publisher, lines) = publisher_on(&dir);
        let broker = std::thread::spawn({
            let socket = socket.clone();
            move || {
                let mut first = Wire::accept(&listener);
                first.take_until("first/value");
                // A file nothing listens on refuses as a bound, not yet listening, socket does.
                std::fs::remove_file(&socket).unwrap();
                std::fs::write(&socket, "").unwrap();
                // Closed only now, so the rejoin cannot find the old listener.
                drop(first);
            }
        });
        publisher
            .publish(Class::State, "first/value", &json!(1))
            .unwrap();
        broker.join().unwrap();
        // clock-safe: a rejoin that gives up says so at once; this only caps the wait on one that does not.
        while let Ok(line) = lines.recv_timeout(Duration::from_millis(200)) {
            if line.contains("rejoining the broker failed") {
                break;
            }
        }
        // Renamed into place, so the listener arrives with no create to announce it.
        let next = dir.path().join("next.sock");
        let listener = std::os::unix::net::UnixListener::bind(&next).unwrap();
        std::fs::rename(&next, &socket).unwrap();
        let (seen, arrived) = std::sync::mpsc::channel();
        let broker = std::thread::spawn(move || Wire::accept(&listener).relay(&seen));
        let (topic, payload) = arrived
            .recv_timeout(HUNG)
            .expect("the rejoin reaching the broker once it listens");
        assert_eq!(
            (topic.as_str(), &payload["state"]),
            ("publisher/rejoiner", &json!("up"))
        );
        drop(publisher);
        broker.join().unwrap();
    }

    fn redialing_on(dir: &testkit::TempDir) -> (PathBuf, Publisher, Lines) {
        let socket = dir.path().join("broker.sock");
        let (said, lines) = std::sync::mpsc::channel();
        let said = Mutex::new(said);
        let mut options = Options::new(
            &socket,
            Arc::new(VirtualClock::new(0)),
            Box::new(SeededRng::new(5)),
        );
        options.connect_deadline = HUNG;
        options.redial = Duration::from_millis(50);
        options.log = Arc::new(move |line| {
            let _ = lock(&said).send(line.to_string());
        });
        (socket, Publisher::with("redialer", options).unwrap(), lines)
    }

    /// A listener put in place by rename, which announces nothing to the socket watch.
    fn bring_up(
        dir: &testkit::TempDir,
        socket: &std::path::Path,
    ) -> std::os::unix::net::UnixListener {
        let next = dir.path().join("next.sock");
        let listener = std::os::unix::net::UnixListener::bind(&next).unwrap();
        std::fs::rename(&next, socket).unwrap();
        listener
    }

    #[test_id(tr3d1a1)]
    #[test]
    fn a_publisher_whose_first_connect_failed_dials_again_by_itself_and_says_up() {
        let dir = testkit::TempDir::new("redial-first");
        let (socket, publisher, lines) = redialing_on(&dir);
        assert!(publisher.connect().is_err());
        let listener = bring_up(&dir, &socket);
        let (seen, arrived) = std::sync::mpsc::channel();
        let broker = std::thread::spawn(move || Wire::accept(&listener).relay(&seen));
        let (topic, payload) = arrived.recv_timeout(HUNG).expect("a redial with no cause");
        assert_eq!(
            (topic.as_str(), &payload["state"]),
            ("publisher/redialer", &json!("up"))
        );
        drop(publisher);
        broker.join().unwrap();
        let noisy = lines.try_iter().filter(|l| l.contains("failed")).count();
        assert!(noisy <= 1, "a log line per redial: {noisy}");
    }

    #[test_id(tr3d1a2)]
    #[test]
    fn a_publisher_whose_held_connection_ended_dials_again_by_itself_once_the_broker_is_back() {
        let dir = testkit::TempDir::new("redial-held");
        let (socket, publisher, _lines) = redialing_on(&dir);
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let first = std::thread::spawn(move || {
            let mut wire = Wire::accept(&listener);
            wire.take_until("first/value");
            drop(wire);
        });
        publisher
            .publish(Class::State, "first/value", &json!(1))
            .unwrap();
        first.join().unwrap();
        std::fs::remove_file(&socket).unwrap();
        std::fs::write(&socket, "").unwrap();
        let listener = bring_up(&dir, &socket);
        let (seen, arrived) = std::sync::mpsc::channel();
        let broker = std::thread::spawn(move || Wire::accept(&listener).relay(&seen));
        let (topic, payload) = arrived.recv_timeout(HUNG).expect("a redial with no cause");
        assert_eq!(
            (topic.as_str(), &payload["state"]),
            ("publisher/redialer", &json!("up"))
        );
        drop(publisher);
        broker.join().unwrap();
    }

    #[test_id(tr3d1a3)]
    #[test]
    fn a_publisher_nothing_has_asked_to_connect_does_not_dial() {
        let dir = testkit::TempDir::new("redial-unwanted");
        let (socket, publisher, _lines) = redialing_on(&dir);
        let listener = bring_up(&dir, &socket);
        listener.set_nonblocking(true).unwrap();
        // clock-safe: proves a dial does not come; several redial periods is the evidence.
        std::thread::sleep(Duration::from_millis(400));
        assert!(listener.accept().is_err(), "dialed unasked");
        drop(publisher);
    }

    #[test_id(tpl0st1)]
    #[test]
    fn a_connection_closed_without_a_disconnect_is_logged_with_its_time_and_client_id() {
        let dir = testkit::TempDir::new("pub-lost");
        let socket = dir.path().join("b.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let server = std::thread::spawn(move || {
            let (mut c, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let _ = c.read(&mut buf).unwrap();
            c.write_all(&[0x20, 0x03, 0x00, 0x00, 0x00]).unwrap();
        });
        let (sink, lines) = std::sync::mpsc::channel::<String>();
        let sink = Mutex::new(sink);
        let mut options = Options::new(
            &socket,
            Arc::new(VirtualClock::new(1_765_454_400_000)),
            Box::new(SeededRng::new(7)),
        );
        options.connect_deadline = HUNG;
        options.log = Arc::new(move |l| {
            let _ = sink.lock().unwrap().send(l.to_string());
        });
        let p = Publisher::with("lost", options).unwrap();
        let _ = p.connect();
        server.join().unwrap();
        let line = std::iter::from_fn(|| lines.recv_timeout(Duration::from_secs(5)).ok())
            .find(|l| l.contains("lost the broker"))
            .expect("a lost-the-broker line");
        let id = &p.inner.client_id;
        assert!(
            line.contains("lost the broker with 1 message(s) undelivered: Mqtt state")
                && line.contains("2025-12-11T12:00:00Z")
                && line.contains(id.as_str()),
            "{line}"
        );
    }

    #[test_id(tpl0st2)]
    #[test]
    fn the_utc_stamp_is_right_at_the_epoch_a_leap_day_and_a_year_end() {
        assert_eq!(utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(utc(951_782_400_000 + 3_661_000), "2000-02-29T01:01:01Z");
        assert_eq!(utc(1_767_225_599_000), "2025-12-31T23:59:59Z");
    }
}
