//! `watch.off_box.observe`: the ship directory's `shipped` marker and its time, the last revlog
//! drain's error and the oldest staged snapshot.

use std::path::Path;

use deciders::watch_off_box::{Shipped, DIR_KEY, URL_KEY};
use spira_config::process::cfg;
use state_store_sqlite::durability::revlog::{REVLOG, SNAPSHOT};
use state_store_sqlite::durability::ship;
use tasks_sweeps::lc_ship::{LastDrain, LAST_DRAIN};

fn mtime_ms(path: &Path) -> Result<u64, String> {
    let t = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .map_err(|e| format!("{}: {e}", path.display()))?;
    t.duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// What `dir` says; `Err` when it cannot be read.
pub fn observe_dir(url: &str, dir: &Path) -> Result<Shipped, String> {
    if url.is_empty() {
        return Ok(Shipped::NoDestination);
    }
    let marker = dir.join("shipped");
    let text =
        std::fs::read_to_string(&marker).map_err(|e| format!("{}: {e}", marker.display()))?;
    let shipped = text
        .trim()
        .parse::<u64>()
        .map_err(|_| format!("{}: not a revision: {:?}", marker.display(), text.trim()))?;
    let shipped_at_ms = mtime_ms(&marker)?;
    let last = dir.join(LAST_DRAIN);
    let last_error = match std::fs::read_to_string(&last) {
        Ok(t) => {
            let drain = serde_json::from_str::<LastDrain>(&t)
                .map_err(|e| format!("{}: {e}", last.display()))?;
            drain.error.filter(|_| drain.kind == REVLOG)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("{}: {e}", last.display())),
    };
    let staged = dir.join("queue").join(SNAPSHOT);
    let oldest_snapshot_ms = ship::names(&runtime::ports::RealFs, &staged)?
        .iter()
        .filter_map(|n| mtime_ms(&staged.join(n)).ok())
        .min();
    Ok(Shipped::Seen {
        shipped,
        shipped_at_ms,
        last_error,
        oldest_snapshot_ms,
    })
}

pub fn observe(run: &Path) -> Result<String, String> {
    let dir = ship::dir_at(Some(cfg(DIR_KEY)?), run);
    let seen = observe_dir(&cfg(URL_KEY)?, &dir)?;
    serde_json::to_string(&seen).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t3vey4s)]
    #[test]
    fn the_deciders_copy_of_the_shippers_cycle_is_the_shippers_own() {
        for (max_age, ship_s) in [(0, 0), (60, 30), (3_600, 30), (3_600, 1_200), (u64::MAX, 7)] {
            let stage_s = ship::stage_every_ms(ship_s, max_age) / 1_000;
            let theirs = tasks_sweeps::lc_ship::PUT_DEADLINE
                .as_secs()
                .saturating_add(stage_s)
                .saturating_add(ship_s.saturating_mul(2));
            assert_eq!(
                deciders::watch_off_box::cycle_s(max_age, ship_s),
                theirs,
                "{max_age} {ship_s}"
            );
        }
        assert_eq!(
            deciders::watch_off_box::PUT_DEADLINE_S,
            tasks_sweeps::lc_ship::PUT_DEADLINE.as_secs()
        );
    }

    #[test_id(tqtjyq3)]
    #[test]
    fn the_ship_directory_is_read_and_a_missing_or_unreadable_marker_is_an_error() {
        let dir = testkit::TempDir::new("off-box-dir");
        assert_eq!(observe_dir("", dir.path()), Ok(Shipped::NoDestination));
        let missing = observe_dir("s3://b", dir.path()).unwrap_err();
        assert!(missing.contains("shipped"), "{missing}");
        std::fs::write(dir.path().join("shipped"), "x\n").unwrap();
        let unparsable = observe_dir("s3://b", dir.path()).unwrap_err();
        assert!(unparsable.contains("not a revision"), "{unparsable}");
        std::fs::write(dir.path().join("shipped"), "7\n").unwrap();
        std::fs::write(
            dir.path().join(LAST_DRAIN),
            r#"{"kind":"revlog","error":"403"}"#,
        )
        .unwrap();
        let Ok(Shipped::Seen {
            shipped,
            last_error,
            oldest_snapshot_ms,
            ..
        }) = observe_dir("s3://b", dir.path())
        else {
            panic!("a readable directory is seen");
        };
        assert_eq!(
            (shipped, last_error.as_deref(), oldest_snapshot_ms),
            (7, Some("403"), None)
        );
        std::fs::write(
            dir.path().join(LAST_DRAIN),
            r#"{"kind":"snapshot","error":"403"}"#,
        )
        .unwrap();
        let Ok(Shipped::Seen { last_error, .. }) = observe_dir("s3://b", dir.path()) else {
            panic!("a readable directory is seen");
        };
        assert_eq!(
            last_error, None,
            "a snapshot drain's error is not a run upload's"
        );
    }
}
