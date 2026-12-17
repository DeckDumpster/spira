//! Keeping a product brief current: what a landing leaves wrong in it, judged from the brief's
//! text and two trees. It proposes brief text and edits nothing. A Surfaces path the landing made
//! untrue is corrected by the steward with no ask; every other change commits on the operator's answer.

use serde::{Deserialize, Serialize};

use crate::brief;
use crate::change_pass::under;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Pointer,
    /// A pointer only Surfaces names, which the steward corrects itself.
    Surfaces,
    Surface,
    Departure,
    Ruling,
}

impl Kind {
    pub fn word(self) -> &'static str {
        match self {
            Kind::Pointer => "pointer",
            Kind::Surfaces => "surfaces",
            Kind::Surface => "surface",
            Kind::Departure => "departure",
            Kind::Ruling => "ruling",
        }
    }
}

/// One change to the brief a landing calls for. `key` names it for as long as it stands, so the
/// same fault seen by a later landing is the same amendment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Amendment {
    pub kind: Kind,
    pub key: String,
    pub subject: String,
    pub why: String,
    /// The whole brief as proposed; `None` when the fix is a judgement.
    pub text: Option<String>,
    /// The paths of the surfaces it concerns, which stay under the change pass while it is open.
    pub covers: Vec<String>,
}

/// Whether Surfaces or Conventions already list `path` or something above it.
pub fn is_listed(text: &str, path: &str) -> bool {
    brief::listed(text).iter().any(|l| under(l, path))
}

#[cfg(test)]
mod tests;
