//! `testenv container` against a scripted host. These replace the stub-podman suites
//! (DESIGN.md §12.3 D20): test-testenv-image-tag.sh, test-testenv-registry.sh,
//! test-testenv-image-heartbeat.sh, test-testenv-resource-diagnosis.sh and
//! test-testenv-owner-guard.sh.

use super::*;
use regex::Regex;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};

struct Selected(Backend);

impl Default for Selected {
    fn default() -> Self {
        Selected(Backend::Podman)
    }
}

const DOCKER_ENDPOINT: &str = "unix:///run/user/4242/docker.sock";

type Rule = Box<dyn Fn(&[String]) -> Option<(i32, String)>>;

#[derive(Default)]
struct Fake {
    files: RefCell<BTreeMap<PathBuf, Vec<u8>>>,
    calls: RefCell<Vec<Vec<String>>>,
    rules: RefCell<Vec<Rule>>,
    err: RefCell<Vec<String>>,
    out: RefCell<Vec<String>>,
    slept: Cell<u64>,
    clock: Cell<u64>,
    /// pid -> ppid; a pid present here is live.
    procs: RefCell<BTreeMap<u32, u32>>,
    me: u32,
    backend: Selected,
    /// The build: how many waits until it exits, its rc, and its log.
    build_waits: Cell<u32>,
    build_rc: Cell<i32>,
    build_log: RefCell<String>,
    sysctls: RefCell<BTreeMap<String, String>>,
    replaced: RefCell<Option<Vec<String>>>,
    /// What `symlinked_targets` answers, by the `dir` it is asked about; absent = none (an
    /// ordinary, non-symlinked `target/`).
    symlinked_targets: RefCell<BTreeMap<PathBuf, Vec<PathBuf>>>,
    /// What `linked_git_common_dir` answers, by checkout; absent = an ordinary clone.
    common_dirs: RefCell<BTreeMap<PathBuf, PathBuf>>,
    /// What `current_exe()` answers; `None` (the default) is the "cannot resolve" case.
    current_exe: RefCell<Option<PathBuf>>,
    /// What `build_spira_config` answers; `None` (the default) is "the build failed".
    build_spira_config_result: RefCell<Option<PathBuf>>,
    /// Every `build_spira_config(repo_root)` call, in order.
    build_spira_config_calls: RefCell<Vec<PathBuf>>,
    /// Every `copy_file(from, to)` call, in order — so a test can see staging happened
    /// without inferring it from file presence alone (which `remove` would later erase).
    copies: RefCell<Vec<(PathBuf, PathBuf)>>,
    contexts: RefCell<Vec<PathBuf>>,
    /// The staging directory each `build` call was given (the parent of its tmp dir).
    build_tmps: RefCell<Vec<PathBuf>>,
    removed_trees: RefCell<Vec<PathBuf>>,
    /// What `landing_closure` answers; `None` (the default) is "no registered repository".
    landing: RefCell<Option<Result<PathBuf, String>>>,
    /// The files present at the moment `build` was called.
    files_at_build: RefCell<Vec<PathBuf>>,
    /// The lock files some process holds.
    held: RefCell<BTreeSet<PathBuf>>,
    held_at_build: RefCell<BTreeSet<PathBuf>>,
    /// The ID a `run` writes into its `--cidfile`, as the client does.
    run_cid: RefCell<Option<String>>,
}

struct FakeBuild<'a>(&'a Fake);

impl Build for FakeBuild<'_> {
    fn wait(&mut self, d: Duration) -> Option<i32> {
        let n = self.0.build_waits.get();
        if n == 0 {
            return Some(self.0.build_rc.get());
        }
        self.0.build_waits.set(n - 1);
        self.0.clock.set(self.0.clock.get() + d.as_secs());
        None
    }
}

impl Fake {
    fn new() -> Fake {
        let f = Fake {
            me: 500,
            ..Default::default()
        };
        f.procs.borrow_mut().insert(500, 400);
        f.procs.borrow_mut().insert(400, 1);
        f.procs.borrow_mut().insert(1, 0);
        f
    }
    fn file(&self, p: &str, s: &str) {
        self.files
            .borrow_mut()
            .insert(PathBuf::from(p), s.as_bytes().to_vec());
    }
    /// What `symlinked_targets(dir)` answers: the fake's stand-in for scanning `dir` on a
    /// real filesystem.
    fn symlink_target(&self, dir: &str, targets: &[&str]) {
        self.symlinked_targets.borrow_mut().insert(
            PathBuf::from(dir),
            targets.iter().map(PathBuf::from).collect(),
        );
    }
    fn on(&self, r: impl Fn(&[String]) -> Option<(i32, String)> + 'static) {
        self.rules.borrow_mut().push(Box::new(r));
    }
    /// A rule matching calls whose argv starts with `prefix`.
    fn when(&self, prefix: &[&str], rc: i32, out: &str) {
        let p: Vec<String> = prefix.iter().map(|s| s.to_string()).collect();
        let out = out.to_string();
        self.on(move |a| a.starts_with(&p).then(|| (rc, out.clone())));
    }
    fn calls_with(&self, first: &str) -> Vec<Vec<String>> {
        self.calls
            .borrow()
            .iter()
            .filter(|c| c[0] == first)
            .cloned()
            .collect()
    }
    fn called(&self, argv: &[&str]) -> bool {
        self.calls.borrow().iter().any(|c| c == argv)
    }
    fn errs(&self) -> String {
        self.err.borrow().join("\n")
    }
    /// Simulates a build's own binary at `exe`, with a working `spira-config` already
    /// sitting next to it (sp-xjnzl) — the common case: the workspace was built first.
    fn with_spira_config_sibling(&self, exe: &str) {
        *self.current_exe.borrow_mut() = Some(PathBuf::from(exe));
        let sibling = Path::new(exe).parent().unwrap().join("spira-config");
        self.file(&sibling.display().to_string(), "#!/bin/sh\n");
    }
    /// No sibling of this process's own binary (current_exe stays None, the common case in
    /// a test binary) — but `cargo build -p spira-config` in `repo_root` succeeds and
    /// produces one at the usual path.
    fn with_spira_config_buildable(&self, repo_root: &str) {
        let bin = Path::new(repo_root).join("target/release/spira-config");
        self.file(&bin.display().to_string(), "#!/bin/sh\n");
        *self.build_spira_config_result.borrow_mut() = Some(bin);
    }
}

impl Host for Fake {
    fn backend(&self) -> &Backend {
        &self.backend.0
    }
    fn engine(&self, args: &[String], _io: Io) -> (i32, String) {
        self.calls.borrow_mut().push(args.to_vec());
        if let (Some("run"), Some(id)) = (
            args.first().map(String::as_str),
            self.run_cid.borrow().as_ref(),
        ) {
            if let Some(i) = args.iter().position(|a| a == "--cidfile") {
                self.files
                    .borrow_mut()
                    .insert(PathBuf::from(&args[i + 1]), id.clone().into_bytes());
            }
        }
        for r in self.rules.borrow().iter().rev() {
            if let Some(x) = r(args) {
                return x;
            }
        }
        (0, String::new())
    }
    fn build(&self, args: &[String], log: &Path, tmp: &Path, _: &Lease) -> Box<dyn Build + '_> {
        *self.held_at_build.borrow_mut() = self.held.borrow().clone();
        self.build_tmps.borrow_mut().push(tmp.to_path_buf());
        let mut a = vec!["build".to_string()];
        a.extend(args.iter().skip(1).cloned());
        self.calls.borrow_mut().push(a);
        *self.files_at_build.borrow_mut() = self.files.borrow().keys().cloned().collect();
        self.files.borrow_mut().insert(
            log.to_path_buf(),
            self.build_log.borrow().clone().into_bytes(),
        );
        Box::new(FakeBuild(self))
    }
    fn exec_replace(&self, args: &[String]) -> i32 {
        *self.replaced.borrow_mut() = Some(args.to_vec());
        0
    }
    fn read(&self, p: &Path) -> Option<Vec<u8>> {
        self.files.borrow().get(p).cloned()
    }
    fn is_file(&self, p: &Path) -> bool {
        self.files.borrow().contains_key(p)
    }
    fn write(&self, p: &Path, s: &str) {
        self.file(&p.display().to_string(), s)
    }
    fn remove(&self, p: &Path) {
        self.files.borrow_mut().remove(p);
    }
    fn copy_file(&self, from: &Path, to: &Path) -> Result<(), String> {
        let Some(data) = self.files.borrow().get(from).cloned() else {
            return Err("absent".into());
        };
        self.files.borrow_mut().insert(to.to_path_buf(), data);
        self.copies
            .borrow_mut()
            .push((from.to_path_buf(), to.to_path_buf()));
        Ok(())
    }
    fn current_exe(&self) -> Option<PathBuf> {
        self.current_exe.borrow().clone()
    }
    fn build_spira_config(&self, repo_root: &Path) -> Option<PathBuf> {
        self.build_spira_config_calls
            .borrow_mut()
            .push(repo_root.to_path_buf());
        self.build_spira_config_result.borrow().clone()
    }
    fn landing_closure(&self) -> Option<Result<PathBuf, String>> {
        self.landing.borrow().clone()
    }
    fn make_context(&self, src: &Path, _dest: &Path) -> Result<(), String> {
        self.contexts.borrow_mut().push(src.to_path_buf());
        Ok(())
    }
    fn remove_tree(&self, p: &Path) {
        self.removed_trees.borrow_mut().push(p.to_path_buf());
        self.files.borrow_mut().retain(|k, _| !k.starts_with(p));
    }
    fn hold(&self, lock: &Path) -> Result<Lease, String> {
        self.files
            .borrow_mut()
            .insert(lock.to_path_buf(), Vec::new());
        self.held.borrow_mut().insert(lock.to_path_buf());
        Ok(Lease::default())
    }
    fn release(&self, lock: &Path, _: Lease) {
        self.held.borrow_mut().remove(lock);
    }
    fn reap_after(&self, _: &str) -> Watch {
        Watch::default()
    }
    fn await_build_end(&self, _: &Path) {}
    fn held(&self, lock: &Path) -> Option<bool> {
        self.is_file(lock)
            .then(|| self.held.borrow().contains(lock))
    }
    fn subdirs(&self, root: &Path) -> Vec<String> {
        let names: BTreeSet<String> = self
            .files
            .borrow()
            .keys()
            .filter_map(|k| {
                let mut rest = k.strip_prefix(root).ok()?.components();
                let first = rest.next()?;
                rest.next()?;
                Some(first.as_os_str().to_string_lossy().into_owned())
            })
            .collect();
        names.into_iter().collect()
    }
    fn sleep(&self, d: Duration) {
        self.slept.set(self.slept.get() + d.as_millis() as u64);
        self.clock.set(self.clock.get() + d.as_secs());
    }
    fn now(&self) -> u64 {
        self.clock.get()
    }
    fn pid(&self) -> u32 {
        self.me
    }
    fn parent_pid(&self) -> u32 {
        400
    }
    fn pid_live(&self, pid: u32) -> bool {
        self.procs.borrow().contains_key(&pid)
    }
    fn ppid_of(&self, pid: u32) -> Option<u32> {
        self.procs.borrow().get(&pid).copied()
    }
    fn sysctl(&self, path: &str) -> Option<String> {
        self.sysctls.borrow().get(path).cloned()
    }
    fn free_disk(&self, _: &Path) -> String {
        "3.1G".into()
    }
    fn free_mem(&self) -> String {
        "7.5Gi".into()
    }
    fn owner_dir(&self) -> PathBuf {
        PathBuf::from("tmp")
    }
    fn linked_git_common_dir(&self, checkout: &Path) -> Option<PathBuf> {
        self.common_dirs.borrow().get(checkout).cloned()
    }
    fn symlinked_targets(&self, dir: &Path) -> Vec<PathBuf> {
        self.symlinked_targets
            .borrow()
            .get(dir)
            .cloned()
            .unwrap_or_default()
    }
    fn err(&self, line: &str) {
        self.err.borrow_mut().push(line.to_string());
    }
    fn out(&self, line: &str) {
        self.out.borrow_mut().push(line.to_string());
    }
}

fn conf(root: &str) -> Conf {
    Conf {
        harness: Some(PathBuf::from(root)),
        registry: String::new(),
        max_concurrent: 8,
        cpus: None,
        pids_limit: 32768,
        network: Network::Default,
        security: FixtureSecurity::Builtin,
        queue_timeout: 900,
        queue_poll: 5,
        heartbeat: 60,
        basic_wait_ticks: 20,
        basic_retry_sleep: 2,
        target_cap: 0,
        scratch_root: PathBuf::from("s"),
        keep_log: None,
        retain: Vec::new(),
        pass_home: None,
        record_up: false,
    }
}

const STAGE: &str = "s/image-build-500-0";

#[test_id(tp9axvz)]
#[test]
fn a_cold_build_stages_context_log_and_tmpdir_under_the_scratch_root() {
    let f = Fake::new();
    harness(&f, "h");
    f.when(&["image", "exists"], 1, "");
    let c = conf("h");
    assert_eq!(Driver { host: &f, conf: &c }.cmd_image(), 0);
    let tmps = f.build_tmps.borrow();
    assert_eq!(tmps.len(), 1);
    let stage = tmps[0].parent().unwrap();
    assert!(
        stage.starts_with("s") && stage != Path::new("s"),
        "{stage:?}"
    );
    let b = f.calls_with("build");
    let a = &b[0];
    let ctx = a.last().unwrap();
    let cf = &a[a.iter().position(|x| x == "-f").unwrap() + 1];
    assert!(
        Path::new(ctx).starts_with(stage) && Path::new(cf).starts_with(stage),
        "{a:?}"
    );
    assert_eq!(*f.removed_trees.borrow(), vec![stage.to_path_buf()]);
}

#[test_id(t4c7jrl)]
#[test]
fn a_failed_build_removes_its_staging_directory() {
    let f = Fake::new();
    harness(&f, "h");
    f.when(&["image", "exists"], 1, "");
    f.build_rc.set(1);
    *f.build_log.borrow_mut() = "boom\n".into();
    let c = conf("h");
    assert_eq!(Driver { host: &f, conf: &c }.cmd_image(), 1);
    assert_eq!(*f.removed_trees.borrow(), vec![PathBuf::from(STAGE)]);
}

fn harness(f: &Fake, root: &str) {
    f.file(
        &format!("{root}/spira/testenv/Containerfile"),
        "FROM ubuntu:24.04\n",
    );
    f.file(
        &format!("{root}/spira/deps.toml"),
        "[[dep]]\nname = \"bd\"\ntier = \"runtime\"\n",
    );
    // sp-xjnzl: every ordinary build_image call needs a spira-config to stage for
    // doctor-check; tests of that staging itself (a_cold_build_*) set it up by hand instead.
    f.with_spira_config_buildable(root);
    f.file(&format!("{root}/spira/testlib/complete.toml"), "[spira]\n");
    f.file(
        &format!("{root}/rust-toolchain.toml"),
        "[toolchain]\nchannel = \"7.6.5\"\n",
    );
}

fn args(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

fn tag_of(f: &Fake, c: &Conf) -> Option<String> {
    Driver { host: f, conf: c }.image_tag()
}

fn tag_with_containerfile(text: &str) -> Option<String> {
    let f = Fake::new();
    harness(&f, "h");
    f.file("h/spira/testenv/Containerfile", text);
    tag_of(&f, &conf("h"))
}

#[test_id(teual34)]
#[test]
fn a_row_for_a_mac_never_names_the_linux_image_and_one_for_linux_does_on_every_host() {
    let with = |os: &str| {
        let f = Fake::new();
        harness(&f, "h");
        f.file(
            "h/spira/deps.toml",
            &format!("[[dep]]\nname = \"bd\"\ntier = \"runtime\"\n[[dep]]\nname = \"own\"\ntier = \"runtime\"\n{os}"),
        );
        tag_of(&f, &conf("h")).unwrap()
    };
    let f = Fake::new();
    harness(&f, "h");
    let base = tag_of(&f, &conf("h")).unwrap();
    assert_eq!(with("os = \"macos\"\n"), base);
    assert_eq!(with("os = \"linux\"\n"), with(""));
    assert_ne!(with(""), base);
}

#[test_id(tq74yo7)]
#[test]
fn a_comment_only_containerfile_edit_keeps_the_tag() {
    let a = tag_with_containerfile("FROM a\nRUN x \\\n  && y\n");
    let b = tag_with_containerfile("# why\nFROM a\n\nRUN x \\\n  # inner\n  && y\n");
    assert!(a.is_some());
    assert_eq!(a, b);
}

#[test_id(tzizghn)]
#[test]
fn a_run_heredoc_or_directive_edit_moves_the_tag() {
    let tags = [
        ("FROM a\nRUN x\n", "FROM a\nRUN z\n"),
        ("RUN cat <<E\n# a\nE\n", "RUN cat <<E\n# b\nE\n"),
        ("# escape=\\\nFROM a\n", "# escape=`\nFROM a\n"),
        ("# syntax=a\nFROM a\n", "# syntax=b\nFROM a\n"),
        ("FROM a\n# check=skip=A\n", "FROM a\n# CHECK=skip=B\n"),
    ];
    for (x, y) in tags {
        assert_ne!(tag_with_containerfile(x), tag_with_containerfile(y), "{x}");
    }
}

// ---- tag: the build closure (was test-testenv-image-tag.sh) ------------------------------

#[test_id(tu39drr)]
#[test]
fn the_tag_is_the_scripts_hash_of_the_closure_by_content() {
    let f = Fake::new();
    harness(&f, "h");
    let c = conf("h");
    // The Containerfile hashes in full; deps.toml hashes only the (name, tier)
    // rows doctor-check.sh's FATAL/WARN case arms actually consult — here just "bd
    // runtime" (sp-ehj2t: the raw file used to hash whole, so every release-tier addition
    // cold-built a new image).
    let line = |b: &str| format!("{}  -\n", crate::verdict::sha256_hex(b.as_bytes()));
    let closure = format!(
        "{}{}{}",
        line("FROM ubuntu:24.04\n"),
        line("bd runtime\n"),
        line("7.6.5")
    );
    let want = crate::verdict::sha256_hex(closure.as_bytes())[..12].to_string();
    assert_eq!(tag_of(&f, &c), Some(want));
}

#[test_id(tatp8tz)]
#[test]
fn every_closure_input_moves_the_tag_and_nothing_else_does() {
    let f = Fake::new();
    harness(&f, "h");
    let c = conf("h");
    let base = tag_of(&f, &c).unwrap();
    assert_eq!(base.len(), 12);
    f.file("h/spira/unrelated.sh", "echo hi");
    assert_eq!(tag_of(&f, &c).unwrap(), base, "a file outside the closure");
    f.file(
        "h/spira/deps.toml",
        "[[dep]]\nname = \"bd\"\ntier = \"optional\"\n",
    );
    let deps = tag_of(&f, &c).unwrap();
    assert_ne!(deps, base, "a checked-tier deps.toml change");
    f.file("h/spira/testenv/Containerfile", "FROM ubuntu:26.04\n");
    let cf = tag_of(&f, &c).unwrap();
    assert_ne!(cf, deps, "the Containerfile");
    f.file(
        "h/rust-toolchain.toml",
        "[toolchain]\nchannel = \"7.6.6\"\n",
    );
    assert_ne!(
        tag_of(&f, &c).unwrap(),
        cf,
        "the rust-toolchain.toml channel"
    );
}

// ---- tag: deps.toml only counts what doctor-check.sh's build-time check reads
// (sp-ehj2t) ---------------------------------------------------------------------------

#[test_id(tzur80x)]
#[test]
fn adding_a_release_tier_entry_leaves_the_tag_unchanged() {
    // Every rewrite branch adds its own new binary to deps.toml as tier "release"
    // (testenv stages Spira's own binaries per run; none of them are installed into the
    // image). doctor-check.sh's case statement has no arm for "release", so it can never
    // change whether the image build passes — the tag must not move either.
    let f = Fake::new();
    harness(&f, "h");
    let c = conf("h");
    let base = tag_of(&f, &c).unwrap();
    f.file(
        "h/spira/deps.toml",
        "[[dep]]\nname = \"bd\"\ntier = \"runtime\"\n\n[[dep]]\nname = \"dwarf\"\ntier = \"release\"\n",
    );
    assert_eq!(tag_of(&f, &c).unwrap(), base, "a release-tier addition");
}

#[test_id(tqalevq)]
#[test]
fn two_manifests_differing_only_in_release_entries_share_one_tag() {
    let f = Fake::new();
    harness(&f, "a");
    f.file(
        "a/spira/deps.toml",
        "[[dep]]\nname = \"bd\"\ntier = \"runtime\"\n\n[[dep]]\nname = \"dwarf\"\ntier = \"release\"\n",
    );
    harness(&f, "b");
    f.file(
        "b/spira/deps.toml",
        "[[dep]]\nname = \"bd\"\ntier = \"runtime\"\n\n[[dep]]\nname = \"batcher\"\ntier = \"release\"\n\n[[dep]]\nname = \"gate\"\ntier = \"release\"\n",
    );
    assert_eq!(
        tag_of(&f, &conf("a")),
        tag_of(&f, &conf("b")),
        "two branches differing only in which release-tier binaries they declare"
    );
}

#[test_id(t0voozq)]
#[test]
fn changing_a_runtime_tier_entry_changes_the_tag() {
    let f = Fake::new();
    harness(&f, "h");
    let c = conf("h");
    let base = tag_of(&f, &c).unwrap();
    f.file(
        "h/spira/deps.toml",
        "[[dep]]\nname = \"bd\"\ntier = \"optional\"\n",
    );
    assert_ne!(
        tag_of(&f, &c).unwrap(),
        base,
        "a runtime-tier entry's tier changed"
    );
}

#[test_id(tyldnpc)]
#[test]
fn an_operator_tier_entry_moves_the_tag_like_optional_does() {
    // doctor-check.sh buckets "optional" and "operator" into the same WARN arm
    // (present-or-waived); only "dev" and "release" hit no arm. An operator-tier
    // addition can change whether the build needs a waiver, so it must move the tag —
    // unlike a release-tier addition, which never can.
    let f = Fake::new();
    harness(&f, "h");
    let c = conf("h");
    let base = tag_of(&f, &c).unwrap();
    f.file(
        "h/spira/deps.toml",
        "[[dep]]\nname = \"bd\"\ntier = \"runtime\"\n\n[[dep]]\nname = \"go\"\ntier = \"operator\"\n",
    );
    assert_ne!(tag_of(&f, &c).unwrap(), base, "an operator-tier addition");
}

#[test_id(twdte8f)]
#[test]
fn a_dev_tier_entry_never_moves_the_tag() {
    // dev-tier programs (podman, bd-embedded, rustup) are what tests need to exist, not
    // what the image build verifies; doctor-check.sh's own "dev" arm is a deliberate
    // no-op, so the tag must not move either.
    let f = Fake::new();
    harness(&f, "h");
    let c = conf("h");
    let base = tag_of(&f, &c).unwrap();
    f.file(
        "h/spira/deps.toml",
        "[[dep]]\nname = \"bd\"\ntier = \"runtime\"\n\n[[dep]]\nname = \"podman\"\ntier = \"dev\"\n",
    );
    assert_eq!(tag_of(&f, &c).unwrap(), base, "a dev-tier addition");
}

#[test_id(tssrm5p)]
#[test]
fn an_unparseable_manifest_refuses_instead_of_naming_an_image() {
    let f = Fake::new();
    f.file("h/spira/testenv/Containerfile", "FROM ubuntu:24.04\n");
    f.file("h/spira/deps.toml", "not valid toml === [[[");
    let c = conf("h");
    assert_eq!(tag_of(&f, &c), None, "an unparseable deps.toml");
    assert!(f.errs().contains("deps.toml"));
}

#[test_id(t8y7zyf)]
#[test]
fn two_checkouts_of_one_commit_compute_one_tag() {
    let f = Fake::new();
    harness(&f, "a");
    harness(&f, "b/deeper");
    assert_eq!(tag_of(&f, &conf("a")), tag_of(&f, &conf("b/deeper")));
}

#[test_id(te7k1yr)]
#[test]
fn an_unreadable_closure_refuses_instead_of_naming_an_image() {
    let f = Fake::new();
    f.file("h/spira/deps.toml", "x");
    let c = conf("h");
    let d = Driver { host: &f, conf: &c };
    assert_eq!(d.cmd_tag(), 1);
    assert!(f.out.borrow().is_empty());
    assert!(f.errs().contains("Containerfile"));
    let f = Fake::new();
    f.file("h/spira/testenv/Containerfile", "x");
    assert_eq!(tag_of(&f, &c), None);
    assert!(f.errs().contains("deps.toml"));
    let none = Conf {
        harness: None,
        ..conf("h")
    };
    let f = Fake::new();
    assert_eq!(
        Driver {
            host: &f,
            conf: &none
        }
        .cmd_tag(),
        1
    );
    assert!(f.errs().contains("SPIRA_TESTENV_HARNESS"));
}

// ---- image acquisition and publish (was test-testenv-registry.sh) ------------------------

#[test_id(trv6ixn)]
#[test]
fn a_local_image_is_used_as_is() {
    let f = Fake::new();
    harness(&f, "h");
    let c = conf("h");
    let d = Driver { host: &f, conf: &c };
    assert_eq!(d.cmd_image(), 0);
    let img = f.out.borrow()[0].clone();
    assert!(img.starts_with("localhost/spira-testenv:"));
    assert!(f.calls_with("pull").is_empty() && f.calls_with("build").is_empty());
}

#[test_id(tnb1ad6)]
#[test]
fn no_registry_means_nothing_is_pulled() {
    let f = Fake::new();
    harness(&f, "h");
    f.when(&["image", "exists"], 1, "");
    let c = conf("h");
    assert_eq!(Driver { host: &f, conf: &c }.cmd_image(), 0);
    assert!(f.calls_with("pull").is_empty());
    let b = f.calls_with("build");
    assert_eq!(b.len(), 1);
    assert_eq!(
        b[0][1..],
        args(&[
            "--default-mounts-file",
            "s/image-build-500-0/working-containers.mounts",
            "--build-arg",
            "RUST_VERSION=7.6.5",
            "-t",
            &f.out.borrow()[0],
            "-f",
            "s/image-build-500-0/context/testenv/Containerfile",
            "s/image-build-500-0/context"
        ])[..]
    );
}

#[test_id(t4op8hr)]
#[test]
fn a_registry_hit_pulls_the_closure_tag_retags_it_and_builds_nothing() {
    let f = Fake::new();
    harness(&f, "h");
    f.when(&["image", "exists"], 1, "");
    let c = Conf {
        registry: "ghcr.io/org/".into(),
        ..conf("h")
    };
    let tag = tag_of(&f, &c).unwrap();
    assert_eq!(Driver { host: &f, conf: &c }.cmd_image(), 0);
    let remote = format!("ghcr.io/org/spira-testenv:{tag}");
    let local = format!("localhost/spira-testenv:{tag}");
    assert!(f.called(&["pull", "-q", &remote]));
    assert!(f.called(&["tag", &remote, &local]));
    assert!(f.calls_with("build").is_empty());
    assert_eq!(
        f.out.borrow()[0],
        local,
        "callers get the local ref either way"
    );
}

#[test_id(tggmqey)]
#[test]
fn a_registry_miss_is_slow_never_fatal() {
    let f = Fake::new();
    harness(&f, "h");
    f.when(&["image", "exists"], 1, "");
    f.when(&["pull"], 125, "");
    let c = Conf {
        registry: "ghcr.io/org".into(),
        ..conf("h")
    };
    assert_eq!(Driver { host: &f, conf: &c }.cmd_image(), 0);
    assert_eq!(f.calls_with("build").len(), 1);
    assert!(f.errs().contains("is not in the registry — building it"));
}

#[test_id(t7ozn9p)]
#[test]
fn publish_pushes_the_closure_tag_and_nothing_floating() {
    let f = Fake::new();
    harness(&f, "h");
    let c = Conf {
        registry: "ghcr.io/org".into(),
        ..conf("h")
    };
    let tag = tag_of(&f, &c).unwrap();
    assert_eq!(Driver { host: &f, conf: &c }.cmd_publish(), 0);
    let remote = format!("ghcr.io/org/spira-testenv:{tag}");
    assert!(f.called(&["tag", &format!("localhost/spira-testenv:{tag}"), &remote]));
    assert_eq!(f.calls_with("push"), vec![args(&["push", &remote])]);
    assert!(!f
        .calls
        .borrow()
        .iter()
        .flatten()
        .any(|a| a.contains(":latest")));
    assert_eq!(*f.out.borrow(), vec![remote]);
}

#[test_id(t5ri1l3)]
#[test]
fn publish_without_a_registry_or_after_a_failed_push_fails() {
    let f = Fake::new();
    harness(&f, "h");
    let c = conf("h");
    assert_eq!(Driver { host: &f, conf: &c }.cmd_publish(), 1);
    assert!(f.errs().contains("SPIRA_TESTENV_REGISTRY is unset"));
    let f = Fake::new();
    harness(&f, "h");
    f.when(&["push"], 1, "");
    let c = Conf {
        registry: "r".into(),
        ..conf("h")
    };
    assert_eq!(Driver { host: &f, conf: &c }.cmd_publish(), 1);
    assert!(f.errs().contains("push failed"));
}

// ---- cleanup after a new image -----------------------------------------------------------

/// The store's records after a new `current` exists: it, one older testenv image, `stale`,
/// a still older one no container uses and also tagged under a registry's ref, and two
/// dangling images, one from before 1000 and one after.
fn store_with_superseded(f: &Fake, current: &str, stale: &str) {
    let cur = current.to_string();
    let listing = format!(
        r#"[{{"Id":"c0","Names":["{cur}"],"Size":1,"Created":3000}},{{"Id":"p0","Names":["localhost/spira-testenv:prev"],"Size":1,"Created":20}},{{"Id":"{stale}","Names":["localhost/spira-testenv:old","ghcr.io/org/spira-testenv:old"],"Size":1,"Created":10}}]"#
    );
    f.when(
        &[
            "images",
            "--format",
            "json",
            "--filter",
            "reference=localhost/spira-testenv",
        ],
        0,
        &listing,
    );
    f.when(&["ps", "-a", "--format", "json"], 0, "[]");
    f.when(
        &["images", "--format", "json", "--filter", "dangling=true"],
        0,
        r#"[{"Id":"before","Size":1,"Created":500},{"Id":"during","Size":1,"Created":2000}]"#,
    );
}

#[test_id(tlb9jow)]
#[test]
fn a_green_build_or_a_pull_removes_the_images_it_supersedes_and_a_red_build_removes_nothing() {
    let f = Fake::new();
    harness(&f, "h");
    f.when(&["image", "exists"], 1, "");
    f.with_spira_config_sibling("build/target/release/testenv");
    f.clock.set(1000);
    let c = conf("h");
    let img = format!("localhost/spira-testenv:{}", tag_of(&f, &c).unwrap());
    store_with_superseded(&f, &img, "old0");
    assert_eq!(Driver { host: &f, conf: &c }.cmd_image(), 0);
    let calls = f.calls.borrow().clone();
    let at = |argv: &[&str]| calls.iter().position(|c| c == argv);
    assert!(
        at(&["untag", "old0"]) < at(&["rmi", "old0"]) && at(&["untag", "old0"]).is_some(),
        "the build's superseded image goes, its names first: {calls:?}"
    );
    assert!(
        !f.called(&["rmi", "p0"]) && !f.called(&["rmi", "c0"]),
        "the new image and its predecessor stay"
    );
    assert!(
        f.called(&["rmi", "during"]),
        "the build's own dangling image goes"
    );
    assert!(
        !f.called(&["rmi", "before"]),
        "a dangling image from before the build is not the build's"
    );

    let f = Fake::new();
    harness(&f, "h");
    f.when(&["image", "exists"], 1, "");
    f.with_spira_config_sibling("build/target/release/testenv");
    f.build_rc.set(1);
    store_with_superseded(&f, &img, "old0");
    assert_eq!(Driver { host: &f, conf: &c }.cmd_image(), 1);
    assert!(
        f.calls_with("rmi").is_empty(),
        "a red build removes nothing"
    );

    let f = Fake::new();
    harness(&f, "h");
    f.when(&["image", "exists"], 1, "");
    let c = Conf {
        registry: "ghcr.io/org".into(),
        ..conf("h")
    };
    store_with_superseded(&f, &img, "old1");
    assert_eq!(Driver { host: &f, conf: &c }.cmd_image(), 0);
    assert!(f.calls_with("build").is_empty());
    assert!(
        f.called(&["rmi", "old1"]),
        "a pulled image supersedes as a built one does"
    );
    assert!(
        !f.called(&["rmi", "during"]),
        "a pull leaves no dangling images of its own"
    );
}

// ---- cold build heartbeat (was test-testenv-image-heartbeat.sh) --------------------------

#[test_id(tbpoked)]
#[test]
fn a_slow_build_beats_every_interval_naming_its_multistage_step() {
    let f = Fake::new();
    harness(&f, "h");
    f.when(&["image", "exists"], 1, "");
    f.build_waits.set(3);
    *f.build_log.borrow_mut() =
        "[1/3] STEP 1/4: FROM golang AS bd\n[2/3] STEP 3/4: RUN go build ./cmd/bd\ncompiling dolt\n\n".into();
    let c = Conf {
        heartbeat: 7,
        ..conf("h")
    };
    assert_eq!(Driver { host: &f, conf: &c }.cmd_image(), 0);
    let beats: Vec<String> = f
        .err
        .borrow()
        .iter()
        .filter(|l| l.starts_with("testenv: building — "))
        .cloned()
        .collect();
    assert_eq!(beats.len(), 3);
    assert!(
        beats[0].contains("[2/3] STEP 3/4: RUN go build"),
        "{}",
        beats[0]
    );
    assert!(beats[0].contains("elapsed 7s") && beats[2].contains("elapsed 21s"));
    assert!(beats[0].contains("disk 3.1G free, memory 7.5Gi free"));
    assert!(f.errs().contains("testenv:   last output: compiling dolt"));
    assert!(f.errs().contains("at least every 7s"));
    assert!(
        !f.is_file(Path::new("s/image-build-500-0/build.log")),
        "the build log is removed"
    );
}

#[test_id(twj3rkn)]
#[test]
fn the_release_registry_index_is_gone_from_the_context_when_the_build_starts() {
    let f = Fake::new();
    harness(&f, "h");
    f.when(&["image", "exists"], 1, "");
    f.file("s/image-build-500-0/context/conf.d.index", "stale");
    f.file("h/conf.d.index", "the harness's own");
    let c = conf("h");
    assert_eq!(Driver { host: &f, conf: &c }.cmd_image(), 0);
    assert!(!f
        .files_at_build
        .borrow()
        .contains(&PathBuf::from("s/image-build-500-0/context/conf.d.index")));
    assert!(f
        .files
        .borrow()
        .contains_key(&PathBuf::from("h/conf.d.index")));
}

#[test_id(t5h2yut)]
#[test]
fn a_silent_build_says_so_rather_than_naming_no_step() {
    let f = Fake::new();
    harness(&f, "h");
    f.when(&["image", "exists"], 1, "");
    f.build_waits.set(1);
    let c = conf("h");
    Driver { host: &f, conf: &c }.cmd_image();
    assert!(f.errs().contains("building — (no build output yet) —"));
}

#[test_id(t0opegp)]
#[test]
fn a_failed_build_names_disk_exhaustion_or_shows_its_tail() {
    let f = Fake::new();
    harness(&f, "h");
    f.when(&["image", "exists"], 1, "");
    f.build_rc.set(1);
    *f.build_log.borrow_mut() =
        "STEP 2/9: COPY . .\nError: write /var/tmp/x: no space left on device\n".into();
    let c = conf("h");
    assert_eq!(Driver { host: &f, conf: &c }.cmd_image(), 1);
    assert!(f.errs().contains("disk exhausted on this VM (3.1G free)"));
    assert!(f.out.borrow().is_empty());

    let f = Fake::new();
    harness(&f, "h");
    f.when(&["image", "exists"], 1, "");
    f.build_rc.set(2);
    *f.build_log.borrow_mut() = (0..50)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(Driver { host: &f, conf: &c }.cmd_image(), 1);
    let e = f.errs();
    assert!(e.contains("check Containerfile in h/spira/testenv"));
    assert!(e.contains("line 49") && e.contains("line 10") && !e.contains("line 9\n"));
}

#[test_id(tngujhs)]
#[test]
fn a_failed_build_keeps_its_log_and_reports_the_whole_failing_step() {
    let f = Fake::new();
    harness(&f, "h");
    f.when(&["image", "exists"], 1, "");
    f.build_rc.set(1);
    let step: Vec<String> = (0..60).map(|i| format!("out {i}")).collect();
    *f.build_log.borrow_mut() = format!(
        "STEP 1/2: FROM x\nearly\nSTEP 2/2: RUN y\n{}\n",
        step.join("\n")
    );
    let c = Conf {
        keep_log: Some(PathBuf::from("kept/p.log")),
        ..conf("h")
    };
    assert_eq!(Driver { host: &f, conf: &c }.cmd_image(), 1);
    let kept = String::from_utf8(f.read(Path::new("kept/p.log")).unwrap()).unwrap();
    assert!(kept.contains("early") && kept.contains("out 59"));
    let e = f.errs();
    assert!(e.contains("STEP 2/2: RUN y") && e.contains("out 0"));
    assert!(e.contains("out 59") && !e.contains("early"));
}

#[test_id(tgenq8d)]
#[test]
fn a_green_build_removes_its_kept_log_and_dispatch_reads_the_flag() {
    let f = Fake::new();
    harness(&f, "h");
    f.when(&["image", "exists"], 1, "");
    *f.build_log.borrow_mut() = "STEP 1/1: x\n".into();
    let c = Conf {
        keep_log: Some(PathBuf::from("kept/p.log")),
        ..conf("h")
    };
    assert_eq!(Driver { host: &f, conf: &c }.cmd_image(), 0);
    assert!(!f.is_file(Path::new("kept/p.log")));

    let f = Fake::new();
    let args: Vec<String> = ["image", "--tree", "h", "--keep-log", ""]
        .map(String::from)
        .to_vec();
    assert_eq!(
        Driver {
            host: &f,
            conf: &conf("h")
        }
        .dispatch(&args),
        1
    );
    assert!(f.errs().contains("usage"));
}

#[test_id(tpyrbsh)]
#[test]
fn failing_step_is_the_text_from_the_last_step_header() {
    assert_eq!(
        failing_step("a\nSTEP 1/2: x\nb\n[2/2] STEP 1/3: y\nc\n"),
        "[2/2] STEP 1/3: y\nc\n"
    );
    assert_eq!(failing_step("no steps\n"), "no steps\n");
}

// ---- sp-xjnzl: staging spira-config into the build context for doctor-check -------------

#[test_id(tqgypgi)]
#[test]
fn a_cold_build_stages_its_sibling_spira_config_and_removes_it_either_way() {
    let dest = PathBuf::from("s/image-build-500-0/context/testenv/.doctor-check-spira-config");

    // Present: staged for the build, then cleaned up on a GREEN build.
    let f = Fake::new();
    harness(&f, "h");
    f.when(&["image", "exists"], 1, "");
    f.with_spira_config_sibling("build/target/release/testenv");
    let c = conf("h");
    assert_eq!(Driver { host: &f, conf: &c }.cmd_image(), 0);
    assert_eq!(
        *f.copies.borrow(),
        vec![
            (
                PathBuf::from("build/target/release/testenv")
                    .parent()
                    .unwrap()
                    .join("spira-config"),
                dest.clone()
            ),
            (
                PathBuf::from("h/spira/testlib/complete.toml"),
                PathBuf::from("s/image-build-500-0/context/testenv/.doctor-check.toml")
            ),
        ]
    );
    assert!(
        !f.is_file(&dest),
        "left behind in the checkout after a green build"
    );
    assert!(!f.errs().contains("no spira-config next to this binary"));

    // Present: also cleaned up on a RED build — staging must not leak on the failure path.
    let f = Fake::new();
    harness(&f, "h");
    f.when(&["image", "exists"], 1, "");
    f.with_spira_config_sibling("build/target/release/testenv");
    f.build_rc.set(1);
    assert_eq!(Driver { host: &f, conf: &c }.cmd_image(), 1);
    assert_eq!(f.copies.borrow().len(), 2);
    assert!(
        !f.is_file(&dest),
        "left behind in the checkout after a red build"
    );
}

#[test_id(tbbq7sw)]
#[test]
fn a_cold_build_with_no_sibling_builds_spira_config_on_demand() {
    let f = Fake::new();
    harness(&f, "h");
    f.when(&["image", "exists"], 1, "");
    // No with_spira_config_sibling: current_exe() answers None, as it would for a test
    // binary or any process that cannot resolve its own path. The gate's own host-side
    // container step builds only `-p testenv`, so this is the common case there, not a
    // corner case — stage_spira_config must not depend on the caller having remembered to
    // pre-build it.
    f.with_spira_config_buildable("h");
    let c = conf("h");
    assert_eq!(Driver { host: &f, conf: &c }.cmd_image(), 0);
    assert_eq!(
        *f.build_spira_config_calls.borrow(),
        vec![PathBuf::from("h")]
    );
    assert_eq!(
        f.copies.borrow().len(),
        2,
        "the on-demand build still gets staged into the build context"
    );
    assert!(
        !f.is_file(&PathBuf::from(
            "s/image-build-500-0/context/testenv/.doctor-check-spira-config"
        )),
        "cleaned up after the build"
    );
}

#[test_id(taqp47k)]
#[test]
fn a_cold_build_refuses_rather_than_run_podman_when_spira_config_cannot_be_had_at_all() {
    let f = Fake::new();
    harness(&f, "h");
    f.when(&["image", "exists"], 1, "");
    // No sibling AND the on-demand build fails too — undo harness()'s own default fixture,
    // which assumes the ordinary case: every avenue is exhausted here on purpose.
    *f.build_spira_config_result.borrow_mut() = None;
    let c = conf("h");
    assert_eq!(
        Driver { host: &f, conf: &c }.cmd_image(),
        1,
        "a doomed podman build is never attempted"
    );
    assert!(f.copies.borrow().is_empty());
    assert!(
        f.calls_with("build").is_empty(),
        "podman build must not even be invoked"
    );
    assert!(f.errs().contains("could not build spira-config"));
    assert!(f.errs().contains("refusing the image build"));
}

// ---- boot failure diagnosis and admission (was test-testenv-resource-diagnosis.sh) -------

fn booting(f: &Fake) {
    harness(f, "h");
    f.when(&["info", "--format"], 0, "true\n");
    f.when(&["container", "exists"], 1, "");
}

#[test_id(txsl9xs)]
#[test]
fn up_passes_the_configured_cpu_cap_to_podman_run() {
    let f = Fake::new();
    booting(&f);
    let c = Conf {
        cpus: Some("12.5".into()),
        ..conf("h")
    };
    assert_eq!(
        Driver { host: &f, conf: &c }.cmd_up(&args(&["--name", "n1"])),
        0
    );
    let run = &f.calls_with("run")[0];
    let i = run
        .iter()
        .position(|a| a == "--cpus")
        .expect("--cpus passed");
    assert_eq!(run[i + 1], "12.5");
}

#[test_id(t7ryyk3)]
#[test]
fn up_passes_the_configured_pids_limit_to_podman_run() {
    let f = Fake::new();
    booting(&f);
    let c = Conf {
        pids_limit: 12345,
        ..conf("h")
    };
    assert_eq!(
        Driver { host: &f, conf: &c }.cmd_up(&args(&["--name", "n1"])),
        0
    );
    let run = &f.calls_with("run")[0];
    let i = run
        .iter()
        .position(|a| a == "--pids-limit")
        .expect("--pids-limit passed");
    assert_eq!(run[i + 1], "12345");
}

#[test_id(t23vovm)]
#[test]
fn up_refuses_when_a_kernel_task_ceiling_is_below_the_pids_limit() {
    for (path, key) in [
        ("kernel/pid_max", "kernel.pid_max"),
        ("kernel/threads-max", "kernel.threads-max"),
    ] {
        let f = Fake::new();
        booting(&f);
        f.sysctls.borrow_mut().insert(
            format!("{}/{path}", system_paths::PROC_SYS),
            "30000\n".into(),
        );
        let c = conf("h");
        assert_eq!(
            Driver { host: &f, conf: &c }.cmd_up(&args(&["--name", "n1"])),
            1,
            "{key}"
        );
        assert!(f.calls_with("run").is_empty(), "{key}: nothing started");
        assert!(
            f.errs().contains(key) && f.errs().contains("30000"),
            "{key}: {}",
            f.errs()
        );
    }
    let f = Fake::new();
    booting(&f);
    f.sysctls.borrow_mut().insert(
        format!("{}/kernel/pid_max", system_paths::PROC_SYS),
        "4194304\n".into(),
    );
    f.sysctls.borrow_mut().insert(
        format!("{}/kernel/threads-max", system_paths::PROC_SYS),
        "32768".into(),
    );
    let c = conf("h");
    assert_eq!(
        Driver { host: &f, conf: &c }.cmd_up(&args(&["--name", "n1"])),
        0
    );
}

#[test_id(t2y82qd)]
#[test]
fn up_gives_a_container_its_own_pids_limit_and_memory() {
    let f = Fake::new();
    booting(&f);
    let c = conf("h");
    let a = args(&["--name", "n1", "--pids-limit", "3333", "--memory", "7g"]);
    assert_eq!(Driver { host: &f, conf: &c }.cmd_up(&a), 0);
    let run = &f.calls_with("run")[0];
    let at = |k: &str| run[run.iter().position(|a| a == k).expect(k) + 1].clone();
    assert_eq!(at("--pids-limit"), "3333");
    assert_eq!(at("--memory"), "7g");
}

#[test_id(tdx54mh)]
#[test]
fn up_binds_the_testdb_template_cache_read_only_and_only_when_given() {
    let f = Fake::new();
    booting(&f);
    let c = conf("h");
    let a = args(&["--name", "n1", "--testdb-cache", "run/tpl-cache"]);
    assert_eq!(Driver { host: &f, conf: &c }.cmd_up(&a), 0);
    let run = &f.calls_with("run")[0];
    let want = format!(
        "run/tpl-cache:{}:ro",
        crate::fixture::CONTAINER_TESTDB_CACHE
    );
    assert!(
        run.windows(2).any(|w| w[0] == "--volume" && w[1] == want),
        "{run:?}"
    );

    let f = Fake::new();
    booting(&f);
    assert_eq!(
        Driver { host: &f, conf: &c }.cmd_up(&args(&["--name", "n1"])),
        0
    );
    let run = &f.calls_with("run")[0];
    assert!(
        !run.iter()
            .any(|a| a.contains(crate::fixture::CONTAINER_TESTDB_CACHE)),
        "{run:?}"
    );
}

#[test_id(t2wn1hx)]
#[test]
fn up_refuses_a_non_numeric_pids_limit() {
    let f = Fake::new();
    booting(&f);
    let c = conf("h");
    assert_ne!(
        Driver { host: &f, conf: &c }.cmd_up(&args(&["--pids-limit", "lots"])),
        0
    );
}

#[test_id(twwpd4h)]
#[test]
fn cpu_cap_is_unset_unless_a_positive_number_is_configured() {
    assert_eq!(valid_cpus(""), None);
    assert_eq!(valid_cpus("0"), None);
    assert_eq!(valid_cpus("many"), None);
    assert_eq!(valid_cpus("16"), Some("16".into()));
}

#[test_id(t6fa9wi)]
#[test]
fn up_boots_with_the_label_limit_and_volumes_and_records_its_caller() {
    let f = Fake::new();
    booting(&f);
    let c = conf("h");
    let tag = tag_of(&f, &c).unwrap();
    assert_eq!(
        Driver { host: &f, conf: &c }.cmd_up(&args(&["--name", "n1", "--checkout", "wt"])),
        0
    );
    let run = f.calls_with("run");
    assert_eq!(
        run[0],
        args(&[
            "run",
            "-d",
            "--name",
            "n1",
            "--cidfile",
            "tmp/n1.cid",
            "--systemd=true",
            "--pids-limit",
            "32768",
            "--network",
            "pasta:-T,none,--no-map-gw",
            "--label",
            "spira.testenv=1",
            "--volume",
            "wt:/workspace:z",
            "--cap-add",
            "AUDIT_CONTROL",
            "--security-opt",
            "unmask=/proc/*",
            "--security-opt",
            "apparmor=unconfined",
            "--volume",
            "n1-cargo-reg:/var/spira/cargo/registry",
            "--volume",
            "n1-cargo-git:/var/spira/cargo/git",
            &format!("localhost/spira-testenv:{tag}"),
        ])
    );
    assert_eq!(f.read(Path::new("tmp/n1.owner")), Some(b"400\n".to_vec()));
    assert!(f.called(&["exec", "n1", "loginctl", "enable-linger", "spirauser"]));
    assert!(f.called(&[
        "exec",
        "n1",
        "git",
        "config",
        "--system",
        "--add",
        "safe.directory",
        system_paths::guest::WORKSPACE
    ]));
    assert!(f.errs().contains("user@1001.service active"));
}

#[test_id(tkjjedp)]
#[test]
fn up_with_a_state_volume_mounts_it_over_the_users_data_directory_and_only_then() {
    for (extra, want) in [(&["--state-volume"][..], true), (&[][..], false)] {
        let f = Fake::new();
        booting(&f);
        let c = conf("h");
        let mut a = vec!["--name", "n1", "--checkout", "wt"];
        a.extend(extra);
        assert_eq!(Driver { host: &f, conf: &c }.cmd_up(&args(&a)), 0);
        let run = f.calls_with("run");
        let mounted = run[0].windows(2).any(|w| {
            w == args(&[
                "--volume",
                &format!("n1-state:{}", system_paths::guest::USER_DATA),
            ])
        });
        assert_eq!(mounted, want, "{:?}", run[0]);
    }
}

#[test_id(t6ve47t)]
#[test]
fn up_grants_nested_containers_their_device_and_syscalls_and_only_when_asked() {
    for (extra, want) in [(&["--nested-containers"][..], true), (&[][..], false)] {
        let f = Fake::new();
        booting(&f);
        let c = conf("h");
        let mut a = vec!["--name", "n1", "--checkout", "wt"];
        a.extend(extra);
        assert_eq!(Driver { host: &f, conf: &c }.cmd_up(&args(&a)), 0);
        let run = &f.calls_with("run")[0];
        for pair in [
            ["--device", system_paths::DEV_NET_TUN],
            ["--security-opt", "seccomp=unconfined"],
        ] {
            let granted = run.windows(2).any(|w| w == args(&pair));
            assert_eq!(granted, want, "{pair:?}: {run:?}");
        }
    }
}

fn network_of_run(f: &Fake) -> String {
    network_under(f, Network::Default)
}

fn network_under(f: &Fake, network: Network) -> String {
    let c = Conf {
        network,
        ..conf("h")
    };
    assert_eq!(
        Driver { host: f, conf: &c }.cmd_up(&args(&["--name", "n1", "--checkout", "wt"])),
        0
    );
    let run = &f.calls_with("run")[0];
    let i = run.iter().position(|a| a == "--network").unwrap();
    run[i + 1].clone()
}

fn up_of_each_backend(network: Network) -> Vec<String> {
    let podman = |rootless: &str| {
        let f = Fake::new();
        booting(&f);
        f.when(&["info", "--format"], 0, rootless);
        network_under(&f, network)
    };
    vec![
        network_under(&docker_fake(), network),
        podman("true\n"),
        podman("false\n"),
    ]
}

#[test_id(towsk13)]
#[test]
fn an_offline_fixture_gets_no_network_but_loopback_on_every_backend() {
    assert_eq!(
        up_of_each_backend(Network::Offline),
        ["none", "none", "none"]
    );
}

#[test_id(tm2v0l0)]
#[test]
fn the_default_profile_keeps_each_backends_isolated_network() {
    assert_eq!(
        up_of_each_backend(Network::Default),
        ["bridge", "pasta:-T,none,--no-map-gw", "bridge"]
    );
}

#[test_id(thl8uo8)]
#[test]
fn offline_still_refuses_a_docker_daemon_that_is_not_rootless() {
    let f = docker_fake();
    f.when(
        &["info", "--format", "{{.SecurityOptions}}"],
        0,
        "[name=seccomp,profile=builtin]\n",
    );
    let c = Conf {
        network: Network::Offline,
        ..conf("h")
    };
    let rc = Driver { host: &f, conf: &c }.cmd_up(&args(&["--name", "n1", "--checkout", "wt"]));
    assert_eq!(rc, 1);
    assert!(f.errs().contains("the docker daemon is not rootless"));
    assert!(f.calls_with("run").is_empty());
}

#[test_id(t5swlse)]
#[test]
fn up_uses_the_bridge_when_podman_is_rootful() {
    let f = Fake::new();
    booting(&f);
    f.when(&["info", "--format"], 0, "false\n");
    assert_eq!(network_of_run(&f), "bridge");
}

#[test_id(te6epah)]
#[test]
fn proc_is_unmasked_and_apparmor_lifted_for_the_test_sandbox_under_either_podman() {
    let unmasked = |rootless: &str| {
        let f = Fake::new();
        booting(&f);
        f.when(&["info", "--format"], 0, rootless);
        network_of_run(&f);
        let run = &f.calls_with("run")[0];
        let opt = |v: &str| {
            run.windows(2)
                .any(|w| w[0] == "--security-opt" && w[1] == v)
        };
        opt("unmask=/proc/*") && opt("apparmor=unconfined")
    };
    assert!(
        unmasked("true\n"),
        "rootless: bwrap needs its own /proc, unconfined"
    );
    assert!(unmasked("false\n"), "rootful (the round VMs): a masked /proc refused bwrap's in round spira-20261103T165709Z, and containers-default denies its mounts");
}

#[test_id(t13p546)]
#[test]
fn up_refuses_to_start_when_the_podman_mode_is_unknown() {
    let f = Fake::new();
    booting(&f);
    f.when(&["info", "--format"], 1, "");
    let c = conf("h");
    assert_eq!(
        Driver { host: &f, conf: &c }.cmd_up(&args(&["--name", "n1", "--checkout", "wt"])),
        1
    );
    assert!(f.calls_with("run").is_empty());
}

/// THE PRODUCTION BUG (sp-e5v53-3, 2026-10-01): a gate tree's `target/{release,debug,
/// tree-tools}` are symlinks to a tmpfs root outside the checkout (gate/src/target.rs,
/// sp-z61hj). `--checkout /wt` bind-mounts `/wt` at `/workspace`, preserving the symlink as
/// a symlink — `/workspace/target/debug`, from inside the container, points to a host path
/// that was never mounted there, so a binary built right through it is invisible to `stage`
/// ("testenv: stage: dwarf was not built into /workspace/target/debug"), even though it
/// genuinely was built. Reproduced directly against this repository before this fix: `cargo
/// build --workspace` in such a tree succeeds, `stage` still faults rc=1.
///
/// Fix: `up` now also mounts whatever `symlinked_targets` names, at the same absolute path,
/// so the symlink resolves inside the container too.
#[test_id(tqfjraj)]
#[test]
fn up_also_mounts_a_checkouts_symlinked_target_directories() {
    let f = Fake::new();
    booting(&f);
    f.symlink_target(
        "wt/target",
        &["tmp/spira-gate-target-abc123/.gate.harness.concierge-sp-8itaf"],
    );
    let c = conf("h");
    assert_eq!(
        Driver { host: &f, conf: &c }.cmd_up(&args(&["--name", "n1", "--checkout", "wt"])),
        0
    );
    let run = f.calls_with("run");
    assert!(
        run[0].windows(2).any(|w| w
            == [
                "--volume".to_string(),
                "tmp/spira-gate-target-abc123/.gate.harness.concierge-sp-8itaf:tmp/spira-gate-target-abc123/.gate.harness.concierge-sp-8itaf:z".to_string()
            ]),
        "{:?}",
        run[0]
    );
    // Still named, same as always — the extra mount is additive, not a replacement.
    assert!(run[0]
        .windows(2)
        .any(|w| w == ["--volume".to_string(), "wt:/workspace:z".to_string()]));
}

#[test_id(top1x47)]
#[test]
fn up_mounts_a_linked_worktrees_git_common_dir_at_its_host_path() {
    let f = Fake::new();
    booting(&f);
    f.common_dirs
        .borrow_mut()
        .insert("wt".into(), "repo/.git".into());
    let c = conf("h");
    assert_eq!(
        Driver { host: &f, conf: &c }.cmd_up(&args(&["--name", "n1", "--checkout", "wt"])),
        0
    );
    let run = f.calls_with("run");
    assert!(run[0]
        .windows(2)
        .any(|w| w == ["--volume".to_string(), "repo/.git:repo/.git:ro".to_string()]));
}

#[test_id(t0qr64t)]
#[test]
fn up_adds_no_git_mount_for_an_ordinary_clone() {
    let f = Fake::new();
    booting(&f);
    let c = conf("h");
    assert_eq!(
        Driver { host: &f, conf: &c }.cmd_up(&args(&["--name", "n1", "--checkout", "wt"])),
        0
    );
    assert!(!f.calls_with("run")[0].iter().any(|a| a.ends_with(":ro")));
}

#[test_id(tfcvuc8)]
#[test]
fn linked_git_common_dir_follows_the_dot_git_file_to_the_common_dir() {
    let d = testkit::TempDir::new("testenv-linked-common");
    let common = d.join("repo").join(".git");
    let admin = common.join("worktrees").join("w");
    std::fs::create_dir_all(&admin).unwrap();
    std::fs::write(admin.join("commondir"), "../..\n").unwrap();
    let wt = d.join("wt");
    std::fs::create_dir_all(&wt).unwrap();
    std::fs::write(wt.join(".git"), format!("gitdir: {}\n", admin.display())).unwrap();
    assert_eq!(
        RealHost {
            scratch_root: PathBuf::new(),
            backend: Backend::Podman,
        }
        .linked_git_common_dir(&wt),
        Some(std::fs::canonicalize(&common).unwrap())
    );
    std::fs::create_dir_all(d.join("clone").join(".git")).unwrap();
    assert_eq!(
        RealHost {
            scratch_root: PathBuf::new(),
            backend: Backend::Podman,
        }
        .linked_git_common_dir(&d.join("clone")),
        None
    );
}

#[test_id(tw8r3rd)]
#[test]
fn up_defaults_to_the_harness_checkout_and_keeps_an_existing_owner() {
    let f = Fake::new();
    booting(&f);
    f.file("tmp/spira-testenv.owner", "77\n");
    let c = conf("h");
    assert_eq!(Driver { host: &f, conf: &c }.cmd_up(&[]), 0);
    assert!(f.calls_with("run")[0].contains(&"h:/workspace:z".to_string()));
    assert_eq!(
        f.read(Path::new("tmp/spira-testenv.owner")),
        Some(b"77\n".to_vec())
    );
}

#[test_id(tzgrq25)]
#[test]
fn up_on_an_existing_container_does_nothing() {
    let f = Fake::new();
    harness(&f, "h");
    let c = conf("h");
    assert_eq!(
        Driver { host: &f, conf: &c }.cmd_up(&args(&["--name", "x"])),
        0
    );
    assert!(f.calls_with("run").is_empty());
    assert!(f.errs().contains("x already exists; nothing to do"));
}

#[test_id(tqpqssk)]
#[test]
fn a_failed_podman_run_refuses_at_once() {
    let f = Fake::new();
    booting(&f);
    f.when(&["run"], 125, "");
    let c = conf("h");
    assert_eq!(
        Driver { host: &f, conf: &c }.cmd_up(&args(&["--name", "n"])),
        1
    );
    assert!(!f.is_file(Path::new("tmp/n.owner")));
    assert!(
        f.calls_with("exec").is_empty(),
        "no basic.target wait on a container never created"
    );
}

#[test_id(th2508s)]
#[test]
fn the_bare_failure_message_is_not_mistaken_for_an_attribution() {
    // Seen red first: the pre-sp-cvle7 output names no resource.
    let bare = "testenv: system systemd did not reach basic.target after 2 attempt(s)";
    let named = Regex::new(r"exhausted resource for \S+ — \S+ \([0-9]+/[0-9]+, [0-9]+%\)").unwrap();
    assert!(!named.is_match(bare));
    assert!(named.is_match("testenv: exhausted resource for n — pids (8100/8192, 98%)"));
}

#[test_id(txkle2x)]
#[test]
fn an_unreachable_container_reads_question_marks_for_every_candidate() {
    let f = Fake::new();
    f.when(&["exec"], 125, "");
    let c = conf("h");
    Driver { host: &f, conf: &c }.diagnose_boot_failure("gone");
    let e = f.errs();
    assert!(e.contains(
        "testenv: resource check for gone — pids ?/?, user-1001.slice tasks ?/?, keyring ?/?"
    ));
    assert!(!e.contains("inotify"));
    assert!(e.contains("could not measure any candidate resource for gone — container unreachable"));
}

#[test_id(ti9pucl)]
#[test]
fn a_pids_cap_at_95_percent_is_named_the_exhausted_resource() {
    let f = Fake::new();
    f.on(|a| {
        let has = |s: &str| a.iter().any(|x| x == s || x.ends_with(s));
        if has("pids.current") {
            Some((0, "95\n100\n".into()))
        } else if has("systemctl") {
            Some((0, "TasksCurrent=10\nTasksMax=100\n".into()))
        } else if a
            .iter()
            .any(|x| x.contains("/keys") && !x.contains("maxkeys"))
        {
            Some((0, "20\n".into()))
        } else if has("maxkeys") {
            Some((0, "200\n".into()))
        } else {
            None
        }
    });
    let c = conf("h");
    Driver { host: &f, conf: &c }.diagnose_boot_failure("busy");
    let e = f.errs();
    assert!(e.contains(
        "testenv: resource check for busy — pids 95/100, user-1001.slice tasks 10/100, keyring 20/200"
    ));
    assert!(e.contains("testenv: exhausted resource for busy — pids (95/100, 95%)"));
}

#[test_id(tivrdeq)]
#[test]
fn up_queues_while_the_host_is_full_and_starts_when_a_slot_frees() {
    let f = Fake::new();
    booting(&f);
    let polls = std::rc::Rc::new(Cell::new(0));
    let p = polls.clone();
    f.on(move |a| {
        (a[0] == "ps").then(|| {
            p.set(p.get() + 1);
            let n = if p.get() <= 3 { 2 } else { 1 };
            (0, "c\n".repeat(n))
        })
    });
    let c = Conf {
        max_concurrent: 2,
        ..conf("h")
    };
    assert_eq!(
        Driver { host: &f, conf: &c }.cmd_up(&args(&["--name", "q"])),
        0
    );
    assert_eq!(polls.get(), 4);
    assert_eq!(f.calls_with("run").len(), 1);
    let e = f.errs();
    assert!(e.contains("2 testenv containers already running (limit 2) — queueing"));
    assert!(e.contains("slot free (1/2 running) — starting"));
    assert_eq!(
        f.calls_with("ps")[0],
        args(&["ps", "-q", "--filter", "label=spira.testenv=1"])
    );
}

#[test_id(te8ugz4)]
#[test]
fn a_full_host_gives_up_after_the_queue_timeout_and_zero_disables_the_gate() {
    let f = Fake::new();
    booting(&f);
    f.when(&["ps"], 0, "a\nb\n");
    let c = Conf {
        max_concurrent: 2,
        queue_timeout: 12,
        queue_poll: 5,
        ..conf("h")
    };
    assert_eq!(
        Driver { host: &f, conf: &c }.cmd_up(&args(&["--name", "q"])),
        RC_QUEUE
    );
    assert!(f.calls_with("run").is_empty());
    assert!(f
        .errs()
        .contains("gave up waiting for a slot after 12s (still 2/2 running)"));
    assert!(f.errs().contains("testenv: queue-wait=15s pool=container"));

    // The caller's bound outranks the configured one.
    let f = Fake::new();
    booting(&f);
    f.when(&["ps"], 0, "a\nb\n");
    assert_eq!(
        Driver { host: &f, conf: &c }.cmd_up(&args(&["--name", "q", "--queue-timeout", "4"])),
        RC_QUEUE
    );
    assert!(f.errs().contains("gave up waiting for a slot after 4s"));

    let f = Fake::new();
    booting(&f);
    f.when(&["ps"], 0, "a\nb\nc\n");
    let c = Conf {
        max_concurrent: 0,
        ..conf("h")
    };
    assert_eq!(
        Driver { host: &f, conf: &c }.cmd_up(&args(&["--name", "q"])),
        0
    );
    assert!(f.calls_with("ps").is_empty());
}

// ---- the owner-file guard (was test-testenv-owner-guard.sh) ------------------------------

fn down(f: &Fake, a: &[&str]) -> i32 {
    let c = conf("h");
    Driver { host: f, conf: &c }.cmd_down(&args(a))
}

#[test_id(t53d26c)]
#[test]
fn a_live_foreign_owner_blocks_down() {
    let f = Fake::new();
    f.procs.borrow_mut().insert(900, 1);
    f.file("tmp/c.owner", "900\n");
    assert_eq!(down(&f, &["--name", "c"]), 1);
    assert!(f.calls_with("stop").is_empty() && f.calls_with("rm").is_empty());
    assert!(f
        .errs()
        .contains("c is owned by pid 900 (not this process or an ancestor of it)"));
    assert!(f.is_file(Path::new("tmp/c.owner")));
}

#[test_id(t04rk1t)]
#[test]
fn the_owner_or_its_descendant_tears_down_and_releases_the_owner_file() {
    for owner in ["500", "400", "1"] {
        let f = Fake::new();
        f.file("tmp/c.owner", owner);
        f.when(&["container", "exists"], 1, "");
        assert_eq!(down(&f, &["--name", "c"]), 0, "owner {owner}");
        assert!(f.called(&["stop", "c"]) && f.called(&["rm", "c"]));
        assert!(!f.is_file(Path::new("tmp/c.owner")));
    }
}

#[test_id(tnve7sg)]
#[test]
fn up_clears_a_stale_cid_file_and_down_removes_the_cid_file_with_the_owner() {
    let f = Fake::new();
    booting(&f);
    f.file("tmp/n1.cid", "stale\n");
    let c = conf("h");
    assert_eq!(
        Driver { host: &f, conf: &c }.cmd_up(&args(&["--name", "n1", "--checkout", "wt"])),
        0
    );
    assert!(
        !f.is_file(Path::new("tmp/n1.cid")),
        "podman refuses a cidfile that exists"
    );
    f.file("tmp/n1.cid", "id\n");
    f.when(&["container", "exists"], 1, "");
    assert_eq!(down(&f, &["--name", "n1"]), 0);
    assert!(!f.is_file(Path::new("tmp/n1.cid")));
}

#[test_id(tpwltfu)]
#[test]
fn up_asked_to_records_its_fixture_in_a_pass_and_down_drops_it_on_the_daemons_word() {
    use spira_config::pass_fixtures as records;
    let pass = testkit::TempDir::new("container-up-on-record");
    let f = Fake::new();
    booting(&f);
    let home = pass.path().display().to_string();
    let env = |k: &str| match k {
        "ROUND_PASS_HOME" => Some(home.clone()),
        "ROUND_PASS_RECORD_UP" => Some("1".to_string()),
        _ => None,
    };
    let (pass_home, record_up) = pass_env(&Source { env: &env });
    assert!(record_up);
    let mut c = conf("h");
    c.pass_home = pass_home;
    let up = |c: &Conf| {
        let d = Driver { host: &f, conf: c };
        d.cmd_up(&args(&["--name", "n1", "--checkout", "wt"]))
    };
    assert_eq!(up(&c), 0);
    assert!(records::all(pass.path()).unwrap().is_empty(), "not asked");

    c.record_up = true;
    assert_eq!(up(&c), 0);
    let record = records::all(pass.path()).unwrap().remove(0);
    let run = f.calls_with("run").pop().unwrap();
    let at = run.iter().position(|a| a == "--cidfile").unwrap();
    assert_eq!(
        run[at + 1],
        records::cid_file(&record).display().to_string()
    );

    records::set_id(&record, "abc").unwrap();
    f.when(&["container", "exists"], 1, "");
    let down = || {
        let d = Driver { host: &f, conf: &c };
        d.cmd_down(&args(&["--name", "n1"]))
    };
    f.when(&["ps"], 125, "");
    assert_eq!(down(), 0);
    assert!(record.exists(), "a failed query is no answer");
    f.when(&["ps"], 0, "abc");
    assert_eq!(down(), 0);
    assert!(record.exists(), "still listed");
    f.when(&["ps"], 0, "");
    let elsewhere = records::create(
        pass.path(),
        "n1",
        1,
        &Backend::parse("docker", "unix:///elsewhere.sock").unwrap(),
    )
    .unwrap();
    assert_eq!(down(), 0);
    assert!(!record.exists());
    assert!(
        elsewhere.exists(),
        "another daemon's record is not ours to drop"
    );
    assert!(f.called(&["ps", "-a", "-q", "--filter", "id=abc"]));
}

#[test_id(t3isdn6)]
#[test]
fn up_has_the_client_write_the_id_into_a_passs_record_and_keeps_it_through_down() {
    let f = Fake::new();
    booting(&f);
    *f.run_cid.borrow_mut() = Some("abc".into());
    let c = conf("h");
    assert_eq!(
        Driver { host: &f, conf: &c }.cmd_up(&args(&[
            "--name",
            "n1",
            "--checkout",
            "wt",
            "--id-file",
            "pass/n1.1.cid",
        ])),
        0
    );
    let run = f.calls_with("run").remove(0);
    let at = run.iter().position(|a| a == "--cidfile").unwrap();
    assert_eq!(run[at + 1], "pass/n1.1.cid");
    assert_eq!(f.read(Path::new("tmp/n1.cid")), Some(b"abc".to_vec()));
    f.when(&["container", "exists"], 1, "");
    assert_eq!(down(&f, &["--name", "n1"]), 0);
    assert!(
        f.is_file(Path::new("pass/n1.1.cid")),
        "only the pass's own teardown or reaper drops its record"
    );
}

#[test_id(thuwxto)]
#[test]
fn a_dead_owner_force_foreign_and_no_owner_file_do_not_block() {
    let f = Fake::new();
    f.file("tmp/c.owner", "31337\n");
    assert_eq!(down(&f, &["--name", "c"]), 0);
    let f = Fake::new();
    f.procs.borrow_mut().insert(900, 1);
    f.file("tmp/c.owner", "900\n");
    assert_eq!(down(&f, &["--name", "c", "--force-foreign"]), 0);
    assert!(f.called(&["stop", "c"]));
    let f = Fake::new();
    assert_eq!(down(&f, &["--name", "c"]), 0);
    assert!(f.called(&["rm", "c"]));
}

#[test_id(tjpvf5f)]
#[test]
fn a_failed_teardown_keeps_the_owner_file_and_volumes_go_only_when_asked() {
    let f = Fake::new();
    f.file("tmp/c.owner", "500");
    assert_eq!(down(&f, &["--name", "c"]), 0);
    assert!(
        f.is_file(Path::new("tmp/c.owner")),
        "container still exists"
    );
    assert!(f.calls_with("volume").is_empty());
    let f = Fake::new();
    assert_eq!(down(&f, &["--name", "c", "--volumes"]), 0);
    let v: BTreeSet<Vec<String>> = f.calls_with("volume").into_iter().collect();
    assert!(
        v.contains(&args(&["volume", "rm", "c-cargo-reg"]))
            && v.contains(&args(&["volume", "rm", "c-cargo-git"]))
    );
    assert_eq!(down(&f, &["--bogus"]), 1);
}

#[test_id(t3q2ryn)]
#[test]
fn a_no_grace_down_force_removes_with_no_stop_and_drops_the_original_names_volumes() {
    let f = Fake::new();
    f.when(&["container", "exists"], 1, "");
    assert_eq!(
        down(
            &f,
            &["--name", "c-reap-7", "--volumes-of", "c", "--no-grace"]
        ),
        0
    );
    assert!(
        f.called(&["rm", "-f", "-t", "0", "c-reap-7"]),
        "removed with -t 0"
    );
    assert!(f.calls_with("stop").is_empty(), "no stop, so no stop grace");
    let v: BTreeSet<Vec<String>> = f.calls_with("volume").into_iter().collect();
    assert_eq!(
        v,
        [
            args(&["volume", "rm", "c-cargo-reg"]),
            args(&["volume", "rm", "c-cargo-git"]),
            args(&["volume", "rm", "c-state"])
        ]
        .into_iter()
        .collect(),
        "the volumes are the original name's, never the reap name's"
    );
}

#[test_id(tj83x1z)]
#[test]
fn a_detached_teardown_leaves_the_testdb_template_cache_alone() {
    let f = Fake::new();
    booting(&f);
    let c = conf("h");
    let d = Driver { host: &f, conf: &c };
    assert_eq!(
        d.cmd_up(&args(&["--name", "c", "--testdb-cache", "run/tpl-cache"])),
        0
    );
    let before = f.calls.borrow().len();
    f.when(&["container", "exists"], 1, "");
    assert_eq!(
        down(
            &f,
            &["--name", "c-reap-7", "--volumes-of", "c", "--no-grace"]
        ),
        0
    );
    let teardown = f.calls.borrow()[before..].to_vec();
    assert!(!teardown.is_empty());
    // The cache is a bind mount, which `rm -f` never deletes; only named volumes go.
    assert!(
        !teardown.iter().flatten().any(|a| a.contains("tpl-cache")),
        "teardown names the cache: {teardown:?}"
    );
}

// ---- exec, probe, usage ------------------------------------------------------------------

#[test_id(tp412tb)]
#[test]
fn exec_as_spirauser_carries_the_session_and_cargo_environment() {
    let f = Fake::new();
    let c = conf("h");
    let d = Driver { host: &f, conf: &c };
    assert_eq!(
        d.cmd_exec(&args(&[
            "--name",
            "n",
            "--user",
            "spirauser",
            "--",
            "cargo",
            "build"
        ])),
        0
    );
    assert_eq!(
        f.replaced.borrow().clone().unwrap(),
        args(&[
            "exec",
            "--user",
            "spirauser",
            "-e",
            "XDG_RUNTIME_DIR=/run/user/1001",
            "-e",
            "DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1001/bus",
            "-e",
            "CARGO_HOME=/var/spira/cargo",
            "-e",
            "CARGO_TARGET_DIR=/var/spira/cargo/target",
            "n",
            "cargo",
            "build",
        ])
    );
    assert_eq!(d.cmd_exec(&args(&["id"])), 0);
    assert_eq!(
        f.replaced.borrow().clone().unwrap(),
        args(&["exec", "--user", "root", "spira-testenv", "id"])
    );
    assert_eq!(d.cmd_exec(&args(&["--name", "n"])), 1);
    assert!(f.errs().contains("testenv exec: command required"));
    assert_eq!(d.cmd_exec(&args(&["-x", "id"])), 1);
    assert!(f.errs().contains("testenv exec: unknown option: -x"));
}

#[test_id(te234d2)]
#[test]
fn probe_needs_the_user_manager_and_its_bus() {
    let f = Fake::new();
    let c = conf("h");
    let d = Driver { host: &f, conf: &c };
    assert_eq!(d.cmd_probe(&args(&["--name", "p"])), 0);
    assert!(f.called(&[
        "exec",
        "--user",
        "spirauser",
        "-e",
        "XDG_RUNTIME_DIR=/run/user/1001",
        "p",
        "systemctl",
        "--user",
        "is-active",
        "default.target"
    ]));
    f.when(&["exec", "--user"], 1, "");
    assert_eq!(d.cmd_probe(&args(&["--name", "p"])), 1);
    f.when(&["exec", "p", "systemctl", "is-active"], 3, "");
    assert_eq!(d.cmd_probe(&args(&["--name", "p"])), 1);
}

#[test_id(tx1l6sx)]
#[test]
fn an_unknown_subcommand_prints_usage_and_fails() {
    let f = Fake::new();
    let c = conf("h");
    let d = Driver { host: &f, conf: &c };
    assert_eq!(d.dispatch(&args(&["scratch"])), 1);
    assert_eq!(d.dispatch(&[]), 1);
    assert!(f
        .errs()
        .starts_with("usage: testenv container up|down|exec|probe|tag|image|publish"));
}

// `Conf::load`'s registered-key defaulting (SPIRA_RUN, SPIRA_TESTENV_MAX_CONCURRENT,
// ...) now goes through `spira_config::process::cfg`/`cfg_parse`, which
// resolve once per process from spira-config's own cache — not something a unit test here
// can drive per-case. That behavior is spira-config's to test; `cpu_cap_is_unset_unless_a_
// positive_number_is_configured` above still covers this crate's own pure validation.

#[test_id(tlm20fn)]
#[test]
fn sizes_read_like_df_h() {
    assert_eq!(human(512), "512B");
    assert_eq!(human(3 * 1024 * 1024 * 1024 + 100 * 1024 * 1024), "3.1G");
    assert_eq!(human(45 * 1024 * 1024 * 1024), "45G");
}

// ---- RealHost::symlinked_targets, against a real filesystem (sp-e5v53-3) -----------------

#[test_id(tut6cad)]
#[test]
fn symlinked_targets_finds_a_real_symlinked_build_dir_and_collapses_a_shared_root() {
    let d = testkit::TempDir::new("testenv-symlinked-targets");
    let root = d.join("tmpfs-root").join("tree-x");
    for p in ["release", "debug", "tree-tools"] {
        std::fs::create_dir_all(root.join(p)).unwrap();
    }
    let target = d.join("checkout").join("target");
    std::fs::create_dir_all(&target).unwrap();
    for p in ["release", "debug", "tree-tools"] {
        std::os::unix::fs::symlink(root.join(p), target.join(p)).unwrap();
    }
    // An ordinary, non-symlinked entry alongside them (e.g. ".rustc_info.json" or any real
    // file testenv's own build leaves) must never be reported as something to mount.
    std::fs::write(target.join("CACHEDIR.TAG"), "Signature: 8a477f597d").unwrap();

    let got = RealHost {
        scratch_root: PathBuf::new(),
        backend: Backend::Podman,
    }
    .symlinked_targets(&target);
    assert_eq!(
        got,
        vec![std::fs::canonicalize(&root).unwrap()],
        "all three symlinks share one root (gate/src/target.rs) — one mount, not three"
    );
}

#[test_id(tb8c33n)]
#[test]
fn symlinked_targets_is_empty_for_an_ordinary_non_symlinked_target_dir() {
    let d = testkit::TempDir::new("testenv-symlinked-targets-plain");
    let target = d.join("checkout").join("target");
    std::fs::create_dir_all(target.join("debug")).unwrap();
    assert_eq!(
        RealHost {
            scratch_root: PathBuf::new(),
            backend: Backend::Podman,
        }
        .symlinked_targets(&target),
        Vec::<PathBuf>::new()
    );
}

#[test_id(t9dmwyw)]
#[test]
fn symlinked_targets_is_empty_for_a_target_dir_that_does_not_exist() {
    assert_eq!(
        RealHost {
            scratch_root: PathBuf::new(),
            backend: Backend::Podman,
        }
        .symlinked_targets(Path::new("nonexistent/target")),
        Vec::<PathBuf>::new()
    );
}

#[test_id(totkt39)]
#[test]
fn real_copy_file_follows_a_symlinked_source_and_refuses_a_dangling_one() {
    let tmp = testkit::TempDir::new("testenv-copy");
    let root = tmp.join("root");
    std::fs::create_dir_all(root.join("store")).unwrap();
    std::fs::create_dir_all(root.join("bin")).unwrap();
    std::fs::write(root.join("store/spira-config"), b"binary").unwrap();
    std::os::unix::fs::symlink("../store/spira-config", root.join("bin/spira-config")).unwrap();
    let dest = root.join("ctx/testenv/.stage");
    assert_eq!(
        RealHost {
            scratch_root: PathBuf::new(),
            backend: Backend::Podman,
        }
        .copy_file(&root.join("bin/spira-config"), &dest),
        Ok(())
    );
    assert_eq!(std::fs::read(&dest).unwrap(), b"binary");
    assert!(!dest.symlink_metadata().unwrap().file_type().is_symlink());
    // a stale read-only file at the destination is replaced, not a reason to refuse
    std::fs::set_permissions(&dest, std::os::unix::fs::PermissionsExt::from_mode(0o444)).unwrap();
    assert_eq!(
        RealHost {
            scratch_root: PathBuf::new(),
            backend: Backend::Podman,
        }
        .copy_file(&root.join("bin/spira-config"), &dest),
        Ok(())
    );
    std::os::unix::fs::symlink("../store/absent", root.join("bin/dangling")).unwrap();
    assert!(RealHost {
        scratch_root: PathBuf::new(),
        backend: Backend::Podman,
    }
    .copy_file(&root.join("bin/dangling"), &dest)
    .is_err());
}

#[test_id(tgb0brv)]
#[test]
fn up_no_build_with_an_absent_image_is_image_not_ready_and_never_builds() {
    let f = Fake::new();
    booting(&f);
    f.when(&["image", "exists"], 1, "");
    let c = conf("h");
    assert_eq!(
        Driver { host: &f, conf: &c }.cmd_up(&args(&[
            "--name",
            "n",
            "--checkout",
            "wt",
            "--no-build"
        ])),
        RC_IMAGE_NOT_READY
    );
    assert!(
        f.calls_with("build").is_empty(),
        "a bounded trial never builds"
    );
    assert!(f.calls_with("run").is_empty());
}

#[test_id(toiqskn)]
#[test]
fn up_no_build_with_the_image_present_boots() {
    let f = Fake::new();
    booting(&f);
    let c = conf("h");
    assert_eq!(
        Driver { host: &f, conf: &c }.cmd_up(&args(&[
            "--name",
            "n",
            "--checkout",
            "wt",
            "--no-build"
        ])),
        0
    );
}

// ---- the build context is a temp copy, never the (possibly read-only) release tree -----

#[test_id(t31u11n)]
#[test]
fn a_cold_build_runs_in_a_temp_copy_of_the_harness_and_removes_it_either_way() {
    for rc in [0, 1] {
        let f = Fake::new();
        harness(&f, "h");
        f.when(&["image", "exists"], 1, "");
        f.with_spira_config_sibling("build/target/release/testenv");
        f.build_rc.set(rc);
        let c = conf("h");
        Driver { host: &f, conf: &c }.cmd_image();
        assert_eq!(*f.contexts.borrow(), vec![PathBuf::from("h/spira")]);
        assert_eq!(
            *f.removed_trees.borrow(),
            vec![PathBuf::from("s/image-build-500-0")],
            "rc {rc}"
        );
        assert!(
            f.copies
                .borrow()
                .iter()
                .all(|(_, to)| to.starts_with("s/image-build-500-0/context")),
            "nothing is written into the harness"
        );
    }
}

#[test_id(ttubcw1)]
#[test]
fn an_absent_image_in_a_bounded_trial_names_itself_and_the_build_command() {
    let f = Fake::new();
    harness(&f, "h");
    f.when(&["image", "exists"], 1, "");
    let c = conf("h");
    assert_eq!(Driver { host: &f, conf: &c }.acquire_image(false), None);
    let e = f.errs();
    assert!(e.contains("IMAGE-ABSENT localhost/spira-testenv:"), "{e}");
    assert!(e.contains(&format!("`{HAND_BUILD}`")), "{e}");
}

// ---- the image comes from the tree under test, not the installed release (sp-etl70a) ----

fn tree_tag(f: &Fake, c: &Conf, tree: &str) -> String {
    let d = Driver { host: f, conf: c };
    assert_eq!(d.dispatch(&args(&["tag", "--tree", tree])), 0);
    f.out.borrow().last().cloned().expect("tag printed")
}

#[test_id(tcm7ff3)]
#[test]
fn two_trees_with_different_containerfiles_yield_different_image_tags() {
    let f = Fake::new();
    harness(&f, "h");
    harness(&f, "a");
    harness(&f, "b");
    f.file(
        "b/spira/testenv/Containerfile",
        "FROM ubuntu:24.04\nRUN apt-get install bubblewrap\n",
    );
    let c = conf("h");
    let (a, b) = (tree_tag(&f, &c, "a"), tree_tag(&f, &c, "b"));
    assert_ne!(a, b);
    assert_eq!(
        a,
        tag_of(&f, &c).unwrap(),
        "an identical Containerfile is the installed tag"
    );
}

#[test_id(t7eddy3)]
#[test]
fn a_tree_without_a_containerfile_falls_back_to_the_installed_harness() {
    let f = Fake::new();
    harness(&f, "h");
    let c = conf("h");
    assert_eq!(tree_tag(&f, &c, "other-repo"), tag_of(&f, &c).unwrap());
}

#[test_id(t0zxj8x)]
#[test]
fn up_runs_the_image_of_the_checkouts_own_containerfile() {
    let f = Fake::new();
    booting(&f);
    harness(&f, "wt");
    f.file(
        "wt/spira/testenv/Containerfile",
        "FROM ubuntu:24.04\nRUN apt-get install bubblewrap\n",
    );
    let c = conf("h");
    let want = tree_tag(&f, &c, "wt");
    assert_ne!(want, tag_of(&f, &c).unwrap());
    assert_eq!(
        Driver { host: &f, conf: &c }.cmd_up(&args(&["--name", "n1", "--checkout", "wt"])),
        0
    );
    let run = &f.calls_with("run")[0];
    assert!(
        run.iter()
            .any(|a| a == &format!("localhost/spira-testenv:{want}")),
        "run used {run:?}"
    );
}

#[test_id(t6rrhdb)]
#[test]
fn image_builds_the_trees_own_tag_and_a_malformed_tree_flag_is_usage() {
    let f = Fake::new();
    harness(&f, "h");
    harness(&f, "t");
    f.file(
        "t/spira/testenv/Containerfile",
        "FROM ubuntu:24.04\nRUN apt-get install bubblewrap\n",
    );
    f.when(&["image", "exists"], 1, "");
    let c = conf("h");
    let d = Driver { host: &f, conf: &c };
    let want = tree_tag(&f, &c, "t");
    assert_eq!(d.dispatch(&args(&["image", "--tree", "t"])), 0);
    assert_eq!(
        f.out.borrow().last().cloned(),
        Some(format!("localhost/spira-testenv:{want}"))
    );
    assert_eq!(d.dispatch(&args(&["tag", "--tree"])), 1);
    assert_eq!(d.dispatch(&args(&["tag", "--tree", ""])), 1);
}

#[test_id(tlzuiau)]
#[test]
fn image_no_build_answers_present_absent_and_unreachable_and_never_builds() {
    let f = Fake::new();
    harness(&f, "h");
    harness(&f, "t");
    let c = conf("h");
    let d = Driver { host: &f, conf: &c };
    let want = tree_tag(&f, &c, "t");
    let ask = || d.dispatch(&args(&["image", "--tree", "t", "--no-build"]));
    assert_eq!(ask(), 0);
    assert_eq!(
        f.out.borrow().last().cloned(),
        Some(format!("localhost/spira-testenv:{want}"))
    );
    f.when(&["image", "exists"], 1, "");
    assert_eq!(ask(), RC_IMAGE_NOT_READY);
    f.when(&["info"], 125, "");
    assert_eq!(ask(), RC_BACKEND_UNREACHABLE);
    assert!(f.errs().contains("container backend does not answer"));
    assert!(f.calls_with("build").is_empty());
}

#[test_id(tlo58p3)]
#[test]
fn image_no_build_with_a_keep_log_or_on_tag_is_usage() {
    let f = Fake::new();
    harness(&f, "h");
    let c = conf("h");
    let d = Driver { host: &f, conf: &c };
    for a in [
        &["image", "--tree", "t", "--keep-log", "l", "--no-build"][..],
        &["tag", "--tree", "t", "--no-build"][..],
    ] {
        assert_eq!(d.dispatch(&args(a)), 1, "{a:?}");
    }
}

// ---- a prune keeps the image the landing ref asks for (sp-klmt10) --------------------

fn images_json(rows: &[(&str, &str, i64)]) -> String {
    let v: Vec<String> = rows
        .iter()
        .map(|(id, tag, created)| format!("{{\"Id\":\"{id}\",\"Names\":[\"localhost/spira-testenv:{tag}\"],\"Size\":1,\"Created\":{created}}}"))
        .collect();
    format!("[{}]", v.join(","))
}

fn store_with(f: &Fake, rows: &[(&str, &str, i64)]) {
    f.when(&["ps"], 0, "[]");
    f.when(
        &[
            "images",
            "--format",
            "json",
            "--filter",
            "reference=localhost/spira-testenv",
        ],
        0,
        &images_json(rows),
    );
    f.when(
        &["images", "--format", "json", "--filter", "dangling=true"],
        0,
        "[]",
    );
}

fn removed(f: &Fake) -> Vec<String> {
    f.calls_with("rmi").iter().map(|c| c[1].clone()).collect()
}

#[test_id(t8gxk2z)]
#[test]
fn a_prune_keeps_the_landing_refs_image_though_it_is_older_than_the_predecessor() {
    let f = Fake::new();
    store_with(
        &f,
        &[
            ("new", "n", 400),
            ("pred", "p", 300),
            ("mainimg", "m", 100),
            ("fourth", "f", 200),
        ],
    );
    let c = conf("h");
    let landing = Landing::Image("localhost/spira-testenv:m".into());
    Driver { host: &f, conf: &c }
        .with_store(|st| st.prune_images("localhost/spira-testenv:n", &landing, None));
    assert_eq!(removed(&f), ["fourth"]);
}

#[test_id(tpujyi1)]
#[test]
fn a_prune_removes_no_tagged_image_when_the_landing_image_is_absent_or_unknown() {
    for landing in [
        Landing::Image("localhost/spira-testenv:gone".into()),
        Landing::Unknown,
    ] {
        let f = Fake::new();
        store_with(
            &f,
            &[
                ("new", "n", 400),
                ("pred", "p", 300),
                ("old", "o", 100),
                ("older", "q", 50),
            ],
        );
        let c = conf("h");
        Driver { host: &f, conf: &c }
            .with_store(|st| st.prune_images("localhost/spira-testenv:n", &landing, None));
        assert!(removed(&f).is_empty(), "{landing:?}: {:?}", removed(&f));
    }
}

#[test_id(t1a6npz)]
#[test]
fn a_prune_with_no_registered_repository_keeps_only_current_and_predecessor() {
    let f = Fake::new();
    store_with(
        &f,
        &[("new", "n", 400), ("pred", "p", 300), ("old", "o", 100)],
    );
    let c = conf("h");
    Driver { host: &f, conf: &c }.with_store(|st| {
        st.prune_images("localhost/spira-testenv:n", &Landing::Unregistered, None)
    });
    assert_eq!(removed(&f), ["old"]);
}

#[test_id(tecudcq)]
#[test]
fn the_landing_image_is_the_tag_of_the_landing_refs_own_closure_and_an_unreadable_one_is_unknown() {
    let f = Fake::new();
    harness(&f, "land");
    let c = conf("h");
    *f.landing.borrow_mut() = Some(Ok(PathBuf::from("land")));
    let tag = Driver {
        host: &f,
        conf: &Conf {
            harness: Some("land".into()),
            ..c.clone()
        },
    }
    .image_tag()
    .unwrap();
    assert_eq!(
        Driver { host: &f, conf: &c }.landing(),
        Landing::Image(format!("localhost/spira-testenv:{tag}"))
    );
    assert_eq!(
        *f.removed_trees.borrow(),
        vec![PathBuf::from("land")],
        "the scratch closure is removed"
    );
    *f.landing.borrow_mut() = Some(Ok(PathBuf::from("empty")));
    assert_eq!(Driver { host: &f, conf: &c }.landing(), Landing::Unknown);
    *f.landing.borrow_mut() = Some(Err("no ref".into()));
    assert_eq!(Driver { host: &f, conf: &c }.landing(), Landing::Unknown);
    *f.landing.borrow_mut() = None;
    assert_eq!(
        Driver { host: &f, conf: &c }.landing(),
        Landing::Unregistered
    );
}

#[test_id(tgedrbw)]
#[test]
fn cargos_json_names_the_executable_wherever_the_target_directory_is() {
    let out = concat!(
        "{\"reason\":\"compiler-artifact\",\"target\":{\"name\":\"serde\"},\"executable\":null}\n",
        "{\"reason\":\"compiler-artifact\",\"target\":{\"name\":\"spira-config\"},\"executable\":\"t/dir/release/spira-config\"}\n",
        "{\"reason\":\"build-finished\",\"success\":true}\n"
    );
    assert_eq!(
        executable_from_cargo_json(out, "spira-config"),
        Some(PathBuf::from("t/dir/release/spira-config"))
    );
    assert_eq!(executable_from_cargo_json(out, "other"), None);
}

fn shipped_containerfile() -> String {
    let p = testkit::manifest_dir().join("../spira/testenv/Containerfile");
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

/// The logical `RUN` line (continuations joined) of `stage` containing `needle`.
fn run_block(text: &str, stage_from: &str, needle: &str) -> String {
    let mut in_stage = false;
    let mut cur = String::new();
    for line in text.lines() {
        if line.starts_with("FROM ") {
            in_stage = line.contains(stage_from);
        }
        if !in_stage || line.trim_start().starts_with('#') {
            continue;
        }
        cur.push_str(line.trim_end_matches('\\'));
        cur.push(' ');
        if !line.ends_with('\\') {
            if cur.contains(needle) {
                return cur;
            }
            cur.clear();
        }
    }
    panic!("no block with {needle:?} in stage {stage_from:?}");
}

#[test_id(tue3udg)]
#[test]
fn the_image_takes_cargo_nextest_from_the_nixpkgs_rev_the_flake_locks() {
    let lock = testkit::manifest_dir().join("../flake.lock");
    let lock: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&lock).unwrap_or_else(|e| panic!("{e}")))
            .unwrap();
    let rev = lock["nodes"]["nixpkgs"]["locked"]["rev"]
        .as_str()
        .expect("flake.lock locks nixpkgs at a rev");
    let text = shipped_containerfile();
    assert!(
        text.lines().any(|l| l == format!("ARG NIXPKGS_REV={rev}")),
        "the Containerfile's NIXPKGS_REV is not flake.lock's {rev}"
    );
    let nix = run_block(&text, "AS nix-tools", "nix --extra-experimental-features");
    assert!(
        nix.contains("\"github:NixOS/nixpkgs/${NIXPKGS_REV}#cargo-nextest\""),
        "{nix}"
    );
}

#[test_id(t3yvppt)]
#[test]
fn the_image_takes_git_python3_tmux_flock_tar_and_gunzip_from_nix_not_apt() {
    let text = shipped_containerfile();
    let nix = run_block(&text, "AS nix-tools", "nix --extra-experimental-features");
    for pkg in ["git", "python3", "tmux", "util-linux", "gnutar", "gzip"] {
        assert!(
            nix.contains(&format!("#{pkg}\"")),
            "nix build list lacks {pkg}"
        );
    }
    let apt = run_block(&text, "ubuntu:24.04", "bubblewrap");
    for pkg in ["git", "tmux", "python3"] {
        assert!(
            !apt.split_whitespace().any(|w| w == pkg),
            "stage 3 apt list still installs {pkg}"
        );
    }
    assert!(
        nix.contains("*-util-linux-*) [ \"$n\" = flock ] || continue;;")
            && nix.contains("\"$p\"/bin/*"),
        "util-linux must link only flock, every other package its whole bin/"
    );
    let at = |needle: &str| text.find(needle).unwrap_or_else(|| panic!("no {needle:?}"));
    assert!(
        at("COPY --from=nix-tools /out/bin/") < at("RUN git config --system"),
        "the nix tools must be copied before the first RUN that calls git"
    );
    let duckdb = run_block(&text, "ubuntu:24.04", "duckdb-cli==");
    let purged: Vec<&str> = duckdb
        .split("apt-get purge")
        .nth(1)
        .and_then(|t| t.split("&&").next())
        .map(|t| {
            t.split_whitespace()
                .filter(|w| !w.starts_with('-'))
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(
        purged,
        ["python3-pip"],
        "the duckdb step purges only pip: aerc depends on Debian python3, and purging it removes aerc"
    );
}

// ---- the fixture container on the docker backend (sp-qu98zw) ---------------------------

const IMAGE_ID: &str = "sha256:0a1b2c";

fn docker_info(id: &str, root: &str) -> String {
    serde_json::json!({ "ID": id, "Name": "host", "DockerRootDir": root }).to_string()
}

/// `docker info` answering `root` for its n-th call and a new `ID` every time.
fn info_by_call(f: &Fake, root: fn(u32) -> &'static str) {
    let n = Cell::new(0);
    f.on(move |a| {
        if !a.starts_with(&["info".into(), "--format".into()]) {
            return None;
        }
        let id = format!("daemon-{}", n.get());
        match a[2].as_str() {
            "{{json .}}" => {
                let answer = docker_info(&id, root(n.get()));
                n.set(n.get() + 1);
                Some((0, answer))
            }
            "{{.ID}}" => {
                n.set(n.get() + 1);
                Some((0, id))
            }
            _ => None,
        }
    });
}

fn identity(root: &str) -> String {
    format!("name=host root={root} endpoint={DOCKER_ENDPOINT}")
}

fn docker_fake() -> Fake {
    let mut f = Fake::new();
    f.backend = Selected(Backend::Docker {
        endpoint: DOCKER_ENDPOINT.into(),
    });
    harness(&f, "h");
    f.when(&["container", "inspect"], 1, "");
    f.when(
        &["container", "inspect", "--format"],
        0,
        &format!("{IMAGE_ID}\n"),
    );
    f.when(
        &["image", "inspect", "--format", "{{.Id}}"],
        0,
        &format!("{IMAGE_ID}\n"),
    );
    f.when(
        &["info", "--format", "{{json .}}"],
        0,
        &docker_info("daemon-1", "store"),
    );
    f.when(
        &["info", "--format", "{{.SecurityOptions}}"],
        0,
        "[name=seccomp,profile=builtin name=rootless name=cgroupns]\n",
    );
    f
}

fn docker_up(f: &Fake, extra: &[&str]) -> i32 {
    let c = Conf {
        cpus: Some("6".into()),
        ..conf("h")
    };
    let mut a = vec!["--name", "n1", "--checkout", "wt", "--memory", "9g"];
    a.extend_from_slice(extra);
    Driver { host: f, conf: &c }.cmd_up(&args(&a))
}

fn flag_values(run: &[String], flag: &str) -> Vec<String> {
    run.windows(2)
        .filter(|w| w[0] == flag)
        .map(|w| w[1].clone())
        .collect()
}

#[test_id(twk8qdr)]
#[test]
fn up_on_docker_under_builtin_asks_for_no_capability_only_confinement_limits_and_an_isolated_network(
) {
    let f = docker_fake();
    assert_eq!(docker_up(&f, &[]), 0);
    let run = &f.calls_with("run")[0];
    assert!(flag_values(run, "--cap-add").is_empty(), "{run:?}");
    assert_eq!(
        flag_values(run, "--security-opt"),
        ["systempaths=unconfined", "apparmor=unconfined"]
    );
    assert_eq!(flag_values(run, "--network"), ["bridge"]);
    assert_eq!(flag_values(run, "--pids-limit"), ["32768"]);
    assert_eq!(flag_values(run, "--cpus"), ["6"]);
    assert_eq!(flag_values(run, "--memory"), ["9g"]);
    for refused in [
        "--privileged",
        "--systemd=true",
        "--pid",
        "--userns",
        "--device",
    ] {
        assert!(!run.iter().any(|a| a == refused), "{refused}: {run:?}");
    }
    assert!(
        !run.iter()
            .any(|a| a.contains("docker.sock") || a == "host" || a.contains("unmask")),
        "{run:?}"
    );
    assert_eq!(
        run.last().unwrap(),
        IMAGE_ID,
        "the container runs the ID the lookup resolved"
    );
}

const SITE: [&str; 4] = [
    "--security-opt",
    "seccomp=/etc/spira/fixture seccomp.json",
    "--cap-add",
    "SYS_ADMIN",
];

#[test_id(t3m6qs2)]
#[test]
fn up_under_a_site_value_passes_its_words_as_written_in_place_of_the_builtin_options() {
    for docker in [true, false] {
        for network in [Network::Default, Network::Offline] {
            let f = if docker {
                docker_fake()
            } else {
                let f = Fake::new();
                booting(&f);
                f
            };
            let c = Conf {
                security: FixtureSecurity::Site(args(&SITE)),
                network,
                ..conf("h")
            };
            let rc =
                Driver { host: &f, conf: &c }.cmd_up(&args(&["--name", "n1", "--checkout", "wt"]));
            assert_eq!(rc, 0, "{}", f.errs());
            let run = &f.calls_with("run")[0];
            assert!(run.windows(4).any(|w| w == args(&SITE)), "{run:?}");
            assert_eq!(flag_values(run, "--cap-add"), ["SYS_ADMIN"]);
            assert_eq!(
                flag_values(run, "--security-opt"),
                ["seccomp=/etc/spira/fixture seccomp.json"]
            );
            let offline = flag_values(run, "--network") == ["none"];
            assert_eq!(offline, network == Network::Offline, "{run:?}");
        }
    }
}

#[test_id(t78yobe)]
#[test]
fn up_starts_the_users_session_itself_only_where_logind_refuses_to_keep_it() {
    let start = ["exec", "n1", "systemctl", "start", "user@1001.service"];
    let f = docker_fake();
    assert_eq!(docker_up(&f, &[]), 0);
    assert!(!f.called(&start));
    let g = docker_fake();
    g.when(&["exec", "n1", "loginctl", "enable-linger"], 1, "");
    assert_eq!(docker_up(&g, &[]), 0);
    assert!(g.called(&start));
}

#[test_id(tkm25yu)]
#[test]
fn up_on_docker_succeeds_only_once_init_and_the_users_session_are_active() {
    let f = docker_fake();
    assert_eq!(docker_up(&f, &[]), 0);
    assert!(f.called(&["exec", "n1", "systemctl", "is-active", "basic.target"]));
    assert!(f.called(&["exec", "n1", "systemctl", "is-active", "user@1001.service"]));
    let g = docker_fake();
    g.when(
        &["exec", "n1", "systemctl", "is-active", "basic.target"],
        3,
        "",
    );
    assert_eq!(
        docker_up(&g, &[]),
        1,
        "init that never comes up is a failed up"
    );
}

#[test_id(t8qt54h)]
#[test]
fn every_fixture_verb_on_docker_uses_docker_shaped_calls_and_none_of_podmans() {
    let f = docker_fake();
    let c = conf("h");
    let d = Driver { host: &f, conf: &c };
    assert_eq!(d.cmd_image(), 0);
    assert_eq!(docker_up(&f, &[]), 0);
    assert_eq!(d.cmd_exec(&args(&["--name", "n1", "true"])), 0);
    assert_eq!(d.cmd_probe(&args(&["--name", "n1"])), 0);
    f.when(&["container", "inspect"], 1, "");
    assert_eq!(down(&f, &["--name", "n1", "--no-grace"]), 0);
    for call in f.calls.borrow().iter() {
        let podmans = matches!(
            call.first().map(String::as_str),
            Some("image") | Some("container")
        ) && call.get(1).map(String::as_str) == Some("exists");
        assert!(!podmans, "{call:?}");
        assert!(
            !call
                .iter()
                .any(|a| a == "--systemd=true" || a.starts_with("unmask=")),
            "{call:?}"
        );
    }
    assert!(f.called(&["rm", "-f", "n1"]), "docker rm has no -t");
    assert!(f
        .calls_with("rm")
        .iter()
        .all(|c| !c.contains(&"-t".to_string())));
    let exec = f.replaced.borrow().clone().unwrap();
    assert_eq!(exec[0], "exec");
}

#[test_id(tyhyse4)]
#[test]
fn up_on_docker_records_the_backend_endpoint_daemon_and_image_at_the_check_and_at_the_start() {
    let f = docker_fake();
    assert_eq!(docker_up(&f, &[]), 0);
    let text =
        String::from_utf8(f.read(Path::new("tmp/n1.container-backend.json")).unwrap()).unwrap();
    let rows: Vec<serde_json::Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let stages: Vec<&str> = rows.iter().map(|r| r["stage"].as_str().unwrap()).collect();
    assert_eq!(stages, ["check", "up"]);
    for r in &rows {
        assert_eq!(r["backend"], "docker");
        assert_eq!(r["endpoint"], DOCKER_ENDPOINT);
        assert_eq!(r["daemon_id"], identity("store"));
        assert_eq!(r["image_id"], IMAGE_ID);
    }
    assert_eq!(down(&f, &["--name", "n1"]), 0);
    assert!(
        !f.is_file(Path::new("tmp/n1.container-backend.json")),
        "down removes the record"
    );
}

#[test_id(tvheg9e)]
#[test]
fn up_on_docker_starts_a_daemon_that_answers_a_new_id_on_every_info_call() {
    let f = docker_fake();
    info_by_call(&f, |_| "store");
    assert_eq!(docker_up(&f, &[]), 0, "{}", f.errs());
    let text =
        String::from_utf8(f.read(Path::new("tmp/n1.container-backend.json")).unwrap()).unwrap();
    let up: serde_json::Value = serde_json::from_str(text.lines().last().unwrap()).unwrap();
    assert_eq!(up["stage"], "up");
    assert_eq!(up["daemon_id"], identity("store"));
}

#[test_id(tow47ma)]
#[test]
fn up_on_docker_refuses_when_another_daemon_answers_at_the_start() {
    let f = docker_fake();
    info_by_call(&f, |n| if n == 0 { "store" } else { "other-store" });
    assert_eq!(docker_up(&f, &[]), 1);
    let want = format!(
        "the docker daemon is {}, not {} the check found",
        identity("other-store"),
        identity("store")
    );
    assert!(f.errs().contains(&want), "{}", f.errs());
    assert!(f.called(&["rm", "-f", "n1"]));
}

#[test_id(tv04f1w)]
#[test]
fn up_on_docker_refuses_a_daemon_that_does_not_say_which_it_is() {
    let f = docker_fake();
    info_by_call(&f, |_| "");
    assert_eq!(docker_up(&f, &[]), 1);
    assert!(
        f.errs()
            .contains("does not report its Name and DockerRootDir"),
        "{}",
        f.errs()
    );
    assert!(f.calls_with("run").is_empty());
}

#[test_id(t10nxfw)]
#[test]
fn up_on_docker_refuses_a_container_that_holds_another_image_than_the_lookup_resolved() {
    let f = docker_fake();
    f.when(&["container", "inspect", "--format"], 0, "sha256:other\n");
    assert_eq!(docker_up(&f, &[]), 1);
    assert!(
        f.errs().contains("not sha256:0a1b2c the check found"),
        "{}",
        f.errs()
    );
    assert!(f.called(&["rm", "-f", "n1"]));
    assert!(!f.is_file(Path::new("tmp/n1.container-backend.json")));
}

#[test_id(tf09fma)]
#[test]
fn up_on_docker_refuses_when_the_daemons_mode_is_unknown_or_not_rootless() {
    for (rc, out, why) in [
        (1, "", "cannot tell whether the docker daemon is rootless"),
        (
            0,
            "[name=seccomp,profile=builtin]\n",
            "the docker daemon is not rootless",
        ),
    ] {
        let f = docker_fake();
        f.when(&["info", "--format", "{{.SecurityOptions}}"], rc, out);
        assert_eq!(docker_up(&f, &[]), 1);
        assert!(f.errs().contains(why), "{}", f.errs());
        assert!(f.calls_with("run").is_empty());
    }
}

#[test_id(tiwhc7m)]
#[test]
fn up_no_build_on_docker_with_an_absent_image_is_image_not_ready_and_builds_nothing() {
    let f = docker_fake();
    f.when(&["image", "inspect"], 1, "");
    assert_eq!(docker_up(&f, &["--no-build"]), RC_IMAGE_NOT_READY);
    assert!(f.calls_with("build").is_empty() && f.calls_with("run").is_empty());
}

#[test_id(tjgdizm)]
#[test]
fn a_live_foreign_owner_blocks_down_on_docker() {
    let f = docker_fake();
    f.procs.borrow_mut().insert(900, 1);
    f.file("tmp/c.owner", "900\n");
    assert_eq!(down(&f, &["--name", "c"]), 1);
    assert!(f.calls_with("stop").is_empty() && f.calls_with("rm").is_empty());
    assert!(f.is_file(Path::new("tmp/c.owner")));
}

#[test_id(t799q56)]
#[test]
fn running_lists_the_names_the_backend_reports_and_fails_when_it_cannot() {
    let f = docker_fake();
    f.when(&["ps", "--format"], 0, "a\n\nb\n");
    let c = conf("h");
    assert_eq!(Driver { host: &f, conf: &c }.cmd_running(), 0);
    assert_eq!(*f.out.borrow(), ["a", "b"]);
    let g = docker_fake();
    g.when(&["ps", "--format"], 1, "");
    assert_eq!(Driver { host: &g, conf: &c }.cmd_running(), 1);
    assert!(g.out.borrow().is_empty());
}

#[test_id(tmbp498)]
#[test]
fn the_real_host_on_docker_runs_the_docker_client_on_the_declared_endpoint() {
    let root = testkit::TempDir::new("docker-real-host");
    let host = RealHost {
        scratch_root: root.path().to_path_buf(),
        backend: Backend::Docker {
            endpoint: DOCKER_ENDPOINT.into(),
        },
    };
    let c = host.engine_command(&args(&["ps"])).unwrap();
    assert_eq!(c.get_program(), "docker");
    let a: Vec<_> = c
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert_eq!(a, ["-H", DOCKER_ENDPOINT, "ps"]);
}

fn docker_store(f: &Fake) {
    let image = |id: &str, tag: &str, size: u64, created: &str| {
        format!("{{\"Id\":\"{id}\",\"RepoTags\":[\"localhost/spira-testenv:{tag}\"],\"Size\":{size},\"Created\":\"{created}\"}}")
    };
    f.when(&["ps", "-a", "-q", "--no-trunc"], 0, "");
    f.when(
        &[
            "image",
            "ls",
            "-q",
            "--no-trunc",
            "--filter",
            "reference=localhost/spira-testenv",
        ],
        0,
        "sha256:new\nsha256:old\nsha256:older\n",
    );
    f.when(
        &[
            "image",
            "ls",
            "-q",
            "--no-trunc",
            "--filter",
            "dangling=true",
        ],
        0,
        "",
    );
    f.when(
        &["image", "inspect", "sha256:new"],
        0,
        &format!(
            "[{},{},{}]",
            image("sha256:new", "n", 1, "2026-12-10T00:00:30Z"),
            image("sha256:old", "p", 1, "2026-12-09T00:00:00Z"),
            image("sha256:older", "q", 1, "2026-12-01T00:00:00Z"),
        ),
    );
}

#[test_id(ttgoufq)]
#[test]
fn a_prune_on_docker_lists_by_the_harnesss_reference_and_removes_the_oldest_superseded_image_only()
{
    let f = docker_fake();
    docker_store(&f);
    let c = conf("h");
    Driver { host: &f, conf: &c }.with_store(|st| {
        st.prune_images("localhost/spira-testenv:n", &Landing::Unregistered, None)
    });
    assert_eq!(
        f.calls_with("rmi"),
        [args(&["rmi", "localhost/spira-testenv:q"])],
        "{:?}",
        f.calls.borrow()
    );
    assert!(
        f.calls_with("image")
            .iter()
            .all(|c| c[1] != "ls" || c.contains(&"--filter".to_string())),
        "no image is listed without a harness filter"
    );
}

#[test_id(tmgafxb)]
#[test]
fn a_volume_sweep_on_docker_removes_only_unit_target_volumes() {
    let f = docker_fake();
    let unit = format!("{UNIT_TARGET_VOLUME}-a");
    f.when(
        &["volume", "ls", "-q"],
        0,
        &format!("{unit}\nsomeone-elses\n"),
    );
    f.when(
        &["volume", "inspect"],
        0,
        &format!("[{{\"Name\":\"{unit}\",\"Mountpoint\":\"v/a\"}},{{\"Name\":\"someone-elses\",\"Mountpoint\":\"v/o\"}}]"),
    );
    f.when(&["ps", "-a", "--filter"], 0, "");
    let c = conf("h");
    let freed = Driver { host: &f, conf: &c }
        .with_store(|st| st.sweep_target_volumes_with(5, &|_| None, &|_| (10, 0)));
    assert_eq!(freed, 10);
    assert_eq!(
        f.calls_with("volume")
            .iter()
            .filter(|c| c[1] == "rm")
            .collect::<Vec<_>>()
            .len(),
        1
    );
    assert!(f.called(&["volume", "rm", &unit]));
}

// ---- what a killed build left ------------------------------------------------------------

const CONTAINERS: &str = "g/overlay-containers";

/// A working container as the store records it, marked with `mounts`.
fn working_container(f: &Fake, id: &str, mounts: Option<&str>) {
    let mark = mounts.map_or(String::new(), |m| {
        format!(",\"defaultMountsFilePath\":\"{m}\"")
    });
    f.file(
        &format!("{CONTAINERS}/{id}/userdata/buildah.json"),
        &format!("{{\"container-name\":\"golang-working-container-1\"{mark}}}"),
    );
}

fn cold_host(containers: &str) -> Fake {
    let f = Fake::new();
    harness(&f, "h");
    f.when(&["image", "exists"], 1, "");
    f.when(&["info", "--format"], 0, &format!("{CONTAINERS}\n"));
    f.when(&["ps", "-a", "--external"], 0, containers);
    f
}

/// A stage as a build leaves it, with its lock; `live` = a process still holds it.
fn staged(f: &Fake, name: &str, live: bool) {
    let lock = PathBuf::from(format!("s/{name}/{STAGE_LOCK}"));
    f.file(&format!("s/{name}/context/x"), "");
    f.file(&lock.display().to_string(), "");
    if live {
        f.held.borrow_mut().insert(lock);
    }
}

fn mark_of(stage: &str) -> String {
    format!("s/{stage}/{STAGE_MARK}")
}

fn removed_containers(f: &Fake) -> Vec<String> {
    f.calls_with("rm")
        .iter()
        .filter_map(|c| c.last().cloned())
        .collect()
}

#[test_id(tnpyo9c)]
#[test]
fn a_cold_build_first_removes_what_a_dead_build_left_and_keeps_a_live_builds() {
    let f = cold_host("deadc\nlivec\ngonec\n");
    // Pid 900 has been reused by a live process: the free lock still says the build is dead.
    f.procs.borrow_mut().insert(900, 1);
    staged(&f, "image-build-900-1", false);
    staged(&f, "image-build-901-2", true);
    f.file("s/image-build-902-3/context/x", "");
    f.file("s/image-build-400-4/context/x", "");
    working_container(&f, "deadc", Some(&mark_of("image-build-900-1")));
    working_container(&f, "livec", Some(&mark_of("image-build-901-2")));
    working_container(&f, "gonec", Some(&mark_of("image-build-903-5")));
    let c = conf("h");
    assert_eq!(Driver { host: &f, conf: &c }.cmd_image(), 0);

    assert_eq!(removed_containers(&f), ["deadc", "gonec"]);
    let calls = f.calls.borrow();
    let at = |want: &str| {
        calls
            .iter()
            .position(|c| c[0] == want)
            .unwrap_or_else(|| panic!("no {want}: {calls:?}"))
    };
    assert!(at("rm") < at("build"), "{calls:?}");
    let left = f.files_at_build.borrow();
    let has = |d: &str| left.iter().any(|p| p.starts_with(format!("s/{d}")));
    assert!(!has("image-build-900-1"), "{left:?}");
    assert!(!has("image-build-902-3"), "no lock, pid gone: {left:?}");
    assert!(has("image-build-901-2"), "its lock is held: {left:?}");
    assert!(has("image-build-400-4"), "no lock, pid live: {left:?}");
    let errs = f.errs();
    for said in [
        "reclaimed working container deadc",
        "reclaimed working container gonec",
        "reclaimed s/image-build-900-1",
        "reclaimed s/image-build-902-3",
    ] {
        assert!(errs.contains(said), "{said}: {errs}");
    }

    // The new build leaves the same records behind for the next one to read.
    assert!(f
        .held_at_build
        .borrow()
        .contains(Path::new(&format!("{STAGE}/{STAGE_LOCK}"))));
    let build = &f.calls_with("build")[0];
    let i = build
        .iter()
        .position(|a| a == "--default-mounts-file")
        .unwrap_or_else(|| panic!("{build:?}"));
    assert_eq!(build[i + 1], mark_of("image-build-500-0"));
}

#[test_id(t9notvu)]
#[test]
fn a_container_this_build_did_not_make_is_never_removed() {
    let f = cold_host("unmarked\nnorecord\nelsewhere\nhostmounts\nnotastage\n");
    working_container(&f, "unmarked", None);
    working_container(
        &f,
        "elsewhere",
        Some(&format!("other/image-build-900-1/{STAGE_MARK}")),
    );
    working_container(&f, "hostmounts", Some("s/image-build-900-1/mounts.conf"));
    working_container(&f, "notastage", Some(&mark_of("image-build-keep")));
    f.file("s/image-build-keep/x", "");
    f.file("s/podman-tmp/x", "");
    let c = conf("h");
    assert_eq!(Driver { host: &f, conf: &c }.cmd_image(), 0);
    assert_eq!(removed_containers(&f), Vec::<String>::new());
    let left = f.files_at_build.borrow();
    assert!(
        left.contains(&PathBuf::from("s/image-build-keep/x")),
        "{left:?}"
    );
    assert!(left.contains(&PathBuf::from("s/podman-tmp/x")), "{left:?}");
    assert!(!f.errs().contains("reclaimed"), "{}", f.errs());
}

#[test_id(tvyqiwo)]
#[test]
fn a_container_that_will_not_go_keeps_its_stage_for_the_next_build() {
    let f = cold_host("stuck\ngonec\n");
    f.when(&["rm", "-f", "stuck"], 1, "");
    for (id, stage) in [
        ("stuck", "image-build-900-1"),
        ("gonec", "image-build-901-2"),
    ] {
        staged(&f, stage, false);
        working_container(&f, id, Some(&mark_of(stage)));
    }
    let c = conf("h");
    assert_eq!(Driver { host: &f, conf: &c }.cmd_image(), 0);
    let left = f.files_at_build.borrow();
    let has = |d: &str| left.iter().any(|p| p.starts_with(format!("s/{d}")));
    assert!(has("image-build-900-1"), "{left:?}");
    assert!(!has("image-build-901-2"), "{left:?}");
    assert!(f
        .errs()
        .contains("could not remove working container stuck"));
}

#[test_id(t1ojeda)]
#[test]
fn no_stage_is_removed_while_its_containers_cannot_be_listed() {
    let f = cold_host("");
    f.when(&["ps", "-a", "--external"], 125, "");
    staged(&f, "image-build-900-1", false);
    let c = conf("h");
    assert_eq!(Driver { host: &f, conf: &c }.cmd_image(), 0);
    let left = f.files_at_build.borrow();
    assert!(left.iter().any(|p| p.starts_with("s/image-build-900-1")));
    assert!(f.errs().contains("cannot list working containers"));
}

#[test_id(tud5blt)]
#[test]
fn a_build_that_ends_red_leaves_no_working_container_and_no_stage() {
    let f = cold_host("own\nlivec\n");
    staged(&f, "image-build-901-2", true);
    working_container(&f, "own", Some(&mark_of("image-build-500-0")));
    working_container(&f, "livec", Some(&mark_of("image-build-901-2")));
    f.build_rc.set(1);
    let c = conf("h");
    assert_eq!(Driver { host: &f, conf: &c }.cmd_image(), 1);

    assert_eq!(removed_containers(&f), ["own"]);
    assert!(f.called(&["rm", "-f", "own"]));
    let calls = f.calls.borrow();
    let at = |want: &str| calls.iter().position(|c| c[0] == want);
    assert!(at("build") < at("rm"), "{calls:?}");
    assert_eq!(f.subdirs(Path::new("s")), ["image-build-901-2"]);
}

const CANDIDATE_REGISTRY: &str = "ghcr.io/org";

fn tagged(tag: &str) -> String {
    format!("localhost/spira-testenv:{tag}")
}

/// The store lists `rows` (tag, day created); the image id is `sha256:<tag>`.
fn script_store(f: &Fake, docker: bool, rows: &[(String, u32)]) {
    if docker {
        let ids: Vec<String> = rows.iter().map(|(t, _)| format!("sha256:{t}")).collect();
        let mut sorted = ids.clone();
        sorted.sort();
        let body: Vec<String> = rows
            .iter()
            .map(|(t, d)| {
                format!("{{\"Id\":\"sha256:{t}\",\"RepoTags\":[\"{}\"],\"Size\":1,\"Created\":\"2026-12-{d:02}T00:00:00Z\"}}", tagged(t))
            })
            .collect();
        f.when(&["image", "inspect"], 1, "");
        f.when(&["ps", "-a", "-q", "--no-trunc"], 0, "");
        f.when(
            &[
                "image",
                "ls",
                "-q",
                "--no-trunc",
                "--filter",
                "reference=localhost/spira-testenv",
            ],
            0,
            &format!("{}\n", ids.join("\n")),
        );
        f.when(
            &[
                "image",
                "ls",
                "-q",
                "--no-trunc",
                "--filter",
                "dangling=true",
            ],
            0,
            "",
        );
        let mut inspect = vec!["image", "inspect"];
        inspect.extend(sorted.iter().map(String::as_str));
        f.when(&inspect, 0, &format!("[{}]", body.join(",")));
    } else {
        let rows: Vec<(String, String, i64)> = rows
            .iter()
            .map(|(t, d)| (format!("sha256:{t}"), t.clone(), i64::from(*d) * 86400))
            .collect();
        let refs: Vec<(&str, &str, i64)> = rows
            .iter()
            .map(|(i, t, c)| (i.as_str(), t.as_str(), *c))
            .collect();
        f.when(&["image", "exists"], 1, "");
        store_with(f, &refs);
    }
}

fn rmi_names(f: &Fake) -> Vec<String> {
    f.calls
        .borrow()
        .iter()
        .filter(|c| c[0] == "rmi" || c[0] == "untag")
        .flat_map(|c| c[1..].to_vec())
        .collect()
}

/// Whether a removal call names the image tagged `tag`, by ref or by id.
fn removes(f: &Fake, tag: &str) -> bool {
    rmi_names(f)
        .iter()
        .any(|n| *n == tagged(tag) || *n == format!("sha256:{tag}"))
}

fn stage_two_candidates(docker: bool, registry: &str) {
    let f = if docker { docker_fake() } else { Fake::new() };
    harness(&f, "h");
    f.with_spira_config_sibling("build/target/release/testenv");
    let c = Conf {
        registry: registry.into(),
        ..conf("h")
    };
    let retain: Vec<String> = [
        "--retain",
        &tagged("active"),
        "--retain",
        &tagged("rollback"),
    ]
    .map(String::from)
    .into();
    let mut rows: Vec<(String, u32)> = [("active", 1), ("rollback", 2), ("c0", 5), ("c1", 6)]
        .map(|(t, d)| (t.to_string(), d))
        .into();
    let mut previous = "c1".to_string();
    let mut stale = vec!["c0".to_string()];
    for (n, day) in [(1, 7), (2, 8)] {
        f.file(
            "h/spira/testenv/Containerfile",
            &format!("FROM ubuntu:24.04\nRUN echo {n}\n"),
        );
        let tag = tag_of(&f, &c).unwrap();
        rows.push((tag.clone(), day));
        script_store(&f, docker, &rows);
        f.calls.borrow_mut().clear();
        let mut argv = args(&["image", "--tree", "h", "--keep-log", "kept/p.log"]);
        argv.extend(retain.clone());
        assert_eq!(
            Driver { host: &f, conf: &c }.dispatch(&argv),
            0,
            "{:?}",
            f.errs()
        );
        assert_eq!(registry.is_empty(), !f.calls_with("build").is_empty());
        for pinned in ["active", "rollback", previous.as_str(), tag.as_str()] {
            assert!(
                !removes(&f, pinned),
                "{pinned} stays: {:?}",
                f.calls.borrow()
            );
        }
        for pin in ["active", "rollback"] {
            assert!(
                f.errs().contains(&format!("kept {}", tagged(pin)))
                    && f.errs().contains("— retained"),
                "{}",
                f.errs()
            );
        }
        for gone in &stale {
            assert!(
                removes(&f, gone.as_str()),
                "{gone} goes: {:?}",
                f.calls.borrow()
            );
        }
        rows.retain(|(t, _)| !stale.contains(t));
        stale = vec![std::mem::replace(&mut previous, tag)];
    }
}

#[test_id(tf5awf6)]
#[test]
fn staging_candidates_on_docker_by_build_keeps_the_retained_pins() {
    stage_two_candidates(true, "");
}

#[test_id(ticzurr)]
#[test]
fn staging_candidates_on_docker_by_pull_keeps_the_retained_pins() {
    stage_two_candidates(true, CANDIDATE_REGISTRY);
}

#[test_id(tp53adk)]
#[test]
fn staging_candidates_on_podman_by_build_keeps_the_retained_pins() {
    stage_two_candidates(false, "");
}

#[test_id(t541g13)]
#[test]
fn a_retained_ref_the_store_lacks_removes_no_tagged_image_and_is_logged() {
    let f = Fake::new();
    harness(&f, "h");
    f.with_spira_config_sibling("build/target/release/testenv");
    let c = conf("h");
    let tag = tag_of(&f, &c).unwrap();
    script_store(
        &f,
        false,
        &[("old".into(), 1), ("older".into(), 2), (tag, 7)],
    );
    let argv = args(&["image", "--tree", "h", "--retain", &tagged("missing")]);
    assert_eq!(Driver { host: &f, conf: &c }.dispatch(&argv), 0);
    assert!(rmi_names(&f).is_empty(), "{:?}", f.calls.borrow());
    assert!(f.errs().contains(&tagged("missing")), "{}", f.errs());
}

#[test_id(tpg5kr4)]
#[test]
fn bare_image_acquires_the_home_trees_image() {
    let f = Fake::new();
    harness(&f, "h");
    f.with_spira_config_sibling("build/target/release/testenv");
    let c = conf("h");
    let tag = tag_of(&f, &c).unwrap();
    script_store(&f, false, &[("old".into(), 1), (tag.clone(), 7)]);
    assert_eq!(Driver { host: &f, conf: &c }.dispatch(&args(&["image"])), 0);
    assert!(!f.calls_with("build").is_empty());
    assert!(
        f.out.borrow().contains(&tagged(&tag)),
        "{:?}",
        f.out.borrow()
    );
}

#[test_id(tgqmnjj)]
#[test]
fn a_malformed_retain_is_usage() {
    for bad in [
        &["image", "--tree", "t", "--retain"][..],
        &["image", "--tree", "t", "--retain", ""],
        &["image", "--retain", "r"],
        &["tag", "--tree", "t", "--retain", "r"],
    ] {
        let f = Fake::new();
        harness(&f, "h");
        let c = conf("h");
        assert_eq!(
            Driver { host: &f, conf: &c }.dispatch(&args(bad)),
            1,
            "{bad:?}"
        );
        assert!(f.calls_with("build").is_empty());
    }
}
