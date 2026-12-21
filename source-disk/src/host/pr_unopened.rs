//! The certified items of each repository that lands by pull request that have waited past the
//! window with no pull request open, pushed on every sentinel pass. The forge is asked only about a
//! repository that holds such a row.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use spira_otel::metrics::{MetricsSink, Point};
use spira_store::history::epoch;
use spira_store::lc_call::LcClient;

use super::pressure::wall_now;
use crate::sentinel::Env;

pub const SINCE_SERIES: &str = "spira_pr_unopened_since";
pub const BOUND_SERIES: &str = "spira_pr_unopened_bound_seconds";
const CARRY: &str = "pr-unopened.json";
/// The most the window may be, whatever the key says.
const WINDOW_CAP_SECS: u64 = 30 * 60;

/// Repository to item to when it was certified.
type Told = BTreeMap<String, BTreeMap<String, u64>>;

/// Each pull-request repository's certified rows older than `bound`, every such repository named.
fn old(pr_repos: &BTreeMap<String, String>, listed: &str, bound: u64, now: u64) -> Option<Told> {
    let rows: Vec<serde_json::Value> = serde_json::from_str(listed.trim()).ok()?;
    let mut by: Told = pr_repos
        .keys()
        .map(|r| (r.clone(), BTreeMap::new()))
        .collect();
    for row in &rows {
        let (Some(repo), Some(id), Some(since)) = (
            row["repo"].as_str(),
            row["bead_id"].as_str(),
            epoch(row, "since"),
        ) else {
            continue;
        };
        if now.saturating_sub(since) >= bound {
            if let Some(items) = by.get_mut(repo) {
                items.insert(id.into(), since);
            }
        }
    }
    Some(by)
}

/// What to say now and remember: a repository whose pull requests `open` cannot list keeps what it
/// was told, and an item no longer waiting is told 0 once.
fn step(
    carry: &Told,
    old: Told,
    open: &dyn Fn(&str) -> Option<BTreeSet<String>>,
) -> (Told, Vec<(String, String, u64)>) {
    let mut next = carry.clone();
    let mut samples = Vec::new();
    for (repo, mut items) in old {
        if !items.is_empty() {
            let Some(branches) = open(&repo) else {
                continue;
            };
            items.retain(|id, _| !branches.contains(&format!("spira/{id}")));
        }
        for (id, since) in &items {
            samples.push((repo.clone(), id.clone(), *since));
        }
        for id in carry.get(&repo).into_iter().flat_map(BTreeMap::keys) {
            if !items.contains_key(id) {
                samples.push((repo.clone(), id.clone(), 0));
            }
        }
        next.insert(repo, items);
    }
    next.retain(|_, items| !items.is_empty());
    (next, samples)
}

/// The head branches `forge pr-list-mine` names, one `<number> <branch>` a line.
fn branches_of(listed: &str) -> BTreeSet<String> {
    listed
        .lines()
        .filter_map(|l| Some(l.split_once(' ')?.1.trim().to_string()))
        .collect()
}

fn push(sink: &MetricsSink, samples: &[(String, String, u64)], bound: u64) {
    for (repo, item, since) in samples {
        sink.push(
            &[Point::Gauge {
                name: SINCE_SERIES,
                value: *since as f64,
            }],
            &[("repo", repo), ("item", item)],
        );
    }
    sink.push(
        &[Point::Gauge {
            name: BOUND_SERIES,
            value: bound as f64,
        }],
        &[],
    );
}

pub fn push_for(env: &Env) {
    let (Ok(run), Ok(mins), Ok(roots)) = (
        (env.cfg)("SPIRA_RUN"),
        (env.cfg)("SPIRA_PR_STALL_MINS"),
        env.repos.roots(),
    ) else {
        return;
    };
    let Ok(mins) = mins.trim().parse::<u64>() else {
        return;
    };
    let bound = WINDOW_CAP_SECS.min(mins.saturating_mul(60));
    let pr_repos: BTreeMap<String, String> = roots
        .into_iter()
        .filter(|(name, _)| env.repos.is_pr(name).unwrap_or(false))
        .collect();
    let listed = LcClient::configured().and_then(|c| {
        c.answer(&["list", "--state", "CERTIFIED"])
            .map_err(|e| e.to_string())
    });
    let Some(old) = listed
        .ok()
        .and_then(|l| old(&pr_repos, &l, bound, wall_now().max(0) as u64))
    else {
        return;
    };
    let path = Path::new(&run).join(CARRY);
    let carry: Told = std::fs::read_to_string(&path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    let (next, samples) = step(&carry, old, &|repo| {
        let root = Path::new(pr_repos.get(repo)?);
        forge::client::call("pr-list-mine", root, &[], None)
            .stdout()
            .map(|out| branches_of(&out))
    });
    let written = serde_json::to_string(&next)
        .map_err(std::io::Error::from)
        .and_then(|t| std::fs::write(&path, t));
    if let Err(e) = written {
        eprintln!("source-disk: {}: {e}", path.display());
    }
    let endpoint = (env.cfg)("SPIRA_METRICS_ENDPOINT").ok();
    push(
        &spira_otel::metrics::sink_for(endpoint.as_deref(), crate::NAME),
        &samples,
        bound,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repos() -> BTreeMap<String, String> {
        [("alpha".to_string(), "checkout".to_string())].into()
    }

    fn listed(rows: &[(&str, &str, u64)]) -> String {
        serde_json::Value::from(
            rows.iter()
                .map(|(id, repo, since)| {
                    serde_json::json!({"bead_id": id, "repo": repo, "since": since})
                })
                .collect::<Vec<_>>(),
        )
        .to_string()
    }

    #[test_id(tm2k8rc)]
    #[test]
    fn only_an_old_certified_item_of_a_pull_request_repository_with_none_open_is_told() {
        let rows = listed(&[
            ("sp-shut", "alpha", 100),
            ("sp-open", "alpha", 100),
            ("sp-young", "alpha", 950),
            ("sp-push", "beta", 100),
        ]);
        let open = |_: &str| Some(branches_of("7 spira/sp-open\n"));
        let looked = old(&repos(), &rows, 600, 1000).unwrap();
        let (carry, samples) = step(&Told::new(), looked, &open);
        assert_eq!(samples, [("alpha".to_string(), "sp-shut".to_string(), 100)]);

        let gone = old(&repos(), "[]", 600, 1100).unwrap();
        let (carry, samples) = step(&carry, gone, &|_| panic!("nothing waits"));
        assert_eq!(samples, [("alpha".to_string(), "sp-shut".to_string(), 0)]);
        assert_eq!(carry, Told::new());
    }

    #[test_id(th6w3qx)]
    #[test]
    fn a_forge_that_cannot_list_says_nothing_and_keeps_what_was_told() {
        let carry: Told = [("alpha".to_string(), [("sp-a".to_string(), 100)].into())].into();
        let looked = old(&repos(), &listed(&[("sp-b", "alpha", 100)]), 600, 1000).unwrap();
        let (next, samples) = step(&carry, looked, &|_| None);
        assert_eq!(samples, []);
        assert_eq!(next, carry);
    }
}
