//! Fire-and-forget OTLP metrics for `duty`: one run and its seconds per invocation, by verb and outcome.

use spira_otel::metrics::{self, MetricsSink};

pub const COMPONENT: &str = "duty";
pub const OPERATIONS: &[&str] = &["add", "list", "show", "change", "done", "withdraw"];

pub fn sink() -> MetricsSink {
    metrics::sink_for(
        spira_config::process::cfg("SPIRA_METRICS_ENDPOINT")
            .ok()
            .as_deref(),
        COMPONENT,
    )
}

pub fn run(sink: &MetricsSink, first_arg: Option<&str>, f: impl FnOnce() -> i32) -> i32 {
    metrics::Run::on(
        sink.clone(),
        COMPONENT,
        metrics::operation(first_arg, OPERATIONS),
    )
    .finish(f())
}
