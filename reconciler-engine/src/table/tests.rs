use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use runtime::ports::VirtualClock;
use serde_json::json;

use super::*;

type Gaps = Arc<Mutex<BTreeMap<String, f64>>>;
type Steps = Arc<Mutex<Vec<String>>>;

const HORIZON: u64 = 10_000;

struct World {
    gaps: Gaps,
    steps: Steps,
    clock: VirtualClock,
    records: MemRecords,
}

impl World {
    fn new() -> World {
        World { gaps: Gaps::default(), steps: Steps::default(), clock: VirtualClock::new(0), records: MemRecords::default() }
    }

    fn set(&self, row: &str, gap: f64) {
        self.gaps.lock().unwrap().insert(row.into(), gap);
    }

    fn parts(&self, name: &str) -> Parts {
        let (seen, n) = (self.gaps.clone(), name.to_string());
        let (stepper, label) = (self.steps.clone(), name.to_string());
        Parts::named(name)
            .desired(|| Some(json!(0)))
            .observe(move || match seen.lock().unwrap().get(&n) {
                Some(g) => Observation::Known(json!(g)),
                None => Observation::Unknown("unreadable".into()),
            })
            .gap(|_, observed| observed.as_f64().unwrap_or(f64::NAN))
            .step(&format!("resource-of-{name}"), move |gap| {
                stepper.lock().unwrap().push(label.clone());
                Stepped { label: "step".into(), expected_gap: gap / 2.0, horizon_ms: HORIZON }
            })
            .judge(|awaiting, gap_now| if gap_now <= awaiting.expected_gap { Judgement::Effective } else { Judgement::Ineffectual })
            .reads(Reads { prefixes: vec![format!("{name}/")], ..Reads::default() })
    }

    fn engine(&self, budget: usize) -> Engine {
        let cfg = EngineConfig { backstop_ms: 300_000, step_budget: budget, handoff: 2 };
        Engine::new(cfg, Arc::new(self.clock.clone()), Box::new(self.records.clone()))
    }

    fn with_rows(&self, budget: usize, names: &[&str]) -> Engine {
        let mut e = self.engine(budget);
        for n in names {
            e.register_parts(self.parts(n)).unwrap();
        }
        e
    }

    fn stepped(&self) -> Vec<String> {
        std::mem::take(&mut *self.steps.lock().unwrap())
    }
}

#[test_id(to6frzs)]
#[test]
fn a_row_missing_any_of_its_six_parts_is_refused_naming_the_part() {
    let w = World::new();
    let full = |skip: Part| {
        let mut p = Parts::named("r");
        if skip != Part::Desired {
            p = p.desired(|| Some(json!(0)));
        }
        if skip != Part::Observe {
            p = p.observe(|| Observation::Known(json!(0)));
        }
        if skip != Part::Gap {
            p = p.gap(|_, _| 0.0);
        }
        if skip != Part::Step {
            p = p.step("res", |_| Stepped { label: "s".into(), expected_gap: 0.0, horizon_ms: 1 });
        }
        if skip != Part::Judge {
            p = p.judge(|_, _| Judgement::Effective);
        }
        if skip != Part::Reads {
            p = p.reads(Reads { prefixes: vec!["r/".into()], ..Reads::default() });
        }
        p
    };
    for part in [Part::Desired, Part::Observe, Part::Gap, Part::Step, Part::Judge, Part::Reads] {
        let err = w.engine(3).register_parts(full(part)).unwrap_err();
        assert_eq!(err, RegisterError::MissingPart { row: "r".into(), part });
        assert!(err.to_string().contains(&part.to_string()), "{err}");
    }
    assert!(w.engine(3).register_parts(full(Part::Reads).reads(Reads { prefixes: vec!["r/".into()], ..Reads::default() })).is_ok());
}

#[test_id(tebj6ci)]
#[test]
fn a_row_that_reads_nothing_is_refused_as_missing_its_reads() {
    let w = World::new();
    let err = w.engine(3).register_parts(w.parts("r").reads(Reads::default())).unwrap_err();
    assert_eq!(err, RegisterError::MissingPart { row: "r".into(), part: Part::Reads });
}

#[test_id(tk3zlww)]
#[test]
fn two_rows_that_step_the_same_resource_are_refused_naming_both() {
    let w = World::new();
    let mut e = w.engine(3);
    e.register_parts(w.parts("first").step("shared", |_| Stepped { label: "s".into(), expected_gap: 0.0, horizon_ms: 1 })).unwrap();
    let err = e.register_parts(w.parts("second").step("shared", |_| Stepped { label: "s".into(), expected_gap: 0.0, horizon_ms: 1 })).unwrap_err();
    assert_eq!(err, RegisterError::SameResource { resource: "shared".into(), rows: ["first".into(), "second".into()] });
    let text = err.to_string();
    assert!(text.contains("first") && text.contains("second"), "{text}");
}

#[test_id(t6zev1p)]
#[test]
fn a_pass_takes_at_most_the_budget_in_steps_largest_gap_first() {
    let w = World::new();
    let mut e = w.with_rows(3, &["r1", "r2", "r3", "r4", "r5"]);
    for (n, g) in [("r1", 2.0), ("r2", 8.0), ("r3", 5.0), ("r4", 9.0), ("r5", 1.0)] {
        w.set(n, g);
    }
    let report = e.wake(&Wake::Backstop);
    assert_eq!(report.stepped, ["r4", "r2", "r3"]);
    assert_eq!(w.stepped(), ["r4", "r2", "r3"]);
    assert_eq!(report.deferred, ["r1", "r5"]);
}

#[test_id(t4llorm)]
#[test]
fn equal_gaps_step_the_longest_open_first() {
    let w = World::new();
    let mut e = w.with_rows(1, &["big", "old", "new"]);
    w.set("big", 100.0);
    w.set("old", 9.0);
    assert_eq!(e.wake(&Wake::Backstop).stepped, ["big"]);
    w.clock.advance_to(5_000);
    w.set("new", 9.0);
    w.clock.advance_to(7_000);
    assert_eq!(e.wake(&Wake::Backstop).stepped, ["old"]);
}

#[test_id(twnlly5)]
#[test]
fn a_step_awaiting_judgement_takes_no_second_step_before_the_judges_time() {
    let w = World::new();
    let mut e = w.with_rows(3, &["r"]);
    w.set("r", 8.0);
    assert_eq!(e.wake(&Wake::Backstop).stepped, ["r"]);
    w.clock.advance_to(HORIZON - 1);
    assert!(e.wake(&Wake::Backstop).stepped.is_empty());
    assert_eq!(w.stepped(), ["r"]);
}

#[test_id(thyhlfd)]
#[test]
fn a_step_judged_not_to_have_shrunk_the_gap_waits_double_the_backoff() {
    let w = World::new();
    let mut e = w.with_rows(3, &["r"]);
    w.set("r", 8.0);
    e.wake(&Wake::Backstop);
    w.clock.advance_to(HORIZON);
    let report = e.wake(&Wake::Backstop);
    assert_eq!(report.judged, [("r".to_string(), Judgement::Ineffectual)]);
    assert!(report.stepped.is_empty());
    assert_eq!(e.record_of("r").unwrap().backoff_ms, 2 * HORIZON);
    w.clock.advance_to(HORIZON + 2 * HORIZON - 1);
    assert!(e.wake(&Wake::Backstop).stepped.is_empty());
    w.clock.advance_to(3 * HORIZON);
    assert_eq!(e.wake(&Wake::Backstop).stepped, ["r"]);
}

#[test_id(t6nzq8o)]
#[test]
fn each_further_ineffectual_step_doubles_the_backoff_again() {
    let w = World::new();
    let mut e = w.with_rows(3, &["r"]);
    w.set("r", 8.0);
    let mut now = 0;
    let mut waits = Vec::new();
    for _ in 0..3 {
        w.clock.advance_to(now);
        e.wake(&Wake::Backstop);
        now += HORIZON;
        w.clock.advance_to(now);
        e.wake(&Wake::Backstop);
        let record = e.record_of("r").unwrap();
        waits.push(record.backoff_ms);
        now = record.next_step_ms;
    }
    assert_eq!(waits, [2 * HORIZON, 4 * HORIZON, 8 * HORIZON]);
}

#[test_id(t745elo)]
#[test]
fn a_step_judged_to_have_shrunk_the_gap_lets_the_next_step_follow() {
    let w = World::new();
    let mut e = w.with_rows(3, &["r"]);
    w.set("r", 8.0);
    e.wake(&Wake::Backstop);
    w.set("r", 4.0);
    w.clock.advance_to(HORIZON);
    let report = e.wake(&Wake::Backstop);
    assert_eq!(report.judged, [("r".to_string(), Judgement::Effective)]);
    assert_eq!(report.stepped, ["r"]);
    assert_eq!(e.record_of("r").unwrap().ineffectual, 0);
}

#[test_id(t04y12c)]
#[test]
fn a_row_whose_observe_is_unknown_takes_no_step_and_is_not_satisfied() {
    let w = World::new();
    let mut e = w.with_rows(3, &["r"]);
    let report = e.wake(&Wake::Backstop);
    assert_eq!(report.unknown, ["r"]);
    assert!(report.stepped.is_empty() && report.satisfied.is_empty());
    assert!(w.stepped().is_empty());
    assert!(w.records.keys().is_empty());
}

#[test_id(tyw81jf)]
#[test]
fn a_gap_that_reads_zero_deletes_the_record_and_a_zero_gap_never_writes_one() {
    let w = World::new();
    let mut e = w.with_rows(3, &["r"]);
    w.set("r", 0.0);
    assert_eq!(e.wake(&Wake::Backstop).satisfied, ["r"]);
    assert_eq!(w.records.writes(), 0);
    w.set("r", 3.0);
    e.wake(&Wake::Backstop);
    assert_eq!(w.records.keys(), [format!("{RECORD_PREFIX}r")]);
    w.set("r", 0.0);
    w.clock.advance_to(HORIZON);
    e.wake(&Wake::Backstop);
    assert!(w.records.keys().is_empty());
}

#[test_id(tkqmrcy)]
#[test]
fn a_restarted_engine_reads_what_was_awaiting_and_steps_nothing_before_the_judges_time() {
    let w = World::new();
    w.set("r", 8.0);
    w.with_rows(3, &["r"]).wake(&Wake::Backstop);
    assert_eq!(w.stepped(), ["r"]);
    let mut restarted = w.with_rows(3, &["r"]);
    w.clock.advance_to(HORIZON / 2);
    assert!(restarted.wake(&Wake::Backstop).stepped.is_empty());
    assert!(w.stepped().is_empty());
}

#[test_id(tyc8vct)]
#[test]
fn a_wake_reaches_only_the_rows_that_read_it_and_the_backstop_reaches_all() {
    let w = World::new();
    let mut e = w.with_rows(3, &["a", "b"]);
    w.set("a", 4.0);
    w.set("b", 4.0);
    assert_eq!(e.wake(&Wake::Store("a/x".into())).ran, ["a"]);
    assert_eq!(e.wake(&Wake::File("watched-file".into())).ran, Vec::<String>::new());
    assert_eq!(e.wake(&Wake::Backstop).ran, ["a", "b"]);
}

#[test_id(tvog1ls)]
#[test]
fn the_backstop_runs_once_per_period_through_tick() {
    let w = World::new();
    let mut e = w.with_rows(3, &["a"]);
    assert!(e.tick().is_none());
    w.clock.advance_to(299_999);
    assert!(e.tick().is_none());
    w.clock.advance_to(300_000);
    assert_eq!(e.tick().unwrap().ran, ["a"]);
    assert!(e.tick().is_none());
    assert_eq!(e.next_due_ms(), 600_000);
}

#[test_id(tluqtm9)]
#[test]
fn the_handoff_hook_fires_when_ineffectual_steps_reach_the_configured_count() {
    let w = World::new();
    let mut e = w.with_rows(3, &["r"]);
    let handed = Arc::new(Mutex::new(Vec::new()));
    let sink = handed.clone();
    e.on_handoff(move |name, record| sink.lock().unwrap().push((name.to_string(), record.ineffectual)));
    w.set("r", 8.0);
    let mut now = 0;
    for _ in 0..2 {
        w.clock.advance_to(now);
        e.wake(&Wake::Backstop);
        w.clock.advance_to(now + HORIZON);
        e.wake(&Wake::Backstop);
        now = e.record_of("r").unwrap().next_step_ms;
    }
    assert_eq!(*handed.lock().unwrap(), [("r".to_string(), 2)]);
}

#[test_id(t0ckvxa)]
#[test]
fn the_three_keys_are_read_with_no_fallback_and_refuse_zero() {
    let all = |key: &str| -> Result<String, String> {
        Ok(match key {
            BACKSTOP_KEY => "7",
            STEP_BUDGET_KEY => "4",
            HANDOFF_KEY => "5",
            _ => return Err(format!("{key} unset")),
        }
        .to_string())
    };
    let cfg = EngineConfig::from_lookup(&all).unwrap();
    assert_eq!(cfg, EngineConfig { backstop_ms: 7_000, step_budget: 4, handoff: 5 });
    for key in EngineConfig::KEYS {
        let without = |k: &str| if k == *key { Err(format!("{k} unset")) } else { all(k) };
        assert!(EngineConfig::from_lookup(&without).unwrap_err().contains(key));
        let zero = |k: &str| if k == *key { Ok("0".to_string()) } else { all(k) };
        assert!(EngineConfig::from_lookup(&zero).unwrap_err().contains(key));
    }
}

#[test_id(t64aszh)]
#[test]
fn a_gap_that_reads_zero_before_the_judges_time_deletes_its_record_at_once() {
    let w = World::new();
    let mut e = w.with_rows(3, &["r"]);
    w.set("r", 8.0);
    e.wake(&Wake::Backstop);
    assert_eq!(w.records.keys(), [format!("{RECORD_PREFIX}r")]);
    w.set("r", 0.0);
    w.clock.advance_to(HORIZON / 2);
    assert_eq!(e.wake(&Wake::Backstop).satisfied, ["r"]);
    assert!(w.records.keys().is_empty());
    assert!(e.record_of("r").is_none());
}

struct EmptyResource;

impl Row for EmptyResource {
    fn name(&self) -> &str {
        "typed"
    }
    fn desired(&self) -> Option<serde_json::Value> {
        Some(json!(0))
    }
    fn observe(&self) -> Observation {
        Observation::Known(json!(0))
    }
    fn gap(&self, _: &serde_json::Value, _: &serde_json::Value) -> f64 {
        0.0
    }
    fn resource(&self) -> String {
        String::new()
    }
    fn step(&mut self, _: f64) -> Stepped {
        Stepped { label: "s".into(), expected_gap: 0.0, horizon_ms: 1 }
    }
    fn judge(&self, _: &Awaiting, _: f64) -> Judgement {
        Judgement::Effective
    }
    fn reads(&self) -> Reads {
        Reads { prefixes: vec!["typed/".into()], ..Reads::default() }
    }
}

#[test_id(tyzijnj)]
#[test]
fn a_typed_row_that_names_no_resource_is_refused_as_missing_its_step() {
    let w = World::new();
    let err = w.engine(3).register(Box::new(EmptyResource)).unwrap_err();
    assert_eq!(err, RegisterError::MissingPart { row: "typed".into(), part: Part::Step });
}

mod metrics {
    use spira_otel::metrics::fixture::{Capture, Sample};

    use super::*;

    fn engine_pushing(w: &World, cap: &Capture, names: &[&str]) -> Engine {
        let sink = MetricsSink::new(Some(&cap.addr), "reconciler", std::time::Duration::from_secs(30));
        let mut e = w.engine(3).with_metrics(sink);
        for n in names {
            e.register_parts(w.parts(n)).unwrap();
        }
        e
    }

    fn sum(samples: &[Sample], name: &str, label: Option<(&str, &str)>) -> f64 {
        samples.iter().filter(|s| s.name == name && label.is_none_or(|(k, v)| s.label(k) == Some(v))).map(|s| s.value).sum()
    }

    #[test_id(tbpsz6x)]
    #[test]
    fn a_stepped_and_judged_pass_pushes_each_series_under_its_rows_label() {
        let w = World::new();
        let cap = Capture::start();
        let mut e = engine_pushing(&w, &cap, &["r1"]);
        w.set("r1", 8.0);
        e.wake(&Wake::Store("r1/x".into()));
        w.set("r1", 8.0);
        w.clock.advance(HORIZON + 1);
        e.wake(&Wake::Store("r1/x".into()));
        let got = cap.samples(20);
        let row = Some(("row", "r1"));
        assert_eq!(sum(&got, "spira_reconciler_gap_size", row), 16.0);
        assert_eq!(sum(&got, "spira_reconciler_gap_open", row), 2.0);
        assert_eq!(sum(&got, "spira_reconciler_steps", row), 1.0);
        assert_eq!(sum(&got, "spira_reconciler_judgements", Some(("outcome", "ineffectual"))), 1.0);
        assert_eq!(sum(&got, "spira_reconciler_backed_off", row), 1.0);
        assert_eq!(sum(&got, "spira_reconciler_handoffs", row), 0.0);
        assert_eq!(sum(&got, "spira_reconciler_passes", Some(("trigger", "event"))), 2.0);
        assert!(sum(&got, "spira_reconciler_pass_store_calls", Some(("trigger", "event"))) >= 2.0);
        assert!(sum(&got, "spira_reconciler_pass_bytes_written", Some(("trigger", "event"))) > 0.0);
    }

    #[test_id(t2cm7rk)]
    #[test]
    fn a_backstop_pass_counts_a_gap_no_event_woke_and_an_event_pass_does_not() {
        let w = World::new();
        let cap = Capture::start();
        let mut e = engine_pushing(&w, &cap, &["a", "b"]);
        w.set("a", 4.0);
        e.wake(&Wake::Store("a/x".into()));
        w.set("b", 4.0);
        let report = e.wake(&Wake::Backstop);
        assert_eq!(report.found_by_timer, ["b"]);
        let got = cap.samples(14);
        assert_eq!(sum(&got, "spira_reconciler_found_by_timer", Some(("trigger", "backstop"))), 1.0);
        assert_eq!(sum(&got, "spira_reconciler_found_by_timer", Some(("trigger", "event"))), 0.0);
    }

    #[test_id(t9s4hwd)]
    #[test]
    fn a_pass_reports_the_program_starts_its_steps_counted() {
        let w = World::new();
        let cap = Capture::start();
        let mut e = engine_pushing(&w, &cap, &[]);
        let starts = e.program_starts();
        e.register_parts(w.parts("r").step("res", move |gap| {
            starts.fetch_add(2, std::sync::atomic::Ordering::Relaxed);
            Stepped { label: "s".into(), expected_gap: gap, horizon_ms: HORIZON }
        }))
        .unwrap();
        w.set("r", 3.0);
        assert_eq!(e.wake(&Wake::Store("r/x".into())).program_starts, 2);
        assert_eq!(sum(&cap.samples(7), "spira_reconciler_pass_program_starts", None), 2.0);
    }

    #[test_id(tobke3n)]
    #[test]
    fn a_row_driven_to_handoff_pushes_a_handoff_under_its_label_and_every_series_is_on_the_board() {
        let w = World::new();
        let cap = Capture::start();
        let mut e = engine_pushing(&w, &cap, &["r1"]);
        w.set("r1", 8.0);
        for _ in 0..2 {
            e.wake(&Wake::Backstop);
            w.clock.advance(HORIZON + 1);
            e.wake(&Wake::Backstop);
            w.clock.advance(BACKOFF_CAP_MS);
        }
        let got = cap.samples(40);
        assert!(sum(&got, "spira_reconciler_handoffs", Some(("row", "r1"))) >= 1.0);
        let names: BTreeSet<&str> = got.iter().map(|s| s.name.as_str()).collect();
        let board = std::fs::read_to_string(testkit::manifest_dir().join("../spira/metrics/grafana/dashboards/reconciler-goodput.json")).unwrap();
        for series in crate::table::metrics::SERIES {
            assert!(names.contains(series), "{series} was pushed");
            assert!(board.contains(series), "{series} is read by the board");
        }
    }
}
