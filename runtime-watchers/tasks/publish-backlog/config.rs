use super::PublishBacklog;
use crate::config::Read;

pub type Pinned = PublishBacklog;

pub fn read(r: &Read) -> Result<Pinned, String> {
    Ok(PublishBacklog {
        interval_ms: r.secs("SPIRA_RUNTIME_PUBLISH_BACKLOG_SECS")? * 1000,
        recheck_ms: r.secs("SPIRA_RUNTIME_PUBLISH_BACKLOG_RECHECK_SECS")? * 1000,
        max_count: r.count("SPIRA_LOCAL_BACKLOG_COUNT")?,
        max_age_secs: r.count("SPIRA_LOCAL_BACKLOG_AGE")?,
    })
}
