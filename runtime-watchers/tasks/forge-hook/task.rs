//! Whether Tailscale Funnel forwards the webhook path to the `forge.changed` listener.
//! Driven by `funnel.state`, which the source submits from `tailscaled`'s own notifications; no timer.
//! Topic: a condition, retained on `watch/forge-hook/funnel` while Funnel is not forwarding.
//! When Funnel forwards again the listener is given its Funnel-returned cause, once per return.

mod row;
pub use row::{TaskRow, CLASSES};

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rigs::*;

    fn state(forwarding: bool, why: &str) -> EventKind {
        FunnelState {
            forwarding,
            why: why.into(),
        }
        .kind()
    }

    fn rig() -> runtime::taskrig::TaskRig {
        watching(ForgeHook.registration(), "unused", String::new)
            .double(FUNNEL_RETURNED, |_| Ok(String::new()))
    }

    #[test_id(t5uyt6q)]
    #[test]
    fn funnel_down_publishes_the_condition_with_its_reason() {
        let mut rig = rig();
        rig.deliver(FUNNEL_STREAM, state(false, "no route"))
            .unwrap();
        let pubs = publishes(&rig);
        assert_eq!(pubs.len(), 1);
        assert!(pubs[0].to_string().contains("no route"));
        assert_eq!(set_subjects(&rig), vec!["funnel".to_string()]);
        assert_eq!(asked(&rig, FUNNEL_RETURNED), 0);
    }

    #[test_id(tvv3m2a)]
    #[test]
    fn funnel_forwarding_from_the_start_says_nothing() {
        let mut rig = rig();
        rig.deliver(FUNNEL_STREAM, state(true, "")).unwrap();
        assert!(rig.requested().is_empty());
    }

    #[test_id(tuepb5o)]
    #[test]
    fn funnel_returning_clears_the_condition_and_gives_the_listener_its_cause_once() {
        let mut rig = rig();
        rig.deliver(FUNNEL_STREAM, state(false, "down")).unwrap();
        rig.deliver(FUNNEL_STREAM, state(true, "")).unwrap();
        assert_eq!(asked(&rig, FUNNEL_RETURNED), 1);
        let cleared = publishes(&rig).last().unwrap()["clear"].to_string();
        assert!(cleared.contains("funnel"), "{cleared}");
        rig.deliver(FUNNEL_STREAM, state(true, "")).unwrap();
        assert_eq!(asked(&rig, FUNNEL_RETURNED), 1);
    }

    #[test_id(t0ah24o)]
    #[test]
    fn each_return_is_keyed_apart() {
        let mut rig = rig();
        for _ in 0..2 {
            rig.deliver(FUNNEL_STREAM, state(false, "down")).unwrap();
            rig.deliver(FUNNEL_STREAM, state(true, "")).unwrap();
        }
        let keys: Vec<_> = rig
            .requested()
            .iter()
            .filter(|q| q.name == FUNNEL_RETURNED)
            .map(|q| q.key.clone())
            .collect();
        assert_eq!(keys.len(), 2);
        assert_ne!(keys[0], keys[1]);
    }

    #[test_id(tz8c33g)]
    #[test]
    fn a_state_body_that_does_not_parse_is_ignored() {
        let mut rig = rig();
        rig.deliver(FUNNEL_STREAM, EventKind::new(FUNNEL_STATE, "nope"))
            .unwrap();
        assert!(rig.requested().is_empty());
    }

    #[test_id(tk6j41u)]
    #[test]
    fn a_boot_says_again_what_was_published() {
        let mut rig = rig();
        rig.deliver(FUNNEL_STREAM, state(false, "down")).unwrap();
        let before = publishes(&rig).len();
        rig.tick(STREAM, EventKind::new(BOOT, "")).unwrap();
        assert_eq!(publishes(&rig).len(), before + 1);
    }

    #[test_id(tsw8nog)]
    #[test]
    fn a_boot_with_nothing_published_asks_for_nothing() {
        let mut rig = rig();
        rig.tick(STREAM, EventKind::new(BOOT, "")).unwrap();
        assert!(rig.requested().is_empty());
    }

    #[test_id(txi637d)]
    #[test]
    fn decide_counts_a_return_only_after_a_not_forwarding_state() {
        let carry = Carry {
            forwarding: Some(false),
            ..Default::default()
        };
        let up = FunnelState {
            forwarding: true,
            why: String::new(),
        };
        let (next, _, cause) = decide(&carry, &up, 5);
        assert_eq!((next.returns, cause.is_some()), (1, true));
        let (next, _, cause) = decide(&Carry::default(), &up, 5);
        assert_eq!((next.returns, cause.is_some()), (0, false));
    }
}

/// What this task asks of the host's effects.
pub trait HostBinding: crate::Host {
    fn funnel_returned(&self) -> Result<String, String>;
}
