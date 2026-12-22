//! `spira_forge_batch_wait_since{repo, wait}`, pushed on every sentinel pass for each forge-batch
//! wait `queue.step` carries, and as `verdict` for each batch whose check has concluded.

use std::path::Path;
use std::time::{Duration, SystemTime};

use spira_otel::metrics::{MetricsSink, Series};

use crate::sentinel::Env;

pub const SERIES: &str = "spira_forge_batch_wait_since";
const CARRY_READ: Duration = Duration::from_secs(5);

/// Each forge-batch wait the carried `body` holds, as its repository, kind and start in seconds,
/// and each concluded check; none while the world is halted, when the queue acts on nothing.
fn waits_of(body: &str, halted: bool) -> Result<Vec<(String, &'static str, u64)>, String> {
    if halted {
        return Ok(vec![]);
    }
    let mut out: Vec<_> = deciders::queue_step::waits(body)?
        .into_iter()
        .filter_map(|(repo, w)| Some((repo, w.kind?.label(), w.since_ms / 1000)))
        .collect();
    out.extend(
        deciders::queue_step::concluded(body)?
            .into_iter()
            .map(|(repo, since_ms)| (repo, "verdict", since_ms / 1000)),
    );
    Ok(out)
}

/// Pushes the series, fire-and-forget: a failed push is said and the pass goes on.
fn push(sink: &MetricsSink, waits: &[(String, &'static str, u64)], at: SystemTime) {
    let series: Vec<Series> = waits
        .iter()
        .map(|(repo, wait, since)| Series {
            name: SERIES.into(),
            value: *since as f64,
            labels: vec![
                ("repo".into(), repo.clone()),
                ("wait".into(), (*wait).into()),
            ],
            at,
        })
        .collect();
    if series.is_empty() {
        return;
    }
    if let Err(e) = sink.try_push_series(&series) {
        eprintln!("source-disk: {SERIES}: {e}"); // loop-safe: no event loop here
    }
}

/// The pass's own push, over the carry the scheduler holds for `queue.step`; a carry that cannot
/// be read pushes nothing.
pub fn push_for(env: &Env) {
    let key = |name: &str| {
        (env.cfg)(name).inspect_err(|e| eprintln!("source-disk: {SERIES}: {e}"))
        // loop-safe: no event loop here
    };
    let (Ok(endpoint), Ok(run), Ok(socket)) = (
        key("SPIRA_METRICS_ENDPOINT"),
        key("SPIRA_RUN"),
        key("SPIRA_RUNTIME_SOCKET"),
    ) else {
        return;
    };
    let carried = runtime::socket::lc_call_within(
        Path::new(&socket),
        &["scheduler", "state", deciders::queue_step::NAME],
        CARRY_READ,
    )
    .map_err(|e| e.to_string());
    let halted = Path::new(&run).join("world.halted").exists();
    let sink = spira_otel::metrics::sink_for(Some(&endpoint), crate::NAME);
    push_carried(&sink, carried, halted, SystemTime::now());
}

fn push_carried(sink: &MetricsSink, carried: Result<String, String>, halted: bool, at: SystemTime) {
    match carried.and_then(|body| waits_of(&body, halted)) {
        Ok(waits) => push(sink, &waits, at),
        Err(e) => eprintln!("source-disk: {SERIES}: the carry is unreadable: {e}"), // loop-safe: no event loop here
    }
}

#[cfg(test)]
mod tests {
    use deciders::queue_step::{Carry, Check, RepoCarry, WaitKind, Waiting};

    use super::*;

    fn carry(waits: &[(&str, Option<WaitKind>, u64)]) -> String {
        let mut carry = Carry::default();
        for (repo, kind, since_ms) in waits {
            carry.repos.insert(
                (*repo).into(),
                RepoCarry {
                    waiting: Some(Waiting {
                        on: "check".into(),
                        since_ms: *since_ms,
                        kind: *kind,
                        ..Waiting::default()
                    }),
                    ..RepoCarry::default()
                },
            );
        }
        serde_json::to_string(&carry).unwrap()
    }

    fn pushed(carried: Result<String, String>, halted: bool) -> Vec<(String, String, f64)> {
        let cap = spira_otel::metrics::fixture::Capture::start();
        let sink = spira_otel::metrics::sink_for(Some(&cap.addr), "test");
        push_carried(&sink, carried, halted, SystemTime::now());
        sink.push(
            &[spira_otel::metrics::Point::Gauge {
                name: "control",
                value: 1.0,
            }],
            &[],
        );
        let (arrived, samples) = cap.wait_until(
            |all| all.iter().any(|s| s.name == "control"),
            std::time::Duration::from_secs(30),
        );
        assert!(arrived, "the control never arrived: {samples:?}");
        samples
            .into_iter()
            .filter(|s| s.name == SERIES)
            .map(|s| (s.labels["repo"].clone(), s.labels["wait"].clone(), s.value))
            .collect()
    }

    #[test_id(tdath75)]
    #[test]
    fn each_forge_batch_wait_is_pushed_with_its_start_on_every_pass_and_no_other_wait_is() {
        let body = carry(&[
            ("a", Some(WaitKind::CiNotStarted), 1_700_000_000_000),
            ("b", Some(WaitKind::CiRun), 1_700_000_500_000),
            ("c", Some(WaitKind::AutoMerge), 1_700_000_900_000),
            ("hand", None, 1_700_000_999_000),
        ]);
        let mut concluded: Carry = serde_json::from_str(&body).unwrap();
        concluded.repos.get_mut("hand").unwrap().last_check = Check::Green;
        let body = serde_json::to_string(&concluded).unwrap();
        let want = vec![
            (
                "a".to_string(),
                "ci_not_started".to_string(),
                1_700_000_000.0,
            ),
            ("b".to_string(), "ci_run".to_string(), 1_700_000_500.0),
            ("c".to_string(), "auto_merge".to_string(), 1_700_000_900.0),
            ("hand".to_string(), "verdict".to_string(), 1_700_000_999.0),
        ];
        assert_eq!(pushed(Ok(body.clone()), false), want);
        assert_eq!(
            pushed(Ok(body), false),
            want,
            "the next pass, with no turn between"
        );
    }

    #[test_id(tzdnhyx)]
    #[test]
    fn a_halted_world_a_carry_with_no_wait_and_an_unreadable_carry_push_nothing() {
        let body = carry(&[("a", Some(WaitKind::CiRun), 1_700_000_000_000)]);
        assert!(pushed(Ok(body), true).is_empty());
        assert!(pushed(Ok(carry(&[])), false).is_empty());
        assert!(pushed(Err("down".into()), false).is_empty());
        assert!(pushed(Ok("{not json".into()), false).is_empty());
    }
}
