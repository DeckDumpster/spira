//! The `testenv` that names a commit's image when the commit names it differently from this
//! host's: built from the commit itself, and kept by the text of the files that name it.

use crate::procs::{command, FileLock};
use crate::recipe::TAG_FUNCTION;
use sha2::{Digest, Sha256};
use spira_config::bounded::Counted as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;

/// The binary under `cache` that names images as `commit` does; `show` reads the commit's
/// files by tree path. Built once per naming text, and only when `build`.
pub fn testenv_of(
    tree: &Path,
    commit: &str,
    cache: &Path,
    show: &dyn Fn(&str) -> Option<String>,
    build: bool,
) -> Result<PathBuf, String> {
    let mut key = Sha256::new();
    for (path, _) in TAG_FUNCTION {
        let text = show(path).ok_or_else(|| format!("{commit} has no readable {path}"))?;
        key.update(format!("{path}\0{}\0{text}", text.len()));
    }
    let key: String = key.finalize().iter().map(|b| format!("{b:02x}")).collect();
    let built = cache.join(&key).join("testenv");
    if built.is_file() {
        return Ok(built);
    }
    if !build {
        return Err("its testenv is not built yet; a round builds it".into());
    }
    let io = |what: &Path, e: std::io::Error| format!("{}: {e}", what.display());
    fs::create_dir_all(cache.join(&key)).map_err(|e| io(cache, e))?;
    // One target directory: held until the binary is out of it.
    let _held = FileLock::exclusive(&cache.join("lock"))?;
    if built.is_file() {
        return Ok(built);
    }
    let src = cache.join("src");
    let _ = fs::remove_dir_all(&src);
    let made = extract(tree, commit, &src, &[]).and_then(|()| {
        let target = cache.join("target");
        let out = command("cargo")
            .args(["build", "-q", "--locked", "--release", "-p", "testenv"])
            .args(spira_config::build::one_shot("release"))
            .arg("--target-dir")
            .arg(&target)
            .envs(spira_config::build::cargo_home_env_from_process())
            .current_dir(&src)
            .stdin(Stdio::null())
            .counted()
            .output()
            .map_err(|e| format!("cargo build -p testenv: {e}"))?;
        if !out.status.success() {
            let said = String::from_utf8_lossy(&out.stderr);
            let tail: Vec<&str> = said.lines().rev().take(20).collect();
            return Err(format!(
                "cargo build -p testenv of {commit} failed: {}",
                tail.into_iter().rev().collect::<Vec<_>>().join("\n")
            ));
        }
        let part = built.with_extension("part");
        fs::copy(target.join("release/testenv"), &part).map_err(|e| io(&part, e))?;
        fs::rename(&part, &built).map_err(|e| io(&built, e))
    });
    let _ = fs::remove_dir_all(&src);
    made.map(|()| built)
}

/// `paths` of `commit` (all of it when none) into the fresh directory `into`. File times are
/// now, not the commit's: cargo trusts them.
pub fn extract(tree: &Path, commit: &str, into: &Path, paths: &[&str]) -> Result<(), String> {
    fs::create_dir_all(into).map_err(|e| format!("{}: {e}", into.display()))?;
    let mut archive = command("git")
        .arg("-C")
        .arg(tree)
        .args(["archive", "--format=tar", commit])
        .args(paths)
        .stdout(Stdio::piped())
        .counted()
        .spawn()
        .map_err(|e| format!("git archive: {e}"))?;
    let out = archive.stdout.take().ok_or("git archive: no stdout")?;
    let st = command("tar")
        .args(["-x", "-m", "-C"])
        .arg(into)
        .stdin(out)
        .counted()
        .status()
        .map_err(|e| format!("tar: {e}"))?;
    if !archive.wait().map_err(|e| e.to_string())?.success() || !st.success() {
        return Err(format!("cannot read the image closure of {commit}"));
    }
    Ok(())
}
