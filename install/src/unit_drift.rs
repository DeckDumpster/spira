//! Installed unit files and drop-ins this install's manifest does not ship, answered in-process so the sentinel pass and the cockpit probe fork nothing.

use runtime::units::glob_match;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

#[derive(Debug, PartialEq, Eq)]
pub enum UnitDrift {
    Clean,
    Drift(String),
    Unreadable,
}

const KNOWN_DROPINS: [&str; 2] = ["50-spira-intake.conf", "cadence.conf"];

/// Every installed name this box ships or could ship: what `owned.sh list` prints as `unit`.
pub fn shipped_names(instance: &str) -> Result<BTreeSet<String>, String> {
    let m = crate::bootstrap::manifest_from_env(instance)?;
    let mut names: BTreeSet<String> = m
        .template_names()
        .into_iter()
        .map(|n| crate::manifest::inst_name(n, instance))
        .collect();
    names.extend(m.instance_names(instance));
    names.extend(
        m.unbuilt
            .iter()
            .map(|n| crate::manifest::inst_name(n, instance)),
    );
    names.extend(crate::manifest::union_installed_names(instance));
    Ok(names)
}

/// The declarations of the local-units manifest, each with its bead: `-` is permanent, `?` names no bead.
#[derive(Debug, Default)]
pub struct LocalUnits {
    paths: BTreeMap<String, String>,
    patterns: Vec<(String, String)>,
}

impl LocalUnits {
    /// An exact path, else the first pattern. A pattern names a file in the unit directory itself, never a drop-in.
    fn bead(&self, rel: &str) -> Option<&str> {
        let pattern = || {
            self.patterns
                .iter()
                .find(|(p, _)| !rel.contains('/') && glob_match(p, rel))
                .map(|(_, b)| b)
        };
        self.paths.get(rel).or_else(pattern).map(String::as_str)
    }
}

/// Each `[[unit]]` table that has a `path` or a `pattern`. One with both declares nothing, as does
/// a pattern using any wildcard but `*`.
pub fn local_units(manifest: &str) -> LocalUnits {
    #[derive(Default)]
    struct Table {
        path: String,
        pattern: String,
        bead: String,
        permanent: bool,
    }
    fn flush(t: Table, out: &mut LocalUnits) {
        let bead = match (t.permanent, t.bead.is_empty()) {
            (true, _) => "-".to_string(),
            (false, true) => "?".to_string(),
            (false, false) => t.bead,
        };
        match (t.path.is_empty(), t.pattern.is_empty()) {
            (false, true) => {
                out.paths.insert(t.path, bead);
            }
            (true, false) if !t.pattern.contains(['?', '[']) => {
                out.patterns.push((t.pattern, bead))
            }
            _ => {}
        }
    }
    let mut out = LocalUnits::default();
    let mut table = Table::default();
    for line in manifest.lines() {
        let t = line.trim_start();
        if t.starts_with("[[unit]]") {
            flush(std::mem::take(&mut table), &mut out);
        } else if let Some(v) = quoted_value(t, "path") {
            table.path = v;
        } else if let Some(v) = quoted_value(t, "pattern") {
            table.pattern = v;
        } else if let Some(v) = quoted_value(t, "bead") {
            table.bead = v;
        } else if t.strip_prefix("permanent").is_some_and(|r| {
            r.trim_start()
                .strip_prefix('=')
                .is_some_and(|r| r.trim_start().starts_with("true"))
        }) {
            table.permanent = true;
        }
    }
    flush(table, &mut out);
    out
}

fn quoted_value(line: &str, key: &str) -> Option<String> {
    let rest = line
        .strip_prefix(key)?
        .trim_start()
        .strip_prefix('=')?
        .trim_start()
        .strip_prefix('"')?;
    Some(rest[..rest.find('"')?].to_string())
}

/// Symlinks are skipped: only regular files and real directories are installed units.
fn entries_in(dir: &Path, kind: impl Fn(&std::fs::FileType) -> bool) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| kind(&t)))
        .map(|e| e.path())
        .collect();
    v.sort();
    v
}

fn files_in(dir: &Path, want: impl Fn(&Path) -> bool) -> Vec<PathBuf> {
    let mut v = entries_in(dir, |t| t.is_file());
    v.retain(|p| want(p));
    v
}

/// `is_done` answers whether a retiring bead has landed; it is asked only for declared units.
pub fn units_drift_with(
    unitdir: &Path,
    shipped: Result<BTreeSet<String>, String>,
    local_manifest: &str,
    local_path: &str,
    is_done: &dyn Fn(&str) -> bool,
) -> UnitDrift {
    let Ok(shipped) = shipped else {
        return UnitDrift::Unreadable;
    };
    if !unitdir.is_dir() || shipped.is_empty() {
        return UnitDrift::Unreadable;
    }
    let declared = local_units(local_manifest);
    let name = |p: &Path| {
        p.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    let mut found = Vec::new();
    let mut verdict = |f: &Path, why: &str| {
        let rel = f
            .strip_prefix(unitdir)
            .map(|r| r.to_string_lossy().into_owned())
            .unwrap_or_default();
        match declared.bead(&rel) {
            Some("-") => {}
            Some("?") => found.push(format!(
                "UNSHIPPED {} (declared but names no bead and is not permanent = true)",
                f.display()
            )),
            Some(b) if is_done(b) => found.push(format!(
                "RETIRE-NOW {} (declared local override; retiring bead {b} has landed)",
                f.display()
            )),
            Some(_) => {}
            None => found.push(format!("UNSHIPPED {} ({why})", f.display())),
        }
    };
    let unit_ext = |p: &Path| {
        matches!(
            p.extension().and_then(|e| e.to_str()),
            Some("service" | "timer" | "socket")
        )
    };
    for f in files_in(unitdir, unit_ext) {
        if !shipped.contains(&name(&f)) {
            verdict(&f, "unit file this install does not ship");
        }
    }
    let mut dirs = entries_in(unitdir, |t| t.is_dir());
    dirs.retain(|p| p.extension().is_some_and(|e| e == "d"));
    for d in dirs {
        for f in files_in(&d, |p| p.extension().is_some_and(|e| e == "conf")) {
            if !KNOWN_DROPINS.contains(&name(&f).as_str()) {
                verdict(&f, "drop-in no repo mechanism installs");
            }
        }
    }
    if found.is_empty() {
        UnitDrift::Clean
    } else {
        let hint = if local_path.is_empty() {
            "the local-units manifest"
        } else {
            local_path
        };
        found.push(format!("drift: to accept a file, declare it as a [[unit]] (path, reason, and bead or permanent = true) in {hint}"));
        UnitDrift::Drift(found.join("\n") + "\n")
    }
}

pub fn default_unit_dir() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config/systemd/user")
}

/// A host that names a deployment adapter holds its installed files to the plan its last
/// activation recorded: a planned file that is missing or was changed afterwards, and a unit nobody
/// planned, are drift. Reads the host only; it never runs the adapter.
pub fn plan_drift_with(
    unitdir: &Path,
    record: &release::deploy::Record,
    local_manifest: &str,
    local_path: &str,
    is_done: &dyn Fn(&str) -> bool,
) -> UnitDrift {
    let planned = record.units().map(|u| u.name()).collect();
    let mut lines: Vec<String> = record
        .departures()
        .into_iter()
        .map(|(verb, path, why)| format!("{verb} {} ({why})", path.display()))
        .collect();
    match units_drift_with(unitdir, Ok(planned), local_manifest, local_path, is_done) {
        UnitDrift::Unreadable => UnitDrift::Unreadable,
        UnitDrift::Clean if lines.is_empty() => UnitDrift::Clean,
        UnitDrift::Clean => UnitDrift::Drift(lines.join("\n") + "\n"),
        UnitDrift::Drift(rest) => {
            lines.push(rest.trim_end().to_string());
            UnitDrift::Drift(lines.join("\n") + "\n")
        }
    }
}

/// The production answer: the expected units (see [`crate::adapter::expected`]), `SPIRA_LOCAL_UNITS`,
/// and the lifecycle store.
pub fn units_drift(unitdir: &Path) -> UnitDrift {
    units_drift_why(unitdir).0
}

/// [`units_drift`], and when the answer is `Unreadable` because the expected units could not be
/// told, why.
pub fn units_drift_why(unitdir: &Path) -> (UnitDrift, Option<String>) {
    units_drift_for(unitdir, crate::adapter::expected())
}

/// [`units_drift_why`] for the expected units `expected` names.
pub fn units_drift_for(
    unitdir: &Path,
    expected: Result<release::deploy::Expected, String>,
) -> (UnitDrift, Option<String>) {
    let expected = match expected {
        Ok(e) => e,
        Err(why) => return (UnitDrift::Unreadable, Some(why)),
    };
    let drift = match expected {
        release::deploy::Expected::Builtin => {
            let instance = spira_config::process::cfg("SPIRA_INSTANCE")
                .ok()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "prod".into());
            declared_with(|local, local_path, is_done| {
                units_drift_with(
                    unitdir,
                    shipped_names(&instance),
                    local,
                    local_path,
                    is_done,
                )
            })
        }
        release::deploy::Expected::Planned(record) => plan_drift_here(unitdir, &record),
    };
    (drift, None)
}

/// [`plan_drift_with`] for this box's `SPIRA_LOCAL_UNITS` and lifecycle store.
pub fn plan_drift_here(unitdir: &Path, record: &release::deploy::Record) -> UnitDrift {
    declared_with(|local, local_path, is_done| {
        plan_drift_with(unitdir, record, local, local_path, is_done)
    })
}

/// Hands `judge` this box's local-units manifest and its answer to whether a retiring bead landed.
fn declared_with(judge: impl FnOnce(&str, &str, &dyn Fn(&str) -> bool) -> UnitDrift) -> UnitDrift {
    let local_path = spira_config::process::cfg("SPIRA_LOCAL_UNITS").unwrap_or_default();
    let local = std::fs::read_to_string(&local_path).unwrap_or_default();
    let is_done = |bead: &str| {
        let Ok(c) = spira_store::lc_call::LcClient::configured() else {
            return false;
        };
        spira_store::lc_state::list_ids_on(&c, &[bead.to_string()])
            .ok()
            .is_some_and(|rows| {
                rows.iter()
                    .any(|r| r.bead_id == bead && r.state == "LANDED")
            })
    };
    judge(&local, &local_path, &is_done)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn set(names: &[&str]) -> Result<BTreeSet<String>, String> {
        Ok(names.iter().map(|n| n.to_string()).collect())
    }

    const LOCAL: &str = "[[unit]]\npath = \"concierge-memory-commit.service\"\npermanent = true\n[[unit]]\npath = \"dolt-beads.service.d/refuse-manual-stop.conf\"\npermanent = true\n";

    #[test_id(tdoegv3)]
    #[test]
    fn production_shaped_directory_with_symlinked_units_is_clean() {
        let d = testkit::TempDir::new("unit-drift-prod");
        let outside = testkit::TempDir::new("unit-drift-outside");
        let u = d.path();
        for f in [
            "spira-runtime-prod.service",
            "lc-backup.timer",
            "concierge-memory-commit.service",
        ] {
            std::fs::write(u.join(f), "").unwrap();
        }
        for (w, f) in [
            ("default.target.wants", "spira-runtime-prod.service"),
            ("timers.target.wants", "lc-backup.timer"),
        ] {
            std::fs::create_dir(u.join(w)).unwrap();
            symlink(u.join(f), u.join(w).join(f)).unwrap();
        }
        for f in ["concierge-handoff.service", "concierge-promise.timer"] {
            std::fs::write(outside.path().join(f), "").unwrap();
            symlink(outside.path().join(f), u.join(f)).unwrap();
        }
        std::fs::create_dir(u.join("dolt-beads.service.d")).unwrap();
        std::fs::write(u.join("dolt-beads.service.d/refuse-manual-stop.conf"), "").unwrap();
        std::fs::create_dir(u.join("lc-serve.service.d")).unwrap();
        let shipped = set(&[
            "spira-runtime-prod.service",
            "lc-backup.timer",
            "spira-optional-prod.service",
        ]);
        assert_eq!(
            units_drift_with(u, shipped, LOCAL, "", &|_| false),
            UnitDrift::Clean
        );
    }

    #[test_id(t71qn1k)]
    #[test]
    fn symlinked_dropin_directory_is_not_descended_into() {
        let d = testkit::TempDir::new("unit-drift-dropin");
        let outside = testkit::TempDir::new("unit-drift-dropin-out");
        std::fs::write(outside.path().join("stray.conf"), "").unwrap();
        symlink(outside.path(), d.path().join("x.service.d")).unwrap();
        assert_eq!(
            units_drift_with(d.path(), set(&["a.service"]), "", "", &|_| false),
            UnitDrift::Clean
        );
    }

    #[test_id(ta3b5ge)]
    #[test]
    fn regular_unshipped_unit_and_unknown_dropin_are_drift() {
        let d = testkit::TempDir::new("unit-drift-regular");
        std::fs::write(d.path().join("stray.service"), "").unwrap();
        std::fs::create_dir(d.path().join("y.service.d")).unwrap();
        std::fs::write(d.path().join("y.service.d/stray.conf"), "").unwrap();
        let UnitDrift::Drift(t) =
            units_drift_with(d.path(), set(&["a.service"]), "", "", &|_| false)
        else {
            panic!("expected drift")
        };
        assert!(
            t.contains("stray.service") && t.contains("y.service.d/stray.conf"),
            "{t}"
        );
    }

    #[test_id(tfawkmw)]
    #[test]
    fn symlinked_conf_inside_a_real_dropin_directory_is_skipped() {
        let d = testkit::TempDir::new("unit-drift-conf-link");
        let outside = testkit::TempDir::new("unit-drift-conf-link-out");
        std::fs::write(outside.path().join("stray.conf"), "").unwrap();
        std::fs::create_dir(d.path().join("x.service.d")).unwrap();
        symlink(
            outside.path().join("stray.conf"),
            d.path().join("x.service.d/stray.conf"),
        )
        .unwrap();
        assert_eq!(
            units_drift_with(d.path(), set(&["a.service"]), "", "", &|_| false),
            UnitDrift::Clean
        );
    }

    #[test_id(tmol198)]
    #[test]
    fn a_declared_pattern_accepts_every_matching_unit() {
        let d = testkit::TempDir::new("unit-drift-pattern");
        for f in ["mtgc-land-a.service", "mtgc-land-a.timer", "stray.service"] {
            std::fs::write(d.path().join(f), "").unwrap();
        }
        let run = |local: &str, done: bool| match units_drift_with(
            d.path(),
            set(&["a.service"]),
            local,
            "",
            &|b| done && b == "sp-gone",
        ) {
            UnitDrift::Drift(t) => t,
            other => panic!("expected drift, got {other:?}"),
        };
        let t = run("[[unit]]\npattern = \"mtgc-*\"\npermanent = true\n", false);
        assert!(t.contains("stray.service") && !t.contains("mtgc"), "{t}");
        let t = run("[[unit]]\npattern = \"mtgc-*\"\nbead = \"sp-gone\"\n", true);
        for f in ["mtgc-land-a.service", "mtgc-land-a.timer"] {
            let want = format!(
                "RETIRE-NOW {}/{f} (declared local override; retiring bead sp-gone has landed)",
                d.path().display()
            );
            assert!(t.lines().any(|l| l == want), "{t}");
        }
    }

    #[test_id(tmrb36s)]
    #[test]
    fn a_pattern_never_reaches_into_a_dropin_directory_and_a_table_with_a_path_too_declares_nothing(
    ) {
        let d = testkit::TempDir::new("unit-drift-pattern-narrow");
        std::fs::create_dir(d.path().join("mtgc-x.service.d")).unwrap();
        std::fs::write(d.path().join("mtgc-x.service.d/stray.conf"), "").unwrap();
        std::fs::write(d.path().join("both.service"), "").unwrap();
        let local = "[[unit]]\npattern = \"mtgc-*\"\npermanent = true\n[[unit]]\npath = \"both.service\"\npattern = \"*\"\npermanent = true\n";
        let UnitDrift::Drift(t) =
            units_drift_with(d.path(), set(&["a.service"]), local, "", &|_| false)
        else {
            panic!("expected drift")
        };
        assert!(
            t.contains("mtgc-x.service.d/stray.conf") && t.contains("both.service"),
            "{t}"
        );
    }

    #[test_id(t9e6nee)]
    #[test]
    fn an_exact_path_wins_over_a_pattern_and_a_star_matches_within_the_name() {
        let d = testkit::TempDir::new("unit-drift-pattern-order");
        for f in ["mtgc-alert-a@.service", "mtgc-land-a.timer"] {
            std::fs::write(d.path().join(f), "").unwrap();
        }
        let local = "[[unit]]\npattern = \"mtgc-*@.service\"\npermanent = true\n[[unit]]\npattern = \"*-a.*\"\npermanent = true\n[[unit]]\npath = \"mtgc-land-a.timer\"\nbead = \"sp-gone\"\n";
        let UnitDrift::Drift(t) =
            units_drift_with(d.path(), set(&["a.service"]), local, "", &|_| true)
        else {
            panic!("expected drift")
        };
        assert!(
            t.starts_with("RETIRE-NOW ") && t.contains("mtgc-land-a.timer") && !t.contains("alert"),
            "{t}"
        );
    }

    #[test_id(tqlcfjn)]
    #[test]
    fn a_pattern_with_any_wildcard_but_a_star_declares_nothing() {
        let d = testkit::TempDir::new("unit-drift-pattern-star-only");
        std::fs::write(d.path().join("a1.service"), "").unwrap();
        for pattern in ["a?.service", "a[0-9].service"] {
            let local = format!("[[unit]]\npattern = \"{pattern}\"\npermanent = true\n");
            let got = units_drift_with(d.path(), set(&["b.service"]), &local, "", &|_| false);
            assert!(
                matches!(&got, UnitDrift::Drift(t) if t.contains("a1.service")),
                "{pattern}: {got:?}"
            );
        }
    }
}
