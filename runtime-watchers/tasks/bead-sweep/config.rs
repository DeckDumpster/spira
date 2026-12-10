use crate::config::Read;
use deciders::bead_sweep::Config;

pub type Pinned = Config;

pub fn read(r: &Read) -> Result<Pinned, String> {
    Ok(Config {
        interval_ms: r.secs("SPIRA_RUNTIME_BEAD_SWEEP_SECS")? * 1000,
        ask_label: (r.get)("SPIRA_ASK_LABEL")?,
        home_repo: r.home_repo.clone(),
        hold_min: r.secs("SPIRA_BEAD_SWEEP_HOLD_MIN")?,
        rework_min: r.secs("SPIRA_BEAD_SWEEP_REWORK_MIN")?,
        cert_min: r.secs("SPIRA_BEAD_SWEEP_CERT_MIN")?,
        wait_min: r.secs("SPIRA_BEAD_SWEEP_WAIT_MIN")?,
        batch_min: r.secs("SPIRA_BEAD_SWEEP_BATCH_MIN")?,
        stop_review_secs: r.secs("SPIRA_SCOPED_STOP_REVIEW_SECS")?,
    })
}
