//! The count of unheld items waiting on each registered repository, pushed on every sentinel pass.

use std::collections::BTreeMap;

use spira_otel::metrics::{MetricsSink, Point};
use spira_store::lc_call::LcClient;

use crate::sentinel::Env;

pub const SERIES: &str = "spira_landing_waiting";
const WAITING_STATES: [&str; 3] = ["SUBMITTED", "CERTIFIED", "IN_DELIVERY"];

/// Each of `repos` with the unheld items `listed` holds waiting on it; none when the rows do not read.
fn counts(repos: &[String], listed: &str) -> Option<BTreeMap<String, u64>> {
    let rows: Vec<serde_json::Value> = serde_json::from_str(listed.trim()).ok()?;
    let mut by: BTreeMap<String, u64> = repos.iter().map(|r| (r.clone(), 0)).collect();
    for row in &rows {
        let waiting = row["state"]
            .as_str()
            .is_some_and(|s| WAITING_STATES.contains(&s))
            && sentinel::model::parse_holds(row.get("holds")).is_empty();
        if let Some(n) = row["repo"].as_str().and_then(|r| by.get_mut(r)) {
            *n += u64::from(waiting);
        }
    }
    Some(by)
}

fn push(sink: &MetricsSink, repos: &[String], listed: Result<String, String>) {
    let Some(by) = listed.ok().and_then(|l| counts(repos, &l)) else {
        return;
    };
    for (repo, n) in by {
        sink.push(
            &[Point::Gauge {
                name: SERIES,
                value: n as f64,
            }],
            &[("repo", &repo)],
        );
    }
}

/// Pushes the count for every registered repository; a pass that cannot read pushes none.
pub fn push_for(env: &Env) {
    let Ok(roots) = env.repos.roots() else { return };
    let repos: Vec<String> = roots.into_iter().map(|(name, _)| name).collect();
    let sink = spira_otel::metrics::sink_for(
        (env.cfg)("SPIRA_METRICS_ENDPOINT").ok().as_deref(),
        crate::NAME,
    );
    let listed = LcClient::configured().and_then(|c| {
        c.answer(&["list", "--state", &WAITING_STATES.join(",")])
            .map_err(|e| e.to_string())
    });
    push(&sink, &repos, listed);
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_otel::metrics::fixture;

    fn row(id: &str, state: &str, holds: &[&str], repo: &str) -> serde_json::Value {
        serde_json::json!({"bead_id": id, "state": state, "holds": holds, "repo": repo})
    }

    fn repos() -> Vec<String> {
        vec!["alpha".into(), "beta".into()]
    }

    fn value_of(got: &[fixture::Sample], repo: &str) -> Vec<f64> {
        got.iter()
            .filter(|s| s.name == SERIES && s.labels.get("repo").map(String::as_str) == Some(repo))
            .map(|s| s.value)
            .collect()
    }

    #[test_id(tq5gok8)]
    #[test]
    fn each_repository_is_pushed_with_its_unheld_waiting_items_and_zero_when_none_wait() {
        let listed = serde_json::json!([
            row("a1", "SUBMITTED", &[], "alpha"),
            row("a2", "IN_DELIVERY", &[], "alpha"),
            row("a3", "CERTIFIED", &["ask"], "alpha"),
            row("a4", "READY", &[], "alpha"),
        ])
        .to_string();
        let ((), got) = fixture::capture(|s| push(s, &repos(), Ok(listed)));
        assert_eq!(value_of(&got, "alpha"), [2.0]);
        assert_eq!(value_of(&got, "beta"), [0.0]);
    }

    #[test_id(tuz54dt)]
    #[test]
    fn a_read_that_fails_pushes_no_count_for_any_repository() {
        let ((), got) = fixture::capture(|s| {
            push(s, &repos(), Err("store down".into()));
            push(s, &repos(), Ok("not json".into()));
            s.push(
                &[Point::Gauge {
                    name: "control",
                    value: 1.0,
                }],
                &[],
            );
        });
        assert!(got.iter().any(|s| s.name == "control"));
        assert!(got.iter().all(|s| s.name != SERIES), "{got:?}");
    }
}
