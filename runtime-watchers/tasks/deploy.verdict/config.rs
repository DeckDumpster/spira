use super::DeployVerdict;
use crate::config::Read;

pub type Pinned = DeployVerdict;

pub fn read(r: &Read) -> Result<Pinned, String> {
    Ok(DeployVerdict {
        deploy_giveup_secs: r.secs("SPIRA_PR_DEPLOY_GIVEUP")?,
    })
}
