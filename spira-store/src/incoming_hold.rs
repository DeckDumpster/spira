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

/// `incoming-hold show [--after ID]`: the switch and one page of what it holds.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Shown {
    pub on: Option<Switch>,
    pub overdue: bool,
    /// This page's holds that still stand as the switch placed them.
    pub standing: usize,
    /// This page's ids the switch placed a hold on that no release has settled.
    pub marked: Vec<String>,
    /// The `--after` of the next page; `None` on the last.
    #[serde(default)]
    pub next: Option<String>,
}

/// `incoming-hold lift <id>`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "kebab-case")]
pub enum Lift {
    Lifted,
    Left { why: String },
}
