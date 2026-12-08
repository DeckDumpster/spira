//! What `spira-lc incoming-hold` answers, read by `world`.

use serde::{Deserialize, Serialize};

/// The switch while it is on.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Switch {
    pub owner: String,
    pub why: String,
    /// Epoch seconds it was turned on.
    pub since: i64,
    /// An ISO date or instant. Passing it lifts nothing.
    pub review_by: String,
}

/// `incoming-hold show`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Shown {
    pub on: Option<Switch>,
    pub overdue: bool,
    /// Holds the switch placed that still stand as it placed them.
    pub standing: usize,
    /// Every id the switch placed a hold on that no release has settled.
    pub marked: Vec<String>,
}

/// `incoming-hold lift <id>`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "kebab-case")]
pub enum Lift {
    Lifted,
    Left { why: String },
}
