//! The run directory's reservations and stops ride the control store off the machine: lc-serve
//! mirrors them into it, `admin-restore` marks the store it builds, and the first lc-serve to
//! open a marked store puts them back before it answers anyone.

use std::path::Path;
use std::sync::Arc;

use serde_json::json;
use spira_config::carried_stops::{self as carried, Carried};
use state_store::{
    Backend, Config, Contract, MonotonicClock, Object, Ports, Request, Txn, WATCH_PAGE,
};
use state_store_sqlite::{Options, SqliteBackend};

const RECORD_KEY: &str = "stops/record";
const RESTORED_KEY: &str = "stops/restore-pending";

fn request(what: &str, head: u64) -> Request {
    let ms = crate::serve::wall_ms();
    Request::new(&format!("stops/{what}/{head}/{ms}"), "spira-lc", "lc.stops")
}

fn write<B: Backend>(c: &Contract<B>, what: &str, txn: &Txn) -> Result<(), String> {
    let head = c.backend().head().map_err(|e| e.to_string())?;
    c.txn(txn, &request(what, head))
        .map(|_| ())
        .map_err(|e| e.to_string())
}

fn read<B: Backend>(c: &Contract<B>, key: &str) -> Result<Option<serde_json::Value>, String> {
    Ok(c.get(key)
        .map_err(|e| format!("{key}: {e}"))?
        .map(|i| i.value.data))
}

/// What the store carries; an error says why it cannot be told what was stopped.
fn carried_in<B: Backend>(c: &Contract<B>) -> Result<Carried, String> {
    let value = read(c, RECORD_KEY)?.ok_or(
        "the backup carries no record of what was reserved or stopped (it was made before backups carried one)",
    )?;
    serde_json::from_value(value)
        .map_err(|e| format!("the backup's record of what was stopped cannot be read: {e}"))
}

/// Marks the freshly restored store at `db` and says what it carries.
pub fn mark_restored(db: &Path) -> Result<String, String> {
    let said = {
        let backend = SqliteBackend::open(db, Options::offline()).map_err(|e| e.to_string())?;
        let clock = Arc::new(MonotonicClock::new());
        let ports = Ports {
            mono: clock.clone(),
            wall: clock,
            watch_slice: None,
            watch_page: WATCH_PAGE,
        };
        let cfg = Config { min_lock_ttl_ms: 0 };
        let c = Contract::open(backend, ports, cfg).map_err(|e| e.to_string())?;
        write(
            &c,
            "mark",
            &Txn::new().put(RESTORED_KEY, Object::new(json!({}))),
        )?;
        match carried_in(&c) {
            Ok(r) if r.damaged.is_empty() => {
                let mut lines = vec![
                    "stop records, put back when lc-serve first serves this store:".to_string(),
                ];
                lines.extend(carried::describe(&r));
                if lines.len() == 1 {
                    lines.push("none: nothing was reserved or stopped".into());
                }
                lines.join("\n  ")
            }
            Ok(r) => format!(
                "stop records: some cannot be read, so the restored Spira will start nothing:\n  {}",
                carried::describe(&r).join("\n  ")
            ),
            Err(e) => format!("stop records: {e}; the restored Spira will start nothing"),
        }
    };
    let _ = std::fs::remove_file(format!("{}.lock", db.display()));
    Ok(said)
}

/// Puts back what a restored store carries under the run directory, or refuses there. Returns
/// nothing to do on a store that was not restored. An error means lc-serve must not serve.
pub fn apply_pending<B: Backend>(
    c: &Contract<B>,
    run: Result<&Path, String>,
    now: u64,
    log: &mut dyn FnMut(String),
) -> Result<(), String> {
    if read(c, RESTORED_KEY)?.is_none() {
        return Ok(());
    }
    let run = run.map_err(|e| format!("a restored store needs a run directory: {e}"))?;
    let why = match carried_in(c) {
        Ok(r) => {
            carried::apply(run, &r, now)?;
            for line in carried::describe(&r) {
                log(format!("restore: {line}"));
            }
            (!r.damaged.is_empty())
                .then(|| format!("restore: {} stop record(s) cannot be read", r.damaged.len()))
        }
        Err(e) => Some(format!("restore: {e}")),
    };
    if let Some(why) = why {
        carried::refuse(
            run,
            &why,
            &crate::sections::rfc3339(now.saturating_mul(1_000)),
        )?;
        log(format!(
            "{why}; nothing starts until: world start --without-restored-stops WHY"
        ));
    }
    write(c, "applied", &Txn::new().delete(RESTORED_KEY))
}

/// Keeps the store's copy of the run directory's stops current.
#[derive(Default)]
pub struct Mirror {
    last: Option<Carried>,
}

impl Mirror {
    /// Writes the record when it has changed. Nothing while a restore stands refused: this
    /// directory does not hold what the backup did.
    pub fn tick<B: Backend>(&mut self, c: &Contract<B>, run: &Path) -> Result<(), String> {
        if carried::refusal(run)?.is_some() {
            return Ok(());
        }
        let now = carried::capture(run)?;
        if self.last.as_ref() == Some(&now) {
            return Ok(());
        }
        let mut record = now.clone();
        carried::attribute(run, &mut record);
        let value = serde_json::to_value(&record).map_err(|e| e.to_string())?;
        if read(c, RECORD_KEY)?.as_ref() != Some(&value) {
            write(c, "record", &Txn::new().put(RECORD_KEY, Object::new(value)))?;
        }
        self.last = Some(now);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::durability::tests::{s, PUT_DEADLINE};
    use runtime::ports::VirtualClock;
    use spira_config::scoped_stop;
    use state_store::conformance as suite;
    use state_store_sqlite::durability::put::{Dest, Put, Uploader};
    use state_store_sqlite::durability::ship::{ShipConfig, Shipper};
    use testkit::TempDir;

    fn open(db: &Path) -> Contract<SqliteBackend> {
        let options = Options {
            max_read_ms: testkit::LOADED_HOST_MAX_READ_MS,
            ..Options::default()
        };
        suite::open(
            SqliteBackend::open(db, options).unwrap(),
            &VirtualClock::new(1_000),
        )
    }

    /// Ships a store that mirrored `run` (none: a store from before the mirror), restores it
    /// from what was shipped, and puts its stops under `into`. Returns what was said.
    fn backup_and_restore(d: &Path, run: Option<&Path>, into: &Path) -> String {
        let c = open(&d.join("live.db"));
        let put: Arc<dyn Put> = Arc::new(Uploader {
            dest: Dest::File(d.join("off")),
            creds: None,
            deadline: PUT_DEADLINE,
        });
        let cfg = ShipConfig {
            dir: d.join("lc-ship"),
            max_mains: 100,
            snapshot_every_ms: u64::MAX,
            stage_every_ms: 0,
        };
        let clock = Arc::new(VirtualClock::new(1_000));
        let mut sh = Shipper::open(c.backend().clone(), cfg, put, clock).unwrap();
        sh.snapshotter().step().unwrap();
        sh.tick().unwrap();
        write(
            &c,
            "other",
            &Txn::new().put("lifecycle/sp-0", Object::new(json!(0))),
        )
        .unwrap();
        if let Some(run) = run {
            Mirror::default().tick(&c, run).unwrap();
        }
        sh.tick().unwrap();

        let out = d.join("restored.db");
        let (from, to) = (sh.dir().join("sent"), out.display().to_string());
        let (rc, mut said) = crate::restore::admin_restore(&s(&[
            "--from",
            &from.display().to_string(),
            "--out",
            &to,
        ]));
        assert_eq!(rc, 0, "{said}");
        let restored = open(&out);
        apply_pending(&restored, Ok(into), 2_000, &mut |l| {
            said.push('\n');
            said.push_str(&l);
        })
        .unwrap();
        assert!(read(&restored, RESTORED_KEY).unwrap().is_none());
        said
    }

    fn file(run: &Path, name: &str, body: &str) {
        let path = run.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    #[test_id(t7xitr9)]
    #[test]
    fn a_restore_into_an_empty_run_directory_moves_nothing_reserved_or_stopped() {
        let d = TempDir::new("restored-stops");
        let (run, into) = (d.path().join("run"), d.path().join("new-run"));
        let lanes = scoped_stop::parse_lanes("claims,rounds,publish,land").unwrap();
        scoped_stop::reserve(&run, "sp-held", "ryan", "by hand", "", 5).unwrap();
        scoped_stop::reserve(&run, "sp-lifted", "ryan", "by hand", "", 5).unwrap();
        scoped_stop::unreserve(&run, "sp-lifted").unwrap();
        scoped_stop::pause_repo(&run, "app", &lanes, "ryan", "broken", "fix lands", 7).unwrap();
        file(&run, "rounds-pace/app/pause", "hold: wait\n");
        file(&run, "rounds-pace/lib/pause", "red:12");
        file(
            &run,
            "landing.log",
            "QUEUE ROUND-PAUSE 3 repo=app by=ryan kind=hold reason=bad base\n",
        );
        let stamps = ["world.halted", "world.halted.maintenance", "world.draining"];
        for stamp in stamps {
            file(&run, stamp, "2026-01-01T00:00:00Z\nwhy: move\n");
        }
        file(&run, "world.reboot-drain", "planned\n");

        let said = backup_and_restore(d.path(), Some(&run), &into);

        assert_eq!(
            scoped_stop::reserved_ids(&into)
                .into_iter()
                .collect::<Vec<_>>(),
            ["sp-held"]
        );
        assert_eq!(
            scoped_stop::repo_stops(&into),
            scoped_stop::repo_stops(&run)
        );
        assert_eq!(carried::capture(&into).unwrap().holds.len(), 1);
        for stamp in stamps {
            assert!(into.join(stamp).is_file(), "{stamp}");
        }
        assert!(!into.join("world.reboot-drain").exists());
        assert!(!into.join("rounds-pace/lib").exists());
        assert_eq!(carried::refusal(&into).unwrap(), None);
        let mut again = carried::capture(&into).unwrap();
        carried::attribute(&into, &mut again);
        assert_eq!(
            (
                again.holds[0].by.as_deref(),
                again.holds[0].reason.as_deref()
            ),
            (Some("ryan"), Some("bad base"))
        );
        assert!(said.contains("owner=not recorded"), "{said}");
    }

    #[test_id(tzhpiik)]
    #[test]
    fn a_restore_that_cannot_tell_what_was_stopped_refuses_and_one_that_had_none_does_not() {
        let d = TempDir::new("restored-stops-refused");
        let dir = |n: &str| {
            let p = d.path().join(n);
            std::fs::create_dir_all(&p).unwrap();
            p
        };

        let into = dir("none-into");
        backup_and_restore(&dir("none"), Some(&dir("empty-run")), &into);
        assert_eq!(carried::refusal(&into).unwrap(), None);
        assert!(!into.join("world.halted").exists());

        let into = dir("old-into");
        backup_and_restore(&dir("old"), None, &into);
        let why = carried::refusal(&into).unwrap().expect("refused");
        assert!(why.contains("carries no record"), "{why}");
        assert!(into.join("world.halted").is_file());

        let run = dir("damaged-run");
        scoped_stop::reserve(&run, "sp-good", "ryan", "by hand", "", 5).unwrap();
        file(&run, "scoped-stops/repo-app.json", "{");
        let into = dir("damaged-into");
        backup_and_restore(&dir("damaged"), Some(&run), &into);
        assert!(carried::refusal(&into).unwrap().is_some());
        assert!(scoped_stop::reserved_ids(&into).contains("sp-good"));

        let c = open(&d.path().join("damaged/restored.db"));
        let kept = read(&c, RECORD_KEY).unwrap();
        Mirror::default().tick(&c, &into).unwrap();
        assert_eq!(
            read(&c, RECORD_KEY).unwrap(),
            kept,
            "a refused directory never overwrites what the backup carried"
        );
    }
}
