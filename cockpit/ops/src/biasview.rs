//! The bias as the ops pane and loom's lifecycle page show it: one reading of `spira-lc
//! claimable`, grouped by the function the builder's claim sorts with.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use spira_claim::rank::{self, Grouping, ReadyRow};
use spira_store::bias::Bias;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BiasRead {
    pub bias: Bias,
    /// The content of each READY or REWORK item the claim view judged.
    pub rows: Vec<ReadyRow>,
    /// The content of the parents of those, which a child's group is read from.
    pub parents: BTreeMap<String, ReadyRow>,
}

/// Whether `spira-lc bias show` answered a bias; the cheap read that gates the `claimable` one.
pub fn is_set(show: &str) -> Result<bool, String> {
    let v: serde_json::Value =
        serde_json::from_str(show.trim()).map_err(|e| format!("bias show: not JSON: {e}"))?;
    Ok(!v.is_null())
}

impl BiasRead {
    /// The bias in `claimable`'s answer, or `None` when no bias is set.
    pub fn from_claimable(text: &str) -> Result<Option<BiasRead>, String> {
        let v: serde_json::Value =
            serde_json::from_str(text.trim()).map_err(|e| format!("claimable: not JSON: {e}"))?;
        let Some(bias) = v.get("bias").filter(|b| !b.is_null()) else {
            return Ok(None);
        };
        let bias: Bias =
            serde_json::from_value(bias.clone()).map_err(|e| format!("claimable: bias: {e}"))?;
        if let Some(why) = v["content_error"].as_str() {
            return Err(format!("claimable: content unreadable: {why}"));
        }
        let content: Vec<serde_json::Value> = v["beads"]
            .as_array()
            .map(|beads| {
                beads
                    .iter()
                    .filter_map(|b| b.get("content").filter(|c| !c.is_null()).cloned())
                    .collect()
            })
            .unwrap_or_default();
        let ready = |vals: Vec<serde_json::Value>| {
            rank::parse_ready(&serde_json::Value::Array(vals).to_string())
        };
        let rows = ready(content).map_err(|e| format!("claimable: content: {e}"))?;
        let parents = ready(v["parents"].as_array().cloned().unwrap_or_default())
            .map_err(|e| format!("claimable: parents: {e}"))?;
        Ok(Some(BiasRead {
            bias,
            rows,
            parents: parents.into_iter().map(|r| (r.id.clone(), r)).collect(),
        }))
    }

    /// The place of `id`'s group in the bias; `rest` (one past the last rule) for an item the
    /// claim view carried no content for.
    pub fn position(&self, id: &str) -> usize {
        let grouping = Grouping {
            rules: &self.bias.rules,
            parents: &self.parents,
        };
        self.rows
            .iter()
            .find(|r| r.id == id)
            .map_or(self.bias.rules.len(), |r| grouping.position(r, &self.rows))
    }

    pub fn group(&self, id: &str) -> String {
        self.bias
            .rules
            .get(self.position(id))
            .map_or("rest", String::as_str)
            .to_string()
    }

    fn order(&self) -> String {
        self.bias
            .rules
            .iter()
            .map(String::as_str)
            .chain(["rest"])
            .collect::<Vec<_>>()
            .join(" › ")
    }

    /// `bias: <rule> › <rule> › rest`, with who set it and how long ago.
    pub fn line(&self, now: i64) -> String {
        format!(
            "bias: {} (set by {}, {} ago)",
            self.order(),
            self.bias.set_by,
            crate::lcview::age(now - self.bias.set_at)
        )
    }

    pub fn caption(&self) -> String {
        format!(
            "claim order: express, REWORK, then group ({}), then priority",
            self.order()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(trm6cb9)]
    #[test]
    fn an_unreadable_content_store_is_an_error_not_every_item_in_rest() {
        let answer = serde_json::json!({
            "bias": {"rules": ["label:a"], "set_by": "r", "set_at": 1},
            "content_error": "dolt is down", "beads": [{"bead_id": "x", "content": null}],
        });
        let err = BiasRead::from_claimable(&answer.to_string()).unwrap_err();
        assert!(err.contains("dolt is down"), "{err}");
    }
}
