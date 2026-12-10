use decider::{Decider, Values};
use deciders::writer_grants::{Config, Decide, INTERVAL_KEY};

use crate::config::Read;

pub type Pinned = Config;

pub fn read(r: &Read) -> Result<Pinned, String> {
    let interval = (r.get)(INTERVAL_KEY)?;
    Decide::configure(&Values::of([(INTERVAL_KEY, interval.as_str())]))
}
