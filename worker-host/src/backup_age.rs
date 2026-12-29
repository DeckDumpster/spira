//! `watch.backup_age.observe`: each configured store's `lc-backup.<db>.ok` stamp, and the weekly
//! restore drill's, under the run directory, measured against their limits.

use deciders::watch_backup_age::{Db, Snapshot, DRILL_STALE_S};
use spira_config::process::{cfg, cfg_parse};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub url: String,
    pub db: String,
    pub max_age_s: u64,
    /// The control store's path; non-empty when this box runs one, so its drill is watched too.
    pub lc_store_path: String,
    pub run: String,
}

impl Config {
    pub fn pinned() -> Result<Config, String> {
        Ok(Config {
            url: cfg("SPIRA_LC_BACKUP_URL")?,
            db: cfg("SPIRA_LC_BACKUP_DB")?,
            max_age_s: cfg_parse("SPIRA_LC_BACKUP_MAX_AGE")?,
            lc_store_path: cfg("SPIRA_LC_STORE_PATH")?,
            run: cfg("SPIRA_RUN")?,
        })
    }
}

/// The name `lc-backup.sh` stamps the test registry's copy under.
const REGISTRY: &str = "test-registry";

/// The stamp's first field, an epoch, against `now_s`.
pub fn measure_db(stamp: Option<&str>, now_s: u64, max_age_s: u64) -> Db {
    let Some(text) = stamp else { return Db::Never };
    match text
        .split_whitespace()
        .next()
        .filter(|t| t.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|t| t.parse::<u64>().ok())
    {
        None => Db::Unreadable,
        Some(t) if now_s.saturating_sub(t) > max_age_s => Db::Stale { age: now_s - t },
        Some(t) => Db::Ok {
            age: now_s.saturating_sub(t),
        },
    }
}

/// `lc-backup/<db>/drill.ok`, the epoch a drill last passed (kept across a failed drill, which
/// truncates `drill.verdict`), against `now_s`.
pub fn measure_drill(stamp: Option<&str>, now_s: u64) -> Db {
    measure_db(stamp, now_s, DRILL_STALE_S)
}

pub fn observe() -> Result<String, String> {
    let now_s = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    serde_json::to_string(&observe_at(&Config::pinned()?, now_s)).map_err(|e| e.to_string())
}

/// What the stamps under `cfg.run` say at `now_s`.
pub fn observe_at(cfg: &Config, now_s: u64) -> Snapshot {
    let dbs: Vec<&str> = cfg.db.split_whitespace().collect();
    if cfg.url.is_empty() {
        return Snapshot::NoDestination;
    }
    if dbs.is_empty() {
        return Snapshot::NoDatabase;
    }
    let read = |rel: String| std::fs::read_to_string(std::path::Path::new(&cfg.run).join(rel)).ok();
    let backups = dbs.iter().copied().chain([REGISTRY]).map(|db| {
        (
            db.to_string(),
            measure_db(
                read(format!("lc-backup.{db}.ok")).as_deref(),
                now_s,
                cfg.max_age_s,
            ),
        )
    });
    let drills = dbs.iter().map(|db| {
        (
            format!("drill:{db}"),
            measure_drill(read(format!("lc-backup/{db}/drill.ok")).as_deref(), now_s),
        )
    });
    let control = (!cfg.lc_store_path.is_empty()).then(|| {
        (
            "drill:control".to_string(),
            measure_drill(read("lc-backup/control/drill.ok".into()).as_deref(), now_s),
        )
    });
    Snapshot::Dbs(backups.chain(drills).chain(control).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tabu48w)]
    #[test]
    fn a_missing_stamp_is_never_and_a_non_numeric_one_is_unreadable() {
        assert_eq!(measure_db(None, 5000, 1000), Db::Never);
        assert_eq!(measure_db(Some("soon\n"), 5000, 1000), Db::Unreadable);
        assert_eq!(measure_db(Some("12x"), 5000, 1000), Db::Unreadable);
        assert_eq!(measure_db(Some(""), 5000, 1000), Db::Unreadable);
    }

    #[test_id(t5u82ah)]
    #[test]
    fn a_stamp_is_stale_only_strictly_past_the_limit() {
        assert_eq!(measure_db(Some("4000"), 5000, 1000), Db::Ok { age: 1000 });
        assert_eq!(
            measure_db(Some("3999"), 5000, 1000),
            Db::Stale { age: 1001 }
        );
    }

    #[test_id(tf2xe0m)]
    #[test]
    fn only_the_first_field_of_a_stamp_is_the_epoch_and_a_future_stamp_is_age_zero() {
        assert_eq!(
            measure_db(Some("4500 uploaded ok"), 5000, 1000),
            Db::Ok { age: 500 }
        );
        assert_eq!(measure_db(Some("6000"), 5000, 1000), Db::Ok { age: 0 });
    }

    #[test_id(tojoj41)]
    #[test]
    fn a_drill_stamp_goes_stale_after_eight_days_not_the_backup_limit() {
        let now = 10 * 86_400;
        assert_eq!(
            measure_drill(Some(&(now - DRILL_STALE_S).to_string()), now),
            Db::Ok { age: DRILL_STALE_S }
        );
        assert_eq!(
            measure_drill(Some(&(now - DRILL_STALE_S - 1).to_string()), now),
            Db::Stale {
                age: DRILL_STALE_S + 1
            }
        );
        assert_eq!(measure_drill(None, now), Db::Never);
    }
}
