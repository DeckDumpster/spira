//! The paths the workspace crates' sources read, from the committed trees of a round: the base's,
//! and each member's changed `.rs` files at its tip, so a read a member adds counts.

use std::collections::HashMap;

use source_reads::{Crate, Reads};

use crate::io::Repo;

const CHUNK: usize = 400;

fn git(repo: &Repo, args: &[&str]) -> Option<Vec<u8>> {
    let o = crate::gitport::output(
        spira_config::bounded::bounded("git")
            .arg("-C")
            .arg(&repo.path)
            .args(args),
    )
    .ok()?;
    o.status.success().then_some(o.stdout)
}

/// The content of each of `paths` at `rev`, through `git cat-file --batch`; a path missing there
/// is absent from the answer.
fn blobs(repo: &Repo, rev: &str, paths: &[String]) -> HashMap<String, Vec<u8>> {
    let mut out = HashMap::new();
    for chunk in paths.chunks(CHUNK) {
        let ask: String = chunk.iter().map(|p| format!("{rev}:{p}\n")).collect();
        let Ok((child, fed)) = crate::gitport::start_fed(
            spira_config::bounded::bounded("git")
                .arg("-C")
                .arg(&repo.path)
                .args(["cat-file", "--batch"])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped()),
            ask.as_bytes(),
        ) else {
            continue;
        };
        if fed.is_err() {
            continue;
        }
        let Ok(done) = child.wait_with_output() else {
            continue;
        };
        let mut rest = done.stdout.as_slice();
        for p in chunk {
            let Some(eol) = rest.iter().position(|&b| b == b'\n') else {
                break;
            };
            let head = String::from_utf8_lossy(&rest[..eol]).into_owned();
            rest = &rest[eol + 1..];
            let size = head
                .split_whitespace()
                .nth(2)
                .and_then(|n| n.parse::<usize>().ok());
            let Some(size) = size.filter(|n| rest.len() >= *n) else {
                continue;
            };
            out.insert(p.clone(), rest[..size].to_vec());
            rest = rest.get(size + 1..).unwrap_or_default();
        }
    }
    out
}

fn rs_only(paths: impl IntoIterator<Item = String>) -> Vec<String> {
    paths.into_iter().filter(|p| p.ends_with(".rs")).collect()
}

/// The reads of the tree at `base`, plus those of each member's changed `.rs` files at its tip.
/// A tree git cannot list reads nothing: attribution then falls back to the paths a red names.
pub fn reads(repo: &Repo, base: &str, members: &[(String, Vec<String>)]) -> Reads {
    let Some(listing) = git(repo, &["ls-tree", "-r", "--name-only", base]) else {
        return Reads::default();
    };
    let files: Vec<String> = String::from_utf8_lossy(&listing)
        .lines()
        .map(str::to_string)
        .collect();
    let crates: Vec<Crate> = files
        .iter()
        .filter_map(|f| f.strip_suffix("/Cargo.toml"))
        .map(|dir| Crate {
            name: dir.into(),
            dir: dir.into(),
        })
        .collect();
    let rs = rs_only(files);
    let held = blobs(repo, base, &rs);
    let mut all = Reads::scan_files(&crates, rs, |f| held.get(f).cloned());
    for (tip, paths) in members {
        let changed = rs_only(paths.iter().cloned());
        let held = blobs(repo, tip, &changed);
        all = all.merged(Reads::scan_files(&crates, changed, |f| {
            held.get(f).cloned()
        }));
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_test_id::test_id;

    fn repo_with(files: &[(&str, &str)]) -> (testkit::TempDir, Repo) {
        let t = testkit::TempDir::new("tree-reads");
        testkit::git(t.path(), &["init", "-q", "-b", "main"]);
        for (rel, text) in files {
            let p = t.path().join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }
        testkit::git(t.path(), &["add", "-A"]);
        testkit::git(
            t.path(),
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.test",
                "commit",
                "-q",
                "-m",
                "base",
            ],
        );
        let repo = Repo {
            name: "r".into(),
            path: t.path().to_path_buf(),
            base: "main".into(),
            forge: t.path().to_path_buf(),
            land: crate::io::Land::Local,
        };
        (t, repo)
    }

    #[test_id(t76pci4)]
    #[test]
    fn a_crates_committed_source_that_reads_another_crates_file_is_found_from_git() {
        let (_t, repo) = repo_with(&[
            ("a/Cargo.toml", "[package]\nname = \"a\"\n"),
            ("a/src/x.rs", ""),
            ("b/Cargo.toml", "[package]\nname = \"b\"\n"),
            (
                "b/tests/t.rs",
                "fn f() { let _ = include_str!(\"../../a/src/x.rs\"); }\n",
            ),
        ]);
        let got = reads(&repo, "main", &[]);
        assert_eq!(got.reader_dirs_of("a/src/x.rs"), ["b"]);
    }
}
