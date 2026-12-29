//! The world's message table: what its lifecycle machine and doubles publish, who it reaches and
//! what stays retained. It claims order within one publisher only; across publishers the seed
//! decides.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use lifecycle::bead::{BeadEvent, BeadEventKind, BeadState, LifecycleRow};
use serde_json::{json, Value};
use spira_pub::topics::{bead_state, filter_meets_family, filter_selects, BEAD_STATES};

/// The publisher name of what the lifecycle machine says.
pub const BRIDGE: &str = "lc-serve";

/// The families the world itself publishes; a task's filter meeting none of them hears nothing
/// from it. A double that publishes a family adds it here.
const PUBLISHED: [&str; 4] = [
    BEAD_STATES,
    "bead/+/sessions",
    "bead/+/amendment",
    "rework/+/+",
];

pub fn publishes(filter: &str) -> bool {
    PUBLISHED.iter().any(|f| filter_meets_family(filter, f))
}

/// One message on its way to the subscribers whose filters select its topic. In a run the engine
/// routes it by each task's declared filters; `to` is who the table found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Delivery {
    pub topic: String,
    /// Empty when the publisher cleared the topic.
    pub payload: String,
    pub to: BTreeSet<String>,
    /// The live sessions that heard it.
    pub heard: BTreeSet<String>,
}

pub struct Table {
    subscribers: BTreeMap<String, Vec<String>>,
    /// The filters each live session listens on, by unit.
    sessions: BTreeMap<String, Vec<String>>,
    /// Each topic's value and who published it.
    retained: BTreeMap<String, (String, String)>,
    queued: BTreeMap<String, VecDeque<Delivery>>,
    rng: sim::Rng,
}

impl Default for Table {
    fn default() -> Table {
        Table::new(0)
    }
}

impl Table {
    pub fn new(seed: u64) -> Table {
        Table {
            subscribers: BTreeMap::new(),
            sessions: BTreeMap::new(),
            retained: BTreeMap::new(),
            queued: BTreeMap::new(),
            rng: sim::Rng::new(seed),
        }
    }

    /// Adds `name`'s filters and hands it what is retained under them.
    pub fn subscribe(&mut self, name: &str, filters: &[String]) {
        self.subscribers
            .entry(name.into())
            .or_default()
            .extend_from_slice(filters);
        for (topic, (payload, publisher)) in &self.retained {
            if filters.iter().any(|f| filter_selects(f, topic)) {
                self.queued
                    .entry(publisher.clone())
                    .or_default()
                    .push_back(Delivery {
                        topic: topic.clone(),
                        payload: payload.clone(),
                        to: BTreeSet::from([name.to_string()]),
                        heard: BTreeSet::new(),
                    });
            }
        }
    }

    /// A live session listens on `filters` until it ends.
    pub fn listen(&mut self, unit: &str, filters: &[String]) {
        self.sessions
            .entry(unit.into())
            .or_default()
            .extend_from_slice(filters);
    }

    pub fn hang_up(&mut self, unit: &str) {
        self.sessions.remove(unit);
    }

    pub fn publish(&mut self, publisher: &str, topic: &str, payload: &str, retained: bool) {
        if retained && payload.is_empty() {
            self.retained.remove(topic);
        } else if retained {
            self.retained
                .insert(topic.into(), (payload.into(), publisher.into()));
        }
        let to: BTreeSet<String> = self
            .subscribers
            .iter()
            .filter(|(_, filters)| filters.iter().any(|f| filter_selects(f, topic)))
            .map(|(name, _)| name.clone())
            .collect();
        let heard: BTreeSet<String> = self
            .sessions
            .iter()
            .filter(|(_, filters)| filters.iter().any(|f| filter_selects(f, topic)))
            .map(|(unit, _)| unit.clone())
            .collect();
        if !to.is_empty() || !heard.is_empty() {
            self.queued
                .entry(publisher.into())
                .or_default()
                .push_back(Delivery {
                    topic: topic.into(),
                    payload: payload.into(),
                    to,
                    heard,
                });
        }
    }

    /// Everything not yet delivered: each publisher's in its order, interleaved by the seed.
    pub fn drain(&mut self) -> Vec<Delivery> {
        let mut out = vec![];
        while !self.queued.is_empty() {
            let pick = self.rng.range(0, self.queued.len() as u64 - 1) as usize;
            let Some(publisher) = self.queued.keys().nth(pick).cloned() else {
                break;
            };
            if let Some(q) = self.queued.get_mut(&publisher) {
                out.extend(q.pop_front());
                if q.is_empty() {
                    self.queued.remove(&publisher);
                }
            }
        }
        out
    }

    fn say(&mut self, topic: &str, payload: Value, retained: bool) {
        self.publish(BRIDGE, topic, &payload.to_string(), retained);
    }

    /// What the store bridge (`spira-lc/src/control/bridge.rs`) says of the applied event that
    /// moved `before` to `after`, a bead of `repo`.
    pub fn committed(
        &mut self,
        repo: &str,
        before: &LifecycleRow,
        ev: &BeadEvent,
        after: &LifecycleRow,
    ) {
        let id = &after.bead_id;
        let (from, to) = (before.state.as_str(), after.state.as_str());
        if from != to {
            let state = json!({ "state": to, "from": from, "actor": ev.actor, "at": ev.at });
            self.say(&bead_state(id), state, true);
        }
        let event = match serde_json::to_value(&ev.kind).unwrap_or_default() {
            Value::String(s) => s,
            Value::Object(m) => m.keys().next().cloned().unwrap_or_default(),
            _ => String::new(),
        };
        if after.state == BeadState::Rework
            && (before.state != BeadState::Rework || event == "RejudgeRed")
        {
            let entry = json!({ "from": from, "event": event, "reason": after.reason, "actor": ev.actor, "tip": after.tip, "at": ev.at });
            let topic = format!("rework/{}/{id}", spira_pub::segment(repo));
            self.say(&topic, entry, false);
        }
        if matches!(ev.kind, BeadEventKind::Claim { .. }) {
            let sessions =
                json!({ "sessions": after.builder_claims, "holder": after.holder, "at": ev.at });
            self.say(&format!("bead/{id}/sessions"), sessions, true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filters(f: &str) -> Vec<String> {
        vec![f.to_string()]
    }

    fn said(sent: &[Delivery]) -> Vec<(&str, &str)> {
        sent.iter()
            .map(|d| (d.topic.as_str(), d.payload.as_str()))
            .collect()
    }

    #[test_id(twogdk9)]
    #[test]
    fn a_later_subscriber_is_handed_what_is_retained_until_it_is_cleared_and_chatter_is_not_kept() {
        let mut t = Table::new(1);
        t.subscribe("early", &filters("a/#"));
        t.publish("p", "a/kept", "1", true);
        t.publish("p", "a/once", "2", false);
        assert_eq!(said(&t.drain()), [("a/kept", "1"), ("a/once", "2")]);
        assert_eq!(t.drain(), []);

        t.subscribe("late", &filters("a/+"));
        let sent = t.drain();
        assert_eq!(said(&sent), [("a/kept", "1")]);
        assert_eq!(sent[0].to, BTreeSet::from(["late".to_string()]));

        t.publish("p", "a/kept", "", true);
        assert_eq!(said(&t.drain()), [("a/kept", "")]);
        t.subscribe("later", &filters("a/+"));
        assert_eq!(t.drain(), []);
    }

    #[test_id(tse5nh1)]
    #[test]
    fn a_live_session_hears_what_matches_its_filters_until_it_hangs_up_and_no_task_is_named_for_it()
    {
        let mut t = Table::new(1);
        t.listen("u1", &filters("bead/sp-a/amendment"));
        t.publish("p", "bead/sp-a/amendment", "{}", false);
        t.publish("p", "bead/sp-b/amendment", "{}", false);
        let sent = t.drain();
        assert_eq!(said(&sent), [("bead/sp-a/amendment", "{}")]);
        assert_eq!(sent[0].heard, BTreeSet::from(["u1".to_string()]));
        assert_eq!(sent[0].to, BTreeSet::new());
        t.hang_up("u1");
        t.publish("p", "bead/sp-a/amendment", "{}", false);
        assert_eq!(t.drain(), []);
    }

    fn interleaved(seed: u64) -> Vec<String> {
        let mut t = Table::new(seed);
        t.subscribe("s", &filters("#"));
        for n in 0..4 {
            for publisher in ["p", "q"] {
                t.publish(publisher, publisher, &n.to_string(), false);
            }
        }
        t.drain()
            .into_iter()
            .map(|d| d.topic + &d.payload)
            .collect()
    }

    #[test_id(tub2or9)]
    #[test]
    fn one_publishers_messages_keep_their_order_and_the_seed_orders_the_publishers() {
        let mut orders = BTreeSet::new();
        for seed in 0..8 {
            let order = interleaved(seed);
            for publisher in ['p', 'q'] {
                let of: Vec<&str> = order
                    .iter()
                    .filter(|m| m.starts_with(publisher))
                    .map(|m| &m[1..])
                    .collect();
                assert_eq!(of, ["0", "1", "2", "3"], "seed {seed}: {order:?}");
            }
            assert_eq!(order, interleaved(seed), "seed {seed}");
            orders.insert(order);
        }
        assert!(orders.len() > 1, "{orders:?}");
    }

    fn step(t: &mut Table, row: &mut LifecycleRow, kind: BeadEventKind) {
        let ev = BeadEvent {
            expect: row.state,
            version: row.version,
            kind,
            actor: "w".into(),
            at: Some(5),
        };
        let out = lifecycle::bead::apply(row, &ev);
        assert!(out.applied, "{:?}", out.refusal);
        t.committed("home", row, &ev, &out.row);
        *row = out.row;
    }

    #[test_id(tct9j98)]
    #[test]
    fn a_claim_says_state_and_sessions_retained_and_an_entry_into_rework_is_said_once() {
        let mut t = Table::new(1);
        t.subscribe("s", &filters("#"));
        let mut row = LifecycleRow::filed("sp-a");
        step(
            &mut t,
            &mut row,
            BeadEventKind::Claim {
                holder: "h".into(),
                lease_until: 600,
                stack: Default::default(),
                stack_depth: 0,
                stack_max_depth: 0,
                persona: Some("builder".into()),
                directed: None,
                account: None,
                launch: None,
            },
        );
        assert_eq!(
            said(&t.drain()),
            [
                (
                    "bead/sp-a/state",
                    r#"{"state":"WORKING","from":"READY","actor":"w","at":5}"#
                ),
                (
                    "bead/sp-a/sessions",
                    r#"{"sessions":1,"holder":"h","at":5}"#
                ),
            ]
        );
        let tip = crate::loopworld::tip_of("sp-a", 0);
        step(&mut t, &mut row, BeadEventKind::Submit { tip: tip.clone() });
        step(
            &mut t,
            &mut row,
            BeadEventKind::GateRed {
                tip,
                reason: lifecycle::reason::GateRedReason::SuitesFailed,
                step: None,
                message: None,
                deny: Some("d1".into()),
                run_started: None,
            },
        );
        let sent = t.drain();
        let reworks: Vec<&Delivery> = sent
            .iter()
            .filter(|d| d.topic == "rework/home/sp-a")
            .collect();
        assert_eq!(reworks.len(), 1, "{sent:?}");
        assert!(
            reworks[0].payload.contains(r#""event":"GateRed""#),
            "{reworks:?}"
        );
        step(
            &mut t,
            &mut row,
            BeadEventKind::Hold {
                kind: lifecycle::bead::HoldKind::Manual,
                cause: lifecycle::reason::HoldCause::ManualHold,
                detail: Some("lifted by the test".into()),
            },
        );
        assert_eq!(t.drain(), []);
        step(
            &mut t,
            &mut row,
            BeadEventKind::RejudgeRed {
                tip: crate::loopworld::tip_of("sp-a", 0),
                reason: lifecycle::reason::GateRedReason::SuitesFailed,
                step: None,
                message: None,
                deny: Some("d2".into()),
            },
        );
        let again: Vec<String> = t.drain().into_iter().map(|d| d.topic).collect();
        assert_eq!(again, ["rework/home/sp-a"]);
        t.subscribe("late", &filters("rework/#"));
        assert_eq!(t.drain(), []);
    }
}
