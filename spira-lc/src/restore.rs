use std::path::{Path, PathBuf};

use state_store::{Config, Contract, MonotonicClock, Ports, Request};
use state_store_sqlite::durability::dolt;
use state_store_sqlite::durability::drill::{self, Exclusions};
use state_store_sqlite::durability::restore;
use state_store_sqlite::{Options, SqliteBackend};

use crate::control::store::Store;
use crate::durability::{flag, ship_dir};
use crate::{CANNOT_TELL, REFUSED};

const RESTORE_USAGE: &str =
    "usage: spira-lc admin-restore (--from <dir> | --latest <file> | --snapshot <file> --revlog <dir>) --out <path>";

/// `admin-restore --from <dir> --out <path>` restores the newest snapshot of a directory laid out
/// holding `snapshot/`, `sum/` and `revlog/`; `--latest <file>` restores the latest snapshot's
/// object; `--snapshot <file> --revlog <dir>` restores the snapshot named. Exit 0
/// restored, 3 refused (a gap, a damaged run, a snapshot that fails its sum, an existing
/// `--out`), 2 usage.
pub fn admin_restore(args: &[String]) -> (i32, String) {
    let usage = || (CANNOT_TELL, RESTORE_USAGE.to_string());
    let Some(out) = flag(args, "--out") else {
        return usage();
    };
    let restored = match (
        flag(args, "--from"),
        flag(args, "--latest"),
        flag(args, "--snapshot"),
        flag(args, "--revlog"),
    ) {
        (Some(from), None, None, None) => {
            restore::restore_from(Path::new(from), Path::new(out), &Options::offline)
        }
        (None, Some(latest), None, None) => {
            restore::restore_latest(Path::new(latest), Path::new(out), &Options::offline)
        }
        (None, None, Some(snap), Some(dir)) => {
            restore::restore(Path::new(snap), Path::new(dir), Path::new(out))
        }
        _ => return usage(),
    };
    let restored = restored.and_then(|r| {
        mark(Path::new(out))
            .map_err(|e| {
                let _ = std::fs::remove_file(out);
                format!("{out}: the restored items could not be marked to be looked up: {e}")
            })
            .map(|()| r)
    });
    match restored {
        Ok(r) => {
            let chosen = flag(args, "--from")
                .map(|_| format!(" {}", r.snapshot.display()))
                .unwrap_or_default();
            match crate::restored_stops::mark_restored(Path::new(out)) {
                Ok(stops) => (0, format!("admin-restore: {out} holds the snapshot{chosen} at {} and {} runs replayed through {}\n{stops}", r.snapshot_rev, r.runs.len(), r.through)),
                Err(e) => {
                    // Unmarked, it would start work with nothing stopped.
                    let _ = std::fs::remove_file(out);
                    (REFUSED, format!("admin-restore: refused: the restored store cannot be marked: {e}"))
                }
            }
        }
        Err(e) => (REFUSED, format!("admin-restore: refused: {e}")),
    }
}

/// Nothing of a restored repository is claimed until its items' commits are looked up.
fn mark(out: &Path) -> Result<(), String> {
    let backend = SqliteBackend::open(out, Options::offline()).map_err(|e| e.to_string())?;
    let clock = std::sync::Arc::new(MonotonicClock::new());
    let ports = Ports {
        mono: clock,
        wall: std::sync::Arc::new(crate::control::served::Wall),
        watch_slice: None,
        watch_page: state_store::WATCH_PAGE,
    };
    let contract =
        Contract::open(backend, ports, Config { min_lock_ttl_ms: 1 }).map_err(|e| e.to_string())?;
    let req = Request::new(
        &crate::control::served::request_id(),
        "restore",
        "lc.restore",
    );
    let marked = Store::new(contract, 1)
        .mark_restored(&req)
        .map_err(|e| e.to_string());
    let _ = std::fs::remove_file(format!("{}.lock", out.display()));
    marked
}

const DRILL_USAGE: &str = "usage: spira-lc admin-drill --scratch <dir> [--ship-dir <dir>]";

/// `admin-drill --scratch <dir> [--ship-dir <dir>]`: restores the local copies of the uploaded
/// objects into `--scratch` and folds and compares them. Exit 0 passed, 1 failed, 2 could not
/// run. `--ship-dir` defaults to `SPIRA_LC_SHIP_DIR`.
pub fn admin_drill(
    args: &[String],
    run: impl FnOnce() -> Result<PathBuf, String>,
) -> (i32, String) {
    let Some(scratch) = flag(args, "--scratch") else {
        return (CANNOT_TELL, DRILL_USAGE.into());
    };
    let dir = match flag(args, "--ship-dir") {
        Some(d) => PathBuf::from(d),
        None => match run() {
            Ok(r) => ship_dir(&r),
            Err(e) => return (CANNOT_TELL, format!("admin-drill: cannot tell: {e}")),
        },
    };
    match drill::drill(&dir, Path::new(scratch), Exclusions::CONTRACT) {
        Ok((_, rep)) => (if rep.passed() { 0 } else { 1 }, drill::render(&rep)),
        Err(e) => (CANNOT_TELL, format!("admin-drill: cannot tell: {e}")),
    }
}

const DOLT_ASSEMBLE_USAGE: &str =
    "usage: spira-lc admin-dolt-assemble (--from <dir> --db <name> | (--state <dir> | --manifest <file>) --files <dir>) --out <dir>";

/// `admin-dolt-assemble`: lays one manifest and the files it names into a fresh `--out`, the
/// source `dolt backup restore` reads. `--from` is a directory laid out as the bucket is: the
/// newest manifest in `<dir>/<db>/manifests/` and the files in `<dir>/<db>/files/`. Otherwise
/// the newest manifest in `--state` (or `--manifest`) and the files in `--files`. Prints
/// `<head> <files> <bytes> <manifest>`. Exit 0, 1 refused, 2 usage.
pub fn admin_dolt_assemble(args: &[String]) -> (i32, String) {
    let usage = || (CANNOT_TELL, DOLT_ASSEMBLE_USAGE.to_string());
    let get = |n| flag(args, n);
    let Some(out) = get("--out") else {
        return usage();
    };
    let (manifest, files) = match (
        get("--from"),
        get("--db"),
        get("--manifest"),
        get("--state"),
        get("--files"),
    ) {
        (Some(from), Some(db), None, None, None) => {
            let db = Path::new(from).join(db);
            (dolt::newest_manifest(&db), db.join(dolt::FILES))
        }
        (None, None, Some(m), None, Some(f)) => (Ok(PathBuf::from(m)), PathBuf::from(f)),
        (None, None, None, Some(s), Some(f)) => {
            (dolt::newest_manifest(Path::new(s)), PathBuf::from(f))
        }
        _ => return usage(),
    };
    let assembled =
        manifest.and_then(|m| dolt::assemble(&m, &files, Path::new(out)).map(|a| (a, m)));
    match assembled {
        Ok((a, m)) => (
            0,
            format!("{} {} {} {}", a.head, a.files, a.bytes, m.display()),
        ),
        Err(e) => (1, format!("admin-dolt-assemble: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::durability::tests::{s, shipped, PUT_DEADLINE};
    use runtime::ports::VirtualClock;
    use serde_json::json;
    use state_store::conformance as suite;
    use state_store::{Object, Request, Txn};
    use state_store_sqlite::durability::put::{Dest, Put, Uploader};
    use state_store_sqlite::durability::revlog::REVLOG;
    use state_store_sqlite::durability::ship::{self, ShipConfig, Shipper};
    use state_store_sqlite::SqliteBackend;
    use std::sync::Arc;
    use testkit::TempDir;

    #[test_id(tsse27u)]
    #[test]
    fn admin_dolt_assemble_prints_the_manifest_it_used_after_head_files_and_bytes() {
        let dir = TempDir::new("lc-assemble-manifest");
        let state = dir.path().join("state");
        std::fs::create_dir_all(state.join("manifests")).unwrap();
        std::fs::create_dir_all(dir.path().join("files")).unwrap();
        let m = state.join("manifests/20261102T010000000Z-h1");
        std::fs::write(&m, "5:__DOLT__:l:r:g").unwrap();
        let (files, st, mp) = (
            dir.path().join("files").display().to_string(),
            state.display().to_string(),
            m.display().to_string(),
        );
        let (rc, via_state) = admin_dolt_assemble(&s(&[
            "--state",
            &st,
            "--files",
            &files,
            "--out",
            &dir.path().join("a").display().to_string(),
        ]));
        assert_eq!((rc, via_state), (0, format!("h1 0 0 {mp}")));
        let (rc, via_file) = admin_dolt_assemble(&s(&[
            "--manifest",
            &mp,
            "--files",
            &files,
            "--out",
            &dir.path().join("b").display().to_string(),
        ]));
        assert_eq!((rc, via_file), (0, format!("h1 0 0 {mp}")));
    }

    #[test_id(tzt12u3)]
    #[test]
    fn admin_restore_replays_every_run_and_refuses_a_gap_naming_it() {
        let dir = TempDir::new("lc-admin-restore");
        let clock = VirtualClock::new(1_000);
        let sh = shipped(dir.path(), &clock);
        let (_, snap) = drill::newest_snapshot(&sh.dir().join("sent")).unwrap();
        let revlog = sh.sent(REVLOG);
        let (snap, revlog) = (snap.display().to_string(), revlog.display().to_string());
        let out = dir.path().join("whole.db").display().to_string();
        let (rc, msg) = admin_restore(&s(&[
            "--snapshot",
            &snap,
            "--revlog",
            &revlog,
            "--out",
            &out,
        ]));
        assert_eq!(rc, 0, "{msg}");
        assert!(
            msg.lines()
                .next()
                .unwrap()
                .ends_with("6 runs replayed through 6"),
            "{msg}"
        );
        assert!(msg.contains("will start nothing"), "{msg}");

        std::fs::remove_file(
            sh.sent(REVLOG)
                .join(state_store_sqlite::durability::revlog::run_name(3, 3)),
        )
        .unwrap();
        let out = dir.path().join("gap.db").display().to_string();
        let (rc, msg) = admin_restore(&s(&[
            "--snapshot",
            &snap,
            "--revlog",
            &revlog,
            "--out",
            &out,
        ]));
        assert_eq!(rc, REFUSED);
        assert!(
            msg.starts_with("admin-restore: refused: gap: revisions 3..=3 are in no run"),
            "{msg}"
        );
        assert_eq!(admin_restore(&s(&["--snapshot", &snap])).0, CANNOT_TELL);
    }

    #[test_id(txehe7o)]
    #[test]
    fn admin_restore_from_a_directory_restores_the_newer_of_its_snapshots_and_names_it() {
        let dir = TempDir::new("lc-admin-restore-from");
        let clock = VirtualClock::new(1_000);
        let b = SqliteBackend::open(
            &dir.path().join("live.db"),
            Options {
                max_read_ms: testkit::LOADED_HOST_MAX_READ_MS,
                ..Options::default()
            },
        )
        .unwrap();
        let c = suite::open(b.clone(), &clock);
        let put: Arc<dyn Put> = Arc::new(Uploader {
            dest: Dest::File(dir.path().join("off")),
            creds: None,
            deadline: PUT_DEADLINE,
        });
        let cfg = ShipConfig {
            dir: dir.path().join("lc-ship"),
            max_mains: 2,
            snapshot_every_ms: 1,
            stage_every_ms: 0,
        };
        let mut sh = Shipper::open(b, cfg, put, Arc::new(clock.clone())).unwrap();
        for i in 0..6 {
            if i % 3 == 0 {
                clock.advance(1);
                assert!(sh.snapshotter().step().unwrap().is_some());
                sh.tick().unwrap();
            }
            let t = Txn::new().put(&format!("lifecycle/sp-{i}"), Object::new(json!(i)));
            assert!(
                c.txn(&t, &Request::new(&format!("r{i}"), "t", "t.write"))
                    .unwrap()
                    .succeeded
            );
            sh.tick().unwrap();
        }
        let off = dir.path().join("off");
        let down = dir.path().join("down");
        for kind in ["hourly", "hourly-chain"] {
            for object in std::fs::read_dir(off.join(kind)).unwrap() {
                let object = object.unwrap();
                let to = down.join(object.file_name());
                std::fs::create_dir_all(&to).unwrap();
                for f in std::fs::read_dir(object.path()).unwrap() {
                    let f = f.unwrap();
                    std::fs::copy(f.path(), to.join(f.file_name())).unwrap();
                }
            }
        }
        assert_eq!(
            ship::names(&runtime::ports::RealFs, &down.join("snapshot"))
                .unwrap()
                .len(),
            2
        );
        let newer = down
            .join("snapshot")
            .join(state_store_sqlite::durability::revlog::snapshot_name(3));
        let out = dir.path().join("whole.db").display().to_string();
        let (rc, msg) = admin_restore(&s(&["--from", &down.display().to_string(), "--out", &out]));
        assert_eq!(rc, 0, "{msg}");
        assert!(msg.contains(&newer.display().to_string()), "{msg}");
        assert!(
            msg.lines()
                .next()
                .unwrap()
                .ends_with("3 runs replayed through 6"),
            "{msg}"
        );
        for usage in [
            &["--from", "d"][..],
            &["--from", "d", "--out", "o", "--snapshot", "f"],
        ] {
            assert_eq!(admin_restore(&s(usage)).0, CANNOT_TELL, "{usage:?}");
        }
    }

    #[test_id(tn5h2rd)]
    #[test]
    fn a_daily_snapshot_restores_and_drills_alone_and_latest_restores_alone_or_refuses_damage() {
        let dir = TempDir::new("lc-restore-daily");
        let clock = VirtualClock::new(1_000);
        let sh = shipped(dir.path(), &clock);
        let off = dir.path().join("off");
        let (rev, _) = drill::newest_snapshot(&sh.dir().join("sent")).unwrap();
        let name = state_store_sqlite::durability::revlog::snapshot_name(rev);
        let ship_dir = dir.path().join("daily-only");
        let sent = ship_dir.join("sent");
        for (kind, object) in [("daily", "snapshot"), ("daily-chain", "sum")] {
            std::fs::create_dir_all(sent.join(object)).unwrap();
            let from = off.join(kind).join(object).join(&name);
            std::fs::copy(from, sent.join(object).join(&name)).unwrap();
        }
        let scratch = dir.path().join("scratch").display().to_string();
        let at = ship_dir.display().to_string();
        let (rc, said) = admin_drill(&s(&["--scratch", &scratch, "--ship-dir", &at]), || {
            Err("unused".into())
        });
        assert_eq!(rc, 0, "{said}");
        assert!(
            said.starts_with(&format!(
                "drill ok: snapshot at {rev}, restored through {rev},"
            )),
            "{said}"
        );

        let latest = off.join("latest").join("snapshot");
        let out = dir.path().join("latest.db").display().to_string();
        let file = latest.display().to_string();
        let (rc, said) = admin_restore(&s(&["--latest", &file, "--out", &out]));
        assert_eq!(rc, 0, "{said}");
        assert!(
            said.lines()
                .next()
                .unwrap()
                .ends_with(&format!("at {rev} and 0 runs replayed through {rev}")),
            "{said}"
        );

        let mut bytes = std::fs::read(&latest).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        std::fs::write(&latest, bytes).unwrap();
        let out = dir.path().join("damaged.db");
        let (rc, said) = admin_restore(&s(&[
            "--latest",
            &file,
            "--out",
            &out.display().to_string(),
        ]));
        assert_eq!(rc, REFUSED, "{said}");
        assert!(said.contains("changed since it was staged"), "{said}");
        assert!(!out.exists());
    }

    #[test_id(t2r692c)]
    #[test]
    fn admin_dolt_assemble_from_a_downloaded_tree_picks_the_newest_manifest_of_the_database() {
        let dir = TempDir::new("lc-assemble-from");
        let db = dir.path().join("off/alpha");
        std::fs::create_dir_all(db.join("manifests")).unwrap();
        std::fs::create_dir_all(db.join("files")).unwrap();
        std::fs::write(
            db.join("manifests/20261102T010000000Z-h1"),
            "5:__DOLT__:l:r:g",
        )
        .unwrap();
        let newest = db.join("manifests/20261103T010000000Z-h2");
        std::fs::write(&newest, "5:__DOLT__:l:r:g").unwrap();
        let (from, out) = (
            dir.path().join("off").display().to_string(),
            dir.path().join("a").display().to_string(),
        );
        let got = admin_dolt_assemble(&s(&["--from", &from, "--db", "alpha", "--out", &out]));
        assert_eq!(got, (0, format!("h2 0 0 {}", newest.display())));
        for usage in [
            &["--from", "d", "--out", "o"][..],
            &["--from", "d", "--db", "a", "--files", "f", "--out", "o"],
            &["--from", "d", "--db", "a", "--state", "s", "--out", "o"],
        ] {
            assert_eq!(admin_dolt_assemble(&s(usage)).0, CANNOT_TELL, "{usage:?}");
        }
        std::fs::write(db.join("files/bbbb"), "table").unwrap();
        std::fs::write(&newest, "5:__DOLT__:l:r:g:bbbb:1").unwrap();
        let linked = dir.path().join("linked/alpha");
        std::fs::create_dir_all(&linked).unwrap();
        for sub in ["manifests", "files"] {
            std::os::unix::fs::symlink(db.join(sub), linked.join(sub)).unwrap();
        }
        let (via, laid) = (
            dir.path().join("linked").display().to_string(),
            dir.path().join("c"),
        );
        let (rc, msg) = admin_dolt_assemble(&s(&[
            "--from",
            &via,
            "--db",
            "alpha",
            "--out",
            &laid.display().to_string(),
        ]));
        assert!(rc == 0 && msg.starts_with("h2 1 5 "), "{rc} {msg}");
        std::fs::remove_dir_all(dir.path().join("linked")).unwrap();
        assert_eq!(
            std::fs::read_to_string(laid.join("bbbb")).unwrap(),
            "table",
            "the laid-out files do not go through the links"
        );
        std::fs::write(&newest, "5:__DOLT__:l:r:g:aaaa:1").unwrap();
        let (rc, msg) = admin_dolt_assemble(&s(&[
            "--from",
            &from,
            "--db",
            "alpha",
            "--out",
            &dir.path().join("b").display().to_string(),
        ]));
        assert!(
            rc == 1 && msg.contains("the manifest names aaaa and no file holds it"),
            "{rc} {msg}"
        );
    }

    #[test_id(tu4wjdt)]
    #[test]
    fn admin_drill_passes_on_the_shipped_objects_and_prints_the_skew_procedure() {
        let dir = TempDir::new("lc-admin-drill");
        let clock = VirtualClock::new(1_000);
        let sh = shipped(dir.path(), &clock);
        let scratch = dir.path().join("scratch").display().to_string();
        let run = dir.path().to_path_buf();
        let (rc, out) = admin_drill(&s(&["--scratch", &scratch]), || Ok(run));
        assert_eq!(rc, 0, "{out}");
        assert!(
            out.starts_with("drill ok: snapshot at 0, restored through 6, 6 keys compared"),
            "{out}"
        );
        assert!(out.contains("skew guard: after a restore: (0) move the shipper directory (SPIRA_LC_SHIP_DIR, else SPIRA_RUN/lc-ship) aside"), "{out}");
        drop(sh);
        let (rc, out) = admin_drill(&s(&["--scratch", &scratch]), || Err("no run dir".into()));
        assert_eq!(rc, CANNOT_TELL, "{out}");
    }

    #[test_id(tq1w6ze)]
    #[test]
    fn admin_drill_whose_restore_fails_names_the_step_and_the_seconds_each_took() {
        let dir = TempDir::new("lc-admin-drill-step");
        let clock = VirtualClock::new(1_000);
        let _sh = shipped(dir.path(), &clock);
        let revlog = dir.path().join("lc-ship").join("sent").join(REVLOG);
        let mut runs: Vec<_> = std::fs::read_dir(&revlog)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        runs.sort();
        std::fs::remove_file(&runs[0]).unwrap();
        let scratch = dir.path().join("scratch").display().to_string();
        let run = dir.path().to_path_buf();
        let (rc, out) = admin_drill(&s(&["--scratch", &scratch]), || Ok(run));
        assert_eq!(rc, CANNOT_TELL, "{out}");
        assert!(
            out.starts_with("admin-drill: cannot tell: restore: "),
            "{out}"
        );
        assert!(out.contains("; steps: checksum "), "{out}");
        assert!(!out.contains("drill ok:"), "{out}");
    }
}
