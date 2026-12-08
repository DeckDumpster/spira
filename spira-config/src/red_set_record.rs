//! The members and tips of a forge batch abandoned with an unattributed red: `<run>/batcher-red-sets/<repo>`,
//! first line `pr <n>`, then `<id> <tip>` per member in batch order. The cut halves it.

use std::fs;
use std::path::{Path, PathBuf};

pub type Set = (String, Vec<(String, String)>);

pub fn path(run: &Path, repo: &str) -> PathBuf {
    run.join("batcher-red-sets").join(repo)
}

/// Replaces the repo's record.
pub fn write(
    run: &Path,
    repo: &str,
    pr: &str,
    members: &[(String, String)],
) -> std::io::Result<()> {
    let p = path(run, repo);
    fs::create_dir_all(p.parent().expect("a record path has a parent"))?;
    let mut text = format!("pr {pr}\n");
    for (id, tip) in members {
        text.push_str(&format!("{id} {tip}\n"));
    }
    let tmp = p.with_extension(format!("tmp{}", std::process::id()));
    fs::write(&tmp, text)?;
    fs::rename(&tmp, &p)
}

pub fn read(run: &Path, repo: &str) -> Option<Set> {
    let text = fs::read_to_string(path(run, repo)).ok()?;
    let mut lines = text.lines();
    let pr = lines.next()?.strip_prefix("pr ")?.trim().to_string();
    let members = lines
        .map(|l| {
            let mut f = l.split_whitespace();
            Some((f.next()?.to_string(), f.next()?.to_string()))
        })
        .collect::<Option<Vec<_>>>()?;
    Some((pr, members))
}

pub fn remove(run: &Path, repo: &str) {
    let _ = fs::remove_file(path(run, repo));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tykm1yu)]
    #[test]
    fn a_red_set_round_trips_and_a_second_write_replaces_the_first() {
        let run = testkit::TempDir::new("red-set-record");
        assert_eq!(read(run.path(), "r"), None);
        let a = vec![
            ("sp-a".to_string(), "t1".to_string()),
            ("sp-b".to_string(), "t2".to_string()),
        ];
        write(run.path(), "r", "715", &a).unwrap();
        assert_eq!(read(run.path(), "r"), Some(("715".to_string(), a)));
        let b = vec![("sp-c".to_string(), "t3".to_string())];
        write(run.path(), "r", "716", &b).unwrap();
        assert_eq!(read(run.path(), "r"), Some(("716".to_string(), b)));
        remove(run.path(), "r");
        assert_eq!(read(run.path(), "r"), None);
        remove(run.path(), "r");
        fs::create_dir_all(path(run.path(), "r").parent().unwrap()).unwrap();
        fs::write(path(run.path(), "r"), "pr 7\nsp-a t1\nsp-b\n").unwrap();
        assert_eq!(
            read(run.path(), "r"),
            None,
            "a malformed member line makes the record unreadable"
        );
    }
}
