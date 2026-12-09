//! `--artifacts <dir>`: executables cargo already built from the tree under test, somewhere
//! else (DESIGN.md D8). Validated against the workspace's binary targets, hashed into the
//! batch key, staged to `<worktree>/target/prebuilt` for the container. Nothing here runs cargo.

use crate::verdict::sha256_hex;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// Required whatever the workspace says: conf.sh refuses without `spira-config` on the staged
/// release's PATH, suites run `test-plan` by name, and `testenv` is the runner.
pub const FLOOR: [&str; 3] = ["spira-config", "test-plan", "testenv"];

/// The staging directory's name under `<worktree>/target/` (the container's profile dir).
pub const STAGE_DIR: &str = "prebuilt";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prebuilt {
    /// The directory given, made absolute.
    pub dir: PathBuf,
    /// Every executable directly under `dir`, sorted.
    pub names: Vec<String>,
    /// sha256 of `<name>\0<sha256 of the file>\n` per executable, in name order.
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Invalid {
    NotADirectory(PathBuf),
    Missing { dir: PathBuf, names: Vec<String> },
    Unreadable { path: PathBuf, err: String },
}

impl Invalid {
    pub fn message(&self) -> String {
        match self {
            Invalid::NotADirectory(d) => format!(
                "batch: --artifacts {} is not a directory — refusing (nothing is built in its place)",
                d.display()
            ),
            Invalid::Missing { dir, names } => format!(
                "batch: --artifacts {} is incomplete — missing executable(s): {} — refusing to run a partial set (nothing is built in its place)",
                dir.display(),
                names.join(" ")
            ),
            Invalid::Unreadable { path, err } => {
                format!("batch: --artifacts: cannot read {}: {err}", path.display())
            }
        }
    }
}

fn is_executable_file(p: &Path) -> bool {
    fs::metadata(p)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// Executables directly under `dir`, sorted by name.
fn executables(dir: &Path) -> Result<Vec<String>, Invalid> {
    let rd = fs::read_dir(dir).map_err(|e| Invalid::Unreadable {
        path: dir.to_path_buf(),
        err: e.to_string(),
    })?;
    let mut v: Vec<String> = rd
        .flatten()
        .filter(|e| is_executable_file(&e.path()))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    Ok(v)
}

/// Validate `dir` against `required` and hash its executables. `dir` must be absolute.
pub fn inspect(dir: &Path, required: &[String]) -> Result<Prebuilt, Invalid> {
    if !dir.is_dir() {
        return Err(Invalid::NotADirectory(dir.to_path_buf()));
    }
    let names = executables(dir)?;
    let missing: Vec<String> = required
        .iter()
        .filter(|r| !names.contains(r))
        .cloned()
        .collect();
    if !missing.is_empty() {
        return Err(Invalid::Missing {
            dir: dir.to_path_buf(),
            names: missing,
        });
    }
    let mut text = Vec::new();
    for n in &names {
        let p = dir.join(n);
        let bytes = fs::read(&p).map_err(|e| Invalid::Unreadable {
            path: p.clone(),
            err: e.to_string(),
        })?;
        text.extend_from_slice(n.as_bytes());
        text.push(0);
        text.extend_from_slice(sha256_hex(&bytes).as_bytes());
        text.push(b'\n');
    }
    Ok(Prebuilt {
        dir: dir.to_path_buf(),
        names,
        id: sha256_hex(&text),
    })
}

/// Copy every executable into `dest` (removed first). A `dest` that IS the source is left.
pub fn stage(p: &Prebuilt, dest: &Path) -> std::io::Result<()> {
    if let (Ok(a), Ok(b)) = (fs::canonicalize(&p.dir), fs::canonicalize(dest)) {
        if a == b {
            return Ok(());
        }
    }
    match fs::remove_dir_all(dest) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    fs::create_dir_all(dest)?;
    for n in &p.names {
        fs::copy(p.dir.join(n), dest.join(n))?;
    }
    Ok(())
}

/// The value of `key = "value"` on a TOML line, for the keys this reader cares about.
fn string_value<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let rest = line.trim().strip_prefix(key)?.trim_start();
    let rest = rest.strip_prefix('=')?.trim();
    let rest = rest.strip_prefix('"')?;
    rest.split('"').next()
}

/// The binary targets one member's Cargo.toml declares: each `[[bin]] name`, and the package
/// name when `src/main.rs` exists, autobins is not off and no `[[bin]]` already claims it.
/// Conservative on purpose: anything it cannot read is not required, so a form this reader
/// does not know can only under-require (the floor still holds), never refuse a good set.
pub fn member_bins(member: &Path) -> Vec<String> {
    let Ok(text) = fs::read_to_string(member.join("Cargo.toml")) else {
        return vec![];
    };
    let mut section = String::new();
    let mut package: Option<String> = None;
    let mut autobins = true;
    let mut bins: Vec<(Option<String>, Option<String>)> = vec![];
    for raw in text.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.starts_with('[') {
            section = line.to_string();
            if section == "[[bin]]" {
                bins.push((None, None));
            }
            continue;
        }
        match section.as_str() {
            "[package]" => {
                if let Some(v) = string_value(line, "name") {
                    package = Some(v.to_string());
                }
                if line.replace(' ', "") == "autobins=false" {
                    autobins = false;
                }
            }
            "[[bin]]" => {
                if let Some(last) = bins.last_mut() {
                    if let Some(v) = string_value(line, "name") {
                        last.0 = Some(v.to_string());
                    }
                    if let Some(v) = string_value(line, "path") {
                        last.1 = Some(v.to_string());
                    }
                }
            }
            _ => {}
        }
    }
    let mut out: Vec<String> = bins.iter().filter_map(|(n, _)| n.clone()).collect();
    if let Some(pkg) = package {
        let claimed = bins.iter().any(|(n, p)| {
            p.as_deref().map(|p| p.trim_start_matches("./")) == Some("src/main.rs")
                || (p.is_none() && n.as_deref() == Some(pkg.as_str()))
        });
        if autobins && !claimed && member.join("src/main.rs").is_file() && !out.contains(&pkg) {
            out.push(pkg);
        }
    }
    out
}

/// The workspace's member directories, as cargo resolves the root manifest's `members`; none
/// when there is no root manifest, and a refusal when it cannot be parsed.
pub fn members(root: &Path) -> Result<Vec<PathBuf>, String> {
    Ok(spira_config::reach::root_members(root)?
        .unwrap_or_default()
        .into_iter()
        .map(|m| root.join(m))
        .collect())
}

/// What a prebuilt set for the tree at `worktree` must hold: the floor plus every workspace
/// binary target, sorted and deduplicated.
pub fn required(worktree: &Path) -> Result<Vec<String>, String> {
    let mut v: Vec<String> = FLOOR.iter().map(|s| s.to_string()).collect();
    for m in members(worktree)? {
        v.extend(member_bins(&m));
    }
    v.sort();
    v.dedup();
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> testkit::TempDir {
        testkit::TempDir::new(&format!("testenv-prebuilt-{tag}"))
    }

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test_id(tugu4dw)]
    #[test]
    fn workspace_binary_targets_are_read_from_the_manifests() {
        let d = tmp("ws");
        fs::write(
            d.join("Cargo.toml"),
            "[workspace]\nmembers = [\n    \"a\",\n    \"nested/b\", \"lib-only\",\n    \"c\", # comment\n    \"a\",\n]\nresolver = \"2\"\n",
        )
        .unwrap();
        let member = |p: &str, toml: &str, main: bool| {
            let m = d.join(p);
            fs::create_dir_all(m.join("src")).unwrap();
            fs::write(m.join("Cargo.toml"), toml).unwrap();
            if main {
                fs::write(m.join("src/main.rs"), "fn main(){}").unwrap();
            }
        };
        // [[bin]] renames the package's main
        member(
            "a",
            "[package]\nname = \"pkg-a\"\n\n[[bin]]\nname = \"tool-a\"\npath = \"src/main.rs\"\n",
            true,
        );
        // plain src/main.rs: the package name
        member(
            "nested/b",
            "[package]\nname = \"b\"\nversion = \"1.0.0\"\n",
            true,
        );
        // a library: nothing
        member("lib-only", "[package]\nname = \"lib-only\"\n", false);
        // autobins off: only the explicit [[bin]]
        member(
            "c",
            "[package]\nname = \"c\"\nautobins = false\n[[bin]]\nname = \"c-extra\"\npath = \"src/extra.rs\"\n[dependencies]\nname = \"not-a-bin\"\n",
            true,
        );
        assert_eq!(members(&d).unwrap().len(), 4);
        assert_eq!(
            required(&d).unwrap(),
            strings(&[
                "b",
                "c-extra",
                "spira-config",
                "test-plan",
                "testenv",
                "tool-a"
            ])
        );
        let _ = fs::remove_dir_all(&d);
    }

    #[test_id(t8hmq4t)]
    #[test]
    fn a_pattern_member_names_each_crate_directory_it_matches_and_no_other() {
        let d = tmp("glob");
        fs::write(
            d.join("Cargo.toml"),
            "[workspace]\nmembers = [\"[a-z]*\"]\nexclude = [\"docs\"]\n",
        )
        .unwrap();
        for dir in ["tool", "docs", ".hidden"] {
            fs::create_dir_all(d.join(dir).join("src")).unwrap();
            fs::write(d.join(dir).join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();
        }
        fs::create_dir_all(d.join("notes")).unwrap();
        assert_eq!(members(&d).unwrap(), [d.join("tool")]);
    }

    #[test_id(tqazuz8)]
    #[test]
    fn a_root_manifest_that_does_not_parse_is_refused_not_read_as_no_members() {
        let d = tmp("bad");
        fs::write(d.join("Cargo.toml"), "[workspace\nmembers = [\"a\"]\n").unwrap();
        let why = required(&d).unwrap_err();
        assert!(why.contains("Cargo.toml"), "{why}");
    }
}
