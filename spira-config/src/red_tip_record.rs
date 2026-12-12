//! The two records of a red tip. The batcher's, of the tip a red was attributed to:
//! `<run>/batcher-red-tips/<repo>/<id>`, first word the tip. The queue's, of the tips a batch
//! turned red: `<queue_dir>/<repo>/red-tips`, a `<id> <tip>` line each. The cut and the queue's
//! admission read the second through [`batch_red_at`], so neither names what the other refuses.

use std::fs;
use std::path::{Path, PathBuf};

pub const BATCH_RED_FILE: &str = "red-tips";

/// Whether `id` at `tip`, or an abbreviation of it either way round, went red in a batch.
pub fn batch_red_at(queue_dir: &Path, repo: &str, id: &str, tip: &str) -> bool {
    let text = fs::read_to_string(queue_dir.join(repo).join(BATCH_RED_FILE)).unwrap_or_default();
    text.lines().any(|l| {
        l.split_once(' ').is_some_and(|(i, t)| {
            i == id && !t.is_empty() && (tip.starts_with(t) || t.starts_with(tip))
        })
    })
}

pub fn path(run: &Path, repo: &str, id: &str) -> PathBuf {
    run.join("batcher-red-tips").join(repo).join(id)
}

/// Removes `id`'s record when it names `tip` or an abbreviation of it either way round, as the queue's own red row is matched.
pub fn forget(run: &Path, repo: &str, id: &str, tip: &str) -> std::io::Result<()> {
    let p = path(run, repo, id);
    let Ok(text) = fs::read_to_string(&p) else {
        return Ok(());
    };
    match text.split_whitespace().next() {
        Some(t) if !tip.is_empty() && (t.starts_with(tip) || tip.starts_with(t)) => {
            fs::remove_file(&p)
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tqok0s8)]
    #[test]
    fn forget_removes_only_a_record_naming_that_tip() {
        let run = testkit::TempDir::new("red-tip-record");
        let p = path(run.path(), "r", "sp-a");
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, "t1 filed\n").unwrap();
        forget(run.path(), "r", "sp-a", "t9").unwrap();
        assert!(p.exists(), "another tip's record stays");
        forget(run.path(), "r", "sp-a", "").unwrap();
        assert!(p.exists(), "an empty tip names nothing");
        fs::write(&p, "abcdef1 filed\n").unwrap();
        forget(run.path(), "r", "sp-a", "abcd").unwrap();
        assert!(!p.exists(), "an abbreviated tip clears the full record");
        fs::write(&p, "abcd\n").unwrap();
        forget(run.path(), "r", "sp-a", "abcdef1").unwrap();
        assert!(!p.exists());
        forget(run.path(), "r", "sp-a", "abcd").unwrap();
    }
}
