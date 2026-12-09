//! `~/.local/bin` symlinks into the harness (the releases directory, the pinned tool
//! environment) whose target no longer exists. `release activate` removes them; `doctor`
//! reports them.

use std::io;
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dangling {
    pub link: PathBuf,
    pub target: PathBuf,
}

fn lexical(path: &Path) -> PathBuf {
    path.components().fold(PathBuf::new(), |mut p, c| {
        match c {
            Component::ParentDir if p.file_name().is_some() => {
                p.pop();
            }
            Component::CurDir => {}
            c => p.push(c),
        }
        p
    })
}

/// Each symlink directly in `bin` whose target lies under one of `roots` and does not exist.
/// `Err` when `bin` cannot be read: an empty answer always means the directory was walked.
pub fn scan(bin: &Path, roots: &[PathBuf]) -> io::Result<Vec<Dangling>> {
    let roots: Vec<PathBuf> = roots.iter().map(|r| lexical(r)).collect();
    let mut found = Vec::new();
    for entry in std::fs::read_dir(bin)? {
        let link = entry?.path();
        let Ok(target) = std::fs::read_link(&link) else {
            continue;
        };
        let resolved = lexical(&bin.join(&target));
        if roots.iter().any(|r| resolved.starts_with(r)) && !link.exists() {
            found.push(Dangling { link, target });
        }
    }
    found.sort_by(|a, b| a.link.cmp(&b.link));
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_test_id::test_id;
    use std::os::unix::fs::symlink;

    #[test_id(trx56xr)]
    #[test]
    fn scan_names_only_dangling_links_into_a_root() {
        let t = testkit::TempDir::new("dangling-scan");
        let (bin, rel, other) = (t.join("bin"), t.join("rel"), t.join("other"));
        for d in [&bin, &rel, &other] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(rel.join("live"), "").unwrap();
        symlink(rel.join("gone"), bin.join("gone")).unwrap();
        symlink(rel.join("live"), bin.join("live")).unwrap();
        symlink(other.join("gone"), bin.join("elsewhere")).unwrap();
        std::fs::write(bin.join("plain"), "").unwrap();
        let got = scan(&bin, std::slice::from_ref(&rel)).unwrap();
        assert_eq!(
            got,
            [Dangling {
                link: bin.join("gone"),
                target: rel.join("gone")
            }]
        );
    }

    #[test_id(tp3k5yu)]
    #[test]
    fn scan_of_an_unreadable_directory_is_an_error_not_an_empty_answer() {
        let t = testkit::TempDir::new("dangling-scan-missing");
        assert!(scan(&t.join("absent"), &[t.join("rel")]).is_err());
    }
}
