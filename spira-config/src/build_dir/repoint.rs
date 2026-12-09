//! After the lease-time clean, make cargo judge the workspace units it left against `root`.
//!
//! Cargo calls a path crate's unit stale when a file it read is newer than the unit's dep-info,
//! and names a file outside the package by its absolute path in the checkout that built it. So a
//! unit whose every file matches the folder's record is re-pointed at `root` and its dep-info is
//! given the time the clean began: any later edit is newer. A unit that cannot be shown to match
//! is removed.

use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

/// The layout of cargo's encoded dep-info this reads. Any other removes the unit.
const HEADER: [u8; 6] = [1, 0, 0, 0, 0xff, 1];

/// The units removed because they could not be shown to match `root`.
#[derive(Debug, Default)]
pub(super) struct Removed {
    pub crates: BTreeSet<String>,
    pub bytes: u64,
    pub files: u64,
}

/// A workspace member: its directory relative to the root, and its package name.
pub(super) struct Member {
    pub dir: PathBuf,
    pub name: String,
}

struct Entry {
    in_package: bool,
    path: PathBuf,
}

struct DepInfo {
    files: Vec<Entry>,
    env: BTreeSet<String>,
    /// The environment section, carried through a rewrite untouched.
    tail: Vec<u8>,
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(head)
    }
    fn byte(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }
    fn count(&mut self) -> Option<usize> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?) as usize)
    }
    fn bytes(&mut self) -> Option<&'a [u8]> {
        let n = self.count()?;
        self.take(n)
    }
}

fn parse(bytes: &[u8]) -> Option<DepInfo> {
    let mut r = Reader(bytes.strip_prefix(&HEADER)?);
    let mut files = Vec::new();
    for _ in 0..r.count()? {
        let in_package = match r.byte()? {
            0 => true,
            1 => false,
            _ => return None,
        };
        let path = PathBuf::from(OsStr::from_bytes(r.bytes()?));
        // A per-file checksum is a freshness mode this does not know.
        if r.byte()? != 0 {
            return None;
        }
        files.push(Entry { in_package, path });
    }
    let tail = r.0.to_vec();
    let mut env = BTreeSet::new();
    for _ in 0..r.count()? {
        env.insert(String::from_utf8_lossy(r.bytes()?).into_owned());
        match r.byte()? {
            0 => {}
            1 => {
                r.bytes()?;
            }
            _ => return None,
        }
    }
    r.0.is_empty().then_some(DepInfo { files, env, tail })
}

fn encode(info: &DepInfo) -> Vec<u8> {
    let mut out = HEADER.to_vec();
    out.extend((info.files.len() as u32).to_le_bytes());
    for f in &info.files {
        out.push(u8::from(!f.in_package));
        let path = f.path.as_os_str().as_bytes();
        out.extend((path.len() as u32).to_le_bytes());
        out.extend(path);
        out.push(0);
    }
    out.extend(&info.tail);
    out
}

/// `path` with `.` and `..` resolved by name; None when it climbs above where it starts.
fn normalize(path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
            c => out.push(c),
        }
    }
    Some(out)
}

/// What rustc's own dep-info (`<profile>/deps/*-<hash>.d`) says the unit read.
#[derive(Default)]
struct Rustc {
    /// The paths it wrote relative to the workspace root.
    relative: BTreeSet<PathBuf>,
    env: Vec<(String, String)>,
}

fn rustc_dep_info(unit: &Path) -> Option<Rustc> {
    let name = unit.file_name()?.to_str()?;
    let suffix = format!("-{}.d", name.rsplit_once('-')?.1);
    let profile = unit.parent()?.parent()?;
    let mut out = Rustc::default();
    let mut found = false;
    for dir in [profile.join("deps"), profile.join("build").join(name)] {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            if !e.file_name().to_string_lossy().ends_with(&suffix) {
                continue;
            }
            let text = std::fs::read_to_string(e.path()).ok()?;
            found = true;
            for line in text.lines() {
                if let Some(var) = line.strip_prefix("# env-dep:") {
                    if let Some((k, v)) = var.split_once('=') {
                        out.env.push((k.to_string(), v.to_string()));
                    }
                } else if let Some((_, read)) = line.split_once(": ") {
                    out.relative.extend(
                        read.replace("\\ ", "\0")
                            .split(' ')
                            .map(|p| PathBuf::from(p.replace('\0', " ")))
                            .filter(|p| p.is_relative() && !p.as_os_str().is_empty()),
                    );
                }
            }
        }
    }
    found.then_some(out)
}

/// The part of the absolute `path` that is relative to the checkout it was built in.
fn in_checkout(path: &Path, rustc: &Rustc) -> Option<PathBuf> {
    let relative = rustc
        .relative
        .iter()
        .filter(|r| path.ends_with(r))
        .max_by_key(|r| r.components().count());
    if let Some(r) = relative {
        return Some(r.clone());
    }
    // Clippy names its config, at the root, by absolute path.
    let name = path.file_name()?;
    (name == "clippy.toml" || name == ".clippy.toml").then(|| PathBuf::from(name))
}

struct Judge<'a> {
    root: &'a Path,
    target: &'a Path,
    record: HashMap<PathBuf, String>,
    hashes: HashMap<PathBuf, Option<String>>,
}

impl Judge<'_> {
    fn matches(&mut self, rel: &Path) -> bool {
        let Some(recorded) = self.record.get(rel) else {
            return false;
        };
        let now = self.hashes.entry(rel.to_path_buf()).or_insert_with(|| {
            let bytes = std::fs::read(self.root.join(rel)).ok()?;
            Some(
                Sha256::digest(bytes)
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect(),
            )
        });
        now.as_ref() == Some(recorded)
    }

    /// The dep-info re-pointed at the root, and whether that changed it; None when the unit
    /// cannot be shown to match.
    fn judge(&mut self, unit: &Path, member: &Path, bytes: &[u8]) -> Option<(Vec<u8>, bool)> {
        let mut info = parse(bytes)?;
        let mut rustc = None;
        let mut moved = false;
        for entry in &mut info.files {
            let rel = if entry.in_package {
                normalize(&member.join(&entry.path))?
            } else if entry.path.is_relative()
                || entry.path.starts_with(self.target)
                || entry
                    .path
                    .components()
                    .any(|c| c.as_os_str() == super::KEPT_CLIPPY_CONF)
            {
                continue;
            } else {
                if rustc.is_none() {
                    rustc = Some(rustc_dep_info(unit)?);
                }
                let tail = in_checkout(&entry.path, rustc.as_ref()?)?;
                let here = self.root.join(&tail);
                moved |= here != entry.path;
                entry.path = here;
                normalize(&tail)?
            };
            if !self.matches(&rel) {
                return None;
            }
        }
        // Cargo does not compare a variable it sets itself, so one holding another checkout's
        // path stays baked into the unit.
        let rustc = match rustc {
            Some(r) => r,
            None => rustc_dep_info(unit)?,
        };
        let foreign = |(key, value): &(String, String)| {
            let value = Path::new(value);
            key != "CARGO"
                && !info.env.contains(key)
                && value.is_absolute()
                && !value.starts_with(self.root)
                && !value.starts_with(self.target)
        };
        if rustc.env.iter().any(foreign) {
            return None;
        }
        Some((encode(&info), moved))
    }
}

fn has_build_script(root: &Path, member: &Path) -> bool {
    let dir = root.join(member);
    let named = std::fs::read_to_string(dir.join("Cargo.toml"))
        .ok()
        .and_then(|t| t.parse::<toml::Table>().ok())
        .and_then(|t| t.get("package")?.get("build").cloned());
    match named {
        Some(toml::Value::Boolean(on)) => on,
        Some(_) => true,
        None => dir.join("build.rs").exists(),
    }
}

fn set_modified(path: &Path, at: SystemTime) -> std::io::Result<()> {
    std::fs::File::options()
        .write(true)
        .open(path)?
        .set_modified(at)
}

/// Replace `path` with `bytes` stamped `at`, whole or not at all.
fn replace(path: &Path, bytes: &[u8], at: SystemTime) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".repoint");
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, bytes)?;
    set_modified(&tmp, at)?;
    std::fs::rename(&tmp, path)
}

/// The record's `<sha256>  <path>` lines.
pub(super) fn read_record(text: &str) -> HashMap<PathBuf, String> {
    text.lines()
        .filter_map(|l| l.split_once("  "))
        .map(|(hash, path)| (PathBuf::from(path), hash.to_string()))
        .collect()
}

/// Judge every unit of `members` under `units` against `root`. `began` is the mtime of a file
/// written before anything was hashed. Err when a unit that must go cannot be removed.
pub(super) fn repoint(
    root: &Path,
    target: &Path,
    units: &[PathBuf],
    members: &[Member],
    record: HashMap<PathBuf, String>,
    began: SystemTime,
) -> Result<Removed, String> {
    let mut judge = Judge {
        root,
        target,
        record,
        hashes: HashMap::new(),
    };
    let owners: BTreeMap<&str, &Member> = members.iter().map(|m| (m.name.as_str(), m)).collect();
    let mut removed = Removed::default();
    for unit in units {
        let Some(member) = unit
            .file_name()
            .and_then(|n| n.to_str()?.rsplit_once('-'))
            .and_then(|(package, _)| owners.get(package))
        else {
            continue;
        };
        // A build script's rerun paths are not judged here, so cargo's own mtime rule stays.
        let freshen = !has_build_script(root, &member.dir);
        let dep_infos = std::fs::read_dir(unit)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("dep-"));
        for dep_info in dep_infos {
            let path = dep_info.path();
            let judged = std::fs::read(&path)
                .ok()
                .and_then(|bytes| judge.judge(unit, &member.dir, &bytes));
            let kept = match judged {
                Some((bytes, true)) => {
                    let at = match freshen {
                        true => Ok(began),
                        false => std::fs::metadata(&path).and_then(|m| m.modified()),
                    };
                    at.and_then(|at| replace(&path, &bytes, at)).is_ok()
                }
                // An unmoved unit that cannot be stamped is only rebuilt.
                Some((_, false)) => {
                    if freshen {
                        let _ = set_modified(&path, began);
                    }
                    true
                }
                None => false,
            };
            if !kept {
                let bytes = crate::build::size_of(unit);
                let files = std::fs::read_dir(unit).map_or(0, |d| d.count() as u64);
                std::fs::remove_dir_all(unit)
                    .map_err(|e| format!("cannot remove {}: {e}", unit.display()))?;
                removed.crates.insert(member.name.clone());
                removed.bytes += bytes;
                removed.files += files;
                break;
            }
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(files: &[(bool, &str)], env: &[(&str, &str)]) -> Vec<u8> {
        let mut tail = (env.len() as u32).to_le_bytes().to_vec();
        for (k, v) in env {
            tail.extend((k.len() as u32).to_le_bytes());
            tail.extend(k.as_bytes());
            tail.push(1);
            tail.extend((v.len() as u32).to_le_bytes());
            tail.extend(v.as_bytes());
        }
        encode(&DepInfo {
            files: files
                .iter()
                .map(|(in_package, p)| Entry {
                    in_package: *in_package,
                    path: p.into(),
                })
                .collect(),
            env: BTreeSet::new(),
            tail,
        })
    }

    struct Fixture {
        _d: testkit::TempDir,
        root: PathBuf,
        target: PathBuf,
        unit: PathBuf,
        /// The checkout the unit was built in, since deleted.
        gone: PathBuf,
    }

    const INCLUDE: &str = "a/src/../../shared/x.txt";

    /// Member `a` reading `shared/x.txt`, built in the checkout [`Fixture::gone`].
    fn fixture(name: &str) -> Fixture {
        let d = testkit::TempDir::new(name);
        let (root, target) = (d.path().join("tree"), d.path().join("target"));
        for (path, text) in [("a/src/lib.rs", "lib"), ("shared/x.txt", "x")] {
            std::fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
            std::fs::write(root.join(path), text).unwrap();
        }
        let unit = target.join("debug/.fingerprint/a-0123456789abcdef");
        std::fs::create_dir_all(&unit).unwrap();
        std::fs::create_dir_all(target.join("debug/deps")).unwrap();
        let gone = d.path().join("gone");
        let f = Fixture {
            _d: d,
            root,
            target,
            unit,
            gone,
        };
        f.built(&f.dep_info(&[]), "");
        f
    }

    impl Fixture {
        fn dep_info(&self, env: &[(&str, &str)]) -> Vec<u8> {
            let include = self.gone.join(INCLUDE);
            info(
                &[(true, "src/lib.rs"), (false, include.to_str().unwrap())],
                env,
            )
        }

        fn built(&self, dep_info: &[u8], env_dep: &str) {
            std::fs::write(self.unit.join("dep-lib-a"), dep_info).unwrap();
            std::fs::write(
                self.target.join("debug/deps/a-0123456789abcdef.d"),
                format!("x.rlib: a/src/lib.rs {INCLUDE}\n{env_dep}"),
            )
            .unwrap();
        }
    }

    fn run(f: &Fixture) -> Removed {
        let hash = |s: &str| -> String {
            Sha256::digest(s)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect()
        };
        let record = read_record(&format!(
            "{}  a/src/lib.rs\n{}  shared/x.txt\n",
            hash("lib"),
            hash("x")
        ));
        let members = [Member {
            dir: "a".into(),
            name: "a".into(),
        }];
        repoint(
            &f.root,
            &f.target,
            std::slice::from_ref(&f.unit),
            &members,
            record,
            SystemTime::UNIX_EPOCH,
        )
        .unwrap()
    }

    #[test_id(t3xbdea)]
    #[test]
    fn a_matching_unit_names_this_checkouts_files_and_takes_the_given_time() {
        let f = fixture("repoint-match");
        assert!(run(&f).crates.is_empty());
        let path = f.unit.join("dep-lib-a");
        let now = parse(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            now.files[1].path,
            f.root.join(INCLUDE),
            "the include follows the checkout"
        );
        assert_eq!(
            std::fs::metadata(path).unwrap().modified().unwrap(),
            SystemTime::UNIX_EPOCH
        );
    }

    #[test_id(txeriqh)]
    #[test]
    fn a_unit_that_read_a_kept_clippy_config_is_not_judged_by_it() {
        let f = fixture("repoint-kept-conf");
        let kept = f
            .gone
            .join(crate::build_dir::KEPT_CLIPPY_CONF)
            .join("0f/clippy.toml");
        let read = info(
            &[(true, "src/lib.rs"), (false, kept.to_str().unwrap())],
            &[],
        );
        f.built(&read, "");
        assert!(run(&f).crates.is_empty());
    }

    #[test_id(trnf0gc)]
    #[test]
    fn a_unit_whose_files_cannot_be_shown_to_match_is_removed() {
        let unknown_layout = b"\x01\x00\x00\x00\xff\x02".to_vec();
        let unrecorded = info(&[(true, "src/other.rs")], &[]);
        let elsewhere = testkit::TempDir::new("repoint-elsewhere");
        let outside = elsewhere.path().join("notes.txt");
        let outside_any_checkout = info(&[(false, outside.to_str().unwrap())], &[]);
        for (name, bytes, edit) in [
            ("layout", Some(unknown_layout), None),
            ("unrecorded", Some(unrecorded), None),
            ("outside", Some(outside_any_checkout), None),
            ("changed", None, Some("shared/x.txt")),
        ] {
            let f = fixture(&format!("repoint-{name}"));
            if let Some(bytes) = bytes {
                f.built(&bytes, "");
            }
            if let Some(p) = edit {
                std::fs::write(f.root.join(p), "new").unwrap();
            }
            assert_eq!(run(&f).crates.len(), 1, "{name}");
            assert!(!f.unit.exists(), "{name}");
        }
    }

    #[test_id(t9vsez9)]
    #[test]
    fn a_unit_with_another_checkouts_path_baked_in_by_a_cargo_set_variable_is_removed() {
        let f = fixture("repoint-baked");
        let baked = f.gone.join("a");
        let baked = baked.to_str().unwrap();
        let var = format!("# env-dep:CARGO_MANIFEST_DIR={baked}\n");
        f.built(&f.dep_info(&[]), &var);
        assert_eq!(run(&f).crates.len(), 1);

        let f = fixture("repoint-tracked");
        let baked = f.gone.join("a");
        let baked = baked.to_str().unwrap();
        let var = format!("# env-dep:CARGO_MANIFEST_DIR={baked}\n");
        f.built(&f.dep_info(&[("CARGO_MANIFEST_DIR", baked)]), &var);
        assert!(
            run(&f).crates.is_empty(),
            "a variable cargo compares is cargo's to judge"
        );
    }

    #[test_id(tj6b08b)]
    #[test]
    fn a_crate_with_a_build_script_is_re_pointed_but_keeps_its_dep_infos_time() {
        let built_at = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(7);
        for (name, manifest, script, freshened) in [
            ("default", "[package]\n", true, false),
            ("named", "[package]\nbuild = \"gen.rs\"\n", false, false),
            ("off", "[package]\nbuild = false\n", true, true),
        ] {
            let f = fixture(&format!("repoint-script-{name}"));
            std::fs::write(f.root.join("a/Cargo.toml"), manifest).unwrap();
            if script {
                std::fs::write(f.root.join("a/build.rs"), "fn main() {}").unwrap();
            }
            let path = f.unit.join("dep-lib-a");
            set_modified(&path, built_at).unwrap();
            assert!(run(&f).crates.is_empty(), "{name}");
            let now = parse(&std::fs::read(&path).unwrap()).unwrap();
            assert_eq!(now.files[1].path, f.root.join(INCLUDE), "{name}");
            let want = match freshened {
                true => SystemTime::UNIX_EPOCH,
                false => built_at,
            };
            let at = std::fs::metadata(&path).unwrap().modified().unwrap();
            assert_eq!(at, want, "{name}");
        }
    }
}
