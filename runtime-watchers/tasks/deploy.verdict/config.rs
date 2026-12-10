use deciders::deploy_verdict::Config;
use crate::config::Read;

pub type Pinned = Config;

pub fn read(r: &Read) -> Result<Pinned, String> {
    Ok(Config {
        deploy_giveup_secs: r.secs("SPIRA_PR_DEPLOY_GIVEUP")?,
    })
}
