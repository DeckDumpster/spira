//! Which lanes of each repository are deliberately stopped, and when a stop that held its landing
//! last lifted, pushed on every sentinel pass. A stopped world stops every lane; the `pr` lane is
//! the landing task's forge walk. Stops that cannot be read push nothing, so no wait is excused.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use spira_config::scoped_stop::{repo_stops_strict, RepoStop};
use spira_otel::metrics::{MetricsSink, Point};

use super::pressure::wall_now;
use crate::sentinel::Env;

pub const STOPPED_SERIES: &str = "spira_lane_stopped";
pub const RESUMED_SERIES: &str = "spira_lane_resumed_at";
const LANES: [&str; 4] = ["claims", "rounds", "publish", "land"];
/// The lanes whose stop holds a waiting item where it is.
const HOLDING: [&str; 3] = ["rounds", "land", "pr"];
const CARRY: &str = "lanes.json";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Repo {
    pub held: bool,
    pub resumed_at: u64,
}

pub struct World<'a> {
    pub stopped: bool,
    pub stops: &'a [RepoStop],
    pub forge_enabled: bool,
}

/// Each of `repos` (name, lands by pull request) with its lanes and whether each is stopped.
fn lanes(repos: &[(String, bool)], world: &World) -> BTreeMap<String, Vec<(&'static str, bool)>> {
    repos
        .iter()
        .map(|(repo, pr)| {
            let scoped = |lane: &str| {
                world
                    .stops
                    .iter()
                    .any(|s| s.repo == *repo && s.lanes.iter().any(|l| l == lane))
            };
            let mut each: Vec<(&'static str, bool)> = LANES
                .iter()
                .map(|&l| (l, world.stopped || scoped(l)))
                .collect();
            if *pr {
                each.push(("pr", world.stopped || !world.forge_enabled));
            }
            (repo.clone(), each)
        })
        .collect()
}

/// The carry after this pass: a repository that was held and is not now resumed at `now`.
fn resumed(
    carry: &BTreeMap<String, Repo>,
    lanes: &BTreeMap<String, Vec<(&'static str, bool)>>,
    now: u64,
) -> BTreeMap<String, Repo> {
    lanes
        .iter()
        .map(|(repo, each)| {
            let held = each
                .iter()
                .any(|(l, stopped)| *stopped && HOLDING.contains(l));
            let was = carry.get(repo).cloned().unwrap_or_default();
            let resumed_at = if was.held && !held {
                now
            } else {
                was.resumed_at
            };
            (repo.clone(), Repo { held, resumed_at })
        })
        .collect()
}

fn push(
    sink: &MetricsSink,
    lanes: &BTreeMap<String, Vec<(&'static str, bool)>>,
    carry: &BTreeMap<String, Repo>,
) {
    for (repo, each) in lanes {
        for (lane, stopped) in each {
            sink.push(
                &[Point::Gauge {
                    name: STOPPED_SERIES,
                    value: f64::from(u8::from(*stopped)),
                }],
                &[("repo", repo), ("lane", lane)],
            );
        }
        sink.push(
            &[Point::Gauge {
                name: RESUMED_SERIES,
                value: carry.get(repo).map_or(0, |r| r.resumed_at) as f64,
            }],
            &[("repo", repo)],
        );
    }
}

pub fn push_for(env: &Env) {
    let (Ok(run), Ok(roots), Ok(enabled)) = (
        (env.cfg)("SPIRA_RUN"),
        env.repos.roots(),
        (env.cfg)("SPIRA_BATCHER_FORGE_ENABLE"),
    ) else {
        return;
    };
    let run = Path::new(&run);
    let stops = match repo_stops_strict(run) {
        Ok(stops) => stops,
        Err(e) => return eprintln!("source-disk: {STOPPED_SERIES}: {e}"),
    };
    let repos: Vec<(String, bool)> = roots
        .into_iter()
        .map(|(name, _)| {
            let pr = env.repos.is_pr(&name).unwrap_or(false);
            (name, pr)
        })
        .collect();
    let lanes = lanes(
        &repos,
        &World {
            stopped: run.join("world.halted").is_file() || run.join("world.draining").is_file(),
            stops: &stops,
            forge_enabled: matches!(enabled.trim(), "1" | "true" | "yes"),
        },
    );
    let path = run.join(CARRY);
    let carry = std::fs::read_to_string(&path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    let next = resumed(&carry, &lanes, wall_now().max(0) as u64);
    let written = serde_json::to_string(&next)
        .map_err(std::io::Error::from)
        .and_then(|t| std::fs::write(&path, t));
    if let Err(e) = written {
        eprintln!("source-disk: {}: {e}", path.display());
    }
    let endpoint = (env.cfg)("SPIRA_METRICS_ENDPOINT").ok();
    let sink = spira_otel::metrics::sink_for(endpoint.as_deref(), crate::NAME);
    push(&sink, &lanes, &next);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stop(repo: &str, lane: &str) -> RepoStop {
        RepoStop {
            repo: repo.into(),
            lanes: vec![lane.into()],
            owner: "o".into(),
            reason: "r".into(),
            until: "u".into(),
            since: 1,
        }
    }

    #[test_id(te8s2jd)]
    #[test]
    fn a_stop_is_told_on_its_lane_and_its_lift_is_when_the_repository_resumed() {
        let repos = [("alpha".to_string(), false), ("beta".to_string(), true)];
        let stopped = |stops: &[RepoStop], world: bool, forge: bool| {
            let each = lanes(
                &repos,
                &World {
                    stopped: world,
                    stops,
                    forge_enabled: forge,
                },
            );
            let on: Vec<String> = each
                .iter()
                .flat_map(|(r, l)| {
                    l.iter()
                        .filter(|(_, s)| *s)
                        .map(move |(l, _)| format!("{r}:{l}"))
                })
                .collect();
            (each, on)
        };
        let (held, on) = stopped(&[stop("alpha", "land")], false, false);
        assert_eq!(on, ["alpha:land", "beta:pr"]);
        assert_eq!(stopped(&[], true, true).1.len(), 9);

        let carry = resumed(&BTreeMap::new(), &held, 100);
        assert_eq!(
            carry["alpha"],
            Repo {
                held: true,
                resumed_at: 0
            }
        );
        let (running, _) = stopped(&[stop("alpha", "claims")], false, true);
        let lifted = resumed(&carry, &running, 200);
        assert_eq!(
            lifted["alpha"],
            Repo {
                held: false,
                resumed_at: 200
            }
        );
        assert_eq!(
            lifted["beta"],
            Repo {
                held: false,
                resumed_at: 200
            }
        );
        assert_eq!(resumed(&lifted, &running, 300), lifted);
    }
}
