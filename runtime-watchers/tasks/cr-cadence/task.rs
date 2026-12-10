//! `cr-cadence`'s row: its decision is the `cr-cadence` decider's, called on the decider
//! contract; here are the runners that read the review records and stage the next review.

pub mod config;
mod reads;
mod row;
pub use deciders::cr_cadence::{
    Carry, Decide, Kind, ReviewObs, Snapshot, State, NAME, OBSERVE, OPEN, OPEN_CALL_SECS, STATE_TAG,
    STREAM, TICK,
};
pub use row::{TaskRow, CLASSES};

use runtime::event::*;
use task_kernel::decide::{Decides, Wiring};

use super::{answers_observe, carried};

pub fn registration(config: deciders::cr_cadence::Config) -> Registration {
    let wiring = Wiring {
        stream: STREAM,
        wake: TICK,
        state: STATE_TAG,
        heard: "cr-cadence.heard",
        source: None,
    };
    Registration::new(NAME, Annotated(Decides::new(Decide, config, wiring)))
}

pub fn boot() -> (&'static str, &'static str, EventKind) {
    ("cr-cadence/boot", STREAM, EventKind::new(TICK, ""))
}

/// Puts on a look's own wide event how many conditions the row holds after it.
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
                    Command::Emit(k) | Command::Note(k) if k.tag == STATE_TAG => {
                        serde_json::from_str::<Carry>(&k.body).ok()
                    }
                    _ => None,
                })
                .unwrap_or_else(|| carried(view, &ev.stream, STATE_TAG));
            ctx.event()
                .set("cr_cadence.held", after.watch.held.len() as u64);
        }
        cmds
    }
}

/// What this task asks of the host's effects.
pub trait HostBinding: crate::Host {
    fn cr_cadence_snapshot(&self, input: &str) -> Result<String, String>;
    fn cr_open(&self) -> Result<String, String>;
}
