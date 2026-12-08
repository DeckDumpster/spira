//! Whether Tailscale Funnel forwards the webhook path to the `forge.changed` listener.
//! Driven by `funnel.state`, which the source submits from `tailscaled`'s own notifications; no timer.
//! Topic: a condition, retained on `watch/forge-hook/funnel` while Funnel is not forwarding.
//! When Funnel forwards again the listener is given its Funnel-returned cause, once per return.

use runtime::event::*;
use serde::{Deserialize, Serialize};

use super::carried;
use crate::watch_topics::{self, Watched};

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

    const DAY_MS: u64 = 86_400_000;

    fn rig() -> runtime::taskrig::TaskRig {
        runtime::taskrig::TaskRig::new(1, ForgeHook.registration())
            .unwrap()
            .with_sweep()
    }

    fn says(rig: &mut runtime::taskrig::TaskRig, forwarding: bool) {
        let why = if forwarding {
            ""
        } else {
            "tailscaled is Stopped, not Running"
        };
        rig.deliver(
            FUNNEL_STREAM,
            FunnelState {
                forwarding,
                why: why.into(),
            }
            .kind(),
        )
        .unwrap();
    }

    fn causes(rig: &runtime::taskrig::TaskRig) -> usize {
        crate::watchers::asked_for(rig, FUNNEL_RETURNED)
    }

    fn held(rig: &runtime::taskrig::TaskRig) -> Vec<Vec<String>> {
        watch_topics::asked(rig)
            .iter()
            .map(|c| c.set.keys().cloned().collect())
            .collect()
    }

    #[test_id(t00zf08)]
    #[test]
    fn funnel_going_away_raises_the_condition_once_and_returning_clears_it_with_one_cause() {
        let mut rig = rig();
        says(&mut rig, false);
        says(&mut rig, false);
        let [raised] = &watch_topics::asked(&rig)[..] else {
            panic!("one publish")
        };
        assert_eq!(
            (
                raised.prefix.as_str(),
                raised.set.keys().map(String::as_str).collect::<Vec<_>>()
            ),
            ("watch/forge-hook", vec!["funnel"])
        );
        assert!(
            raised.set["funnel"].text.contains("tailscaled is Stopped"),
            "{raised:?}"
        );
        assert_eq!(causes(&rig), 0);
        says(&mut rig, true);
        says(&mut rig, true);
        let published = watch_topics::asked(&rig);
        assert_eq!(published.len(), 2, "raised once, cleared once");
        assert!(
            published[1].set.is_empty() && published[1].clear.iter().any(|s| s == "funnel"),
            "{:?}",
            published[1]
        );
        assert_eq!(causes(&rig), 1);
    }

    #[test_id(t7ez06e)]
    #[test]
    fn a_day_of_virtual_time_with_no_state_change_raises_clears_and_causes_nothing() {
        let mut rig = rig();
        says(&mut rig, false);
        let (asked, published) = (rig.requested().len(), held(&rig));
        rig.advance(DAY_MS).unwrap();
        assert_eq!(
            (rig.requested().len(), held(&rig), causes(&rig)),
            (asked, published, 0)
        );
        says(&mut rig, true);
        let asked = rig.requested().len();
        rig.advance(DAY_MS).unwrap();
        assert_eq!((rig.requested().len(), causes(&rig)), (asked, 1));
    }

    #[test_id(tsky2wa)]
    #[test]
    fn a_funnel_found_down_at_start_raises_the_condition_and_one_found_forwarding_says_nothing() {
        let mut down = rig();
        says(&mut down, false);
        assert_eq!(held(&down), [vec!["funnel".to_string()]]);
        let mut up = rig();
        says(&mut up, true);
        assert_eq!(
            (watch_topics::asked(&up).len(), causes(&up)),
            (0, 0),
            "no cause for a first sight: the listener catches up at its own start"
        );
    }

    #[test_id(tg51tjb)]
    #[test]
    fn a_second_return_is_a_second_cause() {
        let mut rig = rig();
        for forwarding in [false, true, false, true] {
            says(&mut rig, forwarding);
        }
        let keys: Vec<String> = rig
            .requested()
            .iter()
            .filter(|q| q.name == FUNNEL_RETURNED)
            .map(|q| q.key.clone())
            .collect();
        assert_eq!(keys, ["forge-hook:returned:1", "forge-hook:returned:2"]);
    }

    #[test_id(tfpi33z)]
    #[tokio::test]
    async fn the_funnel_returned_effect_runs_through_the_effects_into_the_listeners_handles() {
        use runtime::host::EffectRunner;
        let handles = crate::sources::forge_catchup::Handles::default();
        let effects = crate::Effects {
            forge_catchup: Some(handles.clone()),
            ..Default::default()
        };
        let spec = EffectSpec::keyed(FUNNEL_RETURNED, "forge-hook:returned:1", "", 1_000);
        effects.run(&spec.key, &spec).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(30), handles.returned())
            .await
            .expect("the listener was given its cause");
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(100), handles.returned())
                .await
                .is_err(),
            "once"
        );
        assert!(
            crate::Effects::default().run(&spec.key, &spec).is_err(),
            "a scheduler with no listener says so"
        );
    }
}
