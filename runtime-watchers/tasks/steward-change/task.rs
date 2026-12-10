//! `steward-change`'s row: its decision is the `steward-change` decider's, called on the decider
//! contract with the lifecycle reads it declares; here are the runners of its observe and act.

mod observe;
mod reads;
mod row;
pub use deciders::steward_change::{
    Action, Asked, Blind, Carry, Decide, Item, Row, Snapshot, ACT, CADENCE_MS, NAME, OBSERVE,
    STATE, STREAM, TICK,
};
pub use observe::{act, count_landed, observe, Looking, RepoOf};
pub use row::{TaskRow, CLASSES};

use decider::Decider;
use runtime::event::*;
use runtime::rows::Part;
use task_kernel::decide::{Decides, Wiring};

use super::{answers_observe, carried};

const ROW_PARTS: &[Part] = &[
    Part::Field("through"),
    Part::Field("unselected"),
    Part::Field("owing"),
    Part::Field("watch"),
    Part::Field("moved"),
    Part::Field("since"),
    Part::Field("until"),
    Part::Field("ids"),
];

pub fn registration() -> Registration {
    let decide = Decide::default();
    let asks = decide.declares().to_vec();
    let wiring = Wiring {
        stream: STREAM,
        wake: TICK,
        state: STATE,
        heard: "steward-change.heard",
        source: None,
    };
    Registration::new(
        NAME,
        Annotated(Decides::new(decide, deciders::steward_change::Config, wiring)),
    )
    .with_facts(&asks)
    .with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
}

pub fn boot() -> (&'static str, &'static str, EventKind) {
    ("steward-change/boot", STREAM, EventKind::new(TICK, ""))
}

/// Puts on a look's own wide event how many tips are held overdue after it.
struct Annotated<H>(H);

impl<H: Handler> Handler for Annotated<H> {
    fn interests(&self) -> &[EventKindTag] {
        self.0.interests()
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        let cmds = self.0.handle(ctx, view, ev);
        if ev.stream.0 == STREAM
            && ev.kind.tag == EFFECT_SUCCEEDED
            && answers_observe(view, ev, OBSERVE)
        {
            let after = cmds
                .iter()
                .find_map(|c| match c {
                    Command::Emit(k) | Command::Note(k) if k.tag == STATE => {
                        serde_json::from_str::<Carry>(&k.body).ok()
                    }
                    _ => None,
                })
                .unwrap_or_else(|| carried(view, &ev.stream, STATE));
            ctx.event()
                .set("steward_change.overdue", after.watch.held.len() as u64);
        }
        cmds
    }
}

/// What this task asks of the host's effects.
pub trait HostBinding: crate::Host {
    fn steward_change_observe(&self, asked: &Asked) -> Result<String, String>;
    fn steward_change_act(&self, input: &str) -> Result<String, String>;
}
