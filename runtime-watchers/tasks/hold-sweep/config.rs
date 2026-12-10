use crate::config::Read;
use decider::{Decider, Values};
use deciders::hold_sweep::{
    Config, Decide, CLAIMS_KEY, DEADLINE_KEY, FALLBACK_KEY, SHADOW_KEY, WINDOW_KEY,
};

pub type Pinned = Config;

pub fn read(r: &Read) -> Result<Pinned, String> {
    let read: Vec<(&str, String)> = [SHADOW_KEY, CLAIMS_KEY, WINDOW_KEY, DEADLINE_KEY, FALLBACK_KEY]
        .into_iter()
        .map(|k| Ok((k, (r.get)(k)?)))
        .collect::<Result<_, String>>()?;
    Decide::configure(&Values::of(read.iter().map(|(k, v)| (*k, v.as_str()))))
}
