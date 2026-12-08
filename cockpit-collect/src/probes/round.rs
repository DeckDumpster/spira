//! The round history the in-flight rows are read from: `spira-lc list --batches` from the store
//! views. `?` is CANNOT TELL, never an idle pane.

use serde_json::Value;

/// `queue batch show --repo <repo>`, read from the store's views in-process and shared across
/// panes like the lifecycle reads; `None` when the views cannot tell.
pub(super) fn batch_show(repo: &str) -> Option<String> {
    super::lc::shared_live(&format!("batch-show-{repo}"), || {
        crate::store::batch_show(repo)
    })
}

pub(super) fn list_batches() -> Option<String> {
    super::lc::shared_live("batches", list_batches_live)
}

/// `list --batches`, from the store views when the process keeps the store's watch.
pub fn list_batches_live() -> Option<String> {
    if let Some(held) = store_view::shared() {
        return held
            .answer(&["list", "--batches"])
            .ok()
            .filter(|r| r.value.code == 0)
            .map(|r| r.value.out);
    }
    let client = spira_store::lc_call::LcClient::configured().ok()?;
    crate::store::answer_on(&client, &["list", "--batches"])
}

pub struct Progress {
    pub done: usize,
    pub total: Option<usize>,
}

pub struct Batch {
    pub id: String,
    pub repo: String,
    pub progress: Option<Progress>,
    pub state: String,
    pub opened_at: i64,
}

fn int(v: Option<&Value>) -> Option<i64> {
    match v? {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn text(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or("").to_string()
}

/// The pass's live counts as `round-vm` publishes them onto the batch row: `done` and `total`.
fn progress_of(p: &Value) -> Option<Progress> {
    let done = p.get("done")?.as_u64()? as usize;
    let total = p.get("total").and_then(Value::as_u64).map(|t| t as usize);
    Some(Progress { done, total })
}

pub fn parse_batches(raw: &str) -> Option<Vec<Batch>> {
    let Value::Array(rows) = serde_json::from_str::<Value>(raw).ok()? else {
        return None;
    };
    Some(
        rows.iter()
            .map(|r| Batch {
                id: text(r, "batch_id"),
                repo: text(r, "repo"),
                progress: r.get("progress").and_then(progress_of),
                state: text(r, "state"),
                opened_at: int(r.get("opened_at")).unwrap_or(0),
            })
            .collect(),
    )
}

pub(super) fn terminal(state: &str) -> bool {
    matches!(state, "LANDED" | "SETTLED" | "ABANDONED")
}

pub fn phase(state: &str) -> &'static str {
    match state {
        "STAGED" => "staged",
        "OPEN" => "merging",
        "CI_RUNNING" => "certifying",
        "GREEN" => "landing",
        "ATTRIBUTING" => "attributing",
        "REBUILDING" => "rebuilding",
        _ => "?",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tlt9886)]
    #[test]
    fn each_open_state_has_a_phase() {
        for (s, p) in [
            ("OPEN", "merging"),
            ("CI_RUNNING", "certifying"),
            ("GREEN", "landing"),
            ("ATTRIBUTING", "attributing"),
            ("REBUILDING", "rebuilding"),
        ] {
            assert_eq!(phase(s), p);
        }
    }

    #[test_id(t5lafuy)]
    #[test]
    fn a_batch_row_parses_to_its_repo_state_open_time_and_pass_progress() {
        let raw = r#"[{"batch_id":"b-1","repo":"r","state":"CI_RUNNING","opened_at":"1000","progress":{"done":4,"total":10}},{"batch_id":"b-2","repo":"r","state":"LANDED"}]"#;
        let b = parse_batches(raw).unwrap();
        assert_eq!(
            (
                b[0].id.as_str(),
                b[0].repo.as_str(),
                b[0].state.as_str(),
                b[0].opened_at
            ),
            ("b-1", "r", "CI_RUNNING", 1000)
        );
        assert_eq!(
            b[0].progress.as_ref().map(|p| (p.done, p.total)),
            Some((4, Some(10)))
        );
        assert!(b[1].progress.is_none() && terminal(&b[1].state));
        assert!(
            parse_batches("{}").is_none(),
            "a reply that is not a list is cannot-tell"
        );
    }
}
