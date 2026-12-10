//! The carried state a pass judges from, and the `reconciler-status` row each verdict is recorded as.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::core::{HysteresisState, RawStatus, Verdict};

pub type StateMap = BTreeMap<String, HysteresisState>;

/// Which streak (`since`) each invariant last alerted for — the persisted half of
/// [`crate::alert::should_alert`]'s dedup, shared by every caller of the alert path
/// (reconciler-flow among them) instead of each keeping its own copy of this file
/// format.
pub type AlertedSinceMap = BTreeMap<String, u64>;

/// One `reconciler-status` row, owned so a decision made in one place can be pushed from another.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StatusRecord {
    pub key: String,
    pub status: String,
    pub desired: Option<String>,
    pub observed: Option<String>,
    pub reason: Option<String>,
    pub since: Option<u64>,
    pub is_gap: bool,
    pub just_closed: bool,
    pub remedy_failed: bool,
}

pub fn status_record(key: &str, verdict: &Verdict) -> StatusRecord {
    let (status, desired, observed, reason) = match &verdict.status {
        RawStatus::Satisfied => ("satisfied", None, None, None),
        RawStatus::Gap {
            desired, observed, ..
        } => ("gap", Some(desired.clone()), Some(observed.clone()), None),
        RawStatus::Unobservable { reason } => ("unobservable", None, None, Some(reason.clone())),
        RawStatus::Deliberate { reason } => ("deliberate", None, None, Some(reason.clone())),
    };
    StatusRecord {
        key: key.to_string(),
        status: status.to_string(),
        desired,
        observed,
        reason,
        since: verdict.since,
        is_gap: verdict.is_gap,
        just_closed: verdict.just_closed,
        remedy_failed: verdict.remedy_failed,
    }
}
