//! MAIL CHECK: the reader mailboxes are checked when what the source saw of them moved since the
//! last successful check, or a mailbox's unread age came due after it. The check mails the
//! operator itself; a check that failed is asked again at the next look.

use decider::{Ask, Decider, Decision, Effect, Event, Input, Outcome, Request, Row, Values};
use serde::{Deserialize, Serialize};
use watcher_pure::facts::{MailCheck, MailFacts, MailInputs, CADENCE_MS, DEADLINE_MS, MAIL, MAIL_CHECK};

pub const NAME: &str = watcher_pure::facts::MAIL_DECIDER;

#[derive(Clone, Copy, Debug, Default)]
pub struct Decide;

/// Carried between turns: what the last successful check saw, and when it was asked.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub checked: Option<MailCheck>,
}

/// The check, when the inputs moved since the last successful one or a due time passed after it.
/// With no inputs (the check's configuration did not resolve) it is asked, and says why.
fn check(checked: Option<&MailCheck>, inputs: Option<&MailInputs>, now: u64) -> Option<Request> {
    let Some(mail) = inputs else {
        return Some(Request {
            name: MAIL_CHECK.into(),
            key: String::new(),
            input: String::new(),
            deadline_ms: DEADLINE_MS,
        });
    };
    let unasked = |c: &MailCheck| {
        c.fingerprint != mail.fingerprint || mail.due.iter().any(|&d| c.at < d && d <= now)
    };
    if !checked.is_none_or(unasked) {
        return None;
    }
    let passed = mail.due.iter().rev().find(|&&d| d <= now).copied().unwrap_or(0);
    Some(Request {
        name: MAIL_CHECK.into(),
        key: format!("inbox.notify:mailhealth:{}:{passed}", mail.fingerprint),
        input: serde_json::to_string(&MailCheck {
            fingerprint: mail.fingerprint.clone(),
            at: now,
        })
        .unwrap_or_default(),
        deadline_ms: DEADLINE_MS,
    })
}

/// The first moment after `now_ms` a mailbox's unread age comes due, epoch milliseconds.
fn due(inputs: Option<&MailInputs>, now_ms: u64) -> Option<u64> {
    inputs?
        .due
        .iter()
        .map(|t| t.saturating_mul(1000))
        .find(|t| *t > now_ms)
}

impl Decide {
    fn on_mail(&self, input: &Input<'_, Carry, ()>, body: &str) -> Decision<Carry> {
        let Ok(MailFacts { inputs }) = serde_json::from_str(body) else {
            return Decision {
                effects: vec![],
                carry: input.carried.clone(),
                next_wake_ms: None,
            };
        };
        let cadence = input.now_ms + CADENCE_MS;
        Decision {
            effects: check(input.carried.checked.as_ref(), inputs.as_ref(), input.now_ms / 1000)
                .map(Effect::Probe)
                .into_iter()
                .collect(),
            carry: input.carried.clone(),
            next_wake_ms: Some(due(inputs.as_ref(), input.now_ms).map_or(cadence, |d| d.min(cadence))),
        }
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = ();

    const ROWS: &'static [Row] = &[Row::Field("checked")];

    fn min_gap_ms(_: &()) -> u64 {
        CADENCE_MS
    }

    fn configure(_: &Values) -> Result<(), String> {
        Ok(())
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, Carry, ()>) -> Decision<Carry> {
        let unchanged = |effects: Vec<Effect>, next_wake_ms| Decision {
            effects,
            carry: input.carried.clone(),
            next_wake_ms,
        };
        match input.event {
            Event::Woke => unchanged(
                vec![Effect::Probe(Request {
                    name: MAIL.into(),
                    key: String::new(),
                    input: String::new(),
                    deadline_ms: DEADLINE_MS,
                })],
                Some(input.now_ms + CADENCE_MS),
            ),
            Event::Answered {
                asked,
                outcome: Outcome::Succeeded(body),
            } if asked.name == MAIL => self.on_mail(input, body),
            Event::Answered {
                asked,
                outcome: Outcome::Succeeded(_),
            } if asked.name == MAIL_CHECK => Decision {
                effects: vec![],
                carry: Carry {
                    checked: serde_json::from_str(&asked.input)
                        .ok()
                        .or_else(|| input.carried.checked.clone()),
                },
                next_wake_ms: None,
            },
            Event::Heard { .. } | Event::Answered { .. } => unchanged(vec![], None),
        }
    }
}

#[cfg(test)]
mod tests {
    use decider::{Asked, Facts};

    use super::*;

    const NOW_S: u64 = 1_000_000;

    fn mail(fingerprint: &str, due: &[u64]) -> String {
        serde_json::to_string(&MailFacts {
            inputs: Some(MailInputs {
                fingerprint: fingerprint.into(),
                due: due.to_vec(),
            }),
        })
        .unwrap()
    }

    fn turn(event: &Event, carried: &Carry, now_s: u64) -> Decision<Carry> {
        Decide.decide(&Input {
            event,
            now_ms: now_s * 1000,
            facts: Ok(&Facts::default()),
            delivered: &[],
            carried,
            config: &(),
        })
    }

    fn seen(body: String) -> Event {
        Event::Answered {
            asked: Asked {
                name: MAIL.into(),
                input: String::new(),
            },
            outcome: Outcome::Succeeded(body),
        }
    }

    fn checks(d: &Decision<Carry>) -> Vec<Request> {
        d.effects
            .iter()
            .filter_map(|e| match e {
                Effect::Probe(r) if r.name == MAIL_CHECK => Some(r.clone()),
                _ => None,
            })
            .collect()
    }

    fn done(request: &Request, outcome: Outcome) -> Event {
        Event::Answered {
            asked: Asked {
                name: request.name.clone(),
                input: request.input.clone(),
            },
            outcome,
        }
    }

    #[test_id(t9wvn0g)]
    #[test]
    fn a_wake_asks_the_source_for_the_mail_inputs_and_arms_the_next_look_a_cadence_ahead() {
        let d = turn(&Event::Woke, &Carry::default(), NOW_S);
        let [Effect::Probe(r)] = &d.effects[..] else {
            panic!("one read: {:?}", d.effects);
        };
        assert_eq!(r.name, "source-watchers.mail");
        assert_eq!(d.next_wake_ms, Some(NOW_S * 1000 + CADENCE_MS));
    }

    #[test_id(tghd0oi)]
    #[test]
    fn inputs_never_checked_are_checked_with_what_was_seen_and_when() {
        let d = turn(&seen(mail("f1", &[])), &Carry::default(), NOW_S);
        let [r] = &checks(&d)[..] else {
            panic!("one check: {:?}", d.effects);
        };
        let asked: MailCheck = serde_json::from_str(&r.input).unwrap();
        assert_eq!((asked.fingerprint.as_str(), asked.at), ("f1", NOW_S));
        assert_eq!(r.key, "inbox.notify:mailhealth:f1:0");
    }

    #[test_id(t9ks92e)]
    #[test]
    fn a_check_that_succeeded_is_not_asked_again_while_the_inputs_stand() {
        let d = turn(&seen(mail("f1", &[])), &Carry::default(), NOW_S);
        let r = &checks(&d)[0];
        let kept = turn(&done(r, Outcome::Succeeded("0".into())), &Carry::default(), NOW_S);
        assert_eq!(kept.carry.checked.as_ref().map(|c| c.at), Some(NOW_S));
        assert!(checks(&turn(&seen(mail("f1", &[])), &kept.carry, NOW_S + 300)).is_empty());
        assert_eq!(checks(&turn(&seen(mail("f2", &[])), &kept.carry, NOW_S + 300)).len(), 1);
    }

    #[test_id(twjwgjs)]
    #[test]
    fn a_due_time_that_passed_after_the_last_check_asks_again_and_one_not_yet_passed_wakes_the_row() {
        let carried = Carry {
            checked: Some(MailCheck { fingerprint: "f1".into(), at: NOW_S }),
        };
        let passed = turn(&seen(mail("f1", &[NOW_S + 100])), &carried, NOW_S + 200);
        let [r] = &checks(&passed)[..] else {
            panic!("one check");
        };
        assert_eq!(r.key, format!("inbox.notify:mailhealth:f1:{}", NOW_S + 100));
        let coming = turn(&seen(mail("f1", &[NOW_S + 100])), &carried, NOW_S + 10);
        assert!(checks(&coming).is_empty());
        assert_eq!(coming.next_wake_ms, Some((NOW_S + 100) * 1000));
    }

    #[test_id(tb6pqc0)]
    #[test]
    fn a_failed_check_leaves_the_carry_so_the_next_look_asks_again() {
        let d = turn(&seen(mail("f1", &[])), &Carry::default(), NOW_S);
        let r = &checks(&d)[0];
        for outcome in [
            Outcome::Failed("watchd: mail-health could not check".into()),
            Outcome::TimedOut { lost_at_restart: true },
        ] {
            let failed = turn(&done(r, outcome), &Carry::default(), NOW_S);
            assert_eq!(failed.carry, Carry::default());
            assert_eq!(checks(&turn(&seen(mail("f1", &[])), &failed.carry, NOW_S + 300)).len(), 1);
        }
    }

    #[test_id(tkr49qi)]
    #[test]
    fn inputs_that_did_not_resolve_are_checked_so_the_check_says_why_and_carry_nothing() {
        let none = serde_json::to_string(&MailFacts { inputs: None }).unwrap();
        let d = turn(&seen(none), &Carry::default(), NOW_S);
        let [r] = &checks(&d)[..] else {
            panic!("one check");
        };
        assert!(r.input.is_empty());
        let kept = turn(&done(r, Outcome::Succeeded("1".into())), &Carry::default(), NOW_S);
        assert_eq!(kept.carry, Carry::default());
    }

    #[test_id(t6rcajl)]
    #[test]
    fn a_source_reported_down_asks_nothing_and_changes_nothing() {
        let carried = Carry {
            checked: Some(MailCheck { fingerprint: "f1".into(), at: 5 }),
        };
        for outcome in [
            Outcome::Failed("source-watchers exited: exit status: 1".into()),
            Outcome::TimedOut { lost_at_restart: false },
        ] {
            let d = turn(
                &done(&Request { name: MAIL.into(), key: String::new(), input: String::new(), deadline_ms: 1 }, outcome),
                &carried,
                NOW_S,
            );
            assert!(d.effects.is_empty());
            assert_eq!(d.carry, carried);
        }
    }
}
