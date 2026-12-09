//! Declared operator overrides: `overrides.sh apply` holds every unlanded override in place and
//! retires the ones whose bead reached the landing ref. It runs at boot, when the land leg ends
//! (the only thing that moves the landing ref), and on a backstop tick. The tick's pass is a probe,
//! so an idle tick writes no store row; the land leg's is journaled.
//! Topic: a condition, retained on `watch/overrides/all` while the apply pass fails.

use runtime::event::*;
use runtime::rows::Part;
use serde::{Deserialize, Serialize};

use super::{answered_effect, carried, lost_at_restart, requested_name};
use task_kernel::shape::LANDING_RUN_UNIT;
use task_kernel::watch_topics::{self, Watched};

pub const STREAM: &str = "watch.overrides";
pub const TICK: EventKindTag = "overrides.tick";
pub const STATE: EventKindTag = "overrides.state";
pub const APPLY: &str = "overrides.apply";
pub const NAME: &str = "overrides";

const ROW_PARTS: &[Part] = &[Part::Field("watch")];

const DEADLINE_MS: u64 = 120_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Overrides {
    pub interval_ms: u64,
}

/// Carried between ticks: what is held on the broker.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub watch: Watched,
}

impl Overrides {
    pub fn registration(self) -> Registration {
        Registration::new(NAME, self).with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("overrides/boot", STREAM, EventKind::new(TICK, ""))
    }
}

fn land_leg_ended(delivered: &[String]) -> bool {
    let landing = spira_pub::units::topic(LANDING_RUN_UNIT);
    delivered
        .iter()
        .filter_map(|d| TopicChanged::from_delivery(d))
        .any(|c| c.topic == landing)
}

/// A probe is outside single flight, so the tick looks for itself.
/// Bounded by the deadline: a request in a turn the store refused stays in the view, never answered.
fn apply_in_flight(view: &Projection, now: u64) -> bool {
    let events = view.events(&StreamKey(STREAM.into()));
    events.iter().any(|req| {
        req.kind.tag == EFFECT_REQUESTED
            && requested_name(req).as_deref() == Some(APPLY)
            && now < req.at.saturating_add(DEADLINE_MS)
            && !events.iter().any(|e| {
                e.cause.as_ref() == Some(&req.id) && runtime::journal::is_outcome(&e.kind.tag)
            })
    })
}

fn failed_line(why: &str) -> String {
    format!("overrides: apply pass failed: {why}")
}

impl Handler for Overrides {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, EFFECT_SUCCEEDED, EFFECT_FAILED, EFFECT_TIMED_OUT]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.stream.0 != STREAM {
            return vec![];
        }
        let published = || carried::<Carry>(view, &ev.stream, STATE).watch.published;
        if ev.kind.tag == TICK {
            let mut cmds = vec![Command::Timer {
                at: ev.at + self.interval_ms,
                kind: EventKind::new(TICK, ""),
            }];
            if land_leg_ended(ctx.delivered()) {
                cmds.push(Command::Effect(EffectSpec::keyed(
                    APPLY,
                    format!("{NAME}:land:{}", ev.at),
                    String::new(),
                    DEADLINE_MS,
                )));
            } else if !apply_in_flight(view, ev.at) {
                cmds.push(Command::Probe(EffectSpec::keyed(
                    APPLY,
                    format!("{NAME}:apply:{}", ev.at),
                    String::new(),
                    DEADLINE_MS,
                )));
            }
            cmds.extend(watch_topics::say_again(NAME, &published(), ev.at).map(Command::Effect));
            return cmds;
        }
        if let Some(again) = watch_topics::again(view, ev, &published()) {
            return vec![Command::Effect(again)];
        }
        // A tick pass an earlier release journaled: its result is unknown, and the boot tick asks again.
        if lost_at_restart(ev) || answered_effect(view, ev).as_deref() != Some(APPLY) {
            return vec![];
        }
        let failure = if ev.kind.tag == EFFECT_SUCCEEDED {
            None
        } else if ev.kind.tag == EFFECT_FAILED {
            Some(ev.kind.body.trim().to_string())
        } else {
            Some("timed out".to_string())
        };
        let carry = carried::<Carry>(view, &ev.stream, STATE);
        let mut next = carry.clone();
        let failing = failure.as_deref().map(|why| {
            carry
                .watch
                .kept(&watch_topics::digest_id("failed/", why), "all", || {
                    failed_line(why)
                })
        });
        let change = next.watch.pass(NAME, failing.into_iter().collect(), ev.at);
        ctx.event()
            .set("overrides.failed", u64::from(failure.is_some()));
        let mut cmds = vec![];
        if next != carry {
            cmds.push(Command::Emit(EventKind::new(
                STATE,
                &serde_json::to_string(&next).unwrap_or_default(),
            )));
        }
        cmds.extend(change.map(Command::Effect));
        cmds
    }
}
