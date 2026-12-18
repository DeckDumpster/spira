//! Wide events as OTLP log records sent to the collector. Nothing here names a field.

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
/// A gauge of the time of the scheduler's last committed turn, in epoch seconds from its own clock.
pub const SCHEDULER_TURN_AT: &str = "spira_scheduler_turn_at";
const TURN_UNIT: &str = runtime::engine::TURN_UNIT;
const TASK_RUN_UNIT: &str = runtime::engine::RUN_UNIT;
const FORGE_ACT_UNIT: &str = runtime::engine::FORGE_ACT_UNIT;
pub const FORGE_DELIVERY_TO_ACT_SECONDS: &str = "spira_runtime_forge_delivery_to_act_seconds";
/// The delivery's total again, with its non-zero parts as the `parts` label.
pub const FORGE_DELIVERY_PARTS_SECONDS: &str = "spira_runtime_forge_delivery_parts_seconds";
const FORGE_PARTS: [&str; 7] = [
    "restart",
    "before",
    "dispatch",
    "in_flight",
    "window",
    "late_start",
    "run",
];
/// Metrics only, never logged: starts no effect record carries.
const UNTALLIED_UNIT: &str = "children.untallied";

pub struct OtlpSink {
    queue: LogQueue,
    /// Pushes metrics on a thread of its own: a store that stalls costs samples, never log records.
    meter: Option<LogQueue>,
    untallied: Option<fn() -> spira_config::bounded::Untallied>,
    debug: bool,
}

/// Units the engine writes for every successful turn of the loop. A dispatch that carries `facts.unavailable` is kept. Failures, overruns and
/// quarantines are never among them, nor is a journaled effect: its record is all that is kept of it.
pub fn is_routine(fields: &Fields) -> bool {
    let text = |k: &str| match fields.get(k) {
        Some(Value::Str(s)) => s.as_str(),
        _ => "",
    };
    match text("unit") {
        "dispatch" => text("outcome") == "ok" && !fields.contains_key("facts.unavailable"),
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
        let meter = LogSink::new("", "")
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
    if body == TURN_UNIT {
        if let Some(Attr::Int(ms)) = find("turn.at_ms") {
            metrics.push(
                &[Point::Gauge {
                    name: SCHEDULER_TURN_AT,
                    value: *ms as f64 / 1e3,
                }],
                &[],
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
            let held = match find("forge.in_flight_ms") {
                Some(Attr::Int(held)) => *held,
                _ => 0,
            };
            let counted = (*ms - held).max(0) as f64 / 1e3;
            let total = Point::Seconds {
                name: FORGE_DELIVERY_TO_ACT_SECONDS,
                value: counted,
            };
            metrics.push(&[total], &[("task", task), ("kind", kind)]);
            let parts: Vec<String> = FORGE_PARTS
                .iter()
                .filter_map(|part| match find(&format!("forge.{part}_ms")) {
                    Some(Attr::Int(ms)) if *ms > 0 => Some(format!("{part} {}s", *ms as f64 / 1e3)),
                    _ => None,
                })
                .collect();
            if !parts.is_empty() {
                let total = Point::Seconds {
                    name: FORGE_DELIVERY_PARTS_SECONDS,
                    value: counted,
                };
                let parts = parts.join(", ");
                metrics.push(
                    &[total],
                    &[("task", task), ("kind", kind), ("parts", &parts)],
                );
            }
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
        let metric_only = matches!(fields.get("unit"), Some(Value::Str(u)) if u == TASK_RUN_UNIT || u == TURN_UNIT);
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

#[cfg(test)]
mod tests {
    use super::*;
    use runtime::event::{
        Command, Ctx, Event, EventKind, EventKindTag, Handler, Projection, Registration,
    };
    use runtime::taskrig::TaskRig;

    const TICK: EventKindTag = "t.tick";

    struct Acts;

    impl Handler for Acts {
        fn interests(&self) -> &[EventKindTag] {
            &[TICK]
        }

        fn handle(&self, _: &Ctx, _: &Projection, _: &Event) -> Vec<Command> {
            vec![Command::Emit(EventKind::new("t.done", ""))]
        }
    }

    struct Failing;

    impl runtime::facts::FactSource for Failing {
        fn fetch(&self, _: &str, _: &[decider::Ask]) -> Result<decider::Facts, String> {
            Err("store unavailable".into())
        }
    }

    fn written_dispatches(
        source: Option<std::sync::Arc<dyn runtime::facts::FactSource>>,
        declares: &[decider::Ask],
    ) -> usize {
        let reg = Registration::new("t", Acts).with_facts(declares);
        let mut rig = TaskRig::new(1, reg).unwrap();
        if let Some(source) = source {
            rig = rig.with_facts(source);
        }
        rig.tick("t.stream", EventKind::new(TICK, "")).unwrap();
        let fake = spira_otel::fixture::Collector::start();
        let sink = OtlpSink::new(LogSink::new(fake.addr(), "rt"), 64, false);
        for fields in rig.wide_records() {
            sink.emit(&fields);
        }
        sink.close();
        fake.events().len()
    }

    struct Fetching;

    impl runtime::facts::FactSource for Fetching {
        fn fetch(&self, _: &str, _: &[decider::Ask]) -> Result<decider::Facts, String> {
            Ok(decider::Facts::default())
        }
    }

    #[test_id(tr3d6zq)]
    #[test]
    fn a_task_whose_facts_arrive_and_a_task_that_declared_none_write_no_dispatch_record() {
        let live = [decider::Ask::LiveLifecycle];
        assert_eq!(
            written_dispatches(Some(std::sync::Arc::new(Fetching)), &live),
            0
        );
        assert_eq!(written_dispatches(None, &[]), 0);
    }

    #[test_id(tj2c8pm)]
    #[test]
    fn the_production_sink_writes_the_dispatch_of_a_turn_whose_facts_were_unavailable_though_it_ended_ok(
    ) {
        let reg = Registration::new("t", Acts).with_facts(&[decider::Ask::read("seq", vec![])]);
        let mut rig = TaskRig::new(1, reg)
            .unwrap()
            .with_facts(std::sync::Arc::new(Failing));
        rig.tick("t.stream", EventKind::new(TICK, "")).unwrap();
        let fake = spira_otel::fixture::Collector::start();
        let sink = OtlpSink::new(LogSink::new(fake.addr(), "rt"), 64, false);
        for fields in rig.wide_records() {
            sink.emit(&fields);
        }
        sink.close();
        let written = fake.events();
        let attr = |r: &spira_otel::fixture::Event, k: &str| match r.attr(k) {
            Some(Attr::Str(s)) => Some(s.clone()),
            _ => None,
        };
        let hit: Vec<_> = written
            .iter()
            .filter(|r| attr(r, "facts.unavailable").is_some())
            .collect();
        assert_eq!(hit.len(), 1, "{written:?}");
        assert_eq!(attr(hit[0], "handler"), Some("t".to_string()));
        assert_eq!(attr(hit[0], "outcome"), Some("ok".to_string()));
        assert_eq!(
            attr(hit[0], "facts.unavailable"),
            Some("seq: store unavailable".to_string())
        );
    }

    fn forge_act() -> Fields {
        let mut fields = Fields::new();
        let mut set = |k: &str, v: Value| {
            fields.insert(k.to_string(), v);
        };
        set("unit", Value::Str(FORGE_ACT_UNIT.into()));
        set("task", Value::Str("intake.gh".into()));
        set("forge.kind", Value::Str("issue".into()));
        set("forge.delivery_to_act_ms", Value::Int(14_000));
        for (part, ms) in [
            ("restart", 30_000),
            ("before", 0),
            ("dispatch", 0),
            ("in_flight", 3_000),
            ("window", 4_000),
            ("late_start", 0),
            ("run", 7_000),
        ] {
            set(&format!("forge.{part}_ms"), Value::Int(ms));
        }
        fields
    }

    #[test_id(tr64vio)]
    #[test]
    fn a_forge_act_unit_is_written_with_every_part_and_still_pushes_its_total() {
        let logs = spira_otel::fixture::Collector::start();
        let store = spira_otel::fixture::Sink::start();
        let metrics = MetricsSink::new(Some(store.addr()), "rt", std::time::Duration::from_secs(5));
        let sink = OtlpSink::with_metrics(LogSink::new(logs.addr(), "rt"), 64, metrics, false);
        sink.emit(&forge_act());
        sink.close();
        let written = logs.events();
        assert_eq!(written.len(), 1, "{written:?}");
        let int = |k: &str| match written[0].attr(k) {
            Some(Attr::Int(i)) => Some(*i),
            _ => None,
        };
        for (part, ms) in [
            ("restart", 30_000),
            ("before", 0),
            ("dispatch", 0),
            ("in_flight", 3_000),
            ("window", 4_000),
            ("late_start", 0),
            ("run", 7_000),
        ] {
            assert_eq!(int(&format!("forge.{part}_ms")), Some(ms), "{part}");
        }
        assert_eq!(int("forge.delivery_to_act_ms"), Some(14_000));
        let pushed = store.received(std::time::Duration::from_secs(3));
        let of = |name: &str| -> Vec<_> { pushed.iter().filter(|p| p.name == name).collect() };
        let total = of(FORGE_DELIVERY_TO_ACT_SECONDS);
        assert_eq!(total.len(), 1, "{pushed:?}");
        assert_eq!(total[0].value, 11.0);
        assert_eq!(total[0].labels.len(), 2, "{:?}", total[0].labels);
        assert_eq!(total[0].label("task"), Some("intake.gh"));
        assert_eq!(total[0].label("kind"), Some("issue"));
        let parts = of(FORGE_DELIVERY_PARTS_SECONDS);
        assert_eq!(parts.len(), 1, "{pushed:?}");
        assert_eq!(parts[0].value, 11.0);
        assert_eq!(
            parts[0].label("parts"),
            Some("restart 30s, in_flight 3s, window 4s, run 7s")
        );
    }
}
