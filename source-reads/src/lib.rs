//! Which tree paths each workspace crate's sources read, found from the sources: the one answer
//! the gate's crate selection, the batcher's red attribution and the lint share.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

pub mod cover;
pub mod registry;
pub mod rust;
pub mod scan;

use std::collections::BTreeMap;
use std::path::Path;

/// Every file a read of these paths can be a change to: the registry and the delta.
const REGISTRY_FILES: [&str; 4] = [
    "spira/conf.d",
    "spira/conf.toml.d",
    "spira/config-delta.toml",
    "spira/config-delta.d",
];

/// The directory of the harness's own files; a read of all of it names no file in particular.
const HOME_DIR: &str = "spira";

/// A workspace crate: its name and its directory relative to the tree root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Crate {
    pub name: String,
    pub dir: String,
}

/// `(path read, crate name, crate dir)` for every read the sources of the crates make.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reads {
    rows: Vec<(String, String, String)>,
}

fn rs_files(root: &Path, rel: &str, out: &mut Vec<String>) {
    let Ok(rd) = std::fs::read_dir(root.join(rel)) else {
        return;
    };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let at = if rel.is_empty() {
            name.clone()
        } else {
            format!("{rel}/{name}")
        };
        match e.file_type() {
            Ok(t) if t.is_dir() && name != "target" && !name.starts_with('.') => {
                rs_files(root, &at, out)
            }
            Ok(t) if t.is_file() && name.ends_with(".rs") => out.push(at),
            _ => {}
        }
    }
}

fn owner<'a>(path: &str, crates: &'a [Crate]) -> Option<&'a Crate> {
    crates
        .iter()
        .filter(|c| {
            path.strip_prefix(c.dir.as_str())
                .is_some_and(|r| r.starts_with('/'))
        })
        .max_by_key(|c| c.dir.len())
}

const DOORS: [&str; 6] = [
    "include_",
    "MANIFEST",
    "manifest_dir",
    "checkout_root",
    "locate_home",
    "\"../",
];

impl Reads {
    /// The reads of the `.rs` files under each crate's directory in the tree at `root`.
    pub fn scan(root: &Path, crates: &[Crate]) -> Reads {
        let mut files = Vec::new();
        for c in crates.iter().filter(|c| !c.dir.is_empty()) {
            rs_files(root, &c.dir, &mut files);
        }
        Reads::scan_files(crates, files, |f| std::fs::read(root.join(f)).ok())
    }

    /// The reads of `files`, each read through `read`, a file attributed to the crate whose
    /// directory holds it.
    pub fn scan_files(
        crates: &[Crate],
        mut files: Vec<String>,
        read: impl Fn(&str) -> Option<Vec<u8>>,
    ) -> Reads {
        files.sort();
        files.dedup();
        let mut rows = Vec::new();
        for f in files {
            let Some(c) = owner(&f, crates) else { continue };
            let Some(src) = read(&f) else { continue };
            let text = String::from_utf8_lossy(&src);
            let opens = DOORS.iter().any(|d| text.contains(d))
                || text.contains("from_dirs")
                || text.contains("config_delta::");
            if !opens {
                continue;
            }
            let mut found: Vec<String> = scan::reads(&f, &c.dir, &src)
                .into_iter()
                .map(|(_, p)| p)
                .filter(|p| !p.is_empty() && p != HOME_DIR && !is_within(p, &c.dir))
                .collect();
            if registry::first_read(&src).is_some() {
                found.push(REGISTRY_FILES[0].to_string());
            }
            for p in found {
                let from_registry = registry::REGISTRY_PATHS.iter().any(|r| p.starts_with(r));
                let paths = if from_registry {
                    REGISTRY_FILES.map(String::from).to_vec()
                } else {
                    vec![p]
                };
                rows.extend(
                    paths
                        .into_iter()
                        .map(|p| (p, c.name.clone(), c.dir.clone())),
                );
            }
        }
        rows.sort();
        rows.dedup();
        Reads { rows }
    }

    /// The reads of both.
    pub fn merged(mut self, other: Reads) -> Reads {
        self.rows.extend(other.rows);
        self.rows.sort();
        self.rows.dedup();
        self
    }

    /// The crates whose sources read `path`: the path itself, or a directory above it.
    pub fn readers_of(&self, path: &str) -> Vec<&str> {
        let mut out: Vec<&str> = self
            .rows
            .iter()
            .filter(|(read, _, _)| reads_path(read, path))
            .map(|(_, c, _)| c.as_str())
            .collect();
        out.sort();
        out.dedup();
        out
    }

    /// The directories of the crates whose sources read `path`.
    pub fn reader_dirs_of(&self, path: &str) -> Vec<&str> {
        let mut out: Vec<&str> = self
            .rows
            .iter()
            .filter(|(read, _, _)| reads_path(read, path))
            .map(|(_, _, d)| d.as_str())
            .collect();
        out.sort();
        out.dedup();
        out
    }

    /// Each crate with the paths it reads.
    pub fn by_crate(&self) -> BTreeMap<&str, Vec<&str>> {
        let mut out: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for (p, c, _) in &self.rows {
            out.entry(c).or_default().push(p);
        }
        out
    }
}

/// Whether a source that reads `read` reads `path`: the same file, or a file under that directory.
pub fn reads_path(read: &str, path: &str) -> bool {
    path == read || is_within(path, read)
}

fn is_within(path: &str, dir: &str) -> bool {
    path == dir || path.strip_prefix(dir).is_some_and(|r| r.starts_with('/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture(testkit::TempDir);

    impl Fixture {
        fn new(name: &str) -> Fixture {
            Fixture(testkit::TempDir::new(name))
        }

        fn write(&self, rel: &str, text: &str) {
            let p = self.0.path().join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }
    }

    fn crates() -> Vec<Crate> {
        ["a", "b"]
            .map(|n| Crate {
                name: n.into(),
                dir: n.into(),
            })
            .to_vec()
    }

    #[test_id(t79eiaq)]
    #[test]
    fn a_crate_whose_test_reads_another_crates_file_by_a_relative_path_is_its_reader() {
        let t = Fixture::new("sr-reader");
        t.write("a/src/x.rs", "");
        t.write(
            "b/tests/t.rs",
            "fn f() { let _ = include_str!(\"../../a/src/x.rs\"); }\n",
        );
        let reads = Reads::scan(t.0.path(), &crates());
        assert_eq!(reads.readers_of("a/src/x.rs"), ["b"]);
        assert_eq!(reads.readers_of("a/src/y.rs"), Vec::<&str>::new());
    }

    #[test_id(t78r1wh)]
    #[test]
    fn a_read_of_a_directory_names_the_files_under_it_and_a_read_of_the_home_directory_none() {
        let t = Fixture::new("sr-dir");
        t.write(
            "b/src/lib.rs",
            "fn f() { std::fs::read_dir(manifest_dir().join(\"../a/data\")); }\n\
             fn g() { let _ = locate_home_for_process(); }\n",
        );
        let reads = Reads::scan(t.0.path(), &crates());
        assert_eq!(reads.readers_of("a/data/one.txt"), ["b"]);
        assert_eq!(reads.readers_of("spira/runes/x.md"), Vec::<&str>::new());
    }

    #[test_id(tn88a3n)]
    #[test]
    fn a_source_that_opens_the_registry_is_the_reader_of_every_registry_file() {
        let t = Fixture::new("sr-registry");
        t.write(
            "b/src/lib.rs",
            "fn f() { let _ = Registry::from_dirs(&checkout_root_for_process().unwrap().join(\"spira\")); }\n",
        );
        let reads = Reads::scan(t.0.path(), &crates());
        for p in [
            "spira/conf.d/SPIRA_X",
            "spira/conf.toml.d/y",
            "spira/config-delta.toml",
            "spira/config-delta.d/z.toml",
        ] {
            assert_eq!(reads.readers_of(p), ["b"], "{p}");
        }
    }

    #[test_id(tjfuhwt)]
    #[test]
    fn a_read_inside_the_crates_own_directory_names_no_other_crate() {
        let t = Fixture::new("sr-own");
        t.write("b/src/lib.rs", "fn f() { include_str!(\"data/x\"); }\n");
        assert!(Reads::scan(t.0.path(), &crates())
            .readers_of("b/src/data/x")
            .is_empty());
    }

    #[test_id(trn7mjd)]
    #[test]
    fn a_build_directory_and_a_directory_that_is_no_crate_are_not_scanned() {
        let t = Fixture::new("sr-scope");
        let reads_a = "fn f() { include_str!(\"../../a/data\"); }\n";
        t.write("b/target/debug/gen.rs", reads_a);
        t.write("elsewhere/src/lib.rs", reads_a);
        assert!(Reads::scan(t.0.path(), &crates())
            .readers_of("a/data")
            .is_empty());
    }
}
