//! `deploy.verdict.observe`: the forge tips and deploy runs of the mapped repositories, read for the
//! carry the decider hands the request.

mod reads;
mod runs;

pub use deciders::deploy_verdict::{DeployRun, RepoObs, Run};
pub use reads::{pr_snapshot, PrTarget, Rev};
