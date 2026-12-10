use deciders::cr_cadence::Config;
use crate::config::Read;

pub type Pinned = Config;

pub fn read(r: &Read) -> Result<Pinned, String> {
    Ok(Config {
        interval_ms: r.secs("SPIRA_RUNTIME_CR_CADENCE_SECS")? * 1000,
        stale_days: r.secs("SPIRA_CR_STALE_DAYS")?,
    })
}
