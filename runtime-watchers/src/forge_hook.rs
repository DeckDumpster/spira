//! Whether Tailscale Funnel forwards the webhook path to the `forge.changed` listener.
//! Driven by `funnel.state`, which the source submits from `tailscaled`'s own notifications; no timer.
//! Topic: a condition, retained on `watch/forge-hook/funnel` while Funnel is not forwarding.
//! When Funnel forwards again the listener is given its Funnel-returned cause, once per return.

use runtime::event::*;
use serde::{Deserialize, Serialize};

use super::carried;
use task_kernel::watch_topics::{self, Watched};

pub const NAME: &str = "forge-hook";
pub const STREAM: &str = "task.forge-hook";
pub const BOOT: EventKindTag = "forge-hook.boot";
pub const STATE_TAG: EventKindTag = "forge-hook.state";
pub const FUNNEL_RETURNED: &str = "forge-hook.funnel-returned";
pub const SUBJECT: &str = "funnel";

const RETURNED_DEADLINE_MS: u64 = 10_000;

/// Carried between events as the body of the latest state event.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Carry {
    /// What the last `funnel.state` said; `None` before the first.
    pub forwarding: Option<bool>,
    /// The returns met, which keys each cause apart.
    pub returns: u64,
    /// Counts state changes: the carry is written on whichever stream the event came from, and the newest is the highest.
    pub rev: u64,
    pub watch: Watched,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForgeHook;

impl ForgeHook {
    pub fn registration(self) -> Registration {
        Registration::new(NAME, self)
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("forge-hook/boot", STREAM, EventKind::new(BOOT, ""))
    }
}

fn line(why: &str) -> String {
    format!("FUNNEL: forge.changed is not reached through Funnel as intended: {why}")
}

/// The carry after `state`, the publish it asks for, and the cause to give the listener if this is Funnel coming back.
fn decide(
    carry: &Carry,
    state: &FunnelState,
    at: u64,
) -> (Carry, Option<EffectSpec>, Option<EffectSpec>) {
    let mut next = carry.clone();
    next.forwarding = Some(state.forwarding);
    let held = (!state.forwarding).then(|| next.watch.kept(SUBJECT, SUBJECT, || line(&state.why)));
    let publish = next.watch.pass(NAME, held.into_iter().collect(), at);
    let returned = state.forwarding && carry.forwarding == Some(false);
    if returned {
        next.returns += 1;
    }
    let cause = returned.then(|| {
        EffectSpec::keyed(
            FUNNEL_RETURNED,
            format!("{NAME}:returned:{}", next.returns),
            "",
            RETURNED_DEADLINE_MS,
        )
    });
    (next, publish, cause)
}

impl Handler for ForgeHook {
    fn interests(&self) -> &[EventKindTag] {
        &[
            BOOT,
            FUNNEL_STATE,
            EFFECT_SUCCEEDED,
            EFFECT_FAILED,
            EFFECT_TIMED_OUT,
        ]
    }

    fn handle(&self, _ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        let carry = [StreamKey(STREAM.into()), StreamKey(FUNNEL_STREAM.into())]
            .iter()
            .map(|s| carried::<Carry>(view, s, STATE_TAG))
            .max_by_key(|c| c.rev)
            .unwrap_or_default();
        if let Some(again) = watch_topics::again(view, ev, &carry.watch.published) {
            return vec![Command::Effect(again)];
        }
        match ev.kind.tag.as_str() {
            BOOT => watch_topics::say_again(NAME, &carry.watch.published, ev.at)
                .map(Command::Effect)
                .into_iter()
                .collect(),
            FUNNEL_STATE => {
                let Some(state) = FunnelState::parse(&ev.kind.body) else {
                    return vec![];
                };
                let (mut next, publish, cause) = decide(&carry, &state, ev.at);
                let mut cmds: Vec<Command> = publish
                    .into_iter()
                    .chain(cause)
                    .map(Command::Effect)
                    .collect();
                if next != carry {
                    next.rev = carry.rev + 1;
                    cmds.push(Command::Emit(EventKind::new(
                        STATE_TAG,
                        &serde_json::to_string(&next).unwrap_or_default(),
                    )));
                }
                cmds
            }
            _ => vec![],
        }
    }
}
