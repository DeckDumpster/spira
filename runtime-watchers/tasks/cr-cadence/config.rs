use decider::{Decider, Values};
use deciders::cr_cadence::{Config, Decide, INTERVAL_KEY, STALE_KEY};

use crate::config::Read;

pub type Pinned = Config;

pub fn read(r: &Read) -> Result<Pinned, String> {
    let (interval, stale) = ((r.get)(INTERVAL_KEY)?, (r.get)(STALE_KEY)?);
    Decide::configure(&Values::of([
        (INTERVAL_KEY, interval.as_str()),
        (STALE_KEY, stale.as_str()),
    ]))
}
