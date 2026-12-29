//! What `forge-hook` decides: from each `funnel.state` it hears, whether the condition that Funnel
//! is not forwarding is held, whether the one that the listener is dormant is held, and whether Funnel
//! has just returned, which is told to the listener's catch-up source once for each return.

use conditions::{resend, Change, Standing, Watching};
use decider::{Ask, Decider, Decision, Effect, Event, Input, Outcome, Request, Values, PUBLISH};
use serde::{Deserialize, Serialize};

pub const NAME: &str = "forge-hook";
pub const STREAM: &str = "task.forge-hook";
pub const BOOT: &str = "forge-hook.boot";
pub const STATE_TAG: &str = "forge-hook.state";
pub const HEARD: &str = "forge-hook.heard";
pub const FUNNEL_STATE: &str = "funnel.state";
pub const FUNNEL_STREAM: &str = "funnel.state";
pub const FUNNEL_RETURNED: &str = "forge-hook.funnel-returned";
pub const SUBJECT: &str = "funnel";
pub const LISTENER: &str = "listener";

const RETURNED_DEADLINE_MS: u64 = 10_000;
const PUBLISH_DEADLINE_MS: u64 = 10_000;

/// What `funnel.state` says: whether Funnel forwards, and why not when it does not.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FunnelState {
    pub forwarding: bool,
    /// Nothing was observed: the read did not finish. Leaves the judgement as it was.
    pub unknown: bool,
    pub why: String,
    #[serde(default)]
    pub dormant: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    /// What the last state said; `None` before the first.
    pub forwarding: Option<bool>,
    /// The returns met, which keys each cause apart.
    pub returns: u64,
    /// Counts state changes; the newest carry, wherever an earlier release left it, has the highest.
    pub rev: u64,
    pub watch: Watching,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Decide;

fn line(why: &str) -> String {
    format!("FUNNEL: forge.changed is not reached through Funnel as intended: {why}")
}

fn publish(change: Change) -> Effect {
    Effect::Publish(change)
}

/// What the topics say again: the publisher may have lost what the row holds.
fn say_again(carry: &Carry, now_ms: u64) -> Option<Effect> {
    let input = conditions::carried(NAME, &carry.watch.published);
    (!input.is_empty()).then(|| {
        Effect::Request(Request {
            name: PUBLISH.into(),
            key: conditions::held_key(NAME, now_ms),
            input,
            deadline_ms: PUBLISH_DEADLINE_MS,
        })
    })
}

impl Decide {
    fn heard(&self, input: &Input<'_, Carry, ()>, state: &FunnelState) -> Decision<Carry> {
        let carry = input.carried;
        let mut next = carry.clone();
        let funnel: Option<Standing> = if state.unknown {
            carry.watch.find(SUBJECT, SUBJECT).cloned()
        } else {
            next.forwarding = Some(state.forwarding);
            (!state.forwarding)
                .then(|| carry.watch.kept(SUBJECT, SUBJECT, || line(&state.why)))
        };
        let listener = (!state.dormant.is_empty()).then(|| Standing {
            id: LISTENER.into(),
            subject: LISTENER.into(),
            line: format!("FORGE: {}", state.dormant),
        });
        let held = funnel.into_iter().chain(listener).collect();
        let change = next.watch.pass(NAME, held, input.now_ms);
        let returned = !state.unknown && state.forwarding && carry.forwarding == Some(false);
        if returned {
            next.returns += 1;
        }
        let mut effects: Vec<Effect> = change.map(publish).into_iter().collect();
        if returned {
            effects.push(Effect::Request(Request {
                name: FUNNEL_RETURNED.into(),
                key: format!("{NAME}:returned:{}", next.returns),
                input: String::new(),
                deadline_ms: RETURNED_DEADLINE_MS,
            }));
        }
        if next != *carry {
            next.rev = carry.rev + 1;
        }
        Decision {
            effects,
            carry: next,
            next_wake_ms: None,
        }
    }

    fn unchanged(&self, carry: &Carry, effects: Vec<Effect>) -> Decision<Carry> {
        Decision {
            effects,
            carry: carry.clone(),
            next_wake_ms: None,
        }
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = ();

    const HEARS: &'static [&'static str] = &[FUNNEL_STATE];

    fn configure(_: &Values) -> Result<(), String> {
        Ok(())
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, Carry, ()>) -> Decision<Carry> {
        let carry = input.carried;
        match input.event {
            Event::Heard { tag, body } if tag == FUNNEL_STATE => {
                match serde_json::from_str::<FunnelState>(body) {
                    Ok(state) => self.heard(input, &state),
                    Err(_) => self.unchanged(carry, vec![]),
                }
            }
            Event::Woke => self.unchanged(carry, say_again(carry, input.now_ms).into_iter().collect()),
            Event::Answered {
                asked,
                outcome: Outcome::TimedOut {
                    lost_at_restart: true,
                },
            } if asked.name == PUBLISH => {
                let again = serde_json::from_str(&asked.input)
                    .ok()
                    .and_then(|lost| resend(&lost, &carry.watch.published));
                self.unchanged(carry, again.map(publish).into_iter().collect())
            }
            _ => self.unchanged(carry, vec![]),
        }
    }
}

#[cfg(test)]
mod tests;
