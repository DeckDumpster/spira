//! `margin-comments`' row: its decision is the `margin-comments` decider's, called on the decider
//! contract; here are the runners that read the reader, publish on `review/<id>` and unseal.

pub mod reads;
pub mod review_topics;
mod row;
pub use deciders::margin_comments::{
    Carry, Decide, Deliver, Publish, BOOT, DELIVER, HEARD, MAX_ATTEMPTS, NAME, PUBLISH,
    PUBLISH_CALL_SECS, STATE_TAG, STREAM,
};
pub use row::{TaskRow, CLASSES};

use runtime::event::*;
use task_kernel::decide::{Decides, Wiring};

use super::carried;

pub fn registration(config: deciders::margin_comments::Config) -> Registration {
    let wiring = Wiring {
        stream: STREAM,
        wake: BOOT,
        state: STATE_TAG,
        heard: HEARD,
        source: None,
    };
    Registration::new(NAME, Resumed(Decides::new(Decide, config, wiring)))
}

pub fn boot() -> (&'static str, &'static str, EventKind) {
    ("margin-comments/boot", STREAM, EventKind::new(BOOT, ""))
}

/// Hands the decider the newest carry when an earlier release left it on the Margin source's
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
        let left: Carry = carried(view, &StreamKey(MARGIN_STREAM.into()), STATE_TAG);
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
    fn margin_deliver(&self, input: &str) -> Result<String, String>;
    fn margin_publish(&self, input: &str) -> Result<String, String>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rigs;
    use runtime::taskrig::TaskRig;
    use serde_json::json;

    fn rig() -> TaskRig {
        TaskRig::new(1, registration(deciders::margin_comments::Config { sweep_ms: 30_000 }))
            .unwrap()
            .double(DELIVER, |_| Err("down".into()))
            .double(task_kernel::answers::WATCH_PUBLISH, |_| Ok(String::new()))
    }

    #[test_id(tbb54me)]
    #[test]
    fn the_sources_events_are_the_ones_the_decider_hears() {
        use decider::Decider;
        assert_eq!(Decide::HEARS, [MARGIN_CHANGED, MARGIN_UNREACHABLE]);
        assert_eq!(MARGIN_STREAM, "margin.changed");
    }

    #[test_id(t6z7nj0)]
    #[test]
    fn a_carry_left_on_the_sources_stream_is_resumed_and_moved_onto_the_rows_own() {
        let mut rig = rig();
        let mut left = Carry {
            rev: 4,
            ..Carry::default()
        };
        left.failed.insert(
            "margin-comments:comment:c1".into(),
            deciders::margin_comments::Failed {
                spec: deciders::margin_comments::Spec {
                    name: DELIVER.into(),
                    input: json!({"collection":"col","thread":"th","comment":"c1","seq":7,"batch":[7],"through":40}).to_string(),
                    deadline_ms: 60_000,
                    key: "margin-comments:comment:c1".into(),
                },
                attempts: 1,
            },
        );
        rig.deliver(
            MARGIN_STREAM,
            EventKind::new(STATE_TAG, &serde_json::to_string(&left).unwrap()),
        )
        .unwrap();
        let (_, stream, tick) = boot();
        rig.tick(stream, tick).unwrap();
        assert_eq!(rigs::asked(&rig, DELIVER), 1, "the carried act is swept");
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
