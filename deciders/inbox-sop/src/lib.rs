//! SOP MATCH: the candidates a watcher half offers are tried against the SOPs by the watcher
//! program, and the verdict for each goes back to the half that offered.

use decider::{Ask, Asked, Decider, Decision, Effect, Event, Input, Outcome, Request, Values};
use serde::{Deserialize, Serialize};
use watcher_pure::facts::{Offer, Tried, Verdicts, DEADLINE_MS, OFFER_TAG, SOP_MATCH};

pub const NAME: &str = watcher_pure::facts::SOP_DECIDER;

#[derive(Clone, Copy, Debug, Default)]
pub struct Decide;

/// Nothing is carried: the run counts of a SOP are the watcher program's own files.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Carry {}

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

impl Decide {
    fn matching(&self, offer: &Offer, now_ms: u64) -> Vec<Effect> {
        if offer.candidates.is_empty() {
            return vec![];
        }
        vec![Effect::Request(Request {
            name: SOP_MATCH.into(),
            key: format!("{NAME}:{}:{}", offer.from.decider(), now_ms / 1000),
            input: serde_json::to_string(offer).unwrap_or_default(),
            deadline_ms: DEADLINE_MS,
        })]
    }

    fn verdicts(&self, asked: &Asked, body: &str) -> Vec<Effect> {
        let Ok(offer) = serde_json::from_str::<Offer>(&asked.input) else {
            return vec![];
        };
        let tried: Vec<Tried> = serde_json::from_str(body).unwrap_or_default();
        vec![Effect::Emit {
            stream: offer.from.stream(),
            tag: offer.from.verdicts_tag(),
            body: serde_json::to_string(&Verdicts { offer, tried }).unwrap_or_default(),
        }]
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = ();

    const HEARS: &'static [&'static str] = &[OFFER_TAG];

    fn configure(_: &Values) -> Result<(), String> {
        Ok(())
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, Carry, ()>) -> Decision<Carry> {
        let effects = match input.event {
            Event::Heard { tag, body } if tag == OFFER_TAG => serde_json::from_str::<Offer>(body)
                .map(|offer| self.matching(&offer, input.now_ms))
                .unwrap_or_default(),
            Event::Answered {
                asked,
                outcome: Outcome::Succeeded(body),
            } if asked.name == SOP_MATCH => self.verdicts(asked, body),
            _ => vec![],
        };
        Decision {
            effects,
            carry: input.carried.clone(),
            next_wake_ms: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use decider::Facts;
    use watcher_pure::facts::{AskKind, Candidate};

    use super::*;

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

    fn turn(event: &Event, now_ms: u64) -> Decision<Carry> {
        Decide.decide(&Input {
            event,
            now_ms,
            facts: Ok(&Facts::default()),
            delivered: &[],
            carried: &Carry::default(),
            config: &(),
        })
    }

    fn heard(offer: &Offer) -> Event {
        Event::Heard {
            tag: OFFER_TAG.into(),
            body: serde_json::to_string(offer).unwrap(),
        }
    }

    fn answered(offer: &Offer, outcome: Outcome) -> Event {
        Event::Answered {
            asked: Asked {
                name: SOP_MATCH.into(),
                input: serde_json::to_string(offer).unwrap(),
            },
            outcome,
        }
    }

    #[test_id(t4yujv8)]
    #[test]
    fn an_offer_is_sent_to_the_watcher_program_whole_and_once_for_the_second() {
        let o = offer(AskKind::Backlog);
        let d = turn(&heard(&o), 5_500);
        let [Effect::Request(r)] = &d.effects[..] else {
            panic!("one request: {:?}", d.effects);
        };
        assert_eq!(r.name, "source-watchers.sop_match");
        assert_eq!(r.key, "inbox-sop:inbox-backlog:5");
        assert_eq!(serde_json::from_str::<Offer>(&r.input).unwrap(), o);
        assert_eq!(r.deadline_ms, DEADLINE_MS);
    }

    #[test_id(tfp6xf6)]
    #[test]
    fn an_offer_with_no_candidate_asks_nothing() {
        let d = turn(&heard(&Offer { from: AskKind::Health, candidates: vec![] }), 1);
        assert!(d.effects.is_empty());
    }

    #[test_id(t602t2q)]
    #[test]
    fn the_verdicts_go_back_to_the_half_that_offered_with_its_offer() {
        for from in [AskKind::Backlog, AskKind::Health] {
            let o = offer(from);
            let tried = vec![Tried { handled: true, note: None }];
            let d = turn(
                &answered(&o, Outcome::Succeeded(serde_json::to_string(&tried).unwrap())),
                9,
            );
            let [Effect::Emit { stream, tag, body }] = &d.effects[..] else {
                panic!("one hand-back: {:?}", d.effects);
            };
            assert_eq!((stream.clone(), tag.clone()), (from.stream(), from.verdicts_tag()));
            let back: Verdicts = serde_json::from_str(body).unwrap();
            assert_eq!((back.offer, back.tried), (o, tried));
        }
    }

    #[test_id(t71ui36)]
    #[test]
    fn an_answer_that_is_not_a_list_of_verdicts_goes_back_as_none_so_every_candidate_escalates() {
        let o = offer(AskKind::Backlog);
        let d = turn(&answered(&o, Outcome::Succeeded("garbage".into())), 9);
        let [Effect::Emit { body, .. }] = &d.effects[..] else {
            panic!("one hand-back");
        };
        assert!(serde_json::from_str::<Verdicts>(body).unwrap().tried.is_empty());
    }

    #[test_id(t211l6r)]
    #[test]
    fn a_match_that_failed_or_was_lost_hands_nothing_back_so_the_half_offers_again_next_pass() {
        let o = offer(AskKind::Health);
        for outcome in [
            Outcome::Failed("source-watchers exited".into()),
            Outcome::TimedOut { lost_at_restart: true },
        ] {
            assert!(turn(&answered(&o, outcome), 9).effects.is_empty());
        }
    }
}
