//! The full output of the steps that judged a bead, kept where its builder can read it after
//! the bead is sent back. One entry is a directory of files under `<run>/sendback-logs`; its id
//! is `<actor>-<epoch>-<n>`. Every write removes the entries older than the retention that no
//! open item names, so the store bounds itself.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

pub const DIR: &str = "sendback-logs";
const DAY_SECS: i64 = 24 * 3600;

pub fn root(run: &Path) -> PathBuf {
    run.join(DIR)
}

fn plain_name(n: &str) -> Result<(), String> {
    if n.is_empty() || n.contains('/') || n.contains("..") || n.contains('\0') {
        return Err(format!("{n:?} is not a plain name"));
    }
    Ok(())
}

fn epoch_of(id: &str) -> Option<i64> {
    let mut p = id.rsplitn(3, '-');
    let (_n, at) = (p.next()?, p.next()?);
    p.next()?;
    at.parse().ok()
}

/// The entry ids that open items name. `lc` runs `spira-lc <args>` and answers its stdout.
pub fn held_by_open_items(
    lc: &dyn Fn(&[String]) -> Result<String, String>,
) -> Result<HashSet<String>, String> {
    let rows = |args: &[&str]| -> Result<Vec<serde_json::Value>, String> {
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        serde_json::from_str(lc(&args)?.trim()).map_err(|e| format!("spira-lc {args:?}: {e}"))
    };
    let text = |r: &serde_json::Value, k: &str| {
        r.get(k)
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| format!("spira-lc row has no {k}"))
    };
    let open = rows(&["list", "--live", "--bare"])?
        .iter()
        .map(|r| text(r, "bead_id"))
        .collect::<Result<HashSet<_>, _>>()?;
    let mut held = HashSet::new();
    for r in rows(&[
        "fact",
        "list",
        "--kinds",
        crate::fact_kind::SEND_BACK_LOGS.as_str(),
    ])? {
        if open.contains(&text(&r, "issue_id")?) {
            held.insert(text(&r, "new_value")?);
        }
    }
    Ok(held)
}

/// Writes `files` as a new entry and returns its id. Entries older than `keep_days` go, but not
/// one in `held`, which is asked only when some entry is that old.
pub fn keep(
    run: &Path,
    actor: &str,
    files: &[(String, Vec<u8>)],
    keep_days: u32,
    now: i64,
    held: &dyn Fn() -> Result<HashSet<String>, String>,
) -> Result<String, String> {
    plain_name(actor)?;
    for (name, _) in files {
        plain_name(name)?;
    }
    let dir = root(run);
    fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    prune(&dir, keep_days, now, held);
    for n in 0.. {
        let id = format!("{actor}-{now}-{n}");
        let entry = dir.join(&id);
        match fs::create_dir(&entry) {
            Ok(()) => {
                for (name, bytes) in files {
                    if let Err(e) = fs::write(entry.join(name), bytes) {
                        let _ = fs::remove_dir_all(&entry);
                        return Err(format!("{}: {e}", entry.join(name).display()));
                    }
                }
                return Ok(id);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("{}: {e}", entry.display())),
        }
    }
    unreachable!()
}

/// Keeps one text file as a new entry and returns the path it lives at.
pub fn keep_text(
    run: &Path,
    actor: &str,
    name: &str,
    text: &str,
    days: u32,
) -> Result<PathBuf, String> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let id = keep(
        run,
        actor,
        &[(name.to_string(), text.as_bytes().to_vec())],
        days,
        now,
        &|| held_by_open_items(&crate::ejection::cli),
    )?;
    Ok(root(run).join(id).join(name))
}

fn prune(dir: &Path, keep_days: u32, now: i64, held: &dyn Fn() -> Result<HashSet<String>, String>) {
    let cutoff = now - i64::from(keep_days) * DAY_SECS;
    let Ok(rd) = fs::read_dir(dir) else { return };
    let old: Vec<_> = rd
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_str()
                .and_then(epoch_of)
                .is_some_and(|at| at < cutoff)
        })
        .collect();
    if old.is_empty() {
        return;
    }
    let held = match held() {
        Ok(h) => h,
        Err(e) => {
            eprintln!("send-back logs not pruned, cannot tell which open items name them: {e}");
            return;
        }
    };
    for e in old {
        if !e.file_name().to_str().is_some_and(|n| held.contains(n)) {
            let _ = fs::remove_dir_all(e.path());
        }
    }
}

fn entry_dir(run: &Path, id: &str) -> Result<PathBuf, String> {
    plain_name(id)?;
    let d = root(run).join(id);
    if d.is_dir() {
        Ok(d)
    } else {
        Err(format!(
            "{id}: pruned (entries are kept SPIRA_SENDBACK_KEEP_DAYS days)"
        ))
    }
}

/// Each file of an entry with its size, by name.
pub fn list(run: &Path, id: &str) -> Result<Vec<(String, u64)>, String> {
    let d = entry_dir(run, id)?;
    let mut out: Vec<(String, u64)> = fs::read_dir(&d)
        .map_err(|e| format!("{}: {e}", d.display()))?
        .flatten()
        .filter(|e| e.path().is_file())
        .map(|e| {
            (
                e.file_name().to_string_lossy().into_owned(),
                e.metadata().map(|m| m.len()).unwrap_or(0),
            )
        })
        .collect();
    out.sort();
    Ok(out)
}

pub fn read(run: &Path, id: &str, file: &str) -> Result<Vec<u8>, String> {
    let d = entry_dir(run, id)?;
    plain_name(file)?;
    fs::read(d.join(file)).map_err(|e| format!("{id}/{file}: {e}"))
}

const EXCERPT_CAP: usize = 300;
const SHELL_CONTEXT: usize = 2;
const TEST_BLOCK_CAP: usize = 20;
/// A timed-out test's block holds its stall capture, which runs longer than a panic.
const TIMEOUT_BLOCK_CAP: usize = 200;
pub const NO_FAILURE_FOUND: &str =
    "(no failure lines matched; the last 80 lines of the output follow)";

/// The failure itself, not the output's tail: cargo's `---- test stdout ----` blocks, failures
/// list, `test result: FAILED` and `error: N target(s) failed`; or a shell suite's FAIL / not ok
/// lines with their context. Always a `FAIL ` line with its indented panic block, once per test.
/// The tail, announced as such, only when nothing matches.
pub fn failure_excerpt(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let mut keep = vec![false; lines.len()];
    let mut inside = false;
    let mut running: Option<usize> = None;
    for (i, l) in lines.iter().enumerate() {
        let t = l.trim_start();
        if t.starts_with("Running ") || t.starts_with("Doc-tests ") {
            running = Some(i);
        }
        let block = t.starts_with("---- ") && t.trim_end().ends_with(" ----");
        if block || (t == "failures:" && !inside) {
            if !inside {
                if let Some(r) = running.take() {
                    keep[r] = true;
                }
            }
            inside = true;
        }
        if t.starts_with("test result:") {
            if t.contains("FAILED") {
                keep[i] = true;
            }
            inside = false;
        } else if (t.starts_with("error: ")
            && t.contains("failed")
            && !t.starts_with("error: could not compile"))
            || (t.starts_with("error: could not compile") && t.contains("test"))
        {
            keep[i] = true;
        }
        if inside {
            keep[i] = true;
        }
    }
    let cargo = keep.iter().any(|k| *k);
    if !cargo {
        for (i, l) in lines.iter().enumerate() {
            if l.contains("FAIL") || l.trim_start().starts_with("not ok") {
                for k in keep
                    .iter_mut()
                    .take(lines.len().min(i + 1 + SHELL_CONTEXT))
                    .skip(i)
                {
                    *k = true;
                }
            }
        }
    }
    let mut seen: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let t = lines[i].trim_start();
        let cap = if t.starts_with("TIMEOUT ") {
            TIMEOUT_BLOCK_CAP
        } else {
            TEST_BLOCK_CAP
        };
        if !t.starts_with("FAIL ") && !t.starts_with("TIMEOUT ") {
            i += 1;
            continue;
        }
        let indent = lines[i].len() - t.len();
        let first = !seen.contains(&t);
        seen.push(t);
        i += 1;
        let mut end = i;
        while end < lines.len()
            && end - i < cap
            && !lines[end].trim().is_empty()
            && lines[end].len() - lines[end].trim_start().len() > indent
        {
            end += 1;
        }
        if first {
            keep[i - 1..end].iter_mut().for_each(|k| *k = true);
        }
        i = end;
    }
    let picked: Vec<&str> = lines
        .iter()
        .zip(&keep)
        .filter(|(_, k)| **k)
        .map(|(l, _)| *l)
        .collect();
    if picked.is_empty() {
        return format!("{NO_FAILURE_FOUND}\n{}", tail(text, 80));
    }
    if picked.len() > EXCERPT_CAP {
        return format!(
            "(failure excerpt cut to its last {EXCERPT_CAP} lines)\n{}",
            picked[picked.len() - EXCERPT_CAP..].join("\n")
        );
    }
    picked.join("\n")
}

pub fn tail(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> testkit::TempDir {
        testkit::TempDir::new(tag)
    }

    fn none() -> Result<HashSet<String>, String> {
        Ok(HashSet::new())
    }

    fn files() -> Vec<(String, Vec<u8>)> {
        vec![
            ("trial.out".into(), b"red \xff\n".to_vec()),
            ("sift.txt".into(), b"why".to_vec()),
        ]
    }

    #[test_id(td0q2gq)]
    #[test]
    fn a_timeout_block_keeps_a_stall_capture_at_its_largest() {
        let mut log = String::from("        TIMEOUT [   2.0s] (1/1) fx t::sleeper\n");
        for i in 0..64 {
            log.push_str(&format!(
                "                stall-capture: wchan: thread {i} t: pipe_read\n"
            ));
        }
        log.push_str("                stall-capture: wchan: 4 more threads not shown\n");
        for i in 0..20 {
            log.push_str(&format!("                stall-capture: io: line {i}\n"));
        }
        for i in 0..80 {
            log.push_str(&format!(
                "                stall-capture: backtrace: frame {i}\n"
            ));
        }
        log.push_str("                stall-capture: backtrace: 9 more lines not shown\n");
        log.push_str("\n  Cancelling due to test failure\n");
        let excerpt = failure_excerpt(&log);
        assert!(
            excerpt.contains("backtrace: 9 more lines not shown"),
            "{excerpt}"
        );
    }

    #[test_id(td8dzs0)]
    #[test]
    fn keep_writes_files_that_list_and_read_return_byte_for_byte() {
        let run = tmp("rt");
        let id = keep(run.path(), "gate", &files(), 7, 1000, &none).unwrap();
        assert_eq!(id, "gate-1000-0");
        assert_eq!(
            list(run.path(), &id).unwrap(),
            vec![("sift.txt".to_string(), 3), ("trial.out".to_string(), 6)]
        );
        assert_eq!(read(run.path(), &id, "trial.out").unwrap(), b"red \xff\n");
        assert_eq!(
            keep(run.path(), "gate", &files(), 7, 1000, &none).unwrap(),
            "gate-1000-1"
        );
    }

    #[test_id(t6uitvo)]
    #[test]
    fn an_entry_past_the_retention_is_removed_on_the_next_write_and_a_younger_one_kept() {
        let run = tmp("prune");
        let now = 100 * DAY_SECS;
        let old = keep(run.path(), "round", &files(), 7, now - 8 * DAY_SECS, &none).unwrap();
        let young = keep(
            run.path(),
            "batch-cut",
            &files(),
            7,
            now - 6 * DAY_SECS,
            &none,
        )
        .unwrap();
        keep(run.path(), "gate", &files(), 7, now, &none).unwrap();
        assert!(read(run.path(), &old, "sift.txt")
            .unwrap_err()
            .contains("pruned"));
        assert!(read(run.path(), &young, "sift.txt").is_ok());
    }

    #[test_id(tqm4v7a)]
    #[test]
    fn an_old_entry_stays_while_any_item_naming_it_is_open_and_goes_once_all_are_closed() {
        let run = tmp("held");
        let now = 100 * DAY_SECS;
        let id = keep(run.path(), "gate", &files(), 7, now - 8 * DAY_SECS, &none).unwrap();
        let write = |open: &[&str]| {
            let lc = |a: &[String]| -> Result<String, String> {
                Ok(match a[0].as_str() {
                    "list" => serde_json::json!(open
                        .iter()
                        .map(|b| serde_json::json!({ "bead_id": b }))
                        .collect::<Vec<_>>())
                    .to_string(),
                    _ => serde_json::json!([
                        { "issue_id": "sp-a", "new_value": id },
                        { "issue_id": "sp-b", "new_value": id },
                    ])
                    .to_string(),
                })
            };
            keep(run.path(), "gate", &files(), 7, now, &|| {
                held_by_open_items(&lc)
            })
            .unwrap();
        };
        write(&["sp-a", "sp-b"]);
        write(&["sp-b"]);
        assert!(read(run.path(), &id, "sift.txt").is_ok());
        keep(run.path(), "gate", &files(), 7, now, &|| {
            Err("store down".into())
        })
        .unwrap();
        assert!(read(run.path(), &id, "sift.txt").is_ok());
        write(&["sp-other"]);
        assert!(read(run.path(), &id, "sift.txt").is_err());
    }

    #[test_id(ta4frk6)]
    #[test]
    fn read_refuses_an_id_or_file_that_climbs_out_of_the_store() {
        let run = tmp("esc");
        let id = keep(run.path(), "gate", &files(), 7, 5, &none).unwrap();
        assert!(read(run.path(), "../x", "trial.out").is_err());
        assert!(read(run.path(), &id, "../../etc").is_err());
        assert!(read(run.path(), &id, "a/b").is_err());
        assert!(list(run.path(), "../x").is_err());
    }
}
