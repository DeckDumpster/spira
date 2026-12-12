//! Retained values under a topic prefix: the watch rows' conditions on `watch/<row>/<subject>`
//! ([`settle`] is what a row's handler says changed) and unread mail on `mail/<mailbox>/<id>`;
//! and the rows' one-shot reports, chatter on `watch/<row>/event` and never held.
//! [`WatchTopics`] is the effects' publisher, off the loop. What it would republish to a broker
//! that comes back is what each prefix's latest observe carried, with every publish since on top.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use serde_json::{json, Value};
use spira_pub::{topics, Class, Ended, Publisher, Retained};
pub use task_kernel::watch_topics::*;

/// How long the broker is given to take a clear before it is kept to be sent again.
const CLEAR_DEADLINE: std::time::Duration = std::time::Duration::from_secs(5);

/// How long a first read of what the broker holds waits for its retained burst.
const HELD_DEADLINE: std::time::Duration = std::time::Duration::from_secs(2);

/// The broker's retained values under the two prefixes this publishes.
const MIRRORED: [&str; 2] = ["watch/#", "mail/#"];

static MIRRORS: AtomicU64 = AtomicU64::new(0);

fn topic(prefix: &str, subject: &str) -> String {
    format!("{prefix}/{}", spira_pub::segment(subject))
}

fn event_topic(prefix: &str) -> String {
    format!("{prefix}/event")
}

#[derive(Default)]
struct State {
    /// Prefix → subject → the retained value.
    held: BTreeMap<String, BTreeMap<String, Value>>,
    /// Every topic this process has set or cleared, with the latest [`Change::seq`] it was told.
    /// A carry says nothing new about one: it may be older than the clear.
    touched: BTreeMap<String, u64>,
    /// Topics cleared here that the broker has not been seen to take.
    uncleared: BTreeSet<String>,
    /// Whether a connect has been said yet.
    connected: bool,
    /// Held topics the broker was read to hold equal before the first connect: that connect does
    /// not say them.
    quiet: BTreeSet<String>,
}

pub struct WatchTopics {
    publisher: Publisher,
    state: Arc<Mutex<State>>,
    asked_to_connect: AtomicBool,
    /// What the broker holds under each prefix; none when a mirror could not be started.
    mirrors: Vec<Retained>,
    /// Whether a read of the mirrors has failed: later reads then wait for nothing.
    unmirrored: AtomicBool,
    /// Held across one track or publish, so a clear never overtakes the set it follows.
    sending: Mutex<()>,
}

fn lock(m: &Mutex<State>) -> MutexGuard<'_, State> {
    m.lock().unwrap_or_else(|e| e.into_inner()) // loop-safe: taken only by effects on the pool and the publisher thread
}

fn declare(publisher: &Publisher) {
    publisher.ended_values(
        Ended::Clears,
        &[topics::WATCH_ROWS, topics::MAIL, topics::DUTIES],
    );
}

impl WatchTopics {
    pub fn new(publisher: Publisher) -> WatchTopics {
        let state = Arc::new(Mutex::new(State::default()));
        let republish = state.clone();
        publisher.resident();
        declare(&publisher);
        publisher.on_connect(move |again| {
            let mut state = lock(&republish);
            let quiet = std::mem::take(&mut state.quiet);
            state.connected = true;
            for (prefix, published) in &state.held {
                for (subject, value) in published {
                    if quiet.contains(&topic(prefix, subject)) {
                        continue;
                    }
                    // A refusal is the publisher's to log; nothing here can mend it.
                    let _ = again.publish(Class::State, &topic(prefix, subject), value);
                }
            }
            for cleared in &state.uncleared {
                let _ = again.clear(cleared);
            }
        });
        let mirrors = MIRRORED
            .iter()
            .filter_map(|filter| {
                let id = format!(
                    "spira-watch-held-{}-{}",
                    std::process::id(),
                    MIRRORS.fetch_add(1, Ordering::Relaxed)
                );
                Retained::on(publisher.socket(), filter, &id)
                    .inspect_err(|e| eprintln!("watch rows: {e}"))
                    .ok()
            })
            .collect();
        WatchTopics {
            publisher,
            state,
            mirrors,
            unmirrored: AtomicBool::new(false),
            asked_to_connect: AtomicBool::new(false),
            sending: Mutex::new(()),
        }
    }

    /// What the broker holds now under each topic, or `None` when that cannot be vouched for:
    /// a broker that is down, or has not ended its retained burst, is not read as holding.
    fn broker_holds(&self) -> Option<BTreeMap<String, Vec<u8>>> {
        let wait = if self.unmirrored.load(Ordering::SeqCst) {
            std::time::Duration::ZERO
        } else {
            HELD_DEADLINE
        };
        let mut all = BTreeMap::new();
        for mirror in &self.mirrors {
            match mirror.values(wait) {
                Ok(values) => all.extend(values),
                Err(_) => {
                    self.unmirrored.store(true, Ordering::SeqCst);
                    return None;
                }
            }
        }
        (self.mirrors.len() == MIRRORED.len()).then_some(all)
    }

    /// Takes the carried state an observe was asked with. Whatever of it this process has never
    /// said, and the broker does not hold equal, is published, so a restarted process says again
    /// what was lost.
    pub fn track(&self, input: &str) {
        let Ok(Carried { prefix, published }) = serde_json::from_str::<Carried<Value>>(input)
        else {
            return;
        };
        let _turn = self.turn();
        let unsaid: Vec<(String, Value)> = {
            let state = lock(&self.state);
            published
                .into_iter()
                .filter(|(s, _)| !state.touched.contains_key(&topic(&prefix, s)))
                .collect()
        };
        let (unsaid, said): (Vec<_>, Vec<_>) = match Some(&unsaid)
            .filter(|u| !u.is_empty())
            .and_then(|_| self.broker_holds())
        {
            Some(held) => unsaid.into_iter().partition(|(s, v)| {
                held.get(&topic(&prefix, s)).map(Vec::as_slice) != Some(v.to_string().as_bytes())
            }),
            None => (unsaid, Vec::new()),
        };
        if !unsaid.is_empty() && !self.asked_to_connect.swap(true, Ordering::SeqCst) {
            // A failure is logged by the publisher, which connects when the broker appears.
            let _ = self.publisher.connect();
        }
        for (subject, value) in &unsaid {
            let _ = self
                .publisher
                .publish(Class::State, &topic(&prefix, subject), value);
        }
        // Held only after the publishes: the connect hook takes this lock while they wait.
        let mut state = lock(&self.state);
        for (subject, _) in unsaid.iter().chain(&said) {
            state.touched.entry(topic(&prefix, subject)).or_default();
        }
        // What the broker holds equal is kept for a later connect, and not said at the first.
        if !state.connected {
            state
                .quiet
                .extend(said.iter().map(|(s, _)| topic(&prefix, s)));
        }
        state
            .held
            .entry(prefix)
            .or_default()
            .extend(unsaid.into_iter().chain(said));
        drop(state);
        self.send_clears();
    }

    fn turn(&self) -> MutexGuard<'_, ()> {
        self.sending.lock().unwrap_or_else(|e| e.into_inner()) // loop-safe: taken only by effects on the pool
    }

    /// Publishes the [`Change`] in `input`, or takes the carried state of a [`say_again`]. A
    /// broker that cannot be reached is logged by the publisher and is not the effect's failure:
    /// the state goes out on reconnect.
    pub fn publish(&self, input: &str) -> Result<String, String> {
        if carries(input) {
            self.track(input);
            return Ok("held again".to_string());
        }
        let Change {
            prefix,
            mut set,
            mut clear,
            seq,
            event,
        } = serde_json::from_str::<Change<Value>>(input).map_err(|e| e.to_string())?;
        if let Some(event) = event {
            let sent = self
                .publisher
                .publish(Class::Chatter, &event_topic(&prefix), &json!(event))
                .is_ok();
            if set.is_empty() && clear.is_empty() {
                return Ok(format!("published {} report", u8::from(sent)));
            }
        }
        let _turn = self.turn();
        {
            // A clear is recorded before anything is sent, so a connect on the way cannot put
            // the old value back.
            let mut state = lock(&self.state);
            if seq != 0 {
                // Effects pending together run in no order, so a late one must undo nothing.
                let current = |s: &String| {
                    state
                        .touched
                        .get(&topic(&prefix, s))
                        .is_none_or(|told| *told <= seq)
                };
                set.retain(|s, _| current(s));
                clear.retain(|s| current(s));
            }
            for subject in &clear {
                state.uncleared.insert(topic(&prefix, subject));
                if let Some(published) = state.held.get_mut(&prefix) {
                    published.remove(subject);
                }
            }
            for subject in set.keys() {
                state.uncleared.remove(&topic(&prefix, subject));
            }
            state
                .touched
                .extend(set.keys().chain(&clear).map(|s| (topic(&prefix, s), seq)));
        }
        let sent = set
            .iter()
            .filter(|(s, v)| {
                self.publisher
                    .publish(Class::State, &topic(&prefix, s), v)
                    .is_ok()
            })
            .count();
        let said = format!(
            "published {sent} of {} value(s), {} clear(s)",
            set.len(),
            clear.len()
        );
        // Held only after the publishes: the connect hook takes this lock while they wait.
        lock(&self.state)
            .held
            .entry(prefix)
            .or_default()
            .extend(set);
        self.send_clears();
        Ok(said)
    }

    /// Sends every clear not yet seen to arrive, and forgets those the broker then takes.
    fn send_clears(&self) {
        let owed: Vec<String> = lock(&self.state).uncleared.iter().cloned().collect();
        let queued: Vec<&String> = owed
            .iter()
            .filter(|t| self.publisher.clear(t).is_ok())
            .collect();
        if queued.is_empty() || self.publisher.flush(CLEAR_DEADLINE).is_err() {
            return;
        }
        let mut state = lock(&self.state);
        for taken in queued {
            state.uncleared.remove(taken);
        }
    }

    /// Waits for the broker to take what is queued.
    pub fn flush(&self, deadline: std::time::Duration) -> Result<(), String> {
        self.publisher.flush(deadline).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod declared {
    use super::*;

    #[test_id(t3cz0pf)]
    #[test]
    fn the_watch_topics_publisher_declares_watch_rows_mail_and_duties_cleared() {
        let publisher = spira_pub::Publisher::offline("runtime").unwrap();
        declare(&publisher);
        assert_eq!(
            publisher.up_record()["ended"],
            serde_json::json!({"watch/#": "clears", "mail/#": "clears", "duty/concierge/#": "clears"}),
        );
    }
}
