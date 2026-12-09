use super::Overrides;
use crate::config::Read;

pub type Pinned = Overrides;

pub fn read(r: &Read) -> Result<Pinned, String> {
    Ok(Overrides {
        interval_ms: r.secs("SPIRA_RUNTIME_OVERRIDES_SECS")? * 1000,
    })
}
