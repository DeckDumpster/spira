use super::CrCadence;
use crate::config::Read;

pub type Pinned = CrCadence;

pub fn read(r: &Read) -> Result<Pinned, String> {
    Ok(CrCadence {
        interval_ms: r.secs("SPIRA_RUNTIME_CR_CADENCE_SECS")? * 1000,
        stale_days: r.secs("SPIRA_CR_STALE_DAYS")?,
    })
}
