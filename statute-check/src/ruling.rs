//! What a ruling carries beside its statute text: the decisions it answers, the questions it
//! should have answered, and, for a ruling that lives elsewhere, where. Kept under a key of its
//! own, so a reader that knows only `law-` keys is unaffected.

use serde::{Deserialize, Serialize};

pub const PREFIX: &str = "ruling-";

pub fn key(slug: &str) -> String {
    format!("{PREFIX}{slug}")
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ruling {
    /// Plain sentences for what an agent would be about to ask or do when the ruling applies.
    pub answers: Vec<String>,
    pub cases: Vec<Case>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub words: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Case {
    pub words: String,
    /// Whether these words found the ruling when the cases were last run.
    #[serde(default)]
    pub found: bool,
}

impl Ruling {
    pub fn parse(text: &str) -> Result<Ruling, String> {
        serde_json::from_str(text).map_err(|e| e.to_string())
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// The text of a ruling entered by pointer; `None` for one that only annotates a statute.
    pub fn pointed_text(&self) -> Option<String> {
        let at = self.at.as_deref()?;
        let words = self.words.as_deref().unwrap_or_default();
        Some(format!("{words}\nRuled in: {at}"))
    }
}
