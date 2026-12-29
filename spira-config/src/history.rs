//! Where a finished item's files go. The run folder is listed to find what is live, so what is
//! finished moves to `<run>/history/<id>/`. Nothing lists `history/`: a reader goes to one item's
//! folder by id, or reads the index of its sagas.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

pub const DIR: &str = "history";
/// One `<id>/<name>` line per saga moved, for the reader that wants every session.
const SAGAS: &str = "sagas";

pub fn dir(run: &Path) -> PathBuf {
    run.join(DIR)
}

/// The folder that holds `id`'s session files: the run folder while it has a saga or a raw log
/// there, else the item's history folder if it has one.
pub fn home(run: &Path, id: &str) -> PathBuf {
    let here = ["saga", "log"]
        .iter()
        .any(|x| run.join(format!("{id}.{x}")).exists());
    let past = dir(run).join(id);
    if !here && past.is_dir() {
        past
    } else {
        run.to_path_buf()
    }
}

/// The item a file directly under the run folder belongs to, by its name: `<id>.*`,
/// `dwarf-<rune>-<id>.*`, `hold-<id>.*` and `cockpit-dwarf-<id>.*`.
pub fn item_of<'a>(prefix: &str, name: &'a str) -> Option<&'a str> {
    let head = format!("{prefix}-");
    let start = if name.starts_with(&head) {
        0
    } else if ["dwarf-", "hold-", "cockpit-dwarf-"]
        .iter()
        .any(|p| name.starts_with(p))
    {
        name.find(&format!("-{head}"))? + 1
    } else {
        return None;
    };
    let rest = &name[start..];
    let span = |from: usize, ok: fn(&char) -> bool| {
        from + rest[from..]
            .chars()
            .take_while(ok)
            .map(char::len_utf8)
            .sum::<usize>()
    };
    let mut end = span(head.len(), char::is_ascii_alphanumeric);
    if end == head.len() {
        return None;
    }
    // Child parts, `.1`: digits followed by another part or the end.
    while rest[end..].starts_with('.') {
        let next = span(end + 1, char::is_ascii_digit);
        if next == end + 1 || !(next == rest.len() || rest[next..].starts_with('.')) {
            break;
        }
        end = next;
    }
    (end == rest.len() || rest[end..].starts_with('.')).then(|| &rest[..end])
}

/// Every name directly under `run` that belongs to an item, from one listing.
pub fn by_item(run: &Path, prefix: &str) -> std::io::Result<BTreeMap<String, Vec<String>>> {
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for e in std::fs::read_dir(run)? {
        let Ok(name) = e?.file_name().into_string() else {
            continue;
        };
        if let Some(id) = item_of(prefix, &name) {
            out.entry(id.to_string()).or_default().push(name);
        }
    }
    Ok(out)
}

/// Whether `names` hold a record of somebody working the item: only then is liveness worth
/// asking, and asking lists the run folder.
pub fn has_holder_record(names: &[String]) -> bool {
    names
        .iter()
        .any(|n| n.starts_with("dwarf-") || n.starts_with("hold-"))
}

/// Whether `names` hold a session: something ship-pass has to ship.
pub fn has_session(names: &[String]) -> bool {
    names
        .iter()
        .any(|n| n.ends_with(".saga") || n.ends_with(".log") || n.ends_with(".jsonl"))
}

/// Whether a raw log ship-pass has yet to remove is among `names` of `id`.
pub fn has_raw_log(id: &str, names: &[String]) -> bool {
    let own = format!("{id}.log");
    names.iter().any(|n| n.ends_with(".jsonl") || *n == own)
}

/// Move `names` of `id` out of the run folder, answering what moved as (from, to). A name already
/// in the history folder is an error and stays in the run folder: nothing is overwritten.
pub fn retire(run: &Path, id: &str, names: &[String]) -> std::io::Result<Vec<(PathBuf, PathBuf)>> {
    let to = dir(run).join(id);
    std::fs::create_dir_all(&to)?;
    let mut index = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir(run).join(SAGAS))?;
    let mut moved = Vec::new();
    for name in names {
        let (from, dest) = (run.join(name), to.join(name));
        if dest.symlink_metadata().is_ok() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!("{} is already there", dest.display()),
            ));
        }
        if name.ends_with(".saga") {
            writeln!(index, "{id}/{name}")?;
        }
        std::fs::rename(&from, &dest)?;
        moved.push((from, dest));
    }
    Ok(moved)
}

/// Bring a reopened item's files back, so its next session appends to what it had.
pub fn restore(run: &Path, id: &str) -> std::io::Result<()> {
    let past = dir(run).join(id);
    let entries = match std::fs::read_dir(&past) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    for e in entries {
        let e = e?;
        let back = run.join(e.file_name());
        if back.symlink_metadata().is_err() {
            std::fs::rename(e.path(), back)?;
        }
    }
    Ok(())
}

/// The sagas in history as (stem, path), from the index; no folder is listed.
pub fn sagas(run: &Path) -> std::io::Result<Vec<(String, PathBuf)>> {
    let text = match std::fs::read_to_string(dir(run).join(SAGAS)) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut out: BTreeMap<String, PathBuf> = BTreeMap::new();
    for line in text.lines() {
        let path = dir(run).join(line);
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .map(str::to_string);
        if let (Some(stem), true) = (stem, path.is_file()) {
            out.insert(stem, path);
        }
    }
    Ok(out.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    // covers: UC-dwarf-execution-29
    #[test_id(thist01)]
    #[test]
    fn a_name_names_its_item() {
        for (name, want) in [
            ("zz-ab1.log", Some("zz-ab1")),
            ("zz-ab1.task.md", Some("zz-ab1")),
            ("zz-ab1.review-2.jsonl", Some("zz-ab1")),
            ("zz-ab1.3.saga", Some("zz-ab1.3")),
            ("zz-ab1", Some("zz-ab1")),
            ("dwarf-builder-zz-ab1.pid", Some("zz-ab1")),
            ("hold-zz-ab1.unit", Some("zz-ab1")),
            ("cockpit-dwarf-zz-ab1.cache", Some("zz-ab1")),
            ("landing.log", None),
            ("zz-.log", None),
            ("release-activate-zz.log", None),
        ] {
            assert_eq!(item_of("zz", name), want, "{name}");
        }
    }

    // covers: UC-dwarf-execution-29
    #[test_id(thist02)]
    #[test]
    fn a_retired_item_is_found_and_comes_back() {
        let t = testkit::TempDir::new("history");
        let run = t.path();
        std::fs::write(run.join("zz-a.saga"), "s").unwrap();
        std::fs::write(run.join("zz-a.log"), "l").unwrap();
        let names = by_item(run, "zz").unwrap().remove("zz-a").unwrap();
        assert_eq!(retire(run, "zz-a", &names).unwrap().len(), 2);
        assert!(by_item(run, "zz").unwrap().is_empty());
        assert_eq!(home(run, "zz-a"), dir(run).join("zz-a"));
        assert_eq!(
            sagas(run).unwrap(),
            [("zz-a".to_string(), dir(run).join("zz-a/zz-a.saga"))]
        );
        restore(run, "zz-a").unwrap();
        assert_eq!(home(run, "zz-a"), run);
        assert_eq!(std::fs::read_to_string(run.join("zz-a.log")).unwrap(), "l");
        assert!(sagas(run).unwrap().is_empty());
    }
}
