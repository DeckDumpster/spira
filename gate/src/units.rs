//! What a compiling check reuses: the record of what a row recompiled, and the guard that keeps a
//! unit cargo would reuse use from standing in for one that was never judged.

use serde_json::Value;
use spira_config::cargo_layout;
use std::collections::BTreeSet;
use std::io::Write;
use std::path::Path;

/// The file in a build directory that the compiling steps of a `work checks` row append cargo's
/// JSON artifact lines to. `work` makes it for the row; with none there, nothing is recorded.
pub const LEDGER: &str = "spira-row-units";

/// Appends `stdout`'s artifact lines to `target`'s ledger. A record that cannot be written changes
/// no verdict.
pub fn record(target: &Path, stdout: &str) {
    let lines: String = stdout
        .lines()
        .filter(|l| l.contains("\"compiler-artifact\""))
        .map(|l| format!("{l}\n"))
        .collect();
    let _ = std::fs::OpenOptions::new()
        .append(true)
        .open(target.join(LEDGER))
        .and_then(|mut f| f.write_all(lines.as_bytes()));
}

/// The workspace's own packages among cargo's artifacts, by whether any of their units was rebuilt.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Units {
    pub compiled: BTreeSet<String>,
    pub fresh: BTreeSet<String>,
}

pub fn units(artifacts: &str) -> Units {
    let mut u = Units::default();
    for m in artifacts
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|m| m["reason"] == "compiler-artifact")
    {
        let id = m["package_id"].as_str().unwrap_or_default();
        if !id.starts_with("path+") {
            continue;
        }
        let into = match m["fresh"].as_bool() {
            Some(true) => &mut u.fresh,
            _ => &mut u.compiled,
        };
        into.insert(package_name(id).to_string());
    }
    u.fresh = u.fresh.difference(&u.compiled).cloned().collect();
    u
}

/// The name in a package id: `…#name@version`, or the directory's when cargo leaves the name out.
pub fn package_name(id: &str) -> &str {
    let (url, spec) = id.split_once('#').unwrap_or((id, ""));
    match spec.split_once('@') {
        Some((name, _)) => name,
        None => url.rsplit('/').next().unwrap_or(url),
    }
}

/// Call before a `clippy --no-deps` run over `scope` in the dev profile of `target`.
///
/// Such a run builds a workspace package outside its scope without linting it, and cargo later
/// finds that unit fresh when the package is in scope. So each package `marker` does not name as
/// linted by the previous run loses its clippy units, and `marker` then names this run's scope.
pub fn forget_unlinted(target: &Path, marker: &str, scope: &[String]) -> std::io::Result<()> {
    let marker = target.join(marker);
    let linted = std::fs::read_to_string(&marker).unwrap_or_default();
    let linted: BTreeSet<&str> = linted.lines().collect();
    let unlinted: BTreeSet<&str> = scope
        .iter()
        .map(String::as_str)
        .filter(|c| !linted.contains(c))
        .collect();
    for unit in cargo_layout::profile_units(&target.join("debug")) {
        if unlinted.contains(unit.package.as_str()) && by_clippy(&unit.fingerprint) {
            std::fs::remove_dir_all(unit.discard_dir())?;
        }
    }
    std::fs::create_dir_all(target)?;
    std::fs::write(marker, scope.join("\n"))
}

/// Whether clippy built the unit: its dep-info names the variable clippy tracks. A plain build or
/// test unit of the same package is not one, and is kept.
fn by_clippy(fingerprint: &Path) -> bool {
    std::fs::read_dir(fingerprint)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|f| f.file_name().to_string_lossy().starts_with("dep-"))
        .any(|f| std::fs::read(f.path()).is_ok_and(|b| b.windows(11).any(|w| w == b"CLIPPY_ARGS")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn artifact(id: &str, fresh: bool) -> String {
        serde_json::json!({"reason": "compiler-artifact", "package_id": id, "fresh": fresh})
            .to_string()
    }

    #[test_id(t1h50yc)]
    #[test]
    fn a_package_with_any_unit_rebuilt_is_compiled_and_registry_packages_are_left_out() {
        let stream = [
            artifact("path+file:///w/a#0.1.0", true),
            artifact("path+file:///w/a#0.1.0", false),
            artifact("path+file:///w/dir#b@0.1.0", true),
            artifact("registry+https://example#serde@1.0.0", false),
        ]
        .join("\n");
        let u = units(&stream);
        assert_eq!(u.compiled, BTreeSet::from(["a".to_string()]));
        assert_eq!(u.fresh, BTreeSet::from(["b".to_string()]));
    }

    #[test_id(teu7q5k)]
    #[test]
    fn only_the_clippy_units_of_a_package_the_last_run_did_not_lint_are_forgotten() {
        let t = testkit::TempDir::new("forget-unlinted");
        let prints = t.path().join("debug/.fingerprint");
        for (dir, dep_info) in [
            ("a-0f", "CLIPPY_ARGS"),
            ("a-b-1e", "CLIPPY_ARGS"),
            ("b-2d", "..CLIPPY_ARGS.."),
            ("b-3c", "a plain build"),
        ] {
            std::fs::create_dir_all(prints.join(dir)).unwrap();
            std::fs::write(prints.join(dir).join("dep-lib-x"), dep_info).unwrap();
        }
        let split = |package: &str, hash: char, dep_info: &str| {
            let hash = hash.to_string().repeat(16);
            let unit = t.path().join(format!("debug/build/{package}/{hash}"));
            std::fs::create_dir_all(unit.join("fingerprint")).unwrap();
            std::fs::write(unit.join("fingerprint/dep-lib-x"), dep_info).unwrap();
            unit
        };
        let (linted, unlinted, plain) = (
            split("a", '1', "CLIPPY_ARGS"),
            split("b", '2', "CLIPPY_ARGS"),
            split("b", '3', "a plain build"),
        );
        let scope = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        std::fs::write(t.path().join("m"), "a").unwrap();

        forget_unlinted(t.path(), "m", &scope(&["a", "b"])).unwrap();

        assert!(prints.join("a-0f").exists() && prints.join("a-b-1e").exists());
        assert!(!prints.join("b-2d").exists() && prints.join("b-3c").exists());
        assert!(linted.exists() && !unlinted.exists() && plain.exists());
        assert_eq!(std::fs::read_to_string(t.path().join("m")).unwrap(), "a\nb");
    }
}
