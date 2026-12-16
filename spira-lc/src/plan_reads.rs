//! The plan of a bound item as the service reads it, for the review of its change.

use ::bead::plan::{resolve, Reads};
use serde_json::Value;

/// [`resolve`]'s reads, over the served content store and the lifecycle rows.
struct Served;

fn content(args: &[&str]) -> Result<Value, String> {
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    let text = crate::content_sql::served()?
        .read(&args)
        .map_err(|f| f.text().to_string())?;
    serde_json::from_str(text.trim()).map_err(|e| format!("not JSON: {e}"))
}

fn listed(flag: &str, value: &str) -> Result<Vec<Value>, String> {
    content(&["list", "--all", "--limit", "0", flag, value, "--json"])?
        .as_array()
        .cloned()
        .ok_or_else(|| "the answer is not a list".to_string())
}

impl Reads for Served {
    fn item(&self, id: &str) -> Result<Value, String> {
        content(&["show", id, "--json"])
    }

    fn drafted_by(&self, request: &str) -> Result<Vec<Value>, String> {
        let field = format!("{}={request}", ::bead::DRAFTED_BY_KEY);
        listed("--metadata-field", &field)
    }

    fn children(&self, epic: &str) -> Result<Vec<Value>, String> {
        listed("--parent", epic)
    }

    fn state(&self, id: &str) -> Result<String, String> {
        Ok(crate::plane::bead(id)
            .map_err(|e| format!("{e:?}"))?
            .map_or_else(
                || "no lifecycle row".to_string(),
                |row| row.state.as_str().to_string(),
            ))
    }

    fn design(&self, path: &str) -> Result<Option<String>, String> {
        ::bead::read_design(&spira_config::process::cfg("SPIRA_WIKI")?, path)
    }
}

/// `id`'s plan followed by its notes; empty for an item that is part of nothing larger.
pub(crate) fn for_review(id: &str) -> Result<String, String> {
    let plan = resolve(id, &Served).section();
    if plan.is_empty() {
        return Ok(plan);
    }
    let notes = crate::bd::notes(id)?;
    let notes = match notes.trim() {
        "" => "(none)",
        notes => notes,
    };
    Ok(format!("{plan}\n## The item's notes\n\n{notes}\n"))
}
