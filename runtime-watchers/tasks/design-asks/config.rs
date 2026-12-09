use super::DesignAsks;
use crate::config::Read;

pub type Pinned = DesignAsks;

pub fn read(r: &Read) -> Result<Pinned, String> {
    Ok(DesignAsks {
        interval_ms: r.secs("SPIRA_RUNTIME_DESIGN_ASKS_SECS")? * 1000,
    })
}
