//! `spira_round_undriven_since{repo}`, pushed on every sentinel pass.

use std::path::Path;

use runtime::units::Units;
use spira_otel::metrics::{MetricsSink, Series};
use worker_git::batcher_local::{self as bl, RoundDrive};

use crate::sentinel::Env;

pub const SERIES: &str = "spira_round_undriven_since";
pub const FORGE_SERIES: &str = "spira_forge_batch_undriven_since";
pub const WAITING_SERIES: &str = "spira_round_land_waiting_since";

/// Whether a batch's certify lock is held, and when its latest drive began (seconds).
pub type Certify<'a> = &'a dyn Fn(&str, &str) -> (bool, Option<u64>);

/// What the pass reads a repository's rounds through.
pub struct Reads<'a> {
    pub run: &'a Path,
    /// The repository's open rounds as the queue records them, with their age.
    pub rounds: &'a dyn Fn(&str) -> Result<Vec<batcher_cut::io::OpenRound>, String>,
    pub certify: Certify<'a>,
    pub units: &'a dyn Units,
}

/// Each repository's undriven-since time at `now`; one whose rounds or units could not be read is absent.
pub fn undriven(repos: &[String], reads: &Reads, now: u64) -> Vec<(String, u64)> {
    repos
        .iter()
        .filter_map(|repo| {
            let open = (reads.rounds)(repo).ok()?;
            let mut drives = vec![];
            for r in open.into_iter().filter(|r| r.forge_pr.is_none()) {
                let (held, certify_started) = (reads.certify)(repo, &r.id);
                let (live, recert_started) = bl::recert_driver(Some(reads.units), &r.id).ok()?;
                drives.push(RoundDrive {
                    opened: now.saturating_sub(r.age_secs),
                    // The batcher asks to land a waiting round again; a re-certify would drop its pass.
                    driven: held || live || waits_to_land(&r).is_some(),
                    driver_started: certify_started.max(recert_started),
                });
            }
            let paused = bl::holds(reads.run, repo).paused.is_some();
            Some((repo.clone(), bl::undriven_since(now, paused, &drives)))
        })
        .collect()
}

/// Each forge batch's open time, by repository and pull request; a repository whose rounds could not be read is absent.
pub fn forge_undriven(repos: &[String], reads: &Reads, now: u64) -> Vec<(String, String, u64)> {
    repos
        .iter()
        .filter_map(|repo| Some((repo, (reads.rounds)(repo).ok()?)))
        .flat_map(|(repo, open)| {
            open.into_iter().filter_map(move |r| {
                Some((repo.clone(), r.forge_pr?, now.saturating_sub(r.age_secs)))
            })
        })
        .collect()
}

/// A round that left green is being certified again, not waiting.
fn waits_to_land(r: &batcher_cut::io::OpenRound) -> Option<(u64, String)> {
    r.host_wait.clone().filter(|_| r.phase == "green")
}

/// Each passed round waiting on this host to land, as (repo, batch, cause, since); a repository
/// whose rounds could not be read is absent.
pub fn waiting(repos: &[String], reads: &Reads) -> Vec<(String, String, String, u64)> {
    repos
        .iter()
        .filter_map(|repo| Some((repo, (reads.rounds)(repo).ok()?)))
        .flat_map(|(repo, open)| {
            open.into_iter().filter_map(move |r| {
                let (since, why) = waits_to_land(&r)?;
                Some((repo.clone(), r.id, why, since))
            })
        })
        .collect()
}

/// Pushes the waiting rounds' series; the alert rule pages on it with the cause.
pub fn push_waiting(
    sink: &MetricsSink,
    waits: &[(String, String, String, u64)],
    at: std::time::SystemTime,
) {
    let rows = waits.iter().map(|(repo, batch, cause, since)| {
        let labels = vec![
            ("repo".into(), repo.clone()),
            ("batch".into(), batch.clone()),
            ("cause".into(), cause.clone()),
        ];
        (labels, *since)
    });
    send(sink, WAITING_SERIES, rows, at);
}

/// Pushes the series, fire-and-forget: a failed push is said and the pass goes on.
pub fn push(sink: &MetricsSink, since: &[(String, u64)], at: std::time::SystemTime) {
    let rows = since
        .iter()
        .map(|(repo, t)| (vec![("repo".into(), repo.clone())], *t));
    send(sink, SERIES, rows, at);
}

/// Pushes the forge batches' series; the alert rule reads it against the forge-batch waits.
pub fn push_forge(sink: &MetricsSink, since: &[(String, String, u64)], at: std::time::SystemTime) {
    let rows = since.iter().map(|(repo, pr, t)| {
        let labels = vec![("repo".into(), repo.clone()), ("pr".into(), pr.clone())];
        (labels, *t)
    });
    send(sink, FORGE_SERIES, rows, at);
}

fn send(
    sink: &MetricsSink,
    name: &str,
    rows: impl Iterator<Item = (Vec<(String, String)>, u64)>,
    at: std::time::SystemTime,
) {
    let series: Vec<Series> = rows
        .map(|(labels, t)| Series {
            name: name.into(),
            value: t as f64,
            labels,
            at,
        })
        .collect();
    if series.is_empty() {
        return;
    }
    if let Err(e) = sink.try_push_series(&series) {
        eprintln!("source-disk: {name}: {e}"); // loop-safe: no event loop here
    }
}

fn certify_of(env: &batcher_cut::io::Env, repo: &str, batch: &str) -> (bool, Option<u64>) {
    let held = batcher_cut::io::certify_driven(env, repo, batch);
    let started = std::fs::metadata(
        env.queue_dir
            .join(repo)
            .join(format!("certify-{batch}.lock")),
    )
    .and_then(|m| m.modified())
    .ok()
    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
    .map(|d| d.as_secs());
    (held, started)
}

/// The pass's own push, over the registered repositories as the harness has them.
pub fn push_undriven(env: &Env) {
    let Ok(endpoint) = (env.cfg)("SPIRA_METRICS_ENDPOINT") else {
        return;
    };
    let (Ok(run), Ok(roots), Ok(queue)) = (
        (env.cfg)("SPIRA_RUN"),
        env.repos.roots(),
        worker_git::batcher_local::env(),
    ) else {
        return;
    };
    let repos: Vec<String> = roots.into_iter().map(|(n, _)| n).collect();
    let units = super::units(env);
    let run = std::path::PathBuf::from(run);
    let reads = Reads {
        run: &run,
        rounds: &|repo| bl::fresh_rounds_at(repo, spira_config::vtime::now_epoch()),
        certify: &|repo, batch| certify_of(&queue, repo, batch),
        units: units.as_ref(),
    };
    let now = spira_config::vtime::now_epoch();
    let sink = spira_otel::metrics::sink_for(Some(&endpoint), crate::NAME);
    let at = std::time::SystemTime::now();
    push(&sink, &undriven(&repos, &reads, now), at);
    push_waiting(&sink, &waiting(&repos, &reads), at);
    // A halted world pushes no waits, so a forge batch would look undriven.
    if !run.join("world.halted").exists() {
        push_forge(&sink, &forge_undriven(&repos, &reads, now), at);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use runtime::units::{Exit, ScriptedUnits, UnitDetail, UnitState};

    use super::*;

    const NOW: u64 = 1_000_000;
    const OPENED: u64 = NOW - 3_000;
    const RECERT_STARTED: u64 = NOW - 1_000;

    struct Case {
        dir: testkit::TempDir,
        units: Arc<dyn Units>,
        scripted: Arc<ScriptedUnits>,
    }

    fn case() -> Case {
        let scripted = Arc::new(ScriptedUnits::new(Arc::new(ports::VirtualClock::new(0))));
        Case {
            dir: testkit::TempDir::new("round-undriven"),
            units: scripted.clone(),
            scripted,
        }
    }

    fn recert(c: &Case, state: UnitState) {
        c.scripted.install_detail(UnitDetail {
            name: format!("{}.service", release::round_recert::unit_for("b1")),
            state,
            exit: (state == UnitState::Inactive).then_some(Exit::Code(0)),
            exec_main_start_ms: Some(RECERT_STARTED * 1000),
            ..UnitDetail::default()
        });
    }

    fn seen(c: &Case, units: &dyn Units) -> std::collections::BTreeMap<String, f64> {
        let cap = spira_otel::metrics::fixture::Capture::start();
        let reads = Reads {
            run: c.dir.path(),
            rounds: &|repo| match repo {
                "broken" => Err("the queue state cannot be read".into()),
                "one" => Ok(vec![batcher_cut::io::OpenRound {
                    id: "b1".into(),
                    age_secs: NOW - OPENED,
                    ..Default::default()
                }]),
                _ => Ok(vec![]),
            },
            certify: &|_, _| (false, None),
            units,
        };
        let repos = ["one", "two", "broken"].map(String::from);
        let since = undriven(&repos, &reads, NOW);
        let sink = spira_otel::metrics::sink_for(Some(&cap.addr), "test");
        push(&sink, &since, std::time::SystemTime::now());
        cap.settled()
            .into_iter()
            .filter(|s| s.name == SERIES)
            .map(|s| (s.labels["repo"].clone(), s.value))
            .collect()
    }

    #[test_id(twtfz8x)]
    #[test]
    fn each_repository_is_pushed_the_time_its_open_round_went_undriven_or_the_pass_time() {
        let c = case();
        let at = |t: u64| t as f64;
        let got = seen(&c, c.units.as_ref());
        assert_eq!(got["one"], at(OPENED), "no driver: the round's open time");
        assert_eq!(got["two"], at(NOW), "no round open: the pass's time");
        assert!(
            !got.contains_key("broken"),
            "an unreadable queue is not pushed"
        );

        recert(&c, UnitState::Inactive);
        assert_eq!(seen(&c, c.units.as_ref())["one"], at(RECERT_STARTED));

        recert(&c, UnitState::Active);
        assert_eq!(seen(&c, c.units.as_ref())["one"], at(NOW), "driven");

        recert(&c, UnitState::Inactive);
        let files = batcher_cut::pace::Files::new(c.dir.path(), "one");
        std::fs::create_dir_all(files.pause_file().parent().unwrap()).unwrap();
        std::fs::write(files.pause_file(), "red\n").unwrap();
        assert_eq!(seen(&c, c.units.as_ref())["one"], at(NOW), "paused");
    }

    #[test_id(tfb7q2m)]
    #[test]
    fn a_forge_batch_is_pushed_by_pull_request_and_is_no_local_round() {
        let c = case();
        let reads = Reads {
            run: c.dir.path(),
            rounds: &|_| {
                Ok(vec![batcher_cut::io::OpenRound {
                    id: "b9".into(),
                    forge_pr: Some("938".into()),
                    age_secs: 3_000,
                    ..Default::default()
                }])
            },
            certify: &|_, _| (false, None),
            units: c.units.as_ref(),
        };
        let repos = ["one".to_string()];
        assert_eq!(undriven(&repos, &reads, NOW), vec![("one".into(), NOW)]);
        assert_eq!(
            forge_undriven(&repos, &reads, NOW),
            vec![("one".into(), "938".into(), OPENED)]
        );
    }

    #[test_id(tkj4o6i)]
    #[test]
    fn a_round_waiting_on_the_host_is_pushed_with_its_cause_and_is_not_undriven() {
        let c = case();
        let reads = Reads {
            run: c.dir.path(),
            rounds: &|_| {
                Ok(vec![batcher_cut::io::OpenRound {
                    id: "b1".into(),
                    age_secs: NOW - OPENED,
                    host_wait: Some((RECERT_STARTED, "spira.reaplog is empty".into())),
                    phase: "green".into(),
                    ..Default::default()
                }])
            },
            certify: &|_, _| (false, None),
            units: c.units.as_ref(),
        };
        let repos = ["one".to_string()];
        assert_eq!(undriven(&repos, &reads, NOW), vec![("one".into(), NOW)]);
        assert_eq!(
            waiting(&repos, &reads),
            vec![(
                "one".into(),
                "b1".into(),
                "spira.reaplog is empty".into(),
                RECERT_STARTED
            )]
        );
    }

    #[test_id(tr03um0)]
    #[test]
    fn a_repository_whose_unit_manager_cannot_be_read_is_not_pushed() {
        let c = case();
        let broken = runtime::units::unreachable("no manager");
        let got = seen(&c, broken.as_ref());
        assert!(!got.contains_key("one"), "{got:?}");
        assert_eq!(got["two"], NOW as f64);
    }
}
