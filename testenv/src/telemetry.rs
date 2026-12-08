//! What a testenv run pushes to the metrics store: suites run, reds by class, slot queue wait
//! and over-cap kills, fire-and-forget through [`spira_otel::metrics`]; and the one log record
//! each run's verdict leaves in the log store.

use crate::run::Finish;
use spira_otel::logs::{Attr, LogPush};
use spira_otel::metrics::{MetricsSink, Point};
use std::sync::{Arc, Mutex};

/// The most a finishing run waits for its verdict record to be delivered.
pub const VERDICT_BOUND: std::time::Duration = std::time::Duration::from_millis(500);

pub const VERDICT_EVENT: &str = "testenv.verdict";

/// What a run's verdict record names beyond its [`Finish`].
#[derive(Clone)]
pub struct Subject {
    pub repo: String,
    pub branch: String,
    /// Empty when the run is no builder's.
    pub bead: String,
    pub tests: Option<String>,
    /// Filled by the run once it has selected; shared with the cap's watchdog.
    pub suites: Arc<Mutex<Vec<String>>>,
    /// Held while the record is sent, so a loser of the race cannot exit under the winner.
    pub sent: Arc<Mutex<bool>>,
}

impl Subject {
    pub fn select(&self, suites: &[String]) {
        *self.suites.lock().unwrap_or_else(|e| e.into_inner()) = suites.to_vec();
    }
}

fn verdict_attrs(fin: &Finish, of: &Subject) -> Vec<(String, Attr)> {
    let (verdict, reason, session) = fin.verdict_parts();
    let int = |n: u64| Attr::Int(i64::try_from(n).unwrap_or(i64::MAX));
    let suites = of.suites.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let mut attrs = vec![
        ("verdict", Attr::Str(verdict)),
        ("rc", Attr::Int(fin.rc.into())),
        ("reason", Attr::Str(reason)),
        ("ran", int(fin.ran as u64)),
        ("red", int(fin.red as u64)),
        ("skipped", int(fin.skipped as u64)),
        ("suites", Attr::Strs(suites)),
        ("repo", Attr::Str(of.repo.clone())),
        ("branch", Attr::Str(of.branch.clone())),
        ("bead", Attr::Str(of.bead.clone())),
    ];
    attrs.extend(session.map(|s| ("session", Attr::Str(s))));
    attrs.extend(of.tests.clone().map(|t| ("tests", Attr::Str(t))));
    if let Some(&(slot_wait, suite)) = fin.timing.as_deref() {
        attrs.extend([("slot_wait_s", int(slot_wait)), ("suite_s", int(suite))]);
    }
    attrs.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
}

/// Sends one record, waiting at most [`VERDICT_BOUND`]; an empty endpoint sends nothing.
pub fn push_verdict(endpoint: &str, attrs: &[(String, Attr)]) {
    let sink = LogPush::new(endpoint, "spira-testenv", VERDICT_BOUND, 1);
    sink.emit(VERDICT_EVENT, attrs);
    sink.close(VERDICT_BOUND);
}

/// The record of the run `of` that ended as `fin`; a run has one, and the first call sends it.
pub fn push_run_verdict(endpoint: &str, fin: &Finish, of: &Subject) {
    let mut sent = of.sent.lock().unwrap_or_else(|e| e.into_inner());
    if !std::mem::replace(&mut *sent, true) {
        push_verdict(endpoint, &verdict_attrs(fin, of));
    }
}

static QUEUE_WAITS: Mutex<Vec<(&'static str, u64)>> = Mutex::new(Vec::new());

pub fn sink() -> MetricsSink {
    spira_config::process::metrics_sink("spira-testenv")
}

/// Records seconds spent waiting for an admission slot of `pool`; pushed with the run's finish.
pub fn note_queue_wait(pool: &'static str, secs: u64) {
    if secs > 0 {
        QUEUE_WAITS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((pool, secs));
    }
}

/// `real` for a red suite, `harness` for a fault (`reason` names it), `none` for a green.
pub fn red_class(rc: i32) -> &'static str {
    match rc {
        0 => "none",
        1 => "real",
        _ => "harness",
    }
}

pub fn push_finish(
    sink: &MetricsSink,
    rc: i32,
    ran: usize,
    red: usize,
    skipped: usize,
    reason: Option<&str>,
) {
    let waits = std::mem::take(&mut *QUEUE_WAITS.lock().unwrap_or_else(|e| e.into_inner()));
    push_run(sink, rc, ran, red, skipped, reason, waits);
}

fn push_run(
    sink: &MetricsSink,
    rc: i32,
    ran: usize,
    red: usize,
    skipped: usize,
    reason: Option<&str>,
    waits: Vec<(&'static str, u64)>,
) {
    let base = [("component", "testenv")];
    sink.push(
        &[
            Point::Count {
                name: "spira_testenv_suites_run",
                value: ran as u64,
            },
            Point::Count {
                name: "spira_testenv_suites_skipped",
                value: skipped as u64,
            },
        ],
        &base,
    );
    if rc != 0 {
        let class = red_class(rc);
        let value = if rc == 1 { red as u64 } else { 1 };
        sink.push(
            &[Point::Count {
                name: "spira_testenv_reds",
                value,
            }],
            &[
                ("component", "testenv"),
                ("class", class),
                ("reason", reason.unwrap_or("-")),
            ],
        );
    }
    for (pool, secs) in waits {
        sink.push(
            &[Point::Seconds {
                name: "spira_testenv_queue_wait_seconds",
                value: secs as f64,
            }],
            &[("component", "testenv"), ("pool", pool)],
        );
    }
}

/// An over-cap kill: `tier` is `suite` or `gate`, or `self` for a run that cancelled itself.
pub fn push_over_cap(sink: &MetricsSink, tier: &str) {
    sink.push(
        &[Point::Count {
            name: "spira_testenv_over_cap_kills",
            value: 1,
        }],
        &[("component", "testenv"), ("tier", tier)],
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tykf51z)]
    #[test]
    fn a_session_fault_under_a_test_filter_records_both() {
        let of = Subject {
            repo: "r".into(),
            branch: "b".into(),
            bead: String::new(),
            tests: Some("a,b".into()),
            suites: Default::default(),
            sent: Default::default(),
        };
        let fin = Finish {
            rc: 3,
            reason: Some("container-up"),
            session: Some("sim"),
            ..Finish::green(0)
        };
        let attrs = verdict_attrs(&fin, &of);
        let get = |k: &str| attrs.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        for (key, want) in [
            ("verdict", "FAULT"),
            ("reason", "container-up"),
            ("session", "sim"),
            ("tests", "a,b"),
        ] {
            assert_eq!(get(key), Some(Attr::Str(want.into())), "{key}: {attrs:?}");
        }
        assert_eq!(get("suite_s"), None, "an untimed run names no seconds");
    }
}
