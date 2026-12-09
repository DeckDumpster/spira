use super::ReadinessDependents;
use crate::config::Read;

pub type Pinned = ReadinessDependents;

pub fn read(r: &Read) -> Result<Pinned, String> {
    Ok(ReadinessDependents {
        interval_ms: r.secs("SPIRA_RUNTIME_READINESS_DEPENDENTS_SECS")? * 1000,
    })
}
