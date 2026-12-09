//! The scheduler's side of the decider contract: the handler that calls a [`Decider`] with the
//! event, the time and the facts the scheduler fetched, and runs what it answers.

use decider::{Asked, Decider, Decision, Effect, Facts, Input, Outcome};
use runtime::event::*;

use crate::answers::{answered_spec, carried, lost_at_restart};
use crate::watch_topics;

/// Where a decider's turns and carry live on the journal.
#[derive(Clone, Copy)]
pub struct Wiring {
    pub stream: &'static str,
    /// The tag of the wake the decider's own timer arms and its boot tick carries.
    pub wake: EventKindTag,
    /// The tag its carried state is emitted under.
    pub state: EventKindTag,
}

pub struct Decides<D: Decider> {
    decider: D,
    wiring: Wiring,
    interests: [EventKindTag; 2],
}

impl<D: Decider> Decides<D> {
    pub fn new(decider: D, wiring: Wiring) -> Self {
        Decides {
            decider,
            wiring,
            interests: [wiring.wake, EFFECT_TIMED_OUT],
        }
    }

    fn event(&self, view: &Projection, ev: &Event) -> Option<decider::Event> {
        if ev.kind.tag == self.wiring.wake {
            return Some(decider::Event::Woke);
        }
        let spec = answered_spec(view, ev)?;
        Some(decider::Event::Answered {
            asked: Asked {
                name: spec.name,
                input: spec.input,
            },
            outcome: Outcome::TimedOut {
                lost_at_restart: lost_at_restart(ev),
            },
        })
    }

    fn commands(&self, decision: &Decision<D::State>, carried: &D::State, at: u64) -> Vec<Command> {
        let mut cmds = vec![];
        if &decision.carry != carried {
            cmds.push(Command::Emit(EventKind::new(
                self.wiring.state,
                &serde_json::to_string(&decision.carry).unwrap_or_default(),
            )));
        }
        for effect in &decision.effects {
            cmds.push(Command::Effect(match effect {
                Effect::Publish(change) => watch_topics::effect(change, at),
                Effect::Request(r) => EffectSpec::keyed(&r.name, &r.key, &r.input, r.deadline_ms),
            }));
        }
        cmds.extend(decision.next_wake_ms.map(|at| Command::Timer {
            at,
            kind: EventKind::new(self.wiring.wake, ""),
        }));
        cmds
    }
}

impl<D: Decider> Handler for Decides<D> {
    fn interests(&self) -> &[EventKindTag] {
        &self.interests
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.stream.0 != self.wiring.stream {
            return vec![];
        }
        let Some(event) = self.event(view, ev) else {
            return vec![];
        };
        let carried_state: D::State = carried(view, &ev.stream, self.wiring.state);
        let none = Facts::default();
        let facts = match ctx.facts() {
            None => Ok(&none),
            Some(Ok(facts)) => Ok(facts),
            Some(Err(why)) => Err(why.as_str()),
        };
        let decision = self.decider.decide(&Input {
            event: &event,
            now_ms: ctx.now(),
            facts,
            carried: &carried_state,
        });
        self.commands(&decision, &carried_state, ctx.now())
    }
}
