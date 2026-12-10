//! `forge-hook`'s row: its decision is the `forge-hook` decider's, called on the decider contract;
//! here is the runner that tells the listener's catch-up source Funnel returned.

mod row;
pub use deciders::forge_hook::{
    Carry, Decide, BOOT, FUNNEL_RETURNED, FUNNEL_STREAM, HEARD, NAME, STATE_TAG, STREAM, SUBJECT,
};
pub use row::{TaskRow, CLASSES};

use runtime::event::*;
use task_kernel::decide::{Decides, Wiring};

use super::carried;

pub fn registration() -> Registration {
    let wiring = Wiring {
        stream: STREAM,
        wake: BOOT,
        state: STATE_TAG,
        heard: HEARD,
        source: None,
    };
    Registration::new(NAME, Resumed(Decides::new(Decide, (), wiring)))
}

pub fn boot() -> (&'static str, &'static str, EventKind) {
    ("forge-hook/boot", STREAM, EventKind::new(BOOT, ""))
}

/// Hands the decider the newest carry when an earlier release left it on the Funnel source's
/// stream, which the row then wrote its carry to, and moves it onto the row's own stream.
struct Resumed<H>(H);

impl<H: Handler> Handler for Resumed<H> {
    fn interests(&self) -> &[EventKindTag] {
        self.0.interests()
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.stream.0 != STREAM {
            return self.0.handle(ctx, view, ev);
        }
        let own: Carry = carried(view, &ev.stream, STATE_TAG);
        let left: Carry = carried(view, &StreamKey(FUNNEL_STREAM.into()), STATE_TAG);
        if left.rev <= own.rev {
            return self.0.handle(ctx, view, ev);
        }
        let moved = EventKind::new(STATE_TAG, &serde_json::to_string(&left).unwrap_or_default());
        let mut resumed = view.clone();
        resumed.push(&Event {
            kind: moved.clone(),
            ..ev.clone()
        });
        let mut cmds = vec![Command::Emit(moved)];
        cmds.extend(self.0.handle(ctx, &resumed, ev));
        cmds
    }
}

/// What this task asks of the host's effects.
pub trait HostBinding: crate::Host {
    fn funnel_returned(&self) -> Result<String, String>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rigs::*;
    use runtime::taskrig::TaskRig;

    fn rig() -> TaskRig {
        watching(registration(), "unused", String::new).double(FUNNEL_RETURNED, |_| Ok(String::new()))
    }

    fn state(forwarding: bool, why: &str) -> EventKind {
        FunnelState {
            forwarding,
            why: why.into(),
        }
        .kind()
    }

    #[test_id(t8z75wt)]
    #[test]
    fn the_sources_state_reaches_the_decider_and_its_cause_reaches_the_listener_once_a_return() {
        let mut rig = rig();
        rig.deliver(FUNNEL_STREAM, state(false, "no route")).unwrap();
        assert!(publishes(&rig)[0].to_string().contains("no route"));
        rig.deliver(FUNNEL_STREAM, state(true, "")).unwrap();
        assert_eq!(asked(&rig, FUNNEL_RETURNED), 1);
        rig.deliver(FUNNEL_STREAM, state(true, "")).unwrap();
        assert_eq!(asked(&rig, FUNNEL_RETURNED), 1);
    }

    #[test_id(tikq1sx)]
    #[test]
    fn a_carry_an_earlier_release_left_on_the_sources_stream_is_resumed_and_moved_onto_the_rows_own() {
        let mut rig = rig();
        let left = Carry {
            forwarding: Some(false),
            returns: 3,
            rev: 4,
            ..Carry::default()
        };
        rig.deliver(
            FUNNEL_STREAM,
            EventKind::new(STATE_TAG, &serde_json::to_string(&left).unwrap()),
        )
        .unwrap();
        rig.deliver(FUNNEL_STREAM, state(true, "")).unwrap();
        let keys: Vec<_> = rig
            .requested()
            .iter()
            .filter(|q| q.name == FUNNEL_RETURNED)
            .map(|q| q.key.clone())
            .collect();
        assert_eq!(keys, ["forge-hook:returned:4"]);
        let own: Vec<Carry> = rig
            .journaled()
            .iter()
            .filter(|e| e.stream.0 == STREAM && e.kind.tag == STATE_TAG)
            .map(|e| serde_json::from_str(&e.kind.body).unwrap())
            .collect();
        assert_eq!(own.first().map(|c| c.rev), Some(4), "{own:?}");
        assert!(own.last().unwrap().rev > 4);
    }
}
