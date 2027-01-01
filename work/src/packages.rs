//! The locked npm packages of a boxed session's checks. The host fetches them into an npm cache from
//! the lock files where the branch forked from the landing ref, which the session cannot have
//! changed; the checks install from a read-only copy of it, without the network.

use std::path::{Component, Path, PathBuf};

use testenv::confined::git;

const LOCK: &str = "package-lock.json";
const MANIFEST: &str = "package.json";
const FETCH_SECS: &str = "600";

/// Whether any row runs npm, so that the host has packages to fetch.
pub fn wanted(rows: &[habits::config::Check]) -> bool {
    rows.iter()
        .flat_map(|r| r.run.split_whitespace())
        .any(|word| {
            matches!(
                Path::new(word).file_name().and_then(|n| n.to_str()),
                Some("npm" | "npx")
            )
        })
}

fn is_lock(path: &str) -> bool {
    let path = Path::new(path);
    path.file_name().is_some_and(|n| n == LOCK)
        && !path.components().any(|c| c.as_os_str() == "node_modules")
}

fn locks(listed: &str) -> impl Iterator<Item = &str> {
    listed.split('\0').filter(|p| is_lock(p))
}

/// The npm cache holding what `commit`'s checks install, made below `dir`; `None` when it locks
/// nothing. `npm` is looked up in `path`, which is all the host environment it is given.
pub fn fetch(
    repo: &Path,
    landed: Option<&str>,
    commit: &str,
    dir: &Path,
    path: &[PathBuf],
) -> Result<Option<PathBuf>, String> {
    let at = |args: &[&str]| git(repo, &[], args);
    let landed = landed
        .ok_or("needs npm packages, and the host cannot read the repository's landing ref")?;
    let base = at(&["merge-base", landed, commit])?;
    let diff = at(&["diff", "--name-only", "--no-renames", "-z", &base, commit])?;
    let changed: Vec<&str> = locks(&diff).collect();
    if !changed.is_empty() {
        return Err(format!(
            "needs npm packages, which the host fetches only from lock files already on the landing ref, and this branch changes {}; say so with `work blocked`",
            changed.join(", ")
        ));
    }
    let tree = at(&["ls-tree", "-r", "--full-tree", "--name-only", "-z", &base])?;
    let found: Vec<&str> = locks(&tree).collect();
    if found.is_empty() {
        return Ok(None);
    }
    let cache = dir.join(format!("packages-{base}"));
    if cache.is_dir() {
        return Ok(Some(cache));
    }
    let npm = crate::trusted::resolve("npm", path).ok_or_else(|| {
        format!(
            "needs npm packages, and there is no npm on the host to fetch them with (looked in {})",
            crate::trusted::join_path(path)
        )
    })?;
    let scratch = dir.join(format!("fetch-{}", std::process::id()));
    let staged = scratch.join("cache");
    let done = found
        .iter()
        .try_for_each(|lock| fetch_one(repo, &base, lock, &scratch, &staged, &npm, path))
        .and_then(|()| testenv::confined::readable_by_any_identity(&staged))
        .and_then(|()| {
            std::fs::rename(&staged, &cache).map_err(|e| format!("{}: {e}", cache.display()))
        });
    let _ = std::fs::remove_dir_all(&scratch);
    done.map(|()| Some(cache))
}

/// Fills `cache` with what `lock` at `base` names, running none of the packages' scripts.
fn fetch_one(
    repo: &Path,
    base: &str,
    lock: &str,
    scratch: &Path,
    cache: &Path,
    npm: &Path,
    path: &[PathBuf],
) -> Result<(), String> {
    let blob = |p: &Path| {
        git(
            repo,
            &[],
            &["cat-file", "blob", &format!("{base}:{}", p.display())],
        )
    };
    let from = Path::new(lock).parent().unwrap_or(Path::new(""));
    let to = scratch.join("tree").join(from);
    let write = |name: &Path, text: &str| {
        let file = to.join(name);
        std::fs::create_dir_all(file.parent().unwrap_or(&to))
            .and_then(|()| std::fs::write(&file, text))
            .map_err(|e| format!("{}: {e}", file.display()))
    };
    let text = blob(Path::new(lock))?;
    for manifest in manifests(&text).map_err(|why| format!("cannot fetch from {lock}: {why}"))? {
        write(&manifest, &blob(&from.join(&manifest))?)?;
    }
    write(Path::new(LOCK), &text)?;
    let out = spira_config::bounded::bounded_for(npm, FETCH_SECS)
        .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
        .env_clear()
        .env("PATH", crate::trusted::join_path(path))
        .env("HOME", scratch)
        .env("npm_config_cache", cache)
        .env("npm_config_userconfig", scratch.join("userconfig"))
        .env("npm_config_globalconfig", scratch.join("globalconfig"))
        .current_dir(&to)
        .output()
        .map_err(|e| format!("cannot run {}: {e}", npm.display()))?;
    if !out.status.success() {
        return Err(format!(
            "needs the packages of {lock}, which `npm ci` on the host could not fetch ({}): {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(())
}

/// The manifests `npm ci` reads beside the lock file `text`; refused when it names a package
/// that is not a registry's tarball, which the host would have to build to fetch.
fn manifests(text: &str) -> Result<Vec<PathBuf>, String> {
    let lock: serde_json::Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let packages = lock["packages"]
        .as_object()
        .ok_or("it has no `packages` table (lockfile version 1)")?;
    let mut found = vec![PathBuf::from(MANIFEST)];
    for (key, entry) in packages {
        let path = Path::new(key);
        if path.components().any(|c| c.as_os_str() == "node_modules") {
            let from = entry["resolved"].as_str().unwrap_or("https://");
            let registry = from.starts_with("https://") || from.starts_with("http://");
            if !registry && entry["link"] != true {
                return Err(format!("{key} comes from {from}, not from a registry"));
            }
        } else if !key.is_empty() {
            if !path.components().all(|c| matches!(c, Component::Normal(_))) {
                return Err(format!("its package {key} is outside its directory"));
            }
            found.push(path.join(MANIFEST));
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_test_id::test_id;

    #[test_id(tw5n8rc)]
    #[test]
    fn only_a_row_that_runs_npm_wants_packages() {
        let rows = |run: &str| {
            habits::config::parse_checks(&format!("[[check]]\nname = \"a\"\nrun = \"{run}\"\n"))
                .unwrap()
        };
        assert!(wanted(&rows("npm --prefix web ci")));
        assert!(wanted(&rows("env A=1 npx playwright test")));
        assert!(!wanted(&rows("cargo test -p npm-reader")));
    }

    #[test_id(tj2k7vd)]
    #[test]
    fn a_lock_file_that_names_more_than_registry_tarballs_is_refused() {
        let lock = |entry: &str| {
            manifests(&format!(
                r#"{{"packages":{{"":{{}},"libs/a":{{}},"node_modules/a":{{"resolved":"libs/a","link":true}},{entry}}}}}"#
            ))
        };
        assert_eq!(
            lock(r#""node_modules/b":{"resolved":"https://r.invalid/b.tgz"}"#).unwrap(),
            [MANIFEST, "libs/a/package.json"].map(PathBuf::from)
        );
        for bad in ["git+ssh://git@h/r.git#1", "file:b.tgz"] {
            let why = lock(&format!(r#""node_modules/b":{{"resolved":"{bad}"}}"#)).unwrap_err();
            assert!(why.contains(bad), "{why}");
        }
        assert!(lock(r#""../out":{}"#).unwrap_err().contains("../out"));
    }
}
