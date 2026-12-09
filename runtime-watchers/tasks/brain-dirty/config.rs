use super::BrainDirty;
use crate::config::Read;

pub type Pinned = BrainDirty;

pub fn read(r: &Read) -> Result<Pinned, String> {
    Ok(BrainDirty {
        interval_ms: r.secs("SPIRA_RUNTIME_BRAIN_DIRTY_SECS")? * 1000,
        age_secs: r.secs("SPIRA_BRAIN_DIRTY_AGE")?,
    })
}
