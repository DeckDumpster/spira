//! # watch.dwarf_usage — contract
//!
//! What every live dwarf uses, sampled on a timer and pushed to the metrics store, so the dwarf
//! count can be set by hand from numbers (sp-364e5g). Measurement only: nothing here admits,
//! throttles or stops a dwarf.
//!
//! ## Tick
//!
//! - Every `SPIRA_RUNTIME_DWARF_USAGE_SECS` (60 s shipped). Single-flight; the sample is one
//!   read of each dwarf unit's cgroup files plus a walk of its worktree and build directory.
//!
//! ## Observe
//!
//! `watch.dwarf_usage.sample` (host class) reads every live dwarf unit's cgroup and every hand
//! build's session scope (`runtime::usage::sample`) and pushes one gauge sample per series
//! straight to the metrics store (law-components-push-metrics-directly), then answers how many
//! rows it pushed. It is a probe, so a tick journals nothing: the store is the record. The
//! push is telemetry, as the runtime's own OTLP logs are, so it runs in Observe mode too.
//!
//! Series, each labelled `kind` (`dwarf`, `hand` or `container`), `rune`, `name`, `bead`, `repo`, `unit`:
//!
//! | Series | Value |
//! |---|---|
//! | `spira_dwarf_cpu_seconds` | cumulative CPU over the unit's life (`cpu.stat` `usage_usec`) |
//! | `spira_dwarf_io_read_bytes` | cumulative bytes read, one series per disk, labelled `device`, `mount`, `role` |
//! | `spira_dwarf_io_write_bytes` | cumulative bytes written, labelled the same |
//! | `spira_dwarf_memory_bytes` | `memory.current` |
//! | `spira_dwarf_memory_peak_bytes` | `memory.peak` |
//! | `spira_dwarf_worktree_bytes` | bytes allocated under the worktree |
//! | `spira_dwarf_build_dir_bytes` | bytes allocated under the build directory (`CARGO_TARGET_DIR`) |
//! | `spira_dwarf_wall_seconds` | seconds since the unit started (a `sentinel-call` unit only) |
//!
//! A `container` row is one podman `libpod-<id>.scope` outside every dwarf and hand cgroup, its
//! `name` the container's (from its conmon), carrying only the cpu, io and memory series.
//!
//! A session is one `unit`; a bead's total is the sum over its units of each counter's last
//! value (`dwarves.sh usage bead <id>`, or `sum by (bead) (max_over_time(...[30d]))`).
//!
//! ## Act
//!
//! | Effect | Class | Deadline | Idempotency key | Refuses |
//! |---|---|---|---|---|
//! | `watch.dwarf_usage.sample` | host (cgroup read, metrics push) | 30 s | (probe) | a push the store refuses, or no metrics endpoint configured |
//!
//! ## Silence
//!
//! No live dwarf and no hand build: the probe pushes nothing. Idle, it reads no directory below a slice (`runtime::usage::sample`). Every tick is a probe only.

use std::time::SystemTime;

use runtime::event::*;
use runtime::usage::{self, Sample};
use spira_otel::metrics::{MetricsSink, Series};

use task_kernel::cycle::{cadence_ms, Cycle};

pub const NAME: &str = "watch.dwarf_usage";
pub const STREAM: &str = "watch.dwarf_usage";
pub const TICK: EventKindTag = "watch.dwarf_usage.tick";
pub const SAMPLE: &str = "watch.dwarf_usage.sample";
pub const EFFECTS: &[&str] = &[SAMPLE];
pub const CADENCE_KEY: &str = "SPIRA_RUNTIME_DWARF_USAGE_SECS";
pub const KEYS: &[&str] = &[CADENCE_KEY, "SPIRA_METRICS_ENDPOINT"];
const DEADLINE_MS: u64 = 30_000;

pub use runtime::usage::metric::{
    BUILD_DIR_BYTES, CPU_SECONDS, IO_READ_BYTES, IO_WRITE_BYTES, MEMORY_BYTES, MEMORY_PEAK_BYTES,
    WALL_SECONDS, WORKTREE_BYTES,
};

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

/// Every series one sample set makes, each stamped `at`.
pub fn series(samples: &[Sample], at: SystemTime) -> Vec<Series> {
    let mut out = vec![];
    for s in samples {
        let base: Vec<(String, String)> = [
            ("kind", s.kind.word()),
            ("rune", &s.rune),
            ("name", &s.name),
            ("bead", &s.bead),
            ("repo", &s.repo),
            ("unit", &s.unit),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let mut one = |name: &str, value: f64, extra: &[(&str, &str)]| {
            let mut labels = base.clone();
            labels.extend(extra.iter().map(|(k, v)| (k.to_string(), v.to_string())));
            out.push(Series {
                name: name.into(),
                value,
                labels,
                at,
            });
        };
        one(CPU_SECONDS, s.cpu_seconds(), &[]);
        for io in &s.io {
            let disk = [
                ("device", io.device.as_str()),
                ("mount", io.mount.as_str()),
                ("role", io.role.as_str()),
            ];
            one(IO_READ_BYTES, io.read_bytes as f64, &disk);
            one(IO_WRITE_BYTES, io.write_bytes as f64, &disk);
        }
        one(MEMORY_BYTES, s.memory_current as f64, &[]);
        one(MEMORY_PEAK_BYTES, s.memory_peak as f64, &[]);
        if let Some(b) = s.worktree_bytes {
            one(WORKTREE_BYTES, b as f64, &[]);
        }
        if let Some(b) = s.build_dir_bytes {
            one(BUILD_DIR_BYTES, b as f64, &[]);
        }
        if let Some(started) = s.started_ms {
            let now = at
                .duration_since(SystemTime::UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as u64);
            one(
                WALL_SECONDS,
                now.saturating_sub(started) as f64 / 1000.0,
                &[],
            );
        }
    }
    out
}

/// Pushes `samples` through `exporter` and says how many rows went; nothing to push is no push.
pub fn push(samples: &[Sample], exporter: &dyn Exporter, at: SystemTime) -> Result<String, String> {
    if samples.is_empty() {
        return Ok("no live dwarf and no hand build".into());
    }
    let s = series(samples, at);
    exporter.export(&s)?;
    let count = |k| samples.iter().filter(|s| s.kind == k).count();
    let (hands, containers) = (count(usage::Kind::Hand), count(usage::Kind::Container));
    let more = if containers > 0 {
        format!(" and {containers} container(s)")
    } else {
        String::new()
    };
    Ok(format!(
        "{} dwarf(s) and {hands} hand scope(s){more}: {} series pushed",
        samples.len() - hands - containers,
        s.len()
    ))
}

/// `watch.dwarf_usage.sample`: the live host, pushed to the configured store.
pub fn run_sample(e: &impl crate::Host, _key: &str, _s: &EffectSpec) -> Result<String, String> {
    export(e, &usage::sample(&usage::Roots::live(e.run_dir())))
}

/// `samples` to the metrics endpoint `e` was composed with.
pub fn export(e: &impl crate::Host, samples: &[Sample]) -> Result<String, String> {
    let sink = MetricsSink::for_component(e.metrics_endpoint(), "spira-runtime");
    push(samples, &sink, SystemTime::now())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchDwarfUsage {
    pub interval_ms: u64,
}

impl WatchDwarfUsage {
    pub fn from_settings<S: task_kernel::Settings>(settings: &S) -> Result<Self, String> {
        Ok(WatchDwarfUsage {
            interval_ms: cadence_ms(settings, CADENCE_KEY)?,
        })
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("watch.dwarf_usage/boot", STREAM, EventKind::new(TICK, ""))
    }

    pub fn registration(self) -> Registration {
        Registration::new(NAME, self)
    }
}

impl Handler for WatchDwarfUsage {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, EFFECT_SUCCEEDED]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        CYCLE.handle(self.interval_ms, view, ev, String::new, |body| {
            ctx.event().set("dwarf_usage.pushed", body);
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
        boot: WatchDwarfUsage::boot,
        cadence_ms: |s| task_kernel::cycle::cadence(s, CADENCE_KEY),
        files: |_| vec![],
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: Some(task_kernel::Period::new(
            task_kernel::Duty::Sampler,
            "cgroup counters no event reports",
            |s| task_kernel::cycle::cadence(s, CADENCE_KEY),
        )),
        effects: EFFECTS,
        runners: &[(SAMPLE, run_sample)],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |s| {
            task_kernel::cycle::refuse(NAME, WatchDwarfUsage::from_settings(s)).registration()
        },
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[(
    "watch.dwarf_usage.sample",
    runtime::pools::EffectClass::Host,
)];

#[cfg(test)]
mod tests {
    use super::*;
    use runtime::taskrig::TaskRig;
    use runtime::usage::{DeviceIo, Kind};
    use std::cell::RefCell;
    use std::time::Duration;

    #[derive(Default)]
    struct Recorder {
        got: RefCell<Vec<Vec<Series>>>,
        refuse: Option<String>,
    }

    impl Exporter for Recorder {
        fn export(&self, series: &[Series]) -> Result<(), String> {
            if let Some(why) = &self.refuse {
                return Err(why.clone());
            }
            self.got.borrow_mut().push(series.to_vec());
            Ok(())
        }
    }

    fn at(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
    }

    fn dwarf() -> Sample {
        Sample {
            kind: Kind::Dwarf,
            unit: "u1".into(),
            rune: "r1".into(),
            name: "n1".into(),
            bead: "b1".into(),
            repo: "p1".into(),
            cpu_usec: 2_500_000,
            memory_current: 100,
            memory_peak: 200,
            ..Sample::default()
        }
    }

    fn names(s: &[Series]) -> Vec<&str> {
        s.iter().map(|x| x.name.as_str()).collect()
    }

    fn label<'a>(s: &'a Series, k: &str) -> Option<&'a str> {
        s.labels
            .iter()
            .find(|(key, _)| key == k)
            .map(|(_, v)| v.as_str())
    }

    fn rig(interval_ms: u64, sample: Result<String, String>) -> TaskRig {
        let mut r = TaskRig::new(2, WatchDwarfUsage { interval_ms }.registration())
            .unwrap()
            .double(SAMPLE, move |_| sample.clone());
        let (_, stream, kind) = WatchDwarfUsage::boot();
        r.tick(stream, kind).unwrap();
        r
    }

    #[test_id(tlpnbc9)]
    #[test]
    fn a_bare_dwarf_makes_the_cpu_and_memory_series_and_no_io_disk_or_wall_series() {
        let s = series(&[dwarf()], at(10));
        assert_eq!(names(&s), [CPU_SECONDS, MEMORY_BYTES, MEMORY_PEAK_BYTES]);
        assert_eq!(s[0].value, 2.5);
        assert_eq!(s[1].value, 100.0);
        assert_eq!(s[2].value, 200.0);
        assert!(s.iter().all(|x| x.at == at(10)));
    }

    #[test_id(tbpdcx3)]
    #[test]
    fn every_series_carries_the_identity_labels_of_its_sample() {
        let s = series(&[dwarf()], at(10));
        for x in &s {
            assert_eq!(label(x, "kind"), Some("dwarf"));
            assert_eq!(label(x, "rune"), Some("r1"));
            assert_eq!(label(x, "name"), Some("n1"));
            assert_eq!(label(x, "bead"), Some("b1"));
            assert_eq!(label(x, "repo"), Some("p1"));
            assert_eq!(label(x, "unit"), Some("u1"));
        }
    }

    #[test_id(tx5xmd1)]
    #[test]
    fn each_disk_makes_a_read_and_a_write_series_labelled_with_the_disk() {
        let mut d = dwarf();
        d.io = vec![
            DeviceIo {
                device: "sda".into(),
                mount: "m".into(),
                role: "m".into(),
                read_bytes: 7,
                write_bytes: 9,
            },
            DeviceIo {
                device: "sdb".into(),
                read_bytes: 1,
                write_bytes: 2,
                ..DeviceIo::default()
            },
        ];
        let s = series(&[d], at(0));
        let reads: Vec<_> = s.iter().filter(|x| x.name == IO_READ_BYTES).collect();
        let writes: Vec<_> = s.iter().filter(|x| x.name == IO_WRITE_BYTES).collect();
        assert_eq!(reads.len(), 2);
        assert_eq!(writes.len(), 2);
        assert_eq!((reads[0].value, writes[0].value), (7.0, 9.0));
        assert_eq!(label(reads[0], "device"), Some("sda"));
        assert_eq!(label(reads[0], "mount"), Some("m"));
        assert_eq!(label(writes[1], "device"), Some("sdb"));
        assert_eq!(label(writes[1], "role"), Some(""));
    }

    #[test_id(t0zemtj)]
    #[test]
    fn worktree_and_build_dir_series_appear_only_when_measured() {
        let mut d = dwarf();
        d.worktree_bytes = Some(11);
        let s = series(&[d.clone()], at(0));
        assert!(names(&s).contains(&WORKTREE_BYTES));
        assert!(!names(&s).contains(&BUILD_DIR_BYTES));
        d.build_dir_bytes = Some(0);
        let s = series(&[d], at(0));
        let b = s.iter().find(|x| x.name == BUILD_DIR_BYTES).unwrap();
        assert_eq!(b.value, 0.0);
    }

    #[test_id(thw488m)]
    #[test]
    fn wall_seconds_is_the_age_of_the_unit_at_the_sample_and_never_negative() {
        let mut d = dwarf();
        d.started_ms = Some(1_000);
        let wall = |s: Vec<Series>| s.iter().find(|x| x.name == WALL_SECONDS).unwrap().value;
        assert_eq!(wall(series(&[d.clone()], at(11))), 10.0);
        assert_eq!(wall(series(&[d.clone()], at(0))), 0.0);
        d.started_ms = None;
        assert!(!names(&series(&[d], at(11))).contains(&WALL_SECONDS));
    }

    #[test_id(twjex7t)]
    #[test]
    fn several_samples_each_make_their_own_series() {
        let mut hand = dwarf();
        hand.kind = Kind::Hand;
        let s = series(&[dwarf(), hand], at(0));
        assert_eq!(s.len(), 6);
        assert_eq!(label(&s[0], "kind"), Some("dwarf"));
        assert_eq!(label(&s[3], "kind"), Some("hand"));
    }

    #[test_id(tgzpqjc)]
    #[test]
    fn nothing_sampled_pushes_nothing() {
        let rec = Recorder::default();
        let said = push(&[], &rec, at(0)).unwrap();
        assert_eq!(said, "no live dwarf and no hand build");
        assert!(rec.got.borrow().is_empty());
    }

    #[test_id(t6g0loa)]
    #[test]
    fn a_push_counts_dwarves_hands_and_containers_apart_and_the_series_sent() {
        let mut hand = dwarf();
        hand.kind = Kind::Hand;
        let mut ctr = dwarf();
        ctr.kind = Kind::Container;
        let rec = Recorder::default();
        let said = push(&[dwarf(), dwarf(), hand.clone(), ctr], &rec, at(0)).unwrap();
        assert_eq!(
            said,
            "2 dwarf(s) and 1 hand scope(s) and 1 container(s): 12 series pushed"
        );
        assert_eq!(rec.got.borrow().len(), 1);
        assert_eq!(rec.got.borrow()[0].len(), 12);
        let said = push(&[hand], &rec, at(0)).unwrap();
        assert_eq!(said, "0 dwarf(s) and 1 hand scope(s): 3 series pushed");
    }

    #[test_id(tn48mxq)]
    #[test]
    fn a_push_the_store_refuses_is_the_error_and_not_a_count() {
        let rec = Recorder {
            refuse: Some("metrics push: 503".into()),
            ..Recorder::default()
        };
        assert_eq!(
            push(&[dwarf()], &rec, at(0)),
            Err("metrics push: 503".to_string())
        );
    }

    #[test_id(tf50hqa)]
    #[test]
    fn a_tick_probes_the_sample_memory_only_and_arms_the_next_tick_one_interval_on() {
        let mut r = rig(60_000, Ok("1 dwarf(s)".into()));
        assert_eq!(r.requested().len(), 1);
        assert_eq!(r.requested()[0].name, SAMPLE);
        assert!(!r.requested()[0].journaled);
        r.advance(59_999).unwrap();
        assert_eq!(r.requested().len(), 1);
        r.advance(1).unwrap();
        assert_eq!(r.requested().len(), 2);
        assert_eq!(r.requested()[1].at, 60_000);
    }

    #[test_id(tjk71my)]
    #[test]
    fn the_cadence_follows_the_interval_the_task_was_built_with() {
        let mut r = rig(5_000, Ok("x".into()));
        r.advance(15_000).unwrap();
        assert_eq!(r.requested().len(), 4);
    }

    #[test_id(t6hls90)]
    #[test]
    fn an_answered_sample_is_recorded_on_the_wide_event_and_journals_nothing_of_its_own() {
        let r = rig(60_000, Ok("2 dwarf(s): 6 series pushed".into()));
        assert!(r.wide_set("dwarf_usage.pushed"));
        assert!(r.requested().iter().all(|q| q.name == SAMPLE));
    }

    #[test_id(t1dk7mi)]
    #[test]
    fn a_sample_that_fails_or_times_out_leaves_no_record_and_the_next_tick_still_comes() {
        let mut failed = rig(60_000, Err("no endpoint".into()));
        assert!(!failed.wide_set("dwarf_usage.pushed"));
        failed.advance(60_000).unwrap();
        assert_eq!(failed.requested().len(), 2);

        let mut hung = TaskRig::new(
            2,
            WatchDwarfUsage {
                interval_ms: 60_000,
            }
            .registration(),
        )
        .unwrap()
        .timing_out();
        let (_, stream, kind) = WatchDwarfUsage::boot();
        hung.tick(stream, kind).unwrap();
        assert!(!hung.wide_set("dwarf_usage.pushed"));
        hung.advance(60_000).unwrap();
        assert_eq!(hung.requested().len(), 2);
    }

    #[test_id(th3gyrt)]
    #[test]
    fn the_interval_comes_from_the_cadence_key_and_a_bad_value_refuses_naming_it() {
        struct Set(std::collections::BTreeMap<String, String>);
        impl task_kernel::Settings for Set {
            fn task_config(&self) -> &std::collections::BTreeMap<String, String> {
                &self.0
            }
            fn run_dir(&self) -> &std::path::Path {
                std::path::Path::new("")
            }
            fn queue_dir(&self) -> &std::path::Path {
                std::path::Path::new("")
            }
            fn repo_map(&self) -> &std::path::Path {
                std::path::Path::new("")
            }
            fn wiki(&self) -> &std::path::Path {
                std::path::Path::new("")
            }
            fn observing(&self, _: &str) -> bool {
                false
            }
        }
        let with = |v: &str| Set([(CADENCE_KEY.to_string(), v.to_string())].into());
        assert_eq!(
            WatchDwarfUsage::from_settings(&with("60")),
            Ok(WatchDwarfUsage {
                interval_ms: 60_000
            })
        );
        for bad in ["0", "soon"] {
            let e = WatchDwarfUsage::from_settings(&with(bad)).unwrap_err();
            assert!(e.contains(CADENCE_KEY), "{e}");
        }
    }
}
