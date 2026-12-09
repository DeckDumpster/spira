use super::WriterGrants;
use crate::config::Read;

pub type Pinned = WriterGrants;

pub fn read(r: &Read) -> Result<Pinned, String> {
    Ok(WriterGrants {
        interval_ms: r.secs("SPIRA_RUNTIME_WRITER_GRANTS_SECS")? * 1000,
    })
}
