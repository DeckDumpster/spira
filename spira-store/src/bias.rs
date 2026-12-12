//! What `spira-lc bias show` answers, read by the `bias` program.

use serde::{Deserialize, Serialize};

/// The row `bias/current`: the operator's order of groups.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Bias {
    pub rules: Vec<String>,
    pub set_by: String,
    /// Epoch seconds it was set.
    pub set_at: i64,
}

/// One group of the bias, or `rest`, as `bias groups` counts it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GroupLine {
    /// The rule, or `rest`.
    pub group: String,
    /// Items the rule matches whose state is not LANDED, SUPERSEDED, DROPPED or DONE.
    pub matched: usize,
    /// Of those, the ones the claim view rates claimable.
    pub claimable: usize,
    /// Seconds the longest claimable one has been READY or REWORK.
    pub longest_wait_s: Option<i64>,
}

/// The group the next claim goes to, and why.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NextClaim {
    pub group: String,
    pub reason: String,
}

/// What `spira-lc bias groups` answers.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Standing {
    pub groups: Vec<GroupLine>,
    pub next: Option<NextClaim>,
}
