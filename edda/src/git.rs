//! A repository's commits. The parent graph is what connects them: a commit is because of its
//! parents, and names nothing else.

use crate::entry::{about_of, words, Class, Entry};
use serde_json::json;
use std::collections::HashSet;
use std::path::Path;

fn git(root: &Path, args: &[&str]) -> Result<String, String> {
    let mut cmd = spira_config::bounded::bounded("git");
    cmd.arg("-C").arg(root).args(args);
    let out = cmd.output().map_err(|e| format!("git: {e}"))?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr);
        return Err(format!("git in {}: {}", root.display(), why.trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

const FORMAT: &str = "--format=%x01%H%x00%P%x00%ct%x00%an%x00%B";

pub fn id(repo: &str, sha: &str) -> String {
    format!("git:{repo}:{sha}")
}

/// The commits `git log` answers for `range` (its own arguments).
pub fn log(root: &Path, repo: &str, range: &[&str]) -> Result<String, String> {
    let mut args = vec!["log", FORMAT];
    args.extend(range);
    git(root, &args).map_err(|e| format!("{repo}: {e}"))
}

pub fn entries(repo: &str, log: &str, known: &HashSet<String>) -> Vec<Entry> {
    log.split('\u{1}')
        .filter_map(|record| {
            let mut f = record.splitn(5, '\0');
            let (sha, parents, secs, author, message) =
                (f.next()?, f.next()?, f.next()?, f.next()?, f.next()?);
            let mut about = vec![sha.to_string(), repo.to_string()];
            about.extend(
                words(message)
                    .filter(|w| known.contains(*w))
                    .map(str::to_string),
            );
            let id = id(repo, sha);
            Some(Entry {
                writer: id.clone(),
                n: 0,
                class: Class::Done,
                because: parents
                    .split_whitespace()
                    .map(|p| self::id(repo, p))
                    .collect(),
                seen: None,
                at: secs.parse::<u64>().ok().map(|s| s * 1000),
                who: author.to_string(),
                about: about_of(about),
                what: json!({"kind": "commit", "repo": repo, "message": message.trim_end()}),
                id,
            })
        })
        .collect()
}

/// Of `shas`, those the repository holds no object for.
pub fn absent(root: &Path, shas: &[String]) -> Result<Vec<String>, String> {
    let mut args = vec!["rev-list", "--no-walk", "--ignore-missing"];
    args.extend(shas.iter().map(String::as_str));
    let out = git(root, &args)?;
    let held: HashSet<&str> = out.lines().collect();
    Ok(shas
        .iter()
        .filter(|s| !held.contains(s.as_str()))
        .cloned()
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_test_id::test_id;

    #[test_id(t4r41m0)]
    #[test]
    fn a_commit_is_because_of_its_parents_and_about_what_its_message_names() {
        let log = "\u{1}ccc\x00aaa bbb\x007\x00ann\x00land it-1\n\nbody\n";
        let got = entries("r", log, &HashSet::from(["it-1".to_string()]));
        assert_eq!(got[0].because, ["git:r:aaa", "git:r:bbb"]);
        assert_eq!(got[0].about, ["ccc", "it-1", "r"]);
        assert_eq!(got[0].at, Some(7000));
    }
}
