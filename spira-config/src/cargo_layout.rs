//! Where cargo keeps a unit's intermediate files. Before 1.100: `<profile>/.fingerprint/<package>-<hash>`,
//! `<profile>/deps` and `<profile>/build/<package>-<hash>`. Since: all of a unit's under
//! `<profile>/build/<package>/<hash>/`. A folder can hold both, so every reader reads both.

use std::path::{Path, PathBuf};

/// One unit of one profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unit {
    pub package: String,
    pub hash: String,
    /// The directory holding `invoked.timestamp` and the `dep-*` files.
    pub fingerprint: PathBuf,
    profile: PathBuf,
    /// The new layout's `build/<package>/<hash>`.
    whole: Option<PathBuf>,
}

impl Unit {
    /// Whether the new layout wrote it.
    pub fn is_split(&self) -> bool {
        self.whole.is_some()
    }

    /// What to remove so that cargo builds the unit again.
    pub fn discard_dir(&self) -> &Path {
        self.whole.as_deref().unwrap_or(&self.fingerprint)
    }

    /// rustc's own dep-info files of this unit. A build script's run has none.
    pub fn rustc_dep_infos(&self) -> Vec<PathBuf> {
        if let Some(whole) = &self.whole {
            return match is_compile(whole) {
                true => dep_infos_in(&whole.join("out")),
                false => Vec::new(),
            };
        }
        let suffix = format!("-{}.d", self.hash);
        let build = format!("{}-{}", self.package, self.hash);
        [
            self.profile.join("deps"),
            self.profile.join("build").join(build),
        ]
        .iter()
        .flat_map(|d| entries(d))
        .filter(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().ends_with(&suffix))
        })
        .collect()
    }
}

fn entries(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .collect()
}

fn subdirs(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
        .collect()
}

fn dep_infos_in(dir: &Path) -> Vec<PathBuf> {
    let mut all = entries(dir);
    all.retain(|p| p.extension().is_some_and(|x| x == "d"));
    all
}

fn hex(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn name_of(path: &Path) -> &str {
    path.file_name().and_then(|n| n.to_str()).unwrap_or("")
}

/// Whether the new-layout unit `whole` is a compile, whose `out` only rustc and the linker fill.
/// A build script's run has no `dep-*`, and its `out` is the script's to write into.
fn is_compile(whole: &Path) -> bool {
    entries(&whole.join("fingerprint"))
        .iter()
        .any(|p| name_of(p).starts_with("dep-"))
}

/// Whether `file` sits in the `out` of a new-layout compile unit.
pub fn in_compile_out(file: &Path) -> bool {
    file.ancestors().skip(1).any(|out| {
        name_of(out) == "out"
            && out
                .parent()
                .is_some_and(|whole| is_split_unit_dir(whole) && is_compile(whole))
    })
}

/// Whether `dir` is named as the new layout's `build/<package>/<hash>`.
pub fn is_split_unit_dir(dir: &Path) -> bool {
    let hash = name_of(dir);
    hash.len() == 16
        && hex(hash)
        && dir
            .parent()
            .and_then(Path::parent)
            .is_some_and(|b| name_of(b) == "build")
}

/// Every new-layout `build/<package>/<hash>` of `profile`, with or without a fingerprint.
pub fn split_unit_dirs(profile: &Path) -> Vec<PathBuf> {
    subdirs(&profile.join("build"))
        .iter()
        .flat_map(|package| subdirs(package))
        .filter(|d| is_split_unit_dir(d))
        .collect()
}

/// The units of the one profile directory `profile`, in either layout.
pub fn profile_units(profile: &Path) -> Vec<Unit> {
    let old = subdirs(&profile.join(".fingerprint"))
        .into_iter()
        .filter_map(|fingerprint| {
            let (package, hash) = name_of(&fingerprint).rsplit_once('-')?;
            hex(hash).then(|| Unit {
                package: package.to_string(),
                hash: hash.to_string(),
                profile: profile.to_path_buf(),
                whole: None,
                fingerprint: fingerprint.clone(),
            })
        });
    let new = split_unit_dirs(profile).into_iter().filter_map(|whole| {
        let fingerprint = whole.join("fingerprint");
        fingerprint.is_dir().then(|| Unit {
            package: whole.parent().map(name_of).unwrap_or("").to_string(),
            hash: name_of(&whole).to_string(),
            profile: profile.to_path_buf(),
            fingerprint,
            whole: Some(whole),
        })
    });
    old.chain(new).collect()
}

/// The units of every profile of the build folder `dir`, with or without a target triple.
pub fn folder_units(dir: &Path) -> Vec<Unit> {
    let profiles = subdirs(dir);
    let nested: Vec<PathBuf> = profiles.iter().flat_map(|p| subdirs(p)).collect();
    profiles
        .iter()
        .chain(&nested)
        .flat_map(|p| profile_units(p))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_test_id::test_id;

    const H: &str = "0123456789abcdef";

    fn put(at: &Path) {
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::fs::write(at, "").unwrap();
    }

    #[test_id(tcl2aaa)]
    #[test]
    fn units_of_both_layouts_are_found_each_with_what_to_discard_and_its_dep_info() {
        let d = testkit::TempDir::new("cargo-layout");
        let p = d.path().join("debug");
        for f in [
            format!(".fingerprint/a-b-{H}/dep-lib-a_b"),
            format!("deps/a_b-{H}.d"),
            format!("build/a-b-{H}/out/generated.d"),
            format!("build/c/{H}/fingerprint/dep-bin-c"),
            format!("build/c/{H}/out/c.d"),
            "build/r/fedcba9876543210/fingerprint/run-build-script-x".into(),
            "build/r/fedcba9876543210/out/generated.d".into(),
        ] {
            put(&p.join(f));
        }
        let mut units = folder_units(d.path());
        units.sort_by(|a, b| a.package.cmp(&b.package));
        let got: Vec<_> = units
            .iter()
            .map(|u| {
                (
                    u.package.as_str(),
                    u.discard_dir().to_path_buf(),
                    u.rustc_dep_infos(),
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                (
                    "a-b",
                    p.join(format!(".fingerprint/a-b-{H}")),
                    vec![p.join(format!("deps/a_b-{H}.d"))]
                ),
                (
                    "c",
                    p.join(format!("build/c/{H}")),
                    vec![p.join(format!("build/c/{H}/out/c.d"))]
                ),
                ("r", p.join("build/r/fedcba9876543210"), Vec::new()),
            ]
        );
        assert!(in_compile_out(&p.join(format!("build/c/{H}/out/c"))));
        assert!(!in_compile_out(
            &p.join("build/r/fedcba9876543210/out/x.rlib")
        ));
    }
}
