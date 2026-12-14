//! `spira-sub run`: the one broker connection, the control socket over it and the set file.
//! While no batch is pending and the broker answers, only the gauge heartbeat wakes on a timer.

use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use ports::Clock;
use rumqttc::v5::mqttbytes::v5::{Filter, Packet};
use rumqttc::v5::mqttbytes::QoS;
use rumqttc::v5::{Client, Connection, Event};
use serde::Deserialize;
use serde_json::json;
use spira_otel::metrics::{MetricsSink, Point};
use spira_pub::link::{sleep_until_readable, Dial};
use spira_pub::{SocketWatch, CONNECT_DEADLINE};
use spira_store::lc_call::LcClient;

use crate::core::{Core, Mode, Out, Owed, Saved, TopicRow, LIVENESS};
use crate::protocol::{Delivery, Reading, ReadingState, Reply, Request, SUPERSEDED};
use crate::transcript;

/// The most a command waits for the broker to acknowledge what it asked of it.
const ACK_DEADLINE: Duration = Duration::from_secs(3);
/// Before trying again a broker that is there and did not take the connection.
const RETRY: Duration = Duration::from_secs(5);
/// The longest one sleep toward a timer, so a stepped wall clock is noticed.
const TIMER_SLICE: Duration = Duration::from_secs(60);
/// The most the whole topic record is waited for: with [`ACK_DEADLINE`], inside the time an
/// `add` waits for its reply.
const READ_DEADLINE: Duration = Duration::from_millis(1500);
/// Requests the client holds ahead of the connection: the whole set, resubscribed at once.
const CHANNEL: usize = 1 << 12;
/// The most a superseded reader is waited for to take what is queued for it.
const FAREWELL_DEADLINE: Duration = Duration::from_secs(3);
/// Deliveries a reader may fall behind before it is cut off; it re-attaches.
const BACKLOG: usize = 1 << 16;
/// How long a line may wait for its ack before the session reads unconfirmed.
const UNCONFIRMED_AFTER: Duration = Duration::from_secs(15 * 60);

pub const DELIVERIES: &str = "spira_sub_deliveries";
pub const SUBSCRIPTIONS: &str = "spira_sub_subscriptions";
pub const COMMANDS: &str = "spira_sub_control_commands";
pub const UNDELIVERED: &str = "spira_sub_undelivered";
pub const ACKING_READER: &str = "spira_sub_acking_reader";
pub const OLDEST_UNACKED_SENT: &str = "spira_sub_oldest_unacked_sent_seconds";
/// The reader gauges are pushed this often while unchanged, so a stopped process goes stale.
const HEARTBEAT: Duration = Duration::from_secs(60);

pub struct Options {
    pub name: String,
    pub broker: PathBuf,
    pub control_dir: PathBuf,
    /// The run directory, where the Concierge's session record is kept.
    pub run: PathBuf,
    pub clock: Arc<dyn Clock>,
    pub metrics: Option<MetricsSink>,
    pub seen: Seen,
    /// How long a publisher stays gone before a subscription is told.
    pub gone_grace: Duration,
}

/// Where an acked delivery of `mail/<mailbox>/<id>` is filed as seen: only in a registered
/// reader's mailbox, so the operator's own seen state is left to the operator.
pub struct Seen {
    pub mail_root: PathBuf,
    pub mailboxes: Vec<String>,
}

impl Seen {
    fn file(&self, subscriber: &str, topic: &str) {
        let Some((mailbox, id)) = topic
            .strip_prefix("mail/")
            .and_then(|rest| rest.split_once('/'))
        else {
            return;
        };
        // An id of more levels is a path, and could name a file in another mailbox.
        if id.contains('/') || !self.mailboxes.iter().any(|m| m == mailbox) {
            return;
        }
        if let Err(e) = mail::maildir::mark_seen_by_id(&self.mail_root.join(mailbox), id) {
            say(subscriber, &format!("cannot mark {topic} seen: {e}"));
        }
    }
}

pub fn socket_path(control_dir: &Path, name: &str) -> PathBuf {
    control_dir.join(format!("{name}.sock"))
}

pub fn set_path(control_dir: &Path, name: &str) -> PathBuf {
    control_dir.join(format!("{name}.subs"))
}

#[derive(Debug, PartialEq)]
enum Happened {
    Delivered(usize),
    Command(&'static str),
    /// Only the gauges moved.
    Held,
}

/// What the pushing thread is woken with.
enum Sample {
    /// One thing that happened, and what was held once it had.
    Happened {
        what: Happened,
        subscriptions: usize,
        unacked: usize,
    },
    Reader(ReaderGauges),
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct ReaderGauges {
    acking: bool,
    oldest_unacked_sent_ms: Option<u64>,
}

/// Pushes from its own thread, woken only by a sample, so a slow store delays no delivery.
fn telemetry(
    mut push: impl FnMut(&[Point], &[(&str, &str)]) + Send + 'static,
    name: String,
) -> Option<SyncSender<Sample>> {
    let (tx, rx) = sync_channel::<Sample>(1024);
    let spawned = std::thread::Builder::new()
        .name("spira-sub-otel".into())
        .spawn(move || {
            for sample in rx {
                let mut labels = vec![("subscriber", name.as_str())];
                let gauge = |name, value| Point::Gauge { name, value };
                let points: Vec<Point> = match sample {
                    Sample::Happened {
                        what,
                        subscriptions,
                        unacked,
                    } => {
                        let (count, command) = match what {
                            Happened::Delivered(n) => (
                                Some(Point::Count {
                                    name: DELIVERIES,
                                    value: n as u64,
                                }),
                                None,
                            ),
                            Happened::Command(command) => (
                                Some(Point::Count {
                                    name: COMMANDS,
                                    value: 1,
                                }),
                                Some(command),
                            ),
                            Happened::Held => (None, None),
                        };
                        labels.extend(command.map(|c| ("command", c)));
                        count
                            .into_iter()
                            .chain([
                                gauge(SUBSCRIPTIONS, subscriptions as f64),
                                gauge(UNDELIVERED, unacked as f64),
                            ])
                            .collect()
                    }
                    Sample::Reader(reader) => vec![
                        gauge(ACKING_READER, f64::from(u8::from(reader.acking))),
                        gauge(
                            OLDEST_UNACKED_SENT,
                            reader
                                .oldest_unacked_sent_ms
                                .map_or(0.0, |ms| ms as f64 / 1000.0),
                        ),
                    ],
                };
                push(&points, &labels);
            }
        });
    spawned.ok().map(|_| tx)
}

struct Reader {
    id: u64,
    /// Each element is written as it is, with a newline.
    lines: SyncSender<String>,
    /// What a `follow`, which acks nothing, would be sent were it the only reader. Its lines go
    /// to it while no reader acks; otherwise it is sent copies of the acking reader's.
    view: Option<Box<Core>>,
    /// The socket of a receiving reader, closed once a newer one takes its place.
    socket: Option<UnixStream>,
}

impl Reader {
    fn receiving(&self) -> bool {
        self.view.is_none()
    }
}

struct State {
    core: Core,
    client: Option<Client>,
    /// Connections made so far: an acknowledgement counts only on the one that was asked.
    connection: u64,
    /// This connection's `up` payload, until it comes back.
    up: Option<String>,
    /// The broker held this subscriber's state from before this connection.
    kept: bool,
    asked: u64,
    acked: u64,
    readers: Vec<Reader>,
    next_reader: u64,
    /// The last read of the topic record failed, and has been logged.
    record_failing: bool,
    last_ack_ms: Option<u64>,
    /// The reading state as last judged, and when it was entered.
    entered: (ReadingState, u64),
    /// The reading payload this connection has been given.
    told: Option<String>,
    /// What a replay has sent and is yet to be logged.
    owed: Owed,
    /// The reader gauges last handed to be pushed, and when.
    gauged: Option<(ReaderGauges, u64)>,
}

/// How the set file's new text reaches disk.
type SetWriter = dyn Fn(&Path, &str) -> std::io::Result<()> + Send + Sync;

struct Server {
    name: String,
    set: PathBuf,
    run: PathBuf,
    write_set: Box<SetWriter>,
    state: Mutex<State>,
    changed: Condvar,
    telemetry: Option<SyncSender<Sample>>,
    /// Where the topic record is read, or why there is nowhere.
    store: Result<LcClient, String>,
    seen: Seen,
}

fn say(name: &str, line: &str) {
    eprintln!("spira-sub[{name}]: {line}");
}

/// The set, or an empty one when no file is there yet. A file that does not parse is refused:
/// starting empty would overwrite it.
fn load(path: &Path) -> Result<Saved, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text)
            .map_err(|e| format!("{} is not a subscription set: {e}", path.display())),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(Saved::default()),
        Err(e) => Err(format!("cannot read {}: {e}", path.display())),
    }
}

fn store(write: &SetWriter, path: &Path, saved: &Saved) -> std::io::Result<()> {
    write(path, &(serde_json::to_string(saved)? + "\n"))
}

/// The whole topic record, `spira-lc topics` page by page.
fn read_topics(store: &LcClient) -> Result<Vec<TopicRow>, String> {
    #[derive(Deserialize)]
    struct Page {
        topics: Vec<TopicRow>,
        next: Option<String>,
    }
    let mut rows = Vec::new();
    let mut argv = vec!["topics".to_string()];
    // Real time: this bounds socket I/O.
    let began = Instant::now();
    loop {
        let left = READ_DEADLINE.saturating_sub(began.elapsed());
        if left.is_zero() {
            return Err(format!(
                "`spira-lc topics` was still paging after {READ_DEADLINE:?}"
            ));
        }
        let out = store
            .at_most(left)
            .not_running_wait(Duration::ZERO)
            .call(&argv)?
            .into_answer()?;
        let page: Page = serde_json::from_str(&out)
            .map_err(|e| format!("`spira-lc topics` answered {:?}: {e}", out.trim()))?;
        rows.extend(page.topics);
        let Some(next) = page.next else {
            return Ok(rows);
        };
        argv = vec!["topics".to_string(), "--after".to_string(), next];
    }
}

/// What carrying out a step left behind.
struct Applied {
    /// The last acknowledgement asked for.
    ticket: Option<(u64, u64)>,
    /// Why the set file does not hold the set as it now stands.
    unsaved: Option<String>,
}

fn unsaved(live: &str, why: &str) -> Reply {
    Reply::Failed(format!(
        "{live} but not saved, so a restart of `spira-sub run` undoes it: {why}"
    ))
}

impl State {
    fn new(core: Core) -> State {
        let entered = (ReadingState::Gone, core.now_ms());
        State {
            core,
            client: None,
            connection: 0,
            up: None,
            kept: false,
            asked: 0,
            acked: 0,
            readers: Vec::new(),
            next_reader: 0,
            record_failing: false,
            last_ack_ms: None,
            entered,
            told: None,
            owed: Owed::default(),
            gauged: None,
        }
    }

    fn acking_reader(&self) -> bool {
        self.readers.iter().any(Reader::receiving)
    }

    fn reader_gauges(&self) -> ReaderGauges {
        let acking = self.acking_reader();
        ReaderGauges {
            acking,
            oldest_unacked_sent_ms: self.core.oldest_unacked_ms().filter(|_| acking),
        }
    }

    /// When the reader gauges are due again though unchanged.
    fn heartbeat_due_ms(&self) -> Option<u64> {
        let (_, at) = self.gauged?;
        Some(at.saturating_add(HEARTBEAT.as_millis() as u64))
    }

    /// When a batch, a going or a reading judgement is next due.
    fn due_ms(&self) -> Option<u64> {
        let timers = self
            .core
            .next_due_ms()
            .filter(|_| self.mode() != Mode::Nobody);
        [timers, self.observers_due_ms(), self.reading_due_ms()]
            .into_iter()
            .flatten()
            .min()
    }

    /// When the timing thread must next wake by itself: for what is due, or the heartbeat.
    fn wake_ms(&self) -> Option<u64> {
        self.due_ms()
            .into_iter()
            .chain(self.heartbeat_due_ms())
            .min()
    }

    /// When the longest-waiting line makes an attached reader unconfirmed.
    fn unconfirmed_at(&self) -> Option<u64> {
        let oldest = self
            .core
            .oldest_unacked_ms()
            .filter(|_| self.acking_reader())?;
        Some(oldest.saturating_add(UNCONFIRMED_AFTER.as_millis() as u64))
    }

    /// Whether the session is reading, as of the clock.
    fn reading(&self) -> Reading {
        let now = self.core.now_ms();
        let (state, entered) = match self.unconfirmed_at() {
            _ if !self.acking_reader() => (ReadingState::Gone, now),
            Some(at) if at <= now => (ReadingState::Unconfirmed, at),
            _ => (ReadingState::Reading, now),
        };
        let since_ms = if state == self.entered.0 {
            self.entered.1
        } else {
            entered
        };
        Reading {
            state,
            since_ms,
            last_ack_ms: self.last_ack_ms,
            unacked: self.core.unacked(),
        }
    }

    /// When the timing thread must next judge the reading state; none once it is not `reading`.
    fn reading_due_ms(&self) -> Option<u64> {
        self.unconfirmed_at()
            .filter(|_| self.entered.0 == ReadingState::Reading)
    }

    /// Only an acking reader is anybody to the set: an observer spends nothing.
    fn mode(&self) -> Mode {
        if self.acking_reader() {
            Mode::Acking
        } else {
            Mode::Nobody
        }
    }

    /// Takes every observer's view through one step.
    fn observe(&mut self, mut step: impl FnMut(&mut Core) -> Out) {
        let heard = !self.acking_reader();
        let mut cut = Vec::new();
        for reader in &mut self.readers {
            let Some(view) = &mut reader.view else {
                continue;
            };
            let out = step(view);
            if heard
                && out
                    .lines
                    .into_iter()
                    .any(|line| reader.lines.try_send(line).is_err())
            {
                cut.push(reader.id);
            }
        }
        self.remove_readers(|r| cut.contains(&r.id));
    }

    /// When the earliest timer or batch of any observer's view is due.
    fn observers_due_ms(&self) -> Option<u64> {
        self.readers
            .iter()
            .filter_map(|r| r.view.as_ref()?.next_due_ms())
            .min()
    }

    /// Queues the greeting for the acking reader, and for it alone; false when none is attached
    /// or it takes no more.
    fn greet(&mut self, subscriber: &str) -> bool {
        let Some(at) = self.readers.iter().position(Reader::receiving) else {
            return false;
        };
        let (seq, text) = self.core.hello(subscriber);
        let greeting = Delivery {
            seq,
            subs: Vec::new(),
            text,
        };
        let wire = serde_json::to_string(&greeting).expect("strings and a number serialise");
        if self.readers[at].lines.try_send(wire).is_ok() {
            return true;
        }
        let cut = self.readers[at].id;
        self.remove_readers(|r| r.id == cut);
        false
    }

    /// Removes the readers `goes` picks. With a receiving one goes all it had not acked.
    fn remove_readers(&mut self, mut goes: impl FnMut(&Reader) -> bool) -> bool {
        let (mut removed, mut receiving) = (false, false);
        self.readers.retain(|r| {
            let gone = goes(r);
            removed |= gone;
            receiving |= gone && r.receiving();
            !gone
        });
        if receiving {
            self.core.released();
        }
        removed
    }

    /// Sends one SUBSCRIBE or UNSUBSCRIBE and returns the acknowledgement it waits for.
    fn ask(&mut self, filter: &str, subscribe: bool) -> Option<(u64, u64)> {
        let client = self.client.as_ref()?;
        let sent = match subscribe {
            true => {
                let mut wanted = Filter::new(filter, QoS::AtLeastOnce);
                // Without it a live publish arrives unretained, and state reads as chatter.
                wanted.preserve_retain = true;
                client.try_subscribe_many([wanted])
            }
            false => client.try_unsubscribe(filter),
        };
        sent.ok()?;
        self.asked += 1;
        Some((self.connection, self.asked))
    }
}

impl Server {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn sample(&self, state: &State, what: Happened) {
        if let Some(tx) = &self.telemetry {
            let _ = tx.try_send(Sample::Happened {
                what,
                subscriptions: state.core.len(),
                unacked: state.core.unacked(),
            });
        }
    }

    /// Hands the reader gauges to be pushed when they changed or the heartbeat is due.
    fn gauge_reader(&self, state: &mut State) {
        let Some(tx) = &self.telemetry else { return };
        let (gauges, now) = (state.reader_gauges(), state.core.now_ms());
        // A clock stepped back would otherwise hold the heartbeat for the size of the step.
        let fresh = state.gauged.is_some_and(|(told, at)| {
            told == gauges && at <= now && now - at < HEARTBEAT.as_millis() as u64
        });
        if !fresh {
            // One the full queue drops is made good by the next heartbeat.
            let _ = tx.try_send(Sample::Reader(gauges));
            state.gauged = Some((gauges, now));
        }
    }

    /// Carries out what one step of the core owes.
    fn apply(&self, state: &mut State, out: Out) -> Applied {
        let mut unsaved = None;
        if out.changed {
            if let Err(e) = store(&*self.write_set, &self.set, &state.core.saved()) {
                let why = format!("cannot write {}: {e}", self.set.display());
                say(&self.name, &why);
                unsaved = Some(why);
            }
        }
        // Queued only once saved: a `run` killed after a reader has a value must not resend it.
        if !out.lines.is_empty() {
            let mut cut = Vec::new();
            for (text, receipt) in out.lines.iter().zip(&out.receipts) {
                let numbered = Delivery {
                    seq: receipt.seq,
                    subs: receipt.subs.clone(),
                    text: text.clone(),
                };
                for reader in &state.readers {
                    if cut.contains(&reader.id) {
                        continue;
                    }
                    let wire = match reader.receiving() {
                        true => serde_json::to_string(&numbered)
                            .expect("strings and a number serialise"),
                        false => text.clone(),
                    };
                    if reader.lines.try_send(wire).is_err() {
                        cut.push(reader.id);
                    }
                }
            }
            // After the last line, so none is held for a reader that has just been released.
            state.remove_readers(|r| cut.contains(&r.id));
            // A line is counted as delivered by its ack.
            self.sample(state, Happened::Held);
        }
        let mut ticket = None;
        for filter in &out.unsubscribe {
            ticket = state.ask(filter, false).or(ticket);
        }
        self.tell_reading(state);
        self.changed.notify_all();
        Applied { ticket, unsaved }
    }

    /// Judges the reading state and publishes it, retained, when this connection lacks it.
    fn tell_reading(&self, state: &mut State) {
        self.gauge_reader(state);
        let reading = state.reading();
        state.entered = (reading.state, reading.since_ms);
        let Some(client) = &state.client else { return };
        let payload = serde_json::to_string(&reading).expect("strings and numbers serialise");
        if state.told.as_ref() == Some(&payload) {
            return;
        }
        match client.try_publish(
            self.reading_topic(),
            QoS::AtLeastOnce,
            true,
            payload.clone(),
        ) {
            Ok(()) => state.told = Some(payload),
            Err(e) => say(
                &self.name,
                &format!("cannot say whether the session is reading: {e}"),
            ),
        }
    }

    /// Waits for the broker's acknowledgement; false when it did not come.
    fn acknowledged(&self, state: MutexGuard<'_, State>, (connection, ticket): (u64, u64)) -> bool {
        let waiting =
            |s: &mut State| s.connection == connection && s.client.is_some() && s.acked < ticket;
        let (state, _) = self
            .changed
            .wait_timeout_while(state, ACK_DEADLINE, waiting)
            .unwrap_or_else(|e| e.into_inner());
        state.connection == connection && state.acked >= ticket
    }

    /// Reads the topic record, unlocked so no delivery waits on the store, and says whatever
    /// notices it now owes the readers. Returns the line it logged, one per failure streak.
    fn read_record(&self) -> Option<String> {
        let read = self
            .store
            .as_ref()
            .map_err(String::clone)
            .and_then(read_topics);
        let mut state = self.lock();
        match read {
            Ok(rows) => {
                state.record_failing = false;
                state.core.set_topics(rows.clone());
                let mode = state.mode();
                let out = state.core.gone_notices(mode);
                self.apply(&mut state, out);
                state.observe(|view| {
                    view.set_topics(rows.clone());
                    view.gone_notices(Mode::Spending)
                });
                None
            }
            Err(why) => {
                state.core.topics_unread();
                state.observe(|view| {
                    view.topics_unread();
                    Out::default()
                });
                let first = !std::mem::replace(&mut state.record_failing, true);
                first
                    .then(|| format!("spira-sub: cannot read the topic record: {why}"))
                    .inspect(|line| eprintln!("{line}"))
            }
        }
    }

    /// [`read_record`](Server::read_record) off this thread, so a slow store stalls no connection.
    fn read_record_aside(self: &Arc<Self>) {
        let server = self.clone();
        let reading = std::thread::Builder::new()
            .name("spira-sub-record".into())
            .spawn(move || drop(server.read_record()));
        if let Err(e) = reading {
            say(
                &self.name,
                &format!("cannot start a read of the topic record: {e}"),
            );
        }
    }

    fn adopt(&self, state: &mut State, session: &str) -> Reply {
        let record = self.run.join(transcript::RECORD);
        let named = transcript::read_record(&self.run).map(|r| r.id);
        if named.as_deref() != Some(session) {
            return Reply::Refused(format!(
                "{session} is not the session {} names ({}); the record must name {session} before it can be adopted",
                record.display(),
                named.as_deref().unwrap_or("none"),
            ));
        }
        let old = state.core.saved().session;
        if old.as_deref() == Some(session) {
            return Reply::Done {
                out: format!("the session already is {session}; nothing was written"),
                warning: None,
            };
        }
        let out = state.core.adopt_session(session);
        if let Some(why) = self.apply(state, out).unsaved {
            return unsaved(&format!("the session is {session}"), &why);
        }
        Reply::Done {
            out: format!("session {} -> {session}", old.as_deref().unwrap_or("none")),
            warning: None,
        }
    }

    fn command(&self, request: Request) -> Reply {
        if matches!(request, Request::Add { .. }) {
            self.read_record();
        }
        let mut unchecked = None;
        let mut state = self.lock();
        self.sample(&state, Happened::Command(request.name()));
        let (printed, ticket) = match request {
            Request::Add {
                filter,
                note,
                once,
                batch_s,
            } => {
                let mode = state.mode();
                match state.core.add_classed(&filter, &note, once, batch_s, mode) {
                    Ok((id, mut out)) => {
                        unchecked = out.warning.take();
                        // Asked even when the filter is already held: that is what resends the
                        // retained values, which the other holders recognise and skip.
                        let ticket = state.ask(&filter, true);
                        let failed = self.apply(&mut state, out).unsaved;
                        state.observe(|view| {
                            view.add_classed(&filter, &note, once, batch_s, Mode::Spending)
                                .map(|(_, out)| out)
                                .unwrap_or_default()
                        });
                        if let Some(why) = failed {
                            return unsaved(&format!("{id} is live"), &why);
                        }
                        (id, ticket)
                    }
                    Err(why) => return Reply::Refused(why),
                }
            }
            Request::Drop { id } => match state.core.remove(&id) {
                Ok(out) => {
                    let owes = !out.unsubscribe.is_empty();
                    let applied = self.apply(&mut state, out);
                    // A view that has spent it no longer holds it.
                    state.observe(|view| view.remove(&id).unwrap_or_default());
                    if let Some(why) = applied.unsaved {
                        return unsaved(&format!("{id} is dropped"), &why);
                    }
                    if !owes {
                        return Reply::Done {
                            out: String::new(),
                            warning: None,
                        };
                    }
                    (String::new(), applied.ticket)
                }
                Err(why) => return Reply::Refused(why),
            },
            Request::Set { id, batch_s } => {
                let mode = state.mode();
                return match state.core.set_class(&id, batch_s, mode) {
                    Ok(out) => {
                        let failed = self.apply(&mut state, out).unsaved;
                        state.observe(|view| {
                            view.set_class(&id, batch_s, Mode::Spending)
                                .unwrap_or_default()
                        });
                        match failed {
                            Some(why) => unsaved(&format!("{id} is changed"), &why),
                            None => Reply::Done {
                                out: String::new(),
                                warning: None,
                            },
                        }
                    }
                    Err(why) => Reply::Refused(why),
                };
            }
            Request::List => {
                let screen = state.core.list(
                    &self.name,
                    state.client.is_some(),
                    state.readers.len(),
                    state.reading().state,
                );
                return Reply::Done {
                    out: screen,
                    warning: None,
                };
            }
            Request::Reading => {
                let reading = state.reading();
                // The timing thread cannot see a stepped clock until something wakes it.
                self.changed.notify_all();
                return Reply::Done {
                    out: serde_json::to_string(&reading).expect("strings and numbers serialise"),
                    warning: None,
                };
            }
            Request::Adopt { session } => return self.adopt(&mut state, &session),
            Request::Hello => {
                let greeted = state.greet(&self.name);
                self.tell_reading(&mut state);
                // The greeting starts a deadline the timing thread must wake for.
                self.changed.notify_all();
                if !greeted {
                    return Reply::Failed(format!("no acking reader attached to {}", self.name));
                }
                self.sample(&state, Happened::Held);
                return Reply::Done {
                    out: String::new(),
                    warning: None,
                };
            }
            Request::Follow | Request::Receive { .. } | Request::Channel { .. } => {
                return Reply::Refused(format!("{} is not a one-reply command", request.name()))
            }
            Request::Ack { .. } => {
                return Reply::Refused(
                    "ack is sent on the receive stream that carried the delivery".to_string(),
                )
            }
        };
        let confirmed = match ticket {
            Some(ticket) => self.acknowledged(state, ticket),
            None => false,
        };
        let unconfirmed = (!confirmed).then(|| {
            "the broker has not confirmed this; it is applied on the next connect".to_string()
        });
        let warnings: Vec<String> = unchecked.into_iter().chain(unconfirmed).collect();
        let warning = (!warnings.is_empty()).then(|| warnings.join("; "));
        Reply::Done {
            out: printed,
            warning,
        }
    }

    /// Registers a `follow`, a `receive` or a `channel` with its replay already queued ahead of anything
    /// newer. There is one receiving reader at a time: a new one cuts off the one before it.
    fn attach(&self, request: Request, socket: Option<UnixStream>) -> (u64, Receiver<String>) {
        let (tx, rx) = sync_channel(BACKLOG);
        let mut state = self.lock();
        self.sample(&state, Happened::Command(request.name()));
        if request == Request::Follow {
            let id = self.attach_observer(&mut state, tx);
            return (id, rx);
        }
        // Dropping it ends its writer, which closes the socket once this line is out.
        for reader in state.readers.iter().filter(|r| r.receiving()) {
            let told = reader
                .socket
                .as_ref()
                .is_some_and(|s| s.set_write_timeout(Some(FAREWELL_DEADLINE)).is_ok())
                && reader.lines.try_send(SUPERSEDED.to_string()).is_ok();
            if let Some(socket) = reader.socket.as_ref().filter(|_| !told) {
                let _ = socket.shutdown(Shutdown::Both);
            }
        }
        state.remove_readers(Reader::receiving);
        state.next_reader += 1;
        let id = state.next_reader;
        state.readers.push(Reader {
            id,
            lines: tx,
            view: None,
            socket,
        });
        if matches!(request, Request::Channel { .. }) {
            state.greet(&self.name);
        }
        let changed_reader = match request {
            Request::Receive { session } | Request::Channel { session } => {
                state.core.reader_session(session).changed
            }
            _ => false,
        };
        let mode = state.mode();
        // Observers are sent copies, even one that had what a new session is owed.
        let mut replay = state.core.attach(mode);
        replay.changed |= changed_reader;
        state.owed.add(replay.owed);
        self.apply(&mut state, replay);
        // Mid-burst, the rest of the replay has yet to come from the broker.
        if state.up.is_none() {
            self.say_owed(&mut state);
        }
        (id, rx)
    }

    /// The new observer alone is replayed what no ack has said arrived; the set is untouched.
    fn attach_observer(&self, state: &mut State, lines: SyncSender<String>) -> u64 {
        let mut view = Box::new(state.core.observer());
        let _ = view
            .attach(Mode::Spending)
            .lines
            .into_iter()
            .try_for_each(|line| lines.try_send(line));
        state.next_reader += 1;
        let id = state.next_reader;
        state.readers.push(Reader {
            id,
            lines,
            view: Some(view),
            socket: None,
        });
        self.sample(state, Happened::Held);
        // Its view may hold the earliest timer.
        self.changed.notify_all();
        id
    }

    /// Logs, and returns, why the state values replayed since the last such line were owed.
    fn say_owed(&self, state: &mut State) -> Option<String> {
        let owed = std::mem::take(&mut state.owed);
        (owed.total() > 0)
            .then(|| owed.to_string())
            .inspect(|line| say(&self.name, line))
    }

    fn detach(&self, id: u64) {
        let mut state = self.lock();
        let receiving = state.readers.iter().any(|r| r.id == id && r.receiving());
        if state.remove_readers(|r| r.id == id) {
            if receiving {
                say(
                    &self.name,
                    "the receiving reader went; what it had not acked waits again",
                );
            }
            self.sample(&state, Happened::Held);
            self.tell_reading(&mut state);
            // A timer it had not acked is due again.
            self.changed.notify_all();
        }
    }

    fn ack(&self, seq: u64) {
        let mut state = self.lock();
        if !state.core.awaits(seq) {
            say(
                &self.name,
                &format!("ignored an ack of {seq}, which is not waiting for one"),
            );
            return;
        }
        let mut out = state.core.ack(seq);
        let given = std::mem::take(&mut out.given);
        state.last_ack_ms = Some(state.core.now_ms());
        self.apply(&mut state, out);
        self.sample(&state, Happened::Delivered(1));
        // Unlocked, so no delivery waits on the maildir.
        drop(state);
        for topic in given {
            self.seen.file(&self.name, &topic);
        }
    }

    /// Takes a receiving reader's acks until it goes or says anything else.
    fn take_acks(&self, from: &mut impl BufRead) {
        let mut line = String::new();
        while matches!(from.read_line(&mut line), Ok(n) if n > 0) {
            match serde_json::from_str(&line) {
                Ok(Request::Ack { seq }) => self.ack(seq),
                _ => {
                    return say(
                        &self.name,
                        &format!(
                            "dropping the receiving reader, which sent {:?}, not an ack",
                            line.trim_end()
                        ),
                    )
                }
            }
            line.clear();
        }
    }

    fn serve(self: &Arc<Self>, mut stream: UnixStream) -> std::io::Result<()> {
        let mut line = String::new();
        let mut incoming = BufReader::new(stream.try_clone()?);
        incoming.read_line(&mut line)?;
        let reply = |stream: &mut UnixStream, reply: &Reply| {
            writeln!(stream, "{}", serde_json::to_string(reply)?)
        };
        let request: Request = match serde_json::from_str(&line) {
            Ok(r) => r,
            Err(e) => {
                return reply(
                    &mut stream,
                    &Reply::Refused(format!("unreadable request: {e}")),
                )
            }
        };
        let receiving = match request {
            Request::Follow => false,
            Request::Receive { .. } | Request::Channel { .. } => true,
            other => {
                let answer = self.command(other);
                return reply(&mut stream, &answer);
            }
        };
        let socket = if receiving {
            Some(stream.try_clone()?)
        } else {
            None
        };
        let (id, lines) = self.attach(request, socket);
        // A reader that never hears this must not keep holding what it was to ack.
        reply(
            &mut stream,
            &Reply::Done {
                out: String::new(),
                warning: None,
            },
        )
        .inspect_err(|_| self.detach(id))?;
        let mut writing = stream.try_clone()?;
        let server = self.clone();
        std::thread::Builder::new()
            .name("spira-sub-reader".into())
            .spawn(move || {
                for line in lines {
                    if writeln!(writing, "{line}").is_err() {
                        break;
                    }
                }
                // Cut off or gone: the closed socket ends the read below.
                let _ = writing.shutdown(Shutdown::Both);
                server.detach(id);
            })?;
        if receiving {
            self.take_acks(&mut incoming);
            let _ = stream.shutdown(Shutdown::Both);
        } else {
            // A follow says nothing more, so the end of this read is its going.
            let mut sink = [0u8; 64];
            while matches!(incoming.read(&mut sink), Ok(n) if n > 0) {}
        }
        self.detach(id);
        Ok(())
    }

    /// Fires due goings and due batches, judges a reading deadline and keeps the reader gauges
    /// fresh: with nowhere to push them, asleep for good while nothing is pending.
    fn timers(&self) {
        let mut state = self.lock();
        loop {
            self.gauge_reader(&mut state);
            let due = state.due_ms();
            let now = state.core.now_ms();
            state = match state.wake_ms() {
                Some(_) if due.is_some_and(|due| due <= now) => {
                    let mode = state.mode();
                    let out = state.core.flush_due(mode);
                    self.apply(&mut state, out);
                    state.observe(|view| Core::flush_due(view, Mode::Spending));
                    state
                }
                Some(at) => {
                    let sleep = Duration::from_millis(at.saturating_sub(now)).min(TIMER_SLICE);
                    self.changed
                        .wait_timeout(state, sleep)
                        .unwrap_or_else(|e| e.into_inner())
                        .0
                }
                None => self.changed.wait(state).unwrap_or_else(|e| e.into_inner()),
            };
        }
    }

    fn client_id(&self) -> String {
        format!("spira-sub-{}", self.name)
    }

    fn own_topic(&self) -> String {
        format!("subscriber/{}", self.name)
    }

    fn reading_topic(&self) -> String {
        format!("{}/reading", self.own_topic())
    }

    /// Takes the whole set to the new connection and then says it is up. The broker works
    /// through these in order, so `up` coming back ends the retained values they bring.
    fn connected(&self, client: Client, now_ms: u64) {
        let mut state = self.lock();
        state.client = Some(client.clone());
        state.connection += 1;
        state.core.reconnected();
        state.observe(|view| {
            view.reconnected();
            Out::default()
        });
        (state.asked, state.acked) = (0, 0);
        for filter in [self.own_topic(), LIVENESS.to_string()]
            .into_iter()
            .chain(state.core.filters())
        {
            if state.ask(&filter, true).is_none() {
                say(&self.name, &format!("cannot subscribe {filter}"));
            }
        }
        let up = json!({"state": "up", "since_ms": now_ms}).to_string();
        state.up = Some(up.clone());
        state.kept = false;
        if let Err(e) = client.try_publish(self.own_topic(), QoS::AtLeastOnce, true, up) {
            say(&self.name, &format!("cannot say it is up: {e}"));
        }
        state.told = None;
        self.tell_reading(&mut state);
        self.changed.notify_all();
    }

    /// Watches this subscriber's own topic for the end of the retained values. Only a broker
    /// that held a copy before `up` came back is taken to have kept its state: a restarted one
    /// whose publishers have not republished must prune nothing. `up` itself comes back
    /// flagged retained, so only its payload tells it from the copy held before.
    fn end_of_retained(&self, state: &mut State, payload: &[u8], retain: bool) -> Option<String> {
        if state.up.as_ref().is_some_and(|up| up.as_bytes() == payload) {
            state.up = None;
            let kept = state.kept;
            let end = |core: &mut Core| {
                if kept {
                    core.synced()
                } else {
                    core.broker_is_new()
                }
            };
            let out = end(&mut state.core);
            self.apply(state, out);
            state.observe(end);
            // A reader that attached before the burst was replayed by it.
            return self.say_owed(state);
        }
        state.kept |= retain;
        None
    }

    /// One publish from the broker; returns the replay line when it ended a burst that had one.
    fn received(&self, topic: &str, payload: &[u8], retain: bool) -> Option<String> {
        let mut state = self.lock();
        let line = if topic == self.own_topic() {
            self.end_of_retained(&mut state, payload, retain)
        } else {
            None
        };
        let mode = state.mode();
        let out = state.core.message(topic, payload, retain, mode);
        // Only what the connection's retained burst sends is a replay.
        if state.up.is_some() {
            state.owed.add(out.owed);
        }
        self.apply(&mut state, out);
        state.observe(|view| view.message(topic, payload, retain, Mode::Spending));
        line
    }

    /// Drives one connection until it ends, and says why.
    fn drive(&self, connection: &mut Connection) -> String {
        loop {
            match connection.recv() {
                Ok(Ok(Event::Incoming(Packet::Publish(p)))) => {
                    let topic = String::from_utf8_lossy(&p.topic);
                    // Delivered, it would count as pending, change, and be delivered again for ever.
                    if topic == self.reading_topic() {
                        continue;
                    }
                    self.received(&topic, &p.payload, p.retain);
                }
                Ok(Ok(Event::Incoming(Packet::SubAck(_) | Packet::UnsubAck(_)))) => {
                    self.lock().acked += 1;
                    self.changed.notify_all();
                }
                Ok(Ok(_)) => {}
                Ok(Err(e)) => return e.to_string(),
                Err(_) => return "the client closed".to_string(),
            }
        }
    }

    /// Holds a connection for as long as there is a broker. Between brokers it sleeps until the
    /// next one makes its socket.
    fn connection(self: &Arc<Self>, broker: &Path, clock: &dyn Clock) -> String {
        let client_id = self.client_id();
        let dial = Dial {
            client_id: &client_id,
            socket: broker,
            will_topic: self.own_topic(),
            capacity: CHANNEL,
            deadline: CONNECT_DEADLINE,
        };
        let mut watch = SocketWatch::new(broker);
        // Whether the broker's socket has just appeared, so a refusal is a not-yet.
        let mut announced = false;
        loop {
            if let Err(why) = watch.arm() {
                return why;
            }
            watch.drain();
            match dial.connect_v5(announced, &[]) {
                Ok((client, mut connection)) => {
                    self.connected(client, clock.now_ms());
                    self.read_record_aside();
                    let why = self.drive(&mut connection);
                    self.lock().client = None;
                    self.changed.notify_all();
                    say(&self.name, &format!("lost the broker: {why}"));
                    // Once at once, in case only this connection went.
                    announced = false;
                }
                Err(lost) => {
                    if announced || !lost.refused {
                        say(&self.name, &format!("cannot connect: {}", lost.why));
                    }
                    // A broker that is not there announces itself; one that is there may not.
                    let retry = (!lost.refused).then_some(RETRY);
                    loop {
                        sleep_until_readable([watch.fd(), None], retry);
                        announced = watch.drain();
                        if announced || retry.is_some() {
                            break;
                        }
                    }
                }
            }
        }
    }
}

/// One `run` per name: two would share a client id and take the broker connection from each
/// other for ever. The lock lives as long as the returned file.
fn only_instance(options: &Options) -> Result<std::fs::File, String> {
    let path = options.control_dir.join(format!("{}.lock", options.name));
    match strand::state::try_lock(&path) {
        Ok(Some(file)) => Ok(file),
        Ok(None) => Err(format!(
            "another `spira-sub run --as {}` holds {}",
            options.name,
            path.display()
        )),
        Err(e) => Err(format!("cannot lock {}: {e}", path.display())),
    }
}

/// Runs until killed; returns only a failure to do so.
pub fn run(options: Options) -> Result<(), String> {
    let dir = &options.control_dir;
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let _only = only_instance(&options)?;
    let set = set_path(dir, &options.name);
    let core = Core::new(options.clock.clone(), load(&set)?, options.gone_grace);
    let socket = socket_path(dir, &options.name);
    let _ = std::fs::remove_file(&socket);
    let listener = UnixListener::bind(&socket)
        .map_err(|e| format!("cannot listen on {}: {e}", socket.display()))?;
    let store = LcClient::configured();
    let server = Arc::new(Server {
        telemetry: options.metrics.and_then(|sink| {
            telemetry(
                move |points, labels| sink.push(points, labels),
                options.name.clone(),
            )
        }),
        name: options.name,
        set,
        run: options.run,
        write_set: Box::new(spira_config::write_atomic),
        state: Mutex::new(State::new(core)),
        changed: Condvar::new(),
        store,
        seen: options.seen,
    });
    server.read_record_aside();
    let spawn = |name: &str, body: Box<dyn FnOnce() + Send>| {
        std::thread::Builder::new()
            .name(name.into())
            .spawn(body)
            .map(drop)
            .map_err(|e| format!("cannot start {name}: {e}"))
    };
    let timing = server.clone();
    spawn("spira-sub-timers", Box::new(move || timing.timers()))?;
    let accepting = server.clone();
    spawn(
        "spira-sub-control",
        Box::new(move || {
            for stream in listener.incoming().flatten() {
                let server = accepting.clone();
                let serving = std::thread::Builder::new()
                    .name("spira-sub-request".into())
                    .spawn(move || {
                        if let Err(e) = server.serve(stream) {
                            say(&server.name, &format!("control request failed: {e}"));
                        }
                    });
                if let Err(e) = serving {
                    eprintln!("spira-sub: cannot serve a control request: {e}");
                }
            }
        }),
    )?;
    Err(server.connection(&options.broker, &*options.clock))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ports::VirtualClock;
    use spira_store::lc_call::{Reply as Answer, Transport};
    use testkit::TempDir;

    fn server(dir: &Path, core: Core) -> Server {
        Server {
            name: "t".into(),
            set: dir.join("t.subs"),
            run: dir.join("run"),
            write_set: Box::new(spira_config::write_atomic),
            state: Mutex::new(State::new(core)),
            changed: Condvar::new(),
            telemetry: None,
            store: Err("this test has no store".to_string()),
            seen: Seen {
                mail_root: dir.join("mail"),
                mailboxes: vec!["concierge".to_string()],
            },
        }
    }

    fn record(server: &Server, id: &str) {
        std::fs::create_dir_all(&server.run).unwrap();
        std::fs::write(server.run.join(transcript::RECORD), format!("{id}\n/cwd\n")).unwrap();
    }

    fn core_given_to(session: &str) -> Core {
        let mut core = Core::new(
            Arc::new(VirtualClock::new(1_000_000)),
            Saved::default(),
            Duration::ZERO,
        );
        core.reader_session(Some(session.to_string()));
        core.add("bead/+/state", "", false, Mode::Acking).unwrap();
        let sent = core.message("bead/sp-a/state", br#"{"state":"A"}"#, true, Mode::Acking);
        core.ack(sent.receipts[0].seq);
        core.released();
        core
    }

    fn saved_session(server: &Server) -> Option<String> {
        load(&server.set).unwrap().session
    }

    #[test_id(trot6xm)]
    #[test]
    fn adopt_of_the_recorded_session_says_old_and_new_and_replays_nothing() {
        let dir = TempDir::new("sub-adopt");
        let core = core_given_to("old");
        let server = server(dir.path(), core);
        record(&server, "new");

        let reply = server.command(Request::Adopt {
            session: "new".into(),
        });

        let Reply::Done { out, .. } = reply else {
            panic!("{reply:?}")
        };
        assert!(out.contains("old") && out.contains("new"), "{out}");
        assert_eq!(saved_session(&server).as_deref(), Some("new"));
        let (_, lines) = server.attach(
            Request::Channel {
                session: Some("new".into()),
            },
            None,
        );
        assert!(lines.try_iter().all(|l| !l.contains("bead/sp-a/state")));
        assert_eq!(server.lock().owed.total(), 0);
        assert_eq!(server.lock().core.saved().subs[0].delivered.len(), 1);
    }

    #[test_id(tgzxyk1)]
    #[test]
    fn adopt_of_another_session_is_refused_naming_both_ids_and_the_record() {
        let dir = TempDir::new("sub-adopt");
        let core = core_given_to("old");
        let server = server(dir.path(), core);
        record(&server, "recorded");
        std::fs::write(&server.set, "").unwrap();

        let reply = server.command(Request::Adopt {
            session: "other".into(),
        });

        let Reply::Refused(why) = reply else {
            panic!("{reply:?}")
        };
        let path = server.run.join(transcript::RECORD);
        for want in ["other", "recorded", &path.display().to_string()] {
            assert!(why.contains(want), "{want}: {why}");
        }
        assert_eq!(std::fs::read_to_string(&server.set).unwrap(), "");
        assert_eq!(server.lock().core.saved().session.as_deref(), Some("old"));
        assert_eq!(server.lock().core.saved().subs[0].delivered.len(), 1);

        std::fs::remove_file(&path).unwrap();
        let Reply::Refused(why) = server.command(Request::Adopt {
            session: "other".into(),
        }) else {
            panic!("a missing record is refused")
        };
        assert!(why.contains(&path.display().to_string()), "{why}");
    }

    #[test_id(to9x1vv)]
    #[test]
    fn adopt_of_the_session_already_saved_writes_nothing_and_says_so() {
        let dir = TempDir::new("sub-adopt");
        let core = core_given_to("same");
        let server = server(dir.path(), core);
        record(&server, "same");

        let reply = server.command(Request::Adopt {
            session: "same".into(),
        });

        let Reply::Done { out, .. } = reply else {
            panic!("{reply:?}")
        };
        assert!(out.contains("already"), "{out}");
        assert!(!server.set.exists());
    }

    /// A server whose acking reader is sent `topics`, over a mail root holding `files`.
    struct Mailed {
        dir: TempDir,
        server: Server,
        lines: Receiver<String>,
    }

    impl Mailed {
        fn new(files: &[&str]) -> Mailed {
            let dir = TempDir::new("sub-seen");
            for file in files {
                let path = dir.join("mail").join(file);
                let mailbox = path.parent().unwrap().parent().unwrap().to_path_buf();
                mail::maildir::mail_ensure(&mailbox).unwrap();
                std::fs::write(path, "msg").unwrap();
            }
            let mut core = Core::new(
                Arc::new(VirtualClock::new(1_000_000)),
                Saved::default(),
                Duration::ZERO,
            );
            for filter in ["mail/+/+", "ask/+"] {
                core.add(filter, "", false, Mode::Nobody).unwrap();
            }
            let server = server(&dir, core);
            let (_, lines) = server.attach(Request::Receive { session: None }, None);
            Mailed { dir, server, lines }
        }

        /// Publishes `topic` and returns the seq of the line the reader was sent for it.
        fn delivered(&self, topic: &str) -> u64 {
            self.server.received(topic, br#"{"subject":"hi"}"#, true);
            serde_json::from_str::<Delivery>(&self.lines.try_recv().expect("the reader is sent it"))
                .unwrap()
                .seq
        }

        /// Every file under the mail root, relative to it.
        fn files(&self) -> Vec<String> {
            let root = self.dir.join("mail");
            let mut found = Vec::new();
            let mut left = vec![root.clone()];
            while let Some(at) = left.pop() {
                for entry in std::fs::read_dir(at).into_iter().flatten().flatten() {
                    match entry.path() {
                        path if path.is_dir() => left.push(path),
                        path => found.push(path.strip_prefix(&root).unwrap().display().to_string()),
                    }
                }
            }
            found.sort();
            found
        }
    }

    #[test_id(ti09300)]
    #[test]
    fn an_acked_mail_delivery_files_the_message_as_seen() {
        for (held, filed) in [
            ("concierge/new/m1", "concierge/cur/m1:2,S"),
            ("concierge/cur/m1:2,R", "concierge/cur/m1:2,RS"),
        ] {
            let mailed = Mailed::new(&[held]);
            let seq = mailed.delivered("mail/concierge/m1");

            mailed.server.ack(seq);

            assert_eq!(mailed.files(), [filed], "{held}");
        }
    }

    #[test_id(tzym4do)]
    #[test]
    fn a_mail_delivery_is_filed_by_its_ack_and_not_before() {
        let mailed = Mailed::new(&["concierge/new/m1"]);
        let seq = mailed.delivered("mail/concierge/m1");
        assert_eq!(mailed.files(), ["concierge/new/m1"]);

        mailed.server.ack(seq);

        assert_eq!(mailed.files(), ["concierge/cur/m1:2,S"], "positive control");
    }

    #[test_id(txpoyrc)]
    #[test]
    fn an_ack_of_a_message_gone_from_the_maildir_changes_nothing_and_still_counts() {
        let mailed = Mailed::new(&["concierge/new/other"]);
        let seq = mailed.delivered("mail/concierge/m1");
        assert_eq!(mailed.server.lock().core.unacked(), 1);

        mailed.server.ack(seq);

        assert_eq!(mailed.server.lock().core.unacked(), 0);
        assert_eq!(mailed.files(), ["concierge/new/other"]);
    }

    #[test_id(t5jqn04)]
    #[test]
    fn a_mailbox_that_is_no_registered_reader_is_never_filed() {
        let mailed = Mailed::new(&["operator/new/m1", "concierge/new/m2"]);
        for topic in ["mail/operator/m1", "mail/concierge/m2"] {
            let seq = mailed.delivered(topic);
            mailed.server.ack(seq);
        }

        assert_eq!(mailed.files(), ["concierge/cur/m2:2,S", "operator/new/m1"]);
    }

    #[test_id(tt9v4mv)]
    #[test]
    fn a_topic_whose_id_is_more_than_one_level_cannot_reach_another_mailbox() {
        let mailed = Mailed::new(&["operator/new/m1", "concierge/new/m2"]);
        mailed
            .server
            .lock()
            .core
            .add("mail/concierge/+/+/+/+/+", "", false, Mode::Nobody)
            .unwrap();
        let seq = mailed.delivered("mail/concierge/../../operator/new/m1");

        mailed.server.ack(seq);

        assert_eq!(mailed.files(), ["concierge/new/m2", "operator/new/m1"]);
    }

    #[test_id(ttjvu2v)]
    #[test]
    fn a_message_that_cannot_be_filed_fails_neither_its_ack_nor_the_next_filing() {
        let mailed = Mailed::new(&["concierge/new/m1", "concierge/new/m2"]);
        // A directory where the seen name goes, so the rename fails.
        std::fs::create_dir(mailed.dir.join("mail/concierge/cur/m1:2,S")).unwrap();
        for topic in ["mail/concierge/m1", "mail/concierge/m2"] {
            let seq = mailed.delivered(topic);
            mailed.server.ack(seq);
        }

        assert_eq!(mailed.server.lock().core.unacked(), 0);
        assert_eq!(mailed.files(), ["concierge/cur/m2:2,S", "concierge/new/m1"]);
    }

    #[test_id(tcdkdsv)]
    #[test]
    fn an_acked_delivery_that_is_not_mail_touches_no_mail() {
        let mailed = Mailed::new(&["concierge/new/sp-a", "concierge/new/m1"]);
        let seq = mailed.delivered("ask/sp-a");
        mailed.server.ack(seq);
        assert_eq!(mailed.files(), ["concierge/new/m1", "concierge/new/sp-a"]);

        let seq = mailed.delivered("mail/concierge/m1");
        mailed.server.ack(seq);

        assert_eq!(
            mailed.files(),
            ["concierge/cur/m1:2,S", "concierge/new/sp-a"],
            "positive control"
        );
    }

    fn follow(server: &Server) -> (u64, Receiver<String>) {
        server.attach(Request::Follow, None)
    }

    // Only an attach that beats the timer thread to a due batch replays to a standing reader,
    // so no timer thread runs here.
    #[test_id(tzdad0i)]
    #[test]
    fn what_an_acking_attach_replays_reaches_the_observers_already_attached() {
        let dir = TempDir::new("sub-attach");
        let clock = VirtualClock::new(1_000_000);
        let mut core = Core::new(Arc::new(clock.clone()), Saved::default(), Duration::ZERO);
        core.add_classed("release/active", "", false, Some(60), Mode::Nobody)
            .unwrap();
        let server = server(&dir, core);
        let (_, standing) = follow(&server);
        server
            .lock()
            .core
            .message("release/active", br#"{"release":"r1"}"#, true, Mode::Nobody);
        clock.advance(60_000);

        let (_, newcomer) = server.attach(Request::Receive { session: None }, None);

        let sent: Delivery = serde_json::from_str(&newcomer.try_recv().unwrap()).unwrap();
        for delivery in [standing.try_recv().unwrap(), sent.text] {
            assert!(
                delivery.ends_with("[sub:s1] release/active release=r1"),
                "{delivery}"
            );
        }
    }

    #[test_id(traucfi)]
    #[test]
    fn only_a_broker_that_held_this_subscriber_before_up_came_back_prunes() {
        let digests = |state: &State| state.core.saved().subs[0].delivered.len();
        for (held_before, left) in [(false, 1), (true, 0)] {
            let dir = TempDir::new("sub-kept");
            let mut core = Core::new(
                Arc::new(VirtualClock::new(1_000_000)),
                Saved::default(),
                Duration::ZERO,
            );
            core.add_classed("release/active", "", false, None, Mode::Spending)
                .unwrap();
            core.message(
                "release/active",
                br#"{"release":"r1"}"#,
                true,
                Mode::Spending,
            );
            let server = server(&dir, core);
            let mut state = server.lock();
            state.core.reconnected();
            (state.up, state.kept) = (Some("up".to_string()), false);
            if held_before {
                server.end_of_retained(&mut state, b"gone", true);
            }
            server.end_of_retained(&mut state, b"another up", false);
            assert_eq!(
                digests(&state),
                1,
                "only this connection's up ends the burst"
            );
            server.end_of_retained(&mut state, b"up", true);
            assert_eq!(digests(&state), left, "held before: {held_before}");
        }
    }

    #[test_id(tfrp4io)]
    #[test]
    fn a_follow_is_told_again_of_a_topic_cleared_while_the_connection_was_away() {
        let dir = TempDir::new("sub-follow-cleared");
        let mut core = Core::new(
            Arc::new(VirtualClock::new(1_000_000)),
            Saved::default(),
            Duration::ZERO,
        );
        core.add("release/active", "", false, Mode::Nobody).unwrap();
        let server = server(&dir, core);
        let (_, watching) = follow(&server);
        let said = || server.received("release/active", br#"{"release":"r1"}"#, true);
        said();
        assert!(watching.try_recv().is_ok(), "positive control");

        let mut state = server.lock();
        state.observe(|view| {
            view.reconnected();
            Out::default()
        });
        (state.up, state.kept) = (Some("up".to_string()), false);
        server.end_of_retained(&mut state, b"gone", true);
        server.end_of_retained(&mut state, b"up", true);
        drop(state);
        said();

        assert!(watching
            .try_recv()
            .is_ok_and(|line| line.contains("release=r1")));
    }

    #[test_id(ty9wmim)]
    #[test]
    fn a_reader_attached_before_the_retained_burst_has_its_replay_counted_in_one_line_when_the_burst_ends(
    ) {
        let dir = TempDir::new("sub-burst");
        let mut core = Core::new(
            Arc::new(VirtualClock::new(1_000_000)),
            Saved::default(),
            Duration::ZERO,
        );
        core.add("bead/+/state", "", false, Mode::Nobody).unwrap();
        let server = server(&dir, core);
        server.lock().up = Some("up".to_string());
        let (_, _reader) = server.attach(Request::Receive { session: None }, None);

        assert_eq!(
            server.received("bead/sp-a/state", br#"{"state":"A"}"#, true),
            None
        );
        assert_eq!(
            server.received("bead/sp-b/state", br#"{"state":"B"}"#, true),
            None
        );
        let line = server
            .received("subscriber/t", b"up", true)
            .expect("the burst's end says what it replayed");

        assert_eq!(line, "replayed 2 state value(s): 2 never acked, 0 changed, 0 reader's session changed, 0 cleared");
        server.received("bead/sp-c/state", br#"{"state":"C"}"#, true);
        assert_eq!(server.lock().owed.total(), 0, "a live publish is no replay");
    }

    /// A store answering each `topics` call with the next of `pages`, keeping what it was asked.
    #[derive(Default)]
    struct Pages {
        pages: Mutex<std::collections::VecDeque<Result<String, String>>>,
        asked: Mutex<Vec<String>>,
    }

    impl Transport for Pages {
        fn exchange(
            &self,
            argv: &[String],
            _: Option<&str>,
            _: Duration,
        ) -> Result<Answer, String> {
            self.asked.lock().unwrap().push(argv.join(" "));
            let page = self
                .pages
                .lock()
                .unwrap()
                .pop_front()
                .expect("a page for every call");
            page.map(|out| Answer {
                out,
                ..Answer::default()
            })
        }
    }

    #[test_id(txdty3d)]
    #[test]
    fn the_timing_thread_has_a_reading_deadline_only_while_a_reading_session_owes_an_ack() {
        let dir = TempDir::new("sub-reading-due");
        let clock = VirtualClock::new(1_000_000);
        let server = server(
            &dir,
            Core::new(Arc::new(clock.clone()), Saved::default(), Duration::ZERO),
        );
        let due = || server.lock().reading_due_ms();
        assert_eq!(due(), None, "nobody attached");

        let (_, lines) = server.attach(Request::Channel { session: None }, None);
        assert_eq!(due(), Some(1_900_000), "the greeting is owed");
        let greeting: Delivery = serde_json::from_str(&lines.try_recv().unwrap()).unwrap();
        server.ack(greeting.seq);
        assert_eq!(due(), None, "nothing is owed");

        server.command(Request::Hello);
        clock.advance(900_000);
        let mut state = server.lock();
        server.tell_reading(&mut state);
        assert_eq!(
            (state.reading().state, state.reading_due_ms()),
            (ReadingState::Unconfirmed, None),
            "once judged unconfirmed it is not woken for again"
        );
    }

    /// A server pushing to `pushed`, one `(name, value, subscriber)` per point, with its
    /// timing thread running.
    fn gauged(dir: &Path, clock: &VirtualClock) -> (Arc<Server>, Receiver<Pushed>) {
        let core = Core::new(Arc::new(clock.clone()), Saved::default(), Duration::ZERO);
        let mut server = server(dir, core);
        let (tx, pushed) = sync_channel(64);
        server.telemetry = telemetry(
            move |points, labels| {
                for point in points {
                    let Point::Gauge { name, value } = *point else {
                        continue;
                    };
                    if name == ACKING_READER || name == OLDEST_UNACKED_SENT {
                        tx.send((name.to_string(), value, labels[0].1.to_string()))
                            .unwrap();
                    }
                }
            },
            "t".to_string(),
        );
        let server = Arc::new(server);
        let timing = server.clone();
        std::thread::spawn(move || timing.timers());
        (server, pushed)
    }

    type Pushed = (String, f64, String);

    /// The next push of the two reader gauges, as `(acking, oldest)`.
    fn next_push(pushed: &Receiver<Pushed>) -> (f64, f64) {
        // A hang guard only: the push is the signal.
        let next = || pushed.recv_timeout(Duration::from_secs(5)).expect("a push");
        let (acking, oldest) = (next(), next());
        assert_eq!(
            (acking.0.as_str(), oldest.0.as_str()),
            (ACKING_READER, OLDEST_UNACKED_SENT)
        );
        assert_eq!((acking.2.as_str(), oldest.2.as_str()), ("t", "t"));
        (acking.1, oldest.1)
    }

    #[test_id(t5tjeoj)]
    #[test]
    fn the_reader_gauges_follow_an_attach_a_delivery_and_its_ack() {
        let dir = TempDir::new("sub-gauges");
        let clock = VirtualClock::new(1_000_000);
        let (server, pushed) = gauged(&dir, &clock);
        assert_eq!(next_push(&pushed), (0.0, 0.0), "nobody attached");
        server
            .lock()
            .core
            .add("release/active", "", false, Mode::Nobody)
            .unwrap();

        let (reader, lines) = server.attach(Request::Receive { session: None }, None);
        assert_eq!(next_push(&pushed), (1.0, 0.0), "attached, nothing owed");

        clock.advance(5_000);
        server.received("release/active", br#"{"release":"r1"}"#, true);
        assert_eq!(next_push(&pushed), (1.0, 1005.0), "sent and unacked");

        clock.advance(5_000);
        let sent: Delivery = serde_json::from_str(&lines.try_recv().unwrap()).unwrap();
        let ack = serde_json::to_string(&Request::Ack { seq: sent.seq }).unwrap() + "\n";
        server.take_acks(&mut ack.as_bytes());
        assert_eq!(next_push(&pushed), (1.0, 0.0), "acked");

        server.detach(reader);
        assert_eq!(next_push(&pushed), (0.0, 0.0), "gone");
    }

    #[test_id(tpbpq2n)]
    #[test]
    fn the_reader_gauges_are_pushed_again_each_minute_that_nothing_happens() {
        let dir = TempDir::new("sub-heartbeat");
        let clock = VirtualClock::new(1_000_000);
        let (server, pushed) = gauged(&dir, &clock);
        assert_eq!(next_push(&pushed), (0.0, 0.0));
        let (_, _lines) = server.attach(Request::Receive { session: None }, None);
        assert_eq!(next_push(&pushed), (1.0, 0.0));

        for pushed_at in [1_000_000, 1_061_000] {
            let state = server.lock();
            assert_eq!(
                state.wake_ms(),
                Some(pushed_at + 60_000),
                "nothing pending, and the timing thread wakes by itself"
            );
            clock.advance(61_000);
            server.changed.notify_all();
            drop(state);
            assert_eq!(next_push(&pushed), (1.0, 0.0), "unchanged, pushed again");
        }
    }

    #[test_id(t7ec4a4)]
    #[test]
    fn a_delivery_is_counted_by_its_ack_and_a_line_only_a_follow_got_is_never_counted() {
        let dir = TempDir::new("sub-counted");
        let mut core = Core::new(
            Arc::new(VirtualClock::new(1_000_000)),
            Saved::default(),
            Duration::ZERO,
        );
        core.add("release/active", "", false, Mode::Nobody).unwrap();
        let mut server = server(&dir, core);
        let (tx, samples) = sync_channel(16);
        server.telemetry = Some(tx);
        let counted = || {
            samples
                .try_iter()
                .filter_map(|s| match s {
                    Sample::Happened { what, unacked, .. } => Some((what, unacked)),
                    Sample::Reader(_) => None,
                })
                .filter(|(what, _)| !matches!(what, Happened::Command(_)))
                .collect::<Vec<_>>()
        };
        let say = |release: &str| {
            let mut state = server.lock();
            let mode = state.mode();
            let out = state.core.message(
                "release/active",
                format!(r#"{{"release":"{release}"}}"#).as_bytes(),
                true,
                mode,
            );
            server.apply(&mut state, out);
        };
        let (receiving, receiver) = server.attach(Request::Receive { session: None }, None);
        counted();

        say("r1");
        assert_eq!(counted(), [(Happened::Held, 1)]);
        let delivery: Delivery = serde_json::from_str(&receiver.try_recv().unwrap()).unwrap();
        server.ack(delivery.seq);
        assert_eq!(counted(), [(Happened::Delivered(1), 0)]);
        server.ack(delivery.seq);
        assert_eq!(counted(), [], "an ack counts once");

        server.detach(receiving);
        let (_, watching) = follow(&server);
        counted();
        server.received("release/active", br#"{"release":"r2"}"#, true);
        assert!(
            watching.try_iter().any(|line| line.contains("release=r2")),
            "positive control: the follow was sent it"
        );
        assert!(counted()
            .iter()
            .all(|(what, unacked)| (what, unacked) == (&Happened::Held, &0)));
    }

    #[test_id(teis9zo)]
    #[test]
    fn every_page_of_the_record_is_read_and_a_resident_on_the_last_is_announced_once_it_reads() {
        let dir = TempDir::new("sub-record");
        let mut core = Core::new(
            Arc::new(VirtualClock::new(1_000_000)),
            Saved::default(),
            Duration::ZERO,
        );
        core.add("bead/+/state", "", false, Mode::Nobody).unwrap();
        core.message(
            "publisher/lc-serve",
            br#"{"state":"gone"}"#,
            true,
            Mode::Nobody,
        );
        let store = Arc::new(Pages::default());
        // Rows as `spira-lc topics` records them.
        let row = |family: &str, resident: &[&str], next: serde_json::Value| {
            let record = json!({"family": family, "retained": true, "mixed": false, "first_seen": 1, "last_seen": 2, "publishers": resident, "resident": resident});
            Ok(json!({"topics": [record], "next": next}).to_string())
        };
        let down = || Err("down".to_string());
        store.pages.lock().unwrap().extend([
            down(),
            down(),
            row("a/+", &[], json!("a/+")),
            row("bead/+/state", &["lc-serve"], serde_json::Value::Null),
            down(),
        ]);
        let mut server = server(&dir, core);
        server.store = Ok(LcClient::over(store.clone(), false));
        let (_, reader) = follow(&server);

        let logged = server
            .read_record()
            .expect("the first failure of a streak is logged");
        assert!(
            logged.starts_with("spira-sub: cannot read the topic record: ")
                && logged.contains("down"),
            "{logged}"
        );
        assert_eq!(server.read_record(), None, "the streak goes on");
        assert!(
            reader.try_recv().is_err(),
            "an unread record names no resident"
        );

        assert_eq!(server.read_record(), None);

        assert_eq!(
            reader.try_recv().unwrap(),
            "[publisher] publisher/lc-serve state=gone — blinds s1"
        );
        assert_eq!(
            *store.asked.lock().unwrap(),
            ["topics", "topics", "topics", "topics --after a/+"]
        );
        assert!(
            server.read_record().is_some(),
            "a new streak is logged again"
        );
    }

    // The set file's temp path is a FIFO and the set outgrows its buffer, so `apply` is held
    // inside the write until it is drained.
    #[test_id(tfvgq5y)]
    #[test]
    fn a_value_reaches_no_reader_before_the_set_file_is_written_with_it_as_given() {
        let dir = TempDir::new("sub-order");
        let mut core = Core::new(
            Arc::new(VirtualClock::new(1_000_000)),
            Saved::default(),
            Duration::ZERO,
        );
        core.add_classed("release/active", "", false, None, Mode::Spending)
            .unwrap();
        let mut server = server(&dir, core);
        let (_, reader) = follow(&server);
        let reader = Arc::new(Mutex::new(reader));
        let writes = Arc::new(Mutex::new(Vec::new()));
        server.write_set = Box::new({
            let (reader, writes) = (reader.clone(), writes.clone());
            move |path, text| {
                let queued = reader.lock().unwrap().try_recv().is_ok();
                writes.lock().unwrap().push((queued, text.to_string()));
                spira_config::write_atomic(path, text)
            }
        });

        let mut state = server.lock();
        let out = state.core.message(
            "release/active",
            br#"{"release":"r1"}"#,
            true,
            Mode::Spending,
        );
        server.apply(&mut state, out);
        drop(state);

        let writes = writes.lock().unwrap();
        let [(queued, written)] = writes.as_slice() else {
            panic!("one write of the set file, got {writes:?}")
        };
        assert!(
            !queued,
            "the line was queued while the set file did not yet hold it"
        );
        assert!(
            written.contains(r#""delivered":{"release/active":"#),
            "the write records the delivery"
        );
        assert!(reader
            .lock()
            .unwrap()
            .try_recv()
            .unwrap()
            .starts_with("[sub:s1] release/active release=r1"));
    }
}
