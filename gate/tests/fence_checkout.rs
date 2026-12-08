//! `gate fence-run`'s checkout of a tip, through the built binary against a real repository.

#[macro_use]
extern crate spira_test_id;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use testkit::{git, ChildGuard, TempDir};

struct Fixture {
    dir: TempDir,
    repo: PathBuf,
    tmp: PathBuf,
    tip: String,
}

fn fixture(tag: &str, steps: &str) -> Fixture {
    let dir = TempDir::new(tag);
    let (repo, tmp) = (dir.join("repo"), dir.join("tmp"));
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&tmp).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("gate.steps"), steps).unwrap();
    std::fs::write(repo.join(".gitattributes"), "slow filter=hold\n").unwrap();
    std::fs::write(repo.join("slow"), "x\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "base"]);
    let tip = git(&repo, &["rev-parse", "HEAD"]);
    Fixture {
        dir,
        repo,
        tmp,
        tip,
    }
}

fn fence_run(f: &Fixture, repo: &Path, tip: &str, base: &str) -> Command {
    let toml = spira_config::process::fixture_toml(&f.dir, &[]);
    let mut c = Command::new(testkit::bin_exe("gate"));
    c.args(["fence-run", "true", "--repo"])
        .arg(repo)
        .args(["--tip", tip, "--base", base])
        .env_clear()
        .env("PATH", system_paths::SYSTEM_PATH_MIN)
        .env("HOME", f.dir.path())
        .env("TMPDIR", &f.tmp)
        .env("SPIRA_TOML", toml)
        .env(
            spira_config::RELEASE_ENV,
            testkit::manifest_dir().parent().unwrap(),
        );
    c
}

/// A release whose test-registry denies no test.
fn release_with_no_denials(f: &Fixture) -> PathBuf {
    let release = f.dir.join("release");
    std::fs::create_dir_all(release.join("bin")).unwrap();
    let spira = testkit::manifest_dir().join("../spira");
    std::os::unix::fs::symlink(spira, release.join("spira")).unwrap();
    testkit::write_exe(release.join("bin/test-registry"), "#!/bin/sh\n");
    release
}

/// `gate lint-run` of the fixture's repository against `main`, in `fence_run`'s environment.
fn lint_run(f: &Fixture, release: &Path, build: &Path) -> Command {
    let from = fence_run(f, &f.repo, "HEAD", "main");
    let mut c = Command::new(testkit::bin_exe("gate"));
    c.args(["lint-run", "--tree", ".", "--base", "main"])
        .current_dir(&f.repo)
        .env_clear()
        .envs(from.get_envs().filter_map(|(k, v)| Some((k, v?))))
        .env(spira_config::RELEASE_ENV, release)
        .env("CARGO_TARGET_DIR", build);
    c
}

fn registrations(repo: &Path) -> Vec<String> {
    git(repo, &["worktree", "prune"]);
    git(repo, &["worktree", "list", "--porcelain"])
        .lines()
        .filter(|l| l.starts_with("worktree ") || l.starts_with("locked"))
        .map(String::from)
        .collect()
}

fn entries(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect()
}

fn mkfifo(dir: &Path, name: &str) -> PathBuf {
    let fifo = dir.join(name);
    let c_fifo = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: a NUL-terminated path that outlives the call.
    assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0);
    fifo
}

/// Runs fence-run and SIGKILLs it, and the git it started, while that git is writing the tree.
fn kill_mid_checkout(f: &Fixture) {
    let fifo = mkfifo(&f.dir, "checking-out");
    let hold = f.dir.join("hold.sh");
    testkit::write_exe(
        &hold,
        &format!(
            "#!{}\ncut -d' ' -f5 /proc/$$/stat > '{}'\nexec sleep 600\n",
            system_paths::BIN_SH,
            fifo.display()
        ),
    );
    std::fs::write(
        f.dir.join(".gitconfig"),
        format!("[filter \"hold\"]\n\tsmudge = {}\n", hold.display()),
    )
    .unwrap();
    let mut gate = ChildGuard::spawn(&mut fence_run(f, &f.repo, &f.tip, "main"));
    let mut group = String::new();
    std::fs::File::open(&fifo)
        .unwrap()
        .read_to_string(&mut group)
        .unwrap();
    gate.kill();
    // SAFETY: signals the process group the held filter reported as its own.
    assert_eq!(
        unsafe { libc::kill(-group.trim().parse::<i32>().unwrap(), libc::SIGKILL) },
        0
    );
    std::fs::remove_file(f.dir.join(".gitconfig")).unwrap();
}

#[test_id(ty16jdt)]
#[test]
fn a_run_killed_mid_checkout_registers_no_worktree_and_the_next_run_removes_its_tree() {
    let f = fixture("fence-killed", "step true\n");
    kill_mid_checkout(&f);
    assert_eq!(
        registrations(&f.repo),
        [format!("worktree {}", f.repo.display())]
    );
    assert_eq!(
        entries(&f.tmp).len(),
        1,
        "the killed run could not remove its own tree"
    );
    assert!(fence_run(&f, &f.repo, &f.tip, "main")
        .status()
        .unwrap()
        .success());
    assert_eq!(entries(&f.tmp), Vec::<PathBuf>::new());
}

#[test_id(th2mes3)]
#[test]
fn a_completed_run_leaves_no_worktree_and_no_tree() {
    let f = fixture("fence-completed", "step true\n");
    assert!(fence_run(&f, &f.repo, &f.tip, "main")
        .status()
        .unwrap()
        .success());
    assert_eq!(
        registrations(&f.repo),
        [format!("worktree {}", f.repo.display())]
    );
    assert_eq!(entries(&f.tmp), Vec::<PathBuf>::new());
}

#[test_id(t4vzale)]
#[test]
fn a_fence_sees_the_callers_head_and_every_ref_of_the_repository() {
    // The fence: HEAD is the linked checkout's commit, and a slashed local base resolves.
    let f = fixture("fence-refs", "step true && test \"$(git diff --name-only \"$SPIRA_GATE_BASE...HEAD\")\" = added && test -f added\n");
    git(&f.repo, &["branch", "local/main"]);
    let linked = f.dir.join("linked");
    git(
        &f.repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "topic",
            linked.to_str().unwrap(),
        ],
    );
    std::fs::write(linked.join("added"), "y\n").unwrap();
    git(&linked, &["add", "-A"]);
    git(&linked, &["commit", "-q", "-m", "topic"]);
    let out = fence_run(&f, &linked, "HEAD", "local/main")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test_id(t9zaat5)]
#[test]
fn a_run_leaves_the_tree_of_a_run_still_inside_its_fence() {
    let f = fixture(
        "fence-concurrent",
        "step true && if test -n \"$HELD\"; then echo > \"$HOME/started\"; read -r _ < \"$HOME/release\"; test -f gate.steps && echo intact; fi\n",
    );
    let (started, release) = (mkfifo(&f.dir, "started"), mkfifo(&f.dir, "release"));
    let mut first = ChildGuard::spawn(
        fence_run(&f, &f.repo, &f.tip, "main")
            .env("HELD", "1")
            .stdout(Stdio::piped()),
    );
    std::fs::read(started).unwrap();
    assert!(fence_run(&f, &f.repo, &f.tip, "main")
        .status()
        .unwrap()
        .success());
    std::fs::write(release, "go\n").unwrap();
    let mut said = String::new();
    first.pipes().0.unwrap().read_to_string(&mut said).unwrap();
    assert_eq!(said, "intact\n");
}

#[test_id(ty63km5)]
#[test]
fn a_kept_tree_takes_the_new_tip_and_leaves_an_unchanged_files_time_alone() {
    let f = fixture(
        "fence-kept",
        "step true && test ! -e left && echo > left && echo \"$(cat moved) $(stat -c %.9Y gate.steps)\"\n",
    );
    std::fs::write(f.repo.join("moved"), "one\n").unwrap();
    git(&f.repo, &["add", "moved"]);
    git(&f.repo, &["commit", "-q", "-m", "one"]);
    let build = f.dir.join("build");
    let trees = build.join("fence-tree");
    let run = || {
        let out = fence_run(&f, &f.repo, "HEAD", "main")
            .env("CARGO_TARGET_DIR", &build)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    let first = run();
    std::fs::write(f.repo.join("moved"), "two\n").unwrap();
    git(&f.repo, &["commit", "-q", "-am", "two"]);
    let second = run();

    let (was, time) = first.trim().split_once(' ').unwrap();
    assert_eq!(was, "one");
    assert_eq!(second.trim(), format!("two {time}"));
    assert!(trees.join("true").is_dir() && entries(&f.tmp).is_empty());
}

#[test_id(tuvw4s6)]
#[test]
fn a_red_lint_run_judges_the_base_in_the_kept_checkout() {
    let f = fixture(
        "lint-base-kept",
        "bin SPIRA_LINT_BIN spira-lint\nstep \"$SPIRA_LINT_BIN\"\n",
    );
    git(&f.repo, &["checkout", "-q", "-b", "topic"]);
    git(&f.repo, &["commit", "-q", "--allow-empty", "-m", "topic"]);
    let release = release_with_no_denials(&f);
    // One finding wherever it runs, and the directory it ran in.
    let lint = f.dir.join("lint.sh");
    testkit::write_exe(
        &lint,
        &format!(
            "#!/bin/sh\npwd >> '{}'\necho '{{\"rule\":\"r\",\"path\":\"p\",\"message\":\"m\"}}' > \"$2\"\nexit 1\n",
            f.dir.join("ran-in").display()
        ),
    );
    let build = f.dir.join("build");
    let trees = build.join("fence-tree");
    let out = lint_run(&f, &release, &build)
        .arg("--lint")
        .arg(&lint)
        .output()
        .unwrap();

    let said = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{said}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(said.contains("1 finding(s) are on the base too"), "{said}");
    let ran_in = std::fs::read_to_string(f.dir.join("ran-in")).unwrap();
    assert_eq!(
        ran_in.lines().nth(1),
        trees.join("lint-base").to_str(),
        "{ran_in}"
    );
}

#[test_id(tadw25k)]
#[test]
fn a_lint_run_records_what_building_the_trees_linter_compiled() {
    let f = fixture(
        "lint-ledger",
        "bin SPIRA_LINT_BIN spira-lint\nstep \"$SPIRA_LINT_BIN\"\n",
    );
    std::fs::create_dir_all(f.repo.join("src")).unwrap();
    std::fs::write(f.repo.join("src/main.rs"), "fn main() {}\n").unwrap();
    std::fs::write(
        f.repo.join("Cargo.toml"),
        "[package]\nname = \"spira-lint\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    let build = f.dir.join("build");
    std::fs::create_dir_all(&build).unwrap();
    std::fs::write(build.join(gate::units::LEDGER), "").unwrap();
    let release = release_with_no_denials(&f);
    let toolchain = Path::new(env!("CARGO")).parent().unwrap();
    let out = lint_run(&f, &release, &build)
        .env("CARGO_HOME", f.dir.join("cargo-home"))
        .env("CARGO_NET_OFFLINE", "true")
        .env(
            "PATH",
            format!("{}:{}", toolchain.display(), system_paths::SYSTEM_PATH_MIN),
        )
        .output()
        .unwrap();

    let ledger = std::fs::read_to_string(build.join(gate::units::LEDGER)).unwrap();
    assert!(
        gate::units::units(&ledger).compiled.contains("spira-lint"),
        "{ledger}{}",
        String::from_utf8_lossy(&out.stdout)
    );
}
