//! `watch.dwarf_usage.sample`: every live dwarf unit's control-group counters and every hand
//! build's session scope, pushed to the metrics store as one gauge per series.

use std::time::SystemTime;

use runtime::usage::{self, Sample};
use spira_otel::metrics::{MetricsSink, Series};

pub use runtime::usage::metric::{
    BUILD_DIR_BYTES, CPU_SECONDS, IO_READ_BYTES, IO_WRITE_BYTES, MEMORY_BYTES, MEMORY_PEAK_BYTES,
    WALL_SECONDS, WORKTREE_BYTES,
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

/// `watch.dwarf_usage.sample`, which the host program runs: the host under `roots`, pushed to `endpoint`.
pub fn sample(roots: &usage::Roots, endpoint: Option<&str>) -> Result<String, String> {
    let sink = MetricsSink::for_component(endpoint, "spira-runtime");
    push(&usage::sample(roots), &sink, SystemTime::now())
}

#[cfg(test)]
mod tests {
    use super::*;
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
}
