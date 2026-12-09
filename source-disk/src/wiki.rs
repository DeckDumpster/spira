//! The wiki checkout's changed paths and their mtimes. A path that no longer exists has none and
//! is left out; an unset wiki is empty.

use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

use decider::Wiki;
use serde::Deserialize;
use task_kernel::git_read::git;

#[derive(Deserialize)]
struct Input {
    wiki: PathBuf,
}

/// The paths of `git status --porcelain -z`: `XY path\0`, with a rename or copy followed by its
/// origin record, which is not a path of its own.
pub fn porcelain_paths(raw: &[u8]) -> Vec<Vec<u8>> {
    let mut recs = raw.split(|b| *b == 0).filter(|r| !r.is_empty());
    let mut paths = vec![];
    while let Some(rec) = recs.next() {
        if rec.len() < 4 {
            continue;
        }
        if matches!(rec[0], b'R' | b'C') {
            recs.next();
        }
        paths.push(rec[3..].to_vec());
    }
    paths
}

/// The `wiki.dirty` fact for the message `input`, as the JSON the scheduler hands its decider.
pub fn wiki_dirty(input: &str) -> Result<String, String> {
    let Input { wiki } =
        serde_json::from_str(input).map_err(|e| format!("wiki.dirty input: {e}"))?;
    let mut snap = Wiki {
        wiki: wiki.display().to_string(),
        ..Default::default()
    };
    if !wiki.as_os_str().is_empty() {
        let is_repo = match spira_config::git_refs::git_dirs(&wiki)
            .filter(|(gitdir, _)| gitdir.join("HEAD").is_file())
        {
            Some(_) => true,
            None => git(&wiki, &["rev-parse", "--git-dir"])?.0 == Some(0),
        };
        if is_repo {
            let read = || -> Result<Vec<u8>, String> {
                let (code, raw) = git(
                    &wiki,
                    &["status", "--porcelain", "-z", "--untracked-files=all"],
                )?;
                if code != Some(0) {
                    return Err(format!("git status exited {code:?}"));
                }
                Ok(raw)
            };
            let raw = match spira_config::git_refs::worktree_digest(&wiki) {
                Some(digest) => {
                    spira_config::git_refs::held(&wiki, "status", &digest.to_string(), read)?
                }
                None => read()?,
            };
            for path in porcelain_paths(&raw) {
                let mtime = std::fs::metadata(wiki.join(std::ffi::OsStr::from_bytes(&path)))
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
                if let Some(d) = mtime {
                    snap.dirty
                        .push((String::from_utf8_lossy(&path).into_owned(), d.as_secs()));
                }
            }
        } else {
            snap.not_repo = true;
        }
    }
    serde_json::to_string(&snap).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tf8t3h2)]
    #[test]
    fn porcelain_rename_records_name_the_new_path_only() {
        let raw = b"R  new\0old\0 M kept\0";
        assert_eq!(
            porcelain_paths(raw),
            vec![b"new".to_vec(), b"kept".to_vec()]
        );
    }

    #[test_id(tkshic6)]
    #[test]
    fn an_unset_wiki_is_an_empty_snapshot() {
        assert_eq!(
            serde_json::from_str::<Wiki>(&wiki_dirty(r#"{"wiki":""}"#).unwrap()).unwrap(),
            Wiki::default()
        );
    }
}
