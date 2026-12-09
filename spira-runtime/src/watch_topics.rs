//! Retained values under a topic prefix: the watch rows' conditions on `watch/<row>/<subject>`
//! ([`settle`] is what a row's handler says changed) and unread mail on `mail/<mailbox>/<id>`;
//! and the rows' one-shot reports, chatter on `watch/<row>/event` and never held.
//! [`WatchTopics`] is the effects' publisher, off the loop. What it would republish to a broker
//! that comes back is what each prefix's latest observe carried, with every publish since on top.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use serde_json::{json, Value};
use spira_pub::{Class, Publisher};
pub use task_kernel::watch_topics::*;
use task_kernel::answers::WATCH_PUBLISH;

/// How long the broker is given to take a clear before it is kept to be sent again.
const CLEAR_DEADLINE: std::time::Duration = std::time::Duration::from_secs(5);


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
}

pub struct WatchTopics {
    publisher: Publisher,
    state: Arc<Mutex<State>>,
    asked_to_connect: AtomicBool,
    /// Held across one track or publish, so a clear never overtakes the set it follows.
    sending: Mutex<()>,
}

fn lock(m: &Mutex<State>) -> MutexGuard<'_, State> {
    m.lock().unwrap_or_else(|e| e.into_inner()) // loop-safe: taken only by effects on the pool and the publisher thread
}

impl WatchTopics {
    pub fn new(publisher: Publisher) -> WatchTopics {
        let state = Arc::new(Mutex::new(State::default()));
        let republish = state.clone();
        publisher.resident();
        publisher.on_connect(move |again| {
            let state = lock(&republish);
            for (prefix, published) in &state.held {
                for (subject, value) in published {
                    // A refusal is the publisher's to log; nothing here can mend it.
                    let _ = again.publish(Class::State, &topic(prefix, subject), value);
                }
            }
            for cleared in &state.uncleared {
                let _ = again.clear(cleared);
            }
        });
        WatchTopics {
            publisher,
            state,
            asked_to_connect: AtomicBool::new(false),
            sending: Mutex::new(()),
        }
    }

    /// Takes the carried state an observe was asked with. Whatever of it this process has never
    /// said is published, so a restarted process says it again.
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
        for (subject, _) in &unsaid {
            state.touched.entry(topic(&prefix, subject)).or_default();
        }
        state.held.entry(prefix).or_default().extend(unsaid);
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

/// The changes a rig's row has asked `watch.publish` for, in order.
#[cfg(test)]
pub(crate) fn asked(rig: &runtime::taskrig::TaskRig) -> Vec<Change> {
    rig.requested()
        .iter()
        .filter(|q| q.name == WATCH_PUBLISH)
        .map(|q| serde_json::from_str(&q.input).unwrap())
        .collect()
}

/// A rig on `registration`, whose `observe` answers `world`, after the boot tick.
#[cfg(test)]
pub(crate) fn fired(
    registration: runtime::event::Registration,
    boot: (&str, &str, runtime::event::EventKind),
    observe: &str,
    world: String,
) -> runtime::taskrig::TaskRig {
    let mut rig = runtime::taskrig::TaskRig::new(1, registration)
        .unwrap()
        .double(observe, move |_| Ok(world.clone()));
    rig.tick(boot.1, boot.2).unwrap();
    rig
}

/// Requires the next observe `rig`'s task asks for to carry what `change` set, which is what a
/// new process says it again from.
#[cfg(test)]
pub(crate) fn assert_next_observe_carries(
    rig: &mut runtime::taskrig::TaskRig,
    observe: &str,
    change: &Change,
) {
    let seen = rig.requested().len();
    // One timer at a time: a fixture may tick every millisecond. A row with no own-tick timer is reached by its boot tick, again.
    for _ in 0..2000 {
        match rig.engine().next_timer_at() {
            Some(at) => rig.advance(at.saturating_sub(rig.now())).unwrap(),
            None => rig.boot_again().unwrap(),
        }
        if let Some(next) = rig.requested()[seen..].iter().find(|q| q.name == observe) {
            let input: Value = serde_json::from_str(&next.input).unwrap_or_default();
            assert_eq!(
                (&input["prefix"], &input["published"]),
                (&json!(change.prefix), &json!(change.set)),
                "{observe}: {}",
                next.input
            );
            return;
        }
        if rig.engine().next_timer_at().is_none() && rig.requested().len() == seen {
            break;
        }
    }
    panic!("{observe}: not asked again");
}

/// A watch row's condition is retained on `watch/<row>/<subject>`.
pub fn declared() -> Vec<crate::compose::Declared> {
    use crate::compose::{Declared, Delivery};
    let drive = |hosted: &crate::compose::Hosted, _: &crate::compose::Drive| {
        let condition = Condition {
            level: "warn".into(),
            text: "probe".into(),
            since: 1,
            at: 1,
        };
        let change = Change {
            prefix: "watch/probe".into(),
            set: [("one".to_string(), condition)].into(),
            clear: vec![],
            seq: 0,
            event: None,
        };
        hosted
            .run(
                WATCH_PUBLISH,
                &serde_json::to_string(&change).map_err(|e| e.to_string())?,
            )
            .map(|_| ())
    };
    vec![Declared {
        delivers: Delivery::Topic {
            family: "watch/<row>/<subject>",
            sample: "watch/probe/one",
        },
        drive,
    }]
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_pub::report::level;

    /// Asks its observe on every boot tick and arms no timer of its own.
    struct NoTimer;

    impl runtime::event::Handler for NoTimer {
        fn interests(&self) -> &[runtime::event::EventKindTag] {
            &["notimer.tick"]
        }
        fn handle(
            &self,
            _: &runtime::event::Ctx,
            _: &runtime::event::Projection,
            _: &runtime::event::Event,
        ) -> Vec<runtime::event::Command> {
            vec![runtime::event::Command::Probe(
                runtime::event::EffectSpec::probe(
                    "notimer.look",
                    json!({"prefix": "p", "published": {}}).to_string(),
                    100,
                ),
            )]
        }
    }

    #[test_id(twnhuuk)]
    #[test]
    fn the_next_observe_of_a_row_with_no_own_tick_timer_is_reached_by_its_boot_tick_again() {
        let reg = runtime::event::Registration::new("notimer", NoTimer);
        let mut rig = fired(
            reg,
            (
                "notimer/boot",
                "notimer",
                runtime::event::EventKind::new("notimer.tick", ""),
            ),
            "notimer.look",
            String::new(),
        );
        assert_eq!(rig.engine().next_timer_at(), None);
        assert_next_observe_carries(
            &mut rig,
            "notimer.look",
            &Change {
                prefix: "p".into(),
                set: Published::new(),
                clear: vec![],
                seq: 0,
                event: None,
            },
        );
    }

    #[test_id(trtmpm8)]
    #[test]
    fn a_change_past_one_effects_bound_is_split_and_loses_nothing() {
        let lines = (0..300)
            .map(|n| (format!("sp-{n}"), "x".repeat(200)))
            .collect();
        let (_, change) = settle("r", &Published::new(), lines, 1000);
        let mut whole = change.unwrap();
        whole.clear = (0..2000).map(|n| format!("sp-gone-{n:020}")).collect();
        let specs = effects(whole.clone(), 1000);
        assert!(
            specs.len() > 1 && specs.iter().all(|s| s.input.len() <= CHANGE_BYTES + 100),
            "{}",
            specs.len()
        );
        let keys: BTreeSet<&str> = specs.iter().map(|s| s.key.as_str()).collect();
        assert_eq!(keys.len(), specs.len());
        let mut back = Change {
            prefix: whole.prefix.clone(),
            set: Published::new(),
            clear: vec![],
            seq: 0,
            event: None,
        };
        for s in &specs {
            let part: Change = serde_json::from_str(&s.input).unwrap();
            back.set.extend(part.set);
            back.clear.extend(part.clear);
        }
        assert_eq!(back, whole);
    }

    #[test_id(t5pm5ay)]
    #[test]
    fn a_line_loses_its_stamp_and_tag_and_nothing_else() {
        assert_eq!(
            unstamped("2026-10-28T05:45:43Z [watch:x] CLEAR: y [z]"),
            "CLEAR: y [z]"
        );
        assert_eq!(
            unstamped("2026-10-28T05:45:43Z testenv over-cap killed"),
            "testenv over-cap killed"
        );
        assert_eq!(unstamped("[persona.ops] the sweep"), "the sweep");
        assert_eq!(unstamped("OVER r: 3"), "OVER r: 3");
    }

    #[test_id(t329bzl)]
    #[test]
    fn conditions_past_the_byte_bound_are_counted_and_the_carry_stays_inside_the_column() {
        let many: Vec<Standing> = (0..2000)
            .map(|i| Standing {
                id: format!("sp-{i}"),
                subject: format!("sp-{i}"),
                line: "é".repeat(2000),
            })
            .collect();
        let mut watch = Watched::default();
        let change = watch.pass("r", many, 1000).expect("a change");
        let carried = serde_json::to_string(&watch).unwrap().len();
        assert!(
            carried < 40_000 && change.input.len() < 40_000,
            "{carried} {}",
            change.input.len()
        );
        let last = watch.held.last().unwrap();
        assert_eq!(
            (last.subject.as_str(), last.line.starts_with("and 19")),
            ("all", true),
            "{last:?}"
        );
        let few = vec![Standing {
            id: "a".into(),
            subject: "r".into(),
            line: "x".into(),
        }];
        assert_eq!(
            bounded(few.clone()),
            few,
            "under the bound nothing is touched"
        );
    }

    #[test_id(tk2kbpc)]
    #[test]
    fn a_condition_takes_its_lines_priority_word_and_p2_without_one() {
        assert_eq!(level("P0 BLIND: the store"), "P0");
        assert_eq!(level("SUSPECT sp-r REWORK P1 WAITING"), "P1");
        assert_eq!(level("CLAIMS sp-a: claimed 4 times"), "P2");
        assert_eq!(level("sp-P0 and P4 are not priority words"), "P2");
    }
}
