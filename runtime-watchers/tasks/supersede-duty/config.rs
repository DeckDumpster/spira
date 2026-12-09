use super::SupersedeDuty;
use crate::config::Read;

pub type Pinned = SupersedeDuty;

pub fn read(r: &Read) -> Result<Pinned, String> {
    Ok(SupersedeDuty {
        interval_ms: r.secs("SPIRA_RUNTIME_SUPERSEDE_DUTY_SECS")? * 1000,
    })
}
