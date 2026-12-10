use decider::{Decider, Values};
use deciders::deploy_verdict::{Config, Decide, GIVEUP_KEY};

use crate::config::Read;

pub type Pinned = Config;

pub fn read(r: &Read) -> Result<Pinned, String> {
    let giveup = (r.get)(GIVEUP_KEY)?;
    Decide::configure(&Values::of([(GIVEUP_KEY, giveup.as_str())]))
}
