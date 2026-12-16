//! The unheld items waiting on each registered repository, their count and the start of the oldest
//! wait, pushed on every sentinel pass.

use std::collections::BTreeMap;

use spira_otel::metrics::{MetricsSink, Point};
use spira_store::lc_call::LcClient;

use super::pressure::wall_now;
use crate::sentinel::Env;

pub const SERIES: &str = "spira_landing_waiting";
pub const SINCE_SERIES: &str = "spira_landing_waiting_since";
const WAITING_STATES: [&str; 3] = ["SUBMITTED", "CERTIFIED", "IN_DELIVERY"];

#[derive(Clone, Copy, Default)]
struct Waiting {
    count: u64,
    oldest: Option<u64>,
}

fn secs(v: &serde_json::Value) -> Option<u64> {
    v.as_u64().or_else(|| v.as_str()?.parse().ok())
}

/// A row with no time of entry reads as waiting since the epoch, so it can only page sooner.
fn began(row: &serde_json::Value) -> u64 {
    let entered = secs(&row["waiting_since"]).or_else(|| secs(&row["since"]));
    entered.max(secs(&row["unheld_at"])).unwrap_or(0)
}

/// Each of `repos` with the unheld items `listed` holds waiting on it; none when the rows do not read.
fn waiting(repos: &[String], listed: &str) -> Option<BTreeMap<String, Waiting>> {
    let rows: Vec<serde_json::Value> = serde_json::from_str(listed.trim()).ok()?;
    let mut by: BTreeMap<String, Waiting> = repos
        .iter()
        .map(|r| (r.clone(), Waiting::default()))
        .collect();
    for row in &rows {
        let waits = row["state"]
            .as_str()
            .is_some_and(|s| WAITING_STATES.contains(&s))
            && sentinel::model::parse_holds(row.get("holds")).is_empty();
        if let Some(w) = row["repo"].as_str().and_then(|r| by.get_mut(r)) {
            if waits {
                let start = began(row);
                w.count += 1;
                w.oldest = Some(w.oldest.map_or(start, |o| o.min(start)));
            }
        }
    }
    Some(by)
}

/// A repository with nothing waiting is pushed `now`, so no earlier wait outlives it.
fn push(sink: &MetricsSink, repos: &[String], listed: Result<String, String>, now: u64) {
    let Some(by) = listed.ok().and_then(|l| waiting(repos, &l)) else {
        return;
    };
    for (repo, w) in by {
        sink.push(
            &[
                Point::Gauge {
                    name: SERIES,
                    value: w.count as f64,
                },
                Point::Gauge {
                    name: SINCE_SERIES,
                    value: w.oldest.unwrap_or(now) as f64,
                },
            ],
            &[("repo", &repo)],
        );
    }
}

/// Pushes both series for every registered repository; a pass that cannot read pushes neither.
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
    push(&sink, &repos, listed, wall_now().max(0) as u64);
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
        series(got, SERIES, repo)
    }

    fn series(got: &[fixture::Sample], name: &str, repo: &str) -> Vec<f64> {
        got.iter()
            .filter(|s| s.name == name && s.labels.get("repo").map(String::as_str) == Some(repo))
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
        let ((), got) = fixture::capture(|s| push(s, &repos(), Ok(listed), 900));
        assert_eq!(value_of(&got, "alpha"), [2.0]);
        assert_eq!(value_of(&got, "beta"), [0.0]);
    }

    #[test_id(t51vbzz)]
    #[test]
    fn each_repository_is_pushed_with_when_its_oldest_unheld_item_began_to_wait() {
        let stamped = |id: &str, state: &str, holds: &[&str], since: u64, waiting: u64| {
            let mut r = row(id, state, holds, "alpha");
            r["since"] = since.to_string().into();
            r["waiting_since"] = waiting.into();
            r
        };
        let mut lifted = stamped("a4", "SUBMITTED", &[], 50, 50);
        lifted["unheld_at"] = 700.into();
        let listed = serde_json::json!([
            stamped("a1", "CERTIFIED", &[], 500, 100),
            stamped("a2", "SUBMITTED", &[], 300, 300),
            stamped("a3", "SUBMITTED", &["ask"], 10, 10),
            lifted,
        ])
        .to_string();
        let ((), got) = fixture::capture(|s| push(s, &repos(), Ok(listed), 900));
        let since = |repo: &str| series(&got, "spira_landing_waiting_since", repo);
        assert_eq!(since("alpha"), [100.0]);
        assert_eq!(since("beta"), [900.0]);
        assert_eq!(value_of(&got, "alpha"), [3.0]);
    }

    #[test_id(tuz54dt)]
    #[test]
    fn a_read_that_fails_pushes_no_count_for_any_repository() {
        let ((), got) = fixture::capture(|s| {
            push(s, &repos(), Err("store down".into()), 900);
            push(s, &repos(), Ok("not json".into()), 900);
            s.push(
                &[Point::Gauge {
                    name: "control",
                    value: 1.0,
                }],
                &[],
            );
        });
        assert!(got.iter().any(|s| s.name == "control"));
        assert!(
            got.iter()
                .all(|s| s.name != SERIES && s.name != "spira_landing_waiting_since"),
            "{got:?}"
        );
    }
}
