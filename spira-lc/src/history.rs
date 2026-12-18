//! `admin-history move|show`: the long old and new values of the beads store's events leave the
//! server for files under the history directory, and are read back beside what stayed.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::admin_login::Dolt;
use crate::rows::escape;
use crate::{CANNOT_TELL, REFUSED};

pub const USAGE: &str = "usage: spira-lc admin-history move [--dir D] | show <bead-id> [--dir D]

  move   write every event value over 200 characters to D, read it back, upload it when
         SPIRA_LC_BACKUP_URL names a destination, and only then cut it from the store
  show   the bead's events, oldest first, each with its full values

D defaults to $SPIRA_ARCHIVE/bead-history.";

/// What stays of a value: more than any reader of the live table takes.
const KEPT: usize = 200;
/// Kinds whose `new_value` a reader takes whole.
const WHOLE_KINDS: &str = "'requeued', 'reclaimed', 'recurred', 'lapsed', 'reopen'";
const ROWS_PER_READ: usize = 50;
const FILE_BYTES: usize = 64 * 1024 * 1024;
const COLUMNS: &str = "id, issue_id, event_type, actor, comment, created_at, old_value, new_value";

fn long() -> String {
    format!("(CHAR_LENGTH(old_value) > {KEPT} OR (CHAR_LENGTH(new_value) > {KEPT} AND event_type NOT IN ({WHOLE_KINDS})))")
}

fn cut() -> String {
    format!("old_value = IF(CHAR_LENGTH(old_value) > {KEPT}, NULL, old_value), new_value = IF(CHAR_LENGTH(new_value) > {KEPT} AND event_type NOT IN ({WHOLE_KINDS}), LEFT(new_value, {KEPT}), new_value)")
}

fn quoted(ids: &[String]) -> String {
    ids.iter()
        .map(|i| format!("'{}'", escape(i)))
        .collect::<Vec<_>>()
        .join(", ")
}

fn text<'a>(row: &'a Value, key: &str) -> &'a str {
    row[key].as_str().unwrap_or_default()
}

/// Rows not yet cut from the store.
#[derive(Default)]
struct Batch {
    lines: String,
    ids: Vec<String>,
    beads: BTreeSet<String>,
}

type Upload<'a> = &'a dyn Fn(&Path, &str) -> Result<(), String>;

struct Move<'a> {
    store: &'a dyn Dolt,
    db: &'a str,
    dir: &'a Path,
    stamp: u128,
    upload: Upload<'a>,
    batch: Batch,
    files: usize,
    rows: usize,
}

fn write_synced(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let part = path.with_extension("part");
    let io = |e: std::io::Error| format!("{}: {e}", path.display());
    let mut file = std::fs::File::create(&part).map_err(io)?;
    file.write_all(bytes).map_err(io)?;
    file.sync_all().map_err(io)?;
    std::fs::rename(&part, path).map_err(io)?;
    let parent = path.parent().unwrap_or(Path::new("."));
    std::fs::File::open(parent)
        .and_then(|d| d.sync_all())
        .map_err(io)
}

fn read_lines(path: &Path) -> Result<String, String> {
    let packed = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let bytes = miniz_oxide::inflate::decompress_to_vec_zlib(&packed)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    String::from_utf8(bytes).map_err(|e| format!("{}: {e}", path.display()))
}

impl Move<'_> {
    /// Writes the batch, proves the file holds it, then cuts exactly those rows.
    fn flush(&mut self) -> Result<(), String> {
        let batch = std::mem::take(&mut self.batch);
        if batch.ids.is_empty() {
            return Ok(());
        }
        let name = format!("events-{}-{:05}", self.stamp, self.files);
        let values = self.dir.join(format!("{name}.jsonl.z"));
        let beads = self.dir.join(format!("{name}.beads"));
        for file in [&values, &beads] {
            if file.exists() {
                return Err(format!(
                    "{}: already exists; refusing to overwrite it, nothing was cut from the store",
                    file.display()
                ));
            }
        }
        let packed = miniz_oxide::deflate::compress_to_vec_zlib(batch.lines.as_bytes(), 6);
        write_synced(&values, &packed)?;
        if read_lines(&values)? != batch.lines {
            return Err(format!(
                "{}: does not read back as written; nothing of it was cut from the store",
                values.display()
            ));
        }
        let names: Vec<&str> = batch.beads.iter().map(String::as_str).collect();
        write_synced(&beads, format!("{}\n", names.join("\n")).as_bytes())?;
        for file in [&values, &beads] {
            let key = file
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default();
            (self.upload)(file, key)?;
        }
        for ids in batch.ids.chunks(ROWS_PER_READ) {
            self.store.execute(&format!(
                "USE {db}; UPDATE {db}.events SET {} WHERE id IN ({})",
                cut(),
                quoted(ids),
                db = self.db
            ))?;
        }
        self.files += 1;
        self.rows += batch.ids.len();
        Ok(())
    }

    fn all(&mut self) -> Result<(), String> {
        for row in self
            .store
            .rows(&format!("SELECT id FROM {}.issues ORDER BY id", self.db))?
        {
            self.bead(text(&row, "id"))?;
        }
        self.flush()
    }

    fn bead(&mut self, bead: &str) -> Result<(), String> {
        let db = self.db;
        let ids: Vec<String> = self
            .store
            .rows(&format!(
                "SELECT id FROM {db}.events WHERE issue_id = '{}' AND {}",
                escape(bead),
                long()
            ))?
            .iter()
            .map(|r| text(r, "id").to_string())
            .collect();
        for chunk in ids.chunks(ROWS_PER_READ) {
            let rows = self.store.rows(&format!(
                "SELECT {COLUMNS} FROM {db}.events WHERE id IN ({})",
                quoted(chunk)
            ))?;
            for row in rows {
                self.batch.lines.push_str(&row.to_string());
                self.batch.lines.push('\n');
                self.batch.ids.push(text(&row, "id").to_string());
                self.batch.beads.insert(bead.to_string());
            }
            if self.batch.lines.len() >= FILE_BYTES {
                self.flush()?;
            }
        }
        Ok(())
    }
}

/// Claims a stamp no other run holds in `dir`: the marker is created exclusively.
fn claim_stamp(dir: &Path) -> Result<u128, String> {
    let mut stamp = std::time::SystemTime::now() // clock-safe: seeds the run's stamp
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_millis();
    loop {
        let taken = dir.join(format!("events-{stamp}-00000.jsonl.z")).exists();
        if !taken {
            let marker = dir.join(format!("events-{stamp}.run"));
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&marker)
            {
                Ok(_) => return Ok(stamp),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(format!("{}: {e}", marker.display())),
            }
        }
        stamp += 1;
    }
}

/// Moves every long value out; the number of rows cut and of files written.
fn move_out(
    store: &dyn Dolt,
    db: &str,
    dir: &Path,
    upload: Upload,
) -> Result<(usize, usize), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let stamp = claim_stamp(dir)?;
    let mut run = Move {
        store,
        db,
        dir,
        stamp,
        upload,
        batch: Batch::default(),
        files: 0,
        rows: 0,
    };
    let done = run.all();
    let _ = std::fs::remove_file(dir.join(format!("events-{stamp}.run")));
    done?;
    Ok((run.rows, run.files))
}

/// The moved rows of `bead`, by event id.
fn moved(dir: &Path, bead: &str) -> Result<BTreeMap<String, Value>, String> {
    let mut found = BTreeMap::new();
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(found),
        Err(e) => return Err(format!("{}: {e}", dir.display())),
    };
    for entry in entries {
        let path = entry.map_err(|e| format!("{}: {e}", dir.display()))?.path();
        if path.extension().is_none_or(|e| e != "beads") {
            continue;
        }
        let beads =
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        if !beads.lines().any(|b| b == bead) {
            continue;
        }
        for line in read_lines(&path.with_extension("jsonl.z"))?.lines() {
            let row: Value = serde_json::from_str(line).map_err(|e| format!("{line:.80}: {e}"))?;
            if text(&row, "issue_id") == bead {
                found.insert(text(&row, "id").to_string(), row);
            }
        }
    }
    Ok(found)
}

/// The bead's events oldest first, a moved row as it was before it was cut.
fn show(store: &dyn Dolt, db: &str, dir: &Path, bead: &str) -> Result<Vec<Value>, String> {
    let mut old = moved(dir, bead)?;
    let live = store.rows(&format!(
        "SELECT {COLUMNS} FROM {db}.events WHERE issue_id = '{}' ORDER BY created_at, id",
        escape(bead)
    ))?;
    Ok(live
        .into_iter()
        .map(|row| old.remove(text(&row, "id")).unwrap_or(row))
        .collect())
}

fn upload(file: &Path, key: &str) -> Result<(), String> {
    let url = spira_config::process::cfg("SPIRA_LC_BACKUP_URL")?;
    if url.is_empty() {
        return Ok(());
    }
    let args = ["--file", &file.display().to_string(), "--key", key].map(str::to_string);
    match crate::durability::admin_archive_put(&args, &url) {
        (0, _) => Ok(()),
        (_, said) => Err(said),
    }
}

fn history_dir(named: Option<&str>) -> Result<PathBuf, String> {
    match named {
        Some(d) => Ok(PathBuf::from(d)),
        None => {
            Ok(PathBuf::from(spira_config::process::cfg("SPIRA_ARCHIVE")?).join("bead-history"))
        }
    }
}

enum Ask<'a> {
    Move,
    Show(&'a str),
}

fn parse(args: &[String]) -> Option<(Ask<'_>, Option<&str>)> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let (words, dir) = match words.as_slice() {
        [head @ .., "--dir", d] => (head.to_vec(), Some(*d)),
        all => (all.to_vec(), None),
    };
    match words.as_slice() {
        ["move"] => Some((Ask::Move, dir)),
        ["show", bead] => Some((Ask::Show(bead), dir)),
        _ => None,
    }
}

fn answer(ask: &Ask, dir: Option<&str>) -> Result<String, String> {
    let dir = history_dir(dir)?;
    let settings = crate::content_sql::Settings::from_config()?;
    let db = crate::plan::content_db()?;
    let (user, password) = crate::admin_login::local_administrator()?;
    let mut admin = crate::db::Conn::administrator(&settings.host, settings.port, &user, password);
    admin.io_timeout = crate::db::ADMIN_IO_TIMEOUT;
    match ask {
        Ask::Move => move_out(&admin, db, &dir, &upload).map(|(rows, files)| {
            format!(
                "admin-history: {rows} rows cut, their values in {files} files under {}",
                dir.display()
            )
        }),
        Ask::Show(bead) => show(&admin, db, &dir, bead).map(|rows| Value::from(rows).to_string()),
    }
}

/// Runs `args` (the words after `admin-history`).
pub fn run(args: &[String]) -> (i32, String) {
    let Some((ask, dir)) = parse(args) else {
        return (REFUSED, USAGE.into());
    };
    match answer(&ask, dir) {
        Ok(out) => (0, out),
        Err(e) => (CANNOT_TELL, format!("admin-history: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_test_id::test_id;
    use std::cell::RefCell;

    /// A server whose connection selects no database: a write not run after `USE` is refused.
    /// The event stays long until a write reaches it; `fail_cuts` refuses that many first.
    #[derive(Default)]
    struct Unselected {
        cut: RefCell<bool>,
        fail_cuts: RefCell<usize>,
    }

    impl Dolt for Unselected {
        fn rows(&self, sql: &str) -> Result<Vec<Value>, String> {
            if sql.contains(".issues") {
                return Ok(vec![serde_json::json!({"id": "sp-a"})]);
            }
            let cut = *self.cut.borrow();
            if cut && sql.contains("CHAR_LENGTH") {
                return Ok(vec![]);
            }
            Ok(vec![serde_json::json!({
                "id": "e1",
                "issue_id": "sp-a",
                "old_value": if cut { Value::Null } else { "v".repeat(900).into() },
            })])
        }

        fn execute(&self, sql: &str) -> Result<(), String> {
            if !sql.starts_with("USE `beads`; ") {
                return Err("Error 1105 (HY000): no database selected".into());
            }
            let mut failing = self.fail_cuts.borrow_mut();
            if *failing > 0 {
                *failing -= 1;
                return Err("the store went away".into());
            }
            *self.cut.borrow_mut() = true;
            Ok(())
        }
    }

    #[test_id(tq8skz6)]
    #[test]
    fn a_name_that_exists_is_refused_and_nothing_is_cut() {
        let dir = testkit::TempDir::new("history-refuse");
        let store = Unselected::default();
        let upload = |_: &Path, _: &str| Ok(());
        let mut run = Move {
            store: &store,
            db: "`beads`",
            dir: dir.path(),
            stamp: 7,
            upload: &upload,
            batch: Batch::default(),
            files: 0,
            rows: 0,
        };
        let held = dir.path().join("events-7-00000.beads");
        std::fs::write(&held, "keep").expect("write");
        run.batch.lines.push_str("{}\n");
        run.batch.ids.push("e1".into());
        let err = run.flush().expect_err("refused");
        assert!(err.contains("events-7-00000.beads"), "{err}");
        assert_eq!(std::fs::read_to_string(&held).expect("read"), "keep");
        assert!(!*store.cut.borrow());
    }

    #[test_id(tp3nj1y)]
    #[test]
    fn a_cut_selects_its_database_and_a_run_that_failed_after_the_upload_is_finished_by_the_next() {
        let dir = testkit::TempDir::new("history-resume");
        let store = Unselected::default();
        *store.fail_cuts.borrow_mut() = 1;
        let upload = |_: &Path, _: &str| Ok(());
        let files = || std::fs::read_dir(dir.path()).expect("dir").count();
        assert_eq!(
            move_out(&store, "`beads`", dir.path(), &upload),
            Err("the store went away".to_string())
        );
        assert_eq!(files(), 2, "the stopped run's files are kept");

        assert_eq!(
            move_out(&store, "`beads`", dir.path(), &upload),
            Ok((1, 1))
        );
        assert_eq!(files(), 4, "the next run writes its own");
        assert_eq!(
            move_out(&store, "`beads`", dir.path(), &upload),
            Ok((0, 0))
        );
        let shown = show(&store, "`beads`", dir.path(), "sp-a").expect("shown");
        assert_eq!(shown[0]["old_value"], "v".repeat(900));
    }

    /// One bead with one long event; records what is executed.
    #[derive(Default)]
    struct OneEvent {
        executed: RefCell<Vec<String>>,
    }

    impl Dolt for OneEvent {
        fn rows(&self, sql: &str) -> Result<Vec<Value>, String> {
            Ok(vec![serde_json::json!({
                "id": if sql.contains(".issues") { "sp-a" } else { "e1" },
                "issue_id": "sp-a",
                "old_value": "v".repeat(900),
            })])
        }

        fn execute(&self, sql: &str) -> Result<(), String> {
            self.executed.borrow_mut().push(sql.to_string());
            Ok(())
        }
    }

    #[test_id(tu2k8fm)]
    #[test]
    fn nothing_is_cut_from_the_store_until_the_upload_has_answered() {
        let dir = testkit::TempDir::new("history-upload");
        let store = OneEvent::default();
        let failed = move_out(&store, "`beads`", dir.path(), &|_, _| {
            Err("no bucket".into())
        });
        assert_eq!(failed, Err("no bucket".to_string()));
        assert!(store.executed.borrow().is_empty());

        assert_eq!(
            move_out(&store, "`beads`", dir.path(), &|_, _| Ok(())),
            Ok((1, 1))
        );
        assert_eq!(store.executed.borrow().len(), 1);
    }
}
