//! The backlog count and the `backlog` time-series family it is recorded in.

use std::path::{Path, PathBuf};

fn family_path(root: &Path, family: &str) -> PathBuf {
    tsd::family_path(root, family)
}

/// How many of `ids` are still in the backlog: a lifecycle row that is not terminal
/// (sp-mve9i: a bead's state is spira-lc's, never bd's `status`). A bead with no row can
/// never be worked, so it is not backlog.
pub fn backlog_of(
    ids: &[String],
    lc: &std::collections::HashMap<String, spira_store::lc_state::Row>,
) -> u64 {
    ids.iter()
        .filter(|id| lc.get(*id).is_some_and(|r| !r.terminal()))
        .count() as u64
}

/// The `backlog` family as (stamp, count), oldest first; no file is no samples.
fn backlog_series(root: &Path) -> Result<Vec<(u64, f64)>, String> {
    let rows = match (tsd::query::Source { reader: None, root }).rows("backlog", 0) {
        Ok(rows) => rows,
        Err(f) if f.code == tsd::query::ERR_NO_FAMILY => return Ok(vec![]),
        Err(f) => return Err(f.message),
    };
    let mut series: Vec<(u64, f64)> = rows
        .iter()
        .filter_map(|r| Some((tsd::query::ts_of(r)?, tsd::query::num(r, "count")?)))
        .collect();
    series.sort_by_key(|(at, _)| *at);
    Ok(series)
}

/// Records the backlog count when it differs from the last sample, or when that sample is
/// `keep_secs` old or older, so a count that holds still is kept in the family without a sample
/// a pass. Whether a sample was written.
pub fn record_backlog_in_process(
    root: &Path,
    now: u64,
    count: u64,
    keep_secs: u64,
) -> Result<bool, String> {
    let last = backlog_series(root)?
        .into_iter()
        .rfind(|(at, _)| *at <= now);
    if last.is_some_and(|(at, was)| was == count as f64 && now - at < keep_secs) {
        return Ok(false);
    }
    append_backlog_sample_in_process(root, now, count).map(|()| true)
}

/// Appends one sample through the library `tsd-write` itself calls, stamped `now`.
pub fn append_backlog_sample_in_process(root: &Path, now: u64, count: u64) -> Result<(), String> {
    let field = tsd::parse_field(&format!("count={count}"))?;
    let line = tsd::build_row(
        &tsd::iso_utc(now),
        &tsd::default_host(),
        "backlog",
        &[field],
    )?;
    tsd::append_line(&family_path(root, "backlog"), &line)
}

#[cfg(test)]
mod backlog_tests {
    use super::*;
    use spira_store::lc_state::Row;

    /// sp-mve9i: the backlog is the beads whose lifecycle row is not terminal.
    #[test_id(tb0atxu)]
    #[test]
    fn the_backlog_is_the_non_terminal_lifecycle_rows() {
        let lc = ["READY", "WORKING", "SUBMITTED", "LANDED", "DROPPED"]
            .iter()
            .enumerate()
            .map(|(i, st)| {
                (
                    format!("sp-{i}"),
                    Row {
                        bead_id: format!("sp-{i}"),
                        state: st.to_string(),
                        ..Default::default()
                    },
                )
            })
            .collect();
        let ids: Vec<String> = (0..6).map(|i| format!("sp-{i}")).collect();
        assert_eq!(backlog_of(&ids, &lc), 3);
    }
}

#[cfg(test)]
mod backlog_sample_tests {
    use super::*;

    #[test_id(t7cqm1z)]
    #[test]
    fn a_backlog_sample_lands_in_the_family_and_is_read_back() {
        let t = testkit::TempDir::new("flow-backlog-sample");
        append_backlog_sample_in_process(t.path(), 1_000_000, 12).unwrap();
        append_backlog_sample_in_process(t.path(), 1_000_060, 4).unwrap();
        assert_eq!(
            backlog_series(t.path()).unwrap(),
            [(1_000_000, 12.0), (1_000_060, 4.0)]
        );
    }

    fn family(samples: &[(u64, u64)]) -> testkit::TempDir {
        let t = testkit::TempDir::new("flow-backlog-series");
        for (at, count) in samples {
            append_backlog_sample_in_process(t.path(), *at, *count).unwrap();
        }
        t
    }

    const DAY: u64 = 86_400;

    #[test_id(tpzowey)]
    #[test]
    fn a_count_that_holds_still_is_recorded_once_and_again_only_when_the_sample_is_old() {
        let t = family(&[]);
        let wrote: Vec<bool> = (0..1_000u64)
            .map(|i| record_backlog_in_process(t.path(), DAY + i * 5, 33, DAY / 2).unwrap())
            .collect();
        assert_eq!(
            wrote.iter().filter(|w| **w).count(),
            1,
            "a thousand passes five seconds apart at one count"
        );
        assert!(wrote[0]);
        assert!(
            record_backlog_in_process(t.path(), DAY + 5_001, 34, DAY / 2).unwrap(),
            "a changed count is recorded"
        );
        assert!(!record_backlog_in_process(t.path(), DAY + 5_002, 34, DAY / 2).unwrap());
        assert!(
            record_backlog_in_process(t.path(), DAY + 5_001 + DAY / 2, 34, DAY / 2).unwrap(),
            "a sample half a window old is renewed"
        );
    }
}
