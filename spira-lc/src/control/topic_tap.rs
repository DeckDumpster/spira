//! The topic tap: a subscription to `#` on the broker that keeps one record per topic family ever
//! published, since the broker lists none and forgets chatter. It speaks MQTT 5 because a 3.1.1
//! subscription is handed every live publish with its retain flag cleared. It publishes only the
//! clearing of a retained `publisher/<name>` record whose name no family has as a resident.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use ports::{Rng, SeededRng};
use rumqttc::v5::mqttbytes::v5::{Filter, Packet, Publish, RetainForwardRule, SubscribeReasonCode};
use rumqttc::v5::mqttbytes::QoS;
use rumqttc::v5::{Client, ConnectionError, Event, MqttOptions, RecvTimeoutError};
use rumqttc::{Outgoing, Transport};
use serde::{Deserialize, Serialize};
use spira_pub::link::{nothing_listening, sleep_until_readable, wait_out_refusal};
use spira_pub::{topics, SocketWatch, CONNECT_DEADLINE, PUBLISHER_PROPERTY, RESIDENT_PROPERTY};
use state_store::{limits, Backend, Contract, Object, Request, Selector, Txn};

use super::store::Store;
use crate::control::keys;

/// The least time between two writes of the record, and between two tries of a broker or a store
/// that failed.
pub(crate) const FLUSH: Duration = Duration::from_secs(5);
/// How far a family's stored `last_seen` may trail while nothing else about it changes.
const LAST_SEEN_RESOLUTION: Duration = Duration::from_secs(60 * 60);
/// The first level of every publisher's presence topic, `publisher/<name>`.
const PRESENCE: &str = "publisher";
/// Publisher names kept per family, of each kind.
const NAMES: usize = 16;
/// Rows one txn writes, leaving room for the request and events keys.
const CHUNK: usize = limits::MAX_TXN_OPS - 2;
/// Clears sent and not yet acknowledged; the client's request queue holds 8, and the subscribe
/// is one of them.
const IN_FLIGHT: usize = 4;
/// A bypassing producer's payload has no cap of its own; the broker withholds a larger one.
const MAX_PACKET: u32 = 16 << 20;

/// What the store knows of one topic family.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct TopicRecord {
    family: String,
    /// The last publish's retain flag.
    retained: bool,
    /// Publishes both with and without the flag have been seen.
    mixed: bool,
    /// Milliseconds on the store's clock, as is `last_seen`.
    first_seen: u64,
    last_seen: u64,
    publishers: BTreeSet<String>,
    /// The names that said they live as long as what they publish.
    resident: BTreeSet<String>,
    /// What each publisher that declared it says becomes of this family's retained values when
    /// the thing they describe ends.
    #[serde(default)]
    ended: BTreeMap<String, topics::Ended>,
}

fn keep<'a>(names: &mut BTreeSet<String>, more: impl IntoIterator<Item = &'a str>) {
    for name in more {
        if names.len() < NAMES {
            names.insert(name.to_string());
        }
    }
}

impl TopicRecord {
    /// `self`, seen by this process, on top of what the store already held.
    fn after(self, stored: TopicRecord) -> TopicRecord {
        let mut all = stored;
        all.mixed |= self.mixed || all.retained != self.retained;
        all.retained = self.retained;
        all.last_seen = all.last_seen.max(self.last_seen);
        keep(
            &mut all.publishers,
            self.publishers.iter().map(String::as_str),
        );
        keep(&mut all.resident, self.resident.iter().map(String::as_str));
        all.ended.extend(self.ended);
        all
    }

    /// Whether a store holding `written` has to be told of `self`.
    fn outdates(&self, written: &TopicRecord) -> bool {
        u128::from(self.last_seen.saturating_sub(written.last_seen))
            >= LAST_SEEN_RESOLUTION.as_millis()
            || TopicRecord {
                last_seen: written.last_seen,
                ..self.clone()
            } != *written
    }
}

/// What the broker last said of one publisher name.
#[derive(Default)]
struct Presence {
    up: bool,
    /// When it was first heard gone since it was last up.
    gone_since: Option<Instant>,
    /// The families an up record announced, as filters.
    families: Vec<String>,
    /// The filters an up record declared the kind of.
    ended: BTreeMap<String, topics::Ended>,
}

struct Registry {
    /// How long a name stays gone before its record is cleared.
    hold: Duration,
    presence: BTreeMap<String, Presence>,
    rows: BTreeMap<String, TopicRecord>,
    /// Each family's record as it was read from the store, or last taken to be written.
    written: BTreeMap<String, TopicRecord>,
    /// The families whose row is still to be written.
    changed: BTreeSet<String>,
    /// The stored rows are in `rows`. Nothing is written before, or a row would lose its past.
    loaded: bool,
    /// Names whose clear this session has queued and the broker has not acknowledged.
    clearing: BTreeSet<String>,
}

impl Default for Registry {
    fn default() -> Self {
        Registry::holding(FLUSH)
    }
}

impl Registry {
    fn holding(hold: Duration) -> Registry {
        Registry {
            hold,
            presence: BTreeMap::new(),
            rows: BTreeMap::new(),
            written: BTreeMap::new(),
            changed: BTreeSet::new(),
            loaded: false,
            clearing: BTreeSet::new(),
        }
    }

    fn saw(
        &mut self,
        topic: &str,
        retained: bool,
        publisher: Option<&str>,
        resident: bool,
        now_ms: u64,
    ) {
        let family = topics::family(topic);
        let announced = self.announced(&family);
        let row = self
            .rows
            .entry(family.clone())
            .or_insert_with(|| TopicRecord {
                family: family.clone(),
                retained,
                mixed: false,
                first_seen: now_ms,
                last_seen: now_ms,
                publishers: BTreeSet::new(),
                resident: BTreeSet::new(),
                ended: BTreeMap::new(),
            });
        row.mixed |= row.retained != retained;
        row.retained = retained;
        row.last_seen = row.last_seen.max(now_ms);
        keep(&mut row.publishers, publisher);
        keep(
            &mut row.resident,
            publisher.filter(|p| resident && (announced.is_empty() || announced.contains(*p))),
        );
        self.settle(&family, &announced);
    }

    /// The up publishers that announced a filter meeting `family`.
    fn announced(&self, family: &str) -> BTreeSet<String> {
        let meets = |p: &Presence| {
            p.up && p
                .families
                .iter()
                .any(|f| topics::filter_meets_family(f, family))
        };
        self.presence
            .iter()
            .filter(|(_, p)| meets(p))
            .map(|(n, _)| n.clone())
            .collect()
    }

    /// What each up publisher that declared a filter meeting `family` declared of it.
    fn declared(&self, family: &str) -> BTreeMap<String, topics::Ended> {
        let mut kinds = BTreeMap::new();
        for (name, presence) in self.presence.iter().filter(|(_, p)| p.up) {
            let own = presence
                .ended
                .iter()
                .filter(|(f, _)| topics::filter_meets_family(f, family))
                .map(|(_, kind)| *kind)
                .min();
            kinds.extend(own.map(|kind| (name.clone(), kind)));
        }
        kinds
    }

    /// A family with an announcing publisher is resident to the announcers alone: a name an
    /// earlier release left is superseded.
    fn settle(&mut self, family: &str, announced: &BTreeSet<String>) {
        let declared = self.declared(family);
        let Some(row) = self.rows.get_mut(family) else {
            return;
        };
        if !announced.is_empty() {
            row.resident = announced.iter().take(NAMES).cloned().collect();
        }
        row.ended.extend(declared);
        if self
            .written
            .get(family)
            .is_none_or(|written| row.outdates(written))
        {
            self.changed.insert(family.to_string());
        }
    }

    /// Applies what the broker holds of `publisher/<name>`; an empty payload is a clearing.
    fn heard_presence(&mut self, name: &str, payload: &[u8], now_ms: u64) {
        let value: serde_json::Value = serde_json::from_slice(payload).unwrap_or_default();
        if value.is_null() {
            self.presence.remove(name);
        } else {
            let families = value["families"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|f| f.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            let ended = value["ended"]
                .as_object()
                .map(|o| {
                    o.iter()
                        .filter_map(|(f, k)| {
                            Some((f.clone(), serde_json::from_value(k.clone()).ok()?))
                        })
                        .collect()
                })
                .unwrap_or_default();
            let up = value["state"] == "up";
            let gone_since = if up {
                None
            } else {
                self.presence
                    .get(name)
                    .and_then(|p| p.gone_since)
                    .or_else(|| Some(Instant::now()))
            };
            self.presence.insert(
                name.to_string(),
                Presence {
                    up,
                    gone_since,
                    families,
                    ended,
                },
            );
        }
        self.reconcile(now_ms);
    }

    fn reconcile(&mut self, now_ms: u64) {
        if !self.loaded {
            return;
        }
        let wanted: BTreeSet<String> = self
            .presence
            .values()
            .filter(|p| p.up)
            .flat_map(|p| p.families.iter())
            .filter(|f| topics::family(f) == **f)
            .cloned()
            .collect();
        for family in wanted {
            self.rows
                .entry(family.clone())
                .or_insert_with(|| TopicRecord {
                    family,
                    retained: true,
                    mixed: false,
                    first_seen: now_ms,
                    last_seen: now_ms,
                    publishers: BTreeSet::new(),
                    resident: BTreeSet::new(),
                    ended: BTreeMap::new(),
                });
        }
        for family in self.rows.keys().cloned().collect::<Vec<_>>() {
            let announced = self.announced(&family);
            self.settle(&family, &announced);
        }
    }

    /// Up to `room` retained `publisher/<name>` records of names gone for a while and resident of
    /// no family, not already being cleared, which nothing else will ever clear. A name stays in
    /// `presence`, with its hold, until the broker acknowledges its clear.
    fn take_clears(&mut self, room: usize) -> Vec<String> {
        if !self.loaded {
            return Vec::new();
        }
        let resident: BTreeSet<&String> =
            self.rows.values().flat_map(|r| r.resident.iter()).collect();
        let hold = self.hold;
        let held = |p: &Presence| p.gone_since.is_some_and(|since| since.elapsed() >= hold);
        let clears: Vec<String> = self
            .presence
            .iter()
            .filter(|(n, p)| {
                !p.up && held(p) && !resident.contains(n) && !self.clearing.contains(*n)
            })
            .map(|(n, _)| n.clone())
            .take(room)
            .collect();
        self.clearing.extend(clears.iter().cloned());
        clears.iter().map(|n| format!("publisher/{n}")).collect()
    }

    /// The broker acknowledged the clear of `publisher/<name>`.
    fn cleared(&mut self, name: &str) {
        self.clearing.remove(name);
        self.presence.remove(name);
    }

    fn load(&mut self, stored: Vec<TopicRecord>, now_ms: u64) {
        for old in stored {
            let row = match self.rows.remove(&old.family) {
                Some(seen) => {
                    let row = seen.after(old.clone());
                    if !row.outdates(&old) {
                        self.changed.remove(&row.family);
                    }
                    row
                }
                None => old.clone(),
            };
            self.rows.insert(row.family.clone(), row);
            self.written.insert(old.family.clone(), old);
        }
        self.loaded = true;
        self.reconcile(now_ms);
    }

    fn take_changed(&mut self) -> Vec<TopicRecord> {
        let taken: Vec<TopicRecord> = std::mem::take(&mut self.changed)
            .iter()
            .filter_map(|f| self.rows.get(f).cloned())
            .collect();
        // A failed write leaves its families in `changed`, so recording them here loses nothing.
        self.written
            .extend(taken.iter().map(|r| (r.family.clone(), r.clone())));
        taken
    }
}

fn lock(registry: &Mutex<Registry>) -> MutexGuard<'_, Registry> {
    registry.lock().unwrap_or_else(|e| e.into_inner())
}

/// Loads the stored rows once, then writes every changed row in one txn (more only past the
/// store's txn limit). What could not be written stays changed. `writer` names this process.
fn flush<B: Backend>(
    registry: &Mutex<Registry>,
    contract: &Contract<B>,
    writer: &str,
) -> Result<(), String> {
    if !lock(registry).loaded {
        let (items, _) = contract
            .list(&[keys::TOPICS], &Selector::Everything)
            .map_err(|e| format!("the record is unread: {e}"))?;
        let stored = items
            .into_iter()
            .map(|i| {
                serde_json::from_value(i.value.data)
                    .map_err(|e| format!("the record is unread: {}: {e}", i.key))
            })
            .collect::<Result<_, String>>()?;
        lock(registry).load(stored, contract.wall_ms());
    }
    let changed = lock(registry).take_changed();
    for (n, chunk) in changed.chunks(CHUNK).enumerate() {
        if let Err(e) = write(contract, chunk, writer) {
            lock(registry)
                .changed
                .extend(changed[n * CHUNK..].iter().map(|r| r.family.clone()));
            return Err(format!("the record is unwritten: {e}"));
        }
    }
    Ok(())
}

fn write<B: Backend>(
    contract: &Contract<B>,
    rows: &[TopicRecord],
    writer: &str,
) -> Result<(), String> {
    let mut txn = Txn::new();
    for row in rows {
        txn = txn.put(
            &keys::topic(&row.family),
            Object::new(serde_json::to_value(row).map_err(|e| e.to_string())?),
        );
    }
    // The head moves with every commit, so no id that has committed is ever sent again.
    let head = contract.head().map_err(|e| e.to_string())?;
    contract
        .txn(
            &txn,
            &Request::new(&format!("{writer}/{head}"), "lc-serve", "topic-tap"),
        )
        .map(drop)
        .map_err(|e| e.to_string())
}

/// Flushes, then pauses [`FLUSH`], for as long as `pause` says to go on.
fn flush_every<B: Backend>(
    registry: &Mutex<Registry>,
    contract: &Contract<B>,
    writer: &str,
    mut pause: impl FnMut(Duration) -> bool,
) {
    let _holder = state_store::phases::holder_scoped("topic-flush", crate::slow::SERVER_CALLER);
    loop {
        if let Err(e) = flush(registry, contract, writer) {
            say(&format!("topic tap: {e}"));
        }
        if !pause(FLUSH) {
            return;
        }
    }
}

fn say(line: &str) {
    eprintln!("spira-lc serve: {line}");
}

/// Records what is published on the broker at `socket` in `store`, from two threads of its own. A
/// failure is logged and tried again; the store is served whatever happens here.
pub(crate) fn serve<B: Backend + Send + Sync + 'static>(
    store: &Arc<Store<B>>,
    broker: Result<(PathBuf, u64), String>,
    beat: Beat,
) {
    let started =
        broker.and_then(|(socket, seed)| start(store, socket, SeededRng::new(seed), beat));
    if let Err(e) = started {
        say(&format!("topics are not recorded: {e}"));
    }
}

/// The least time between two writes of the record and between two tries of a broker or a store
/// that failed, and how long a name stays gone before its record is cleared.
#[derive(Clone)]
pub(crate) struct Beat {
    pub every: Duration,
    pub hold: Duration,
    pub pace: Arc<dyn crate::serve::compose::Pace>,
}

fn start<B: Backend + Send + Sync + 'static>(
    store: &Arc<Store<B>>,
    socket: PathBuf,
    mut rng: SeededRng,
    beat: Beat,
) -> Result<(), String> {
    let registry = Arc::new(Mutex::new(Registry::holding(beat.hold)));
    // The broker drops the older of two clients sharing an id.
    let client_id = format!(
        "spira-lc-topics-{}-{:016x}",
        std::process::id(),
        rng.next_u64()
    );
    let spawn = |name: &str, body: Box<dyn FnOnce() + Send>| {
        std::thread::Builder::new()
            .name(name.into())
            .spawn(body)
            .map(drop)
            .map_err(|e| format!("cannot start {name}: {e}"))
    };
    let (flushed, flushing, writer) = (store.clone(), registry.clone(), client_id.clone());
    let paced = beat.clone();
    spawn(
        "lc-topic-flush",
        Box::new(move || {
            flush_every(&flushing, flushed.contract(), &writer, |_| {
                paced.pace.wait("topic-flush", paced.every);
                true
            })
        }),
    )?;
    let clocked = store.clone();
    spawn(
        "lc-topic-tap",
        Box::new(move || {
            let heard_by = registry.clone();
            let heard_now = clocked.clone();
            listen(&socket, &client_id, &registry, beat.every, |p| {
                let user = p
                    .properties
                    .as_ref()
                    .map_or(&[][..], |p| &p.user_properties);
                let property = |name: &str| {
                    user.iter()
                        .find(|(k, _)| k == name)
                        .map(|(_, v)| v.as_str())
                };
                let topic = String::from_utf8_lossy(&p.topic);
                let now = clocked.contract().wall_ms();
                let mut registry = lock(&heard_by);
                registry.saw(
                    &topic,
                    p.retain,
                    property(PUBLISHER_PROPERTY),
                    property(RESIDENT_PROPERTY) == Some("true"),
                    now,
                );
                if let Some(name) = topic
                    .strip_prefix(PRESENCE)
                    .and_then(|n| n.strip_prefix('/'))
                    .filter(|n| !n.contains('/'))
                {
                    registry.heard_presence(name, &p.payload, heard_now.contract().wall_ms());
                }
                drop(registry);
                beat.pace.heard(&topic);
            })
        }),
    )
}

/// Why a session ended.
struct Ended {
    why: String,
    /// It got as far as the broker's answer to the connect.
    connected: bool,
    refused: bool,
}

/// Holds a subscription for as long as there is a broker, waiting for the next one to make its
/// socket in between.
fn listen(
    socket: &Path,
    client_id: &str,
    registry: &Mutex<Registry>,
    beat: Duration,
    mut heard: impl FnMut(&Publish),
) {
    let mut watch = SocketWatch::new(socket);
    // Whether the broker's socket has just appeared, so a refusal is a not-yet.
    let mut announced = false;
    // An outage is logged when it starts, not at every try.
    let mut down = false;
    loop {
        let armed = watch.arm();
        watch.drain();
        let attempt = |_| {
            let ended = session(socket, client_id, registry, beat, &mut heard);
            if ended.refused {
                Err(ended)
            } else {
                Ok(ended)
            }
        };
        let ended = wait_out_refusal(announced, CONNECT_DEADLINE, attempt, |_| true)
            .unwrap_or_else(|refused| refused);
        if ended.connected {
            say(&format!("topic tap: lost the broker: {}", ended.why));
            // Once at once, in case only this connection went.
            (announced, down) = (false, false);
            continue;
        }
        if !std::mem::replace(&mut down, true) {
            let unwatched = armed.err().map(|e| format!(" ({e})")).unwrap_or_default();
            say(&format!(
                "topic tap: cannot connect: {}{unwatched}",
                ended.why
            ));
        }
        sleep_until_readable([watch.fd(), None], Some(beat));
        announced = watch.drain();
    }
}

/// One connection, from the attempt to its end.
fn session(
    socket: &Path,
    client_id: &str,
    registry: &Mutex<Registry>,
    beat: Duration,
    heard: &mut impl FnMut(&Publish),
) -> Ended {
    let unmade = |why: String, refused: bool| Ended {
        why,
        connected: false,
        refused,
    };
    let Some(path) = socket.to_str() else {
        return unmade(
            format!("socket path {} is not UTF-8", socket.display()),
            false,
        );
    };
    let mut options = MqttOptions::new(client_id, path, 0);
    options.set_transport(Transport::Unix);
    options.set_connection_timeout(CONNECT_DEADLINE.as_secs());
    options.set_max_packet_size(Some(MAX_PACKET));
    let (client, mut connection) = Client::new(options, 8);
    match connection.recv_timeout(CONNECT_DEADLINE) {
        Ok(Ok(Event::Incoming(Packet::ConnAck(_)))) => {}
        Ok(Err(e)) => {
            let refused = matches!(&e, ConnectionError::Io(io) if nothing_listening(io));
            return unmade(e.to_string(), refused);
        }
        other => return unmade(format!("no CONNACK: {other:?}"), false),
    }
    let mut everything = Filter::new("#", QoS::AtMostOnce);
    everything.preserve_retain = true;
    // A value the broker replays at subscribe is not a publish.
    everything.retain_forward_rule = RetainForwardRule::Never;
    let mut presence = Filter::new(format!("{}/+", PRESENCE), QoS::AtMostOnce);
    presence.preserve_retain = true;
    presence.retain_forward_rule = RetainForwardRule::OnEverySubscribe;
    let ended = |why: String| Ended {
        why,
        connected: true,
        refused: false,
    };
    if let Err(e) = client.try_subscribe_many([everything, presence]) {
        return unmade(format!("cannot subscribe: {e}"), false);
    }
    lock(registry).clearing.clear();
    // Topics queued and not yet given a packet id, then the ids awaiting an acknowledgement.
    let mut queued: VecDeque<String> = VecDeque::new();
    let mut unacked: BTreeMap<u16, String> = BTreeMap::new();
    loop {
        let room = IN_FLIGHT.saturating_sub(queued.len() + unacked.len());
        for topic in lock(registry).take_clears(room) {
            if let Err(e) =
                client.try_publish(topic.clone(), QoS::AtLeastOnce, true, Vec::<u8>::new())
            {
                return ended(format!("cannot clear a retained record: {e}"));
            }
            queued.push_back(topic);
        }
        match connection.recv_timeout(beat) {
            Ok(Ok(Event::Outgoing(Outgoing::Publish(id)))) => {
                unacked.extend(queued.pop_front().map(|t| (id, t)))
            }
            Ok(Ok(Event::Incoming(Packet::PubAck(ack)))) => {
                if let Some(topic) = unacked.remove(&ack.pkid) {
                    say(&format!("topic tap: cleared {topic}"));
                    lock(registry).cleared(topic.strip_prefix("publisher/").unwrap_or(&topic));
                }
            }
            Ok(Ok(Event::Incoming(Packet::Publish(p)))) => heard(&p),
            Ok(Ok(Event::Incoming(Packet::SubAck(ack)))) => {
                if !ack
                    .return_codes
                    .iter()
                    .all(|c| matches!(c, SubscribeReasonCode::Success(_)))
                {
                    return unmade(
                        format!(
                            "the broker refused the subscription: {:?}",
                            ack.return_codes
                        ),
                        false,
                    );
                }
                say("topic tap subscribed");
            }
            Ok(Ok(_)) => {}
            Ok(Err(e)) => return ended(e.to_string()),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return ended("the client closed".to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use runtime::ports::VirtualClock;
    use state_store::{Config, MemBackend, Ports};

    use super::*;

    fn contract() -> Contract<MemBackend> {
        Contract::open(
            MemBackend::new(),
            Ports::virtual_clock(&VirtualClock::new(0)),
            Config {
                min_lock_ttl_ms: 1_000,
            },
        )
        .unwrap()
    }

    fn stored(contract: &Contract<MemBackend>, family: &str) -> TopicRecord {
        serde_json::from_value(
            contract
                .get(&keys::topic(family))
                .unwrap()
                .unwrap()
                .value
                .data,
        )
        .unwrap()
    }

    #[test_id(t0bllvw)]
    #[test]
    fn a_row_seen_before_the_store_was_read_keeps_the_past_the_store_holds() {
        let contract = contract();
        let before = Mutex::new(Registry::default());
        lock(&before).saw("a/sp-1", true, Some("old"), false, 100);
        flush(&before, &contract, "first").unwrap();
        let mut again = Registry::default();
        again.saw("a/sp-2", false, Some("new"), true, 500);
        flush(&Mutex::new(again), &contract, "second").unwrap();
        let got = stored(&contract, "a/+");
        assert_eq!(
            (got.retained, got.mixed, got.first_seen, got.last_seen),
            (false, true, 100, 500)
        );
        assert_eq!(
            got.publishers,
            BTreeSet::from(["new".to_string(), "old".to_string()])
        );
        assert_eq!(got.resident, BTreeSet::from(["new".to_string()]));
    }

    #[test_id(tnnwutw)]
    #[test]
    fn any_number_of_publishes_cost_one_write_a_flush_and_a_quiet_flush_writes_nothing() {
        let contract = contract();
        let registry = Mutex::new(Registry::default());
        for n in 0..100 {
            lock(&registry).saw(&format!("a/sp-{n}"), true, None, false, n);
            lock(&registry).saw(&format!("b/sp-{n}"), false, None, false, n);
        }
        let head = contract.head().unwrap();
        flush(&registry, &contract, "w").unwrap();
        assert_eq!(contract.head().unwrap(), head + 1);
        flush(&registry, &contract, "w").unwrap();
        assert_eq!(contract.head().unwrap(), head + 1);
    }

    #[test_id(tnkz8j9)]
    #[test]
    fn more_changed_families_than_one_txn_holds_are_all_written() {
        let contract = contract();
        let registry = Mutex::new(Registry::default());
        // Letters only, so each is a family of its own.
        let letter = |n: usize| char::from(b'a' + (n % 26) as u8);
        for n in 0..CHUNK * 2 + 1 {
            lock(&registry).saw(
                &format!("f/{}{}", letter(n / 26), letter(n)),
                true,
                None,
                false,
                1,
            );
        }
        flush(&registry, &contract, "w").unwrap();
        assert_eq!(
            contract
                .list(&[keys::TOPICS], &Selector::Everything)
                .unwrap()
                .0
                .len(),
            CHUNK * 2 + 1
        );
    }

    #[test_id(toml48z)]
    #[test]
    fn the_flush_loop_writes_once_between_pauses_however_much_is_published() {
        let contract = contract();
        let registry = Mutex::new(Registry::default());
        let head = contract.head().unwrap();
        let mut pauses = 0;
        flush_every(&registry, &contract, "w", |pause| {
            assert_eq!(pause, FLUSH);
            assert!(
                contract.head().unwrap() <= head + pauses,
                "more than one write before pause {pauses}"
            );
            pauses += 1;
            for n in 0..100 {
                lock(&registry).saw(
                    &format!("a/sp-{n}"),
                    true,
                    None,
                    false,
                    pauses * LAST_SEEN_RESOLUTION.as_millis() as u64 + n,
                );
            }
            pauses < 4
        });
        assert_eq!(contract.head().unwrap(), head + 3);
    }

    #[test_id(tfo83m4)]
    #[test]
    fn the_flush_loop_holds_the_writer_under_its_own_name() {
        let mut label = None;
        flush_every(&Mutex::new(Registry::default()), &contract(), "w", |_| {
            label = Some(state_store::phases::holder());
            false
        });
        assert_eq!(
            label,
            Some((
                "topic-flush".to_string(),
                crate::slow::SERVER_CALLER.to_string()
            ))
        );
    }

    #[test_id(thkmxbj)]
    #[test]
    fn rows_a_failed_write_left_behind_are_written_by_the_next_flush() {
        let contract = contract();
        let registry = Mutex::new(Registry::default());
        for n in 0..CHUNK {
            lock(&registry).saw(&format!("a{n:03}"), true, None, false, 1);
        }
        // Sorts last, so it is in the second txn, which the store refuses for its size.
        let oversize = "z".repeat(limits::MAX_REQUEST_BYTES);
        lock(&registry).saw("y", true, None, false, 1);
        lock(&registry).saw(&oversize, true, None, false, 1);
        let why = flush(&registry, &contract, "w").unwrap_err();
        assert!(why.contains("unwritten"), "{why}");
        let written = || {
            contract
                .list(&[keys::TOPICS], &Selector::Everything)
                .unwrap()
                .0
                .len()
        };
        assert_eq!(written(), CHUNK, "the first txn committed");
        lock(&registry).rows.remove(&oversize);
        flush(&registry, &contract, "w").unwrap();
        assert_eq!(written(), CHUNK + 1);
    }

    #[test_id(tgq7dhc)]
    #[test]
    fn nothing_is_written_until_the_stored_rows_are_read_and_their_past_survives() {
        let contract = contract();
        let before = Mutex::new(Registry::default());
        lock(&before).saw("a/sp-1", true, None, false, 100);
        flush(&before, &contract, "first").unwrap();
        let unreadable = Txn::new().put(&keys::topic("bad"), Object::new(serde_json::json!({})));
        contract
            .txn(&unreadable, &Request::new("bad", "t", "t"))
            .unwrap();
        let again = Mutex::new(Registry::default());
        lock(&again).saw("a/sp-2", true, Some("new"), false, 500);
        let head = contract.head().unwrap();
        let why = flush(&again, &contract, "second").unwrap_err();
        assert!(why.contains("unread"), "{why}");
        assert_eq!(contract.head().unwrap(), head);
        contract
            .delete(&keys::topic("bad"), None, &Request::new("mend", "t", "t"))
            .unwrap();
        flush(&again, &contract, "second").unwrap();
        assert_eq!(
            (
                stored(&contract, "a/+").first_seen,
                stored(&contract, "a/+").last_seen
            ),
            (100, 500)
        );
    }

    #[test_id(t82u68y)]
    #[test]
    fn the_topics_verb_pages_from_the_store_and_refuses_a_limit_outside_its_bounds() {
        let store = Store::new(contract(), 1_000);
        let registry = Mutex::new(Registry::default());
        for topic in ["a", "b"] {
            lock(&registry).saw(topic, true, None, false, 1);
        }
        flush(&registry, store.contract(), "w").unwrap();
        let ask = |flags: &[&str]| {
            let argv: Vec<String> = ["topics"]
                .iter()
                .chain(flags)
                .map(|s| s.to_string())
                .collect();
            crate::control::verbs::run(&store, &argv, crate::control::served::process().now())
        };
        let read =
            |flags: &[&str]| -> serde_json::Value { serde_json::from_str(&ask(flags).1).unwrap() };
        assert_eq!(
            (
                read(&["--limit", "2"])["topics"].as_array().unwrap().len(),
                &read(&["--limit", "2"])["next"]
            ),
            (2, &serde_json::Value::Null)
        );
        assert_eq!(read(&["--limit", "1"])["next"], "a");
        assert_eq!(read(&["--after", "a"])["topics"][0]["family"], "b");
        assert_eq!(read(&["--limit", "10000"])["next"], serde_json::Value::Null);
        for bad in ["0", "10001", "many"] {
            let (code, out) = ask(&["--limit", bad]);
            assert_eq!(code, spira_lc::CANNOT_TELL, "{bad}: {out}");
            assert!(out.contains("--limit"), "{out}");
        }
    }

    /// How far the store's head moves over a flush after each of two publishes of one family,
    /// each `(retained, publisher, at)`, and the record it then holds.
    fn two_publishes(first: (bool, &str, u64), second: (bool, &str, u64)) -> (u64, TopicRecord) {
        let contract = contract();
        let registry = Mutex::new(Registry::default());
        let head = contract.head().unwrap();
        for (retained, publisher, at) in [first, second] {
            lock(&registry).saw("a/sp-1", retained, Some(publisher), false, at);
            flush(&registry, &contract, "w").unwrap();
        }
        (contract.head().unwrap() - head, stored(&contract, "a/+"))
    }

    #[test_id(tbl0wdv)]
    #[test]
    fn a_family_that_publishes_again_as_before_is_not_written_again() {
        let (writes, got) = two_publishes((true, "p", 1_000), (true, "p", 6_000));
        assert_eq!((writes, got.last_seen), (1, 1_000));
    }

    #[test_id(t44mwha)]
    #[test]
    fn a_new_publisher_name_or_a_flipped_retain_flag_is_written_at_the_next_flush() {
        let (writes, got) = two_publishes((true, "p", 1_000), (true, "q", 6_000));
        assert_eq!(
            (writes, got.publishers, got.last_seen),
            (2, BTreeSet::from(["p".to_string(), "q".to_string()]), 6_000)
        );
        let (writes, got) = two_publishes((true, "p", 1_000), (false, "p", 6_000));
        assert_eq!(
            (writes, got.retained, got.mixed, got.last_seen),
            (2, false, true, 6_000)
        );
    }

    #[test_id(tep596t)]
    #[test]
    fn a_last_seen_a_whole_resolution_newer_than_the_stored_one_is_written() {
        let resolution = LAST_SEEN_RESOLUTION.as_millis() as u64;
        let (writes, got) = two_publishes((true, "p", 1_000), (true, "p", 999 + resolution));
        assert_eq!((writes, got.last_seen), (1, 1_000));
        let (writes, got) = two_publishes((true, "p", 1_000), (true, "p", 1_001 + resolution));
        assert_eq!((writes, got.last_seen), (2, 1_001 + resolution));
    }

    /// How far the head moves when a second process, having loaded what a first wrote, hears
    /// the same publish again, before or after that load.
    fn writes_after_a_restart(heard_before_the_load: bool) -> u64 {
        let contract = contract();
        let before = Mutex::new(Registry::default());
        lock(&before).saw("a/sp-1", true, Some("p"), false, 1_000);
        flush(&before, &contract, "first").unwrap();
        let again = Mutex::new(Registry::default());
        let head = contract.head().unwrap();
        if !heard_before_the_load {
            flush(&again, &contract, "second").unwrap();
        }
        lock(&again).saw("a/sp-1", true, Some("p"), false, 6_000);
        flush(&again, &contract, "second").unwrap();
        contract.head().unwrap() - head
    }

    #[test_id(txq33sy)]
    #[test]
    fn a_stored_family_that_publishes_as_before_after_a_restart_is_not_written() {
        assert_eq!(writes_after_a_restart(false), 0);
    }

    #[test_id(thc15bv)]
    #[test]
    fn a_publish_heard_before_the_store_was_read_that_adds_nothing_is_not_written() {
        assert_eq!(writes_after_a_restart(true), 0);
    }

    #[test_id(tut4qba)]
    #[test]
    fn the_kinds_a_publisher_declares_in_its_up_record_are_stored_on_the_families_it_meets() {
        let declaring = |name: &str, kind: topics::Ended, family: &str| {
            let p = spira_pub::Publisher::offline(name).unwrap();
            p.ended_values(kind, &[family]);
            p.up_record().to_string()
        };
        let mut registry = Registry::default();
        for (name, kind, family) in [
            ("lc-serve", topics::Ended::Keeps, "pr/+/+"),
            ("other", topics::Ended::Clears, "pr/#"),
            ("lc-serve", topics::Ended::Keeps, "pr/+/+"),
        ] {
            registry.heard_presence(name, declaring(name, kind, family).as_bytes(), 1);
        }
        registry.saw("pr/spira/7", true, Some("lc-serve"), true, 1);
        registry.saw("ask/sp-a", true, Some("lc-serve"), true, 1);

        assert_eq!(
            registry.rows["pr/spira/+"].ended,
            BTreeMap::from([
                ("lc-serve".to_string(), topics::Ended::Keeps),
                ("other".to_string(), topics::Ended::Clears)
            ])
        );
        assert!(registry.rows["ask/+"].ended.is_empty());
        let stored = serde_json::to_value(&registry.rows["pr/spira/+"]).unwrap();
        assert_eq!(stored["ended"]["lc-serve"], "keeps");
    }

    #[test_id(twu1ep6)]
    #[test]
    fn each_declared_filter_of_the_standing_families_meets_the_family_its_topics_are_recorded_under(
    ) {
        for (filter, topic) in [
            (topics::ALARMS, "alarm/strand/c-1"),
            (topics::ASKS, "ask/sp-a"),
            (topics::WATCH_ROWS, "watch/queue-held/r"),
            (topics::MAIL, "mail/concierge"),
            (topics::DUTIES, "duty/concierge/d-1"),
            (topics::SESSION_AGES, "session/sp-a/age/15m"),
            (topics::RED_TESTS, "test/t274ltk/red"),
            (topics::REVIEWS, "review/wiki-a"),
            (spira_pub::round::FILTER, "round/spira/r-1"),
            (topics::PRS, "pr/spira/7"),
            (topics::ISSUES, "issue/spira/12"),
            (topics::RUNS, "run/spira/deploy.yml"),
        ] {
            let p = spira_pub::Publisher::offline("w").unwrap();
            p.ended_values(topics::Ended::Clears, &[filter]);
            let mut registry = Registry::default();
            registry.heard_presence("w", p.up_record().to_string().as_bytes(), 1);
            registry.saw(topic, true, Some("w"), false, 1);
            let family = topics::family(topic);
            assert_eq!(
                registry.rows[&family].ended.get("w"),
                Some(&topics::Ended::Clears),
                "{filter} -> {family}"
            );
        }
    }

    #[test_id(t2nybxa)]
    #[test]
    fn a_family_keeps_at_most_sixteen_publisher_names_sorted() {
        let mut registry = Registry::default();
        for n in (0..NAMES + 4).rev() {
            registry.saw("a/sp-1", true, Some(&format!("p{n:02}")), true, 1);
        }
        let row = &registry.rows["a/+"];
        assert_eq!((row.publishers.len(), row.resident.len()), (NAMES, NAMES));
        assert_eq!(
            row.publishers.iter().next().map(String::as_str),
            Some("p04")
        );
    }

    #[test_id(to07vxq)]
    #[test]
    fn an_unacknowledged_clear_keeps_its_name_and_hold_and_is_offered_again_next_session() {
        let mut registry = Registry {
            loaded: true,
            ..Registry::default()
        };
        let long_gone = Instant::now() - FLUSH;
        for n in 0..6 {
            registry.presence.insert(
                format!("g{n}"),
                Presence {
                    up: false,
                    gone_since: Some(long_gone),
                    families: Vec::new(),
                    ended: BTreeMap::new(),
                },
            );
        }
        assert_eq!(registry.take_clears(4).len(), 4);
        assert_eq!(
            registry.take_clears(4),
            ["publisher/g4", "publisher/g5"],
            "names being cleared are not offered twice"
        );
        registry.cleared("g0");
        assert!(!registry.presence.contains_key("g0"));
        registry.clearing.clear();
        assert_eq!(
            registry.take_clears(10).len(),
            5,
            "the session broke: the five unacknowledged are due again at once"
        );
        assert!(registry
            .presence
            .values()
            .all(|p| p.gone_since == Some(long_gone)));
    }
}
