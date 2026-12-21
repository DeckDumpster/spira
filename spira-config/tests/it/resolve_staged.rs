//! A resolve of the production config by a tree other than the active release reads that tree's
//! staged config; the active release's own resolve of it is the production failure it always was.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use testkit::otlp::Sink;
use testkit::TempDir;

const POINT: &str = "spira_config_resolve_failures";
const KEY: &str = "SPIRA_STAGED_PROBE_SEC";
const VALUE: &str = "4242";

fn repo() -> PathBuf {
    spira_config::resolve::checkout_root_for_process().unwrap()
}

fn home() -> PathBuf {
    spira_config::resolve::locate_home_for_process().unwrap()
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().flatten() {
        std::fs::copy(e.path(), to.join(e.file_name())).unwrap();
    }
}

struct World {
    dir: TempDir,
    production: String,
}

impl World {
    fn new(tag: &str) -> World {
        let dir = TempDir::new(tag);
        let root = dir.path();
        let units = root.join("xdg/systemd/user");
        std::fs::create_dir_all(&units).unwrap();
        let production = root.join("prod.toml");
        std::fs::copy(repo().join("spira/testlib/complete.toml"), &production).unwrap();
        std::fs::write(
            units.join("spira-runtime-prod.service"),
            format!(
                "[Service]\nEnvironment=SPIRA_TOML={}\nExecStart=rel/bin/spira-runtime serve\n",
                production.display()
            ),
        )
        .unwrap();
        std::fs::create_dir_all(root.join("tmp")).unwrap();
        World {
            production: production.display().to_string(),
            dir,
        }
    }

    /// A tree whose `conf.d` declares the probe key, with `delta` as its config delta.
    fn tree(&self, name: &str, delta: &str) -> PathBuf {
        let tree = self.dir.path().join(name);
        for dir in ["conf.d", "conf.toml.d"] {
            copy_dir(&home().join(dir), &tree.join("spira").join(dir));
        }
        std::fs::write(
            tree.join("spira/conf.d").join(KEY),
            "TYPE=u32\nGROUP=queue\nDOC=probe\nSCHEMA=probe\nDEFAULT<<'SPIRA_CONF_DEFAULT_EOF'\n    : \"${SPIRA_STAGED_PROBE_SEC:=1}\"\nSPIRA_CONF_DEFAULT_EOF\n",
        )
        .unwrap();
        std::fs::create_dir_all(tree.join("spira/config-delta.d")).unwrap();
        std::fs::write(tree.join("spira/config-delta.d/probe.toml"), delta).unwrap();
        tree
    }

    fn active_release(&self) -> PathBuf {
        let rel = self.dir.path().join("active");
        std::fs::create_dir_all(rel.join("bin")).unwrap();
        std::os::unix::fs::symlink(testkit::bin_exe("release"), rel.join("bin/release")).unwrap();
        rel
    }

    fn release_that(&self, script: &str) -> PathBuf {
        let rel = self.dir.path().join("active");
        std::fs::create_dir_all(rel.join("bin")).unwrap();
        testkit::write_exe(rel.join("bin/release"), script);
        rel
    }

    fn resolve(&self, sink: &Sink, release: &Path, tree: &Path) -> (Option<i32>, String, String) {
        self.resolve_with(sink, release, tree, &tree.join("spira/conf.d"))
    }

    fn resolve_with(
        &self,
        sink: &Sink,
        release: &Path,
        tree: &Path,
        conf_d: &Path,
    ) -> (Option<i32>, String, String) {
        self.run_resolve(sink, Some(release), tree, conf_d)
    }

    fn run_resolve(
        &self,
        sink: &Sink,
        release: Option<&Path>,
        tree: &Path,
        conf_d: &Path,
    ) -> (Option<i32>, String, String) {
        let root = self.dir.path();
        let mut command = Command::new(testkit::bin_exe("spira-config"));
        command.env_clear();
        if let Some(release) = release {
            command.env("SPIRA_RELEASE", release);
        }
        let out = command
            .args(["resolve", "--sh-all", "--conf-d"])
            .arg(conf_d)
            .arg(&self.production)
            .env("XDG_CONFIG_HOME", root.join("xdg"))
            .env("HOME", root)
            .env("TMPDIR", root.join("tmp"))
            .env("SPIRA_HOME", tree.join("spira"))
            .env("SPIRA_REPO", repo())
            .env("SPIRA_WORK_BEAD_ID", "sp-testbead")
            .env("SPIRA_METRICS_ENDPOINT", &sink.addr)
            .env(spira_otel::metrics::process::DEADLINE_ENV, "30000")
            .output()
            .unwrap();
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }
}

fn pushed(sink: &Sink) -> String {
    sink.expect(&["spira_component_invocations"], Duration::from_secs(30))
}

#[test_id(tx02qt5)]
#[test]
fn a_tree_resolving_a_key_its_own_delta_adds_reads_its_staged_config_and_counts_nothing() {
    let w = World::new("staged-resolves");
    let tree = w.tree("tree", &format!("[spira]\nstaged_probe_sec = {VALUE}\n"));
    let sink = Sink::start();
    let (code, stdout, stderr) = w.resolve(&sink, &w.active_release(), &tree);
    assert_eq!(code, Some(0), "{stderr}");
    assert!(
        stdout.contains(&format!("{KEY}={VALUE}")) || stdout.contains(&format!("{KEY}='{VALUE}'")),
        "{stdout}"
    );
    assert!(!pushed(&sink).contains(POINT));
}

#[test_id(twc68ax)]
#[test]
fn a_tree_whose_delta_does_not_apply_fails_with_the_stage_error_and_never_reads_the_unstaged_config(
) {
    let w = World::new("staged-refuses");
    let tree = w.tree("tree", "[spira\nstaged_probe_sec = 1\n");
    let sink = Sink::start();
    let (code, stdout, stderr) = w.resolve(&sink, &w.active_release(), &tree);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(stdout.is_empty(), "{stdout}");
    assert!(stderr.contains("config-delta"), "{stderr}");
    assert!(!stderr.contains("is not declared"), "{stderr}");
    let text = sink.expect(&[POINT], Duration::from_secs(30));
    assert_eq!(text.matches(POINT).count(), 1);
}

#[test_id(twqegxh)]
#[test]
fn the_active_release_resolving_the_production_config_without_a_key_it_declares_is_counted() {
    let w = World::new("staged-active");
    let active = w.tree("active", &format!("[spira]\nstaged_probe_sec = {VALUE}\n"));
    std::fs::create_dir_all(active.join("bin")).unwrap();
    std::os::unix::fs::symlink(testkit::bin_exe("release"), active.join("bin/release")).unwrap();
    let sink = Sink::start();
    let (code, _, stderr) = w.resolve(&sink, &active, &active);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(stderr.contains("is not declared"), "{stderr}");
    let text = sink.expect(&[POINT], Duration::from_secs(30));
    assert_eq!(text.matches(POINT).count(), 1);
    assert!(text.contains(&w.production), "{text:?}");
    assert!(text.contains("sp-testbead"), "{text:?}");
}

#[test_id(tewlrl6)]
#[test]
fn a_registry_override_that_is_not_a_trees_conf_d_resolves_unstaged_and_is_counted() {
    let w = World::new("staged-bare");
    let tree = w.tree("tree", &format!("[spira]\nstaged_probe_sec = {VALUE}\n"));
    let bare = w.dir.path().join("bare/conf.d");
    copy_dir(&tree.join("spira/conf.d"), &bare);
    let sink = Sink::start();
    let (code, _, stderr) = w.resolve_with(&sink, &w.active_release(), &tree, &bare);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(stderr.contains("is not declared"), "{stderr}");
    let text = sink.expect(&[POINT], Duration::from_secs(30));
    assert_eq!(text.matches(POINT).count(), 1);
}

/// Production's `current` names `older`; the tree under test is `SPIRA_RELEASE`, as it is
/// while a release is verified and activated.
fn with_older_current(w: &World) -> PathBuf {
    let releases = w.dir.path().join("releases");
    let older = releases.join("older");
    std::fs::create_dir_all(older.join("bin")).unwrap();
    std::os::unix::fs::symlink(testkit::bin_exe("release"), older.join("bin/release")).unwrap();
    std::os::unix::fs::symlink(&older, releases.join("current")).unwrap();
    let text = std::fs::read_to_string(&w.production).unwrap();
    let text = text
        .lines()
        .map(|l| {
            if l.starts_with("releases = ") {
                format!("releases = {:?}", releases.display().to_string())
            } else {
                l.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(&w.production, text + "\n").unwrap();
    older
}

#[test_id(t7k5j01)]
#[test]
fn the_new_release_resolving_before_its_delta_is_written_reads_the_staged_config_and_counts_nothing(
) {
    let w = World::new("staged-new-release");
    let older = with_older_current(&w);
    let new = w.tree("new", &format!("[spira]\nstaged_probe_sec = {VALUE}\n"));
    std::fs::create_dir_all(new.join("bin")).unwrap();
    std::os::unix::fs::symlink(testkit::bin_exe("release"), new.join("bin/release")).unwrap();
    assert_ne!(older, new);
    let sink = Sink::start();
    let (code, stdout, stderr) = w.resolve(&sink, &new, &new);
    assert_eq!(code, Some(0), "{stderr}");
    assert!(
        stdout.contains(&format!("{KEY}={VALUE}")) || stdout.contains(&format!("{KEY}='{VALUE}'")),
        "{stdout}"
    );
    assert!(!pushed(&sink).contains(POINT));
}

#[test_id(t7k5j02)]
#[test]
fn the_new_release_whose_delta_does_not_apply_fails_with_the_stage_error_not_the_unstaged_config() {
    let w = World::new("staged-new-refuses");
    with_older_current(&w);
    let new = w.tree("new", "[spira\nstaged_probe_sec = 1\n");
    std::fs::create_dir_all(new.join("bin")).unwrap();
    std::os::unix::fs::symlink(testkit::bin_exe("release"), new.join("bin/release")).unwrap();
    let sink = Sink::start();
    let (code, stdout, stderr) = w.resolve(&sink, &new, &new);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(stdout.is_empty(), "{stdout}");
    assert!(stderr.contains("config-delta"), "{stderr}");
    assert!(!stderr.contains("is not declared"), "{stderr}");
}

#[test_id(t7k5j03)]
#[test]
fn the_release_current_names_resolving_without_a_key_it_declares_is_counted() {
    let w = World::new("staged-current-counted");
    let older = with_older_current(&w);
    for dir in ["conf.d", "conf.toml.d"] {
        copy_dir(&home().join(dir), &older.join("spira").join(dir));
    }
    std::fs::write(
        older.join("spira/conf.d").join(KEY),
        std::fs::read_to_string(w.tree("scratch", "").join("spira/conf.d").join(KEY)).unwrap(),
    )
    .unwrap();
    let sink = Sink::start();
    let (code, _, stderr) = w.resolve(&sink, &older, &older);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(stderr.contains("is not declared"), "{stderr}");
    let text = sink.expect(&[POINT], Duration::from_secs(30));
    assert_eq!(text.matches(POINT).count(), 1);
}

#[test_id(t7k5j05)]
#[test]
fn a_superseded_release_whose_delta_is_already_written_resolves_the_production_config_as_it_stands()
{
    let w = World::new("staged-superseded");
    with_older_current(&w);
    let old = w.tree("old", &format!("[spira]\nstaged_probe_sec = {VALUE}\n"));
    std::fs::create_dir_all(old.join("bin")).unwrap();
    std::os::unix::fs::symlink(testkit::bin_exe("release"), old.join("bin/release")).unwrap();
    let text = std::fs::read_to_string(&w.production).unwrap();
    std::fs::write(
        &w.production,
        text.replacen(
            "[spira]\n",
            &format!("[spira]\nstaged_probe_sec = {VALUE}\n"),
            1,
        ),
    )
    .unwrap();
    let sink = Sink::start();
    let (code, stdout, stderr) = w.resolve(&sink, &old, &old);
    assert_eq!(code, Some(0), "{stderr}");
    assert!(stdout.contains(VALUE), "{stdout}");
    assert!(!pushed(&sink).contains(POINT));
}

#[test_id(tr0k18l)]
#[test]
fn a_tree_with_a_directory_the_stage_cannot_enter_resolves_because_the_stage_does_not_walk_the_tree(
) {
    use std::os::unix::fs::PermissionsExt;
    let w = World::new("staged-no-walk");
    let tree = w.tree("tree", &format!("[spira]\nstaged_probe_sec = {VALUE}\n"));
    let sealed = tree.join("sealed");
    std::fs::create_dir_all(&sealed).unwrap();
    let open = std::fs::metadata(&sealed).unwrap().permissions();
    std::fs::set_permissions(&sealed, std::fs::Permissions::from_mode(0o000)).unwrap();
    assert!(
        std::fs::read_dir(&sealed).is_err(),
        "the directory must be unreadable for this test to mean anything"
    );
    let sink = Sink::start();
    let (code, stdout, stderr) = w.resolve(&sink, &w.active_release(), &tree);
    std::fs::set_permissions(&sealed, open).unwrap();
    assert_eq!(code, Some(0), "{stderr}");
    assert!(
        stdout.contains(&format!("{KEY}={VALUE}")) || stdout.contains(&format!("{KEY}='{VALUE}'")),
        "{stdout}"
    );
    assert!(!pushed(&sink).contains(POINT));
}

#[test_id(txql18f)]
#[test]
fn a_stage_killed_at_the_deadline_without_a_word_is_counted_as_killed_at_the_deadline() {
    let w = World::new("staged-deadline");
    let tree = w.tree("tree", &format!("[spira]\nstaged_probe_sec = {VALUE}\n"));
    let release = w.release_that("#!/bin/sh\nexec sleep 600\n");
    let sink = Sink::start();
    let (code, stdout, stderr) = w.resolve(&sink, &release, &tree);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(stdout.is_empty(), "{stdout}");
    assert!(stderr.contains("killed at its 5s deadline"), "{stderr}");
    let text = sink.expect(&[POINT], Duration::from_secs(30));
    assert_eq!(text.matches(POINT).count(), 1);
    assert!(text.contains("killed at its 5s deadline"), "{text:?}");
}

#[test_id(tij7v0i)]
#[test]
fn a_stage_exiting_non_zero_without_a_word_is_counted_with_its_exit_code() {
    let w = World::new("staged-exit");
    let tree = w.tree("tree", &format!("[spira]\nstaged_probe_sec = {VALUE}\n"));
    let release = w.release_that("#!/bin/sh\nexit 3\n");
    let sink = Sink::start();
    let (code, stdout, stderr) = w.resolve(&sink, &release, &tree);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(stdout.is_empty(), "{stdout}");
    assert!(stderr.contains("exited 3 with no message"), "{stderr}");
    assert!(!stderr.contains("is not declared"), "{stderr}");
    let text = sink.expect(&[POINT], Duration::from_secs(30));
    assert_eq!(text.matches(POINT).count(), 1);
    assert!(text.contains("exited 3 with no message"), "{text:?}");
}

#[test_id(t7k5j06)]
#[test]
fn a_tree_resolving_with_no_release_in_its_environment_is_staged_against_the_release_current_names()
{
    let w = World::new("staged-unowned");
    with_older_current(&w);
    let tree = w.tree("tree", &format!("[spira]\nstaged_probe_sec = {VALUE}\n"));
    let sink = Sink::start();
    let (code, stdout, stderr) = w.run_resolve(&sink, None, &tree, &tree.join("spira/conf.d"));
    assert_eq!(code, Some(0), "{stderr}");
    assert!(stdout.contains(VALUE), "{stdout}");
    assert!(!pushed(&sink).contains(POINT));
}

#[test_id(ta114z1)]
#[test]
fn a_resolve_whose_home_lacks_a_key_the_conf_d_tree_declares_checks_against_the_conf_d_tree() {
    let w = World::new("staged-split-registry");
    let older = with_older_current(&w);
    for dir in ["conf.d", "conf.toml.d"] {
        copy_dir(&home().join(dir), &older.join("spira").join(dir));
    }
    let new = w.tree("new", &format!("[spira]\nstaged_probe_sec = {VALUE}\n"));
    std::fs::create_dir_all(new.join("bin")).unwrap();
    std::os::unix::fs::symlink(testkit::bin_exe("release"), new.join("bin/release")).unwrap();
    let text = std::fs::read_to_string(&w.production).unwrap();
    std::fs::write(
        &w.production,
        text.replacen(
            "[spira]\n",
            &format!("[spira]\nstaged_probe_sec = {VALUE}\n"),
            1,
        ),
    )
    .unwrap();
    let sink = Sink::start();
    let (code, stdout, stderr) =
        w.run_resolve(&sink, Some(&new), &older, &new.join("spira/conf.d"));
    assert_eq!(code, Some(0), "{stderr}");
    assert!(stdout.contains(VALUE), "{stdout}");
    assert!(!pushed(&sink).contains(POINT));
}

#[test_id(ta114z2)]
#[test]
fn a_failed_resolve_for_a_tree_that_is_not_current_is_counted_as_not_the_active_release() {
    let w = World::new("staged-split-label");
    let older = with_older_current(&w);
    for dir in ["conf.d", "conf.toml.d"] {
        copy_dir(&home().join(dir), &older.join("spira").join(dir));
    }
    let other = w.dir.path().join("other");
    for dir in ["conf.d", "conf.toml.d"] {
        copy_dir(&home().join(dir), &other.join("spira").join(dir));
    }
    std::fs::create_dir_all(other.join("bin")).unwrap();
    std::os::unix::fs::symlink(testkit::bin_exe("release"), other.join("bin/release")).unwrap();
    let text = std::fs::read_to_string(&w.production).unwrap();
    std::fs::write(
        &w.production,
        text.replacen(
            "[spira]\n",
            "[spira]\nstaged_probe_sec = \"not a number\"\n",
            1,
        ),
    )
    .unwrap();
    std::fs::write(
        other.join("spira/conf.d").join(KEY),
        std::fs::read_to_string(w.tree("scratch", "").join("spira/conf.d").join(KEY)).unwrap(),
    )
    .unwrap();
    let sink = Sink::start();
    let (code, _, stderr) = w.run_resolve(&sink, Some(&other), &older, &other.join("spira/conf.d"));
    assert_eq!(code, Some(1), "{stderr}");
    let text = sink.expect(&[POINT], Duration::from_secs(30));
    assert!(
        super::resolve_alarm::labelled(&text, "active_release", "false"),
        "{text:?}"
    );
}
