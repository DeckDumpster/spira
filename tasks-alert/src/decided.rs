//! A decider registered as one row of this group: a config value it refuses stops that row
//! alone, as the group's rows did before they decided on the contract, rather than the start.

use std::collections::BTreeMap;

use decider::Decider;
use runtime::event::*;
use task_kernel::decide::{join, split, Decides, Wiring};

struct Refused;

impl Handler for Refused {
    fn interests(&self) -> &[EventKindTag] {
        &[]
    }

    fn handle(&self, _: &Ctx, _: &Projection, _: &Event) -> Vec<Command> {
        vec![]
    }
}

/// The row `name` deciding by `D` on `wiring`, configured from `pinned`, with its declared reads
/// fetched by the scheduler.
pub fn registration<D: Decider + Default + 'static>(
    name: &str,
    wiring: Wiring,
    pinned: &BTreeMap<String, String>,
) -> Registration {
    let values = decider::Values::of(pinned.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    let rows = RowCodec {
        stream: wiring.stream,
        also: &[],
        tag: wiring.state,
        split: split::<D>,
        join: join::<D>,
    };
    let config = match D::configure(&values) {
        Ok(config) => config,
        Err(why) => {
            return Registration::new(name, Refused)
                .with_refused(Some(why))
                .with_rows(rows)
        }
    };
    let decide = D::default();
    let asks = decide.declares().to_vec();
    Registration::new(name, Decides::new(decide, config, wiring))
        .with_facts(&asks)
        .with_rows(rows)
}
