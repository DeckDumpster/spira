//! A host round's build becomes the pool's landed entry, so a landing compiles nothing. The
//! round builds under the gate target root (one filesystem, so keeping it is links), keeps a copy
//! per tree it judged green, and `gate prebuild` promotes the copy of the landed tree.

use crate::warm;
use spira_config::bounded::Counted as _;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The round's directory under the target root. No gate tree has this name.
pub const DIR: &str = "host-round";
const BUILT: &str = "built";
/// Kept builds: the landing one, and the next round's.
const KEEP: usize = 2;
const WHY: &str = "why";
const RUSTC: &str = "rustc-id";
/// The build directories the round shares with a gate.
const SHARED: [&str; 2] = [warm::BUILD_DIR, warm::NESTED];

fn entry(root: &Path, tree: &str) -> PathBuf {
    root.join(DIR).join(BUILT).join(tree)
}

/// Bytes only the round's directory holds: what the pool links is counted there.
pub fn size(root: &Path) -> u64 {
    fn own(p: &Path) -> u64 {
        let Ok(md) = fs::symlink_metadata(p) else {
            return 0;
        };
        if md.is_dir() {
            fs::read_dir(p).map_or(0, |rd| rd.flatten().map(|e| own(&e.path())).sum())
        } else if md.nlink() == 1 {
            md.blocks() * 512
        } else {
            0
        }
    }
    own(&root.join(DIR))
}

/// Point `work/target`'s shared build directories at the target root. A real directory there is
/// removed: its bytes are on another filesystem and could never be linked from the pool.
pub fn link(root: &Path, work: &Path) -> Result<(), String> {
    let target = work.join("target");
    let named = |p: &Path, e: std::io::Error| format!("{}: {e}", p.display());
    fs::create_dir_all(&target).map_err(|e| named(&target, e))?;
    for d in SHARED {
        let (dest, at) = (root.join(DIR).join(d), target.join(d));
        fs::create_dir_all(&dest).map_err(|e| named(&dest, e))?;
        match fs::symlink_metadata(&at) {
            Ok(m) if m.file_type().is_symlink() => {
                if fs::read_link(&at).ok().as_deref() == Some(dest.as_path()) {
                    continue;
                }
                fs::remove_file(&at).map_err(|e| named(&at, e))?;
            }
            Ok(_) => fs::remove_dir_all(&at).map_err(|e| named(&at, e))?,
            Err(_) => {}
        }
        std::os::unix::fs::symlink(&dest, &at).map_err(|e| named(&at, e))?;
    }
    // A program run from the root finds the harness beside its build directory.
    let home = root.join(DIR).join("spira");
    let _ = fs::remove_file(&home);
    std::os::unix::fs::symlink(work.join("spira"), &home).map_err(|e| named(&home, e))
}

fn prune(root: &Path) {
    let mut all: Vec<_> = fs::read_dir(root.join(DIR).join(BUILT))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    all.sort();
    for (_, old) in all.iter().take(all.len().saturating_sub(KEEP)) {
        let _ = fs::remove_dir_all(old);
    }
}

/// Say why the round of `tree` left nothing to hand on; a landing of it logs this.
pub fn refuse(root: &Path, tree: &str, why: &str) {
    let at = entry(root, tree);
    let _ = fs::remove_dir_all(&at);
    if fs::create_dir_all(&at).is_ok() {
        let _ = fs::write(at.join(WHY), why);
    }
    prune(root);
}

const TAKE: &str = "take";

/// Whether `work` holds `commit`, fetching it from `from` when it does not.
fn holds(work: &Path, from: &Path, commit: &str) -> bool {
    let git = |args: &[&std::ffi::OsStr]| {
        Command::new("git")
            .arg("-C")
            .arg(work)
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .counted()
            .status() // batch-job: local git between the gates' repository and the round's checkout
            .is_ok_and(|s| s.success())
    };
    let object = format!("{commit}^{{commit}}");
    !commit.is_empty()
        && (git(&["cat-file".as_ref(), "-e".as_ref(), object.as_ref()])
            || git(&[
                "fetch".as_ref(),
                "--quiet".as_ref(),
                "--no-tags".as_ref(),
                from.as_os_str(),
                commit.as_ref(),
            ]))
}

/// Give the round's checkout `work` the pooled build of `repo` nearest it, judged as a gate judges
/// one it adopts, so cargo links only what differs. The line for the round's log; Err is why
/// nothing was taken, and then the round's directories are as they were or empty.
pub fn take(root: &Path, repo: &str, from: &Path, work: &Path) -> Result<String, String> {
    link(root, work)?;
    let stage = root.join(DIR).join(TAKE);
    let _ = fs::remove_dir_all(&stage);
    let taken = take_into(root, repo, from, work, &stage);
    let _ = fs::remove_dir_all(&stage);
    taken
}

fn take_into(
    root: &Path,
    repo: &str,
    from: &Path,
    work: &Path,
    stage: &Path,
) -> Result<String, String> {
    let named = |p: &Path, e: std::io::Error| format!("{}: {e}", p.display());
    let dest = stage.join(warm::BUILD_DIR);
    fs::create_dir_all(&dest).map_err(|e| named(&dest, e))?;
    let clean = |beside: &Path| {
        let path = std::env::var("PATH").map_err(|e| format!("PATH: {e}"))?;
        let script = work
            .join("spira")
            .join(spira_config::build_dir::CLEAN_SCRIPT);
        spira_config::build_dir::clean(&script, work, beside, &path, false, "round", Some(repo))
            .map(drop)
    };
    let usable = |commit: &str| holds(work, from, commit);
    match warm::warm_start_keeping(root, repo, &dest, work, &clean, &usable) {
        Some((warm::Adopted::From(_), line)) => {
            install(root, work, stage)?;
            Ok(line)
        }
        Some((_, why)) => Err(why),
        None => Err("the pool holds no build this checkout can be compared with".into()),
    }
}

/// Swap the staged build in for the round's own. A swap that stops part way leaves neither.
fn install(root: &Path, work: &Path, stage: &Path) -> Result<(), String> {
    let swapped = swap(root, work, stage);
    if swapped.is_err() {
        let _ = clear(root, work);
    }
    swapped
}

/// The stage is under `root`; the record goes to the checkout, which may be on another disk.
fn swap(root: &Path, work: &Path, stage: &Path) -> Result<(), String> {
    let named = |p: &Path, e: std::io::Error| format!("{}: {e}", p.display());
    clear(root, work)?;
    for d in SHARED {
        let (to, staged) = (root.join(DIR).join(d), stage.join(d));
        if staged.is_dir() {
            fs::rename(&staged, &to).map_err(|e| named(&to, e))?;
        }
    }
    for f in warm::RECORD {
        let (to, staged) = (work.join("target").join(f), stage.join(f));
        if staged.is_file() {
            warm::copy_tree(&staged, &to).map_err(|e| named(&to, e))?;
        }
    }
    Ok(())
}

/// Empty the shared directories and remove everything else kept under `target`, but for the
/// release build just made: the adoption aged the sources, and an older output would pass for
/// fresh. Every removal is tried; Err is the first that failed.
fn clear(root: &Path, work: &Path) -> Result<(), String> {
    let named = |p: &Path, e: std::io::Error| format!("{}: {e}", p.display());
    let gone = |p: &Path, removed: std::io::Result<()>| match removed {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(named(p, e)),
        _ => Ok(()),
    };
    let target = work.join("target");
    let mut all = Ok(());
    for d in SHARED {
        let to = root.join(DIR).join(d);
        all = all
            .and(gone(&to, fs::remove_dir_all(&to)))
            .and(fs::create_dir_all(&to).map_err(|e| named(&to, e)));
    }
    for e in fs::read_dir(&target).map_err(|e| named(&target, e))? {
        let e = e.map_err(|e| named(&target, e))?;
        let name = e.file_name();
        let hidden = name.to_string_lossy().starts_with('.');
        if !hidden && name != "release" && !SHARED.iter().any(|d| name == *d) {
            let path = e.path();
            let removed = fs::remove_dir_all(&path).or_else(|_| fs::remove_file(&path));
            all = all.and(gone(&path, removed));
        }
    }
    for f in warm::RECORD {
        let path = target.join(f);
        all = all.and(gone(&path, fs::remove_file(&path)));
    }
    all
}

/// Keep what the round in `work` built of `commit` (whose tree is `tree`). The selective clean's
/// record is what shows a gate which units are of which bytes, so without one nothing is kept.
pub fn keep(root: &Path, work: &Path, commit: &str, tree: &str) -> Result<(), String> {
    let kept = keep_entry(root, work, commit, tree);
    match &kept {
        Ok(()) => prune(root),
        Err(why) => refuse(root, tree, why),
    }
    kept
}

fn keep_entry(root: &Path, work: &Path, commit: &str, tree: &str) -> Result<(), String> {
    let target = work.join("target");
    // A re-clone or a clear puts real directories back, and the record then describes those.
    let linked =
        |d: &&str| fs::read_link(target.join(d)).is_ok_and(|to| to == root.join(DIR).join(d));
    if !SHARED.iter().all(linked) {
        return Err("the round's checkout stopped building under the target root".into());
    }
    if !target.join(warm::RECORD[0]).is_file() {
        return Err("the round's selective clean left no record of what it built".into());
    }
    let at = entry(root, tree);
    let _ = fs::remove_dir_all(&at);
    let named = |e: std::io::Error| format!("{}: {e}", at.display());
    fs::create_dir_all(&at).map_err(named)?;
    for d in SHARED {
        let from = root.join(DIR).join(d);
        if d == warm::BUILD_DIR && !warm::has_compiled(&from) {
            return Err(format!("the round built nothing in {}", from.display()));
        }
        if from.is_dir() {
            warm::share_tree(&from, &at.join(d))
                .map_err(|e| format!("the round's build could not be linked ({e})"))?;
        }
    }
    // Whatever the fences built after the script's stamp is of this tree too.
    fs::write(target.join(warm::RECORD[1]), "").map_err(named)?;
    for f in warm::RECORD {
        if target.join(f).is_file() {
            fs::copy(target.join(f), at.join(f)).map_err(named)?;
        }
    }
    let rustc = fs::read_to_string(target.join(".rustc-id")).map_err(named)?;
    fs::write(at.join(RUSTC), rustc).map_err(named)?;
    fs::write(at.join("built-at"), work.as_os_str().as_encoded_bytes()).map_err(named)?;
    fs::write(at.join("built-from"), commit).map_err(named)
}

/// `rustc -vV` as the round writes it beside its build.
pub fn rustc_id(verbose: &str) -> String {
    verbose
        .lines()
        .filter_map(|l| {
            l.strip_prefix("release: ")
                .or_else(|| l.strip_prefix("commit-hash: "))
        })
        .map(|v| format!("{v} "))
        .collect()
}

/// Make the kept build of `tree` the landed entry of `repo`, as built from `commit`. Err is why
/// there is nothing to hand on.
pub fn promote(
    root: &Path,
    repo: &str,
    commit: &str,
    tree: &str,
    rustc: &str,
) -> Result<(), String> {
    let at = entry(root, tree);
    let read = |f: &str| fs::read_to_string(at.join(f)).unwrap_or_default();
    let why = read(WHY);
    if !why.is_empty() {
        return Err(why);
    }
    if !at.join(warm::BUILD_DIR).is_dir() {
        return Err(format!(
            "no round on this host kept a build of tree {tree} under {}",
            root.display()
        ));
    }
    let built = read(RUSTC);
    if built.trim() != rustc.trim() {
        return Err(format!(
            "the round compiled with rustc {}, a gate compiles with rustc {}",
            built.trim(),
            rustc.trim()
        ));
    }
    let built_at = PathBuf::from(read("built-at"));
    let published = warm::publish(root, repo, commit, &built_at, true, |into| {
        SHARED
            .iter()
            .chain(&warm::RECORD)
            .filter(|f| at.join(f).exists())
            .all(|f| fs::rename(at.join(f), into.join(f)).is_ok())
    });
    let _ = fs::remove_dir_all(&at);
    published
        .then_some(())
        .ok_or_else(|| "the round's build could not be listed in the pool".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_test_id::test_id;

    fn round(t: &Path) -> (PathBuf, PathBuf) {
        let (root, work) = (t.join("root"), t.join("round-work"));
        fs::create_dir_all(work.join("target/debug")).unwrap();
        fs::write(work.join("target/debug/stale"), "x").unwrap();
        link(&root, &work).unwrap();
        fs::create_dir_all(work.join("target/debug/deps")).unwrap();
        fs::write(work.join("target/debug/deps/libx.rlib"), "lib").unwrap();
        fs::write(work.join("target/.rustc-id"), "1.0 abc ").unwrap();
        (root, work)
    }

    #[test_id(t5j2vcv)]
    #[test]
    fn a_kept_round_build_becomes_the_landed_entry_of_the_same_tree_only() {
        let t = testkit::TempDir::new("gate-handoff");
        let (root, work) = round(t.path());
        assert!(!root.join(DIR).join("debug/stale").exists());
        fs::write(work.join("target").join(warm::RECORD[0]), "record").unwrap();
        keep(&root, &work, "c-round", "t1").unwrap();

        let other = promote(&root, "r", "c-land", "t2", "1.0 abc").unwrap_err();
        assert!(other.contains("no round on this host"), "{other}");
        let rustc = promote(&root, "r", "c-land", "t1", "2.0 def").unwrap_err();
        assert!(rustc.contains("2.0 def"), "{rustc}");
        assert_eq!(warm::landed(&root, "r"), None);

        promote(&root, "r", "c-land", "t1", "1.0 abc\n").unwrap();
        assert_eq!(warm::landed(&root, "r").as_deref(), Some("c-land"));
        let dest = t.path().join("gate/debug");
        fs::create_dir_all(&dest).unwrap();
        let claim = warm::adopt(&root, "r", &dest, t.path()).unwrap();
        assert!(
            matches!(&claim, warm::Claim::Got { built_in, .. } if built_in == &work),
            "{claim:?}"
        );
        assert!(dest.join("deps/libx.rlib").is_file());
        assert!(dest.parent().unwrap().join(warm::RECORD[0]).is_file());
    }

    #[test_id(tnaohc5)]
    #[test]
    fn a_round_with_no_record_keeps_nothing_and_the_landing_is_told_why() {
        let t = testkit::TempDir::new("gate-handoff-unrecorded");
        let (root, work) = round(t.path());
        assert!(keep(&root, &work, "c", "t1").is_err());
        let why = promote(&root, "r", "c", "t1", "1.0 abc").unwrap_err();
        assert!(why.contains("no record"), "{why}");
    }

    #[test_id(txwu130)]
    #[test]
    fn a_checkout_that_stopped_building_under_the_root_keeps_nothing() {
        let t = testkit::TempDir::new("gate-handoff-recloned");
        let (root, work) = round(t.path());
        fs::remove_file(work.join("target/debug")).unwrap();
        fs::create_dir_all(work.join("target/debug")).unwrap();
        fs::write(work.join("target").join(warm::RECORD[0]), "record").unwrap();
        let why = keep(&root, &work, "c", "t1").unwrap_err();
        assert!(why.contains("stopped building under"), "{why}");
        assert!(promote(&root, "r", "c", "t1", "1.0 abc").is_err());
    }

    /// A directory on another filesystem than `than`.
    fn elsewhere(than: &Path, tag: &str) -> testkit::TempDir {
        let other = testkit::TempDir::new_in(&Path::new(system_paths::DEV).join("shm"), tag);
        let device = |p: &Path| fs::metadata(p).unwrap().dev();
        assert_ne!(
            device(than),
            device(other.path()),
            "this test needs two filesystems and {} is on the one {} is on",
            other.path().display(),
            than.display()
        );
        other
    }

    #[test_id(tw6k1zr)]
    #[test]
    #[cfg_attr(
        not(target_os = "linux"),
        ignore = "needs a second filesystem at /dev/shm"
    )]
    fn a_round_on_another_disk_takes_the_pooled_build_and_links_again_a_copy_whose_bytes_changed() {
        let t = testkit::TempDir::new("gate-round-take");
        let disk = elsewhere(t.path(), "gate-round-take-work");
        let git = |dir: &Path, args: &[&str]| {
            let ok = Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args)
                .status()
                .unwrap()
                .success();
            assert!(ok, "{args:?}");
        };
        let (repo, work, root) = (
            t.path().join("repo"),
            disk.path().join("round-work"),
            t.path().join("root"),
        );
        fs::create_dir_all(repo.join("spira")).unwrap();
        fs::write(repo.join("spira/target-clean.sh"), "exit 0\n").unwrap();
        git(&repo, &["init", "-q"]);
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "base"]);
        git(&repo, &["clone", "-q", ".", work.to_str().unwrap()]);
        // The gate's commit is one the round's clone never fetched.
        fs::write(repo.join("f"), "1").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "gated"]);

        let folder = t.path().join("builder");
        fs::create_dir_all(folder.join("debug/deps")).unwrap();
        fs::write(folder.join("debug/deps/kept.rlib"), "kept").unwrap();
        fs::write(folder.join("debug/deps/altered.rlib"), "altered").unwrap();
        let released = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(5000);
        fs::write(folder.join(warm::RECORD[0]), "record").unwrap();
        fs::File::create(folder.join(warm::RECORD[2]))
            .unwrap()
            .set_modified(released)
            .unwrap();
        let ran = warm::compiled_hashes(&folder).unwrap();
        warm::donate_shared(&root, "r", &folder, &repo, &ran, 1 << 20).unwrap();
        let pooled = |root: &Path| {
            fs::read_dir(root.join(warm::POOL).join("r"))
                .unwrap()
                .flatten()
                .map(|e| e.path())
                .find(|p| p.is_dir())
                .unwrap()
        };
        fs::write(pooled(&root).join("debug/deps/altered.rlib"), "tampered").unwrap();
        fs::create_dir_all(work.join("target/release")).unwrap();
        fs::create_dir_all(work.join("target/unittest")).unwrap();

        let line = take(&root, "r", &repo, &work).unwrap();

        assert!(line.contains("; 1 builder-copied files"), "{line}");
        let debug = work.join("target/debug");
        assert_eq!(
            fs::read_to_string(debug.join("deps/kept.rlib")).unwrap(),
            "kept"
        );
        assert!(!debug.join("deps/altered.rlib").exists());
        assert!(pooled(&root).join("debug/deps/kept.rlib").is_file());
        assert!(work.join("target/release").is_dir());
        assert!(!work.join("target/unittest").exists());
        let record = |f: &str| work.join("target").join(f);
        assert_eq!(
            fs::read_to_string(record(warm::RECORD[0])).unwrap(),
            "record"
        );
        let at = fs::metadata(record(warm::RECORD[2])).unwrap().modified();
        assert_eq!(at.unwrap(), released, "the clean reads the record's age");
        assert!(take(&root, "other", &repo, &work).is_err());

        fs::write(record(".rustc-id"), "1.0 abc ").unwrap();
        keep(&root, &work, "c-round", "t1").unwrap();
        promote(&root, "r", "c-land", "t1", "1.0 abc").unwrap();
        assert_eq!(warm::landed(&root, "r").as_deref(), Some("c-land"));
    }

    #[test_id(tq3n8hf)]
    #[test]
    #[cfg_attr(
        not(target_os = "linux"),
        ignore = "needs a second filesystem at /dev/shm"
    )]
    fn a_swap_that_fails_part_way_leaves_the_round_nothing_but_its_release_build() {
        use std::os::unix::fs::PermissionsExt;
        let t = testkit::TempDir::new("gate-round-half");
        let disk = elsewhere(t.path(), "gate-round-half-work");
        let (root, work) = (t.path().join("root"), disk.path().join("round-work"));
        link(&root, &work).unwrap();
        fs::write(work.join("target/debug/own"), "own").unwrap();
        fs::create_dir_all(work.join("target/release")).unwrap();
        fs::write(work.join("target").join(warm::RECORD[0]), "own").unwrap();
        let stage = root.join(DIR).join(TAKE);
        fs::create_dir_all(stage.join(warm::BUILD_DIR)).unwrap();
        fs::write(stage.join(warm::BUILD_DIR).join("taken"), "taken").unwrap();
        fs::write(stage.join(warm::RECORD[0]), "taken").unwrap();
        fs::write(stage.join(warm::RECORD[1]), "").unwrap();
        fs::set_permissions(stage.join(warm::RECORD[1]), fs::Permissions::from_mode(0o0)).unwrap();

        let why = install(&root, &work, &stage).unwrap_err();

        assert!(why.contains(warm::RECORD[1]), "{why}");
        for d in SHARED {
            let left = fs::read_dir(work.join("target").join(d)).unwrap().count();
            assert_eq!(left, 0, "{d}");
        }
        for f in warm::RECORD {
            assert!(!work.join("target").join(f).exists(), "{f}");
        }
        assert!(work.join("target/release").is_dir());
    }

    #[test_id(tiwpy34)]
    #[test]
    fn rustc_id_reads_the_two_lines_the_round_writes() {
        let v = "rustc 1.0\nbinary: rustc\ncommit-hash: abc\nhost: h\nrelease: 1.0\n";
        assert_eq!(rustc_id(v), "abc 1.0 ");
    }
}
