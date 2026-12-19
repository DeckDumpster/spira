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
            // SAFETY: the watch owns its descriptor for the life of the AsyncFd.
            unsafe { AsyncFd::register_with_interest(Armed(watch), Interest::READABLE) }
                .map_err(|e| e.to_string())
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
                    // A cleared end is no end: nothing to wake, and no unit moved.
                    if spira_pub::units::withdrawn(&m.topic, &m.payload) {
                        continue;
                    }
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
                        held_inputs::units_moved();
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// One connect's script: whether it connects, then the messages, then why it ends.
    struct Life {
        connect: Result<(), String>,
        messages: Vec<Message>,
        ends: String,
    }

    struct Scripted {
        lives: VecDeque<Life>,
        current: VecDeque<Message>,
        ends: String,
        retries: Arc<Mutex<Vec<Duration>>>,
        done: Option<tokio::sync::oneshot::Sender<()>>,
    }

    impl Broker for Scripted {
        fn connect<'a>(&'a mut self, _: &'a [String]) -> Pending<'a, Result<(), String>> {
            Box::pin(async move {
                let Some(life) = self.lives.pop_front() else {
                    if let Some(done) = self.done.take() {
                        let _ = done.send(());
                    }
                    return std::future::pending().await;
                };
                self.current = life.messages.into();
                self.ends = life.ends;
                life.connect
            })
        }

        fn next(&mut self) -> Pending<'_, Result<Message, String>> {
            Box::pin(async move { self.current.pop_front().ok_or_else(|| self.ends.clone()) })
        }

        fn returned(&mut self, retry: Duration) -> Pending<'_, ()> {
            self.retries.lock().unwrap().push(retry);
            Box::pin(async {})
        }
    }

    fn msg(topic: &str, payload: &str, retain: bool) -> Message {
        Message {
            topic: topic.into(),
            payload: payload.as_bytes().to_vec(),
            retain,
        }
    }

    fn life(messages: Vec<Message>, ends: &str) -> Life {
        Life {
            connect: Ok(()),
            messages,
            ends: ends.into(),
        }
    }

    fn refused(why: &str) -> Life {
        Life {
            connect: Err(why.into()),
            messages: vec![],
            ends: String::new(),
        }
    }

    /// (tag, id, body) of every submission, and the retries asked for.
    async fn run(lives: Vec<Life>) -> (Vec<(String, String, String)>, Vec<Duration>) {
        let retries = Arc::new(Mutex::new(vec![]));
        let (done, dry) = tokio::sync::oneshot::channel();
        let mut broker = Scripted {
            lives: lives.into(),
            current: VecDeque::new(),
            ends: String::new(),
            retries: retries.clone(),
            done: Some(done),
        };
        let (tx, mut rx) = mpsc::channel(64);
        let filters = vec!["a/#".to_string()];
        tokio::select! {
            () = follow(&mut broker, &filters, &tx) => {}
            _ = dry => {}
        }
        let mut out = vec![];
        while let Ok(s) = rx.try_recv() {
            out.push((s.kind.tag, s.id, s.kind.body));
        }
        let retries = retries.lock().unwrap().clone();
        (out, retries)
    }

    #[test_id(th0o5vj)]
    #[tokio::test(start_paused = true)]
    async fn a_connect_says_the_feed_is_up_then_each_message_as_topic_changed() {
        let (said, _) = run(vec![life(vec![msg("a/b", "1", false)], "gone")]).await;
        let tags: Vec<&str> = said.iter().map(|s| s.0.as_str()).collect();
        assert_eq!(tags, [TOPIC_FEED, NAME, TOPIC_FEED]);
        assert_eq!(said[0].1, "topic.feed/1");
        assert_eq!(said[1].1, "topic.changed/2");
        let change: TopicChanged = serde_json::from_str(&said[1].2).unwrap();
        assert_eq!(
            (change.topic.as_str(), change.payload.as_str()),
            ("a/b", "1")
        );
    }

    #[test_id(to4ftm1)]
    #[tokio::test(start_paused = true)]
    async fn a_lost_connection_says_the_feed_is_down_with_why() {
        let (said, _) = run(vec![life(vec![], "the broker disconnected")]).await;
        let feed: TopicFeed = serde_json::from_str(&said.last().unwrap().2).unwrap();
        assert_eq!(
            (feed.up, feed.why.as_str()),
            (false, "the broker disconnected")
        );
    }

    #[test_id(tt86kwt)]
    #[tokio::test(start_paused = true)]
    async fn a_retained_value_handed_twice_by_overlapping_filters_is_said_once() {
        let (said, _) = run(vec![life(
            vec![
                msg("a/b", "1", true),
                msg("a/b", "1", true),
                msg("a/b", "2", false),
            ],
            "x",
        )])
        .await;
        let changes = said.iter().filter(|s| s.0 == NAME).count();
        assert_eq!(changes, 2);
    }

    fn ran(invocation: &str) -> String {
        format!(
            r#"{{"unit":"x.service","result":"success","exit_code":null,"exit_status":null,"ended_at":"t","invocation_id":"{invocation}"}}"#
        )
    }

    #[test_id(trs95dx)]
    #[tokio::test(start_paused = true)]
    async fn a_unit_end_replayed_with_the_same_invocation_is_said_once() {
        let topic = "unit/x.service/ran";
        let end = ran("inv1");
        let (said, _) = run(vec![
            life(vec![msg(topic, &end, false)], "x"),
            life(vec![msg(topic, &end, true)], "x"),
        ])
        .await;
        assert_eq!(said.iter().filter(|s| s.0 == NAME).count(), 1);
    }

    #[test_id(t9ri3ki)]
    #[tokio::test(start_paused = true)]
    async fn a_unit_end_with_a_new_invocation_is_said_again() {
        let topic = "unit/x.service/ran";
        let (said, _) = run(vec![life(
            vec![
                msg(topic, &ran("inv1"), false),
                msg(topic, &ran("inv2"), false),
            ],
            "x",
        )])
        .await;
        assert_eq!(said.iter().filter(|s| s.0 == NAME).count(), 2);
    }

    #[test_id(t9xirki)]
    #[tokio::test(start_paused = true)]
    async fn a_refused_connect_says_down_once_and_waits_longer_each_time_up_to_the_cap() {
        let lives = (0..10).map(|_| refused("no socket")).collect();
        let (said, retries) = run(lives).await;
        assert_eq!(said.iter().filter(|s| s.0 == TOPIC_FEED).count(), 1);
        assert_eq!(retries[0], BACKOFF_FIRST);
        assert_eq!(retries[1], BACKOFF_FIRST * 2);
        assert_eq!(*retries.last().unwrap(), BACKOFF_CAP);
    }

    #[test_id(txr2ppc)]
    #[tokio::test(start_paused = true)]
    async fn a_connect_that_works_starts_the_backoff_over() {
        let (_, retries) = run(vec![
            refused("a"),
            refused("b"),
            life(vec![], "x"),
            refused("c"),
        ])
        .await;
        assert_eq!(
            retries,
            [
                BACKOFF_FIRST,
                BACKOFF_FIRST * 2,
                BACKOFF_FIRST,
                BACKOFF_FIRST * 2
            ]
        );
    }

    fn ok_cfg(_: &str) -> Result<String, String> {
        Ok("sock".into())
    }

    #[test_id(te3kr9h)]
    #[test]
    fn with_no_filters_the_source_has_no_broker_and_parks() {
        let s = TopicSource::configured(&ok_cfg, vec![]).unwrap();
        assert!(s.broker.is_none());
    }

    #[test_id(tuvwhgm)]
    #[test]
    fn a_filter_that_is_not_well_formed_is_refused_naming_it() {
        let e = TopicSource::configured(&ok_cfg, vec!["a/#/b".into()])
            .err()
            .unwrap();
        assert!(e.contains("a/#/b"), "{e}");
    }

    #[test_id(tofieyn)]
    #[test]
    fn well_formed_filters_get_a_broker() {
        let s = TopicSource::configured(&ok_cfg, vec!["a/#".into()]).unwrap();
        assert!(s.broker.is_some());
    }

    #[test_id(tvu300n)]
    #[tokio::test(start_paused = true)]
    async fn a_cleared_units_end_is_not_sent_on_and_moves_no_units() {
        let before = held_inputs::units_count();
        let (said, _) = run(vec![life(vec![msg("unit/x.service/ran", "", true)], "x")]).await;
        assert!(said.iter().all(|s| s.0 == TOPIC_FEED), "{said:?}");
        assert_eq!(held_inputs::units_count(), before);
    }
}
