//! SOP MATCH: the candidates a watcher half offers are tried against the SOPs by the watcher
//! program, and the verdict for each goes back to the half that offered. An attempt can run for
//! minutes, so it is started by one message and its ending read by later ones.

use std::collections::BTreeMap;

use decider::{Ask, Asked, Decider, Decision, Effect, Event, Input, Outcome, Request, Row, Values};
use serde::{Deserialize, Serialize};
use watcher_pure::facts::{
    Attempt, Offer, Started, Verdicts, DEADLINE_MS, OFFER_TAG, SOP_MATCH, SOP_RESULT,
};

pub const NAME: &str = watcher_pure::facts::SOP_DECIDER;
/// How often the program is asked how an attempt in flight stands.
const POLL_MS: u64 = 10_000;
/// An attempt not heard from in this long is given up on: a half offers again at its next pass.
const ABANDON_MS: u64 = 3_600_000;

#[derive(Clone, Copy, Debug, Default)]
pub struct Decide;

/// An attempt the program was told to start, and for whom.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Waiting {
    pub id: u64,
    pub since_ms: u64,
    pub offer: Offer,
}

/// Carried between turns: the attempt in flight for each half, by the half's decider.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub waiting: BTreeMap<String, Waiting>,
}

/// The event that hands `offer` to the SOP match.
pub fn offered(offer: &Offer) -> Effect {
    Effect::Emit {
        stream: format!("watch.{NAME}"),
        tag: OFFER_TAG.into(),
        body: serde_json::to_string(offer).unwrap_or_default(),
    }
}

/// The request for the operator's question `ask` is, keyed so a repeat of it is one ask.
pub fn asking(ask: &watcher_pure::facts::Ask) -> Effect {
    Effect::Request(Request {
        name: watcher_pure::facts::ASK.into(),
        key: watcher_pure::ask::ask_key(ask),
        input: serde_json::to_string(ask).unwrap_or_default(),
        deadline_ms: DEADLINE_MS,
    })
}

/// The ask a request of [`asking`] made, from the request as the answer names it.
pub fn asked_of(asked: &Asked) -> Option<watcher_pure::facts::Ask> {
    (asked.name == watcher_pure::facts::ASK)
        .then(|| serde_json::from_str(&asked.input).ok())
        .flatten()
}

fn read(id: u64) -> Effect {
    Effect::Probe(Request {
        name: SOP_RESULT.into(),
        key: String::new(),
        input: id.to_string(),
        deadline_ms: DEADLINE_MS,
    })
}

impl Decide {
    fn start(&self, carried: &Carry, offer: &Offer, now_ms: u64) -> Vec<Effect> {
        let from = offer.from.decider();
        let in_flight = carried
            .waiting
            .get(from)
            .is_some_and(|w| now_ms.saturating_sub(w.since_ms) < ABANDON_MS);
        if offer.candidates.is_empty() || in_flight {
            return vec![];
        }
        vec![Effect::Request(Request {
            name: SOP_MATCH.into(),
            key: format!("{NAME}:{from}:{}", now_ms / 1000),
            input: serde_json::to_string(offer).unwrap_or_default(),
            deadline_ms: DEADLINE_MS,
        })]
    }

    fn started(&self, input: &Input<'_, Carry, ()>, asked: &Asked, body: &str) -> Decision<Carry> {
        let mut carry = input.carried.clone();
        let (Ok(started), Ok(offer)) = (
            serde_json::from_str::<Started>(body),
            serde_json::from_str::<Offer>(&asked.input),
        ) else {
            return self.unchanged(input, vec![], None);
        };
        // Ids are unique only within one program's life, so another half's attempt under this id is from one that exited.
        carry.waiting.retain(|_, w| w.id != started.id);
        carry.waiting.insert(
            offer.from.decider().to_string(),
            Waiting {
                id: started.id,
                since_ms: input.now_ms,
                offer,
            },
        );
        self.unchanged_with(carry, vec![], Some(input.now_ms + POLL_MS))
    }

    fn ended(&self, input: &Input<'_, Carry, ()>, asked: &Asked, body: &str) -> Decision<Carry> {
        let mut carry = input.carried.clone();
        let Ok(id) = asked.input.parse::<u64>() else {
            return self.unchanged(input, vec![], None);
        };
        let Some(who) = carry
            .waiting
            .iter()
            .find(|(_, w)| w.id == id)
            .map(|(who, _)| who.clone())
        else {
            return self.unchanged(input, vec![], None);
        };
        match serde_json::from_str::<Attempt>(body) {
            Ok(Attempt::Done(tried)) => {
                let w = carry.waiting.remove(&who).expect("found above");
                let hand_back = Effect::Emit {
                    stream: w.offer.from.stream(),
                    tag: w.offer.from.verdicts_tag(),
                    body: serde_json::to_string(&Verdicts {
                        offer: w.offer,
                        tried,
                    })
                    .unwrap_or_default(),
                };
                self.unchanged_with(carry, vec![hand_back], None)
            }
            Ok(Attempt::Unknown) => {
                carry.waiting.remove(&who);
                self.unchanged_with(carry, vec![], None)
            }
            Ok(Attempt::Pending) | Err(_) => self.unchanged(input, vec![], None),
        }
    }

    fn unchanged(
        &self,
        input: &Input<'_, Carry, ()>,
        effects: Vec<Effect>,
        next_wake_ms: Option<u64>,
    ) -> Decision<Carry> {
        self.unchanged_with(input.carried.clone(), effects, next_wake_ms)
    }

    fn unchanged_with(
        &self,
        carry: Carry,
        effects: Vec<Effect>,
        next_wake_ms: Option<u64>,
    ) -> Decision<Carry> {
        Decision {
            effects,
            carry,
            next_wake_ms,
        }
    }

    /// Asks how every attempt in flight stands, and gives up on one that has not ended in an hour.
    fn polling(&self, input: &Input<'_, Carry, ()>) -> Decision<Carry> {
        let mut carry = input.carried.clone();
        carry
            .waiting
            .retain(|_, w| input.now_ms.saturating_sub(w.since_ms) < ABANDON_MS);
        let effects = carry.waiting.values().map(|w| read(w.id)).collect();
        let next = (!carry.waiting.is_empty()).then_some(input.now_ms + POLL_MS);
        self.unchanged_with(carry, effects, next)
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = ();

    const ROWS: &'static [Row] = &[Row::Map("waiting")];
    const HEARS: &'static [&'static str] = &[OFFER_TAG];

    fn configure(_: &Values) -> Result<(), String> {
        Ok(())
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, Carry, ()>) -> Decision<Carry> {
        match input.event {
            Event::Woke => self.polling(input),
            Event::Heard { tag, body } if tag == OFFER_TAG => {
                let effects = serde_json::from_str::<Offer>(body)
                    .map(|offer| self.start(input.carried, &offer, input.now_ms))
                    .unwrap_or_default();
                self.unchanged(input, effects, None)
            }
            Event::Answered {
                asked,
                outcome: Outcome::Succeeded(body),
            } if asked.name == SOP_MATCH => self.started(input, asked, body),
            Event::Answered {
                asked,
                outcome: Outcome::Succeeded(body),
            } if asked.name == SOP_RESULT => self.ended(input, asked, body),
            Event::Answered { asked, .. } if asked.name == SOP_RESULT => {
                self.unchanged(input, vec![], None)
            }
            Event::Heard { .. } | Event::Answered { .. } => self.unchanged(input, vec![], None),
        }
    }
}

#[cfg(test)]
mod tests {
    use decider::Facts;
    use watcher_pure::facts::{AskKind, Candidate, Tried};

    use super::*;

    const NOW_MS: u64 = 5_500_000;

    fn offer(from: AskKind) -> Offer {
        Offer {
            from,
            candidates: vec![Candidate {
                kind: from,
                row: "a".into(),
                key: "a|1|x\n".into(),
                payload: "p".into(),
                evidence: "\na — e\n".into(),
            }],
        }
    }

    fn turn(event: &Event, carried: &Carry, now_ms: u64) -> Decision<Carry> {
        Decide.decide(&Input {
            event,
            now_ms,
            facts: Ok(&Facts::default()),
            delivered: &[],
            carried,
            config: &(),
        })
    }

    fn heard(offer: &Offer) -> Event {
        Event::Heard {
            tag: OFFER_TAG.into(),
            body: serde_json::to_string(offer).unwrap(),
        }
    }

    fn started(offer: &Offer, id: u64) -> Event {
        Event::Answered {
            asked: Asked {
                name: SOP_MATCH.into(),
                input: serde_json::to_string(offer).unwrap(),
            },
            outcome: Outcome::Succeeded(serde_json::to_string(&Started { id }).unwrap()),
        }
    }

    fn read_of(id: u64, outcome: Outcome) -> Event {
        Event::Answered {
            asked: Asked {
                name: SOP_RESULT.into(),
                input: id.to_string(),
            },
            outcome,
        }
    }

    fn says(attempt: &Attempt) -> Outcome {
        Outcome::Succeeded(serde_json::to_string(attempt).unwrap())
    }

    fn waiting(offer: &Offer, id: u64, since_ms: u64) -> Carry {
        Carry {
            waiting: [(
                offer.from.decider().to_string(),
                Waiting {
                    id,
                    since_ms,
                    offer: offer.clone(),
                },
            )]
            .into(),
        }
    }

    #[test_id(ta09wae)]
    #[test]
    fn an_offer_starts_the_attempt_with_one_message_the_program_answers_at_once() {
        let o = offer(AskKind::Backlog);
        let d = turn(&heard(&o), &Carry::default(), NOW_MS);
        let [Effect::Request(r)] = &d.effects[..] else {
            panic!("one request: {:?}", d.effects);
        };
        assert_eq!(r.name, "source-watchers.sop_match");
        assert_eq!(r.key, "inbox-sop:inbox-backlog:5500");
        assert_eq!(serde_json::from_str::<Offer>(&r.input).unwrap(), o);
        assert_eq!(r.deadline_ms, DEADLINE_MS);
    }

    #[test_id(t9gxdjj)]
    #[test]
    fn an_offer_with_no_candidate_or_from_a_half_already_waiting_starts_nothing() {
        let none = Offer {
            from: AskKind::Health,
            candidates: vec![],
        };
        assert!(turn(&heard(&none), &Carry::default(), NOW_MS).effects.is_empty());
        let o = offer(AskKind::Backlog);
        let in_flight = waiting(&o, 3, NOW_MS - 1_000);
        assert!(turn(&heard(&o), &in_flight, NOW_MS).effects.is_empty());
        let other = offer(AskKind::Health);
        assert_eq!(turn(&heard(&other), &in_flight, NOW_MS).effects.len(), 1);
    }

    #[test_id(t7gkc80)]
    #[test]
    fn an_attempt_the_program_has_started_is_carried_and_read_again_in_a_few_seconds() {
        let o = offer(AskKind::Backlog);
        let d = turn(&started(&o, 4), &Carry::default(), NOW_MS);
        assert_eq!(d.carry, waiting(&o, 4, NOW_MS));
        assert!(d.effects.is_empty());
        assert_eq!(d.next_wake_ms, Some(NOW_MS + POLL_MS));
    }

    #[test_id(tpj7yj2)]
    #[test]
    fn a_wake_reads_each_attempt_in_flight_and_goes_quiet_when_there_is_none() {
        let o = offer(AskKind::Health);
        let d = turn(&Event::Woke, &waiting(&o, 7, NOW_MS - 20_000), NOW_MS);
        let [Effect::Probe(r)] = &d.effects[..] else {
            panic!("one read: {:?}", d.effects);
        };
        assert_eq!((r.name.as_str(), r.input.as_str()), ("source-watchers.sop_result", "7"));
        assert_eq!(d.next_wake_ms, Some(NOW_MS + POLL_MS));
        let idle = turn(&Event::Woke, &Carry::default(), NOW_MS);
        assert!(idle.effects.is_empty() && idle.next_wake_ms.is_none());
    }

    #[test_id(to5hx3g)]
    #[test]
    fn an_attempt_that_is_still_running_is_neither_handed_back_nor_dropped() {
        let o = offer(AskKind::Backlog);
        let carried = waiting(&o, 4, NOW_MS - 30_000);
        let d = turn(&read_of(4, says(&Attempt::Pending)), &carried, NOW_MS);
        assert!(d.effects.is_empty());
        assert_eq!(d.carry, carried);
    }

    #[test_id(tmw9i33)]
    #[test]
    fn the_verdicts_of_an_attempt_that_ended_go_back_to_the_half_that_offered_with_its_offer() {
        for from in [AskKind::Backlog, AskKind::Health] {
            let o = offer(from);
            let tried = vec![Tried {
                handled: true,
                note: None,
            }];
            let d = turn(
                &read_of(4, says(&Attempt::Done(tried.clone()))),
                &waiting(&o, 4, NOW_MS - 60_000),
                NOW_MS,
            );
            let [Effect::Emit { stream, tag, body }] = &d.effects[..] else {
                panic!("one hand-back: {:?}", d.effects);
            };
            assert_eq!((stream.clone(), tag.clone()), (from.stream(), from.verdicts_tag()));
            let back: Verdicts = serde_json::from_str(body).unwrap();
            assert_eq!((back.offer, back.tried), (o, tried));
            assert!(d.carry.waiting.is_empty());
        }
    }

    #[test_id(tjpzg4v)]
    #[test]
    fn an_id_a_restarted_program_hands_out_again_drops_the_other_halfs_stale_attempt() {
        let stale = offer(AskKind::Backlog);
        let fresh = offer(AskKind::Health);
        let d = turn(&started(&fresh, 1), &waiting(&stale, 1, NOW_MS - 60_000), NOW_MS);
        assert_eq!(d.carry, waiting(&fresh, 1, NOW_MS));
        let tried = vec![Tried {
            handled: false,
            note: None,
        }];
        let back = turn(&read_of(1, says(&Attempt::Done(tried))), &d.carry, NOW_MS);
        let [Effect::Emit { stream, .. }] = &back.effects[..] else {
            panic!("one hand-back: {:?}", back.effects);
        };
        assert_eq!(*stream, AskKind::Health.stream());
    }

    #[test_id(tu2jgty)]
    #[test]
    fn an_attempt_the_program_no_longer_knows_is_dropped_and_hands_nothing_back() {
        let o = offer(AskKind::Backlog);
        let d = turn(
            &read_of(4, says(&Attempt::Unknown)),
            &waiting(&o, 4, NOW_MS - 60_000),
            NOW_MS,
        );
        assert!(d.effects.is_empty() && d.carry.waiting.is_empty());
    }

    #[test_id(taiqd8u)]
    #[test]
    fn a_read_the_program_did_not_answer_keeps_the_attempt_for_the_next_wake() {
        let o = offer(AskKind::Backlog);
        let carried = waiting(&o, 4, NOW_MS - 60_000);
        for outcome in [
            Outcome::Failed("source-watchers exited".into()),
            Outcome::TimedOut {
                lost_at_restart: true,
            },
        ] {
            let d = turn(&read_of(4, outcome), &carried, NOW_MS);
            assert!(d.effects.is_empty());
            assert_eq!(d.carry, carried);
        }
    }

    #[test_id(ttt0hal)]
    #[test]
    fn a_start_that_failed_hands_nothing_back_so_the_half_offers_again_next_pass() {
        let o = offer(AskKind::Health);
        for outcome in [
            Outcome::Failed("source-watchers exited".into()),
            Outcome::TimedOut {
                lost_at_restart: true,
            },
        ] {
            let d = turn(
                &Event::Answered {
                    asked: Asked {
                        name: SOP_MATCH.into(),
                        input: serde_json::to_string(&o).unwrap(),
                    },
                    outcome,
                },
                &Carry::default(),
                NOW_MS,
            );
            assert!(d.effects.is_empty() && d.carry.waiting.is_empty());
        }
    }

    #[test_id(tm7wkfk)]
    #[test]
    fn an_attempt_never_heard_from_in_an_hour_is_given_up_and_the_half_may_offer_again() {
        let o = offer(AskKind::Backlog);
        let stale = waiting(&o, 4, NOW_MS - ABANDON_MS);
        let woke = turn(&Event::Woke, &stale, NOW_MS);
        assert!(woke.carry.waiting.is_empty() && woke.effects.is_empty());
        assert_eq!(turn(&heard(&o), &stale, NOW_MS).effects.len(), 1);
    }
}
