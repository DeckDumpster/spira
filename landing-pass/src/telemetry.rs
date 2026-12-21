//! Fire-and-forget OTLP metrics for `landing-pass`: one run and its seconds per invocation, by operation and outcome.

use spira_otel::metrics::{self, MetricsSink};

pub const COMPONENT: &str = "landing-pass";
pub const QUEUE_WAIT: &str = "spira_landing_queue_wait_seconds";
pub const OPERATIONS: &[&str] = &[
    "pass",
    "land",
    "halt",
    "noverdict",
    "ask-rebase-loop",
    "land-subject",
    "pr-merged",
    "conflict-note",
    "other-beads",
    "is-work-type",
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
    metrics::operation(first_arg.map(|a| a.trim_start_matches('-')), OPERATIONS)
}

pub fn run(sink: &MetricsSink, first_arg: Option<&str>, f: impl FnOnce() -> i32) -> i32 {
    let op = operation(first_arg);
    metrics::Run::on(sink.clone(), COMPONENT, op).finish(f())
}

/// Beads a landing pass moved onto the landing ref.
pub fn moved(sink: &MetricsSink, n: u64) {
    sink.push(
        &[metrics::Point::Count {
            name: "spira_landing_moved",
            value: n,
        }],
        &[],
    );
}

fn time_of(sink: &MetricsSink, name: &'static str, repo: &str, at: u64) {
    sink.push(
        &[metrics::Point::Gauge {
            name,
            value: at as f64,
        }],
        &[("repo", repo)],
    );
}

/// When the oldest SUBMITTED item of `repo` with no gate entered SUBMITTED, or 0 when none is.
pub fn ungated_since(sink: &MetricsSink, repo: &str, at: u64) {
    time_of(sink, "spira_landing_ungated_since", repo, at);
}

/// Seconds from an item entering SUBMITTED to `interval`: `gate_start`, `gate_nothing` or `landed`.
pub fn queue_interval(sink: &MetricsSink, repo: &str, interval: &str, seconds: f64) {
    sink.push(
        &[metrics::Point::Gauge {
            name: QUEUE_WAIT,
            value: seconds,
        }],
        &[("repo", repo), ("interval", interval)],
    );
}

/// One send-back of the test code reviewer the gate judge found wrong.
pub fn wrong_send_back(sink: &MetricsSink) {
    sink.push(
        &[metrics::Point::Count {
            name: "test_review_wrong_sendbacks",
            value: 1,
        }],
        &[("component", COMPONENT)],
    );
}

/// Send-backs of the test code reviewer that stood when their item landed.
pub fn landed_send_backs(sink: &MetricsSink, n: u64) {
    sink.push(
        &[metrics::Point::Count {
            name: "test_review_sendbacks_landed",
            value: n,
        }],
        &[("component", COMPONENT)],
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_otel::metrics::fixture;

    #[test_id(tm9kz1t)]
    #[test]
    fn a_run_pushes_its_count_and_seconds_labelled_by_component_operation_and_outcome() {
        let (code, got) = fixture::capture(|s| run(s, Some("pass"), || 1));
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
            (Some("landing-pass"), Some("pass"), Some("error"))
        );
        assert!(
            got.iter().any(|c| c.name == metrics::RUN_DURATION),
            "run seconds pushed"
        );
    }

    #[test_id(tmi05hp)]
    #[test]
    fn an_argument_that_is_no_operation_is_other() {
        assert_eq!(operation(Some("sp-abc123")), "other");
        assert_eq!(operation(None), "other");
    }

    #[test_id(tu79ybn)]
    #[test]
    fn the_pr_flag_is_the_pass_operation() {
        assert_eq!(operation(Some("--pass")), "pass");
    }

    #[test_id(tacz9ae)]
    #[test]
    fn a_wrong_send_back_is_counted_once_as_test_review_wrong_sendbacks() {
        let (_, got) = fixture::capture(wrong_send_back);
        let n: Vec<_> = got
            .iter()
            .filter(|c| c.name == "test_review_wrong_sendbacks")
            .collect();
        assert_eq!(n.len(), 1);
        assert_eq!(n[0].value, 1.0);
    }

    #[test_id(t7i9t3s)]
    #[test]
    fn landing_movements_are_counted_by_the_beads_moved() {
        let (_, got) = fixture::capture(|s| moved(s, 3));
        let m = got
            .iter()
            .find(|c| c.name == "spira_landing_moved")
            .expect("movements pushed");
        assert_eq!(m.value, 3.0);
    }

    #[test_id(tqw4it1)]
    #[test]
    fn a_queue_interval_is_pushed_by_repository_and_interval() {
        let (_, got) = fixture::capture(|s| queue_interval(s, "deck", "gate_nothing", 7.0));
        let m = got
            .iter()
            .find(|c| c.name == QUEUE_WAIT)
            .expect("interval pushed");
        assert_eq!(
            (m.value, m.label("repo"), m.label("interval")),
            (7.0, Some("deck"), Some("gate_nothing"))
        );
    }
}
