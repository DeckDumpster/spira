//! The one definition of a heavy operation's log record: what a gate (and later the round,
//! store, testenv and release) writes when an operation ends, and the query that totals them.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::logs::{Attr, LogSink};

pub const EVENT: &str = "op.done";

#[derive(Clone, Debug, PartialEq)]
pub struct Cost {
    pub write_bytes: u64,
    pub cpu_seconds: f64,
}

#[derive(Clone, Debug)]
pub struct Op {
    pub operation: String,
    pub phase: Option<String>,
    pub subject: String,
    pub repo: Option<String>,
    pub start: SystemTime,
    pub duration: Duration,
    pub result: String,
    pub cost: Option<Cost>,
    pub tests: Option<u64>,
    pub place: Option<String>,
}

/// Best effort, like `rounds::emit`: queued, never blocks, and a record that cannot be sent is counted.
pub fn emit(endpoint: &str, service: &str, op: &Op) {
    let s = |v: &str| Attr::Str(v.to_string());
    let ms = |d: Duration| Attr::Int(d.as_millis() as i64);
    let mut attrs = vec![("operation".to_string(), s(&op.operation))];
    let mut put = |k: &str, v: Option<Attr>| attrs.extend(v.map(|v| (k.to_string(), v)));
    put("phase", op.phase.as_deref().map(s));
    put("subject", Some(s(&op.subject)));
    put("repo", op.repo.as_deref().map(s));
    put(
        "start_ms",
        Some(ms(op.start.duration_since(UNIX_EPOCH).unwrap_or_default())),
    );
    put("duration_ms", Some(ms(op.duration)));
    put("result", Some(s(&op.result)));
    put(
        "write_bytes",
        op.cost.as_ref().map(|c| Attr::Int(c.write_bytes as i64)),
    );
    put(
        "cpu_seconds",
        op.cost.as_ref().map(|c| Attr::Float(c.cpu_seconds)),
    );
    put("tests", op.tests.map(|t| Attr::Int(t as i64)));
    put("place", op.place.as_deref().map(s));
    LogSink::new(endpoint, service).write(EVENT, &attrs, SystemTime::now());
}

pub fn ops_query() -> String {
    format!("_msg:\"{EVENT}\" | stats by (operation, phase) count() ops, quantile(0.5, duration_ms) p50_ms, sum(write_bytes) write_bytes, sum(cpu_seconds) cpu_seconds")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn op() -> Op {
        Op {
            operation: "gate".into(),
            phase: Some("build".into()),
            subject: "sp-a".into(),
            repo: Some("r".into()),
            start: UNIX_EPOCH + Duration::from_secs(1000),
            duration: Duration::from_millis(2500),
            result: "PASS".into(),
            cost: Some(Cost {
                write_bytes: 4096,
                cpu_seconds: 1.5,
            }),
            tests: Some(7),
            place: Some("host".into()),
        }
    }

    /// The one record `emit` sent to a fixture Collector, and the files it left under a run directory.
    fn sent(op: &Op) -> (crate::fixture::Event, Vec<std::path::PathBuf>) {
        let run = testkit::TempDir::new("otel-ops");
        let fake = crate::fixture::Collector::start();
        emit(fake.addr(), "svc", op);
        crate::logs::drain(Duration::from_secs(30));
        let mut events = fake.events();
        assert_eq!(events.len(), 1);
        let files = std::fs::read_dir(run.path())
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .collect();
        (events.remove(0), files)
    }

    #[test_id(t282k8e)]
    #[test]
    fn emit_sends_one_record_to_the_collector_with_every_attribute_typed() {
        let (r, files) = sent(&op());
        assert!(files.is_empty());
        assert_eq!((r.service.as_str(), r.body.as_str()), ("svc", EVENT));
        for (k, want) in [
            ("operation", "gate"),
            ("phase", "build"),
            ("subject", "sp-a"),
            ("repo", "r"),
            ("result", "PASS"),
            ("place", "host"),
        ] {
            assert_eq!(r.attr(k), Some(&Attr::Str(want.into())), "{k}");
        }
        for (k, want) in [
            ("start_ms", 1_000_000),
            ("duration_ms", 2500),
            ("write_bytes", 4096),
            ("tests", 7),
        ] {
            assert_eq!(r.attr(k), Some(&Attr::Int(want)), "{k}");
        }
        assert_eq!(r.attr("cpu_seconds"), Some(&Attr::Float(1.5)));
    }

    #[test_id(t9pycev)]
    #[test]
    fn an_op_without_cost_tests_or_phase_sends_none_of_those_attributes() {
        let (r, _) = sent(&Op {
            cost: None,
            tests: None,
            phase: None,
            repo: None,
            place: None,
            ..op()
        });
        for k in [
            "write_bytes",
            "cpu_seconds",
            "tests",
            "phase",
            "repo",
            "place",
        ] {
            assert!(r.attr(k).is_none(), "{k}");
        }
        assert!(r.attr("operation").is_some(), "positive control");
    }

    #[test_id(ty1k4mr)]
    #[test]
    fn a_thread_that_emits_and_drains_has_delivered_before_it_ends() {
        let fake = crate::fixture::Collector::start();
        let addr = fake.addr().to_string();
        std::thread::spawn(move || {
            emit(&addr, "short", &op());
            crate::logs::drain(Duration::from_secs(30));
        })
        .join()
        .unwrap();
        assert_eq!(fake.events().len(), 1);
    }

    #[test_id(tftdud3)]
    #[test]
    fn the_heavy_operations_panel_runs_the_pinned_query() {
        let dash: serde_json::Value = serde_json::from_str(include_str!(
            "../../spira/metrics/grafana/dashboards/harness-cost.json"
        ))
        .unwrap();
        let panel = dash["panels"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["title"] == "heavy operations")
            .expect("the panel");
        assert_eq!(panel["targets"][0]["expr"], ops_query());
        assert_eq!(panel["datasource"]["uid"], "${DS_VL}");
    }
}
