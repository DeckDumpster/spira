//! One run and its seconds per verb the Mac is asked, by operation and outcome.

use spira_otel::metrics::{self, MetricsSink};

pub const COMPONENT: &str = "round-lima";
pub const OPERATIONS: &[&str] = &[
    "setup", "driver", "image", "prepare", "clear", "run", "attr", "fetch", "fixtures", "start",
    "status", "ack", "stop", "release",
];

pub fn sink() -> MetricsSink {
    metrics::sink_for(
        spira_config::process::cfg("SPIRA_METRICS_ENDPOINT")
            .ok()
            .as_deref(),
        COMPONENT,
    )
}

pub fn run(
    sink: &MetricsSink,
    verb: &str,
    f: impl FnOnce() -> Result<i32, String>,
) -> Result<i32, String> {
    let op = metrics::operation(Some(verb), OPERATIONS);
    let run = metrics::Run::on(sink.clone(), COMPONENT, op);
    let done = f();
    run.finish(*done.as_ref().unwrap_or(&2));
    done
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_otel::metrics::fixture;

    #[test_id(tspu9qa)]
    #[test]
    fn a_verb_that_fails_pushes_one_run_as_an_error() {
        let (done, got) = fixture::capture(|s| run(s, "image", || Err("no VM".into())));
        assert_eq!(done, Err("no VM".to_string()));
        let runs = got
            .iter()
            .find(|c| c.name == metrics::RUNS)
            .expect("run count pushed");
        assert_eq!(
            (runs.label("operation"), runs.label("outcome")),
            (Some("image"), Some("error"))
        );
    }
}
