//! # watch.unit_usage — contract
//!
//! What every systemd unit of the harness user costs, as a time series per unit class, read from
//! the kernel's control groups once a minute and pushed to the metrics store. Measurement only:
//! it starts no timer, no child process and no loop of its own.
//!
//! ## Tick
//!
//! - Every [`CADENCE_MS`] (60 s). Single-flight; the sample is one read of the counter files of
//!   each unit directory under the user manager's slices (`runtime::usage::units`), no walk.
//!
//! ## Observe
//!
//! `watch.unit_usage.sample` (host class) reads every unit's counters, adds each cgroup's increase
//! since the previous tick to a running total per class, and pushes the totals straight to the
//! metrics store (law-components-push-metrics-directly). A tick journals nothing.
//!
//! The previous tick's counters live in this process. A cgroup absent at the previous tick
//! contributes its whole count, except on the first tick after start, which records a baseline and
//! pushes zero increase. A counter that went down (a reused path) contributes its current value.
//! A transient cgroup is removed when its unit ends, so what it did after its last sample is not
//! seen per class; the `_total` row is the user manager's own cgroup, which keeps the counts of
//! dead descendants, so the gap shows as the difference between it and the sum of the classes.
//!
//! Every series carries `class` and `unit` (see `runtime::usage::unit_class`; transient units fold
//! to their class so the label set stays bounded):
//!
//! | Series | Value |
//! |---|---|
//! | `spira_unit_cpu_seconds` | cumulative CPU |
//! | `spira_unit_io_write_bytes` | cumulative bytes written, also labelled `device`, `role` |
//! | `spira_unit_io_write_requests` | cumulative write requests, labelled the same |
//! | `spira_unit_pids` | sum of `pids.current` across the class's live units |
//! | `spira_unit_pids_peak` | max of `pids.peak` across the class's live units |
//! | `spira_unit_usage_sample_cpu_seconds` | cumulative on-CPU time of the sampling thread, labelled as the `_total` row |
//!
//! ## Act
//!
//! | Effect | Class | Deadline | Idempotency key | Refuses |
//! |---|---|---|---|---|
//! | `watch.unit_usage.sample` | host (cgroup read, metrics push) | 30 s | (probe) | a push the store refuses, or no metrics endpoint configured |
//!
//! ## Silence
//!
//! No unit directory and no manager cgroup: the probe pushes nothing.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::SystemTime;

use runtime::event::*;
use runtime::usage::{self, increase, UnitCounters, TOTAL_CLASS};
use spira_otel::metrics::{MetricsSink, Series};

use task_kernel::cycle::Cycle;

pub const NAME: &str = "watch.unit_usage";
pub const STREAM: &str = "watch.unit_usage";
pub const TICK: EventKindTag = "watch.unit_usage.tick";
pub const SAMPLE: &str = "watch.unit_usage.sample";
pub const EFFECTS: &[&str] = &[SAMPLE];
pub const KEYS: &[&str] = &["SPIRA_METRICS_ENDPOINT"];
pub const CADENCE_MS: u64 = 60_000;
const DEADLINE_MS: u64 = 30_000;

pub const CPU_SECONDS: &str = "spira_unit_cpu_seconds";
pub const IO_WRITE_BYTES: &str = "spira_unit_io_write_bytes";
pub const IO_WRITE_REQUESTS: &str = "spira_unit_io_write_requests";
pub const PIDS: &str = "spira_unit_pids";
pub const PIDS_PEAK: &str = "spira_unit_pids_peak";
pub const SAMPLE_CPU_SECONDS: &str = "spira_unit_usage_sample_cpu_seconds";

pub const PANEL_CPU: &str = r#"sum by (class) (rate(spira_unit_cpu_seconds{class!="_total"}[5m]))"#;
pub const PANEL_CPU_TOTAL: &str = r#"rate(spira_unit_cpu_seconds{class="_total"}[5m])"#;
pub const PANEL_WRITE_BYTES: &str =
    r#"sum by (class) (rate(spira_unit_io_write_bytes{class!="_total"}[5m]))"#;
pub const PANEL_ROOT_WRITE_BYTES: &str =
    r#"sum by (class) (rate(spira_unit_io_write_bytes{role="root",class!="_total"}[5m]))"#;
pub const PANEL_WRITE_REQUESTS: &str =
    r#"sum by (role) (rate(spira_unit_io_write_requests{class!="_total"}[5m]))"#;
pub const PANEL_PIDS: &str = "spira_unit_pids";
pub const PANEL_COLLECTOR_SHARE: &str = r#"rate(spira_unit_usage_sample_cpu_seconds[1h]) / rate(spira_unit_cpu_seconds{class="_total"}[1h])"#;

const CYCLE: Cycle = Cycle {
    stream: STREAM,
    tick: TICK,
    observe: SAMPLE,
    deadline_ms: DEADLINE_MS,
};

/// Where the samples go: the metrics store in production, a recorder in a test.
pub trait Exporter {
    fn export(&self, series: &[Series]) -> Result<(), String>;
}

impl Exporter for MetricsSink {
    fn export(&self, series: &[Series]) -> Result<(), String> {
        self.try_push_series(series)
            .map_err(|e| format!("metrics push: {e}"))
    }
}

type Unit = (String, String);
type Disk = (String, String, String, String);

#[derive(Clone, Debug, Default)]
struct Seen {
    cpu_usec: u64,
    io: BTreeMap<String, (u64, u64)>,
}

/// The running totals of the counters seen so far, and what the previous tick saw.
#[derive(Debug, Default)]
pub struct Tracker {
    primed: bool,
    seen: BTreeMap<String, Seen>,
    cpu_usec: BTreeMap<Unit, u64>,
    io: BTreeMap<Disk, (u64, u64)>,
    pids: BTreeMap<Unit, (u64, u64)>,
    own_cpu_ns: u64,
}

impl Tracker {
    /// Takes one sample of every unit's counters.
    pub fn observe(&mut self, rows: &[UnitCounters]) {
        let first = !self.primed;
        self.primed = true;
        for live in self.pids.values_mut() {
            *live = (0, 0);
        }
        let mut seen = BTreeMap::new();
        for r in rows {
            let unit: Unit = (r.class.clone(), r.unit.clone());
            let before = self.seen.get(&r.cgroup);
            let cpu = self.cpu_usec.entry(unit.clone()).or_default();
            if !first {
                *cpu += increase(r.cpu_usec, before.map_or(0, |b| b.cpu_usec));
            }
            let mut io = BTreeMap::new();
            for d in &r.io {
                let key = (
                    r.class.clone(),
                    r.unit.clone(),
                    d.device.clone(),
                    d.role.clone(),
                );
                let total = self.io.entry(key).or_default();
                if !first {
                    let (b, n) = before
                        .and_then(|b| b.io.get(&d.device))
                        .copied()
                        .unwrap_or((0, 0));
                    total.0 += increase(d.write_bytes, b);
                    total.1 += increase(d.write_ios, n);
                }
                io.insert(d.device.clone(), (d.write_bytes, d.write_ios));
            }
            let live = self.pids.entry(unit.clone()).or_default();
            live.0 += r.pids_current;
            live.1 = live.1.max(r.pids_peak);
            seen.insert(
                r.cgroup.clone(),
                Seen {
                    cpu_usec: r.cpu_usec,
                    io,
                },
            );
        }
        self.seen = seen;
    }

    pub fn add_own_cpu_ns(&mut self, ns: u64) {
        self.own_cpu_ns += ns;
    }

    /// Every series the totals so far make, each stamped `at`.
    pub fn series(&self, at: SystemTime) -> Vec<Series> {
        let mk = |name: &str, value: f64, labels: &[(&str, &str)]| Series {
            name: name.into(),
            value,
            labels: labels
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            at,
        };
        let mut out = vec![];
        for ((class, unit), usec) in &self.cpu_usec {
            out.push(mk(
                CPU_SECONDS,
                *usec as f64 / 1e6,
                &[("class", class), ("unit", unit)],
            ));
        }
        for ((class, unit, device, role), (bytes, ios)) in &self.io {
            let l = [
                ("class", class.as_str()),
                ("unit", unit.as_str()),
                ("device", device.as_str()),
                ("role", role.as_str()),
            ];
            out.push(mk(IO_WRITE_BYTES, *bytes as f64, &l));
            out.push(mk(IO_WRITE_REQUESTS, *ios as f64, &l));
        }
        for ((class, unit), (current, peak)) in &self.pids {
            out.push(mk(
                PIDS,
                *current as f64,
                &[("class", class), ("unit", unit)],
            ));
            out.push(mk(
                PIDS_PEAK,
                *peak as f64,
                &[("class", class), ("unit", unit)],
            ));
        }
        out.push(mk(
            SAMPLE_CPU_SECONDS,
            self.own_cpu_ns as f64 / 1e9,
            &[("class", TOTAL_CLASS), ("unit", TOTAL_CLASS)],
        ));
        out
    }
}

/// One sample: `rows` into `tracker`, the totals through `exporter`; says how many series went.
pub fn push(
    tracker: &mut Tracker,
    rows: &[UnitCounters],
    exporter: &dyn Exporter,
    at: SystemTime,
) -> Result<String, String> {
    if rows.is_empty() {
        return Ok("no unit cgroup".into());
    }
    tracker.observe(rows);
    let s = tracker.series(at);
    exporter.export(&s)?;
    Ok(format!("{} unit(s): {} series pushed", rows.len(), s.len()))
}

static TRACKER: Mutex<Option<Tracker>> = Mutex::new(None);

fn thread_cpu_ns() -> u64 {
    runtime::ports::thread_cpu_us().unwrap_or(0) * 1_000
}

/// `rows` into `tracker`, and its totals to the metrics endpoint `e` was composed with.
pub fn export(
    e: &impl crate::Host,
    tracker: &mut Tracker,
    rows: &[UnitCounters],
) -> Result<String, String> {
    let sink = MetricsSink::for_component(e.metrics_endpoint(), "spira-runtime");
    push(tracker, rows, &sink, SystemTime::now())
}

/// `watch.unit_usage.sample`: the live host's units, pushed to the configured store. The
/// thread's cost of this sample, the push included, is added to the totals the next one pushes.
pub fn run_sample(e: &impl crate::Host, _key: &str, _s: &EffectSpec) -> Result<String, String> {
    let before = thread_cpu_ns();
    let rows = usage::units(&usage::Roots::live(e.run_dir()));
    let mut guard = TRACKER.lock().unwrap_or_else(|p| p.into_inner());
    let tracker = guard.get_or_insert_with(Tracker::default);
    let pushed = export(e, tracker, &rows);
    tracker.add_own_cpu_ns(thread_cpu_ns().saturating_sub(before));
    pushed
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchUnitUsage;

impl WatchUnitUsage {
    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("watch.unit_usage/boot", STREAM, EventKind::new(TICK, ""))
    }

    pub fn registration(self) -> Registration {
        Registration::new(NAME, self)
    }
}

impl Handler for WatchUnitUsage {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, EFFECT_SUCCEEDED]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        CYCLE.handle(CADENCE_MS, view, ev, String::new, |body| {
            ctx.event().set("unit_usage.pushed", body);
            vec![]
        })
    }
}

// ---- the task's row ----

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::None,
        plane: runtime::Plane::Work,
        signal: &[],
        boot: WatchUnitUsage::boot,
        cadence_ms: |_| CADENCE_MS,
        files: |_| vec![],
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: Some(task_kernel::Period::new(
            task_kernel::Duty::Sampler,
            "cgroup counters no event reports",
            |_| CADENCE_MS,
        )),
        effects: EFFECTS,
        runners: &[(SAMPLE, run_sample)],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |_| WatchUnitUsage.registration(),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] =
    &[("watch.unit_usage.sample", runtime::pools::EffectClass::Host)];

#[cfg(test)]
mod tests {
    use super::*;
    use runtime::taskrig::TaskRig;
    use runtime::usage::UnitDisk;
    use std::cell::RefCell;
    use std::time::UNIX_EPOCH;

    struct Recorder {
        pushed: RefCell<Vec<Vec<Series>>>,
        refuse: bool,
    }

    impl Recorder {
        fn new(refuse: bool) -> Recorder {
            Recorder {
                pushed: RefCell::new(vec![]),
                refuse,
            }
        }
    }

    impl Exporter for Recorder {
        fn export(&self, series: &[Series]) -> Result<(), String> {
            if self.refuse {
                return Err("metrics push: refused".into());
            }
            self.pushed.borrow_mut().push(series.to_vec());
            Ok(())
        }
    }

    fn row(unit: &str, cpu_usec: u64, write_bytes: u64, pids: u64, peak: u64) -> UnitCounters {
        UnitCounters {
            class: "class-a".into(),
            unit: unit.into(),
            cgroup: format!("cg/{unit}"),
            cpu_usec,
            io: vec![UnitDisk {
                device: "sda".into(),
                role: "root".into(),
                write_bytes,
                write_ios: write_bytes / 10,
            }],
            pids_current: pids,
            pids_peak: peak,
        }
    }

    fn value(series: &[Series], name: &str, unit: &str) -> f64 {
        series
            .iter()
            .find(|s| s.name == name && s.labels.contains(&("unit".into(), unit.into())))
            .unwrap_or_else(|| panic!("no {name} for {unit}"))
            .value
    }

    fn sampled(t: &mut Tracker, rows: &[UnitCounters]) -> Vec<Series> {
        t.observe(rows);
        t.series(UNIX_EPOCH)
    }

    fn rig() -> TaskRig {
        TaskRig::new(1, WatchUnitUsage.registration())
            .unwrap()
            .double(SAMPLE, |_| Ok("pushed".into()))
    }

    #[test_id(t8ufgck)]
    #[test]
    fn the_first_sample_is_a_baseline_that_pushes_zero_increase() {
        let mut t = Tracker::default();
        let s = sampled(&mut t, &[row("u1", 5_000_000, 4_000, 3, 7)]);
        assert_eq!(value(&s, CPU_SECONDS, "u1"), 0.0);
        assert_eq!(value(&s, IO_WRITE_BYTES, "u1"), 0.0);
        assert_eq!(value(&s, PIDS, "u1"), 3.0);
        assert_eq!(value(&s, PIDS_PEAK, "u1"), 7.0);
    }

    #[test_id(tpvdj7p)]
    #[test]
    fn a_later_sample_adds_only_the_increase_since_the_previous_one() {
        let mut t = Tracker::default();
        sampled(&mut t, &[row("u1", 5_000_000, 4_000, 1, 1)]);
        let s = sampled(&mut t, &[row("u1", 7_500_000, 4_500, 1, 1)]);
        assert_eq!(value(&s, CPU_SECONDS, "u1"), 2.5);
        assert_eq!(value(&s, IO_WRITE_BYTES, "u1"), 500.0);
        assert_eq!(value(&s, IO_WRITE_REQUESTS, "u1"), 50.0);
        let s = sampled(&mut t, &[row("u1", 8_500_000, 4_500, 1, 1)]);
        assert_eq!(value(&s, CPU_SECONDS, "u1"), 3.5);
        assert_eq!(value(&s, IO_WRITE_BYTES, "u1"), 500.0);
    }

    #[test_id(ts9y2q2)]
    #[test]
    fn a_counter_that_went_down_contributes_its_current_value() {
        let mut t = Tracker::default();
        sampled(&mut t, &[row("u1", 9_000_000, 900, 1, 1)]);
        let s = sampled(&mut t, &[row("u1", 2_000_000, 100, 1, 1)]);
        assert_eq!(value(&s, CPU_SECONDS, "u1"), 2.0);
        assert_eq!(value(&s, IO_WRITE_BYTES, "u1"), 100.0);
    }

    #[test_id(tf9a4wp)]
    #[test]
    fn a_cgroup_new_after_the_first_tick_contributes_its_whole_count() {
        let mut t = Tracker::default();
        sampled(&mut t, &[row("u1", 1_000_000, 0, 1, 1)]);
        let s = sampled(
            &mut t,
            &[
                row("u1", 1_000_000, 0, 1, 1),
                row("u2", 3_000_000, 60, 1, 1),
            ],
        );
        assert_eq!(value(&s, CPU_SECONDS, "u2"), 3.0);
        assert_eq!(value(&s, IO_WRITE_BYTES, "u2"), 60.0);
    }

    #[test_id(tm2id1o)]
    #[test]
    fn a_unit_that_ended_keeps_its_total_but_reports_no_live_pids() {
        let mut t = Tracker::default();
        sampled(&mut t, &[row("u1", 1_000_000, 0, 4, 9)]);
        sampled(&mut t, &[row("u1", 2_000_000, 0, 4, 9)]);
        let s = sampled(&mut t, &[]);
        assert_eq!(value(&s, CPU_SECONDS, "u1"), 1.0);
        assert_eq!(value(&s, PIDS, "u1"), 0.0);
        assert_eq!(value(&s, PIDS_PEAK, "u1"), 0.0);
    }

    #[test_id(t0pvu8j)]
    #[test]
    fn pids_sum_and_peak_takes_the_max_across_cgroups_of_one_unit() {
        let mut t = Tracker::default();
        let mut second = row("u1", 0, 0, 5, 20);
        second.cgroup = "cg/u1/b".into();
        let s = sampled(&mut t, &[row("u1", 0, 0, 3, 8), second]);
        assert_eq!(value(&s, PIDS, "u1"), 8.0);
        assert_eq!(value(&s, PIDS_PEAK, "u1"), 20.0);
    }

    #[test_id(t3w62yn)]
    #[test]
    fn the_sampling_threads_own_cpu_is_pushed_under_the_total_class() {
        let mut t = Tracker::default();
        t.add_own_cpu_ns(1_500_000_000);
        t.add_own_cpu_ns(500_000_000);
        let s = t.series(UNIX_EPOCH);
        let own = s.iter().find(|s| s.name == SAMPLE_CPU_SECONDS).unwrap();
        assert_eq!(own.value, 2.0);
        assert!(own.labels.contains(&("class".into(), TOTAL_CLASS.into())));
    }

    #[test_id(tb7uge0)]
    #[test]
    fn push_with_no_unit_cgroup_exports_nothing() {
        let rec = Recorder::new(false);
        let mut t = Tracker::default();
        let said = push(&mut t, &[], &rec, UNIX_EPOCH).unwrap();
        assert_eq!(said, "no unit cgroup");
        assert!(rec.pushed.borrow().is_empty());
    }

    #[test_id(tsgf6f2)]
    #[test]
    fn push_exports_every_series_once_and_says_how_many() {
        let rec = Recorder::new(false);
        let mut t = Tracker::default();
        let said = push(&mut t, &[row("u1", 1, 1, 1, 1)], &rec, UNIX_EPOCH).unwrap();
        let pushed = rec.pushed.borrow();
        assert_eq!(pushed.len(), 1);
        assert_eq!(
            said,
            format!("1 unit(s): {} series pushed", pushed[0].len())
        );
    }

    #[test_id(t2vsyp6)]
    #[test]
    fn a_push_the_store_refuses_is_an_error() {
        let rec = Recorder::new(true);
        let mut t = Tracker::default();
        let err = push(&mut t, &[row("u1", 1, 1, 1, 1)], &rec, UNIX_EPOCH).unwrap_err();
        assert_eq!(err, "metrics push: refused");
    }

    #[test_id(tjawyv6)]
    #[test]
    fn a_tick_asks_one_sample_probe_with_no_input_and_journals_no_request() {
        let mut r = rig();
        r.tick(STREAM, EventKind::new(TICK, "")).unwrap();
        assert_eq!(r.requested().len(), 1);
        assert_eq!(r.requested()[0].name, SAMPLE);
        assert_eq!(r.requested()[0].input, "");
        assert!(!r.requested()[0].journaled);
        assert!(r.journaled().iter().all(|e| e.kind.tag != EFFECT_REQUESTED));
    }

    #[test_id(tgthwfg)]
    #[test]
    fn the_next_sample_is_asked_one_cadence_later_and_not_before() {
        let mut r = rig();
        r.tick(STREAM, EventKind::new(TICK, "")).unwrap();
        r.advance(CADENCE_MS - 1).unwrap();
        assert_eq!(r.requested().len(), 1);
        r.advance(1).unwrap();
        assert_eq!(r.requested().len(), 2);
        assert_eq!(r.requested()[1].at, CADENCE_MS);
    }

    #[test_id(tgxu8ii)]
    #[test]
    fn a_sample_answer_acts_on_nothing_and_the_ticks_keep_coming() {
        let mut r = rig();
        r.tick(STREAM, EventKind::new(TICK, "")).unwrap();
        r.advance(CADENCE_MS * 3).unwrap();
        assert_eq!(r.requested().len(), 4);
        assert!(r.requested().iter().all(|q| q.name == SAMPLE));
        assert!(r.wide_set("unit_usage.pushed"));
    }

    #[test_id(twjjttn)]
    #[test]
    fn a_failed_sample_is_not_retried_before_the_next_tick() {
        let mut r = TaskRig::new(1, WatchUnitUsage.registration())
            .unwrap()
            .double(SAMPLE, |_| Err("store down".into()));
        r.tick(STREAM, EventKind::new(TICK, "")).unwrap();
        r.advance(CADENCE_MS - 1).unwrap();
        assert_eq!(r.requested().len(), 1);
        assert!(!r.wide_set("unit_usage.pushed"));
    }
}
