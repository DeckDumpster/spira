//! The `topic.changed` source: one subscription to the broker for every filter a task row declares,
//! each message one memory-only event. The broker hands a new subscriber the retained value of
//! each topic, so a connect (the first, and each after a loss) says what stands. Whether it is
//! subscribed goes out as `topic.feed`. Nothing here polls: a lost broker is waited for by the
//! creation of its socket, and by a capped backoff only while the socket is there and refuses.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::future::Future;
use std::os::fd::{AsRawFd, RawFd};
use std::path::PathBuf;
use std::pin::Pin;
use std::time::Duration;

use rumqttc::v5::mqttbytes::v5::{Filter, Packet, SubscribeReasonCode};
use rumqttc::v5::mqttbytes::QoS;
use rumqttc::v5::{AsyncClient, Event, EventLoop};
use runtime::host::Submit;
use runtime::sources::{Running, Source};
use runtime::{TopicChanged, TopicFeed, TOPIC_FEED, TOPIC_STREAM};
use spira_pub::link::options_v5;
use spira_pub::topics::filter_is_well_formed;
use spira_pub::SocketWatch;
use tokio::io::unix::AsyncFd;
use tokio::io::Interest;
use tokio::sync::mpsc;

pub const NAME: &str = "topic.changed";
pub const BACKOFF_FIRST: Duration = Duration::from_millis(100);
pub const BACKOFF_CAP: Duration = Duration::from_secs(30);

/// The most a connect and its acknowledged subscription take together.
pub const DIAL_DEADLINE: Duration = Duration::from_secs(5);

/// One message the broker handed over; `retain` marks one it held from before the subscribe.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub topic: String,
    pub payload: Vec<u8>,
    pub retain: bool,
}

pub type Pending<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The one connection the source holds; a test hands it a scripted one.
pub trait Broker: Send {
    /// Connects and subscribes to `filters`, returning once the broker has acknowledged them.
    fn connect<'a>(&'a mut self, filters: &'a [String]) -> Pending<'a, Result<(), String>>;
    /// The next message; `Err` once the connection is gone.
    fn next(&mut self) -> Pending<'_, Result<Message, String>>;
    /// Resolves when the broker may be back: its socket made anew, or `retry` passed while the socket stands.
    fn returned(&mut self, retry: Duration) -> Pending<'_, ()>;
}

struct Armed(SocketWatch);

impl AsRawFd for Armed {
    fn as_raw_fd(&self) -> RawFd {
        self.0.fd().unwrap_or(-1)
    }
}

/// The broker on its Unix socket.
pub struct Mqtt {
    socket: PathBuf,
    client_id: String,
    /// The client is held because dropping it ends the connection.
    live: Option<(AsyncClient, EventLoop)>,
    early: VecDeque<Message>,
    watch: Option<AsyncFd<Armed>>,
    /// Why the socket is not watched, so that a lost broker is only retried on the backoff.
    unwatched: Option<String>,
    pub deadline: Duration,
}

fn message(p: rumqttc::v5::mqttbytes::v5::Publish) -> Message {
    Message {
        topic: String::from_utf8_lossy(&p.topic).into_owned(),
        payload: p.payload.to_vec(),
        retain: p.retain,
    }
}

impl Mqtt {
    pub fn new(socket: impl Into<PathBuf>) -> Mqtt {
        Mqtt {
            socket: socket.into(),
            client_id: format!("spira-runtime-sub-{}", std::process::id()),
            live: None,
            early: VecDeque::new(),
            watch: None,
            unwatched: None,
            deadline: DIAL_DEADLINE,
        }
    }

    /// Watches for the socket before a dial, so a broker that comes up during it is not missed.
    fn arm(&mut self) {
        if let Some(w) = &mut self.watch {
            w.get_mut().0.drain();
            return;
        }
        let mut watch = SocketWatch::new(&self.socket);
        let armed = watch.arm().and_then(|()| {
            AsyncFd::with_interest(Armed(watch), Interest::READABLE).map_err(|e| e.to_string())
        });
        match armed {
            Ok(fd) => (self.watch, self.unwatched) = (Some(fd), None),
            Err(why) => self.unwatched = Some(why),
        }
    }

    async fn dial(&mut self, filters: &[String]) -> Result<(), String> {
        self.arm();
        self.live = None;
        self.early.clear();
        let path = self
            .socket
            .to_str()
            .ok_or_else(|| format!("socket path {} is not UTF-8", self.socket.display()))?;
        let (client, mut events) =
            AsyncClient::new(options_v5(&self.client_id, path, self.deadline), 8);
        match events.poll().await.map_err(|e| e.to_string())? {
            Event::Incoming(Packet::ConnAck(_)) => {}
            other => return Err(format!("expected CONNACK, got {other:?}")),
        }
        client
            .try_subscribe_many(filters.iter().map(|f| Filter::new(f, QoS::AtLeastOnce)))
            .map_err(|e| e.to_string())?;
        loop {
            match events.poll().await.map_err(|e| e.to_string())? {
                // A broker may send what it retains ahead of the acknowledgement.
                Event::Incoming(Packet::Publish(p)) => self.early.push_back(message(p)),
                Event::Incoming(Packet::SubAck(ack)) => {
                    if let Some(refused) = ack
                        .return_codes
                        .iter()
                        .find(|c| !matches!(c, SubscribeReasonCode::Success(_)))
                    {
                        return Err(format!("the broker refused the subscription: {refused:?}"));
                    }
                    break;
                }
                _ => {}
            }
        }
        self.live = Some((client, events));
        Ok(())
    }

    async fn receive(&mut self) -> Result<Message, String> {
        if let Some(held) = self.early.pop_front() {
            return Ok(held);
        }
        let Some((_, events)) = &mut self.live else {
            return Err("not connected".into());
        };
        loop {
            match events.poll().await.map_err(|e| e.to_string())? {
                Event::Incoming(Packet::Publish(p)) => return Ok(message(p)),
                Event::Incoming(Packet::Disconnect(d)) => {
                    return Err(format!("the broker disconnected: {:?}", d.reason_code))
                }
                _ => {}
            }
        }
    }

    async fn wait(&mut self, retry: Duration) {
        let present = tokio::fs::try_exists(&self.socket).await.unwrap_or(false);
        let backoff = tokio::time::sleep(retry); // clock-safe: the retry wait on the source's own task
        let Some(watch) = &mut self.watch else {
            return backoff.await;
        };
        let created = async {
            loop {
                let Ok(mut ready) = watch.readable_mut().await else {
                    return std::future::pending().await;
                };
                let made = ready.get_inner_mut().0.drain();
                ready.clear_ready();
                if made {
                    return;
                }
            }
        };
        if present {
            tokio::select! {
                () = created => {}
                () = backoff => {}
            }
        } else {
            created.await;
        }
    }
}

impl Broker for Mqtt {
    fn connect<'a>(&'a mut self, filters: &'a [String]) -> Pending<'a, Result<(), String>> {
        Box::pin(async move {
            let deadline = self.deadline;
            // clock-safe: bounds socket I/O on the source's own task
            let dialed = tokio::time::timeout(deadline, self.dial(filters))
                .await
                .unwrap_or_else(|_| {
                    Err(format!(
                        "the broker did not acknowledge the subscription within {deadline:?}"
                    ))
                });
            dialed.map_err(|why| match &self.unwatched {
                Some(unwatched) => format!("{why}; its socket is not watched: {unwatched}"),
                None => why,
            })
        })
    }

    fn next(&mut self) -> Pending<'_, Result<Message, String>> {
        Box::pin(self.receive())
    }

    fn returned(&mut self, retry: Duration) -> Pending<'_, ()> {
        Box::pin(self.wait(retry))
    }
}

pub struct TopicSource {
    pub filters: Vec<String>,
    /// `None`: no row declares a topic, and the source parks.
    pub broker: Option<Box<dyn Broker>>,
}

impl TopicSource {
    pub fn configured(
        cfg: &dyn Fn(&str) -> Result<String, String>,
        filters: Vec<String>,
    ) -> Result<Self, String> {
        if let Some(bad) = filters.iter().find(|f| !filter_is_well_formed(f)) {
            return Err(format!(
                "a task row declares {bad:?}, which is not a topic filter"
            ));
        }
        let broker = match filters.is_empty() {
            true => None,
            false => Some(Box::new(Mqtt::new(
                spira_pub::configured_socket(cfg).map_err(|e| e.to_string())?,
            )) as Box<dyn Broker>),
        };
        Ok(TopicSource { filters, broker })
    }

    async fn serve(self, tx: mpsc::Sender<Submit>) {
        let TopicSource { filters, broker } = self;
        let Some(mut broker) = broker else {
            return tx.closed().await;
        };
        tokio::select! {
            () = tx.closed() => {}
            () = follow(&mut *broker, &filters, &tx) => {}
        }
    }
}

struct Say<'a> {
    tx: &'a mpsc::Sender<Submit>,
    sent: u64,
    /// What the last `topic.feed` said.
    up: Option<bool>,
}

impl Say<'_> {
    /// `false` once the host is gone.
    async fn send(&mut self, tag: &str, kind: runtime::EventKind) -> bool {
        self.sent += 1;
        self.tx
            .send(Submit::new(
                &format!("{tag}/{}", self.sent),
                TOPIC_STREAM,
                kind,
            ))
            .await
            .is_ok()
    }

    async fn feed(&mut self, up: bool, why: String) -> bool {
        if self.up.replace(up) == Some(up) {
            return true;
        }
        self.send(TOPIC_FEED, TopicFeed { up, why }.kind()).await
    }
}

async fn follow(broker: &mut dyn Broker, filters: &[String], tx: &mpsc::Sender<Submit>) {
    let mut say = Say {
        tx,
        sent: 0,
        up: None,
    };
    let mut retry = BACKOFF_FIRST;
    // Kept across subscriptions: each replays the end of every unit's last run.
    let mut ends = BTreeMap::<String, String>::new();
    loop {
        let why = match broker.connect(filters).await {
            Err(why) => why,
            Ok(()) => {
                retry = BACKOFF_FIRST;
                if !say.feed(true, String::new()).await {
                    return;
                }
                // Filters that overlap are each handed the same retained value.
                let mut held = BTreeSet::new();
                loop {
                    let m = match broker.next().await {
                        Ok(m) => m,
                        Err(why) => break why,
                    };
                    if m.retain && !held.insert(m.topic.clone()) {
                        continue;
                    }
                    if spira_pub::units::unit_of(&m.topic).is_some() {
                        let run = serde_json::from_slice::<spira_pub::units::Ran>(&m.payload)
                            .map(|ran| ran.invocation_id);
                        if let Ok(run) = run {
                            if ends.insert(m.topic.clone(), run.clone()) == Some(run) {
                                continue;
                            }
                        }
                        // The cockpit's unit probes must read again before the run this end causes.
                        cockpit_collect::probes::inputs::units_moved();
                    }
                    let change = TopicChanged {
                        topic: m.topic,
                        payload: String::from_utf8_lossy(&m.payload).into_owned(),
                    };
                    if !say.send(NAME, change.kind()).await {
                        return;
                    }
                }
            }
        };
        if !say.feed(false, why).await {
            return;
        }
        broker.returned(retry).await;
        retry = (retry * 2).min(BACKOFF_CAP);
    }
}

impl Source for TopicSource {
    fn name(&self) -> &str {
        NAME
    }

    fn run(self: Box<Self>, tx: mpsc::Sender<Submit>) -> Running {
        Box::pin(self.serve(tx))
    }
}
