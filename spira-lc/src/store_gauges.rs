//! The control store's size gauges: the main file, each day-file family, and the keyspaces,
//! the last found by a walk that reads one bounded page per call.

use std::collections::BTreeMap;
use std::time::{Duration, Instant, SystemTime};

use spira_otel::metrics::Series;
use state_store::backend::{Usage, UsagePage};
use state_store::Backend;

pub const FILE_BYTES_GAUGE: &str = "spira_state_store_file_bytes";
pub const FREE_BYTES_GAUGE: &str = "spira_state_store_free_bytes";
pub const FAMILY_BYTES_GAUGE: &str = "spira_state_store_family_bytes";
pub const KEYSPACE_BYTES_GAUGE: &str = "spira_state_store_keyspace_bytes";
pub const KEYSPACE_KEYS_GAUGE: &str = "spira_state_store_keyspace_keys";
pub const KEYSPACE_PASS_GAUGE: &str = "spira_state_store_keyspace_pass_seconds";

pub const PASS_GAUGES: &[&str] = &[KEYSPACE_BYTES_GAUGE, KEYSPACE_KEYS_GAUGE, KEYSPACE_PASS_GAUGE];

/// The main file's size and free bytes, as last read.
#[derive(Default)]
pub struct MainBytes {
    /// The head and the checkpoint count read at, and the bytes found.
    held: Option<((u64, u64), (u64, u64))>,
}

impl MainBytes {
    /// Reads the file only when a commit or a checkpoint came since the last read: nothing else
    /// changes its pages.
    pub fn get<B: Backend>(&mut self, backend: &B, checkpoints: u64) -> state_store::Result<(u64, u64)> {
        let now = (backend.head()?, checkpoints);
        if let Some((_, bytes)) = self.held.filter(|(at, _)| *at == now) {
            return Ok(bytes);
        }
        let bytes = backend.file_bytes()?;
        self.held = Some((now, bytes));
        Ok(bytes)
    }
}

/// The main file's size and free bytes, and the bytes of each family's files.
pub fn file_series<B: Backend>(backend: &B, main: &mut MainBytes, checkpoints: u64, at: SystemTime) -> state_store::Result<Vec<Series>> {
    let (bytes, free) = main.get(backend, checkpoints)?;
    let gauge = |name: &str, value: u64, labels: Vec<(String, String)>| Series { name: name.into(), value: value as f64, labels, at };
    let mut out = vec![gauge(FILE_BYTES_GAUGE, bytes, vec![]), gauge(FREE_BYTES_GAUGE, free, vec![])];
    for family in backend.family_files()? {
        let total = family.files.iter().map(|f| f.bytes).sum();
        out.push(gauge(FAMILY_BYTES_GAUGE, total, vec![("family".into(), family.family)]));
    }
    Ok(out)
}

/// A completed walk of every live key.
#[derive(Debug, PartialEq, Eq)]
pub struct Pass {
    pub prefixes: BTreeMap<String, Usage>,
    pub took: Duration,
}

impl Pass {
    pub fn series(&self, at: SystemTime) -> Vec<Series> {
        let mut out = vec![Series { name: KEYSPACE_PASS_GAUGE.into(), value: self.took.as_secs_f64(), labels: vec![], at }];
        for (prefix, u) in &self.prefixes {
            let labels = vec![("prefix".to_string(), prefix.clone())];
            out.push(Series { name: KEYSPACE_BYTES_GAUGE.into(), value: u.bytes as f64, labels: labels.clone(), at });
            out.push(Series { name: KEYSPACE_KEYS_GAUGE.into(), value: u.keys as f64, labels, at });
        }
        out
    }
}

/// The keyspace walk's position and partial totals, held in memory only.
#[derive(Default)]
pub struct Walk {
    cursor: Option<String>,
    totals: BTreeMap<String, Usage>,
    started: Option<Instant>,
    /// The head the last pass to start began at.
    began: Option<u64>,
}

impl Walk {
    /// Reads one page of at most `limit` rows. `Some` only on the page that ends the pass. A new
    /// pass starts only once the head has moved since the last one began; until then nothing is
    /// read. A failed read leaves the walk where it was.
    pub fn step<B: Backend>(&mut self, backend: &B, limit: usize, now: Instant) -> state_store::Result<Option<Pass>> {
        let starts_at = match self.started {
            Some(_) => None,
            None => Some(backend.head()?),
        };
        if starts_at.is_some() && starts_at == self.began {
            return Ok(None);
        }
        let UsagePage { prefixes, next, .. } = backend.usage_page(self.cursor.as_deref(), limit)?;
        self.began = starts_at.or(self.began);
        let started = *self.started.get_or_insert(now);
        for (prefix, u) in prefixes {
            let t = self.totals.entry(prefix).or_default();
            t.keys += u.keys;
            t.bytes += u.bytes;
        }
        self.cursor = next;
        if self.cursor.is_some() {
            return Ok(None);
        }
        self.started = None;
        Ok(Some(Pass { prefixes: std::mem::take(&mut self.totals), took: now.saturating_duration_since(started) }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use state_store::{MemBackend, Rev, Write};

    fn seeded(keys: &[(&str, usize)]) -> MemBackend {
        let b = MemBackend::new();
        let mut head = 0;
        for (k, len) in keys {
            let put = Write::Put { key: (*k).into(), value: vec![b'x'; *len], create_rev: Rev::new(head + 1, 0), prev: None };
            head = b.commit(head, &[put]).unwrap();
        }
        b
    }

    #[test_id(thzpago)]
    #[test]
    fn a_walk_totals_nothing_until_its_last_page_then_equals_the_sum_over_all_pages() {
        let keys = [("a/1", 3), ("a/2", 4), ("b/1", 5), ("b/2", 6), ("b/3", 7), ("events/1", 8), ("events/2", 9)];
        let b = seeded(&keys);
        let mut want: BTreeMap<String, Usage> = BTreeMap::new();
        let mut after = None;
        loop {
            let page = b.usage_page(after.as_deref(), 1000).unwrap();
            for (p, u) in page.prefixes {
                let t = want.entry(p).or_default();
                t.keys += u.keys;
                t.bytes += u.bytes;
            }
            if page.next.is_none() {
                break;
            }
            after = page.next;
        }
        assert_eq!(want["b/"], Usage { keys: 3, bytes: 18 });

        let (mut walk, t0) = (Walk::default(), Instant::now());
        for i in 0..2 {
            assert_eq!(walk.step(&b, 3, t0 + Duration::from_secs(i)).unwrap(), None, "page {i} is not the last");
        }
        let pass = walk.step(&b, 3, t0 + Duration::from_secs(2)).unwrap().expect("the short page ends the pass");
        assert_eq!(pass.prefixes, want);
        assert_eq!(pass.took, Duration::from_secs(2));

    }

    #[test_id(t2n9v4o)]
    #[test]
    fn after_a_finished_pass_an_unchanged_store_is_asked_nothing_until_a_commit_restarts_the_walk() {
        let b = crate::control::store::counting::Counting { inner: seeded(&[("a/1", 3)]), ..Default::default() };
        let (mut walk, t0) = (Walk::default(), Instant::now());
        assert!(walk.step(&b, 10, t0).unwrap().is_some(), "one page is the whole pass");
        assert!(!b.take().is_empty(), "the pass read: the matcher can see a call");
        for _ in 0..3 {
            assert_eq!(walk.step(&b, 10, t0).unwrap(), None);
        }
        assert_eq!(b.take(), vec![]);
        let put = Write::Put { key: "a/2".into(), value: vec![b'x'; 4], create_rev: Rev::new(2, 0), prev: None };
        b.commit(1, &[put]).unwrap();
        let pass = walk.step(&b, 10, t0).unwrap().expect("the commit restarts the walk");
        assert_eq!(pass.prefixes["a/"], Usage { keys: 2, bytes: 7 });
    }

    #[test_id(tky582r)]
    #[test]
    fn a_commit_during_a_pass_is_walked_by_the_next_one() {
        let b = seeded(&[("a/1", 3), ("a/2", 4)]);
        let (mut walk, t0) = (Walk::default(), Instant::now());
        assert_eq!(walk.step(&b, 1, t0).unwrap(), None);
        let put = Write::Put { key: "0/before-the-cursor".into(), value: vec![b'x'], create_rev: Rev::new(3, 0), prev: None };
        b.commit(2, &[put]).unwrap();
        while walk.step(&b, 1, t0).unwrap().is_none() {}
        let pass = walk.step(&b, 100, t0).unwrap().expect("the head moved since that pass began");
        assert!(pass.prefixes.contains_key("0/"), "{pass:?}");
    }

    #[test_id(t5v7g7c)]
    #[test]
    fn the_main_file_is_read_only_when_the_head_moved_or_a_checkpoint_ran() {
        let b = crate::control::store::counting::Counting { inner: seeded(&[("a/1", 3)]), ..Default::default() };
        let reads = || b.take().iter().filter(|c| c.0 == "file_bytes").count();
        let mut held = MainBytes::default();
        let first = held.get(&b, 0).unwrap();
        assert_eq!(reads(), 1);
        assert_eq!(held.get(&b, 0).unwrap(), first, "the last values are answered again");
        assert_eq!(reads(), 0);
        held.get(&b, 1).unwrap();
        assert_eq!(reads(), 1, "a checkpoint moved the file");
        let put = Write::Put { key: "a/2".into(), value: vec![b'x'], create_rev: Rev::new(2, 0), prev: None };
        b.commit(1, &[put]).unwrap();
        held.get(&b, 1).unwrap();
        assert_eq!(reads(), 1);
    }

    #[test_id(t5ttt4n)]
    #[test]
    fn a_completed_pass_is_encoded_as_prefix_labelled_gauges_with_its_duration() {
        let pass = Pass { prefixes: BTreeMap::from([("events/".to_string(), Usage { keys: 2, bytes: 17 })]), took: Duration::from_secs(9) };
        let sink = spira_otel::metrics::MetricsSink::new(None, "spira-lc", Duration::from_millis(1));
        let encoded = format!("{:?}", sink.encode_series(&pass.series(SystemTime::now())));
        for want in [KEYSPACE_BYTES_GAUGE, KEYSPACE_KEYS_GAUGE, KEYSPACE_PASS_GAUGE, "prefix", "events/"] {
            assert!(encoded.contains(want), "{want} missing from {encoded}");
        }
    }

    #[test_id(t93cmbd)]
    #[test]
    fn file_and_family_gauges_carry_their_names_and_the_family_label() {
        let dir = testkit::TempDir::new("store-gauges");
        let b = state_store_sqlite::SqliteBackend::open(&dir.path().join("control.db"), state_store_sqlite::Options { max_read_ms: testkit::LOADED_HOST_MAX_READ_MS, ..state_store_sqlite::Options::default() }).unwrap();
        let mut head = 0;
        let bulk = vec![b'x'; 8_000];
        for i in 0..200 {
            let put = Write::Put { key: format!("k/{i}"), value: bulk.clone(), create_rev: Rev::new(head + 1, 0), prev: None };
            head = b.commit(head, &[put]).unwrap();
        }
        let dels: Vec<_> = (0..200).map(|i| Write::Delete { key: format!("k/{i}"), prev: Rev::new(i + 1, 0) }).collect();
        head = b.commit(head, &dels).unwrap();
        b.compact(head).unwrap();
        let series = file_series(&b, &mut MainBytes::default(), 0, SystemTime::now()).unwrap();
        let by = |name: &str| series.iter().filter(|s| s.name == name).collect::<Vec<_>>();
        assert!(by(FILE_BYTES_GAUGE)[0].value > 0.0);
        assert!(by(FREE_BYTES_GAUGE)[0].value > 0.0, "deleted rows leave free pages");
        assert!(by(FREE_BYTES_GAUGE)[0].value <= by(FILE_BYTES_GAUGE)[0].value);
        assert!(by(FAMILY_BYTES_GAUGE).iter().any(|s| s.labels == [("family".to_string(), "main".to_string())]), "main is a family");
        let sink = spira_otel::metrics::MetricsSink::new(None, "spira-lc", Duration::from_millis(1));
        let encoded = format!("{:?}", sink.encode_series(&series));
        for want in [FILE_BYTES_GAUGE, FREE_BYTES_GAUGE, FAMILY_BYTES_GAUGE, "family"] {
            assert!(encoded.contains(want), "{want} missing from {encoded}");
        }
    }

    #[test_id(t5dzpvk)]
    #[test]
    fn a_new_pass_drops_a_prefix_that_has_gone() {
        let at = SystemTime::now();
        let pass = |p: &str| Pass { prefixes: BTreeMap::from([(p.to_string(), Usage { keys: 1, bytes: 1 })]), took: Duration::ZERO }.series(at);
        crate::slow::replace_gauges(PASS_GAUGES, pass("gone/"));
        crate::slow::replace_gauges(PASS_GAUGES, pass("kept/"));
        let held = crate::slow::held();
        let prefixes: Vec<_> = held.iter().filter(|s| s.name == KEYSPACE_BYTES_GAUGE).flat_map(|s| s.labels.iter().map(|l| l.1.clone())).collect();
        assert_eq!(prefixes, ["kept/"]);
    }

    #[test_id(tk2f8c3)]
    #[test]
    fn the_dashboard_has_the_four_panels_and_queries_the_gauges_by_their_consts() {
        let board: serde_json::Value = serde_json::from_str(include_str!("../../spira/metrics/grafana/dashboards/bead-store.json")).unwrap();
        let panels = board["panels"].as_array().unwrap();
        let exprs = |title: &str| -> String {
            let p = panels.iter().find(|p| p["title"] == title).unwrap_or_else(|| panic!("no panel {title}"));
            p["targets"].as_array().unwrap().iter().map(|t| t["expr"].as_str().unwrap().to_string()).collect::<Vec<_>>().join(" ")
        };
        let file = exprs("control store file: bytes and free bytes");
        assert!(file.contains(FILE_BYTES_GAUGE) && file.contains(FREE_BYTES_GAUGE));
        let share = exprs("control store free-page share");
        assert!(share.contains(FREE_BYTES_GAUGE) && share.contains(FILE_BYTES_GAUGE));
        assert!(exprs("control store largest keyspaces").contains(KEYSPACE_BYTES_GAUGE));
        assert!(exprs("control store day-file bytes by family").contains(FAMILY_BYTES_GAUGE));
    }

    #[test_id(tknfgnh)]
    #[test]
    fn the_dashboard_counts_every_lc_serve_child_and_breaks_the_request_ones_out_by_verb() {
        let board: serde_json::Value = serde_json::from_str(include_str!("../../spira/metrics/grafana/dashboards/bead-store.json")).unwrap();
        let panels = board["panels"].as_array().unwrap();
        let panel = panels.iter().find(|p| p["title"] == "lc-serve child processes started").expect("no child-process panel");
        let expr = |i: usize| panel["targets"][i]["expr"].as_str().unwrap().to_string();
        assert_eq!(expr(0), format!("sum(sum_over_time({}[$__interval]))", crate::slow::CHILDREN_STARTED));
        assert_eq!(expr(1), format!("sum by (verb) (sum_over_time({}{{verb=~\"$verb\"}}[$__interval]))", crate::slow::CHILDREN));
        let ids: std::collections::BTreeSet<_> = panels.iter().map(|p| p["id"].as_u64().unwrap()).collect();
        assert_eq!(ids.len(), panels.len(), "panel ids are unique");
    }

    #[test_id(tada2ds)]
    #[test]
    fn the_checkpointing_row_queries_each_metric_by_its_const_and_the_wal_panel_carries_its_lines() {
        use crate::slow::{GATE_WAIT_MAX_SECONDS, READS_ENDED, READS_ENDED_BY_RESET, READS_OVERRAN};
        use state_store_sqlite::{WAL_FORCED_GIVEN_UP, WAL_FORCED_RESETS, WAL_RESETS_COMPLETED, WAL_RESETS_GIVEN_UP};
        let board: serde_json::Value = serde_json::from_str(include_str!("../../spira/metrics/grafana/dashboards/bead-store.json")).unwrap();
        let panels = board["panels"].as_array().unwrap();
        let panel = |title: &str| panels.iter().find(|p| p["title"] == title).unwrap_or_else(|| panic!("no panel {title}"));
        let exprs = |title: &str| -> String { panel(title)["targets"].as_array().unwrap().iter().map(|t| t["expr"].as_str().unwrap().to_string()).collect::<Vec<_>>().join(" ") };
        let resets = exprs("control store WAL resets per hour");
        for name in [WAL_RESETS_COMPLETED, WAL_RESETS_GIVEN_UP, WAL_FORCED_RESETS, WAL_FORCED_GIVEN_UP] {
            assert!(resets.contains(name), "{name} missing from {resets}");
        }
        let reads = exprs("control store reads ended at the limit by verb");
        assert!(reads.contains(READS_ENDED) && reads.contains(READS_OVERRAN), "{reads}");
        assert!(exprs("control store reads ended by a WAL reset by verb (expected 0)").contains(READS_ENDED_BY_RESET));
        let gate = panel("control store longest gate wait by verb");
        assert!(exprs("control store longest gate wait by verb").contains(GATE_WAIT_MAX_SECONDS));
        assert!(exprs("reads ended or held at the gate: what the caller did next").contains(crate::followups::READ_FOLLOWUPS));
        let line = |p: &serde_json::Value| -> Vec<f64> { p["fieldConfig"]["defaults"]["thresholds"]["steps"].as_array().unwrap().iter().filter_map(|s| s["value"].as_f64()).collect() };
        assert_eq!(line(gate), [0.1]);
        let wal = panel("control store WAL size");
        assert_eq!(line(wal), [8.0 * 1048576.0, 9.0 * 1048576.0]);
        assert!(exprs("control store WAL size").contains(state_store_sqlite::WAL_BYTES_GAUGE));
    }
}
