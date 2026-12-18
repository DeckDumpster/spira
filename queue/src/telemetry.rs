//! Fire-and-forget OTLP metrics for `queue`: one run and its seconds per invocation, by operation and outcome.

use spira_otel::metrics::{self, MetricsSink};

pub const COMPONENT: &str = "queue";
pub const OPERATIONS: &[&str] = &[
    "submit",
    "protect",
    "stats",
    "flush",
    "step",
    "verdict",
    "eject",
    "abandon",
    "open-batch",
    "claim",
    "release",
    "resubmit",
    "absolve",
    "rework",
    "revert",
    "forced-suites",
    "regate",
    "land-local",
    "publish",
    "publish-settle",
    "to-forge",
    "to-local",
    "mode-switch",
    "rollback-local",
    "activate-landed",
    "rebase-waiting",
    "round",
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

/// Seconds a verb held a repo's queue lock, labelled by `verb` and `repo`.
pub const LOCK_HOLD: &str = "spira_queue_lock_hold_seconds";

/// The Unix time a verb took a repo's queue lock, 0 once given back, labelled by `repo` and `verb`.
pub const TAKEN_AT: &str = "spira_queue_lock_taken_at";

/// Seconds from a `hand-land` verb's start to the landing ref moving, labelled by `repo`.
pub const HAND_LAND: &str = "spira_queue_hand_land_seconds";

thread_local! {
    static HAND_LANDS: std::cell::RefCell<Vec<(String, u64)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// A hand-landing of `repo` that landed `secs` after the verb began, pushed when the verb returns.
pub fn note_hand_land(repo: &str, secs: u64) {
    let _ = HAND_LANDS.try_with(|v| v.borrow_mut().push((repo.to_string(), secs)));
}

fn take_hand_lands() -> Vec<(String, u64)> {
    HAND_LANDS
        .try_with(|v| std::mem::take(&mut *v.borrow_mut()))
        .unwrap_or_default()
}

pub fn run(sink: &MetricsSink, first_arg: Option<&str>, f: impl FnOnce() -> i32) -> i32 {
    let op = operation(first_arg);
    let code = metrics::Run::on(sink.clone(), COMPONENT, op).finish(f());
    push_holds(sink, &crate::lock::take_holds());
    for (repo, secs) in take_hand_lands() {
        sink.push(
            &[metrics::Point::Seconds {
                name: HAND_LAND,
                value: secs as f64,
            }],
            &[("repo", &repo)],
        );
    }
    if let Some(event) = batch_event(op).filter(|_| code == 0) {
        sink.push(
            &[metrics::Point::Count {
                name: "spira_queue_batch_events",
                value: 1,
            }],
            &[("event", event)],
        );
    }
    crate::lock::settle();
    code
}

/// CI gate runs whose provisioning failed, labelled by `repo` and `reason`.
pub const PROVISION_FAILED: &str = "spira_ci_provision_failed";

/// Whether a check-status answer is a provision that ran and failed.
pub fn provision_failed(out: &str) -> bool {
    out.lines().next().map(str::trim_end) == Some("provision_fault")
        && !out.lines().any(|l| l.starts_with("provision-skipped: "))
}

/// Why a `provision_fault` answer says provisioning failed; `other` when it does not say.
pub fn provision_reason(out: &str) -> &'static str {
    if out.contains("never registered within") {
        "never-registered"
    } else if out.contains("has apt automation enabled") {
        "apt-automation"
    } else if out.lines().any(|l| l.starts_with("capacity: ")) {
        "capacity"
    } else {
        "other"
    }
}

pub fn push_provision_failed(sink: &MetricsSink, repo: &str, reason: &str) {
    sink.push(
        &[metrics::Point::Count {
            name: PROVISION_FAILED,
            value: 1,
        }],
        &[("repo", repo), ("reason", reason)],
    );
}

/// One sample per hold a verb gave back.
pub fn push_holds(sink: &MetricsSink, holds: &[crate::lock::Hold]) {
    for h in holds {
        if let crate::lock::Hold::Released { repo, verb, held } = h {
            sink.push(
                &[metrics::Point::Seconds {
                    name: LOCK_HOLD,
                    value: held.as_secs_f64(),
                }],
                &[("verb", verb), ("repo", repo)],
            );
        }
    }
}

/// The batch lifecycle event a successful `queue` operation is.
pub fn batch_event(op: &str) -> Option<&'static str> {
    match op {
        "open-batch" => Some("opened"),
        "abandon" => Some("abandoned"),
        "land-local" => Some("landed"),
        "rollback-local" => Some("rolled_back"),
        "eject" => Some("ejected"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_otel::metrics::fixture;

    #[test_id(t3ly2k4)]
    #[test]
    fn a_run_pushes_its_count_and_seconds_labelled_by_component_operation_and_outcome() {
        let (code, got) = fixture::capture(|s| run(s, Some("submit"), || 1));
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
            (Some("queue"), Some("submit"), Some("error"))
        );
        assert!(
            got.iter().any(|c| c.name == metrics::RUN_DURATION),
            "run seconds pushed"
        );
    }

    #[test_id(tfrinc4)]
    #[test]
    fn a_regate_run_is_counted_under_its_own_name() {
        assert_eq!(operation(Some("regate")), "regate");
    }

    #[test_id(tj7w628)]
    #[test]
    fn each_queue_lock_hold_a_verb_gave_back_is_one_sample_by_verb_and_repo() {
        let (_, got) = fixture::capture(|s| {
            push_holds(
                s,
                &[
                    crate::lock::Hold::Taken {
                        repo: "spira".into(),
                        verb: "round open".into(),
                    },
                    crate::lock::Hold::Released {
                        repo: "spira".into(),
                        verb: "round open".into(),
                        held: std::time::Duration::from_millis(1500),
                    },
                ],
            );
            0
        });
        let holds: Vec<_> = got.iter().filter(|c| c.name == LOCK_HOLD).collect();
        assert_eq!(holds.len(), 1, "a hold still taken is no sample");
        assert_eq!(
            (holds[0].label("verb"), holds[0].label("repo")),
            (Some("round open"), Some("spira"))
        );
    }

    #[test_id(tmxp99a)]
    #[test]
    fn the_pass_wall_time_panel_plots_the_hand_land_seconds_beside_the_pass_durations() {
        let dash: serde_json::Value = serde_json::from_str(include_str!(
            "../../spira/metrics/grafana/dashboards/rounds.json"
        ))
        .unwrap();
        let panel = dash["panels"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == 12)
            .expect("panel 12");
        assert_eq!(panel["title"], "pass wall time p90 by place");
        let exprs: Vec<&str> = panel["targets"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["expr"].as_str())
            .collect();
        assert!(exprs.iter().any(|e| e.contains(HAND_LAND)), "{exprs:?}");
        assert!(
            exprs
                .iter()
                .any(|e| e.contains("spira_cert_pass_total_seconds")),
            "positive control: the pass series is still there"
        );
    }

    #[test_id(ti0rtrg)]
    #[test]
    fn an_argument_that_is_no_operation_is_other() {
        assert_eq!(operation(Some("sp-abc123")), "other");
        assert_eq!(operation(None), "other");
    }
}
