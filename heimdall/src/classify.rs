//! One firing cause, as every classifier reports it.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct Firing {
    pub key: String,
    pub title: String,
    pub evidence: String,
}
