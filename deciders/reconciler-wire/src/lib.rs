//! What the reconciler's git, forge and broker rows and the `source-reconciler` program say to
//! each other: the readings the program answers and the steps it runs. A reading taken while the
//! world is halted or the remedies lane is stopped carries why, and no step is taken on it.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

/// The program that reads git, the forge and the broker for the rows and runs their steps.
pub const SOURCE: &str = "source-reconciler";

pub const ANCESTRY_READ: &str = "source-reconciler.ancestry.read";
pub const MERGES_READ: &str = "source-reconciler.merges.read";
pub const STRANDED_READ: &str = "source-reconciler.stranded.read";
pub const STATES_READ: &str = "source-reconciler.states.read";
/// The landing ref's fences, run by the program under its own name so it keeps its deadline: a
/// checkout and two fences over it do not fit a read's.
pub const MAIN_HEALTH_READ: &str = "reconciler.main-health.read";
pub const MAIN_HEALTH_DEADLINE_MS: u64 = 280_000;

/// `queue eject <id> --reason … <repo>`.
pub const QUEUE_EJECT: &str = "reconciler.queue.eject";
/// `forge workflow-rerun <repo> <run> --wait-cancel <secs>`.
pub const FORGE_RERUN: &str = "reconciler.forge.rerun";
/// What a rerun's deadline adds to the cancel it waits on, for the calls around it.
pub const RERUN_MARGIN_MS: u64 = 30_000;

/// The actor every store write of these rows is made under.
pub const ACTOR: &str = "reconciler";

/// A GREEN batch, as `spira-lc list --batches` names it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Batch {
    pub id: String,
    pub repo: String,
    pub version: String,
    pub head: String,
}

/// The input of [`ANCESTRY_READ`]: the GREEN batches, or why the list could not be read.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AncestryAsk {
    pub batches: Vec<Batch>,
    pub unread: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BatchSeen {
    pub batch: Batch,
    pub landref: String,
    /// Whether the batch's head is on its repository's landing ref; none when git could not say.
    pub on_ref: Option<bool>,
}

/// A batch whose repository is not mapped, or has no landing ref, is not in `batches`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AncestrySeen {
    pub held: Option<String>,
    /// The ask's `unread`, handed back.
    pub unread: Option<String>,
    pub batches: Vec<BatchSeen>,
}

/// The input of [`MERGES_READ`]: the CERTIFIED beads.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MergesAsk {
    pub certified: BTreeSet<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BranchSeen {
    pub repo: String,
    pub id: String,
    pub base: String,
    /// Whether `spira/<id>` merges onto `base`; none when git could not say.
    pub mergeable: Option<bool>,
}

/// Each CERTIFIED bead with a `spira/<id>` branch in a queued repository.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MergesSeen {
    pub held: Option<String>,
    pub branches: Vec<BranchSeen>,
}

/// The input of [`QUEUE_EJECT`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EjectStep {
    pub repo: String,
    pub id: String,
}

/// The input of [`STRANDED_READ`]: the lowercase `owner/name` of each repository whose
/// queued-job deadline has fallen due.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StrandedAsk {
    pub repos: BTreeSet<String>,
}

/// A queued job whose runner label no online runner carries.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Run {
    pub run: String,
    pub job: String,
    pub label: String,
    pub queued: String,
    pub runner: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoRuns {
    pub repo: String,
    pub path: String,
    /// Why the forge's listing could not say, when it could not.
    pub runs: Result<Vec<Run>, String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StrandedSeen {
    pub held: Option<String>,
    pub repos: Vec<RepoRuns>,
}

/// The input of [`FORGE_RERUN`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RerunStep {
    pub path: String,
    pub run: String,
    pub wait_cancel_secs: u64,
}

/// One fence's verdict on the landing ref.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Verdict {
    Passes,
    Red(String),
    /// Not judged on purpose: the release that would judge it is still activating.
    Deliberate(String),
    Unobservable(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fence {
    pub key: String,
    pub verdict: Verdict,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HealthSeen {
    pub held: Option<String>,
    pub fences: Vec<Fence>,
}

/// A retained `bead/<id>/state` value.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Said {
    pub state: String,
    pub at: Option<i64>,
}

/// Every retained state value on the broker, by bead.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StatesSeen {
    pub states: BTreeMap<String, Said>,
}
