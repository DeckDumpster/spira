//! A decider registered as one row of this group: its rows are the decider's own (the whole
//! carry as one when it declares none), and a config value it refuses stops that row alone
//! rather than the start.

use std::collections::BTreeMap;

use decider::{Decider, Row};
use runtime::event::*;
use runtime::rows::Part;
use task_kernel::decide::{Decides, Wiring};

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

fn parts<D: Decider>() -> Vec<Part> {
    D::ROWS
        .iter()
        .map(|r| match *r {
            Row::Field(name) => Part::Field(name),
            Row::Map(name) => Part::Map { name, drop: &[] },
        })
        .collect()
}

fn split<D: Decider>(body: &str) -> BTreeMap<String, String> {
    if D::ROWS.is_empty() {
        return runtime::rows::split_whole(body);
    }
    runtime::rows::split(body, &parts::<D>())
}

fn join<D: Decider>(rows: &BTreeMap<String, String>) -> String {
    if D::ROWS.is_empty() {
        return runtime::rows::join_whole(rows);
    }
    runtime::rows::join(rows, &parts::<D>())
}
