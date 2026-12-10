//! `writer-grants`' row: its decision is the `writer-grants` decider's, called on the decider
//! contract with the store's verdict it declares; the waiting-record read is a request the
//! surfaces program answers.

pub mod config;
mod reads;
mod row;
pub use deciders::writer_grants::{
    Carry, Decide, Snapshot, HEARD, NAME, OBSERVE, STATE, STREAM, TICK, VERDICT,
};
pub use row::{TaskRow, CLASSES};

use decider::Decider;
use runtime::event::*;
use runtime::rows::Part;
use task_kernel::decide::{Decides, Wiring};

use super::{answers_observe, carried};

const PARTS: &[Part] = &[Part::Field("watch")];

pub fn registration(config: deciders::writer_grants::Config) -> Registration {
    let decide = Decide::default();
    let asks = decide.declares().to_vec();
    let wiring = Wiring {
        stream: STREAM,
        wake: TICK,
        state: STATE,
        heard: HEARD,
        source: None,
    };
    Registration::new(NAME, Annotated(Decides::new(decide, config, wiring)))
        .with_facts(&asks)
        .with_rows(runtime::row_codec!(STREAM, STATE, PARTS))
}

pub fn boot() -> (&'static str, &'static str, EventKind) {
    ("writer-grants/boot", STREAM, EventKind::new(TICK, ""))
}

/// Puts on a look's own wide event how many conditions the row holds after it.
struct Annotated<H>(H);

impl<H: Handler> Handler for Annotated<H> {
    fn interests(&self) -> &[EventKindTag] {
        self.0.interests()
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        let cmds = self.0.handle(ctx, view, ev);
        let judged = ev.stream.0 == STREAM
            && (ev.kind.tag == TICK
                || (ev.kind.tag == EFFECT_SUCCEEDED && answers_observe(view, ev, OBSERVE)));
        if judged {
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
                .set("writer_grants.held", after.watch.held.len() as u64);
        }
        cmds
    }
}
