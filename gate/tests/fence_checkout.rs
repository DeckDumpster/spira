//! `gate fence-run`'s checkout of a tip, through the built binary against a real repository.

#[macro_use]
extern crate spira_test_id;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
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
    Fixture { dir, repo, tmp, tip }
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
        .env(spira_config::RELEASE_ENV, testkit::manifest_dir().parent().unwrap());
    c
}

fn registrations(repo: &Path) -> Vec<String> {
    git(repo, &["worktree", "prune"]);
    git(repo, &["worktree", "list", "--porcelain"]).lines().filter(|l| l.starts_with("worktree ") || l.starts_with("locked")).map(String::from).collect()
}

fn entries(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).collect()
}

/// Runs fence-run and SIGKILLs it, and the git it started, while that git is writing the tree.
fn kill_mid_checkout(f: &Fixture) {
    let fifo = f.dir.join("checking-out");
    let c_fifo = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: a NUL-terminated path that outlives the call.
    assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0);
    let hold = f.dir.join("hold.sh");
    testkit::write_exe(&hold, &format!("#!{}\ncut -d' ' -f5 /proc/$$/stat > '{}'\nexec sleep 600\n", system_paths::BIN_SH, fifo.display()));
    std::fs::write(f.dir.join(".gitconfig"), format!("[filter \"hold\"]\n\tsmudge = {}\n", hold.display())).unwrap();
    let mut gate = ChildGuard::spawn(&mut fence_run(f, &f.repo, &f.tip, "main"));
    let mut group = String::new();
    std::fs::File::open(&fifo).unwrap().read_to_string(&mut group).unwrap();
    gate.kill();
    // SAFETY: signals the process group the held filter reported as its own.
    assert_eq!(unsafe { libc::kill(-group.trim().parse::<i32>().unwrap(), libc::SIGKILL) }, 0);
    std::fs::remove_file(f.dir.join(".gitconfig")).unwrap();
}

#[test_id(ty16jdt)]
#[test]
fn a_run_killed_mid_checkout_registers_no_worktree_and_the_next_run_removes_its_tree() {
    let f = fixture("fence-killed", "step true\n");
    kill_mid_checkout(&f);
    assert_eq!(registrations(&f.repo), [format!("worktree {}", f.repo.display())]);
    assert_eq!(entries(&f.tmp).len(), 1, "the killed run could not remove its own tree");
    assert!(fence_run(&f, &f.repo, &f.tip, "main").status().unwrap().success());
    assert_eq!(entries(&f.tmp), Vec::<PathBuf>::new());
}

#[test_id(th2mes3)]
#[test]
fn a_completed_run_leaves_no_worktree_and_no_tree() {
    let f = fixture("fence-completed", "step true\n");
    assert!(fence_run(&f, &f.repo, &f.tip, "main").status().unwrap().success());
    assert_eq!(registrations(&f.repo), [format!("worktree {}", f.repo.display())]);
    assert_eq!(entries(&f.tmp), Vec::<PathBuf>::new());
}

#[test_id(t4vzale)]
#[test]
fn a_fence_sees_the_callers_head_and_every_ref_of_the_repository() {
    // The fence: HEAD is the linked checkout's commit, and a slashed local base resolves.
    let f = fixture("fence-refs", "step true && test \"$(git diff --name-only \"$SPIRA_GATE_BASE...HEAD\")\" = added && test -f added\n");
    git(&f.repo, &["branch", "local/main"]);
    let linked = f.dir.join("linked");
    git(&f.repo, &["worktree", "add", "-q", "-b", "topic", linked.to_str().unwrap()]);
    std::fs::write(linked.join("added"), "y\n").unwrap();
    git(&linked, &["add", "-A"]);
    git(&linked, &["commit", "-q", "-m", "topic"]);
    let out = fence_run(&f, &linked, "HEAD", "local/main").output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
}
