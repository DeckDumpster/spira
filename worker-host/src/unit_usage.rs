//! `watch.unit_usage.sample`: the cgroup counters of every unit of the harness user, added into
//! running totals per unit class and pushed to the metrics store.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::SystemTime;

use runtime::usage::{self, increase, UnitCounters, TOTAL_CLASS};
use spira_otel::metrics::{MetricsSink, Series};

pub const CPU_SECONDS: &str = "spira_unit_cpu_seconds";
pub const IO_WRITE_BYTES: &str = "spira_unit_io_write_bytes";
pub const IO_WRITE_REQUESTS: &str = "spira_unit_io_write_requests";
pub const PIDS: &str = "spira_unit_pids";
pub const PIDS_PEAK: &str = "spira_unit_pids_peak";
pub const SAMPLE_CPU_SECONDS: &str = "spira_unit_usage_sample_cpu_seconds";
pub const STORE_MEMORY: &str = "spira_store_memory_bytes";
pub const STORE_MEMORY_LIMIT: &str = "spira_store_memory_limit_bytes";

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

/// The store server's unit, and the target its memory is told to stay under.
#[derive(Clone, Debug)]
pub struct Store {
    pub unit: String,
    pub target_mib: u64,
}

/// The store unit's own memory, its files in RAM, its other file cache and its two limits; no
/// series while the unit has no cgroup.
pub fn store_series(rows: &[UnitCounters], store: &Store, at: SystemTime) -> Vec<Series> {
    let Some(m) = rows
        .iter()
        .find(|r| r.unit == store.unit)
        .map(|r| &r.memory)
    else {
        return vec![];
    };
    let mk = |name: &str, label: &str, value: &str, bytes: u64| Series {
        name: name.into(),
        value: bytes as f64,
        labels: vec![(label.to_string(), value.to_string())],
        at,
    };
    let mut out = vec![
        mk(STORE_MEMORY, "part", "own", m.anon),
        mk(STORE_MEMORY, "part", "ram_files", m.shmem),
        mk(
            STORE_MEMORY,
            "part",
            "file_cache",
            m.file.saturating_sub(m.shmem),
        ),
        mk(
            STORE_MEMORY_LIMIT,
            "limit",
            "target",
            store.target_mib * 1024 * 1024,
        ),
    ];
    out.extend(
        m.max
            .map(|max| mk(STORE_MEMORY_LIMIT, "limit", "hard", max)),
    );
    out
}

/// One sample: `rows` into `tracker`, the totals through `exporter`; says how many series went.
pub fn push(
    tracker: &mut Tracker,
    rows: &[UnitCounters],
    store: &Store,
    exporter: &dyn Exporter,
    at: SystemTime,
) -> Result<String, String> {
    if rows.is_empty() {
        return Ok("no unit cgroup".into());
    }
    tracker.observe(rows);
    let mut s = tracker.series(at);
    s.extend(store_series(rows, store, at));
    exporter.export(&s)?;
    Ok(format!("{} unit(s): {} series pushed", rows.len(), s.len()))
}

fn thread_cpu_ns() -> u64 {
    runtime::ports::thread_cpu_us().unwrap_or(0) * 1_000
}

/// `watch.unit_usage.sample`, which the host program runs: the units under `roots` into
/// `tracker`, the program's own, and its totals pushed to `endpoint`. The thread's cost of this
/// sample, the push included, is added to the totals the next one pushes.
pub fn sample(
    roots: &usage::Roots,
    endpoint: Option<&str>,
    tracker: &Mutex<Tracker>,
    store: &Store,
) -> Result<String, String> {
    let before = thread_cpu_ns();
    let rows = usage::units(roots);
    let mut tracker = tracker.lock().unwrap_or_else(|p| p.into_inner());
    let sink = MetricsSink::for_component(endpoint, "spira-runtime");
    let pushed = push(&mut tracker, &rows, store, &sink, SystemTime::now());
    tracker.add_own_cpu_ns(thread_cpu_ns().saturating_sub(before));
    pushed
}

#[cfg(test)]
mod tests {
    use super::*;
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
            memory: Default::default(),
        }
    }

    fn store() -> Store {
        Store {
            unit: "store".into(),
            target_mib: 3,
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
        let said = push(&mut t, &[], &store(), &rec, UNIX_EPOCH).unwrap();
        assert_eq!(said, "no unit cgroup");
        assert!(rec.pushed.borrow().is_empty());
    }

    #[test_id(tsgf6f2)]
    #[test]
    fn push_exports_every_series_once_and_says_how_many() {
        let rec = Recorder::new(false);
        let mut t = Tracker::default();
        let said = push(&mut t, &[row("u1", 1, 1, 1, 1)], &store(), &rec, UNIX_EPOCH).unwrap();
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
        let err = push(&mut t, &[row("u1", 1, 1, 1, 1)], &store(), &rec, UNIX_EPOCH).unwrap_err();
        assert_eq!(err, "metrics push: refused");
    }

    #[test_id(t3agerb)]
    #[test]
    fn the_store_unit_alone_reports_its_memory_by_part_and_both_limits() {
        let mut r = row("store", 0, 0, 1, 1);
        r.memory = runtime::usage::UnitMemory {
            anon: 700,
            file: 500,
            shmem: 200,
            max: Some(9_000),
        };
        let other = row("u1", 0, 0, 1, 1);
        let got: Vec<(String, String, f64)> =
            store_series(&[other.clone(), r], &store(), UNIX_EPOCH)
                .into_iter()
                .map(|s| (s.name, s.labels[0].1.clone(), s.value))
                .collect();
        let want =
            |name: &str, label: &str, value: f64| (name.to_string(), label.to_string(), value);
        assert_eq!(
            got,
            [
                want(STORE_MEMORY, "own", 700.0),
                want(STORE_MEMORY, "ram_files", 200.0),
                want(STORE_MEMORY, "file_cache", 300.0),
                want(STORE_MEMORY_LIMIT, "target", 3.0 * 1024.0 * 1024.0),
                want(STORE_MEMORY_LIMIT, "hard", 9_000.0),
            ]
        );
        assert!(store_series(&[other], &store(), UNIX_EPOCH).is_empty());
    }
}
