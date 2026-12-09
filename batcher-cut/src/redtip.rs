//! The tips a red was attributed to. A member whose tip is unchanged since such a red is left out
//! of the cut, whether or not the eject that followed was accepted (law-a-retry-must-change-an-input).

use std::fs;
use std::path::{Path, PathBuf};

use batcher::core::Member;

fn file(run: &Path, repo: &str, id: &str) -> PathBuf {
    spira_config::red_tip_record::path(run, repo, id)
}

fn read(run: &Path, repo: &str, id: &str) -> Option<(String, bool)> {
    let text = fs::read_to_string(file(run, repo, id)).ok()?;
    let mut f = text.split_whitespace();
    Some((f.next()?.to_string(), f.next() == Some("filed")))
}

/// Records that a red was attributed to `id` at `tip`. A new tip replaces the old record.
pub fn record(run: &Path, repo: &str, id: &str, tip: &str) {
    if read(run, repo, id).is_some_and(|(t, _)| t == tip) {
        return;
    }
    let path = file(run, repo, id);
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    if let Err(e) = fs::write(&path, format!("{tip}\n")) {
        eprintln!("batcher {repo}: red at {tip} of {id} not recorded ({e}); it may be cut again unchanged");
    }
}

/// Marks `id`'s record filed, once its note has been left.
pub fn mark_filed(run: &Path, repo: &str, id: &str, tip: &str) {
    if let Err(e) = fs::write(file(run, repo, id), format!("{tip} filed\n")) {
        eprintln!("batcher {repo}: {id} not marked filed ({e}); it will be noted again");
    }
}

/// Splits `pool` into the members to cut and the ids withheld because their tip is the one a red
/// was attributed to. A withheld id comes back with `true` the first time only, which is when it is to be filed.
pub fn withhold(
    run: &Path,
    repo: &str,
    pool: Vec<Member>,
) -> (Vec<Member>, Vec<(String, String, bool)>) {
    let mut kept = Vec::new();
    let mut withheld = Vec::new();
    for m in pool {
        match read(run, repo, &m.id) {
            Some((tip, filed)) if tip == m.tip => {
                withheld.push((m.id, tip, !filed));
            }
            Some(_) => {
                let _ = fs::remove_file(file(run, repo, &m.id));
                kept.push(m);
            }
            None => kept.push(m),
        }
    }
    (kept, withheld)
}

