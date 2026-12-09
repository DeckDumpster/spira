//! CLAIMS on the scheduler: `decide-claim-count` decides; this wires it to the journal and the
//! store's live list, which the scheduler fetches for it.

pub mod config;
mod row;
pub use row::{TaskRow, CLASSES};

use runtime::event::*;
use runtime::rows::Part;
use task_kernel::decide::{Decides, Wiring};

pub use decide_claim_count::{Carry, ClaimCount, NAME};

pub const STREAM: &str = "watch.claim-count";
pub const TICK: EventKindTag = "claim-count.tick";
pub const STATE: EventKindTag = "claim-count.state";
const ROW_PARTS: &[Part] = &[Part::Map {
    name: "published",
    drop: &[],
}];

pub fn registration(row: ClaimCount) -> Registration {
    let asks = decider::Decider::declares(&row).to_vec();
    Registration::new(
        NAME,
        Decides::new(
            row,
            Wiring {
                stream: STREAM,
                wake: TICK,
                state: STATE,
                source: None,
            },
        ),
    )
    .with_facts(&asks)
    .with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
}

pub fn boot() -> (&'static str, &'static str, EventKind) {
    ("claim-count/boot", STREAM, EventKind::new(TICK, ""))
}
