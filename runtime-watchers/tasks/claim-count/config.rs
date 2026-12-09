use super::ClaimCount;
use crate::config::Read;

pub type Pinned = ClaimCount;

pub fn read(r: &Read) -> Result<Pinned, String> {
    Ok(ClaimCount {
        interval_ms: r.secs("SPIRA_RUNTIME_CLAIM_COUNT_SECS")? * 1000,
        every: r.positive("SPIRA_CLAIM_PAGE_EVERY")?,
    })
}
