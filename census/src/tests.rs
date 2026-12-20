//! Unit tests over a `Fake` [`crate::ports::World`] — one scenario per decision point
//! census.sh's own orchestration made (the clock-skew guard, the watermark fallback,
//! suppression by open/closed remedy, orphan annotation, `--with-suppressed` gating).
//! The classification pipeline has its own tests below; the `Fake` stands in for its output.

use crate::ports::World;
use crate::*;
use std::cell::RefCell;
use std::path::{Path, PathBuf};

pub struct Fake {
    pub env: RefCell<std::collections::BTreeMap<String, String>>,
    pub events_sql: RefCell<std::collections::BTreeMap<String, Result<String, String>>>, // key: since as string, "" = all-time
    pub count_out: RefCell<std::collections::BTreeMap<String, String>>, // key: the tabular input
    pub merge_out: RefCell<String>,
    pub covers_out: RefCell<String>,
    pub covers_closed_out: RefCell<String>,
    pub handwritten_out: RefCell<String>,
    pub deliberate_out: RefCell<String>,
    pub fold_map: RefCell<String>,
    pub repo_root: RefCell<Option<String>>,
    pub landed: RefCell<std::collections::BTreeMap<String, i32>>,
    pub branches: RefCell<Vec<String>>, // bead ids with a matching branch
    pub host_epoch: RefCell<i64>,
    pub utc_row: RefCell<Result<String, String>>,
    pub parsed_epoch: RefCell<std::collections::BTreeMap<String, i64>>,
    pub files: RefCell<std::collections::BTreeMap<PathBuf, String>>,
    pub stdout: RefCell<Vec<String>>,
    pub stderr: RefCell<Vec<String>>,
    /// Every remedy bd holds (`covers:*`), as bd's JSON — bd's own status included.
    pub remedies: RefCell<String>,
    /// What `covers` / `covers_closed` were fed.
    pub covers_in: RefCell<String>,
    pub covers_closed_in: RefCell<String>,
    /// `spira-lc list`'s rows.
    pub lc: RefCell<Result<Vec<spira_store::lc_state::Row>, String>>,
    pub lc_asked: RefCell<Vec<Vec<String>>>,
    /// Classification and remedy readers run the real [`crate::pipeline`] instead of the canned outputs.
    pub real_pipeline: std::cell::Cell<bool>,
}

impl Default for Fake {
    fn default() -> Self {
        Fake {
            env: RefCell::new(Default::default()),
            events_sql: RefCell::new(Default::default()),
            count_out: RefCell::new(Default::default()),
            merge_out: RefCell::new(String::new()),
            covers_out: RefCell::new(String::new()),
            covers_closed_out: RefCell::new(String::new()),
            handwritten_out: RefCell::new(String::new()),
            deliberate_out: RefCell::new(String::new()),
            fold_map: RefCell::new(String::new()),
            repo_root: RefCell::new(Some("repo".into())),
            landed: RefCell::new(Default::default()),
            branches: RefCell::new(Vec::new()),
            host_epoch: RefCell::new(1_000_000),
            utc_row: RefCell::new(Ok("2026-09-30 12:00:00 |".into())),
            parsed_epoch: RefCell::new(Default::default()),
            files: RefCell::new(Default::default()),
            stdout: RefCell::new(Vec::new()),
            stderr: RefCell::new(Vec::new()),
            remedies: RefCell::new("[]".into()),
            covers_in: RefCell::new(String::new()),
            covers_closed_in: RefCell::new(String::new()),
            lc: RefCell::new(Ok(Vec::new())),
            lc_asked: RefCell::default(),
            real_pipeline: std::cell::Cell::new(false),
        }
    }
}

impl Fake {
    fn set_lc(&self, rows: &[(&str, &str)]) {
        *self.lc.borrow_mut() = Ok(rows
            .iter()
            .map(|(id, st)| spira_store::lc_state::Row {
                bead_id: id.to_string(),
                state: st.to_string(),
                ..Default::default()
            })
            .collect());
    }
    fn set(&self, k: &str, v: &str) {
        self.env.borrow_mut().insert(k.to_string(), v.to_string());
    }
    fn stdout_joined(&self) -> String {
        self.stdout.borrow().join("\n")
    }
    /// Wires a clean clock (substrate epoch == host epoch) so tests that aren't about the
    /// clock-skew guard don't have to think about it.
    fn clean_clock(&self) {
        let epoch = *self.host_epoch.borrow();
        self.parsed_epoch
            .borrow_mut()
            .insert("2026-09-30 12:00:00".into(), epoch);
    }
    fn set_events(&self, since: Option<i64>, rows: &str) {
        let key = since.map(|s| s.to_string()).unwrap_or_default();
        self.events_sql
            .borrow_mut()
            .insert(key, Ok(rows.to_string()));
    }
    fn set_count(&self, tabular: &str, counted: &str) {
        self.count_out
            .borrow_mut()
            .insert(tabular.to_string(), counted.to_string());
    }
}

impl World for Fake {
    fn env(&self, k: &str) -> Option<String> {
        self.env.borrow().get(k).cloned()
    }
    fn census_events_run_sql(&self, since: Option<i64>) -> Result<String, String> {
        self.census_event_rows_run_sql(since)
    }
    fn census_event_rows_run_sql(&self, since: Option<i64>) -> Result<String, String> {
        let key = since.map(|s| s.to_string()).unwrap_or_default();
        self.events_sql
            .borrow()
            .get(&key)
            .cloned()
            .unwrap_or_else(|| Ok(String::new()))
    }
    fn census_handwritten_run_sql(&self) -> String {
        String::new()
    }
    fn census_deliberate_run_sql(&self, _since: Option<i64>) -> String {
        String::new()
    }
    fn census_class_fold_map(&self) -> String {
        self.fold_map.borrow().clone()
    }
    fn deliberate_cause_names(&self) -> Vec<String> {
        vec!["work-close-converted".to_string(), "eject".to_string()]
    }
    fn repo_root(&self) -> Option<String> {
        self.repo_root.borrow().clone()
    }
    fn lc_landed(&self, id: &str) -> i32 {
        self.landed.borrow().get(id).copied().unwrap_or(2)
    }
    fn cluster(&self, tabular: &str) -> Result<String, String> {
        if self.real_pipeline.get() {
            return Ok(crate::pipeline::cluster(tabular, 300));
        }
        Ok(self
            .count_out
            .borrow()
            .get(tabular)
            .cloned()
            .unwrap_or_default())
    }
    fn cluster_merge(&self, all_time: &str, since_wm: &str) -> String {
        if self.real_pipeline.get() {
            return crate::pipeline::cluster_merge(all_time, since_wm);
        }
        self.merge_out.borrow().clone()
    }
    fn covers(&self, bdq_json: &str, fold_map: &str) -> String {
        *self.covers_in.borrow_mut() = bdq_json.to_string();
        if self.real_pipeline.get() {
            return crate::pipeline::covers(bdq_json, fold_map);
        }
        self.covers_out.borrow().clone()
    }
    fn covers_closed(&self, bdq_json: &str, fold_map: &str) -> String {
        *self.covers_closed_in.borrow_mut() = bdq_json.to_string();
        if self.real_pipeline.get() {
            return crate::pipeline::covers_closed(bdq_json, fold_map, 30, 1_800_000_000);
        }
        self.covers_closed_out.borrow().clone()
    }
    fn handwritten(&self, _tabular: &str) -> String {
        self.handwritten_out.borrow().clone()
    }
    fn deliberate(&self, _tabular: &str) -> String {
        self.deliberate_out.borrow().clone()
    }
    fn bd_list_all_json(&self, _label_pattern: &str) -> String {
        self.remedies.borrow().clone()
    }
    fn lc_rows(&self, ids: &[String]) -> Result<Vec<spira_store::lc_state::Row>, String> {
        self.lc_asked.borrow_mut().push(ids.to_vec());
        self.lc.borrow().clone()
    }
    fn git_branch_exists_matching(&self, _repo: &str, pattern: &str) -> bool {
        self.branches.borrow().iter().any(|b| pattern.contains(b))
    }
    fn host_utc_epoch(&self) -> i64 {
        *self.host_epoch.borrow()
    }
    fn bd_sql_utc_now_row(&self) -> Result<String, String> {
        self.utc_row.borrow().clone()
    }
    fn parse_utc_to_epoch(&self, s: &str) -> Option<i64> {
        self.parsed_epoch.borrow().get(s).copied()
    }
    fn format_epoch_utc(&self, epoch: i64) -> String {
        format!("epoch:{epoch}")
    }
    fn read_to_string(&self, p: &Path) -> Option<String> {
        self.files.borrow().get(p).cloned()
    }
    fn out(&self, s: &str) {
        self.stdout.borrow_mut().push(s.to_string());
    }
    fn err(&self, s: &str) {
        self.stderr.borrow_mut().push(s.to_string());
    }
}

// ============================================================================ clock skew guard

#[test_id(torrxhy)]
#[test]
fn clock_skew_within_tolerance_proceeds() {
    let f = Fake::default();
    f.clean_clock();
    f.set_events(None, "");
    f.set_count("", "");
    assert_eq!(run(&f, false), 0);
    // No skew-guard complaint — the only stderr noise, if any, is the expected
    // "no watermark file" fallback notice, not a clock refusal.
    assert!(!f
        .stderr
        .borrow()
        .iter()
        .any(|l| l.contains("clock") || l.contains("refusing to rank blind")));
}

#[test_id(t1e77oa)]
#[test]
fn clock_skew_beyond_tolerance_refuses() {
    let f = Fake::default();
    // substrate epoch 1_000_500 vs host 1_000_000 -> 500s skew, over the 120s default tolerance.
    f.parsed_epoch
        .borrow_mut()
        .insert("2026-09-30 12:00:00".into(), 1_000_500);
    let rc = run(&f, false);
    assert_eq!(rc, 1);
    assert!(f
        .stderr
        .borrow()
        .iter()
        .any(|l| l.contains("clock skew is 500s")));
}

#[test_id(tibhys2)]
#[test]
fn clock_query_failure_refuses() {
    let f = Fake::default();
    *f.utc_row.borrow_mut() = Err("bd: connection refused".into());
    let rc = run(&f, false);
    assert_eq!(rc, 1);
    assert!(f
        .stderr
        .borrow()
        .iter()
        .any(|l| l.contains("refusing to rank blind")));
}

#[test_id(tmczgoj)]
#[test]
fn clock_row_unparseable_refuses() {
    let f = Fake::default();
    *f.utc_row.borrow_mut() = Ok("garbage".into());
    let rc = run(&f, false);
    assert_eq!(rc, 1);
}

// ============================================================================ events substrate

#[test_id(tw54fok)]
#[test]
fn events_substrate_unreachable_refuses() {
    let f = Fake::default();
    f.clean_clock();
    f.events_sql
        .borrow_mut()
        .insert(String::new(), Err("no server".into()));
    let rc = run(&f, false);
    assert_eq!(rc, 1);
    assert!(f
        .stderr
        .borrow()
        .iter()
        .any(|l| l.contains("events substrate is unreachable")));
}

// ============================================================================ watermark / all-time formatting

// covers: UC-ops-detection-remediation-13
#[test_id(tm7fymi)]
#[test]
fn no_watermark_file_falls_back_to_all_time_format() {
    let f = Fake::default();
    f.clean_clock();
    f.set_events(None, "raw-rows");
    f.set_count("raw-rows", "3 3 18 sp-recur-suite-red\n");
    let rc = run(&f, false);
    assert_eq!(rc, 0);
    assert_eq!(
        f.stdout_joined(),
        "3 sp-recur-suite-red (3 victims, 18 detections)"
    );
    assert!(f
        .stderr
        .borrow()
        .iter()
        .any(|l| l.contains("no watermark file")));
}

// covers: UC-ops-detection-remediation-13
#[test_id(tklj3xb)]
#[test]
fn unreadable_watermark_warns_and_falls_back() {
    let f = Fake::default();
    f.clean_clock();
    f.set("SPIRA_RUN", "run");
    f.files
        .borrow_mut()
        .insert(PathBuf::from("run/census.watermark"), "not-a-number".into());
    f.set_events(None, "raw-rows");
    f.set_count("raw-rows", "1 1 2 sp-reclaim\n");
    run(&f, false);
    assert!(f.stderr.borrow().iter().any(|l| l.contains("unreadable")));
}

// covers: UC-ops-detection-remediation-13
#[test_id(tt229jh)]
#[test]
fn valid_watermark_uses_cluster_merge() {
    let f = Fake::default();
    f.clean_clock();
    f.set("SPIRA_RUN", "run");
    f.files
        .borrow_mut()
        .insert(PathBuf::from("run/census.watermark"), "1700000000".into());
    f.set_events(None, "all-rows");
    f.set_events(Some(1_700_000_000), "since-rows");
    f.set_count("all-rows", "5 5 9 sp-recur-suite-red\n");
    f.set_count("since-rows", "1 1 2 sp-recur-suite-red\n");
    *f.merge_out.borrow_mut() = "1 sp-recur-suite-red (2 detections, 5 all-time)".into();
    let rc = run(&f, false);
    assert_eq!(rc, 0);
    assert_eq!(
        f.stdout_joined(),
        "1 sp-recur-suite-red (2 detections, 5 all-time)"
    );
}

// ============================================================================ suppression

// covers: UC-ops-detection-remediation-14
#[test_id(tmk90bo)]
#[test]
fn open_remedy_suppresses_by_default_and_shows_with_flag() {
    let f = Fake::default();
    f.clean_clock();
    f.set_events(None, "rows");
    f.set_count("rows", "4 4 6 sp-recur-suite-red\n");
    *f.covers_out.borrow_mut() = "sp-recur-suite-red\n".into();

    let rc = run(&f, false);
    assert_eq!(rc, 0);
    assert!(
        f.stdout_joined().is_empty(),
        "suppressed by default: {}",
        f.stdout_joined()
    );
}

// covers: UC-ops-detection-remediation-14
#[test_id(tqrizvf)]
#[test]
fn open_remedy_suppressed_shown_with_suppressed_flag() {
    let f = Fake::default();
    f.clean_clock();
    f.set_events(None, "rows");
    f.set_count("rows", "4 4 6 sp-recur-suite-red\n");
    *f.covers_out.borrow_mut() = "sp-recur-suite-red\n".into();

    run(&f, true);
    assert!(
        f.stdout_joined().contains("[suppressed]"),
        "{}",
        f.stdout_joined()
    );
}

// covers: UC-ops-detection-remediation-14
#[test_id(t2me5da)]
#[test]
fn closed_remedy_with_live_branch_is_suppressed() {
    let f = Fake::default();
    f.clean_clock();
    f.set_events(None, "rows");
    f.set_count("rows", "2 2 3 sp-recur-doctor-gh-intake-skip\n");
    *f.covers_closed_out.borrow_mut() = "sp-4w1pp sp-recur-doctor-gh-intake-skip\n".into();
    f.landed.borrow_mut().insert("sp-4w1pp".into(), 1);
    f.branches.borrow_mut().push("sp-4w1pp".into());

    run(&f, true);
    assert!(
        f.stdout_joined()
            .contains("[suppressed: remedy closed, not landed]"),
        "{}",
        f.stdout_joined()
    );
}

#[test_id(t9vqu5v)]
#[test]
fn closed_remedy_with_no_branch_is_orphaned() {
    let f = Fake::default();
    f.clean_clock();
    f.set_events(None, "rows");
    f.set_count("rows", "2 2 3 sp-recur-doctor-gh-intake-skip\n");
    *f.covers_closed_out.borrow_mut() = "sp-4w1pp sp-recur-doctor-gh-intake-skip\n".into();
    f.landed.borrow_mut().insert("sp-4w1pp".into(), 1);
    // no branch registered

    let rc = run(&f, false);
    assert_eq!(rc, 0);
    // orphan annotation shows even WITHOUT --with-suppressed (it names a real, unresolved gap).
    assert!(
        f.stdout_joined()
            .contains("[orphaned remedy sp-4w1pp: closed, nothing in flight]"),
        "{}",
        f.stdout_joined()
    );
}

// covers: UC-ops-detection-remediation-14
#[test_id(tzmn1jc)]
#[test]
fn closed_remedy_landed_is_neither_suppressed_nor_orphaned() {
    let f = Fake::default();
    f.clean_clock();
    f.set_events(None, "rows");
    f.set_count("rows", "2 2 3 sp-recur-doctor-gh-intake-skip\n");
    *f.covers_closed_out.borrow_mut() = "sp-4w1pp sp-recur-doctor-gh-intake-skip\n".into();
    f.landed.borrow_mut().insert("sp-4w1pp".into(), 0); // landed — the fix already shipped

    run(&f, false);
    let out = f.stdout_joined();
    assert!(out.contains("2 sp-recur-doctor-gh-intake-skip"));
    assert!(!out.contains("suppressed") && !out.contains("orphaned"));
}

#[test_id(tla6hr6)]
#[test]
fn closed_remedy_unknown_land_status_is_not_suppressed_and_warns() {
    let f = Fake::default();
    f.clean_clock();
    f.set_events(None, "rows");
    f.set_count("rows", "2 2 3 sp-recur-doctor-gh-intake-skip\n");
    *f.covers_closed_out.borrow_mut() = "sp-4w1pp sp-recur-doctor-gh-intake-skip\n".into();
    f.landed.borrow_mut().insert("sp-4w1pp".into(), 2);

    run(&f, false);
    assert!(f
        .stderr
        .borrow()
        .iter()
        .any(|l| l.contains("land status unknown")));
    let out = f.stdout_joined();
    assert!(out.contains("2 sp-recur-doctor-gh-intake-skip"));
}

// ============================================================================ --with-suppressed extras

#[test_id(tnmyy55)]
#[test]
fn with_suppressed_prints_handwritten_and_deliberate() {
    let f = Fake::default();
    f.clean_clock();
    f.set_events(None, "");
    f.set_count("", "");
    *f.handwritten_out.borrow_mut() =
        "hand-written (not ranked): sp-recur-x 1 beads (actor operator)\n".into();
    *f.deliberate_out.borrow_mut() =
        "deliberate, not ranked: sp-reopen-eject 2 beads (3 events)\n".into();

    run(&f, true);
    let out = f.stdout_joined();
    assert!(out.contains("hand-written (not ranked): sp-recur-x"));
    assert!(out.contains("deliberate, not ranked: sp-reopen-eject"));
}

#[test_id(tgp3vnf)]
#[test]
fn without_with_suppressed_extras_are_silent() {
    let f = Fake::default();
    f.clean_clock();
    f.set_events(None, "");
    f.set_count("", "");
    *f.handwritten_out.borrow_mut() =
        "hand-written (not ranked): sp-recur-x 1 beads (actor operator)\n".into();

    run(&f, false);
    assert!(!f.stdout_joined().contains("hand-written"));
}

#[test_id(t798nhg)]
#[test]
fn plain_class_with_no_remedy_is_unsuppressed() {
    let f = Fake::default();
    f.clean_clock();
    f.set_events(None, "rows");
    f.set_count("rows", "7 7 12 sp-reopen-unrecorded\n");
    run(&f, false);
    assert_eq!(
        f.stdout_joined(),
        "7 sp-reopen-unrecorded (7 victims, 12 detections)"
    );
}

/// sp-mve9i: a remedy is open or closed by its lifecycle row, never by bd's status (design
/// §3.4). A remedy still WORKING whose bd row someone closed by hand still suppresses its
/// class; one SUBMITTED whose bd row was reopened by hand is a closed remedy, checked for a
/// landing; a remedy with no lifecycle row is neither, and says so.
// covers: UC-ops-detection-remediation-14
#[test_id(tmql97g)]
#[test]
fn remedies_are_split_by_the_lifecycle_row_not_bd_status() {
    let f = Fake::default();
    f.clean_clock();
    f.set_events(None, "rows");
    f.set_count("rows", "4 6 sp-recur-suite-red\n");
    *f.remedies.borrow_mut() = r#"[{"id":"sp-w","status":"closed","labels":["covers:a"]},
        {"id":"sp-s","status":"open","labels":["covers:b"]},
        {"id":"sp-n","status":"open","labels":["covers:c"]}]"#
        .into();
    f.set_lc(&[("sp-w", "WORKING"), ("sp-s", "SUBMITTED")]);
    run(&f, false);
    let ids = |j: &str| -> Vec<String> {
        let v: Vec<serde_json::Value> = serde_json::from_str(j).unwrap_or_default();
        v.iter()
            .map(|r| r["id"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(ids(&f.covers_in.borrow()), vec!["sp-w"], "open remedies");
    assert_eq!(
        ids(&f.covers_closed_in.borrow()),
        vec!["sp-s"],
        "closed remedies"
    );
    assert!(
        f.stderr
            .borrow()
            .iter()
            .any(|l| l.contains("sp-n") && l.contains("no lifecycle row")),
        "{:?}",
        f.stderr.borrow()
    );
}

/// A remedy's row is asked for by id: a closed remedy's row is terminal, which no live read holds.
#[test_id(twn1cnn)]
#[test]
fn the_lifecycle_rows_asked_for_are_the_remedies_named_not_every_row() {
    let f = Fake::default();
    f.clean_clock();
    f.set_events(None, "rows");
    f.set_count("rows", "4 6 sp-recur-suite-red\n");
    *f.remedies.borrow_mut() = r#"[{"id":"sp-w","status":"open","labels":["covers:a"]},{"id":"sp-s","labels":["covers:b"]}]"#.into();
    f.set_lc(&[("sp-w", "WORKING"), ("sp-s", "LANDED")]);
    run(&f, false);
    assert_eq!(
        *f.lc_asked.borrow(),
        [["sp-w", "sp-s"].map(String::from).to_vec()]
    );
}

/// A lifecycle machine that cannot answer suppresses nothing and says why: no remedy is
/// split by a guess.
#[test_id(t28yvp4)]
#[test]
fn an_unreachable_lifecycle_machine_suppresses_nothing() {
    let f = Fake::default();
    f.clean_clock();
    f.set_events(None, "rows");
    f.set_count("rows", "4 6 sp-recur-suite-red\n");
    *f.remedies.borrow_mut() = r#"[{"id":"sp-w","status":"open","labels":["covers:a"]}]"#.into();
    *f.lc.borrow_mut() = Err("spira-lc list exited 2".into());
    run(&f, false);
    assert_eq!(f.covers_in.borrow().trim(), "[]");
    assert!(
        f.stderr
            .borrow()
            .iter()
            .any(|l| l.contains("lifecycle") && l.contains("not suppressing")),
        "{:?}",
        f.stderr.borrow()
    );
}

/// The remedy's `covers:` label, read through the real pipeline, decides which class is hidden.
fn remedy_census(state: &str, label: &str, with_suppressed: bool, landed: Option<i32>) -> Fake {
    let f = Fake::default();
    f.real_pipeline.set(true);
    f.clean_clock();
    f.set_events(
        None,
        "| recurred | suite-red | b1 | 1000 |\n| recurred | suite-red | b2 | 9000 |\n",
    );
    *f.remedies.borrow_mut() =
        format!(r#"[{{"id":"sp-rem","closed_at":"2027-01-10T00:00:00Z","labels":["{label}"]}}]"#);
    f.set_lc(&[("sp-rem", state)]);
    if let Some(l) = landed {
        f.landed.borrow_mut().insert("sp-rem".into(), l);
        f.branches.borrow_mut().push("sp-rem".into());
    }
    run(&f, with_suppressed);
    f
}

// covers: UC-ops-detection-remediation-14
#[test_id(tlqwqmd)]
#[test]
fn a_remedy_a_builder_still_holds_hides_the_class_it_covers_in_every_working_state() {
    for state in ["READY", "WORKING", "REWORK"] {
        let f = remedy_census(state, "covers:sp-recur-suite-red", false, None);
        assert!(
            f.stdout_joined().is_empty(),
            "{state}: {}",
            f.stdout_joined()
        );
    }
}

// covers: UC-ops-detection-remediation-14
#[test_id(tcjfhnu)]
#[test]
fn a_remedy_covering_an_unrelated_class_leaves_the_class_ranked() {
    let f = remedy_census("WORKING", "covers:sp-recur-something-else", false, None);
    assert_eq!(
        f.stdout_joined(),
        "2 sp-recur-suite-red (2 victims, 2 detections)"
    );
}

// covers: UC-ops-detection-remediation-14
#[test_id(t7vosi0)]
#[test]
fn with_suppressed_annotates_the_covered_class_instead_of_hiding_it() {
    let f = remedy_census("WORKING", "covers:sp-recur-suite-red", true, None);
    assert_eq!(
        f.stdout_joined(),
        "2 sp-recur-suite-red (2 victims, 2 detections) [suppressed]"
    );
}

// covers: UC-ops-detection-remediation-14
#[test_id(tm3gqaq)]
#[test]
fn a_submitted_remedy_keeps_suppressing_until_the_lifecycle_record_says_landed() {
    let f = remedy_census("SUBMITTED", "covers:sp-recur-suite-red", false, Some(1));
    assert!(f.stdout_joined().is_empty(), "{}", f.stdout_joined());
    let f = remedy_census("LANDED", "covers:sp-recur-suite-red", false, Some(0));
    assert_eq!(
        f.stdout_joined(),
        "2 sp-recur-suite-red (2 victims, 2 detections)"
    );
}

// covers: UC-ops-detection-remediation-13
#[test_id(t5dx0o3)]
#[test]
fn with_a_watermark_a_stale_class_ranks_last_with_zero_since_and_its_all_time_count() {
    let f = Fake::default();
    f.real_pipeline.set(true);
    f.clean_clock();
    f.set("SPIRA_RUN", "run");
    f.files
        .borrow_mut()
        .insert(PathBuf::from("run/census.watermark"), "5000".into());
    let old = "| recurred | old | a | 1000 |\n| recurred | old | b | 2000 |\n| recurred | old | c | 3000 |\n";
    f.set_events(None, &format!("{old}| recurred | live | d | 6000 |\n"));
    f.set_events(Some(5000), "| recurred | live | d | 6000 |\n");
    assert_eq!(run(&f, false), 0);
    assert_eq!(
        f.stdout_joined(),
        "1 sp-recur-live (1 victims, 1 detections, 1 all-time)\n0 sp-recur-old (0 victims, 0 detections, 3 all-time)"
    );
    assert!(f.stderr.borrow().is_empty(), "{:?}", f.stderr.borrow());
}

// ============================================================================ pipeline

mod pipeline_tests {
    use crate::pipeline::*;

    const HDR: &str = "+---+\n| event_type | new_value | issue_id | ts |\n+---+\n";

    #[test_id(tae8m9n)]
    #[test]
    fn cluster_collapses_a_burst_and_keeps_victims() {
        let rows = format!("{HDR}| requeued | x | a | 100 |\n| requeued | x | b | 150 |\n| requeued | x | a | 1000 |\n| bogus | x | a | 1 |\n(3 rows)\n");
        assert_eq!(cluster(&rows, 300), "2 2 3 sp-requeue-x\n");
        assert_eq!(cluster(&rows, 10), "3 2 3 sp-requeue-x\n");
        assert_eq!(cluster("", 300), "");
    }

    // covers: UC-ops-detection-remediation-11
    #[test_id(t0ccfmr)]
    #[test]
    fn cluster_ranks_and_names_classes() {
        let rows = "| reclaimed | | a | 1 |\n| reopened | r | a | 1 |\n| reopen | r | b | 9999 |\n| lapsed | | a | 1 |\n";
        assert_eq!(
            cluster(rows, 300),
            "2 2 2 sp-reopen-r\n1 1 1 sp-lapsed-unrecorded\n1 1 1 sp-reclaim\n"
        );
    }

    // covers: UC-ops-detection-remediation-13
    #[test_id(t591owv)]
    #[test]
    fn merge_ranks_by_since_counts_and_survives_malformed_input() {
        assert_eq!(
            cluster_merge("5 5 9 a\n1 1 1 b\n", "1 1 2 b\n"),
            "1 b (1 victims, 2 detections, 1 all-time)\n0 a (0 victims, 0 detections, 5 all-time)\n"
        );
        assert_eq!(cluster_merge("junk\n", ""), "");
    }

    // covers: UC-ops-detection-remediation-14
    #[test_id(tmj8bw4)]
    #[test]
    fn covers_resolves_aliases_and_ignores_garbage() {
        let j = r#"[{"labels":["spira","covers:old"]},{"labels":["covers:c"]},{"labels":null}]"#;
        assert_eq!(covers(j, "old new\nbad line here\n"), "new\nc\n");
        assert_eq!(covers("not json", ""), "");
        assert_eq!(covers(r#"{"labels":["covers:one"]}"#, ""), "one\n");
    }

    // covers: UC-ops-detection-remediation-14
    #[test_id(td9a3os)]
    #[test]
    fn covers_closed_applies_the_window() {
        let now = 1_800_000_000;
        let j = r#"[{"id":"r1","closed_at":"2027-01-10T00:00:00Z","labels":["covers:x"]},
                    {"id":"r2","closed_at":"2026-11-01T00:00:00Z","labels":["covers:x"]},
                    {"id":"r3","closed_at":"2027-01-10T00:00:00.123+00:00","labels":["covers:y"]},
                    {"id":"","labels":["covers:x"]},
                    {"id":"r4","closed_at":"garbage","labels":["covers:z"]}]"#;
        assert_eq!(covers_closed(j, "", 30, now), "r1 x\nr3 y\nr4 z\n");
    }

    #[test_id(tfhu6t3)]
    #[test]
    fn handwritten_and_deliberate_rank_and_skip_zero() {
        let hw = "| requeued | c | bot | 2 | 3 |\n| requeued | d | bot | 5 | 5 |\n| requeued | e | bot | 0 | 1 |\n";
        assert_eq!(
            handwritten(hw),
            "hand-written (not ranked): sp-requeue-d 5 beads (actor bot)\nhand-written (not ranked): sp-requeue-c 2 beads (actor bot)\n"
        );
        let del = "| reopen | k | 1 | 4 |\n| reopen | j | 3 | 3 |\n";
        assert_eq!(
            deliberate(del),
            "deliberate, not ranked: sp-reopen-j 3 beads (3 events)\ndeliberate, not ranked: sp-reopen-k 1 beads (4 events)\n"
        );
    }

    // covers: UC-ops-detection-remediation-11
    #[test_id(tu36r0d)]
    #[test]
    fn each_event_type_maps_to_its_cause_suffixed_class() {
        let rows = "| requeued | prod-dirty | a | 1 |\n| recurred | suite-red | a | 1 |\n| reclaimed | timeout | a | 1 |\n| reclaimed |  | a | 1 |\n| lapsed | cause-x | a | 1 |\n| reopen | rebase-conflict | a | 1 |\n| mystery | x | a | 1 |\n| recurred | x | a |\n";
        let out = cluster(rows, 300);
        let mut got: Vec<&str> = out
            .lines()
            .map(|l| l.splitn(4, ' ').nth(3).unwrap())
            .collect();
        got.sort();
        assert_eq!(
            got,
            [
                "sp-lapsed-cause-x",
                "sp-reclaim",
                "sp-reclaim-timeout",
                "sp-recur-suite-red",
                "sp-reopen-rebase-conflict",
                "sp-requeue-prod-dirty"
            ],
            "a bare reclaim has no suffix; an unknown event type and a short row are dropped"
        );
    }

    // covers: UC-ops-detection-remediation-11
    #[test_id(tg7tsf9)]
    #[test]
    fn a_null_cause_counts_under_unrecorded_and_shifts_no_column() {
        let rows = format!("{HDR}| reopened |  | a | 100 |\n| reopened |  | b | 9000 |\n| requeued |  | c | 100 |\n");
        assert_eq!(
            cluster(&rows, 300),
            "2 2 2 sp-reopen-unrecorded\n1 1 1 sp-requeue-unrecorded\n"
        );
    }

    // covers: UC-ops-detection-remediation-11
    #[test_id(toxr491)]
    #[test]
    fn a_requeue_and_a_reopen_of_one_class_stay_two_classes_the_sql_does_the_folding() {
        let rows =
            "| requeued | merge-conflict | a | 100 |\n| reopen | rebase-conflict | b | 100 |\n";
        assert_eq!(
            cluster(rows, 300),
            "1 1 1 sp-reopen-rebase-conflict\n1 1 1 sp-requeue-merge-conflict\n"
        );
    }

    // covers: UC-ops-detection-remediation-11
    #[test_id(tsvj5mz)]
    #[test]
    fn classes_rank_by_causal_events_then_distinct_beads_then_detections() {
        let rows = "| recurred | few-beads | a | 1000 |\n| recurred | few-beads | b | 2000 |\n| recurred | few-beads | c | 3000 |\n| recurred | one-sweep | d | 1000 |\n| recurred | one-sweep | e | 1010 |\n| recurred | one-sweep | f | 1020 |\n| recurred | one-sweep | g | 1030 |\n| recurred | one-sweep | h | 1040 |\n";
        assert_eq!(
            cluster(rows, 300),
            "3 3 3 sp-recur-few-beads\n1 5 5 sp-recur-one-sweep\n"
        );
    }

    // covers: UC-ops-detection-remediation-11
    #[test_id(tweaxl9)]
    #[test]
    fn an_empty_store_gives_empty_output() {
        assert_eq!(cluster("", 300), "");
        assert_eq!(cluster(HDR, 300), "");
    }
}
