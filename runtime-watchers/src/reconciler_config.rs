//! The reconciler's pinned values: what the reconciler row and the two standing duties read.

use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reconciler {
    /// The registered keys the observers read, as they stood when the service started.
    pub values: BTreeMap<String, String>,
    /// Where the harness is installed: a fact about the process, not a key.
    pub home: String,
    /// How long after a job's queued delivery its runner is judged gone.
    pub stranded_min_age_ms: u64,
}
