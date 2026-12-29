//! The store bridge: each committed transition and claim as the retained topics
//! `bead/<id>/state` and `bead/<id>/sessions`, each unfiled incident as `incident/<ref>`
//! (cleared once its row goes), each open ask as `ask/<id>` (once it closes, the closed ask is
//! published and then cleared), each entry into REWORK once as chatter on
//! `rework/<repo>/<item>`, and every open bead's, unfiled incident's and open ask's again
//! on each connect to the broker, and one bead's state again when asked. A store call only hands a message to the publishing thread, because a publish waits while the
//! publisher is connecting.

use std::collections::HashMap;
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use lifecycle::ask::AskState;
use lifecycle::bead::{BeadState, LifecycleRow};
use serde_json::{json, Value};
use spira_otel::metrics::{MetricsSink, Point};
use spira_pub::{Class, Publisher, Republish};
use spira_store::incident::Row as IncidentRow;
use state_store::{Backend, Selector};

use super::keys;
use super::records::{decode, Audit, LifecycleRecord};
use super::store::{AskRecord, Store, RECORD_CHUNK};
use crate::ops::LIVE;

mod topics;

#[cfg(test)]
pub(crate) fn sessions_topic(id: &str) -> String {
    topics::sessions(id)
}

pub(crate) const PUBLISHER: &str = "lc-serve";
/// Messages held for the publishing thread before one is dropped.
const BACKLOG: usize = 4096;
/// The most the publishing thread waits for what is queued ahead of its next message.
const DRAIN: Duration = Duration::from_secs(1);
/// The most the publishing thread waits out a republish before publishing into it.
const REPUBLISH_BOUND: Duration = Duration::from_secs(30);

const REPUBLISHED: &str = "spira_lc_republished";
const REPUBLISH_SECONDS: &str = "spira_lc_republish_seconds";

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Message {
    topic: String,
    /// Null clears the topic's retained value.
    payload: Value,
}

impl Message {
    /// A REWORK entry is an occurrence, not a value: everything else is retained.
    fn class(&self) -> Class {
        if self.topic.starts_with(topics::REWORKS) {
            Class::Chatter
        } else {
            Class::State
        }
    }
}

/// `row`'s topic with what it holds; a deleted row, keyed `key`, is cleared.
fn incident_message(key: &str, row: Option<&IncidentRow>) -> Message {
    let reference = row.map_or_else(
        || key.replace("%2F", "/").replace("%25", "%"),
        |r| r.payload.reference.clone(),
    );
    let payload = row.map_or(Value::Null, |r| {
        json!({ "reference": r.payload.reference, "title": r.payload.title, "repo": r.payload.repo, "state": r.state.as_str(), "reason": r.reason, "events": r.events, "first_at": r.first_at, "last_at": r.last_at, "bead": r.bead })
    });
    Message {
        topic: topics::incident(&spira_pub::segment(&reference)),
        payload,
    }
}

/// The store's ask row holds no class or default: they are its bead's, so each is null.
fn ask_message(a: &AskRecord) -> Message {
    Message {
        topic: topics::ask(&a.row.ask_id),
        payload: json!({ "state": a.row.state.as_str(), "subject": a.subject, "class": null, "work_bead": a.row.work_bead, "default": null, "at": a.opened_at }),
    }
}

fn ask_closed_message(a: &AskRecord) -> Message {
    Message {
        topic: topics::ask(&a.row.ask_id),
        payload: json!({ "state": a.row.state.as_str(), "work_bead": a.row.work_bead, "closed_by": a.row.closed_by, "quote": a.row.quote, "channel": a.row.channel, "at": a.closed_at }),
    }
}

fn state_of(
    id: &str,
    state: &str,
    from: Option<&str>,
    actor: Option<&str>,
    at: Option<i64>,
) -> Message {
    Message {
        topic: topics::state(id),
        payload: json!({ "state": state, "from": from, "actor": actor, "at": at }),
    }
}

/// `None` for an audit that moved no bead: a refusal, another machine's, or the same state.
fn transition_message(a: &Audit) -> Option<Message> {
    (a.applied && a.machine == "bead" && a.from_state != a.to_state).then(|| {
        state_of(
            &a.lc_key,
            &a.to_state,
            Some(&a.from_state),
            Some(&a.actor),
            Some(a.at),
        )
    })
}

/// `record` is the row as `a` left it.
fn rework_message(a: &Audit, record: &LifecycleRecord) -> Message {
    let repo = record.repo.as_deref().filter(|r| !r.is_empty());
    Message {
        topic: topics::rework(&spira_pub::segment(repo.unwrap_or("unknown")), &a.lc_key),
        payload: json!({ "from": a.from_state, "event": a.event, "reason": record.row.reason, "actor": a.actor, "tip": record.row.tip, "at": a.at }),
    }
}

/// A hold or a mark on a REWORK row is not an entry; a second red on it is.
fn entered_rework(a: &Audit) -> bool {
    let rework = BeadState::Rework.as_str();
    a.applied
        && a.machine == "bead"
        && a.to_state == rework
        && (a.from_state != rework || a.event == "RejudgeRed")
}

fn sessions_message(row: &LifecycleRow, at: Option<i64>) -> Message {
    Message {
        topic: topics::sessions(&row.bead_id),
        payload: json!({ "sessions": row.builder_claims, "holder": row.holder, "at": at }),
    }
}

/// What a connect republishes of `r`, or nothing once it is terminal. A row records neither who
/// moved it, from where, nor when it was last claimed unless it still is, so those are null.
fn row_messages(r: &LifecycleRecord) -> Option<[Message; 2]> {
    let claimed_at = r
        .row
        .since
        .or(Some(r.updated_at))
        .filter(|_| r.row.state == BeadState::Working);
    (!r.row.state.is_terminal()).then(|| [row_state(r), sessions_message(&r.row, claimed_at)])
}

fn row_state(r: &LifecycleRecord) -> Message {
    state_of(
        &r.row.bead_id,
        r.row.state.as_str(),
        None,
        None,
        r.row.since.or(Some(r.updated_at)),
    )
}

/// Hands the publishing thread `id`'s state again, ended or not, and answers its topic. Nothing
/// is written to the store.
pub(super) fn republish_state<B: Backend>(store: &Store<B>, id: &str) -> Result<String, String> {
    let r = store
        .record(id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("{id} has no lifecycle record"))?;
    let m = row_state(&r.value);
    let topic = m.topic.clone();
    store.bridge_again(r.mod_rev.main, m)?;
    Ok(topic)
}

/// The store's end of the bridge.
pub(crate) struct Outbox(SyncSender<Handed>);

/// A message, the revision it was read at, and whether it is one said again from its record.
type Handed = (u64, Message, bool);

impl Outbox {
    /// An outbox and every topic handed to it, with whether the message clears it.
    #[cfg(test)]
    pub(crate) fn captured() -> (Outbox, impl Fn() -> Vec<(String, bool)>) {
        let (tx, rx) = sync_channel(BACKLOG);
        (Outbox(tx), move || {
            rx.try_iter()
                .map(|(_, m, _)| (m.topic, m.payload.is_null()))
                .collect()
        })
    }

    fn send(&self, rev: u64, m: Message) {
        self.hand((rev, m, false));
    }

    pub(super) fn again(&self, rev: u64, m: Message) {
        self.hand((rev, m, true));
    }

    fn hand(&self, handed: Handed) {
        if let Err(e) = self.0.try_send(handed) {
            let (std::sync::mpsc::TrySendError::Full((_, m, _))
            | std::sync::mpsc::TrySendError::Disconnected((_, m, _))) = e;
            eprintln!(
                "spira-lc serve: publish failed ({}): the publishing thread has not kept up",
                m.topic
            );
        }
    }

    pub(super) fn transitions(&self, rev: u64, audits: &[Audit]) {
        audits
            .iter()
            .filter_map(transition_message)
            .for_each(|m| self.send(rev, m));
    }

    /// Says each move into REWORK among `audits`; `record_at_rev` reads the row it left.
    pub(super) fn reworks(
        &self,
        rev: u64,
        audits: &[Audit],
        record_at_rev: impl Fn(&str) -> Result<Option<LifecycleRecord>, String>,
    ) {
        for a in audits.iter().filter(|a| entered_rework(a)) {
            match record_at_rev(&a.lc_key) {
                Ok(Some(record)) => self.send(rev, rework_message(a, &record)),
                Ok(None) => eprintln!(
                    "spira-lc serve: publish failed (rework of {}): no record at revision {rev}",
                    a.lc_key
                ),
                Err(e) => eprintln!(
                    "spira-lc serve: publish failed (rework of {}): {e}",
                    a.lc_key
                ),
            }
        }
    }

    pub(super) fn claim(&self, rev: u64, row: &LifecycleRow, at: Option<i64>) {
        self.send(rev, sessions_message(row, at));
    }

    pub(super) fn incident(&self, rev: u64, key: &str, row: Option<&IncidentRow>) {
        self.send(rev, incident_message(key, row));
    }

    pub(super) fn ask_opened(&self, rev: u64, ask: &AskRecord) {
        self.send(rev, ask_message(ask));
    }

    /// A bare clear names no answer, so a subscriber is told of the close before it.
    pub(super) fn ask_closed(&self, rev: u64, ask: &AskRecord) {
        self.send(rev, ask_closed_message(ask));
        self.send(
            rev,
            Message {
                topic: topics::ask(&ask.row.ask_id),
                payload: Value::Null,
            },
        );
    }
}

/// What each topic was last given, and the oldest revision it still takes.
#[derive(Default)]
struct Ledger {
    republishing: bool,
    topics: HashMap<String, (u64, Value)>,
}

impl Ledger {
    /// Whether `m`, committed at `rev`, is still news. Two request threads can hand over one
    /// bead's commits out of order, and a republish can overtake queued ones; an older value
    /// must not become the retained one.
    fn admits(&mut self, rev: u64, m: &Message) -> bool {
        if m.class() == Class::Chatter {
            return true;
        }
        let (last, payload) = self.topics.entry(m.topic.clone()).or_default();
        if rev < *last {
            return false;
        }
        (*last, *payload) = (rev, m.payload.clone());
        true
    }

    /// The incident and ask topics last told to clear: a clear the broker never received leaves the
    /// old value retained, so a connect says it again.
    fn cleared(&self) -> Vec<String> {
        let mut gone: Vec<String> = self
            .topics
            .iter()
            .filter(|(t, (_, p))| {
                [topics::INCIDENTS, topics::ASKS]
                    .iter()
                    .any(|f| t.starts_with(f))
                    && p.is_null()
            })
            .map(|(t, _)| t.clone())
            .collect();
        gone.sort();
        gone
    }

    /// [`republished`](Ledger::republished) for one asked-for row, unless a later commit of its
    /// topic has been handed over since it was read.
    fn redriven(&mut self, rev: u64, row: Message) -> Option<Message> {
        if self
            .topics
            .get(&row.topic)
            .is_some_and(|(last, _)| rev < *last)
        {
            return None;
        }
        Some(self.republished(rev, row))
    }

    /// What a connect says for `row`, read from a record last written at `rev`: what this
    /// process already said of the same facts, which carries what a row does not record.
    fn republished(&mut self, rev: u64, row: Message) -> Message {
        let (last, payload) = self.topics.entry(row.topic.clone()).or_default();
        if !same_facts(payload, &row.payload) {
            *payload = row.payload;
        }
        *last = rev.max(*last);
        Message {
            topic: row.topic,
            payload: payload.clone(),
        }
    }
}

/// A state is the same entry into it; a session count is the same claim, whose holder a row
/// clears once it is let go.
fn same_facts(said: &Value, row: &Value) -> bool {
    let same = |key: &str| said.get(key) == row.get(key);
    if row.get("events").is_some() {
        said == row
    } else if row.get("sessions").is_some() {
        same("sessions") && (row["holder"].is_null() || same("holder"))
    } else {
        same("state") && same("at")
    }
}

/// What the publishing thread and the `on_connect` hook share. Never held across a publish.
#[derive(Default)]
struct Shared {
    ledger: Mutex<Ledger>,
    idle: Condvar,
}

impl Shared {
    fn ledger(&self) -> MutexGuard<'_, Ledger> {
        self.ledger.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn set_republishing(&self, republishing: bool) {
        self.ledger().republishing = republishing;
        self.idle.notify_all();
    }

    /// The ledger once no republish is running: a publish made during one waits out only a
    /// second of it before it fails.
    fn between_republishes(&self) -> MutexGuard<'_, Ledger> {
        self.idle
            .wait_timeout_while(self.ledger(), REPUBLISH_BOUND, |l| l.republishing)
            .unwrap_or_else(|e| e.into_inner())
            .0
    }
}

/// Publishes `store`'s commits as `lc-serve` through `publisher`. A publisher that could not be
/// built is logged and the store is served without one.
pub(crate) fn serve<B: Backend + Send + Sync + 'static>(
    store: &Arc<Store<B>>,
    publisher: Result<Publisher, String>,
    metrics: MetricsSink,
) {
    if let Err(e) = publisher.and_then(|p| start(store, p, metrics)) {
        eprintln!("spira-lc serve: transitions are not published: {e}");
    }
}

fn declare(publisher: &Publisher) {
    publisher.ended_values(spira_pub::Ended::Keeps, &[spira_pub::topics::BEAD_STATES]);
    publisher.ended_values(
        spira_pub::Ended::Clears,
        &[spira_pub::topics::ASKS, spira_pub::topics::REWORKS],
    );
}

fn start<B: Backend + Send + Sync + 'static>(
    store: &Arc<Store<B>>,
    publisher: Publisher,
    metrics: MetricsSink,
) -> Result<(), String> {
    let shared = Arc::new(Shared::default());
    let (weak, hooked, metrics) = (Arc::downgrade(store), shared.clone(), Arc::new(metrics));
    publisher.resident();
    declare(&publisher);
    publisher.on_connect(move |again| republish(&weak, &hooked, again, &metrics));
    let (tx, rx) = sync_channel::<Handed>(BACKLOG);
    std::thread::Builder::new()
        .name("lc-publish".into())
        .spawn(move || {
            // A failure is already logged; the connect is asked for so a later broker is joined.
            let _ = publisher.connect();
            for (rev, m, again) in rx {
                let news = {
                    let mut ledger = shared.between_republishes();
                    if again {
                        ledger.redriven(rev, m)
                    } else {
                        ledger.admits(rev, &m).then_some(m)
                    }
                };
                let Some(m) = news else { continue };
                // A republish can fill the publisher's queue. What a flush finds lost, and what
                // a publish fails on, the publisher has already logged; neither is retried.
                let _ = publisher.flush(DRAIN);
                let _ = if m.payload.is_null() {
                    publisher.clear(&m.topic)
                } else {
                    publisher.publish(m.class(), &m.topic, &m.payload)
                };
            }
        })
        .map_err(|e| format!("cannot start the publishing thread: {e}"))?;
    store.set_bridge(Outbox(tx));
    Ok(())
}

fn republish<B: Backend>(
    store: &Weak<Store<B>>,
    shared: &Shared,
    again: &mut Republish,
    metrics: &Arc<MetricsSink>,
) {
    let Some(store) = store.upgrade() else { return };
    let _holder = state_store::phases::holder_scoped("republish", "");
    let began = Instant::now();
    shared.set_republishing(true);
    let read = open_messages(&store, |rev, row| {
        let m = shared.ledger().republished(rev, row);
        if let Err(e) = again.publish(Class::State, &m.topic, &m.payload) {
            eprintln!("spira-lc serve: publish failed ({}): {e}", m.topic);
        }
    });
    for topic in shared.ledger().cleared() {
        if let Err(e) = again.clear(&topic) {
            eprintln!("spira-lc serve: publish failed ({topic}): {e}");
        }
    }
    shared.set_republishing(false);
    match read {
        Ok(beads) => push_republished(metrics.clone(), beads, began.elapsed()),
        Err(e) => eprintln!("spira-lc serve: republish failed: {e}"),
    }
}

/// From a thread of its own: publishes wait on the connect this is part of.
fn push_republished(metrics: Arc<MetricsSink>, beads: u64, took: Duration) {
    std::thread::spawn(move || {
        metrics.push(
            &[
                Point::Count {
                    name: REPUBLISHED,
                    value: beads,
                },
                Point::Seconds {
                    name: REPUBLISH_SECONDS,
                    value: took.as_secs_f64(),
                },
            ],
            &[],
        );
    });
}

/// Hands `emit` the message of every unfiled incident and open ask and both messages of every
/// open bead, each with the revision its record was last written at, the beads read a page at a time from
/// one revision; answers how many beads.
fn open_messages<B: Backend>(
    store: &Store<B>,
    mut emit: impl FnMut(u64, Message),
) -> state_store::Result<u64> {
    let (incidents, _) = store
        .contract()
        .list(&[keys::INCIDENTS], &Selector::Everything)?;
    for item in incidents {
        let Some(key) = keys::id_of(keys::INCIDENTS, &item.key) else {
            continue;
        };
        let row: IncidentRow = decode(&item.key, &item.value)?;
        emit(item.mod_rev.main, incident_message(key, Some(&row)));
    }
    // Read before the list, so a commit the list missed is newer than what is said of it.
    let rev = store.contract().head()?;
    for ask in store.asks_in(AskState::Open)? {
        emit(rev, ask_message(&ask));
    }
    let rev = store.contract().head()?;
    let mut after: Option<String> = None;
    let mut beads = 0;
    loop {
        let page = store.records_page(
            rev,
            Some(&LIVE),
            None,
            after.as_deref(),
            Some(RECORD_CHUNK),
            |_| true,
        )?;
        for r in &page {
            let Some(messages) = row_messages(&r.value) else {
                continue;
            };
            beads += 1;
            messages.into_iter().for_each(|m| emit(r.mod_rev.main, m));
        }
        if page.len() < RECORD_CHUNK {
            return Ok(beads);
        }
        after = page.last().map(|r| r.value.row.bead_id.clone());
    }
}

#[cfg(test)]
mod tests {
    use lifecycle::bead::{BeadEvent, BeadEventKind, HoldKind};
    use lifecycle::reason::{GateRedReason, HoldCause};
    use runtime::ports::VirtualClock;
    use state_store::{Config, Contract, MemBackend, Ports, Request};

    use super::super::store::Outcome;
    use super::*;

    fn audit(from: &str, to: &str, applied: bool, machine: &str) -> Audit {
        Audit {
            machine: machine.into(),
            lc_key: "sp-a".into(),
            event: "Claim".into(),
            expect: from.into(),
            from_state: from.into(),
            to_state: to.into(),
            applied,
            refusal: None,
            evidence: Value::Null,
            actor: "dwarf-1".into(),
            at: 100,
        }
    }

    #[test_id(t1wj35u)]
    #[test]
    fn only_a_bead_that_moved_has_a_state_message_and_it_carries_the_audit() {
        assert_eq!(
            transition_message(&audit("READY", "WORKING", true, "bead")),
            Some(Message {
                topic: topics::state("sp-a"),
                payload: json!({"state": "WORKING", "from": "READY", "actor": "dwarf-1", "at": 100})
            })
        );
        for (from, to, applied, machine) in [
            ("READY", "WORKING", false, "bead"),
            ("WORKING", "WORKING", true, "bead"),
            ("OPEN", "TESTING", true, "batch"),
        ] {
            assert_eq!(
                transition_message(&audit(from, to, applied, machine)),
                None,
                "{from} {to} {applied} {machine}"
            );
        }
    }

    #[test_id(ti3w37x)]
    #[test]
    fn a_row_is_republished_as_its_state_and_session_count_unless_it_is_terminal() {
        let mut record = LifecycleRecord::born("sp-a", Some("harness"), None, 100);
        record.row.state = BeadState::Working;
        record.row.builder_claims = 3;
        record.row.holder = Some("dwarf-1".into());
        record.row.since = Some(140);
        let [state, sessions] = row_messages(&record).unwrap();
        assert_eq!(state, state_of("sp-a", "WORKING", None, None, Some(140)));
        assert_eq!(
            sessions,
            Message {
                topic: topics::sessions("sp-a"),
                payload: json!({"sessions": 3, "holder": "dwarf-1", "at": 140})
            }
        );
        record.row.state = BeadState::Submitted;
        let [_, sessions] = row_messages(&record).unwrap();
        assert_eq!(
            sessions.payload["at"],
            Value::Null,
            "a row that left WORKING no longer says when it was claimed"
        );
        for terminal in BeadState::TERMINAL {
            record.row.state = terminal;
            assert_eq!(row_messages(&record), None, "{terminal:?}");
            assert!(
                !LIVE.contains(&terminal),
                "{terminal:?} is paged for republish"
            );
        }
    }

    fn moved(to: &str, from: &str) -> Message {
        state_of("sp-a", to, Some(from), Some("dwarf-1"), Some(100))
    }

    #[test_id(tij2fxs)]
    #[test]
    fn a_cleared_incident_topic_is_said_again_on_connect_until_it_is_raised_again() {
        let mut ledger = Ledger::default();
        let row = IncidentRow {
            payload: spira_store::incident::Payload {
                reference: "incident:a".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let gone = incident_message("incident:a", None);
        assert!(ledger.admits(3, &incident_message("incident:a", Some(&row))));
        assert!(ledger.cleared().is_empty());
        assert!(ledger.admits(4, &gone));
        assert!(ledger.admits(
            4,
            &Message {
                topic: topics::state("sp-a"),
                payload: Value::Null
            }
        ));
        assert_eq!(ledger.cleared(), ["incident/incident:a"]);
        assert!(ledger.admits(5, &incident_message("incident:a", Some(&row))));
        assert!(ledger.cleared().is_empty());
    }

    #[test_id(tw2wnwd)]
    #[test]
    fn an_ask_message_carries_the_asks_subject_or_null() {
        let said = |subject: Option<&str>| {
            let ask = AskRecord {
                row: lifecycle::ask::AskRow::open("sp-a", None),
                subject: subject.map(str::to_string),
                opened_at: 100,
                closed_at: None,
                class: None,
            };
            ask_message(&ask).payload["subject"].clone()
        };
        assert_eq!(said(Some("s")), json!("s"));
        assert_eq!(said(None), Value::Null);
    }

    #[test_id(tnovinb)]
    #[test]
    fn a_cleared_ask_topic_is_said_again_on_connect_and_an_older_open_one_does_not_replace_it() {
        let mut ledger = Ledger::default();
        let ask = AskRecord {
            row: lifecycle::ask::AskRow::open("sp-a", None),
            subject: None,
            opened_at: 100,
            closed_at: None,
            class: None,
        };
        assert!(ledger.admits(
            4,
            &Message {
                topic: topics::ask("sp-a"),
                payload: Value::Null
            }
        ));
        assert!(!ledger.admits(3, &ask_message(&ask)));
        assert_eq!(ledger.cleared(), ["ask/sp-a"]);
    }

    #[test_id(tm1zxlj)]
    #[test]
    fn a_closed_ask_and_the_clear_at_its_revision_are_both_news_and_the_topic_ends_cleared() {
        let mut ledger = Ledger::default();
        let (outbox, rx) = sync_channel(BACKLOG);
        let ask = AskRecord {
            row: lifecycle::ask::AskRow::open("sp-a", None),
            subject: None,
            opened_at: 100,
            closed_at: Some(140),
            class: None,
        };
        Outbox(outbox).ask_closed(4, &ask);
        let said: Vec<_> = rx.try_iter().collect();
        assert_eq!(
            said.iter()
                .map(|(_, m, _)| m.payload.is_null())
                .collect::<Vec<_>>(),
            [false, true]
        );
        assert!(said.iter().all(|(rev, m, _)| ledger.admits(*rev, m)));
        assert_eq!(ledger.cleared(), ["ask/sp-a"]);
    }

    #[test_id(td3baj6)]
    #[test]
    fn a_commit_handed_over_after_a_later_one_of_the_same_topic_is_not_published() {
        let mut ledger = Ledger::default();
        assert!(ledger.admits(7, &moved("SUBMITTED", "WORKING")));
        assert!(!ledger.admits(6, &moved("WORKING", "READY")));
        assert!(
            ledger.admits(7, &moved("CERTIFIED", "SUBMITTED")),
            "one txn moving a bead twice publishes both"
        );
    }

    #[test_id(tcorsc4)]
    #[test]
    fn a_commit_still_queued_when_a_republish_read_a_later_one_is_not_published() {
        let mut ledger = Ledger::default();
        let row = state_of("sp-a", "SUBMITTED", None, None, Some(140));
        assert_eq!(ledger.republished(9, row.clone()), row);
        assert!(
            !ledger.admits(8, &moved("WORKING", "READY")),
            "the record was written again after that commit"
        );
        assert!(
            ledger.admits(9, &moved("SUBMITTED", "WORKING")),
            "the record's own last commit says who moved it"
        );
    }

    #[test_id(tmysf26)]
    #[test]
    fn an_asked_for_row_older_than_a_commit_already_handed_over_says_nothing() {
        let mut ledger = Ledger::default();
        assert!(ledger.admits(7, &moved("SUBMITTED", "WORKING")));
        assert_eq!(
            ledger.redriven(6, state_of("sp-a", "WORKING", None, None, Some(90))),
            None
        );
        let row = state_of("sp-a", "SUBMITTED", None, None, Some(100));
        assert_eq!(
            ledger.redriven(7, row),
            Some(moved("SUBMITTED", "WORKING")),
            "the same facts are said as first said"
        );
    }

    #[test_id(tyjmbxh)]
    #[test]
    fn a_republish_repeats_what_was_said_of_the_same_facts_and_otherwise_says_the_row() {
        let mut ledger = Ledger::default();
        let said = moved("WORKING", "READY");
        let claimed = Message {
            topic: topics::sessions("sp-a"),
            payload: json!({"sessions": 1, "holder": "dwarf-1", "at": 100}),
        };
        assert!(ledger.admits(3, &said) && ledger.admits(3, &claimed));
        assert_eq!(
            ledger.republished(3, state_of("sp-a", "WORKING", None, None, Some(100))),
            said
        );
        let let_go = Message {
            topic: topics::sessions("sp-a"),
            payload: json!({"sessions": 1, "holder": null, "at": null}),
        };
        assert_eq!(ledger.republished(5, let_go), claimed);
        let later = state_of("sp-a", "SUBMITTED", None, None, Some(140));
        assert_eq!(ledger.republished(5, later.clone()), later);
        let again = Message {
            topic: topics::sessions("sp-a"),
            payload: json!({"sessions": 2, "holder": "dwarf-2", "at": 200}),
        };
        assert_eq!(ledger.republished(8, again.clone()), again);
    }

    #[test_id(teecjvl)]
    #[test]
    fn every_open_bead_past_one_page_is_read_for_a_republish() {
        let clock = VirtualClock::new(0);
        let contract = Contract::open(
            MemBackend::new(),
            Ports::virtual_clock(&clock),
            Config {
                min_lock_ttl_ms: 1_000,
            },
        )
        .unwrap();
        let store = Store::new(contract, 1_000);
        let open = RECORD_CHUNK * 2 + 1;
        for n in 0..open {
            let id = format!("sp-{n:04}");
            store
                .create(&id, None, None, 100, &Request::new(&id, "t", "t"))
                .unwrap();
        }
        let mut seen = std::collections::BTreeSet::new();
        let beads = open_messages(&store, |_, m| {
            assert!(seen.insert(m.topic.clone()), "{} twice", m.topic)
        })
        .unwrap();
        assert_eq!((beads, seen.len()), (open as u64, open * 2));
    }

    /// A store whose bridge hands to a channel, holding `sp-a` of `repo`, born SUBMITTED.
    fn submitted(repo: Option<&str>) -> (Store<MemBackend>, std::sync::mpsc::Receiver<Handed>) {
        let clock = VirtualClock::new(0);
        let contract = Contract::open(
            MemBackend::new(),
            Ports::virtual_clock(&clock),
            Config {
                min_lock_ttl_ms: 1_000,
            },
        )
        .unwrap();
        let store = Store::new(contract, 1_000);
        let (tx, rx) = sync_channel(BACKLOG);
        store.set_bridge(Outbox(tx));
        store
            .create(
                "sp-a",
                repo,
                Some("t1"),
                100,
                &Request::new("born", "t", "t"),
            )
            .unwrap();
        rx.try_iter().for_each(drop);
        (store, rx)
    }

    fn apply(store: &Store<MemBackend>, at: i64, kind: BeadEventKind) -> bool {
        let row = store.record("sp-a").unwrap().unwrap().value.row;
        let ev = BeadEvent {
            expect: row.state,
            version: row.version,
            kind,
            actor: "gate".into(),
            at: Some(at),
        };
        let req = Request::new(&format!("r{at}"), "t", "t");
        matches!(
            store.apply("sp-a", &ev, &req).unwrap(),
            Outcome::Applied { .. }
        )
    }

    fn gate_red(tip: &str) -> BeadEventKind {
        BeadEventKind::GateRed {
            tip: tip.into(),
            reason: GateRedReason::SuitesFailed,
            step: None,
            message: None,
            deny: Some("d1".into()),
            run_started: None,
        }
    }

    fn reworks(said: &[Message]) -> Vec<&Message> {
        said.iter()
            .filter(|m| m.topic.starts_with("rework/"))
            .collect()
    }

    fn drain(rx: &std::sync::mpsc::Receiver<Handed>) -> Vec<Message> {
        rx.try_iter().map(|(_, m, _)| m).collect()
    }

    #[test_id(t80t73r)]
    #[test]
    fn each_entry_into_rework_is_said_once_as_chatter_beside_the_state() {
        for (repo, topic) in [
            (Some("harness"), "rework/harness/sp-a"),
            (None, "rework/unknown/sp-a"),
        ] {
            let (store, rx) = submitted(repo);
            assert!(apply(&store, 200, gate_red("t1")));
            let said = drain(&rx);
            let [rework] = reworks(&said)[..] else {
                panic!("{said:?}")
            };
            assert_eq!(rework.topic, topic);
            assert_eq!(rework.class(), Class::Chatter);
            assert_eq!(
                rework.payload,
                json!({"from": "SUBMITTED", "event": "GateRed", "reason": "suites-failed", "actor": "gate", "tip": "t1", "at": 200})
            );
            let state = said
                .iter()
                .find(|m| m.topic == topics::state("sp-a"))
                .unwrap();
            assert_eq!(state.class(), Class::State);
            assert_eq!(
                state.payload,
                json!({"state": "REWORK", "from": "SUBMITTED", "actor": "gate", "at": 200})
            );

            assert!(apply(
                &store,
                300,
                BeadEventKind::RejudgeRed {
                    tip: "t1".into(),
                    reason: GateRedReason::Syntax,
                    step: None,
                    message: None,
                    deny: Some("d2".into()),
                }
            ));
            let again = drain(&rx);
            let [rework] = reworks(&again)[..] else {
                panic!("{again:?}")
            };
            assert_eq!(rework.payload["from"], "REWORK");
            assert_eq!(rework.payload["reason"], "syntax");
        }
    }

    #[test_id(tkqol56)]
    #[test]
    fn nothing_but_an_applied_move_into_rework_is_said_on_its_topic() {
        let (store, rx) = submitted(Some("harness"));
        assert!(!apply(&store, 150, gate_red("other")), "positive control");
        assert!(apply(
            &store,
            160,
            BeadEventKind::GatePass {
                tip: "t1".into(),
                gate_key: "k".into()
            }
        ));
        let said = drain(&rx);
        assert!(
            said.iter().any(|m| m.topic == topics::state("sp-a")),
            "{said:?}"
        );
        assert!(reworks(&said).is_empty(), "{said:?}");

        assert!(apply(&store, 200, gate_red("t1")));
        assert_eq!(reworks(&drain(&rx)).len(), 1, "positive control");
        assert!(!apply(&store, 300, gate_red("t1")));
        assert!(drain(&rx).is_empty());

        let hold = BeadEventKind::Hold {
            kind: HoldKind::Wait,
            cause: HoldCause::ManualHold,
            detail: None,
        };
        let unhold = BeadEventKind::Unhold {
            kind: HoldKind::Wait,
            break_glass: Default::default(),
        };
        for (at, kind) in [(310, hold), (320, unhold), (330, BeadEventKind::Express)] {
            assert!(apply(&store, at, kind), "{at}");
        }
        let annotated = drain(&rx);
        assert!(reworks(&annotated).is_empty(), "{annotated:?}");

        let mut again = Vec::new();
        open_messages(&store, |_, m| again.push(m)).unwrap();
        republish_state(&store, "sp-a").unwrap();
        again.extend(drain(&rx));
        assert!(
            again.iter().any(|m| m.topic == topics::state("sp-a")),
            "{again:?}"
        );
        assert!(reworks(&again).is_empty(), "{again:?}");
    }

    #[test_id(t5ainc4)]
    #[test]
    fn a_rework_entry_overtaken_by_a_later_commit_is_still_said() {
        let mut ledger = Ledger::default();
        let entry = Message {
            topic: topics::rework("harness", "sp-a"),
            payload: json!({"at": 1}),
        };
        assert!(ledger.admits(7, &entry));
        assert!(ledger.admits(6, &entry));
        assert!(ledger.topics.is_empty(), "chatter has no value to keep");
    }

    #[test_id(tdf1nx5)]
    #[test]
    fn a_full_backlog_drops_the_message_without_holding_the_store_call() {
        let (tx, rx) = sync_channel(1);
        let outbox = Outbox(tx);
        outbox.transitions(1, &[audit("READY", "WORKING", true, "bead")]);
        outbox.transitions(2, &[audit("WORKING", "SUBMITTED", true, "bead")]);
        assert_eq!(rx.try_iter().map(|(rev, ..)| rev).collect::<Vec<_>>(), [1]);
    }
}

#[cfg(test)]
mod declared {
    use super::*;

    #[test_id(t6tw6t5)]
    #[test]
    fn the_bridge_declares_item_states_kept_and_asks_and_reworks_cleared() {
        let publisher = spira_pub::Publisher::offline("lc-serve").unwrap();
        declare(&publisher);
        assert_eq!(
            publisher.up_record()["ended"],
            serde_json::json!({(spira_pub::topics::BEAD_STATES): "keeps", "ask/#": "clears", "rework/#": "clears"}),
        );
    }
}
