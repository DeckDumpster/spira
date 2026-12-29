//! The jobs an executor's adapter is sent: the one definition the controller emits and
//! [`crate::worker`] decodes.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::executor::build_contract;
use crate::run::BatchJob;
use crate::spool::AttrJob;

/// The `run` and `start` job. An optional field is present as `null`, never left out, and a key
/// this build does not know is refused, so neither side drops an input silently.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BatchSpec {
    pub commit: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub suites: Option<String>,
    pub maxpar: u32,
    #[serde(deserialize_with = "Option::deserialize")]
    pub toolchain: Option<String>,
    pub components: Vec<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub cache_home: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub testenv_registry: Option<String>,
    pub setup_alarm_secs: u64,
    pub cap_secs: u64,
    pub testenv_limits: String,
    pub pids_limit: u64,
    pub testenv_network: String,
    pub testenv_fixture_security: Vec<String>,
    pub tailscale: bool,
    pub post_guard_secs: u64,
    pub lint: bool,
    #[serde(deserialize_with = "Option::deserialize")]
    pub image_tag: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub ci_entry: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub ci_image: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub ci_workdir: Option<String>,
    pub fences: String,
    pub deny_list: String,
    pub only: String,
    pub round_batch: String,
    pub members: Vec<String>,
    #[serde(default)]
    pub upgrade_members: Vec<String>,
    pub sccache_endpoint: String,
    pub check_sccache_endpoint: String,
    /// The pass's name, for an ordinary round; the host's own config names the store.
    #[serde(deserialize_with = "Option::deserialize")]
    pub resume_pass: Option<String>,
    pub contract: String,
}

impl BatchSpec {
    /// `pass` names the executor pass; only a job with no `ci_entry` (so no policy run) carries it.
    pub fn of(job: &BatchJob, pass: &str) -> BatchSpec {
        BatchSpec {
            commit: job.round_sha.clone(),
            suites: job.suites.clone(),
            maxpar: job.maxpar,
            toolchain: job.toolchain.clone(),
            components: job.components.clone(),
            cache_home: job.cache_home.clone(),
            testenv_registry: job.testenv_registry.clone(),
            setup_alarm_secs: job.setup_alarm_secs,
            cap_secs: job.cap_secs,
            testenv_limits: job.testenv_limits.clone(),
            pids_limit: job.pids_limit,
            testenv_network: job.testenv_network.name().to_string(),
            testenv_fixture_security: job.testenv_security.words(),
            tailscale: job.tailscale,
            post_guard_secs: job.post_guard_secs,
            lint: job.lint,
            image_tag: job.image_tag.clone(),
            ci_entry: job.ci_entry.clone(),
            ci_image: job.ci_image.clone(),
            ci_workdir: job.ci_workdir.clone(),
            fences: job.fences.clone(),
            deny_list: job.deny_list.clone(),
            only: job.only.clone(),
            round_batch: job.round_batch.clone(),
            members: job.members.clone(),
            upgrade_members: job.upgrade_members.clone(),
            sccache_endpoint: job.sccache_endpoint.clone(),
            check_sccache_endpoint: job.check_sccache_endpoint.clone(),
            resume_pass: job.ci_entry.is_none().then(|| pass.to_string()),
            contract: build_contract(),
        }
    }
}

/// The `attr` job. `build` is the spool protocol's word.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttrSpec {
    pub job: String,
    pub name: String,
    pub suites: String,
    pub build: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub toolchain: Option<String>,
    pub contract: String,
}

impl AttrSpec {
    pub fn of(job: &AttrJob) -> AttrSpec {
        AttrSpec {
            job: job.job.clone(),
            name: job.mirror_ref.clone(),
            suites: job.suites.clone(),
            build: job.build.word().to_string(),
            toolchain: job.toolchain.clone(),
            contract: build_contract(),
        }
    }
}

pub(crate) fn to_json<T: Serialize>(spec: &T) -> String {
    serde_json::to_string(spec).expect("a job holds strings, numbers and booleans alone")
}

/// Decodes a job this build may run. The contract is judged before the fields, so a job from
/// another build is named as that and not as a missing or unknown key.
pub fn decode<T: DeserializeOwned>(body: &str) -> Result<T, String> {
    let value: serde_json::Value =
        serde_json::from_str(body).map_err(|e| format!("the job on stdin is not JSON: {e}"))?;
    let ours = build_contract();
    let release = env!("CARGO_PKG_VERSION");
    let theirs = value.get("contract").and_then(|c| c.as_str());
    if theirs != Some(ours.as_str()) {
        let said = match theirs {
            Some(c) => format!("was built by a controller with driver contract {c}"),
            None => "carries no driver contract".to_string(),
        };
        let wanted = theirs.map_or_else(
            || "the controller's contract".to_string(),
            |c| format!("the controller's contract {c}"),
        );
        return Err(format!(
            "DRIVER-INCOMPATIBLE: the job {said}, and this worker (release {release}) has contract {ours}; install a round driver of {wanted} on this host"
        ));
    }
    serde_json::from_value(value).map_err(|e| {
        format!(
            "DRIVER-INCOMPATIBLE: the job on stdin is not the shape this worker (release {release}) reads: {e}; install a round driver of the controller's release on this host"
        )
    })
}
