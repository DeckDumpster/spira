//! `spira-lc admin-backup-times`: tells the metrics store what lc-backup's stamp files say.

use std::path::Path;
use std::time::SystemTime;

use spira_otel::metrics::{MetricsSink, Series};

use crate::REFUSED;

const USAGE: &str = "usage: spira-lc admin-backup-times [--backup <store> <stamp>]... [--drill <store> <drill.ok>]... [--max-age <secs>]";
const BACKUP_OK_AT: &str = "spira_backup_ok_at";
const DRILL_OK_AT: &str = "spira_restore_drill_ok_at";
const MAX_AGE: &str = "spira_backup_max_age_seconds";

/// The stamp's own time, or `0` when it is absent or unreadable: a store never backed up is told.
fn stamp_time(file: &str) -> f64 {
    std::fs::read_to_string(Path::new(file))
        .ok()
        .and_then(|t| t.split_whitespace().next()?.parse::<u64>().ok())
        .unwrap_or(0) as f64
}

/// One series per argument, all sampled at `at`, so one call is one newest push.
fn series(args: &[String], at: SystemTime) -> Result<Vec<Series>, String> {
    let mut out = Vec::new();
    let mut words = args.iter();
    let mut sample = |name: &str, value: f64, store: Option<&String>| {
        out.push(Series {
            name: name.into(),
            value,
            labels: store
                .map(|s| ("store".to_string(), s.clone()))
                .into_iter()
                .collect(),
            at,
        })
    };
    while let Some(flag) = words.next() {
        let name = match flag.as_str() {
            "--backup" => BACKUP_OK_AT,
            "--drill" => DRILL_OK_AT,
            "--max-age" => {
                let secs = words.next().and_then(|v| v.parse::<u64>().ok());
                sample(MAX_AGE, secs.ok_or(USAGE)? as f64, None);
                continue;
            }
            _ => return Err(USAGE.into()),
        };
        let (store, file) = (words.next(), words.next());
        sample(name, stamp_time(file.ok_or(USAGE)?), store);
    }
    Ok(out)
}

/// Exit 0 when pushed or no endpoint is configured; the caller keeps its own exit code either way.
pub fn run(args: &[String]) -> (i32, String) {
    let series = match series(args, SystemTime::now()) {
        Ok(s) => s,
        Err(usage) => return (REFUSED, usage),
    };
    let endpoint = match spira_config::process::cfg("SPIRA_METRICS_ENDPOINT") {
        Ok(e) if !e.trim().is_empty() => e,
        Ok(_) => return (0, String::new()),
        Err(e) => {
            return (
                1,
                format!("admin-backup-times: SPIRA_METRICS_ENDPOINT does not resolve: {e}"),
            )
        }
    };
    match MetricsSink::for_component(Some(&endpoint), "lc-backup").try_push_series(&series) {
        Ok(()) => (0, String::new()),
        Err(e) => (1, format!("admin-backup-times: the push failed: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tjwl61d)]
    #[test]
    fn a_stamp_that_is_absent_or_unreadable_is_told_as_zero_and_a_flag_without_its_file_refused() {
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let told = series(
            &args(&["--backup", "beads", "no/such/file", "--max-age", "7"]),
            SystemTime::UNIX_EPOCH,
        )
        .unwrap();
        let told: Vec<_> = told.iter().map(|s| (s.name.as_str(), s.value)).collect();
        assert_eq!(told, [(BACKUP_OK_AT, 0.0), (MAX_AGE, 7.0)]);
        for bad in [&["--backup", "beads"][..], &["--max-age", "x"], &["beads"]] {
            assert!(
                series(&args(bad), SystemTime::UNIX_EPOCH).is_err(),
                "{bad:?}"
            );
        }
    }
}
