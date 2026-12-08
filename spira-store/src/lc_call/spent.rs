//! A call whose retry budget ran out leaves its process as one OTLP point, which watchtower's
//! `--slow-query-check` reads back and raises as the slow-store alarm.

use std::sync::OnceLock;
use std::time::{Duration, SystemTime};

use spira_otel::metrics::{MetricsSink, Series};

/// One point per spent budget; its value is the milliseconds spent.
pub const SERIES: &str = "spira_lc_budget_spent_ms";

/// The push is made before the call returns: a CLI exits straight after.
const PUSH_DEADLINE: Duration = Duration::from_secs(1);
const LAST_CHARS: usize = 300;

static CALLER: OnceLock<fn() -> String> = OnceLock::new();

/// Names this process's caller as the service would; unnamed, it is the process's own `comm`.
pub fn name_caller_with(name: fn() -> String) {
    let _ = CALLER.set(name);
}

fn caller() -> String {
    CALLER.get().map_or_else(
        || {
            std::fs::read_to_string(format!("{}/self/comm", system_paths::PROC))
                .map_or_else(|_| "-".to_string(), |c| c.trim().to_string())
        },
        |name| name(),
    )
}

pub(super) fn report(verb: &str, attempts: u32, spent: Duration, last: &str) {
    let unsaid = |why: &dyn std::fmt::Display| {
        eprintln!("spira-lc: {verb}: the spent retry budget raised no alarm: {why}");
    };
    let endpoint = match spira_config::process::cfg("SPIRA_METRICS_ENDPOINT") {
        Ok(e) if e.trim().is_empty() => return,
        Ok(e) => e,
        Err(e) => return unsaid(&e),
    };
    let last: String = last
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(LAST_CHARS)
        .collect();
    let point = Series {
        name: SERIES.into(),
        value: spent.as_millis() as f64,
        labels: [
            ("verb", verb.to_string()),
            ("caller", caller()),
            ("attempts", attempts.to_string()),
            ("last", last),
        ]
        .map(|(k, v)| (k.to_string(), v))
        .to_vec(),
        at: SystemTime::now(),
    };
    let sink = MetricsSink::new(Some(&endpoint), "spira-store", PUSH_DEADLINE);
    if let Err(e) = sink.try_push_series(&[point]) {
        unsaid(&e);
    }
}
