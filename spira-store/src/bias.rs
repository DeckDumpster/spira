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
