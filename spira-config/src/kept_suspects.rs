//! Suspects a faulted pass could not tell apart: `<run>/batcher-kept-suspects/<repo>.json`, a
//! list of sets. While a set stands, no cut of the repo takes two of its members into one round;
//! it lifts when one of its members is settled, never on a clock.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct KeptSet {
    pub round: String,
    pub members: Vec<String>,
}

pub fn path(run: &Path, repo: &str) -> PathBuf {
    run.join("batcher-kept-suspects")
        .join(format!("{repo}.json"))
}

pub fn read(run: &Path, repo: &str) -> Vec<KeptSet> {
    fs::read_to_string(path(run, repo))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn write(run: &Path, repo: &str, sets: &[KeptSet]) -> Result<(), String> {
    let p = path(run, repo);
    if sets.is_empty() {
        return match fs::remove_file(&p) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(format!("{}: {e}", p.display()))
            }
            _ => Ok(()),
        };
    }
    fs::create_dir_all(p.parent().expect("a record path has a parent"))
        .map_err(|e| format!("{}: {e}", p.display()))?;
    let body = serde_json::to_string(sets).map_err(|e| e.to_string())?;
    let tmp = p.with_extension(format!("tmp{}", std::process::id()));
    fs::write(&tmp, body).map_err(|e| format!("{}: {e}", tmp.display()))?;
    fs::rename(&tmp, &p).map_err(|e| format!("{}: {e}", p.display()))
}

/// Records `set`; the same members kept again replace the earlier round's entry.
pub fn keep(run: &Path, repo: &str, set: KeptSet) -> Result<(), String> {
    let mut sets = read(run, repo);
    sets.retain(|s| s.members != set.members);
    sets.push(set);
    write(run, repo, &sets)
}

/// Lifts every set `id` belongs to: a member ejected, or one whose pass ended with a verdict.
pub fn settle(run: &Path, repo: &str, id: &str) -> Result<(), String> {
    let sets = read(run, repo);
    let kept: Vec<KeptSet> = sets
        .iter()
        .filter(|s| !s.members.iter().any(|m| m == id))
        .cloned()
        .collect();
    if kept.len() == sets.len() {
        return Ok(());
    }
    write(run, repo, &kept)
}

/// The sets still standing when `waiting` is every id the repo's queue still holds: a set with a
/// member that landed or left the queue is lifted from the record.
pub fn standing(run: &Path, repo: &str, waiting: &BTreeSet<String>) -> Vec<KeptSet> {
    let sets = read(run, repo);
    let (kept, lifted): (Vec<KeptSet>, Vec<KeptSet>) = sets
        .into_iter()
        .partition(|s| s.members.iter().all(|m| waiting.contains(m)));
    if !lifted.is_empty() {
        if let Err(e) = write(run, repo, &kept) {
            eprintln!(
                "kept-suspects {repo}: lifted sets not removed ({e}); they lift again next cut"
            );
        }
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(round: &str, ids: &[&str]) -> KeptSet {
        KeptSet {
            round: round.into(),
            members: ids.iter().map(|i| i.to_string()).collect(),
        }
    }

    fn waiting(ids: &[&str]) -> BTreeSet<String> {
        ids.iter().map(|i| i.to_string()).collect()
    }

    #[test_id(tkp0001)]
    #[test]
    fn a_kept_set_round_trips_and_the_same_members_kept_again_replace_it() {
        let run = testkit::TempDir::new("kept-suspects");
        assert!(read(run.path(), "r").is_empty());
        keep(run.path(), "r", set("r1", &["sp-a", "sp-b"])).unwrap();
        keep(run.path(), "r", set("r2", &["sp-a", "sp-b"])).unwrap();
        assert_eq!(read(run.path(), "r"), vec![set("r2", &["sp-a", "sp-b"])]);
        assert!(read(run.path(), "other").is_empty());
    }

    #[test_id(tkp0002)]
    #[test]
    fn a_set_lifts_when_a_member_is_ejected_or_its_pass_ends_with_a_verdict() {
        let run = testkit::TempDir::new("kept-suspects");
        keep(run.path(), "r", set("r1", &["sp-a", "sp-b"])).unwrap();
        keep(run.path(), "r", set("r1", &["sp-c", "sp-d"])).unwrap();
        settle(run.path(), "r", "sp-a").unwrap();
        assert_eq!(read(run.path(), "r"), vec![set("r1", &["sp-c", "sp-d"])]);
        settle(run.path(), "r", "sp-z").unwrap();
        assert_eq!(read(run.path(), "r").len(), 1);
    }

    #[test_id(tkp0003)]
    #[test]
    fn a_set_lifts_when_a_member_landed_or_left_the_queue() {
        let run = testkit::TempDir::new("kept-suspects");
        keep(run.path(), "r", set("r1", &["sp-a", "sp-b"])).unwrap();
        let all = waiting(&["sp-a", "sp-b", "sp-c"]);
        assert_eq!(standing(run.path(), "r", &all).len(), 1);
        let landed = waiting(&["sp-b", "sp-c"]);
        assert!(standing(run.path(), "r", &landed).is_empty());
        assert!(
            read(run.path(), "r").is_empty(),
            "the lifted set is gone from the record"
        );
        assert!(!path(run.path(), "r").exists());
    }
}
