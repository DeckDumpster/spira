//! `watch.unit_usage.sample`: the cgroup counters of every unit of the harness user and of the
//! system, added into running totals per unit class and pushed to the metrics store. The totals
//! live in a file: more than one worker-host runs, and each is restarted at every activation.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::SystemTime;

use runtime::usage::{self, increase, UnitCounters, TOTAL_CLASS};
use serde::{Deserialize, Serialize};
use spira_otel::metrics::{MetricsSink, Series};

pub const CPU_SECONDS: &str = "spira_unit_cpu_seconds";
pub const IO_READ_BYTES: &str = "spira_unit_io_read_bytes";
pub const SYSTEM_IO_ACCOUNTED: &str = "spira_unit_system_io_accounted";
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

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
struct Io {
    read_bytes: u64,
    write_bytes: u64,
    write_ios: u64,
}

impl Io {
    fn zip(self, other: Io, f: impl Fn(u64, u64) -> u64) -> Io {
        Io {
            read_bytes: f(self.read_bytes, other.read_bytes),
            write_bytes: f(self.write_bytes, other.write_bytes),
            write_ios: f(self.write_ios, other.write_ios),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Seen {
    cpu_usec: u64,
    io: BTreeMap<String, Io>,
}

/// A map as a list of pairs: a JSON object's keys are strings, and these are tuples.
mod pairs {
    use super::*;
    use serde::{Deserializer, Serializer};

    pub fn serialize<K: Serialize, V: Serialize, S: Serializer>(
        map: &BTreeMap<K, V>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        s.collect_seq(map)
    }

    pub fn deserialize<'de, K, V, D>(d: D) -> Result<BTreeMap<K, V>, D::Error>
    where
        K: Deserialize<'de> + Ord,
        V: Deserialize<'de>,
        D: Deserializer<'de>,
    {
        Vec::<(K, V)>::deserialize(d).map(|v| v.into_iter().collect())
    }
}

/// The running totals of the counters seen so far, and what the previous tick saw.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Tracker {
    primed: bool,
    boot: String,
    seen: BTreeMap<String, Seen>,
    #[serde(with = "pairs")]
    cpu_usec: BTreeMap<Unit, u64>,
    #[serde(with = "pairs")]
    io: BTreeMap<Disk, Io>,
    #[serde(with = "pairs")]
    pids: BTreeMap<Unit, (u64, u64)>,
    own_cpu_ns: u64,
}

impl Tracker {
    /// The totals `state` holds, and what to say about it: a fresh baseline when there is no
    /// file, and when there is one that cannot be used, which is set aside.
    pub fn load(state: &Path) -> Result<(Tracker, Option<String>), String> {
        let why = match std::fs::read(state) {
            Ok(b) => match serde_json::from_slice(&b) {
                Ok(t) => return Ok((t, None)),
                Err(e) => e.to_string(),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Default::default()),
            Err(e) => e.to_string(),
        };
        let bad = state.with_extension("bad");
        std::fs::rename(state, &bad)
            .map_err(|e| format!("unit usage totals {}: {why}; {e}", state.display()))?;
        let said = format!(
            "totals RESTART from zero: {why}; the old file is {}",
            bad.display()
        );
        Ok((Tracker::default(), Some(said)))
    }

    /// The kernel's counters restart with the machine, the totals do not.
    pub fn booted(&mut self, boot: &str) {
        if self.boot != boot {
            self.seen.clear();
            self.boot = boot.into();
        }
    }

    fn save(&self, state: &Path) -> Result<(), String> {
        let tmp = state.with_extension("tmp");
        let fail = |e: std::io::Error| format!("unit usage totals {}: {e}", state.display());
        let bytes = serde_json::to_vec(self).map_err(|e| fail(e.into()))?;
        std::fs::write(&tmp, bytes).map_err(fail)?;
        std::fs::rename(&tmp, state).map_err(fail)
    }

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
            if !r.system {
                let cpu = self.cpu_usec.entry(unit.clone()).or_default();
                if !first {
                    *cpu += increase(r.cpu_usec, before.map_or(0, |b| b.cpu_usec));
                }
                let live = self.pids.entry(unit.clone()).or_default();
                live.0 += r.pids_current;
                live.1 = live.1.max(r.pids_peak);
            }
            let mut io = BTreeMap::new();
            let mut gained = BTreeMap::new();
            for d in &r.io {
                let now = Io {
                    read_bytes: d.read_bytes,
                    write_bytes: d.write_bytes,
                    write_ios: d.write_ios,
                };
                let was = before
                    .and_then(|b| b.io.get(&d.device))
                    .copied()
                    .unwrap_or_default();
                gained.insert(d.device.as_str(), now.zip(was, increase));
                io.insert(d.device.clone(), now);
            }
            // A stacked disk's I/O is counted again on the disks under it: take it off those.
            let mut own = gained.clone();
            for d in &r.io {
                let upper = gained[d.device.as_str()];
                for below in &d.on {
                    if let Some(under) = own.get_mut(below.as_str()) {
                        *under = under.zip(upper, u64::saturating_sub);
                    }
                }
            }
            for d in &r.io {
                let key = (
                    r.class.clone(),
                    r.unit.clone(),
                    d.device.clone(),
                    d.role.clone(),
                );
                let total = self.io.entry(key).or_default();
                if !first {
                    *total = total.zip(own[d.device.as_str()], |a, b| a + b);
                }
            }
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
        for ((class, unit, device, role), io) in &self.io {
            let l = [
                ("class", class.as_str()),
                ("unit", unit.as_str()),
                ("device", device.as_str()),
                ("role", role.as_str()),
            ];
            out.push(mk(IO_READ_BYTES, io.read_bytes as f64, &l));
            out.push(mk(IO_WRITE_BYTES, io.write_bytes as f64, &l));
            out.push(mk(IO_WRITE_REQUESTS, io.write_ios as f64, &l));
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

const SYSTEM_IO_OFF: &str = "system services are NOT counted: the io controller is off below \
     system.slice (run once: sudo spira-install --system-io)";

/// What one sample reads.
pub struct Reading {
    pub rows: Vec<UnitCounters>,
    pub boot: String,
    /// [`usage::system_io_accounted`].
    pub system_io: Option<bool>,
    pub at: SystemTime,
}

/// One sample: what `read` finds into the totals in `run_dir`, those totals through `exporter`;
/// says how many series went. `read` runs under the totals' lock: rows older than another
/// process's sample would read as counters that had gone down.
pub fn push(
    run_dir: &Path,
    read: impl FnOnce() -> Reading,
    store: &Store,
    exporter: &dyn Exporter,
) -> Result<String, String> {
    let before = thread_cpu_ns();
    let lock_path = run_dir.join("unit-usage.lock");
    let lock = std::fs::File::create(&lock_path)
        .and_then(|f| f.lock().map(|()| f))
        .map_err(|e| format!("unit usage lock {}: {e}", lock_path.display()))?;
    let Reading {
        rows,
        boot,
        system_io,
        at,
    } = read();
    if rows.is_empty() {
        return Ok("no unit cgroup".into());
    }
    let state = run_dir.join("unit-usage.json");
    let (mut tracker, restarted) = Tracker::load(&state)?;
    tracker.booted(&boot);
    tracker.observe(&rows);
    // Saved before the push: a total once pushed must never be lower next time.
    tracker.save(&state)?;
    let mut s = tracker.series(at);
    s.extend(store_series(&rows, store, at));
    s.extend(system_io.map(|on| Series {
        name: SYSTEM_IO_ACCOUNTED.into(),
        value: f64::from(u8::from(on)),
        labels: vec![],
        at,
    }));
    let pushed = exporter.export(&s);
    tracker.add_own_cpu_ns(thread_cpu_ns().saturating_sub(before));
    tracker.save(&state)?;
    drop(lock);
    pushed?;
    let off = (system_io == Some(false)).then_some(SYSTEM_IO_OFF);
    let notes: String = restarted
        .iter()
        .map(String::as_str)
        .chain(off)
        .map(|n| format!("; {n}"))
        .collect();
    Ok(format!(
        "{} unit(s): {} series pushed{notes}",
        rows.len(),
        s.len()
    ))
}

fn thread_cpu_ns() -> u64 {
    runtime::ports::thread_cpu_us().unwrap_or(0) * 1_000
}

/// `watch.unit_usage.sample`, which the host program runs: the units under `roots` into the
/// totals in its run directory, pushed to `endpoint`. The thread's cost of this sample, the
/// push included, is added to the totals the next one pushes.
pub fn sample(
    roots: &usage::Roots,
    endpoint: Option<&str>,
    store: &Store,
) -> Result<String, String> {
    let sink = MetricsSink::for_component(endpoint, "spira-runtime");
    push(
        &roots.run_dir,
        || Reading {
            rows: usage::units(roots),
            boot: usage::boot_id(roots),
            system_io: usage::system_io_accounted(roots),
            at: SystemTime::now(),
        },
        store,
        &sink,
    )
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
            system: false,
            cgroup: format!("cg/{unit}"),
            cpu_usec,
            io: vec![UnitDisk {
                device: "sda".into(),
                role: "root".into(),
                on: vec![],
                read_bytes: write_bytes * 2,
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
        assert_eq!(value(&s, IO_READ_BYTES, "u1"), 200.0);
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

    fn pushed_from(dir: &Path, rows: &[UnitCounters], system_io: Option<bool>) -> Pushed {
        let rec = Recorder::new(false);
        let said = push(dir, || reading(rows, "boot-a", system_io), &store(), &rec).unwrap();
        (said, rec.pushed.into_inner().pop().unwrap_or_default())
    }

    type Pushed = (String, Vec<Series>);

    fn reading(rows: &[UnitCounters], boot: &str, system_io: Option<bool>) -> Reading {
        Reading {
            rows: rows.to_vec(),
            boot: boot.into(),
            system_io,
            at: UNIX_EPOCH,
        }
    }

    #[test_id(tq3n7xd)]
    #[test]
    fn totals_carry_over_from_one_sample_to_the_next_through_the_file_across_a_unit_restart() {
        let dir = testkit::TempDir::new("unit-usage-state");
        let sample = |cpu, bytes| pushed_from(dir.path(), &[row("u1", cpu, bytes, 1, 1)], None).1;
        sample(1_000_000, 1_000);
        let s = sample(2_000_000, 1_600);
        assert_eq!(value(&s, IO_WRITE_BYTES, "u1"), 600.0);
        let s = sample(500_000, 50);
        assert_eq!(value(&s, CPU_SECONDS, "u1"), 1.5);
        assert_eq!(value(&s, IO_WRITE_BYTES, "u1"), 650.0);
        assert_eq!(value(&s, IO_READ_BYTES, "u1"), 1_300.0);
    }

    #[test_id(tk8d2mf)]
    #[test]
    fn io_on_a_stacked_disk_is_not_counted_again_on_the_disk_under_it() {
        let both = |dm: u64, sda: u64| {
            let mut r = row("u1", 0, dm, 1, 1);
            r.io[0].device = "dm-0".into();
            r.io[0].on = vec!["sda".into()];
            let mut under = r.io[0].clone();
            (under.device, under.on) = ("sda".into(), vec![]);
            (under.read_bytes, under.write_bytes) = (sda * 2, sda);
            r.io.push(under);
            r
        };
        let mut t = Tracker::default();
        sampled(&mut t, &[both(100, 100)]);
        let s = sampled(&mut t, &[both(1_100, 1_130)]);
        let of = |name: &str| -> f64 { s.iter().filter(|s| s.name == name).map(|s| s.value).sum() };
        assert_eq!(of(IO_WRITE_BYTES), 1_030.0);
        assert_eq!(of(IO_READ_BYTES), 2_060.0);
    }

    #[test_id(tz5h9rc)]
    #[test]
    fn a_system_unit_is_counted_for_io_alone_and_an_off_controller_is_said() {
        let dir = testkit::TempDir::new("unit-usage-system");
        let mut r = row("s1", 9_000_000, 10, 4, 4);
        r.system = true;
        let (said, s) = pushed_from(dir.path(), &[r.clone()], Some(false));
        assert!(said.contains("sudo spira-install --system-io"), "{said}");
        let names: Vec<&str> = s
            .iter()
            .filter(|s| s.labels.contains(&("unit".into(), "s1".into())))
            .map(|s| s.name.as_str())
            .collect();
        assert_eq!(names, [IO_READ_BYTES, IO_WRITE_BYTES, IO_WRITE_REQUESTS]);
        let gauge = |s: &[Series]| {
            s.iter()
                .find(|s| s.name == SYSTEM_IO_ACCOUNTED)
                .unwrap()
                .value
        };
        assert_eq!(gauge(&s), 0.0);
        let (said, s) = pushed_from(dir.path(), &[r], Some(true));
        assert!(!said.contains("NOT counted"), "{said}");
        assert_eq!(gauge(&s), 1.0);
    }

    #[test_id(tb3w8kr)]
    #[test]
    fn after_a_reboot_a_counter_already_past_its_old_reading_is_counted_whole() {
        let dir = testkit::TempDir::new("unit-usage-reboot");
        let sample = |boot: &str, bytes| {
            let rows = [row("u1", 0, bytes, 1, 1)];
            let rec = Recorder::new(false);
            push(dir.path(), || reading(&rows, boot, None), &store(), &rec).unwrap();
            let pushed = rec.pushed.into_inner();
            value(&pushed[0], IO_WRITE_BYTES, "u1")
        };
        sample("boot-a", 100);
        assert_eq!(sample("boot-a", 400), 300.0);
        assert_eq!(sample("boot-b", 1_000), 1_300.0);
    }

    #[test_id(td6q1vn)]
    #[test]
    fn a_damaged_totals_file_is_set_aside_and_the_restart_is_said() {
        let dir = testkit::TempDir::new("unit-usage-damaged");
        let rows = [row("u1", 0, 10, 1, 1)];
        std::fs::write(dir.path().join("unit-usage.json"), "{half").unwrap();
        let (said, _) = pushed_from(dir.path(), &rows, None);
        assert!(said.contains("totals RESTART from zero"), "{said}");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("unit-usage.bad")).unwrap(),
            "{half"
        );
        let (said, _) = pushed_from(dir.path(), &rows, None);
        assert!(!said.contains("RESTART"), "{said}");
    }

    /// Reads the saved totals at the moment of the push, then refuses it.
    struct SavedAtPush<'a>(&'a Path, RefCell<f64>);

    impl Exporter for SavedAtPush<'_> {
        fn export(&self, _: &[Series]) -> Result<(), String> {
            let (saved, _) = Tracker::load(&self.0.join("unit-usage.json"))?;
            *self.1.borrow_mut() = value(&saved.series(UNIX_EPOCH), IO_WRITE_BYTES, "u1");
            Err("refused".into())
        }
    }

    #[test_id(tp4z7cs)]
    #[test]
    fn the_sample_is_read_under_the_lock_and_saved_before_it_is_pushed() {
        let dir = testkit::TempDir::new("unit-usage-order");
        pushed_from(dir.path(), &[row("u1", 0, 100, 1, 1)], None);
        let exporter = SavedAtPush(dir.path(), RefCell::new(0.0));
        let held = || {
            let other = std::fs::File::open(dir.path().join("unit-usage.lock")).unwrap();
            assert!(other.try_lock().is_err(), "the lock is held while reading");
            reading(&[row("u1", 0, 170, 1, 1)], "boot-a", None)
        };
        push(dir.path(), held, &store(), &exporter).unwrap_err();
        assert_eq!(*exporter.1.borrow(), 70.0);
    }

    #[test_id(tb7uge0)]
    #[test]
    fn push_with_no_unit_cgroup_exports_nothing() {
        let dir = testkit::TempDir::new("unit-usage-empty");
        let (said, series) = pushed_from(dir.path(), &[], None);
        assert_eq!(said, "no unit cgroup");
        assert!(series.is_empty());
    }

    #[test_id(tsgf6f2)]
    #[test]
    fn push_exports_every_series_once_and_says_how_many() {
        let dir = testkit::TempDir::new("unit-usage-count");
        let (said, series) = pushed_from(dir.path(), &[row("u1", 1, 1, 1, 1)], None);
        assert_eq!(said, format!("1 unit(s): {} series pushed", series.len()));
    }

    #[test_id(t2vsyp6)]
    #[test]
    fn a_push_the_store_refuses_is_an_error() {
        let dir = testkit::TempDir::new("unit-usage-refused");
        let rows = vec![row("u1", 1, 1, 1, 1)];
        let err = push(
            dir.path(),
            || reading(&rows, "boot-a", None),
            &store(),
            &Recorder::new(true),
        )
        .unwrap_err();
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
