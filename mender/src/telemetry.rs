//! Fire-and-forget OTLP metrics for `mender`: one run and its seconds per invocation, by operation and outcome.

use spira_otel::metrics::{self, MetricsSink};

pub const COMPONENT: &str = "mender";
pub const OPERATIONS: &[&str] = &[
    "start",
    "pack",
    "diff",
    "bead",
    "paths",
    "attribution",
    "rerun",
    "members",
    "failures",
    "passes",
    "verdicts",
    "landing",
    "triaged",
    "diagnose",
    "outcome",
];

pub fn sink() -> MetricsSink {
    metrics::sink_for(
        spira_config::process::cfg("SPIRA_METRICS_ENDPOINT")
            .ok()
            .as_deref(),
        COMPONENT,
    )
}

/// One count of a series of the component's own, labelled by component.
pub fn count(sink: &MetricsSink, name: &str, value: u64) {
    sink.push(
        &[metrics::Point::Count { name, value }],
        &[("component", COMPONENT)],
    );
}

pub fn operation(first_arg: Option<&str>) -> &'static str {
    metrics::operation(first_arg, OPERATIONS)
}

pub fn run(sink: &MetricsSink, first_arg: Option<&str>, f: impl FnOnce() -> i32) -> i32 {
    let op = operation(first_arg);
    metrics::Run::on(sink.clone(), COMPONENT, op).finish(f())
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_otel::metrics::fixture;

    #[test_id(tw2a5v2)]
    #[test]
    fn a_run_pushes_its_count_and_seconds_labelled_by_component_operation_and_outcome() {
        let (code, got) = fixture::capture(|s| run(s, Some("start"), || 1));
        assert_eq!(code, 1);
        let runs = got
            .iter()
            .find(|c| c.name == metrics::RUNS)
            .expect("run count pushed");
        assert_eq!(
            (
                runs.label("component"),
                runs.label("operation"),
                runs.label("outcome")
            ),
            (Some("mender"), Some("start"), Some("error"))
        );
        assert!(
            got.iter().any(|c| c.name == metrics::RUN_DURATION),
            "run seconds pushed"
        );
    }

    #[test_id(t9eqdzv)]
    #[test]
    fn a_count_is_pushed_under_its_name_labelled_by_component() {
        let (_, got) = fixture::capture(|s| count(s, "test_review_misses", 2));
        let c = got
            .iter()
            .find(|c| c.name == "test_review_misses")
            .expect("count pushed");
        assert_eq!(c.label("component"), Some("mender"));
    }

    #[test_id(t3bqyaw)]
    #[test]
    fn an_argument_that_is_no_operation_is_other() {
        assert_eq!(operation(Some("sp-abc123")), "other");
        assert_eq!(operation(None), "other");
    }
}
