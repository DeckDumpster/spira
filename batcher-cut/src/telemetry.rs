//! Fire-and-forget OTLP metrics for `batcher`: one run and its seconds per invocation, by operation and outcome.

use spira_otel::metrics::{self, MetricsSink};

pub const COMPONENT: &str = "batcher";
pub const OPERATIONS: &[&str] = &[
    "cut",
    "rounds",
    "rounds-local",
    "rounds-forge",
    "judgement-ci",
    "sift",
    "sifts",
    "path-attribute",
];

pub fn sink() -> MetricsSink {
    metrics::sink_for(
        spira_config::process::cfg("SPIRA_METRICS_ENDPOINT")
            .ok()
            .as_deref(),
        COMPONENT,
    )
}

pub fn operation(first_arg: Option<&str>) -> &'static str {
    metrics::operation(first_arg, OPERATIONS)
}

pub fn run(sink: &MetricsSink, first_arg: Option<&str>, f: impl FnOnce() -> i32) -> i32 {
    let op = operation(first_arg);
    metrics::Run::on(sink.clone(), COMPONENT, op).finish(f())
}

