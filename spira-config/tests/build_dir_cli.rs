//! `spira-build-dir lease` is the hand-build door onto the pool dwarves lease from.

#[macro_use]
extern crate spira_test_id;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// A cargo that logs its arguments and, for `clean`, prints `summary` as cargo does.
fn stub_cargo(log: &Path, summary: Option<&str>) -> String {
    let said = summary.map_or(String::new(), |l| {
        format!("[ \"$1\" != clean ] || echo '     {l}' >&2\n")
    });
    format!("#!/bin/sh\necho \"$*\" >> {}\n{said}", log.display())
}

struct Box_ {
    _d: testkit::TempDir,
    toml: PathBuf,
    base: PathBuf,
    bin: String,
    log: PathBuf,
    tree: PathBuf,
}

fn setup(name: &str) -> Box_ {
    let d = testkit::TempDir::new(name);
    let base = d.path().join("pool");
    let toml = spira_config::process::fixture_toml(
        d.path(),
        &[
            ("SPIRA_DWARF_BUILD_BASE", base.to_str().unwrap()),
            ("SPIRA_DWARF_BUILD_BUDGET_GIB", "60"),
            ("SPIRA_DWARF_BUILD_FOLDERS_PER_REPO", "5"),
        ],
    );
    let bindir = d.path().join("bin");
    let log = d.path().join("cargo.log");
    std::fs::create_dir_all(&bindir).unwrap();
    testkit::write_exe(
        bindir.join("cargo"),
        &stub_cargo(&log, Some("Removed 3 files, 1.5GiB total")),
    );
    let tree = d.path().join("tree");
    for c in ["a", "b"] {
        std::fs::create_dir_all(tree.join(c).join("src")).unwrap();
        std::fs::write(
            tree.join(c).join("Cargo.toml"),
            format!("[package]\nname = \"crate-{c}\"\n"),
        )
        .unwrap();
        std::fs::write(tree.join(c).join("src/lib.rs"), "pub fn f() {}\n").unwrap();
    }
    std::fs::write(
        tree.join("Cargo.toml"),
        "[workspace]\nmembers = [\"a\", \"b\"]\n",
    )
    .unwrap();
    std::fs::write(tree.join("Cargo.lock"), "# lock\n").unwrap();
    let bin = format!(
        "{}:{}",
        bindir.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    Box_ {
        _d: d,
        toml,
        base,
        bin,
        log,
        tree,
    }
}

impl Box_ {
    fn run(&self, who: &str, holder: &Child, extra: &[&str]) -> std::process::Output {
        let home = spira_config::resolve::locate_home_for_process().unwrap();
        Command::new(testkit::bin_exe("spira-build-dir"))
            .args([
                "lease",
                "--who",
                who,
                "--pid",
                &holder.id().to_string(),
                "--root",
            ])
            .arg(&self.tree)
            .args(extra)
            .env_clear()
            .env("SPIRA_TOML", &self.toml)
            .env("SPIRA_HOME", &home)
            .env("PATH", &self.bin)
            .output()
            .expect("spira-build-dir runs")
    }

    fn lease(&self, who: &str, holder: &Child) -> (PathBuf, String) {
        let out = self.run(who, holder, &["--repo", "spira"]);
        let err = String::from_utf8_lossy(&out.stderr).to_string();
        assert!(out.status.success(), "lease failed: {err}");
        (
            PathBuf::from(String::from_utf8(out.stdout).unwrap().trim()),
            err,
        )
    }
}

fn sleeper() -> Child {
    Command::new("sleep")
        .arg("60")
        .stdout(Stdio::null())
        .spawn()
        .unwrap()
}

fn wait_released(b: &Box_) {
    // The holder notices the exit, records the tree and empties the lock file.
    let lock = b.base.join("spira/1.lock");
    let deadline = Instant::now() + Duration::from_secs(20); // clock-safe: a cap on waiting for the holder to empty the lock file
    while std::fs::metadata(&lock).map_or(0, |m| m.len()) > 0 && Instant::now() < deadline {
        // clock-safe: cap on the wait for the marker file
        std::thread::sleep(Duration::from_millis(100)); // clock-safe: poll of the marker file
    }
    assert_eq!(
        std::fs::metadata(&lock).map_or(0, |m| m.len()),
        0,
        "the holder released"
    );
}

#[test_id(tqkebmx)]
#[test]
fn a_hand_lease_without_a_repository_is_refused_with_the_usage() {
    let b = setup("bdcli-no-repo");
    let mut p = sleeper();
    let out = b.run("hand-1", &p, &[]);
    let _ = (p.kill(), p.wait());
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{err}");
    assert!(
        err.contains("usage: spira-build-dir lease")
            && err.contains(" --repo <name>")
            && !err.contains("[--repo"),
        "{err}"
    );
    assert!(
        out.stdout.is_empty() && !b.base.exists(),
        "nothing is leased"
    );
}

#[test_id(tf1jg2k)]
#[test]
fn a_hand_lease_prints_the_first_folder_of_the_repository_it_names() {
    let b = setup("bdcli-repo-path");
    let mut p = sleeper();
    let (dir, err) = b.lease("hand-1", &p);
    assert_eq!(dir, b.base.join("spira/1"), "{err}");
    release(&b, &mut p);
}

#[test_id(taybyg1)]
#[test]
fn a_hand_lease_at_the_configured_ceiling_is_refused_naming_the_repository_and_the_key() {
    let b = setup("bdcli-ceiling");
    let toml = spira_config::process::fixture_toml(
        b._d.path(),
        &[
            ("SPIRA_DWARF_BUILD_BASE", b.base.to_str().unwrap()),
            ("SPIRA_DWARF_BUILD_BUDGET_GIB", "60"),
            ("SPIRA_DWARF_BUILD_FOLDERS_PER_REPO", "1"),
        ],
    );
    let b = Box_ { toml, ..b };
    let (mut p1, mut p2) = (sleeper(), sleeper());
    b.lease("hand-1", &p1);
    let out = b.run("hand-2", &p2, &["--repo", "spira"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success() && out.stdout.is_empty(), "{err}");
    assert!(
        err.contains("repo:spira already has 1 build folders leased")
            && err.contains("(SPIRA_DWARF_BUILD_FOLDERS_PER_REPO)"),
        "{err}"
    );
    let _ = (p2.kill(), p2.wait());
    release(&b, &mut p1);
}

#[test_id(tgnime4)]
#[test]
fn a_hand_lease_says_which_flat_folders_it_moved_and_deleted() {
    let b = setup("bdcli-migrate");
    for (n, repo) in [(1, Some("spira")), (2, None)] {
        std::fs::create_dir_all(b.base.join(format!("dir.{n}/debug"))).unwrap();
        std::fs::write(b.base.join(format!("dir.{n}.lock")), "").unwrap();
        if let Some(repo) = repo {
            std::fs::write(b.base.join(format!("dir.{n}.repo")), repo).unwrap();
        }
    }
    let mut p = sleeper();
    let (_, err) = b.lease("hand-1", &p);
    assert!(
        err.contains("moved flat build directory") && err.contains("deleted flat build directory"),
        "{err}"
    );
    release(&b, &mut p);
}

#[test_id(tb8p4y6)]
#[test]
fn a_released_folders_record_holds_the_tree_id_and_toolchain_hash_of_the_tree_it_built() {
    let b = setup("bdcli-record-tree");
    std::fs::write(b.tree.join("rust-toolchain"), "abc").unwrap();
    let git = |args: &[&str]| {
        let o = Command::new("git")
            .arg("-C")
            .arg(&b.tree)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .output()
            .unwrap();
        assert!(o.status.success(), "{args:?}");
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    };
    git(&["init", "-q"]);
    git(&["add", "."]);
    git(&["commit", "-qm", "tree"]);
    let mut p = sleeper();
    let (d, _) = b.lease("hand-1", &p);
    release(&b, &mut p);
    let record = spira_config::build_dir::read_record(&d).unwrap();
    assert_eq!(record.tree, Some(git(&["rev-parse", "HEAD^{tree}"])));
    assert_eq!(
        record.toolchain.as_deref(),
        Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
    );
}

#[test_id(tqvbzcp)]
#[test]
fn two_concurrent_hand_leases_get_different_owned_directories() {
    let b = setup("bdcli-two");
    let (mut p1, mut p2) = (sleeper(), sleeper());
    let (d1, _) = b.lease("hand-1", &p1);
    let (d2, _) = b.lease("hand-2", &p2);
    assert_ne!(d1, d2, "a live lease is never handed out twice");
    assert!(
        d1.starts_with(&b.base) && d2.starts_with(&b.base),
        "both come from the dwarves' pool"
    );
    let _ = (p1.kill(), p2.kill(), p1.wait(), p2.wait());
}

#[test_id(tiw0ppl)]
#[test]
fn a_lease_after_the_holder_exits_reuses_the_warm_directory_with_a_selective_clean() {
    let b = setup("bdcli-warm");
    let mut p1 = sleeper();
    let (d1, err) = b.lease("hand-1", &p1);
    assert!(err.contains("— new"), "{err}");
    assert_eq!(
        std::fs::read_to_string(&b.log).unwrap().trim(),
        "clean --workspace",
        "a target with no record cleans the whole workspace: {err}"
    );
    std::fs::create_dir_all(d1.join("debug/deps")).unwrap();
    std::fs::write(d1.join("debug/deps/libdep.rlib"), "dep").unwrap();
    let _ = (p1.kill(), p1.wait());
    wait_released(&b);
    std::fs::write(b.tree.join("b/src/lib.rs"), "pub fn f() { let _ = 1; }\n").unwrap();
    let _ = std::fs::remove_file(&b.log);
    let mut p2 = sleeper();
    let (d2, err) = b.lease("hand-2", &p2);
    assert_eq!(d2, d1, "the released directory is reused");
    assert!(err.contains("— warm"), "{err}");
    assert!(
        d1.join("debug/deps/libdep.rlib").exists(),
        "dependencies stay warm"
    );
    assert_eq!(
        cargo_log(&b),
        "",
        "the changed crate loses its fingerprints; cargo cleans nothing: {err}"
    );
    let _ = (p2.kill(), p2.wait());
}

/// The holder's report lines, once `count` of them are on disk.
fn wait_reports(log: &Path, count: usize) -> Vec<String> {
    let deadline = Instant::now() + Duration::from_secs(20); // clock-safe: a cap on waiting for the holder's report line
    loop {
        let text = std::fs::read_to_string(log).unwrap_or_default();
        let lines: Vec<String> = text
            .lines()
            .filter(|l| l.contains("build folder "))
            .map(String::from)
            .collect();
        // clock-safe: cap on the wait for the marker file
        if lines.len() >= count || Instant::now() >= deadline {
            assert_eq!(lines.len(), count, "{text}");
            return lines;
        }
        std::thread::sleep(Duration::from_millis(100)); // clock-safe: poll of the marker file
    }
}

#[test_id(twd8bwc)]
#[test]
fn each_released_hand_lease_logs_one_report_with_its_state_and_first_build_seconds() {
    let b = setup("bdcli-report");
    let run = b._d.path().join("run");
    let toml = spira_config::process::fixture_toml(
        b._d.path(),
        &[
            ("SPIRA_DWARF_BUILD_BASE", b.base.to_str().unwrap()),
            ("SPIRA_DWARF_BUILD_BUDGET_GIB", "60"),
            ("SPIRA_DWARF_BUILD_FOLDERS_PER_REPO", "5"),
            ("SPIRA_RUN", run.to_str().unwrap()),
        ],
    );
    let b = Box_ { toml, ..b };
    let log = run.join("build-dir.log");

    let mut p1 = sleeper();
    let (dir, _) = b.lease("hand-1", &p1);
    release(&b, &mut p1);
    let first = wait_reports(&log, 1).remove(0);
    let want = format!(
        "build folder {} repo:spira item:hand-1 state:new first_build_secs:none",
        dir.display()
    );
    assert!(first.ends_with(&want), "{first}");

    let mut p2 = sleeper();
    b.lease("hand-2", &p2);
    spira_config::build_dir::note_first_build(
        &dir.join("debug"),
        std::time::Duration::from_secs(12),
    );
    release(&b, &mut p2);
    let second = wait_reports(&log, 2).remove(1);
    assert!(
        second.ends_with("item:hand-2 state:warm first_build_secs:12"),
        "{second}"
    );

    std::fs::write(b.tree.join("b/src/lib.rs"), "pub fn f() { let _ = 1; }\n").unwrap();
    let mut p3 = sleeper();
    b.lease("hand-3", &p3);
    release(&b, &mut p3);
    let third = wait_reports(&log, 3).remove(2);
    assert!(
        third.ends_with("item:hand-3 state:cleaned-crates first_build_secs:none"),
        "{third}"
    );
}

#[test_id(tpean4g)]
#[test]
fn the_hand_lease_report_log_rotates_at_its_cap() {
    let b = setup("bdcli-report-cap");
    let run = b._d.path().join("run");
    let toml = spira_config::process::fixture_toml(
        b._d.path(),
        &[
            ("SPIRA_DWARF_BUILD_BASE", b.base.to_str().unwrap()),
            ("SPIRA_DWARF_BUILD_BUDGET_GIB", "60"),
            ("SPIRA_DWARF_BUILD_FOLDERS_PER_REPO", "5"),
            ("SPIRA_RUN", run.to_str().unwrap()),
        ],
    );
    let b = Box_ { toml, ..b };
    let log = run.join("build-dir.log");
    std::fs::create_dir_all(&run).unwrap();
    std::fs::write(&log, "old\n".repeat(1 << 18)).unwrap();
    std::fs::write(run.join("build-dir.log.1"), "older\n").unwrap();
    let mut p = sleeper();
    b.lease("hand-1", &p);
    release(&b, &mut p);
    wait_reports(&log, 1);
    assert_eq!(
        std::fs::metadata(run.join("build-dir.log.1"))
            .unwrap()
            .len(),
        1 << 20,
        "the full log replaced the one before"
    );
    assert!(std::fs::metadata(&log).unwrap().len() < 1024);
}

const LEASE_BYTES: &str = "pub fn f() {}\n";

fn release(b: &Box_, holder: &mut Child) {
    let _ = (holder.kill(), holder.wait());
    wait_released(b);
}

fn cargo_log(b: &Box_) -> String {
    std::fs::read_to_string(&b.log)
        .unwrap_or_default()
        .trim()
        .to_string()
}

#[test_id(tbhoa5h)]
#[test]
fn a_hand_lease_is_held_with_its_pids_cgroup_and_its_root_and_released_without_them() {
    let b = setup("bdcli-holder");
    let mut p = sleeper();
    let (dir, _) = b.lease("hand-1", &p);
    let bases = [b.base.clone()];
    let cgroup =
        std::fs::read_to_string(format!("{}/{}/cgroup", system_paths::PROC, p.id())).unwrap();
    let want = cgroup
        .lines()
        .find_map(|l| l.strip_prefix("0::"))
        .unwrap()
        .trim_start_matches('/')
        .to_string();
    let held = spira_config::build_dir::held(&bases);
    assert_eq!(
        held,
        [spira_config::build_dir::HeldLease {
            kind: spira_config::build_dir::HolderKind::Hand,
            who: "hand-1".into(),
            repo: "spira".into(),
            tree: b.tree.display().to_string(),
            dir,
            cgroup: want
        }]
    );
    release(&b, &mut p);
    assert_eq!(spira_config::build_dir::held(&bases), []);
}

#[test_id(tvhsbzd)]
#[test]
fn a_release_cleans_a_crate_changed_during_the_lease_and_the_next_lease_trusts_the_record() {
    let b = setup("bdcli-record");
    let mut p1 = sleeper();
    let (d1, _) = b.lease("hand-1", &p1);
    release(&b, &mut p1);

    let _ = std::fs::remove_file(&b.log);
    let mut p2 = sleeper();
    let (d2, err) = b.lease("hand-2", &p2);
    assert_eq!(d2, d1, "the released directory is reused");
    assert!(!b.log.exists(), "the same tree again cleans nothing: {err}");
    release(&b, &mut p2);
    assert!(
        !b.log.exists(),
        "an unchanged tree cleans nothing on release"
    );

    let mut p3 = sleeper();
    b.lease("hand-3", &p3);
    let _ = std::fs::remove_file(&b.log);
    std::fs::write(b.tree.join("a/src/lib.rs"), "pub fn f() { let _ = 2; }\n").unwrap();
    release(&b, &mut p3);
    assert_eq!(
        cargo_log(&b),
        "",
        "release cleans only the crate changed in the lease"
    );

    let a = std::fs::File::options()
        .write(true)
        .open(b.tree.join("a/src/lib.rs"))
        .unwrap();
    std::fs::write(b.tree.join("a/src/lib.rs"), LEASE_BYTES).unwrap();
    a.set_modified(std::time::SystemTime::now() - Duration::from_secs(3600))
        .unwrap();
    let _ = std::fs::remove_file(&b.log);
    let mut p4 = sleeper();
    let (d4, err) = b.lease("hand-4", &p4);
    assert_eq!(d4, d1);
    assert_eq!(
        cargo_log(&b),
        "",
        "bytes that differ from the release record are cleaned: {err}"
    );
    let _ = (p4.kill(), p4.wait());
}

fn touched_after_record(dir: &Path, file: &Path) {
    let record = std::fs::metadata(dir.join(".unit-tests-built-manifest"))
        .unwrap()
        .modified()
        .unwrap();
    // clock-safe: the mtime is set relative to the record, not to the wall clock
    let f = std::fs::File::options().write(true).open(file).unwrap();
    f.set_modified(record + Duration::from_secs(1)).unwrap();
}

#[test_id(t7idqqx)]
#[test]
fn a_file_rewritten_with_the_same_bytes_during_the_lease_is_cleaned_on_release() {
    let b = setup("bdcli-same-bytes");
    let mut p1 = sleeper();
    let (d1, _) = b.lease("hand-1", &p1);
    let _ = std::fs::remove_file(&b.log);
    std::fs::write(b.tree.join("a/src/lib.rs"), LEASE_BYTES).unwrap();
    touched_after_record(&d1, &b.tree.join("a/src/lib.rs"));
    release(&b, &mut p1);
    assert_eq!(cargo_log(&b), "");
}

#[test_id(tx3uue5)]
#[test]
fn a_lockfile_change_during_the_lease_cleans_the_workspace_on_release() {
    let b = setup("bdcli-lock");
    let mut p1 = sleeper();
    b.lease("hand-1", &p1);
    let _ = std::fs::remove_file(&b.log);
    std::fs::write(b.tree.join("Cargo.lock"), "# lock changed\n").unwrap();
    release(&b, &mut p1);
    assert_eq!(cargo_log(&b), "clean --workspace");
}

#[test_id(tlf3w20)]
#[test]
fn a_file_outside_every_crate_that_a_crate_read_is_cleaned_on_release_when_touched() {
    let b = setup("bdcli-extras");
    let root = std::fs::canonicalize(&b.tree).unwrap();
    std::fs::write(root.join("doc.txt"), "doc\n").unwrap();
    let mut p1 = sleeper();
    let (d1, _) = b.lease("hand-1", &p1);
    std::fs::create_dir_all(d1.join("debug/deps")).unwrap();
    std::fs::write(
        d1.join("debug/deps/crate_a-1.d"),
        format!("x: {0}/a/src/lib.rs {0}/doc.txt\n", root.display()),
    )
    .unwrap();
    release(&b, &mut p1);

    let mut p2 = sleeper();
    let (d2, _) = b.lease("hand-2", &p2);
    let _ = std::fs::remove_file(&b.log);
    std::fs::write(root.join("doc.txt"), "doc\n").unwrap();
    touched_after_record(&d2, &root.join("doc.txt"));
    release(&b, &mut p2);
    assert_eq!(cargo_log(&b), "");
}

#[test_id(tp6an86)]
#[test]
fn a_changed_file_that_a_units_dep_info_names_under_a_sibling_tree_cleans_its_crate_at_lease() {
    let b = setup("bdcli-sibling-extras");
    let sibling = std::fs::canonicalize(&b.tree)
        .unwrap()
        .with_file_name("other-tree");
    std::fs::write(b.tree.join("doc.txt"), "doc\n").unwrap();
    let d = b.base.join("dir.1");
    clean_tree(&b, &d);
    std::fs::create_dir_all(d.join("debug/deps")).unwrap();
    std::fs::write(
        d.join("debug/deps/crate_a-1.d"),
        format!(
            "x: a/src/lib.rs {}/a/src/../../doc.txt\n",
            sibling.display()
        ),
    )
    .unwrap();
    let built = unit(&d, "crate-a-1", Some(std::time::UNIX_EPOCH));
    clean_tree(&b, &d);
    assert!(!built.exists(), "a file newly read is a change");
    let built = unit(&d, "crate-a-1", Some(std::time::UNIX_EPOCH));
    let other = unit(&d, "crate-b-2", Some(std::time::UNIX_EPOCH));
    std::fs::write(b.tree.join("doc.txt"), "changed\n").unwrap();
    clean_tree(&b, &d);
    assert!(!built.exists() && other.exists());
}

fn unit(dir: &Path, name: &str, stamp: Option<std::time::SystemTime>) -> PathBuf {
    let u = dir.join("debug/.fingerprint").join(name);
    std::fs::create_dir_all(&u).unwrap();
    if let Some(t) = stamp {
        let f = std::fs::File::create(u.join("invoked.timestamp")).unwrap();
        f.set_modified(t).unwrap();
    }
    u
}

fn edit_a_in_lease(b: &Box_) -> (Child, PathBuf) {
    let p = sleeper();
    let (d, _) = b.lease("hand-1", &p);
    let _ = std::fs::remove_file(&b.log);
    std::fs::write(b.tree.join("a/src/lib.rs"), "pub fn f() { let _ = 3; }\n").unwrap();
    (p, d)
}

#[test_id(tkq3m7a)]
#[test]
fn a_unit_stamped_after_the_edit_survives_release() {
    let b = setup("bdcli-unit-kept");
    let (mut p, d) = edit_a_in_lease(&b);
    let later = std::time::SystemTime::now() + Duration::from_secs(3600);
    let u = unit(&d, "crate-a-0123456789abcdef", Some(later));
    release(&b, &mut p);
    assert!(u.exists(), "the fresh unit stays");
    assert!(!b.log.exists(), "nothing is cleaned: {}", cargo_log(&b));
}

#[test_id(tr5n2xe)]
#[test]
fn a_unit_stamped_before_the_edit_loses_its_fingerprint_and_a_newer_sibling_stays() {
    let b = setup("bdcli-unit-stale");
    let (mut p, d) = edit_a_in_lease(&b);
    let now = std::time::SystemTime::now();
    let stale = unit(
        &d,
        "crate-a-0123456789abcdef",
        Some(now - Duration::from_secs(3600)),
    );
    let fresh = unit(
        &d,
        "crate-a-fedcba9876543210",
        Some(now + Duration::from_secs(3600)),
    );
    release(&b, &mut p);
    assert!(!stale.exists(), "the stale unit is removed");
    assert!(fresh.exists(), "the newer sibling stays");
    assert!(
        !b.log.exists(),
        "a crate with a kept unit is not cleaned: {}",
        cargo_log(&b)
    );
}

#[test_id(tz8v1cd)]
#[test]
fn an_edit_with_a_back_dated_mtime_after_the_stamp_drops_the_unit() {
    let b = setup("bdcli-unit-backdated");
    let p = sleeper();
    let (d, _) = b.lease("hand-1", &p);
    let mut p = p;
    let _ = std::fs::remove_file(&b.log);
    let u = unit(
        &d,
        "crate-a-0123456789abcdef",
        Some(std::time::SystemTime::now() + Duration::from_secs(60)),
    );
    let f = std::fs::File::options()
        .write(true)
        .open(b.tree.join("a/src/lib.rs"))
        .unwrap();
    std::fs::write(b.tree.join("a/src/lib.rs"), "pub fn f() { let _ = 4; }\n").unwrap();
    f.set_modified(std::time::SystemTime::now() - Duration::from_secs(7200))
        .unwrap();
    // ctime is now; push the stamp behind it
    std::fs::File::options()
        .write(true)
        .open(u.join("invoked.timestamp"))
        .unwrap()
        .set_modified(std::time::SystemTime::now() - Duration::from_secs(3600))
        .unwrap();
    release(&b, &mut p);
    assert!(!u.exists(), "ctime newer than the stamp drops the unit");
    assert_eq!(cargo_log(&b), "");
}

#[test_id(tm4w9ze)]
#[test]
fn a_unit_with_no_timestamp_is_removed_and_a_deleted_file_cleans_its_crate() {
    let b = setup("bdcli-unit-nostamp");
    let (mut p, d) = edit_a_in_lease(&b);
    let bare = unit(&d, "crate-a-0123456789abcdef", None);
    release(&b, &mut p);
    assert!(!bare.exists(), "a unit with no timestamp is removed");
    assert_eq!(cargo_log(&b), "");

    let mut p2 = sleeper();
    let (d2, _) = b.lease("hand-2", &p2);
    let _ = std::fs::remove_file(&b.log);
    std::fs::remove_file(b.tree.join("b/src/lib.rs")).unwrap();
    let fresh = unit(
        &d2,
        "crate-b-0123456789abcdef",
        Some(std::time::SystemTime::now() + Duration::from_secs(3600)),
    );
    release(&b, &mut p2);
    assert!(
        !fresh.exists(),
        "a deleted file drops the crate's fingerprints whatever their stamps"
    );
    assert_eq!(cargo_log(&b), "", "and cargo cleans nothing");
}

// These spawn the clean script because it is what is under test: the rule exists only in it.
fn try_clean_as(b: &Box_, dir: &Path, release: bool) -> Result<String, String> {
    let home = spira_config::resolve::locate_home_for_process().unwrap();
    spira_config::build_dir::clean(
        &home.join(spira_config::build_dir::CLEAN_SCRIPT),
        &b.tree,
        dir,
        &b.bin,
        release,
        "sp-test",
        None,
    )
}

fn clean_as(b: &Box_, dir: &Path, release: bool) -> String {
    try_clean_as(b, dir, release).unwrap()
}

fn clean_tree(b: &Box_, dir: &Path) -> String {
    clean_as(b, dir, false)
}

fn backdate(file: &Path, secs: u64) {
    // clock-safe: sets an mtime in the past; nothing waits on the clock
    let to = std::time::SystemTime::now() - Duration::from_secs(secs);
    std::fs::File::options()
        .append(true)
        .create(true)
        .open(file)
        .unwrap()
        .set_modified(to)
        .unwrap();
}

#[test_id(tq4lk1a)]
#[test]
fn a_tree_whose_lockfile_alone_differs_cleans_nothing_at_lease() {
    let b = setup("bdcli-lock-only");
    let d = b.base.join("dir.1");
    clean_tree(&b, &d);
    let _ = std::fs::remove_file(&b.log);
    std::fs::write(b.tree.join("Cargo.lock"), "# another tree's lock\n").unwrap();
    let said = clean_tree(&b, &d);
    assert!(said.contains("only Cargo.lock changed"), "{said}");
    assert!(!b.log.exists(), "cargo clean ran: {}", cargo_log(&b));
    let _ = std::fs::remove_file(&b.log);
    let again = clean_tree(&b, &d);
    assert!(
        !again.contains("clean"),
        "the new lock is the record now, so there is nothing to say: {again}"
    );
    assert!(!b.log.exists());
}

#[test_id(tq4lk2b)]
#[test]
fn a_tree_whose_lockfile_and_one_crate_differ_cleans_that_crate_at_lease() {
    let b = setup("bdcli-lock-and-crate");
    let d = b.base.join("dir.1");
    clean_tree(&b, &d);
    let _ = std::fs::remove_file(&b.log);
    std::fs::write(b.tree.join("Cargo.lock"), "# another tree's lock\n").unwrap();
    std::fs::write(b.tree.join("a/src/lib.rs"), "pub fn f() { let _ = 2; }\n").unwrap();
    clean_tree(&b, &d);
    assert_eq!(cargo_log(&b), "");
}

#[test_id(tpmwghf)]
#[test]
fn a_tree_whose_workspace_manifest_alone_differs_cleans_nothing_at_lease() {
    let b = setup("bdcli-root-manifest");
    let d = b.base.join("dir.1");
    clean_tree(&b, &d);
    let _ = std::fs::remove_file(&b.log);
    std::fs::write(b.tree.join("Cargo.lock"), "# another tree's lock\n").unwrap();
    std::fs::write(
        b.tree.join("Cargo.toml"),
        "[workspace]\nmembers = [\"a\", \"b\"]\n# changed\n",
    )
    .unwrap();
    let said = clean_tree(&b, &d);
    assert!(
        said.contains("Cargo.toml Cargo.lock changed") && said.contains("nothing cleaned"),
        "{said}"
    );
    assert_eq!(cargo_log(&b), "");
    assert_eq!(report(&d).acts, []);
}

#[test_id(t8o35kd)]
#[test]
fn a_tree_whose_toolchain_pin_alone_differs_cleans_nothing_at_lease() {
    let b = setup("bdcli-toolchain-pin");
    let d = b.base.join("dir.1");
    clean_tree(&b, &d);
    let _ = std::fs::remove_file(&b.log);
    std::fs::write(
        b.tree.join("rust-toolchain.toml"),
        "[toolchain]\nchannel = \"1.80.0\"\n",
    )
    .unwrap();
    let said = clean_tree(&b, &d);
    assert_eq!(cargo_log(&b), "", "{said}");
    assert_eq!(report(&d).acts, [], "{said}");
    assert!(
        said.contains("rust-toolchain.toml changed") && said.contains("nothing cleaned"),
        "{said}"
    );
}

#[test_id(tv398fu)]
#[test]
fn a_tree_whose_workspace_manifest_and_one_crate_differ_cleans_that_crate_at_lease() {
    let b = setup("bdcli-root-manifest-and-crate");
    let d = b.base.join("dir.1");
    clean_tree(&b, &d);
    std::fs::write(
        b.tree.join("Cargo.toml"),
        "[workspace]\nmembers = [\"a\", \"b\"]\n# changed\n",
    )
    .unwrap();
    std::fs::write(b.tree.join("a/src/lib.rs"), "pub fn f() { let _ = 2; }\n").unwrap();
    clean_tree(&b, &d);
    let a = only_act(&d);
    assert_eq!(kind(&a), ("per-crate", "bytes-changed"));
    assert_eq!(a.crates, ["crate-a"]);
}

#[test_id(twe3gkx)]
#[test]
fn a_changed_cargo_config_still_cleans_the_workspace_at_lease() {
    let b = setup("bdcli-cargo-config");
    let d = b.base.join("dir.1");
    clean_tree(&b, &d);
    std::fs::create_dir_all(b.tree.join(".cargo")).unwrap();
    std::fs::write(b.tree.join(".cargo/config.toml"), "[env]\nX = \"1\"\n").unwrap();
    clean_tree(&b, &d);
    let a = only_act(&d);
    assert_eq!(kind(&a), ("whole-workspace", "build-input-changed"));
    assert_eq!(a.inputs, [".cargo/config.toml"]);
}

#[test_id(tdz8wsf)]
#[test]
fn a_lease_time_wipe_by_a_cargo_config_names_the_file_on_every_clean_series() {
    let b = setup("bdcli-cargo-config-series");
    let d = b.base.join("dir.1");
    clean_tree(&b, &d);
    std::fs::create_dir_all(b.tree.join(".cargo")).unwrap();
    std::fs::write(b.tree.join(".cargo/config.toml"), "[env]\nX = \"1\"\n").unwrap();
    clean_tree(&b, &d);
    let series =
        spira_config::build_dir::clean_series(&report(&d), &d, "lease", "sp-test", Some("spira"));
    assert!(!series.is_empty());
    for s in &series {
        assert!(
            s.labels
                .contains(&("inputs".to_string(), ".cargo/config.toml".to_string())),
            "{s:?}"
        );
    }
}

/// A record written before `.cargo` configs were hashed canonically holds the file's raw hash.
#[test_id(t1d3c42)]
#[test]
fn a_record_holding_a_cargo_configs_raw_hash_wipes_the_unchanged_tree_once() {
    let b = setup("bdcli-cargo-config-raw-record");
    let d = b.base.join("dir.1");
    let (host, _) = host_and_sandbox_cargo_configs();
    std::fs::create_dir_all(b.tree.join(".cargo")).unwrap();
    std::fs::write(b.tree.join(".cargo/config.toml"), &host).unwrap();
    clean_tree(&b, &d);
    let sum = Command::new("sha256sum")
        .current_dir(&b.tree)
        .arg(".cargo/config.toml")
        .output()
        .expect("sha256sum spawns");
    assert!(sum.status.success());
    let raw = String::from_utf8(sum.stdout).unwrap();
    let record = d.join(".unit-tests-built-manifest");
    let recorded = std::fs::read_to_string(&record).unwrap();
    let canonical = recorded
        .lines()
        .find(|l| l.ends_with("  .cargo/config.toml"))
        .expect("the record names the config");
    assert_ne!(
        canonical,
        raw.trim_end(),
        "the two forms must differ, or the old record is the new one"
    );
    std::fs::write(&record, recorded.replace(canonical, raw.trim_end())).unwrap();
    clean_tree(&b, &d);
    let a = only_act(&d);
    assert_eq!(kind(&a), ("whole-workspace", "build-input-changed"));
    assert_eq!(a.inputs, [".cargo/config.toml"]);
    clean_tree(&b, &d);
    assert_eq!(
        report(&d).acts,
        [],
        "the wipe rewrote the record, so it happens once"
    );
}

/// This repository's `.cargo/config.toml` as the host sees it, and testenv's overlay of it. A
/// sandboxed test sees the overlay at the first path too, so that one is read from the commit.
fn host_and_sandbox_cargo_configs() -> (String, String) {
    let root = spira_config::resolve::checkout_root_for_process().unwrap();
    let out = Command::new("git")
        .arg("-C")
        .arg(&root)
        .args(["show", "HEAD:.cargo/config.toml"])
        .output()
        .expect("git spawns");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let host = String::from_utf8(out.stdout).unwrap();
    let sandbox =
        std::fs::read_to_string(root.join("tools/test-sandbox/cargo-config.toml")).unwrap();
    assert_ne!(
        host, sandbox,
        "the two views must differ, or comparing them proves nothing"
    );
    (host, sandbox)
}

#[test_id(tphfrg9)]
#[test]
fn the_sandbox_and_the_host_cargo_configs_do_not_clean_each_others_workspace() {
    let b = setup("bdcli-cargo-config-overlay");
    let d = b.base.join("dir.1");
    let (host, sandbox) = host_and_sandbox_cargo_configs();
    let config = b.tree.join(".cargo/config.toml");
    std::fs::create_dir_all(b.tree.join(".cargo")).unwrap();
    std::fs::write(&config, &host).unwrap();
    clean_tree(&b, &d);
    for (seen, view) in [
        ("sandbox after host", &sandbox),
        ("host after sandbox", &host),
    ] {
        let _ = std::fs::remove_file(&b.log);
        std::fs::write(&config, view).unwrap();
        let said = clean_tree(&b, &d);
        let acts = report(&d).acts;
        assert!(
            acts.iter().all(|a| a.branch != "whole-workspace"),
            "{seen}: {acts:?}\n{said}"
        );
        assert!(
            !cargo_log(&b).contains("clean --workspace"),
            "{seen}: {}",
            cargo_log(&b)
        );
    }
}

#[test_id(tzbsqfb)]
#[test]
fn a_target_setting_other_than_the_runner_still_cleans_the_workspace_at_lease() {
    let b = setup("bdcli-cargo-config-linker");
    let d = b.base.join("dir.1");
    let (host, _) = host_and_sandbox_cargo_configs();
    let config = b.tree.join(".cargo/config.toml");
    std::fs::create_dir_all(b.tree.join(".cargo")).unwrap();
    std::fs::write(&config, &host).unwrap();
    clean_tree(&b, &d);
    let header = "[target.x86_64-unknown-linux-gnu]\n";
    assert!(host.contains(header), "{host}");
    std::fs::write(
        &config,
        host.replace(header, &format!("{header}linker = \"cc\"\n")),
    )
    .unwrap();
    clean_tree(&b, &d);
    let a = only_act(&d);
    assert_eq!(kind(&a), ("whole-workspace", "build-input-changed"));
    assert_eq!(a.inputs, [".cargo/config.toml"]);
}

#[test_id(tiavj1m)]
#[test]
fn a_root_package_manifest_that_differs_still_cleans_the_workspace_at_lease() {
    let b = setup("bdcli-root-package");
    let root = "[package]\nname = \"root\"\n[workspace]\nmembers = [\"a\", \"b\"]\n";
    std::fs::write(b.tree.join("Cargo.toml"), root).unwrap();
    let d = b.base.join("dir.1");
    clean_tree(&b, &d);
    std::fs::write(b.tree.join("Cargo.toml"), format!("{root}# changed\n")).unwrap();
    clean_tree(&b, &d);
    let a = only_act(&d);
    assert_eq!(kind(&a), ("whole-workspace", "build-input-changed"));
    assert_eq!(a.inputs, ["Cargo.toml"]);
}

/// The acts of a clean after the tree's `.cargo/<name>` goes from `before` to `after`.
fn acts_after_a_cargo_config_edit(
    case: &str,
    name: &str,
    before: &str,
    after: &str,
) -> Vec<(String, String)> {
    let b = setup(case);
    let d = b.base.join("dir.1");
    let config = b.tree.join(".cargo").join(name);
    std::fs::create_dir_all(b.tree.join(".cargo")).unwrap();
    std::fs::write(&config, before).unwrap();
    clean_tree(&b, &d);
    std::fs::write(&config, after).unwrap();
    clean_tree(&b, &d);
    report(&d)
        .acts
        .into_iter()
        .map(|a| (a.branch, a.cause))
        .collect()
}

fn wiped() -> Vec<(String, String)> {
    vec![("whole-workspace".into(), "build-input-changed".into())]
}

#[test_id(tgg5yzl)]
#[test]
fn a_runner_key_outside_a_target_table_still_cleans_the_workspace() {
    let acts = acts_after_a_cargo_config_edit(
        "bdcli-env-runner",
        "config.toml",
        "[env]\nrunner = \"a\"\n",
        "[env]\nrunner = \"b\"\n",
    );
    assert_eq!(acts, wiped());
}

#[test_id(tgydl63)]
#[test]
fn the_extensionless_cargo_config_is_judged_without_its_target_runner_too() {
    let acts = acts_after_a_cargo_config_edit(
        "bdcli-config-no-ext",
        "config",
        "[env]\nX = \"1\"\n",
        "# c\n[env]\nX = \"1\"  \n\n[target.t]\nrunner = \"r\"\n",
    );
    assert_eq!(acts, []);
}

#[test_id(tfjxllp)]
#[test]
fn a_comment_like_line_changed_inside_a_multi_line_string_still_cleans_the_workspace() {
    for (case, q) in [
        ("bdcli-multiline-basic", "\"\"\""),
        ("bdcli-multiline-literal", "'''"),
    ] {
        let text = |line: &str| format!("[env]\nX = {q}\n# {line}\n{q}\n");
        assert_eq!(
            acts_after_a_cargo_config_edit(case, "config.toml", &text("a"), &text("b")),
            wiped(),
            "{q}"
        );
    }
}

#[test_id(t8m77od)]
#[test]
fn triple_quotes_in_a_comment_leave_the_cargo_config_judged_canonically() {
    let acts = acts_after_a_cargo_config_edit(
        "bdcli-comment-quotes",
        "config.toml",
        "# \"\"\"\n[env]\n",
        "# \"\"\"\n[env]\n[target.t]\nrunner = \"r\"\n",
    );
    assert_eq!(acts, []);
}

/// Rewrites the tree as a glob workspace holding `crates/<c>` for each of `names`.
fn glob_tree(b: &Box_, manifest: &str, names: &[&str]) {
    std::fs::write(b.tree.join("Cargo.toml"), manifest).unwrap();
    for c in names {
        let dir = b.tree.join("crates").join(c);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(
            dir.join("Cargo.toml"),
            format!("[package]\nname = \"crate-{c}\"\n"),
        )
        .unwrap();
        std::fs::write(dir.join("src/lib.rs"), "pub fn f() {}\n").unwrap();
    }
}

#[test_id(tgvzeqj)]
#[test]
fn a_workspace_with_glob_members_is_hashed_and_cleaned_per_crate() {
    let b = setup("bdcli-glob-members");
    glob_tree(&b, "[workspace]\nmembers = [\"crates/*\"]\n", &["a", "b"]);
    let d = b.base.join("dir.1");
    clean_tree(&b, &d);
    assert_eq!(kind(&only_act(&d)), ("whole-workspace", "missing-record"));
    std::fs::write(
        b.tree.join("crates/b/src/lib.rs"),
        "pub fn f() { let _ = 1; }\n",
    )
    .unwrap();
    clean_tree(&b, &d);
    let a = only_act(&d);
    assert_eq!(kind(&a), ("per-crate", "bytes-changed"));
    assert_eq!(a.crates, ["crate-b"]);
}

#[test_id(t11li9f)]
#[test]
fn a_crate_named_by_a_literal_entry_and_a_glob_is_one_member() {
    let b = setup("bdcli-glob-overlap");
    glob_tree(
        &b,
        "[workspace]\nmembers = [\"crates/a\", \"crates/*\"]\n",
        &["a"],
    );
    let d = b.base.join("dir.1");
    clean_tree(&b, &d);
    std::fs::write(
        b.tree.join("crates/a/src/lib.rs"),
        "pub fn f() { let _ = 1; }\n",
    )
    .unwrap();
    clean_tree(&b, &d);
    assert_eq!(only_act(&d).crates, ["crate-a"]);
}

#[test_id(t9mn575)]
#[test]
fn a_crate_a_glob_workspace_excludes_is_not_hashed() {
    let b = setup("bdcli-glob-exclude");
    glob_tree(
        &b,
        "[workspace]\nmembers = [\"crates/*\"]\nexclude = [\n  \"crates/x\", # not ours\n]\n",
        &["a", "x"],
    );
    let d = b.base.join("dir.1");
    clean_tree(&b, &d);
    assert_eq!(kind(&only_act(&d)), ("whole-workspace", "missing-record"));
    let _ = std::fs::remove_file(&b.log);
    std::fs::write(
        b.tree.join("crates/x/src/lib.rs"),
        "pub fn f() { let _ = 1; }\n",
    )
    .unwrap();
    clean_tree(&b, &d);
    assert_eq!(report(&d).acts, []);
    assert_eq!(cargo_log(&b), "");
}

/// `cargo test --offline --locked` in `tree`, building in `target`.
fn real_cargo_test(tree: &Path, target: &Path) -> std::process::Output {
    Command::new("cargo") // real cargo is the subject: only it decides whether a unit built under another lockfile is reused
        .args(["test", "--offline", "--locked", "-q"])
        .current_dir(tree)
        .env("CARGO_TARGET_DIR", target)
        .env("RUSTC_WRAPPER", "") // no compiler cache: the sandbox has no network, and the units must be this target's own
        .output()
        .unwrap()
}

// Real cargo, unlike the rest of this file: the claim under test is cargo's own behaviour, that a
// unit built against one resolved dependency version is not reused for a tree that resolves another.
// The clean's lockfile rule is safe only while that holds, and a fake cargo cannot show it.
#[test_id(tq4lk4d)]
#[test]
fn a_tree_whose_lockfile_alone_differs_does_not_run_the_other_trees_test_binary() {
    let d = testkit::TempDir::new("bdcli-lock-real");
    let (vendor, tree, target) = (
        d.path().join("vendor"),
        d.path().join("tree"),
        d.path().join("target"),
    );
    let sum = "0".repeat(64);
    for (version, v) in [("0.1.0", 0), ("0.1.1", 1)] {
        let dep = vendor.join(format!("dep-{version}"));
        std::fs::create_dir_all(dep.join("src")).unwrap();
        std::fs::write(
            dep.join("Cargo.toml"),
            format!("[package]\nname = \"dep\"\nversion = \"{version}\"\nedition = \"2021\"\n"),
        )
        .unwrap();
        std::fs::write(dep.join("src/lib.rs"), format!("pub const V: u32 = {v};\n")).unwrap();
        std::fs::write(
            dep.join(".cargo-checksum.json"),
            format!("{{\"files\":{{}},\"package\":\"{sum}\"}}"),
        )
        .unwrap();
    }
    std::fs::create_dir_all(tree.join("w/src")).unwrap();
    std::fs::create_dir_all(tree.join(".cargo")).unwrap();
    std::fs::write(
        tree.join("Cargo.toml"),
        "[workspace]\nmembers = [\"w\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    std::fs::write(
        tree.join("rust-toolchain.toml"),
        include_str!("../../rust-toolchain.toml"),
    )
    .unwrap();
    std::fs::write(
        tree.join(".cargo/config.toml"),
        format!(
            "[source.crates-io]\nreplace-with = \"local\"\n[source.local]\ndirectory = {:?}\n",
            vendor.display().to_string()
        ),
    )
    .unwrap();
    std::fs::write(tree.join("w/Cargo.toml"), "[package]\nname = \"w\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\ndep = \"0.1\"\n").unwrap();
    std::fs::write(
        tree.join("w/src/lib.rs"),
        "#[test]\nfn v() {\n    assert_eq!(dep::V, 1);\n}\n",
    )
    .unwrap();
    let lock = |version: &str| {
        format!("version = 3\n\n[[package]]\nname = \"dep\"\nversion = \"{version}\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum = \"{sum}\"\n\n[[package]]\nname = \"w\"\nversion = \"0.1.0\"\ndependencies = [\n \"dep\",\n]\n")
    };
    let home = spira_config::resolve::locate_home_for_process().unwrap();
    let script = home.join(spira_config::build_dir::CLEAN_SCRIPT);
    let path = std::env::var("PATH").unwrap_or_default();

    std::fs::write(tree.join("Cargo.lock"), lock("0.1.0")).unwrap();
    spira_config::build_dir::clean(&script, &tree, &target, &path, false, "sp-test", None).unwrap();
    let a = real_cargo_test(&tree, &target);
    let a_said = format!(
        "{}{}",
        String::from_utf8_lossy(&a.stdout),
        String::from_utf8_lossy(&a.stderr)
    );
    assert!(
        !a.status.success() && a_said.contains("left: 0"),
        "tree A's test runs against dep 0.1.0 and is red: {a_said}"
    );

    std::fs::write(tree.join("Cargo.lock"), lock("0.1.1")).unwrap();
    let said =
        spira_config::build_dir::clean(&script, &tree, &target, &path, false, "sp-test", None)
            .unwrap();
    assert!(
        said.contains("only Cargo.lock changed"),
        "the lease clean removes nothing: {said}"
    );
    let b = real_cargo_test(&tree, &target);
    let b_said = format!(
        "{}{}",
        String::from_utf8_lossy(&b.stdout),
        String::from_utf8_lossy(&b.stderr)
    );
    assert!(
        b.status.success(),
        "tree B built its own test binary against dep 0.1.1; it did not run tree A's: {b_said}"
    );
}

// Real cargo for the same reason: leaving the root manifest uncleaned is safe only while cargo
// keys a unit by what it takes from it.
#[test_id(t6r5r4c)]
#[test]
fn a_tree_whose_workspace_manifest_alone_differs_does_not_run_the_other_trees_test_binary() {
    let d = testkit::TempDir::new("bdcli-root-real");
    let (tree, target) = (d.path().join("tree"), d.path().join("target"));
    std::fs::create_dir_all(tree.join("w/src")).unwrap();
    std::fs::write(
        tree.join("rust-toolchain.toml"),
        include_str!("../../rust-toolchain.toml"),
    )
    .unwrap();
    std::fs::write(
        tree.join("w/Cargo.toml"),
        "[package]\nname = \"w\"\nversion.workspace = true\nedition = \"2021\"\n",
    )
    .unwrap();
    std::fs::write(
        tree.join("w/src/lib.rs"),
        "#[test]\nfn v() {\n    assert_eq!(env!(\"CARGO_PKG_VERSION\"), \"0.2.0\");\n}\n",
    )
    .unwrap();
    let write_root = |version: &str| {
        std::fs::write(tree.join("Cargo.toml"), format!("[workspace]\nmembers = [\"w\"]\nresolver = \"2\"\n[workspace.package]\nversion = \"{version}\"\n")).unwrap();
        std::fs::write(
            tree.join("Cargo.lock"),
            format!("version = 3\n\n[[package]]\nname = \"w\"\nversion = \"{version}\"\n"),
        )
        .unwrap();
    };
    let home = spira_config::resolve::locate_home_for_process().unwrap();
    let script = home.join(spira_config::build_dir::CLEAN_SCRIPT);
    let path = std::env::var("PATH").unwrap_or_default();

    write_root("0.1.0");
    spira_config::build_dir::clean(&script, &tree, &target, &path, false, "sp-test", None).unwrap();
    let a = real_cargo_test(&tree, &target);
    let a_said = format!(
        "{}{}",
        String::from_utf8_lossy(&a.stdout),
        String::from_utf8_lossy(&a.stderr)
    );
    assert!(
        !a.status.success() && a_said.contains("0.1.0"),
        "tree A's test sees version 0.1.0 and is red: {a_said}"
    );
    // As unit-tests.sh does after its run; without it the next clean drops tree A's unit as unrecorded.
    let stamped = Command::new("bash")
        .arg(&script)
        .arg("--stamp")
        .arg(&tree)
        .env("CARGO_TARGET_DIR", &target)
        .status()
        .unwrap();
    assert!(stamped.success());

    write_root("0.2.0");
    let said =
        spira_config::build_dir::clean(&script, &tree, &target, &path, false, "sp-test", None)
            .unwrap();
    let b = real_cargo_test(&tree, &target);
    let b_said = format!(
        "{}{}",
        String::from_utf8_lossy(&b.stdout),
        String::from_utf8_lossy(&b.stderr)
    );
    assert!(
        b.status.success(),
        "tree B built its own test binary at version 0.2.0; it did not run tree A's: {b_said}"
    );
    assert_eq!(
        report(&target).acts,
        [],
        "the lease clean removed nothing: {said}"
    );
}

/// A unit of `crate-a`, built before the stamp, whose dep-info names a file the record does not.
fn unmatched_unit(dir: &Path) -> PathBuf {
    let u = unit(
        dir,
        "crate-a-0123456789abcdef",
        Some(std::time::SystemTime::now() - Duration::from_secs(3600)),
    );
    let read = b"src/gone.rs";
    let mut dep_info = vec![1, 0, 0, 0, 0xff, 1, 1, 0, 0, 0, 0];
    dep_info.extend((read.len() as u32).to_le_bytes());
    dep_info.extend(read);
    dep_info.extend([0, 0, 0, 0, 0]);
    std::fs::write(u.join("dep-lib-crate_a"), dep_info).unwrap();
    u
}

#[test_id(t20ac4u)]
#[test]
fn a_unit_the_lease_cannot_match_is_removed_and_reported() {
    let b = setup("bdcli-unmatched");
    let d = b.base.join("dir.1");
    clean_tree(&b, &d);
    let u = unmatched_unit(&d);
    let said = clean_tree(&b, &d);
    assert!(!u.exists(), "{said}");
    let act = only_act(&d);
    assert_eq!(kind(&act), ("unmatched-units", "not-shown-to-match"));
    assert_eq!(act.crates, ["crate-a"]);
}

#[test_id(tkmj1ah)]
#[test]
fn a_unit_that_cannot_be_removed_fails_the_clean_and_leaves_no_record_to_trust_it_by() {
    use std::os::unix::fs::PermissionsExt;
    let b = setup("bdcli-unremovable");
    let d = b.base.join("dir.1");
    clean_tree(&b, &d);
    let u = unmatched_unit(&d);
    let parent = u.parent().unwrap();
    let mode = |m| std::fs::set_permissions(parent, std::fs::Permissions::from_mode(m)).unwrap();
    mode(0o555);
    let failed = try_clean_as(&b, &d, false);
    mode(0o755);
    failed.expect_err("the unit stays, so the clean has failed");
    assert_eq!(report(&d).failed.unwrap().step, "repoint");
    assert!(!d.join(".unit-tests-built-manifest").exists());
    assert_eq!(missing_record_inputs(&b, &d), ["repoint-unfinished"]);
}

/// `a` includes `shared/x.txt` from outside its package, in its library and in an integration
/// test; `b` depends on `a`. Built and released in checkout `A`, then copied to `B`.
struct TwoCheckouts {
    _d: testkit::TempDir,
    a: PathBuf,
    b: PathBuf,
    target: PathBuf,
}

impl TwoCheckouts {
    fn new(name: &str) -> Self {
        let d = testkit::TempDir::new(name);
        let [a, b, target] = ["A", "B", "target"].map(|n| d.path().join(n));
        let package = |name: &str, deps: &str| {
            format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{deps}")
        };
        let files = [
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"a\", \"b\"]\nresolver = \"2\"\n".into(),
            ),
            (
                "rust-toolchain.toml",
                include_str!("../../rust-toolchain.toml").into(),
            ),
            ("shared/x.txt", "old".into()),
            ("a/Cargo.toml", package("a", "")),
            (
                "a/src/lib.rs",
                "pub const X: &str = include_str!(\"../../shared/x.txt\");\n".into(),
            ),
            (
                "a/tests/it.rs",
                "#[test]\nfn sees() {\n    let want = std::env::var(\"WANT\").unwrap();\n    assert_eq!(a::X, want);\n    assert_eq!(include_str!(\"../../shared/x.txt\"), want);\n}\n".into(),
            ),
            (
                "b/Cargo.toml",
                package("b", "[dependencies]\na = { path = \"../a\" }\n"),
            ),
            ("b/src/lib.rs", "pub fn f() -> &'static str {\n    a::X\n}\n".into()),
        ];
        for (path, text) in files {
            let text: String = text;
            std::fs::create_dir_all(a.join(path).parent().unwrap()).unwrap();
            std::fs::write(a.join(path), text).unwrap();
        }
        let t = Self {
            _d: d,
            a,
            b,
            target,
        };
        t.clean(&t.a, false);
        t.build(&t.a, "old");
        t.clean(&t.a, true);
        copy_tree(&t.a, &t.b);
        t
    }

    fn clean(&self, tree: &Path, release: bool) -> String {
        let home = spira_config::resolve::locate_home_for_process().unwrap();
        spira_config::build_dir::clean(
            &home.join(spira_config::build_dir::CLEAN_SCRIPT),
            tree,
            &self.target,
            &std::env::var("PATH").unwrap_or_default(),
            release,
            "sp-test",
            None,
        )
        .unwrap()
    }

    /// `cargo test` in `tree`, requiring `a`'s test to see `want`; the packages it compiled.
    fn build(&self, tree: &Path, want: &str) -> Vec<String> {
        let out = Command::new("cargo") // real cargo is the subject: only it judges a unit fresh
            .args(["test", "--offline", "-v"])
            .current_dir(tree)
            .env("CARGO_TARGET_DIR", &self.target)
            .env("CARGO_TERM_COLOR", "never")
            .env("RUSTC_WRAPPER", "") // no compiler cache: the sandbox has no network, and the units must be this target's own
            .env("WANT", want)
            .output()
            .unwrap();
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.status.success(), "{said}");
        let mut compiled: Vec<String> = said
            .lines()
            .filter_map(|l| l.trim().strip_prefix("Compiling ")?.split(' ').next())
            .map(String::from)
            .collect();
        compiled.sort();
        compiled
    }

    /// An include edited after the lease is read from `B`, though `A` still holds the old bytes.
    fn an_edit_in_b_rebuilds_from_b(&self) {
        std::fs::write(self.b.join("shared/x.txt"), "newest").unwrap();
        assert_eq!(self.build(&self.b, "newest"), ["a", "b"]);
    }
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().map(Result::unwrap) {
        let into = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_tree(&e.path(), &into);
        } else {
            std::fs::write(into, std::fs::read(e.path()).unwrap()).unwrap();
        }
    }
}

// Real cargo, here and in the two tests below: the claim is cargo's own judgement of which units
// are fresh in a second checkout, which a fake cargo cannot show.
#[test_id(t6x3uqh)]
#[test]
fn a_second_checkout_of_the_same_bytes_compiles_nothing_though_the_first_is_deleted() {
    let t = TwoCheckouts::new("bdcli-repoint-same");
    std::fs::remove_dir_all(&t.a).unwrap();
    let said = t.clean(&t.b, false);
    assert_eq!(t.build(&t.b, "old"), Vec::<String>::new(), "{said}");
}

#[test_id(t0a77uh)]
#[test]
fn an_include_that_differs_in_the_second_checkout_is_rebuilt_from_its_own_file() {
    let t = TwoCheckouts::new("bdcli-repoint-include");
    std::fs::write(t.b.join("shared/x.txt"), "new").unwrap();
    let said = t.clean(&t.b, false);
    assert_eq!(t.build(&t.b, "new"), ["a", "b"], "{said}");
    t.an_edit_in_b_rebuilds_from_b();
}

#[test_id(tiqk6nw)]
#[test]
fn a_dependent_that_alone_differs_in_the_second_checkout_is_the_only_one_rebuilt() {
    let t = TwoCheckouts::new("bdcli-repoint-dependent");
    std::fs::write(
        t.b.join("b/src/lib.rs"),
        "pub fn f() -> &'static str {\n    &a::X[0..]\n}\n",
    )
    .unwrap();
    let said = t.clean(&t.b, false);
    assert_eq!(t.build(&t.b, "old"), ["b"], "{said}");
    t.an_edit_in_b_rebuilds_from_b();
}

#[test_id(tr116np)]
#[test]
fn an_include_edited_after_a_test_target_read_it_drops_that_unit_on_release() {
    let b = setup("bdcli-test-target-include");
    let root = std::fs::canonicalize(&b.tree).unwrap();
    std::fs::write(root.join("doc.txt"), "doc\n").unwrap();
    let mut p = sleeper();
    let (d, _) = b.lease("hand-1", &p);
    let u = unit(
        &d,
        "crate-a-0123456789abcdef",
        Some(std::time::SystemTime::now() - Duration::from_secs(3600)),
    );
    std::fs::create_dir_all(d.join("release/deps")).unwrap();
    let u_release = d.join("release/.fingerprint/crate-a-fedcba9876543210");
    std::fs::create_dir_all(&u_release).unwrap();
    std::fs::write(
        d.join("release/deps/it-fedcba9876543210.d"),
        "x: a/tests/it.rs a/tests/../../doc.txt\n",
    )
    .unwrap();
    release(&b, &mut p);
    assert!(
        !u.exists() && !u_release.exists(),
        "the crate whose test read the file is cleaned"
    );
}

// Real cargo: dropping an output because its hash has no fingerprint is safe only while cargo names
// both by one hash, for every kind of unit, and a stub cargo cannot show that.
#[test_id(tnq0xc6)]
#[test]
fn a_release_drops_a_superseded_builds_outputs_and_leaves_cargo_every_reusable_unit() {
    let d = testkit::TempDir::new("bdcli-superseded-real");
    let tree = d.path().join("tree");
    let write = |path: &str, text: &str| {
        std::fs::create_dir_all(tree.join(path).parent().unwrap()).unwrap();
        std::fs::write(tree.join(path), text).unwrap();
    };
    let package = |name: &str| {
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n")
    };
    write("Cargo.toml", "[workspace]\nmembers = [\"w\", \"m\"]\nexclude = [\"dep\"]\nresolver = \"2\"\n[profile.dev]\ndebug = \"line-tables-only\"\nsplit-debuginfo = \"unpacked\"\n");
    write(
        "rust-toolchain.toml",
        include_str!("../../rust-toolchain.toml"),
    );
    write("dep/Cargo.toml", &package("dep"));
    write("dep/src/lib.rs", "pub fn d() {}\n");
    write(
        "m/Cargo.toml",
        &format!("{}[lib]\nproc-macro = true\n", package("m")),
    );
    write("m/src/lib.rs", "extern crate proc_macro;\n#[proc_macro]\npub fn nothing(_: proc_macro::TokenStream) -> proc_macro::TokenStream {\n    Default::default()\n}\n");
    write("w/Cargo.toml", &format!("{}[features]\nextra = []\n[dependencies]\ndep = {{ path = \"../dep\" }}\nm = {{ path = \"../m\" }}\n", package("w")));
    write(
        "w/src/lib.rs",
        "m::nothing!();\npub fn f() {\n    dep::d()\n}\n#[test]\nfn t() {}\n",
    );
    write("w/src/main.rs", "fn main() {\n    w::f()\n}\n");
    write("w/tests/it.rs", "#[test]\nfn t() {\n    w::f()\n}\n");
    let base = d.path().join("pool");
    let lease = spira_config::build_dir::lease_for(
        std::slice::from_ref(&base),
        "sp-test",
        "spira",
        1,
        spira_config::build_dir::HolderKind::Hand,
    )
    .unwrap();
    let target = lease.dir().to_path_buf();
    let build = |extra: &[&str]| {
        let out = Command::new("cargo") // real cargo is the subject: only it names a unit's outputs and judges it fresh
            .args(["build", "--all-targets", "--offline", "-v"])
            .args(extra)
            .current_dir(&tree)
            .env("CARGO_TARGET_DIR", &target)
            .env("CARGO_TERM_COLOR", "never")
            .env("RUSTC_WRAPPER", "") // no compiler cache: the sandbox has no network, and the units must be this target's own
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stderr).to_string();
        assert!(out.status.success(), "{said}");
        said
    };
    let compiled = |said: &str| -> Vec<String> {
        said.lines()
            .filter_map(|l| {
                l.trim()
                    .strip_prefix("Compiling ")?
                    .split(' ')
                    .next()
                    .map(String::from)
            })
            .collect()
    };
    let outputs = || -> std::collections::BTreeSet<String> {
        std::fs::read_dir(target.join("debug/deps"))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect()
    };
    let home = spira_config::resolve::locate_home_for_process().unwrap();
    let script = home.join(spira_config::build_dir::CLEAN_SCRIPT);
    let path = std::env::var("PATH").unwrap_or_default();
    let clean = |release: bool| {
        spira_config::build_dir::clean(&script, &tree, &target, &path, release, "sp-test", None)
            .unwrap()
    };

    clean(false);
    build(&["--features", "w/extra"]);
    let superseded = outputs();
    write(
        "w/src/lib.rs",
        "m::nothing!();\npub fn f() {\n    dep::d();\n}\n#[test]\nfn t() {}\n",
    );
    build(&[]);
    let built = outputs();
    let said = clean(true);
    let released = lease.release();

    let left = outputs();
    let gone: Vec<&String> = built.difference(&left).collect();
    assert!(
        !gone.is_empty() && released.trimmed.orphaned > 0,
        "{said}\n{}",
        released.trimmed
    );
    assert!(
        gone.iter().all(|n| superseded.contains(*n)
            && (n.starts_with("w-") || n.starts_with("libw-") || n.starts_with("it-"))),
        "only the superseded build of the edited crate goes: {gone:?}"
    );
    assert!(
        gone.iter().any(|n| n.ends_with(".dwo")) && gone.iter().any(|n| n.ends_with(".rlib")),
        "{gone:?}"
    );
    let rebuilt = build(&[]);
    assert_eq!(
        compiled(&rebuilt),
        Vec::<String>::new(),
        "every unit still usable is fresh: {rebuilt}"
    );
    assert_eq!(
        compiled(&build(&["--features", "w/extra"])),
        ["w"],
        "the superseded build is the only thing cargo had to make again"
    );
}

#[test_id(thvvkjk)]
#[test]
fn a_unit_built_since_the_last_recorded_run_is_rebuilt_though_no_bytes_changed() {
    let b = setup("bdcli-foreign-build");
    let d = b.base.join("dir.1");
    clean_tree(&b, &d);
    let _ = std::fs::remove_file(&b.log);
    let later = std::time::SystemTime::now() + Duration::from_secs(3600);
    let u = unit(&d, "crate-a-0123456789abcdef", Some(later));
    let said = clean_tree(&b, &d);
    assert!(
        !u.exists(),
        "the unit another build made is dropped: {said}"
    );
    assert!(
        said.lines()
            .any(|l| l.contains("built since the last recorded run")
                && l.ends_with("rebuilding: crate-a")),
        "{said}"
    );
    assert!(
        !b.log.exists(),
        "nothing is cargo-cleaned: {}",
        cargo_log(&b)
    );
}

#[test_id(t2bk9e8)]
#[test]
fn a_unit_built_before_the_last_recorded_run_stays_warm() {
    let b = setup("bdcli-own-build");
    let d = b.base.join("dir.1");
    let earlier = std::time::SystemTime::now() - Duration::from_secs(3600);
    let u = unit(&d, "crate-a-0123456789abcdef", Some(earlier));
    clean_tree(&b, &d);
    let _ = std::fs::remove_file(&b.log);
    let said = clean_tree(&b, &d);
    assert!(u.exists(), "{said}");
    assert!(
        !said.contains("built since the last recorded run"),
        "{said}"
    );
    assert!(!b.log.exists(), "nothing is cleaned: {}", cargo_log(&b));
}

#[test_id(tiat16m)]
#[test]
fn a_release_advances_the_stamp_so_the_next_clean_keeps_the_units_the_lease_built() {
    let b = setup("bdcli-release-stamps");
    let d = b.base.join("dir.1");
    clean_tree(&b, &d);
    backdate(&d.join(".unit-tests-built-stamp"), 7200);
    let built = std::time::SystemTime::now() - Duration::from_secs(3600);
    let u = unit(&d, "crate-a-0123456789abcdef", Some(built));
    clean_as(&b, &d, true);
    let said = clean_tree(&b, &d);
    assert!(u.exists(), "{said}");
}

#[test_id(tip5b1u)]
#[test]
fn with_no_stamp_the_records_own_time_decides_which_units_are_rebuilt() {
    let b = setup("bdcli-no-stamp");
    let d = b.base.join("dir.1");
    clean_tree(&b, &d);
    let _ = std::fs::remove_file(d.join(".unit-tests-built-stamp"));
    backdate(&d.join(".unit-tests-built-manifest"), 3600);
    let now = std::time::SystemTime::now();
    let older = unit(
        &d,
        "crate-a-0123456789abcdef",
        Some(now - Duration::from_secs(7200)),
    );
    let newer = unit(
        &d,
        "crate-a-fedcba9876543210",
        Some(now - Duration::from_secs(1800)),
    );
    let said = clean_tree(&b, &d);
    assert!(older.exists(), "a unit older than the record stays: {said}");
    assert!(
        !newer.exists(),
        "a unit newer than the record is dropped: {said}"
    );
}

fn report(dir: &Path) -> spira_config::build_dir::CleanReport {
    spira_config::build_dir::clean_report(dir).expect("the clean wrote a report")
}

fn only_act(dir: &Path) -> spira_config::build_dir::CleanAct {
    let mut acts = report(dir).acts;
    assert_eq!(acts.len(), 1, "{acts:?}");
    acts.remove(0)
}

fn kind(a: &spira_config::build_dir::CleanAct) -> (&str, &str) {
    (&a.branch, &a.cause)
}

/// Whether `bytes` is `du -sb` of a unit holding `files` bytes: coreutils differ on counting the
/// directory's own size, `dir_len`.
fn is_du_of(bytes: Option<u64>, files: u64, dir_len: u64) -> bool {
    bytes == Some(files) || bytes == Some(files + dir_len)
}

#[test_id(tblk8bl)]
#[test]
fn a_directory_with_no_record_reports_a_whole_workspace_clean_with_cargos_count() {
    let b = setup("bdcli-report-new");
    let d = b.base.join("dir.1");
    clean_tree(&b, &d);
    let r = report(&d);
    let stamped = std::fs::metadata(d.join(".unit-tests-built-stamp"))
        .unwrap()
        .modified()
        .unwrap();
    assert!(
        r.rc == 0 && r.at >= stamped,
        "stamped by the script's own clock, at its exit: {r:?}"
    );
    let a = only_act(&d);
    assert_eq!(kind(&a), ("whole-workspace", "missing-record"));
    assert_eq!((a.bytes, a.files), (Some(1_610_612_736), Some(3)));
}

#[test_id(ttlo7zm)]
#[test]
fn a_changed_lockfile_at_release_reports_the_build_input_that_changed() {
    let b = setup("bdcli-report-input");
    let d = b.base.join("dir.1");
    clean_tree(&b, &d);
    std::fs::write(b.tree.join("Cargo.lock"), "# lock changed\n").unwrap();
    clean_as(&b, &d, true);
    let a = only_act(&d);
    assert_eq!(kind(&a), ("whole-workspace", "build-input-changed"));
    assert_eq!(a.inputs, ["Cargo.lock"]);
}

#[test_id(txewbqf)]
#[test]
fn a_workspace_with_no_member_reports_an_unhashable_tree() {
    let b = setup("bdcli-report-unhashable");
    std::fs::write(b.tree.join("Cargo.toml"), "[workspace]\nmembers = []\n").unwrap();
    let d = b.base.join("dir.1");
    clean_tree(&b, &d);
    assert_eq!(kind(&only_act(&d)), ("whole-workspace", "unhashable-tree"));
}

/// A clean of `dir` that must fail, with a cargo that exits non-zero; the working stub is put back.
fn failed_clean_as(b: &Box_, dir: &Path, release: bool) {
    let cargo = Path::new(b.bin.split(':').next().unwrap()).join("cargo");
    testkit::write_exe(&cargo, "#!/bin/sh\nexit 1\n");
    let r = try_clean_as(b, dir, release);
    assert!(r.is_err(), "the clean must fail: {r:?}");
    testkit::write_exe(
        &cargo,
        &stub_cargo(&b.log, Some("Removed 3 files, 1.5GiB total")),
    );
}

/// Why the next lease-time clean of `dir` says the record is gone.
fn missing_record_inputs(b: &Box_, dir: &Path) -> Vec<String> {
    clean_tree(b, dir);
    let a = only_act(dir);
    assert_eq!(kind(&a), ("whole-workspace", "missing-record"));
    a.inputs
}

#[test_id(t5rs45p)]
#[test]
fn a_wipe_after_a_failed_release_clean_names_the_release() {
    let b = setup("bdcli-gone-release-failed");
    let d = b.base.join("dir.1");
    clean_tree(&b, &d);
    std::fs::write(b.tree.join("Cargo.lock"), "# lock changed\n").unwrap();
    failed_clean_as(&b, &d, true);
    assert_eq!(missing_record_inputs(&b, &d), ["release-clean-failed"]);
}

#[test_id(txfuadj)]
#[test]
fn a_wipe_of_a_folder_never_recorded_says_so_and_a_recorded_clean_forgets_the_old_reason() {
    let b = setup("bdcli-gone-never");
    let d = b.base.join("dir.1");
    assert_eq!(missing_record_inputs(&b, &d), ["never-recorded"]);
    std::fs::write(b.tree.join("Cargo.lock"), "# lock changed\n").unwrap();
    failed_clean_as(&b, &d, true);
    clean_tree(&b, &d);
    clean_tree(&b, &d);
    assert_eq!(report(&d).acts, [], "positive control: the record is back");
    std::fs::remove_file(d.join(".unit-tests-built-manifest")).unwrap();
    assert_eq!(missing_record_inputs(&b, &d), ["never-recorded"]);
}

#[test_id(tmj1hbt)]
#[test]
fn a_wipe_after_a_failed_workspace_clean_names_the_failed_clean() {
    let b = setup("bdcli-gone-clean-all");
    let d = b.base.join("dir.1");
    clean_tree(&b, &d);
    std::fs::create_dir_all(b.tree.join(".cargo")).unwrap();
    std::fs::write(b.tree.join(".cargo/config.toml"), "[env]\nX = \"1\"\n").unwrap();
    failed_clean_as(&b, &d, false);
    assert_eq!(missing_record_inputs(&b, &d), ["clean-failed"]);
}

#[test_id(tudblhf)]
#[test]
fn a_wipe_after_a_failed_per_crate_clean_names_the_failed_clean() {
    use std::os::unix::fs::PermissionsExt;
    let b = setup("bdcli-gone-per-crate");
    let d = b.base.join("dir.1");
    clean_tree(&b, &d);
    let fingerprints = unit(&d, "crate-b-0123456789abcdef", None)
        .parent()
        .unwrap()
        .to_path_buf();
    let mode = |m: u32| {
        std::fs::set_permissions(&fingerprints, std::fs::Permissions::from_mode(m)).unwrap()
    };
    std::fs::write(b.tree.join("b/src/lib.rs"), "pub fn f() { let _ = 1; }\n").unwrap();
    mode(0o555);
    let r = try_clean_as(&b, &d, false);
    mode(0o755);
    assert!(r.is_err(), "the fingerprint cannot be removed: {r:?}");
    assert_eq!(missing_record_inputs(&b, &d), ["clean-failed"]);
}

// A script killed at its deadline runs nothing after cargo, so the reason must be on disk before it.
#[test_id(tzjf6e6)]
#[test]
fn the_reason_is_on_disk_before_a_workspace_clean_removes_anything() {
    let b = setup("bdcli-gone-before-cargo");
    let d = b.base.join("dir.1");
    clean_tree(&b, &d);
    let seen = b._d.path().join("seen");
    let stub = format!(
        "#!/bin/sh\ncat \"$CARGO_TARGET_DIR/.unit-tests-built-gone\" > {}\n",
        seen.display()
    );
    testkit::write_exe(
        Path::new(b.bin.split(':').next().unwrap()).join("cargo"),
        &stub,
    );
    std::fs::create_dir_all(b.tree.join(".cargo")).unwrap();
    std::fs::write(b.tree.join(".cargo/config.toml"), "[env]\nX = \"1\"\n").unwrap();
    clean_tree(&b, &d);
    assert_eq!(std::fs::read_to_string(&seen).unwrap(), "clean-failed\n");
    assert!(
        !d.join(".unit-tests-built-gone").exists(),
        "the rewritten record drops the reason"
    );
}

#[test_id(te45pjo)]
#[test]
fn a_folder_cleaned_after_a_failed_lease_clean_still_names_the_failed_clean() {
    let b = setup("bdcli-gone-emptied");
    let mut lease = spira_config::build_dir::lease_for(
        std::slice::from_ref(&b.base),
        "sp-test",
        "spira",
        5,
        spira_config::build_dir::HolderKind::Hand,
    )
    .unwrap();
    let d = lease.dir().to_path_buf();
    clean_tree(&b, &d);
    lease.note_tree_path(&b.tree);
    lease.after_failed_clean("the clean failed");
    assert_eq!(missing_record_inputs(&b, &d), ["clean-failed"]);
}

#[test_id(tkowt78)]
#[test]
fn a_wipe_after_a_release_of_an_unhashable_tree_names_that_release() {
    let b = setup("bdcli-gone-unhashable");
    let d = b.base.join("dir.1");
    clean_tree(&b, &d);
    let manifest = std::fs::read_to_string(b.tree.join("Cargo.toml")).unwrap();
    std::fs::write(b.tree.join("Cargo.toml"), "[workspace]\nmembers = []\n").unwrap();
    clean_as(&b, &d, true);
    std::fs::write(b.tree.join("Cargo.toml"), manifest).unwrap();
    assert_eq!(missing_record_inputs(&b, &d), ["release-unhashable-tree"]);
}

#[test_id(tudphnf)]
#[test]
fn an_edited_crate_reports_a_per_crate_clean_naming_it() {
    let b = setup("bdcli-report-crate");
    let d = b.base.join("dir.1");
    clean_tree(&b, &d);
    std::fs::write(b.tree.join("b/src/lib.rs"), "pub fn f() { let _ = 1; }\n").unwrap();
    clean_tree(&b, &d);
    let a = only_act(&d);
    assert_eq!(kind(&a), ("per-crate", "bytes-changed"));
    assert_eq!(a.crates, ["crate-b"]);
}

#[test_id(t7aa1jf)]
#[test]
fn an_edited_crate_loses_its_fingerprints_in_every_profile_and_keeps_its_outputs() {
    let b = setup("bdcli-fingerprint-clean");
    let d = b.base.join("dir.1");
    clean_tree(&b, &d);
    let keep = unit(&d, "crate-a-0123456789abcdef", None);
    let debug_b = unit(&d, "crate-b-0123456789abcdef", None);
    std::fs::write(debug_b.join("lib-crate_b"), vec![0u8; 512]).unwrap();
    let release_b = d.join("release/.fingerprint/crate-b-fedcba9876543210");
    std::fs::create_dir_all(&release_b).unwrap();
    let rlib = d.join("debug/deps/libcrate_b-0123456789abcdef.rlib");
    std::fs::create_dir_all(rlib.parent().unwrap()).unwrap();
    std::fs::write(&rlib, vec![0u8; 1 << 20]).unwrap();
    let _ = std::fs::remove_file(&b.log);
    std::fs::write(b.tree.join("b/src/lib.rs"), "pub fn f() { let _ = 1; }\n").unwrap();
    clean_tree(&b, &d);
    assert_eq!(
        cargo_log(&b),
        "",
        "no cargo clean: the outputs stay for rustc to overwrite"
    );
    assert!(
        !debug_b.exists() && !release_b.exists(),
        "crate-b's fingerprints are gone in every profile"
    );
    assert!(keep.exists(), "an unchanged crate keeps its fingerprint");
    assert!(rlib.exists(), "crate-b's compiled output stays");
    let a = only_act(&d);
    assert_eq!(kind(&a), ("per-crate", "bytes-changed"));
    assert_eq!(a.crates, ["crate-b"]);
    assert!(
        a.bytes.unwrap_or(u64::MAX) < 1 << 20,
        "the act counts the fingerprints, not the outputs: {a:?}"
    );
}

#[test_id(tisa3uc)]
#[test]
fn a_unit_built_after_the_stamp_reports_the_bytes_and_files_it_removed() {
    let b = setup("bdcli-report-unit");
    let d = b.base.join("dir.1");
    clean_tree(&b, &d);
    let later = std::time::SystemTime::now() + Duration::from_secs(3600);
    let u = unit(&d, "crate-a-0123456789abcdef", Some(later));
    std::fs::write(u.join("lib"), vec![0u8; 4096]).unwrap();
    let dir_len = std::fs::metadata(&u).unwrap().len();
    clean_tree(&b, &d);
    let a = only_act(&d);
    assert_eq!(kind(&a), ("units-built-after-stamp", ""));
    assert_eq!(a.crates, ["crate-a"]);
    assert!(is_du_of(a.bytes, 4096, dir_len), "{a:?}");
    assert_eq!(a.files, Some(2), "the file and the unit's stamp");
}

#[test_id(taeli5n)]
#[test]
fn a_release_that_drops_a_stale_unit_reports_it() {
    let b = setup("bdcli-report-release");
    let (mut p, d) = edit_a_in_lease(&b);
    let now = std::time::SystemTime::now();
    let stale = unit(
        &d,
        "crate-a-0123456789abcdef",
        Some(now - Duration::from_secs(3600)),
    );
    unit(
        &d,
        "crate-a-fedcba9876543210",
        Some(now + Duration::from_secs(3600)),
    );
    let dir_len = std::fs::metadata(&stale).unwrap().len();
    release(&b, &mut p);
    let a = only_act(&d);
    assert_eq!(kind(&a), ("release-units-dropped", ""));
    assert_eq!(a.crates, ["crate-a"]);
    assert!(is_du_of(a.bytes, 0, dir_len), "{a:?}");
    assert_eq!(a.files, Some(1));
}

#[test_id(trel889)]
#[test]
fn a_clean_with_nothing_changed_reports_no_act_over_the_last_report() {
    let b = setup("bdcli-report-none");
    let d = b.base.join("dir.1");
    clean_tree(&b, &d);
    assert_eq!(
        report(&d).acts.len(),
        1,
        "positive control: the first clean acted"
    );
    clean_tree(&b, &d);
    assert_eq!(report(&d).acts, []);
}

#[test_id(tb81g9z)]
#[test]
fn a_cargo_that_prints_no_summary_reports_unknown_bytes() {
    let b = setup("bdcli-report-silent");
    testkit::write_exe(
        Path::new(b.bin.split(':').next().unwrap()).join("cargo"),
        &stub_cargo(&b.log, None),
    );
    let d = b.base.join("dir.1");
    clean_tree(&b, &d);
    let a = only_act(&d);
    assert_eq!((a.bytes, a.files), (None, None));
}

#[test_id(t8fk41q)]
#[test]
fn cargos_removal_summary_is_read_in_every_unit_it_prints() {
    let b = setup("bdcli-report-summary");
    let cargo = Path::new(b.bin.split(':').next().unwrap()).join("cargo");
    for (i, (line, files, bytes)) in [
        ("Removed 0 files", 0, 0),
        ("Removed 2 files, 359B total", 2, 359),
        ("Removed 8 files, 8.7MiB total", 8, 9_122_611),
        ("Removed 1 files, 11.0GiB total", 1, 11_811_160_064),
    ]
    .into_iter()
    .enumerate()
    {
        testkit::write_exe(&cargo, &stub_cargo(&b.log, Some(line)));
        let d = b.base.join(format!("dir.{}", i + 1));
        let said = clean_tree(&b, &d);
        assert!(
            said.contains(line),
            "cargo's output still reaches the caller: {said}"
        );
        let a = only_act(&d);
        assert_eq!((a.files, a.bytes), (Some(files), Some(bytes)), "{line}");
    }
}

#[test_id(tu44o0v)]
#[test]
fn a_tree_that_is_no_cargo_workspace_reports_no_act() {
    let b = setup("bdcli-report-no-cargo");
    std::fs::remove_file(b.tree.join("Cargo.toml")).unwrap();
    let d = b.base.join("dir.1");
    std::fs::create_dir_all(&d).unwrap();
    clean_tree(&b, &d);
    assert_eq!(report(&d).acts, []);
}

// The sink answers one connection, and the clean's push is the first a lease makes.
#[test_id(tr12pkq)]
#[test]
fn a_lease_pushes_what_its_clean_removed_under_its_holder_and_mode() {
    let b = setup("bdcli-report-push");
    let (addr, sink) = spira_otel::metrics::fixture::fixture_sink_within(Duration::from_secs(20));
    let toml = spira_config::process::fixture_toml(
        b._d.path(),
        &[
            ("SPIRA_DWARF_BUILD_BASE", b.base.to_str().unwrap()),
            ("SPIRA_DWARF_BUILD_BUDGET_GIB", "60"),
            ("SPIRA_DWARF_BUILD_FOLDERS_PER_REPO", "5"),
            ("SPIRA_METRICS_ENDPOINT", &addr),
        ],
    );
    let b = Box_ { toml, ..b };
    let mut p = sleeper();
    b.lease("hand-pushes", &p);
    let body = sink.join().unwrap().expect("the lease pushed");
    for want in [
        "build_dir_clean_bytes",
        "hand-pushes",
        "lease",
        "whole-workspace",
        "missing-record",
    ] {
        assert!(body.contains(want), "{want} missing from the push: {body}");
    }
    let _ = (p.kill(), p.wait());
}

#[test_id(tvmdu2m)]
#[test]
fn a_hand_lease_over_budget_says_why_it_evicted_another_repositorys_idle_folder() {
    let b = setup("bdcli-over-budget");
    // Registered, so only the budget can take it.
    let map = spira_config::process::fixture_repo_map(b._d.path(), &["spira", "other"]);
    let toml = spira_config::process::fixture_toml(
        b._d.path(),
        &[
            ("SPIRA_DWARF_BUILD_BASE", b.base.to_str().unwrap()),
            ("SPIRA_DWARF_BUILD_BUDGET_GIB", "0"),
            ("SPIRA_DWARF_BUILD_FOLDERS_PER_REPO", "5"),
            ("SPIRA_REPO_MAP", map.to_str().unwrap()),
            ("SPIRA_HOME_REPO", "spira"),
        ],
    );
    let b = Box_ { toml, ..b };
    let theirs = b.base.join("other/1");
    std::fs::create_dir_all(theirs.join("debug")).unwrap();
    std::fs::write(theirs.join("debug/x"), vec![1u8; 4096]).unwrap();
    std::fs::write(b.base.join("other/1.lock"), "").unwrap();
    let mut p = sleeper();
    let (dir, err) = b.lease("hand-1", &p);
    assert_eq!(dir, b.base.join("spira/1"), "{err}");
    let want = format!(
        "evicted idle build directory {} (over the 0 GiB budget)",
        theirs.display()
    );
    assert!(err.contains(&want), "{err}");
    assert!(!theirs.exists());
    wait_until("the holder reaps what it deleted", || {
        std::fs::read_dir(b.base.join(".reap")).map_or(0, Iterator::count) == 0
    });
    release(&b, &mut p);
}

#[test_id(ttgluic)]
#[test]
fn a_hand_lease_deletes_the_idle_folder_of_a_repository_the_registry_no_longer_names() {
    let b = setup("bdcli-unregistered");
    let map = spira_config::process::fixture_repo_map(b._d.path(), &["spira", "kept"]);
    let toml = spira_config::process::fixture_toml(
        b._d.path(),
        &[
            ("SPIRA_DWARF_BUILD_BASE", b.base.to_str().unwrap()),
            ("SPIRA_DWARF_BUILD_BUDGET_GIB", "60"),
            ("SPIRA_DWARF_BUILD_FOLDERS_PER_REPO", "5"),
            ("SPIRA_REPO_MAP", map.to_str().unwrap()),
            ("SPIRA_HOME_REPO", "spira"),
        ],
    );
    let b = Box_ { toml, ..b };
    for repo in ["kept", "removed"] {
        std::fs::create_dir_all(b.base.join(repo).join("1/debug")).unwrap();
        std::fs::write(b.base.join(repo).join("1.lock"), "").unwrap();
    }
    let mut p = sleeper();
    let (_, err) = b.lease("hand-1", &p);
    let want = format!(
        "evicted idle build directory {} (repo:removed is no longer registered)",
        b.base.join("removed/1").display()
    );
    assert!(err.contains(&want), "{err}");
    assert!(
        !b.base.join("removed").exists() && b.base.join("kept/1").is_dir(),
        "{err}"
    );
    release(&b, &mut p);
}

fn wait_until(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20); // clock-safe: a cap on waiting for the holder's effect on disk
    while !done() && Instant::now() < deadline {
        // clock-safe: cap on the wait for the holder
        std::thread::sleep(Duration::from_millis(100)); // clock-safe: poll of the holder's effect
    }
    assert!(done(), "{what}");
}

#[test_id(ty58cmy)]
#[test]
fn a_hand_leases_release_deletes_the_repositorys_surplus_folder() {
    let b = setup("bdcli-surplus");
    for n in ["1", "2"] {
        std::fs::create_dir_all(b.base.join("spira").join(n)).unwrap();
        std::fs::write(b.base.join(format!("spira/{n}.lock")), "").unwrap();
    }
    let mut p = sleeper();
    b.lease("hand-1", &p);
    // A day whose newest lease is in the far future and held one folder.
    std::fs::write(
        b.base.join("spira/peaks.json"),
        r#"{"version":1,"peaks":[{"at":"2999-01-01T00:00:00.000000000Z","live":1}]}"#,
    )
    .unwrap();
    let folders = || {
        ["spira/1", "spira/2"]
            .iter()
            .filter(|d| b.base.join(d).exists())
            .count()
    };
    assert_eq!(folders(), 2, "nothing is cut while the lease is held");
    let _ = (p.kill(), p.wait());
    wait_until(
        "the holder's release cuts the repository back to one folder",
        || folders() == 1,
    );
}

#[test_id(t2sspj7)]
#[test]
fn a_hand_lease_that_cannot_check_the_registry_says_why_and_deletes_nothing() {
    let b = setup("bdcli-refused");
    let map = spira_config::process::fixture_repo_map(b._d.path(), &["another"]);
    let toml = spira_config::process::fixture_toml(
        b._d.path(),
        &[
            ("SPIRA_DWARF_BUILD_BASE", b.base.to_str().unwrap()),
            ("SPIRA_DWARF_BUILD_BUDGET_GIB", "60"),
            ("SPIRA_DWARF_BUILD_FOLDERS_PER_REPO", "5"),
            ("SPIRA_REPO_MAP", map.to_str().unwrap()),
            ("SPIRA_HOME_REPO", "spira"),
        ],
    );
    let b = Box_ { toml, ..b };
    std::fs::create_dir_all(b.base.join("removed/1/debug")).unwrap();
    std::fs::write(b.base.join("removed/1.lock"), "").unwrap();
    let mut p = sleeper();
    let (_, err) = b.lease("hand-1", &p);
    assert!(
        err.contains("does not name the home repository \"spira\""),
        "{err}"
    );
    assert!(b.base.join("removed/1").is_dir(), "{err}");
    release(&b, &mut p);
}

fn with_report_log(b: Box_) -> (Box_, PathBuf) {
    let run = b._d.path().join("run");
    let toml = spira_config::process::fixture_toml(
        b._d.path(),
        &[
            ("SPIRA_DWARF_BUILD_BASE", b.base.to_str().unwrap()),
            ("SPIRA_DWARF_BUILD_BUDGET_GIB", "60"),
            ("SPIRA_DWARF_BUILD_FOLDERS_PER_REPO", "5"),
            ("SPIRA_RUN", run.to_str().unwrap()),
        ],
    );
    let log = run.join("build-dir.log");
    (Box_ { toml, ..b }, log)
}

fn keep_dependency(dir: &Path) -> PathBuf {
    let dep = dir.join("debug/deps/libdep.rlib");
    std::fs::create_dir_all(dep.parent().unwrap()).unwrap();
    std::fs::write(&dep, "dep").unwrap();
    dep
}

#[test_id(ttr1a56)]
#[test]
fn a_folder_whose_holder_died_mid_compile_leases_without_emptying() {
    let (b, log) = with_report_log(setup("bdcli-mid-compile"));
    let mut p1 = sleeper();
    let (d, _) = b.lease("hand-1", &p1);
    let later = std::time::SystemTime::now() + Duration::from_secs(30);
    let u = unit(&d, "crate-a-0123456789abcdef", Some(later));
    let half = d.join("debug/deps/libcrate_a-0123456789abcdef.rlib");
    std::fs::create_dir_all(half.parent().unwrap()).unwrap();
    std::fs::write(&half, "half").unwrap();
    let dep = keep_dependency(&d);
    std::fs::write(d.join("debug/.cargo-lock"), "").unwrap();
    release(&b, &mut p1);
    wait_reports(&log, 1);
    std::fs::write(b.tree.join("b/src/lib.rs"), "pub fn f() { let _ = 9; }\n").unwrap();
    let mut p2 = sleeper();
    b.lease("hand-2", &p2);
    release(&b, &mut p2);
    let second = wait_reports(&log, 2).remove(1);
    assert!(
        second.contains("item:hand-2 state:cleaned-crates")
            || second.contains("item:hand-2 state:warm"),
        "{second}"
    );
    assert!(dep.exists(), "the dependencies stay: {second}");
    assert!(!u.exists(), "the unit built after the stamp is dropped");
}

/// A `rm` that fails once for an argument naming `unit`, as a dying rustc's half-written unit makes it.
fn rm_fails_once_on(b: &Box_, unit: &str) {
    let marker = b._d.path().join("rm-failed");
    let _ = std::fs::remove_file(&marker);
    let script = format!("#!/bin/sh\ncase \"$*\" in *{unit}*) [ -e {m} ] || {{ : > {m}; echo 'rm: cannot remove: stub failure' >&2; exit 1; }} ;; esac\nexec /bin/rm \"$@\"\n", m = marker.display());
    testkit::write_exe(
        Path::new(b.bin.split(':').next().unwrap()).join("rm"),
        &script,
    );
}

#[test_id(tirdar7)]
#[test]
fn each_failed_clean_step_maps_to_a_named_state_with_its_error() {
    use spira_config::build_dir as bd;
    for step in [
        "drop-units-after-stamp",
        "per-crate-clean",
        "workspace-clean",
    ] {
        let b = setup(&format!("bdcli-step-{step}"));
        let mut lease = bd::lease_for(
            std::slice::from_ref(&b.base),
            "sp-test",
            "spira",
            5,
            bd::HolderKind::Hand,
        )
        .unwrap();
        let d = lease.dir().to_path_buf();
        lease.note_tree_path(&b.tree);
        clean_tree(&b, &d);
        let dep = keep_dependency(&d);
        let (a, bb) = (
            unit(&d, "crate-a-0123456789abcdef", None),
            unit(&d, "crate-b-0123456789abcdef", None),
        );
        let said = match step {
            "drop-units-after-stamp" => {
                let later = std::time::SystemTime::now() + Duration::from_secs(30);
                unit(&d, "crate-a-0123456789abcdef", Some(later));
                rm_fails_once_on(&b, "crate-a-0123456789abcdef");
                "stub failure"
            }
            "per-crate-clean" => {
                std::fs::write(b.tree.join("b/src/lib.rs"), "pub fn f() { let _ = 1; }\n").unwrap();
                rm_fails_once_on(&b, "crate-b-0123456789abcdef");
                "stub failure"
            }
            _ => {
                std::fs::create_dir_all(b.tree.join(".cargo")).unwrap();
                std::fs::write(b.tree.join(".cargo/config.toml"), "[env]\nX = \"1\"\n").unwrap();
                testkit::write_exe(
                    Path::new(b.bin.split(':').next().unwrap()).join("cargo"),
                    "#!/bin/sh\necho 'error: stub cargo failure' >&2\nexit 1\n",
                );
                "stub cargo failure"
            }
        };
        let e = try_clean_as(&b, &d, false).expect_err("the clean must fail");
        let failed = report(&d).failed.expect("the report names the failed step");
        assert_eq!(failed.step, step, "{e}");
        assert!(failed.error.contains(said), "{failed:?}");
        lease.after_failed_clean(&e);
        let line = lease.report("sp-test").to_string();
        assert!(
            matches!(&lease.report("sp-test").state, bd::LeaseState::CleanFailed { step: s, .. } if s == step),
            "{line}"
        );
        assert!(
            line.contains(&format!("state:clean-failed cause:{step} error:")),
            "{line}"
        );
        assert!(dep.exists(), "{step}: the dependencies stay");
        assert!(
            !a.exists() && !bb.exists(),
            "{step}: the workspace units are gone"
        );
    }
}

#[test_id(tki4ir9)]
#[test]
fn after_a_hand_leases_clean_succeeds_its_record_names_the_tree_and_toolchain_before_any_release() {
    let b = setup("bdcli-record-at-lease");
    std::fs::write(b.tree.join("rust-toolchain"), "abc").unwrap();
    let git = |args: &[&str]| {
        let o = Command::new("git")
            .arg("-C")
            .arg(&b.tree)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .output()
            .unwrap();
        assert!(o.status.success(), "{args:?}");
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    };
    git(&["init", "-q"]);
    git(&["add", "."]);
    git(&["commit", "-qm", "tree"]);
    let mut p = sleeper();
    let (d, _) = b.lease("hand-1", &p);
    let record = spira_config::build_dir::read_record(&d).unwrap();
    assert_eq!(record.tree, Some(git(&["rev-parse", "HEAD^{tree}"])));
    assert_eq!(
        record.toolchain.as_deref(),
        Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
    );
    let _ = (p.kill(), p.wait());
}

#[test_id(tbwdrn8)]
#[test]
fn a_clean_names_a_missing_root_and_escapes_free_text_in_its_error() {
    let b = setup("bdcli-named-steps");
    let d = b.base.join("dir.1");
    clean_tree(&b, &d);
    let home = spira_config::resolve::locate_home_for_process().unwrap();
    let script = home.join(spira_config::build_dir::CLEAN_SCRIPT);
    let run = |root: &Path, target: &Path| {
        let out = Command::new("bash")
            .arg(&script)
            .arg(root)
            .current_dir(&b.tree)
            .env("CARGO_TARGET_DIR", target)
            .env("PATH", &b.bin)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{out:?}");
    };
    run(&b.tree.join("no-such-root"), &d);
    let failed = report(&d).failed.expect("root-missing is named");
    assert_eq!(failed.step, "root-missing");
    assert!(failed.error.contains("no-such-root"), "{failed:?}");

    std::fs::create_dir_all(b.tree.join(".cargo")).unwrap();
    std::fs::write(b.tree.join(".cargo/config.toml"), "[env]\nX = \"1\"\n").unwrap();
    testkit::write_exe(
        Path::new(b.bin.split(':').next().unwrap()).join("cargo"),
        "#!/bin/sh\nprintf 'error: \"quoted\" back\\\\slash\\nsecond line\\n' >&2\nexit 1\n",
    );
    run(&b.tree, &d);
    let failed = report(&d)
        .failed
        .expect("the report parses with the free text escaped");
    assert_eq!(failed.step, "workspace-clean");
    assert_eq!(failed.error, "error: \"quoted\" back\\slash\nsecond line");
}

/// What `cargo` leaves for a unit of crate `a` compiled now in `checkout`: dep-info naming its
/// sources relative to the workspace, and the output `file` holding `says`.
fn compiled_unit(dir: &Path, hash: &str, file: &str, says: &str) -> PathBuf {
    let u = unit(dir, &format!("crate-a-{hash}"), None);
    std::fs::File::create(u.join("invoked.timestamp")).unwrap();
    let deps = dir.join("debug/deps");
    std::fs::create_dir_all(&deps).unwrap();
    std::fs::write(
        deps.join(format!("crate_a-{hash}.d")),
        "x: a/src/lib.rs\n\na/src/lib.rs:\n",
    )
    .unwrap();
    std::fs::write(deps.join(file), says).unwrap();
    u
}

fn lib_from(dir: &Path, hash: &str, checkout: &Path) -> PathBuf {
    compiled_unit(
        dir,
        hash,
        &format!("libcrate_a-{hash}.rmeta"),
        &format!("\0{}/a/src/lib.rs\0", checkout.display()),
    )
}

/// A test binary built in `checkout`, as `readelf --debug-dump=info` lists it: its own compile
/// unit, then one of a dependency it linked, compiled in `linked`.
fn binary_from(dir: &Path, hash: &str, checkout: &Path, linked: &Path) -> PathBuf {
    let cu = |comp_dir: &Path, unit: &str| {
        format!(
            "  Compilation Unit @ offset 0:\n \
             <0><b>: Abbrev Number: 1 (DW_TAG_compile_unit)\n    \
             <10>   DW_AT_comp_dir    : (indirect string, offset: 0x23): {}\n    \
             <14>   DW_AT_GNU_dwo_name: (indirect string, offset: 0xe5): {}/debug/deps/{unit}.x.0-cgu.0.rcgu.dwo\n",
            comp_dir.display(),
            dir.display()
        )
    };
    compiled_unit(
        dir,
        hash,
        &format!("crate_a-{hash}"),
        &(cu(checkout, &format!("crate_a-{hash}")) + &cu(linked, "crate_b-00000000000000aa")),
    )
}

fn stub_readelf(b: &Box_) {
    let bindir = Path::new(b.bin.split(':').next().unwrap());
    testkit::write_exe(
        bindir.join("readelf"),
        "#!/bin/sh\nfor last; do :; done\ncat \"$last\"\n",
    );
}

/// A copy of the leased tree at `at`, whose crate `a` holds `bytes`.
fn checkout(b: &Box_, at: &str, bytes: &str) -> PathBuf {
    let other = b._d.path().join(at);
    copy_tree(&b.tree, &other);
    std::fs::write(other.join("a/src/lib.rs"), bytes).unwrap();
    other
}

fn release_then_lease(b: &Box_, dir: &Path) -> String {
    clean_as(b, dir, true) + &clean_tree(b, dir)
}

#[test_id(tdhcwgw)]
#[test]
fn a_release_and_the_next_lease_leave_no_lib_that_another_checkout_compiled() {
    for (name, at, bytes) in [
        ("differs", "elsewhere/deep/copy", "pub fn other() {}\n"),
        ("sibling", "tree.base", LEASE_BYTES),
    ] {
        let b = setup(&format!("bdcli-other-lib-{name}"));
        let d = b.base.join("dir.1");
        clean_tree(&b, &d);
        let u = lib_from(&d, "0123456789abcdef", &checkout(&b, at, bytes));
        let said = release_then_lease(&b, &d);
        assert!(!u.exists(), "{name}: {said}");
    }
}

#[test_id(txroel5)]
#[test]
fn a_release_drops_a_binary_another_checkout_linked_and_that_crates_unprovable_units() {
    let b = setup("bdcli-other-bin");
    stub_readelf(&b);
    let d = b.base.join("dir.1");
    clean_tree(&b, &d);
    let other = checkout(&b, "tree.base", "pub fn other() {}\n");
    let tree = std::fs::canonicalize(&b.tree).unwrap();
    let bin = binary_from(&d, "0123456789abcdef", &other, &tree);
    let silent = compiled_unit(
        &d,
        "fedcba9876543210",
        "libcrate_a-fedcba9876543210.rmeta",
        "no path",
    );
    clean_as(&b, &d, true);
    assert!(!bin.exists() && !silent.exists());
    assert_eq!(
        only_act(&d).crates,
        ["crate-a"],
        "the release reports what it dropped"
    );
}

#[test_id(t97wbbv)]
#[test]
fn units_the_lease_compiled_from_its_own_tree_stay_warm() {
    let b = setup("bdcli-own-units");
    stub_readelf(&b);
    let d = b.base.join("dir.1");
    clean_tree(&b, &d);
    let tree = std::fs::canonicalize(&b.tree).unwrap();
    let lib = lib_from(&d, "0123456789abcdef", &tree);
    let linked = b._d.path().join("elsewhere");
    let bin = binary_from(&d, "fedcba9876543210", &tree, &linked);
    let said = release_then_lease(&b, &d);
    assert!(lib.exists() && bin.exists(), "{said}");
}

#[test_id(t9t1dv9)]
#[test]
fn a_unit_an_earlier_release_kept_is_not_judged_again_by_a_later_trees_release() {
    let b = setup("bdcli-vouched");
    let d = b.base.join("dir.1");
    clean_tree(&b, &d);
    let u = lib_from(
        &d,
        "0123456789abcdef",
        &std::fs::canonicalize(&b.tree).unwrap(),
    );
    clean_as(&b, &d, true);
    let next = Box_ {
        tree: checkout(&b, "tree.next", LEASE_BYTES),
        ..b
    };
    clean_tree(&next, &d);
    let said = release_then_lease(&next, &d);
    assert!(u.exists(), "{said}");
}

#[test_id(t8ihn2q)]
#[test]
fn a_record_rewritten_during_the_lease_does_not_vouch_for_another_checkouts_unit() {
    let b = setup("bdcli-rerecord");
    let d = b.base.join("dir.1");
    clean_tree(&b, &d);
    let u = lib_from(
        &d,
        "0123456789abcdef",
        &checkout(&b, "tree.base", LEASE_BYTES),
    );
    // A test run in the other checkout stamps its units, and its next run records over them.
    for f in [".unit-tests-built-stamp", ".unit-tests-built-manifest"] {
        std::fs::File::options()
            .write(true)
            .open(d.join(f))
            .unwrap()
            .set_modified(std::time::SystemTime::now())
            .unwrap();
    }
    clean_as(&b, &d, true);
    assert!(!u.exists());
}

const MOUNT: &str = "mounted-tree";

#[test_id(tj4hew5)]
#[test]
fn a_release_judges_a_sandbox_built_unit_by_the_tree_that_was_mounted() {
    use spira_config::build_dir::{build_began, note_mounted_units};
    for (name, mounted, rebuilt, stays) in [
        ("own", Some("tree"), false, true),
        ("others", Some("tree.base"), false, false),
        ("unrecorded", None, false, false),
        ("rebuilt-since", Some("tree"), true, false),
    ] {
        let b = setup(&format!("bdcli-mounted-{name}"));
        let d = b.base.join("dir.1");
        clean_tree(&b, &d);
        checkout(&b, "tree.base", LEASE_BYTES);
        let began = build_began(&d).unwrap();
        let mount = b._d.path().join(MOUNT);
        let u = lib_from(&d, "0123456789abcdef", &mount);
        if let Some(tree) = mounted {
            note_mounted_units(&d, began, &mount, &b._d.path().join(tree)).unwrap();
        }
        if rebuilt {
            let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
            std::fs::File::create(u.join("invoked.timestamp"))
                .unwrap()
                .set_modified(later)
                .unwrap();
        }
        let said = release_then_lease(&b, &d);
        assert_eq!(u.exists(), stays, "{name}: {said}");
    }
}

#[test_id(t814s3s)]
#[test]
fn a_release_drops_a_binary_readelf_cannot_read() {
    let b = setup("bdcli-readelf-fails");
    let bindir = Path::new(b.bin.split(':').next().unwrap());
    testkit::write_exe(bindir.join("readelf"), "#!/bin/sh\nexit 1\n");
    let d = b.base.join("dir.1");
    clean_tree(&b, &d);
    let tree = std::fs::canonicalize(&b.tree).unwrap();
    let bin = binary_from(&d, "0123456789abcdef", &tree, &tree);
    clean_as(&b, &d, true);
    assert!(!bin.exists());
}

#[test_id(tycb0cw)]
#[test]
fn a_release_with_no_readelf_fails_and_leaves_no_record() {
    let b = setup("bdcli-no-readelf");
    let d = b.base.join("dir.1");
    clean_tree(&b, &d);
    let tools = b._d.path().join("tools-without-readelf");
    std::fs::create_dir_all(&tools).unwrap();
    for dir in std::env::split_paths(&b.bin) {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            if e.file_name() != "readelf" {
                // An earlier PATH entry's program keeps the name.
                let _ = std::os::unix::fs::symlink(e.path(), tools.join(e.file_name()));
            }
        }
    }
    let without = Box_ {
        bin: tools.display().to_string(),
        ..b
    };
    let said = try_clean_as(&without, &d, true).unwrap_err();
    assert!(said.contains("no readelf"), "{said}");
    assert!(!d.join(".unit-tests-built-manifest").exists());
}

/// A binary built without split debug info: a compile unit is known by its source's name.
fn whole_binary_from(dir: &Path, hash: &str, checkout: &Path, linked: &Path) -> PathBuf {
    let cu = |comp_dir: &Path, source: &str| {
        format!(
            "  Compilation Unit @ offset 0:\n \
             <0><b>: Abbrev Number: 1 (DW_TAG_compile_unit)\n    \
             <10>   DW_AT_name        : (indirect string, offset: 0x23): {source}/@/x-cgu.0\n    \
             <14>   DW_AT_comp_dir    : (indirect string, offset: 0xe5): {}\n",
            comp_dir.display()
        )
    };
    compiled_unit(
        dir,
        hash,
        &format!("crate_a-{hash}"),
        &(cu(checkout, "a/src/lib.rs") + &cu(linked, "b/src/lib.rs")),
    )
}

#[test_id(tvyvpmv)]
#[test]
fn a_binary_without_split_debug_info_is_judged_by_its_own_sources_compile_unit() {
    let b = setup("bdcli-whole-bin");
    stub_readelf(&b);
    let d = b.base.join("dir.1");
    clean_tree(&b, &d);
    let tree = std::fs::canonicalize(&b.tree).unwrap();
    let other = checkout(&b, "tree.base", LEASE_BYTES);
    let ours = whole_binary_from(&d, "0123456789abcdef", &tree, &other);
    let theirs = whole_binary_from(&d, "fedcba9876543210", &other, &tree);
    clean_as(&b, &d, true);
    assert!(ours.exists() && !theirs.exists());
}

#[test_id(t40ds33)]
#[test]
fn a_binary_a_sandboxed_run_linked_from_the_leased_tree_stays_warm() {
    let b = setup("bdcli-mounted-bin");
    stub_readelf(&b);
    let d = b.base.join("dir.1");
    clean_tree(&b, &d);
    let began = spira_config::build_dir::build_began(&d).unwrap();
    let mount = b._d.path().join(MOUNT);
    let split = binary_from(&d, "0123456789abcdef", &mount, &mount);
    let whole = whole_binary_from(&d, "fedcba9876543210", &mount, &mount);
    spira_config::build_dir::note_mounted_units(&d, began, &mount, &b.tree).unwrap();
    clean_as(&b, &d, true);
    assert!(split.exists() && whole.exists());
}

#[test_id(ttwsj9e)]
#[test]
fn a_release_with_no_mark_of_an_earlier_one_judges_every_unit() {
    let b = setup("bdcli-no-mark");
    let d = b.base.join("dir.1");
    clean_tree(&b, &d);
    let u = lib_from(
        &d,
        "0123456789abcdef",
        &checkout(&b, "tree.base", LEASE_BYTES),
    );
    std::fs::File::create(u.join("invoked.timestamp"))
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1))
        .unwrap();
    std::fs::remove_file(d.join(".target-clean-released")).unwrap();
    clean_as(&b, &d, true);
    assert!(!u.exists());
}
