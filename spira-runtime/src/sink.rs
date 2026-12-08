//! Wide events as OTLP log records through the collector's file receiver. Nothing here names a field.

use runtime::{Fields, Value, WideSink};
use spira_otel::logs::{Attr, LogQueue, LogSink};
use spira_otel::metrics::{MetricsSink, Point};

/// A gauge of a monotonic total: the store drops sums, so the alarm reads the latest value.
pub const SPILLED_TOTAL: &str = "spira_runtime_offload_spilled_total";
/// A gauge of the runs of a task that found work on the sweep alone: each is a missed wake-up.
pub const SWEEP_FOUND_TOTAL: &str = "spira_runtime_sweep_found_total";
/// A count of the runs each task began, by task and the kind of event that began them.
pub const TASK_RUNS_TOTAL: &str = "spira_runtime_task_runs_total";
/// A count of the programs started, by task, effect and program; outside any effect run the task is
/// the starting thread's name and the effect is empty.
pub const CHILDREN_STARTED: &str = "spira_runtime_children_started";
/// The thread CPU an effect used on its offload thread, in seconds, by task and effect.
pub const EFFECT_CPU_SECONDS: &str = "spira_runtime_effect_cpu_seconds";
const CPU_US: &str = "effect.cpu_us";
/// A count of the read calls an effect made, by task and effect.
pub const EFFECT_READ_CALLS: &str = "spira_runtime_effect_read_calls";
const READ_CALLS: &str = "effect.read_calls";
const CHILDREN_PREFIX: &str = "effect.children.";
const EFFECT_UNIT: &str = "effect";
const SPENT_UNIT: &str = "offload.spent";
const SPILL_UNIT: &str = "offload.spill";
const SWEEP_FOUND_UNIT: &str = "wake.sweep_found";
const TASK_RUN_UNIT: &str = runtime::engine::RUN_UNIT;
const FORGE_ACT_UNIT: &str = runtime::engine::FORGE_ACT_UNIT;
pub const FORGE_DELIVERY_TO_ACT_SECONDS: &str = "spira_runtime_forge_delivery_to_act_seconds";
/// Metrics only, never logged: starts no effect record carries.
const UNTALLIED_UNIT: &str = "children.untallied";

pub struct OtlpSink {
    queue: LogQueue,
    /// Pushes metrics on a thread of its own: a store that stalls costs samples, never log records.
    meter: Option<LogQueue>,
    untallied: Option<fn() -> spira_config::bounded::Untallied>,
    debug: bool,
}

/// Units the engine writes for every successful turn of the loop. Failures, overruns and
/// quarantines are never among them, nor is a journaled effect: its record is all that is kept of it.
pub fn is_routine(fields: &Fields) -> bool {
    let text = |k: &str| match fields.get(k) {
        Some(Value::Str(s)) => s.as_str(),
        _ => "",
    };
    match text("unit") {
        "dispatch" => text("outcome") == "ok",
        "effect" => {
            text("effect.outcome") == "succeeded"
                && fields.get("effect.journaled") == Some(&Value::Bool(false))
                && !fields.keys().any(|k| k.starts_with(CHILDREN_PREFIX))
        }
        "effect.deferred" => true,
        _ => false,
    }
}

impl OtlpSink {
    pub fn new(sink: LogSink, cap: usize, debug: bool) -> OtlpSink {
        OtlpSink {
            queue: sink.queue(cap),
            meter: None,
            untallied: None,
            debug,
        }
    }

    /// Each record that carries a measurement also pushes it, from a second queue of `cap` records.
    pub fn with_metrics(sink: LogSink, cap: usize, metrics: MetricsSink, debug: bool) -> OtlpSink {
        // Fed by `pass_on` alone, so this queue's own log sink is never written.
        let meter = LogSink::new(std::path::PathBuf::new(), "")
            .queue_then(cap, move |body, attrs| push_metrics(&metrics, body, attrs));
        OtlpSink {
            meter: Some(meter),
            ..OtlpSink::new(sink, cap, debug)
        }
    }

    /// The served scheduler's sink: also pushes what the process starts outside any effect.
    pub fn production(sink: LogSink, cap: usize, metrics: MetricsSink, debug: bool) -> OtlpSink {
        OtlpSink {
            untallied: Some(spira_config::bounded::take_untallied),
            ..OtlpSink::with_metrics(sink, cap, metrics, debug)
        }
    }

    fn drain_untallied(&self) {
        let (Some(source), Some(meter)) = (self.untallied, &self.meter) else {
            return;
        };
        for ((task, effect, program), n) in source() {
            let attrs = [
                ("task".to_string(), Attr::Str(task)),
                ("effect.kind".to_string(), Attr::Str(effect)),
                (format!("{CHILDREN_PREFIX}{program}"), Attr::Int(n as i64)),
            ];
            meter.pass_on(UNTALLIED_UNIT, &attrs);
        }
    }

    /// Returns once every record taken so far is written and its metrics pushed.
    pub fn close(self) {
        self.drain_untallied();
        self.queue.close();
        if let Some(meter) = self.meter {
            meter.close();
        }
    }
}

fn push_metrics(metrics: &MetricsSink, body: &str, attrs: &[(String, Attr)]) {
    let find = |key: &str| attrs.iter().find(|(k, _)| k == key).map(|(_, v)| v);
    let push_children = |task: &str, effect: &str| {
        for (k, v) in attrs {
            if let (Some(program), Attr::Int(n)) = (k.strip_prefix(CHILDREN_PREFIX), v) {
                metrics.push(
                    &[Point::Count {
                        name: CHILDREN_STARTED,
                        value: *n as u64,
                    }],
                    &[("task", task), ("effect", effect), ("program", program)],
                );
            }
        }
    };
    if body == UNTALLIED_UNIT {
        if let (Some(Attr::Str(task)), Some(Attr::Str(effect))) =
            (find("task"), find("effect.kind"))
        {
            push_children(task, effect);
        }
        return;
    }
    if body == EFFECT_UNIT {
        if let (Some(Attr::Str(task)), Some(Attr::Str(effect))) =
            (find("task"), find("effect.kind"))
        {
            let mut cost = Vec::new();
            if let Some(Attr::Int(us)) = find(CPU_US) {
                cost.push(Point::Seconds {
                    name: EFFECT_CPU_SECONDS,
                    value: *us as f64 / 1e6,
                });
            }
            if let Some(Attr::Int(n)) = find(READ_CALLS) {
                cost.push(Point::Count {
                    name: EFFECT_READ_CALLS,
                    value: *n as u64,
                });
            }
            if !cost.is_empty() {
                metrics.push(&cost, &[("task", task), ("effect", effect)]);
            }
            push_children(task, effect);
        }
        return;
    }
    if body == SPENT_UNIT {
        if let Some(Attr::Str(what)) = find("what") {
            let mut cost = Vec::new();
            if let Some(Attr::Int(us)) = find("offload.cpu_us") {
                cost.push(Point::Seconds {
                    name: EFFECT_CPU_SECONDS,
                    value: *us as f64 / 1e6,
                });
            }
            if let Some(Attr::Int(n)) = find("offload.read_calls") {
                cost.push(Point::Count {
                    name: EFFECT_READ_CALLS,
                    value: *n as u64,
                });
            }
            if !cost.is_empty() {
                metrics.push(&cost, &[("task", what), ("effect", "")]);
            }
        }
        return;
    }
    if body == TASK_RUN_UNIT {
        if let (Some(Attr::Str(task)), Some(Attr::Str(cause))) = (find("task"), find("cause")) {
            metrics.push(
                &[Point::Count {
                    name: TASK_RUNS_TOTAL,
                    value: 1,
                }],
                &[("task", task), ("cause", cause)],
            );
        }
        return;
    }
    if body == FORGE_ACT_UNIT {
        if let (Some(Attr::Str(task)), Some(Attr::Str(kind)), Some(Attr::Int(ms))) = (
            find("task"),
            find("forge.kind"),
            find("forge.delivery_to_act_ms"),
        ) {
            metrics.push(
                &[Point::Seconds {
                    name: FORGE_DELIVERY_TO_ACT_SECONDS,
                    value: *ms as f64 / 1e3,
                }],
                &[("task", task), ("kind", kind)],
            );
        }
        return;
    }
    if body == SWEEP_FOUND_UNIT {
        if let (Some(Attr::Str(task)), Some(Attr::Int(total))) =
            (find("task"), find("wake.sweep_found_total"))
        {
            metrics.push(
                &[Point::Gauge {
                    name: SWEEP_FOUND_TOTAL,
                    value: *total as f64,
                }],
                &[("task", task)],
            );
        }
        return;
    }
    if body != SPILL_UNIT {
        return;
    }
    if let (Some(Attr::Str(what)), Some(Attr::Int(total))) =
        (find("what"), find("offload.spilled_total"))
    {
        metrics.push(
            &[Point::Gauge {
                name: SPILLED_TOTAL,
                value: *total as f64,
            }],
            &[("what", what)],
        );
    }
}

fn attr(v: &Value) -> Attr {
    match v {
        Value::Str(s) => Attr::Str(s.clone()),
        Value::Int(i) => Attr::Int(*i),
        Value::Float(f) => Attr::Float(*f),
        Value::Bool(b) => Attr::Bool(*b),
        Value::Strs(v) => Attr::Strs(v.clone()),
        Value::Ints(v) => Attr::Ints(v.clone()),
        Value::Floats(v) => Attr::Floats(v.clone()),
        Value::Bools(v) => Attr::Bools(v.clone()),
    }
}

impl WideSink for OtlpSink {
    fn emit(&self, fields: &Fields) {
        self.drain_untallied();
        let metric_only = matches!(fields.get("unit"), Some(Value::Str(u)) if u == TASK_RUN_UNIT || u == FORGE_ACT_UNIT);
        let unwritten = metric_only || (!self.debug && is_routine(fields));
        // An idle task's cost is mostly in routine effects: they are measured, never logged.
        if unwritten
            && !metric_only
            && !fields.contains_key(CPU_US)
            && !fields.contains_key(READ_CALLS)
        {
            return;
        }
        let unit = match fields.get("unit") {
            Some(Value::Str(u)) => u.as_str(),
            _ => "unit",
        };
        let attrs: Vec<(String, Attr)> = fields.iter().map(|(k, v)| (k.clone(), attr(v))).collect();
        if !unwritten {
            self.queue.emit(unit, &attrs);
        }
        if let Some(meter) = &self.meter {
            meter.pass_on(unit, &attrs);
        }
    }
}

/// A turn's run of a task is counted at the metrics endpoint.
pub fn declared() -> Vec<crate::compose::Declared> {
    use crate::compose::{Declared, Delivery};
    let drive =
        |hosted: &crate::compose::Hosted, drive: &crate::compose::Drive| (drive.turns)(hosted);
    vec![Declared {
        delivers: Delivery::Metric(TASK_RUNS_TOTAL),
        drive,
    }]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(pairs: &[(&str, &str)]) -> Fields {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), Value::Str(v.to_string())))
            .collect()
    }

    fn effect_succeeded(journaled: bool) -> Fields {
        let mut f = rec(&[("unit", "effect"), ("effect.outcome", "succeeded")]);
        f.insert("effect.journaled".into(), Value::Bool(journaled));
        f
    }

    #[test_id(txvl7rl)]
    #[test]
    fn successful_turns_are_routine_and_failures_and_anomalies_are_not() {
        for routine in [
            rec(&[("unit", "dispatch"), ("outcome", "ok")]),
            effect_succeeded(false),
            rec(&[("unit", "effect.deferred")]),
        ] {
            assert!(is_routine(&routine), "{routine:?}");
        }
        for kept in [
            rec(&[("unit", "dispatch"), ("outcome", "error")]),
            rec(&[("unit", "dispatch"), ("outcome", "panic")]),
            rec(&[("unit", "loop.turn"), ("outcome", "ok")]),
            rec(&[("unit", "loop.turn"), ("outcome", "overrun")]),
            rec(&[("unit", "effect"), ("effect.outcome", "failed")]),
            rec(&[("unit", "effect"), ("effect.outcome", "timed_out")]),
            rec(&[("unit", "quarantine"), ("outcome", "quarantined")]),
            rec(&[("unit", "offload.spill")]),
            rec(&[("unit", "watchdog.restart"), ("outcome", "restarted")]),
        ] {
            assert!(!is_routine(&kept), "{kept:?}");
        }
    }

    #[test_id(t7xusbh)]
    #[test]
    fn a_succeeded_journaled_effect_is_kept_and_a_succeeded_probe_is_routine() {
        assert!(!is_routine(&effect_succeeded(true)));
        assert!(is_routine(&effect_succeeded(false)));
    }

    #[test_id(t2xhurx)]
    #[test]
    fn a_succeeded_effect_that_started_programs_is_kept_and_counts_each_program() {
        let mut started = effect_succeeded(false);
        assert!(is_routine(&started), "no children: still routine");
        started.insert("effect.children.git".into(), Value::Int(2));
        assert!(!is_routine(&started));
        let attrs = vec![
            ("task".to_string(), Attr::Str("hel.reap_terminal".into())),
            ("effect.kind".to_string(), Attr::Str("reap".into())),
            ("effect.children.git".to_string(), Attr::Int(2)),
        ];
        let (_, got) = spira_otel::metrics::fixture::capture(|m| push_metrics(m, "effect", &attrs));
        assert_eq!(got.len(), 1, "{got:?}");
        let g = &got[0];
        assert_eq!(
            (
                g.name.as_str(),
                g.value,
                g.label("task"),
                g.label("effect"),
                g.label("program")
            ),
            (
                CHILDREN_STARTED,
                2.0,
                Some("hel.reap_terminal"),
                Some("reap"),
                Some("git")
            )
        );
    }

    #[test_id(tzr4m9c)]
    #[test]
    fn a_task_run_pushes_one_count_labelled_by_task_and_cause_kind_alone() {
        let attrs = vec![
            ("task".to_string(), Attr::Str("watch.perf".into())),
            ("cause".to_string(), Attr::Str("store".into())),
        ];
        let (_, got) = spira_otel::metrics::fixture::capture(|m| {
            push_metrics(m, runtime::engine::RUN_UNIT, &attrs)
        });
        assert_eq!(got.len(), 1, "{got:?}");
        let g = &got[0];
        assert_eq!(
            (g.name.as_str(), g.value, g.label("task"), g.label("cause")),
            (TASK_RUNS_TOTAL, 1.0, Some("watch.perf"), Some("store"))
        );
    }

    #[test_id(tg8k7lf)]
    #[test]
    fn an_effects_cpu_is_pushed_in_seconds_by_task_and_effect_and_leaves_it_routine() {
        let mut spent = effect_succeeded(false);
        spent.insert(CPU_US.into(), Value::Int(2_500_000));
        assert!(is_routine(&spent));
        let attrs = vec![
            ("task".to_string(), Attr::Str("watch.perf".into())),
            ("effect.kind".to_string(), Attr::Str("probe".into())),
            (CPU_US.to_string(), Attr::Int(2_500_000)),
        ];
        let (_, got) = spira_otel::metrics::fixture::capture(|m| push_metrics(m, "effect", &attrs));
        assert_eq!(got.len(), 1, "{got:?}");
        let g = &got[0];
        assert_eq!(
            (g.name.as_str(), g.value, g.label("task"), g.label("effect")),
            (EFFECT_CPU_SECONDS, 2.5, Some("watch.perf"), Some("probe"))
        );
    }

    #[test_id(tb0zch0)]
    #[test]
    fn an_effects_read_calls_are_pushed_as_a_count_by_task_and_effect() {
        let attrs = vec![
            ("task".to_string(), Attr::Str("watch.perf".into())),
            ("effect.kind".to_string(), Attr::Str("probe".into())),
            ("effect.read_calls".to_string(), Attr::Int(7)),
        ];
        let (_, got) = spira_otel::metrics::fixture::capture(|m| push_metrics(m, "effect", &attrs));
        assert_eq!(got.len(), 1, "{got:?}");
        let g = &got[0];
        assert_eq!(
            (g.name.as_str(), g.value, g.label("task"), g.label("effect")),
            (
                "spira_runtime_effect_read_calls",
                7.0,
                Some("watch.perf"),
                Some("probe")
            )
        );
    }

    #[test_id(tsk5pnt)]
    #[test]
    fn a_pool_spend_record_is_pushed_as_reads_and_cpu_under_its_name_with_no_effect() {
        let attrs = vec![
            ("what".to_string(), Attr::Str("t.reader".into())),
            ("offload.read_calls".to_string(), Attr::Int(50)),
            ("offload.cpu_us".to_string(), Attr::Int(2_500_000)),
        ];
        let (_, got) =
            spira_otel::metrics::fixture::capture(|m| push_metrics(m, "offload.spent", &attrs));
        let got: Vec<_> = got
            .iter()
            .map(|g| (g.name.as_str(), g.value, g.label("task"), g.label("effect")))
            .collect();
        assert_eq!(
            got,
            [
                (EFFECT_CPU_SECONDS, 2.5, Some("t.reader"), Some("")),
                (EFFECT_READ_CALLS, 50.0, Some("t.reader"), Some(""))
            ]
        );
    }

    #[test_id(tzcvou9)]
    #[test]
    fn a_routine_effects_cpu_is_pushed_though_its_record_is_not_written() {
        let d = testkit::TempDir::new("sink-routine-cpu");
        let mut spent = effect_succeeded(false);
        for (k, v) in [("task", "watch.perf"), ("effect.kind", "probe")] {
            spent.insert(k.into(), Value::Str(v.into()));
        }
        spent.insert(CPU_US.into(), Value::Int(2_500_000));
        let cap = spira_otel::metrics::fixture::Capture::start();
        let metrics = MetricsSink::new(Some(&cap.addr), "svc", std::time::Duration::from_secs(30));
        let s = OtlpSink::with_metrics(LogSink::new(d.path(), "svc"), 8, metrics, false);
        s.emit(&spent);
        s.close();
        let got = cap.settled();
        assert_eq!(
            got.iter()
                .map(|g| (g.name.as_str(), g.value))
                .collect::<Vec<_>>(),
            [(EFFECT_CPU_SECONDS, 2.5)]
        );
        assert!(
            spira_otel::logs::read_all(d.path(), "svc").is_empty(),
            "a routine record stays out of the log"
        );
    }

    #[test_id(tz2oygb)]
    #[test]
    fn a_routine_effects_read_calls_are_pushed_alone_or_beside_its_cpu_and_its_record_is_not_written(
    ) {
        for (attrs, want) in [
            (vec![READ_CALLS], vec![(EFFECT_READ_CALLS, 7.0)]),
            (
                vec![CPU_US, READ_CALLS],
                vec![(EFFECT_CPU_SECONDS, 0.000007), (EFFECT_READ_CALLS, 7.0)],
            ),
        ] {
            let d = testkit::TempDir::new("sink-routine-reads");
            let mut spent = effect_succeeded(false);
            for (k, v) in [("task", "watch.perf"), ("effect.kind", "probe")] {
                spent.insert(k.into(), Value::Str(v.into()));
            }
            for k in attrs {
                spent.insert(k.into(), Value::Int(7));
            }
            let cap = spira_otel::metrics::fixture::Capture::start();
            let metrics =
                MetricsSink::new(Some(&cap.addr), "svc", std::time::Duration::from_secs(30));
            let s = OtlpSink::with_metrics(LogSink::new(d.path(), "svc"), 8, metrics, false);
            s.emit(&spent);
            s.close();
            assert_eq!(
                cap.settled()
                    .iter()
                    .map(|g| (g.name.as_str(), g.value))
                    .collect::<Vec<_>>(),
                want
            );
            assert!(
                spira_otel::logs::read_all(d.path(), "svc").is_empty(),
                "a routine record stays out of the log"
            );
        }
    }

    #[test_id(tl9y8i6)]
    #[test]
    fn routine_records_reach_the_file_only_in_debug() {
        for (debug, want) in [(false, 0), (true, 1)] {
            let d = testkit::TempDir::new("sink-routine");
            let s = OtlpSink::new(LogSink::new(d.path(), "svc"), 8, debug);
            s.emit(&rec(&[("unit", "effect.deferred")]));
            s.close();
            assert_eq!(
                spira_otel::logs::read_all(d.path(), "svc").len(),
                want,
                "debug={debug}"
            );
        }
        let d = testkit::TempDir::new("sink-anomaly");
        let s = OtlpSink::new(LogSink::new(d.path(), "svc"), 8, false);
        s.emit(&rec(&[("unit", "dispatch"), ("outcome", "error")]));
        s.close();
        assert_eq!(
            spira_otel::logs::read_all(d.path(), "svc").len(),
            1,
            "positive control: a failure is written"
        );
    }

    #[test_id(tumuac4)]
    #[test]
    fn a_forge_act_record_pushes_its_delivery_to_act_time_in_seconds_by_task_and_kind() {
        let attrs = vec![
            ("task".to_string(), Attr::Str("intake.gh".into())),
            ("forge.kind".to_string(), Attr::Str("issue".into())),
            ("forge.delivery_to_act_ms".to_string(), Attr::Int(2_500)),
        ];
        let (_, got) =
            spira_otel::metrics::fixture::capture(|m| push_metrics(m, FORGE_ACT_UNIT, &attrs));
        assert_eq!(got.len(), 1, "{got:?}");
        let g = &got[0];
        assert_eq!(
            (g.name.as_str(), g.value, g.label("task"), g.label("kind")),
            (
                FORGE_DELIVERY_TO_ACT_SECONDS,
                2.5,
                Some("intake.gh"),
                Some("issue")
            )
        );
    }

    #[test_id(t8ysd7s)]
    #[test]
    fn a_sweep_found_record_pushes_its_total_as_a_gauge_labelled_by_task() {
        let rec = |unit: &str| {
            vec![
                ("task".to_string(), Attr::Str("a".into())),
                ("wake.sweep_found_total".to_string(), Attr::Int(3)),
                ("unit".to_string(), Attr::Str(unit.into())),
            ]
        };
        let (_, got) = spira_otel::metrics::fixture::capture(|m| {
            push_metrics(m, "dispatch", &rec("dispatch"));
            push_metrics(m, SWEEP_FOUND_UNIT, &rec(SWEEP_FOUND_UNIT));
        });
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(
            (got[0].name.as_str(), got[0].value, got[0].label("task")),
            (SWEEP_FOUND_TOTAL, 3.0, Some("a"))
        );
    }

    fn series_named(text: &str) -> std::collections::BTreeSet<String> {
        let ident = |c: char| c.is_ascii_alphanumeric() || c == '_';
        text.match_indices("spira_")
            .filter(|(i, _)| !text[..*i].ends_with(ident))
            .map(|(i, _)| text[i..].chars().take_while(|c| ident(*c)).collect())
            .collect()
    }

    #[test_id(to2hk0z)]
    #[test]
    fn the_harness_cost_forge_panels_and_alerts_name_only_series_the_code_pushes_and_every_series_is_charted(
    ) {
        use crate::sources::forge_hook::{CAUGHT_UP, DROPPED, RECEIVED, REFUSED};
        let pushed: std::collections::BTreeSet<String> = [
            forge::spend::CALLS,
            RECEIVED,
            REFUSED,
            DROPPED,
            CAUGHT_UP,
            FORGE_DELIVERY_TO_ACT_SECONDS,
            TASK_RUNS_TOTAL,
        ]
        .map(String::from)
        .into();
        let board: serde_json::Value = serde_json::from_str(include_str!(
            "../../spira/metrics/grafana/dashboards/harness-cost.json"
        ))
        .unwrap();
        let charted = |title: &str| {
            board["panels"]
                .as_array()
                .unwrap()
                .iter()
                .find(|p| p["title"].as_str() == Some(title))
                .unwrap_or_else(|| panic!("no panel {title}"))
                .to_string()
        };
        let panels = [charted("GitHub API calls per hour by forge task"), charted("forge.changed deliveries per hour: received, refused and dropped by reason, caught up"), charted("seconds from an issue delivery to intake.gh's act"), charted("seconds from a check delivery to queue.step's act")];
        let alerts =
            include_str!("../../spira/metrics/grafana/provisioning/alerting/forge-wakes.yaml");
        let named: std::collections::BTreeSet<String> = panels
            .iter()
            .map(|p| series_named(p))
            .chain([series_named(
                &alerts
                    .lines()
                    .filter(|l| l.contains("expr:"))
                    .collect::<String>(),
            )])
            .flatten()
            .collect();
        assert_eq!(
            named.difference(&pushed).collect::<Vec<_>>(),
            Vec::<&String>::new(),
            "a series nothing pushes"
        );
        let on_panels: std::collections::BTreeSet<String> =
            panels.iter().flat_map(|p| series_named(p)).collect();
        assert_eq!(
            pushed.difference(&on_panels).collect::<Vec<_>>(),
            [&TASK_RUNS_TOTAL.to_string()],
            "every series but the run count the alert reads is on a panel"
        );
        for task in forge::spend::FORGE_TASKS {
            assert!(
                panels[0].contains(task) && alerts.contains(task),
                "{task} is counted on the panel and watched by the alert"
            );
        }
    }

    #[test_id(tno3cdu)]
    #[test]
    fn the_dashboard_has_the_scheduler_idle_cost_row_and_queries_the_pushed_series() {
        let board: serde_json::Value = serde_json::from_str(include_str!(
            "../../spira/metrics/grafana/dashboards/bead-store.json"
        ))
        .unwrap();
        let panels = board["panels"].as_array().unwrap();
        assert!(panels.iter().any(|p| p["type"] == "row"
            && p["title"]
                .as_str()
                .is_some_and(|t| t.contains("Scheduler idle cost"))));
        let exprs: Vec<String> = panels
            .iter()
            .filter(|p| p["type"] != "row")
            .flat_map(|p| {
                p["targets"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|t| t["expr"].as_str().unwrap_or_default().to_string())
            })
            .collect();
        assert_eq!(
            exprs
                .iter()
                .filter(|e| e.contains(SWEEP_FOUND_TOTAL))
                .count(),
            1
        );
        let runs = panels
            .iter()
            .find(|p| p["title"] == "Scheduler runs by task and cause")
            .expect("the runs-by-cause panel");
        assert!(runs["targets"][0]["expr"]
            .as_str()
            .unwrap()
            .contains(TASK_RUNS_TOTAL));
        assert_eq!(
            exprs
                .iter()
                .filter(|e| e.contains("spira_lc_requests")
                    && e.contains(r#"caller="spira-runtime""#)
                    && e.contains(r#"verb!="watch""#))
                .count(),
            2
        );
        let ids: Vec<u64> = panels.iter().map(|p| p["id"].as_u64().unwrap()).collect();
        assert_eq!(
            ids.iter().collect::<std::collections::BTreeSet<_>>().len(),
            ids.len(),
            "panel ids are unique"
        );
    }

    #[test_id(tkzdxyb)]
    #[test]
    fn the_runtime_row_charts_wakes_by_cause_from_the_pushed_series() {
        let board: serde_json::Value = serde_json::from_str(include_str!(
            "../../spira/metrics/grafana/dashboards/bead-store.json"
        ))
        .unwrap();
        let panels = board["panels"].as_array().unwrap();
        let row = panels
            .iter()
            .position(|p| {
                p["type"] == "row"
                    && p["title"]
                        .as_str()
                        .is_some_and(|t| t.contains("Scheduler idle cost"))
            })
            .expect("the runtime row");
        let panel = panels[row..]
            .iter()
            .find(|p| p["title"] == "Wakes by cause")
            .expect("the Wakes by cause panel, in the runtime row");
        let expr = panel["targets"][0]["expr"].as_str().unwrap();
        assert!(
            expr.starts_with("sum by (cause) (")
                && expr.contains(&format!("sum_over_time({TASK_RUNS_TOTAL}[$__interval])")),
            "{expr}"
        );
        assert!(
            expr.contains(r#""cause", "deadline", "cause", "timer""#),
            "{expr}"
        );
        assert!(
            expr.contains(r#""cause", "other", "cause", "boot|period|event|sweep|look|backstop""#),
            "{expr}"
        );
    }

    #[test_id(te20smz)]
    #[test]
    fn a_metrics_store_that_never_answers_costs_no_log_record() {
        let stalled = spira_otel::fixture::Collector::hanging();
        let d = testkit::TempDir::new("sink-stalled-metrics");
        // Each push waits out this deadline, far longer than the emits below take.
        let metrics = MetricsSink::new(
            Some(stalled.addr()),
            "svc",
            std::time::Duration::from_millis(50),
        );
        let s = OtlpSink::with_metrics(LogSink::new(d.path(), "svc"), 4, metrics, false);
        let mut spent = effect_succeeded(false);
        for (k, v) in [("task", "watch.perf"), ("effect.kind", "probe")] {
            spent.insert(k.into(), Value::Str(v.into()));
        }
        spent.insert(CPU_US.into(), Value::Int(1));
        for _ in 0..64 {
            s.emit(&spent);
        }
        s.emit(&rec(&[("unit", "dispatch"), ("outcome", "error")]));
        s.close();
        assert_eq!(spira_otel::logs::read_all(d.path(), "svc").len(), 1);
    }

    // The store holds one gauge sample per event, so a window is summed: `increase` and `rate` read these as counters.
    #[test_id(t3tcmsx)]
    #[test]
    fn the_proc_starts_dashboard_sums_the_scheduler_child_starts_and_offload_cpu_by_task() {
        let board: serde_json::Value = serde_json::from_str(include_str!(
            "../../spira/metrics/grafana/dashboards/proc-starts.json"
        ))
        .unwrap();
        let panels = board["panels"].as_array().unwrap();
        for (title, by, series) in [
            (
                "scheduler child starts by task, program",
                "sum by (task, program) (",
                CHILDREN_STARTED,
            ),
            (
                "scheduler offload CPU by task (cores)",
                "sum by (task) (",
                EFFECT_CPU_SECONDS,
            ),
            (
                "scheduler read calls/s by task, effect",
                "sum by (task, effect) (",
                "spira_runtime_effect_read_calls",
            ),
        ] {
            let expr = panels
                .iter()
                .find(|p| p["title"] == title)
                .and_then(|p| p["targets"][0]["expr"].as_str())
                .unwrap_or_else(|| panic!("no panel {title}"));
            assert!(
                expr.starts_with(&format!("{by}sum_over_time({series}[$__interval]))")),
                "{expr}"
            );
        }
        let ids: Vec<u64> = panels.iter().map(|p| p["id"].as_u64().unwrap()).collect();
        assert_eq!(
            ids.iter().collect::<std::collections::BTreeSet<_>>().len(),
            ids.len(),
            "panel ids are unique"
        );
    }

    #[test_id(thiyj3d)]
    #[test]
    fn a_sweep_found_record_reaches_the_log_file_outside_debug() {
        let d = testkit::TempDir::new("sink-sweep-found");
        let s = OtlpSink::new(LogSink::new(d.path(), "svc"), 8, false);
        s.emit(&rec(&[("unit", SWEEP_FOUND_UNIT), ("task", "a")]));
        s.close();
        assert_eq!(spira_otel::logs::read_all(d.path(), "svc").len(), 1);
    }

    #[test_id(t5j8dpq)]
    #[test]
    fn a_task_run_record_is_never_written_to_the_log_even_in_debug() {
        for debug in [false, true] {
            let d = testkit::TempDir::new("sink-task-run");
            let s = OtlpSink::new(LogSink::new(d.path(), "svc"), 8, debug);
            s.emit(&rec(&[
                ("unit", TASK_RUN_UNIT),
                ("task", "a"),
                ("cause", "period"),
            ]));
            s.close();
            assert_eq!(
                spira_otel::logs::read_all(d.path(), "svc").len(),
                0,
                "debug {debug}"
            );
        }
    }
}
