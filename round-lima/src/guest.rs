//! The executor side, inside the VM: where a pass's checkouts and home are, and what supervises it.
//! The pass itself is `round-vm worker`'s.

use std::fs;
use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use round_vm::executor::{NOTHING_THERE, PASS_LOG};
use round_vm::procs::FileLock;
use spira_config::process::{HOME_ENV, TOML_ENV};

use crate::args::Args;

/// Under root's home. A pass's own files are in `passes/<name>`; the home it runs in is one of `homes`.
pub const DIR: &str = "spira-rounds";
/// The only home kept between passes, with its warm build; a pass beside it gets one of its own.
const WARM: u32 = 1;
/// A claim no unit is running for is dropped after this: its controller died without a release.
const ABANDONED: Duration = Duration::from_secs(24 * 3600);
/// What of an earlier pass the next one's results would be read among.
const RESULTS: [&str; 7] = [
    "round-work/.runtime/spira",
    "round-bins",
    "attr-results",
    "round-fixtures",
    "round-runner.out",
    "round-setup.log",
    PASS_LOG,
];

struct Site {
    root: PathBuf,
    /// Whether a unit is running; the service manager's word outside a test.
    active: fn(&str) -> bool,
}

pub fn verb(words: &[String]) -> Result<i32, String> {
    let (verb, rest) = words.split_first().ok_or("guest: no verb")?;
    let site = Site {
        root: Path::new(system_paths::ROOT_HOME).join(DIR),
        active: unit_active,
    };
    // Every program started from here reads this VM's settings; nothing else runs yet.
    for (key, value) in settings(&site.root) {
        std::env::set_var(key, value);
    }
    let args = Args::parse(rest)?;
    let round = args.name("round")?;
    match verb.as_str() {
        "driver" => run(Command::new(installed("round-vm")).arg("driver")),
        "image" => run(Command::new(installed("round-vm")).args([
            "worker",
            "image",
            "--tag",
            args.need("tag")?,
        ])),
        "checkout" => site.checkout(round, args.name("name")?).map(|()| 0),
        "clear" => site.clear(round).map(|()| 0),
        "fixtures" => site.unpack_fixtures(round),
        "run" => site.run(round),
        "attr" => site.attr(round, args.name("name")?),
        "start" => site.start(round).map(|()| 0),
        "pass" => site.pass(round),
        "status" => site.status(round).map(|s| {
            println!("{s}");
            0
        }),
        "fetch" => site.fetch(round, args.need("path")?),
        "stop" => site.stop(round),
        "ack" | "release" => site.release(round).map(|()| 0),
        other => Err(format!("guest: unknown verb {other:?}")),
    }
}

fn unit(round: &str) -> String {
    format!("spira-pass-{round}.service")
}

fn unit_active(unit: &str) -> bool {
    Command::new("systemctl")
        .args(["is-active", "--quiet", unit])
        .status()
        .is_ok_and(|st| st.success())
}

/// A program `setup` put in this VM, by its own path. On no `PATH`: a release is refused on a
/// machine whose `PATH` already holds a program it ships.
pub fn installed(program: &str) -> PathBuf {
    Path::new(system_paths::ROOT_HOME)
        .join(DIR)
        .join("bin")
        .join(program)
}

fn run(cmd: &mut Command) -> Result<i32, String> {
    let program = cmd.get_program().to_string_lossy().into_owned();
    let st = cmd.status().map_err(|e| format!("{program}: {e}"))?;
    Ok(st.code().unwrap_or(2))
}

fn ok(cmd: &mut Command) -> Result<(), String> {
    match run(cmd)? {
        0 => Ok(()),
        rc => Err(format!("{cmd:?} exited {rc}")),
    }
}

fn io<T>(path: &Path, r: std::io::Result<T>) -> Result<T, String> {
    r.map_err(|e| format!("{}: {e}", path.display()))
}

fn remove(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Err(_) => Ok(()),
        Ok(m) if m.is_dir() => io(path, fs::remove_dir_all(path)),
        Ok(_) => io(path, fs::remove_file(path)),
    }
}

/// `rel` under `home`, refused when it could name anything else.
fn within(home: &Path, rel: &str) -> Result<PathBuf, String> {
    use std::path::Component;
    let p = Path::new(rel);
    if rel.is_empty() || !p.components().all(|c| matches!(c, Component::Normal(_))) {
        return Err(format!("{rel:?} is not a path under the pass's home"));
    }
    Ok(home.join(p))
}

impl Site {
    fn store(&self) -> PathBuf {
        self.root.join("store.git")
    }

    fn pass_dir(&self, round: &str) -> PathBuf {
        self.root.join("passes").join(round)
    }

    fn tree(&self, round: &str, name: &str) -> PathBuf {
        self.pass_dir(round).join("trees").join(name)
    }

    fn claim_file(&self, n: u32) -> PathBuf {
        self.root.join("homes").join(format!("{n}.pass"))
    }

    fn claims(&self) -> Vec<(u32, String)> {
        let Ok(dir) = fs::read_dir(self.root.join("homes")) else {
            return Vec::new();
        };
        dir.flatten()
            .filter_map(|e| {
                let n = e
                    .file_name()
                    .to_str()?
                    .strip_suffix(".pass")?
                    .parse()
                    .ok()?;
                Some((n, fs::read_to_string(e.path()).ok()?))
            })
            .collect()
    }

    fn held_home(&self, round: &str) -> Option<PathBuf> {
        let (n, _) = self.claims().into_iter().find(|(_, r)| r == round)?;
        Some(self.root.join("homes").join(n.to_string()))
    }

    /// The home this pass runs in, claimed for it at the first ask and the same one after.
    fn home(&self, round: &str) -> Result<PathBuf, String> {
        let homes = self.root.join("homes");
        io(&homes, fs::create_dir_all(&homes))?;
        let _lock = FileLock::exclusive(&self.root.join("homes.lock"))?;
        if let Some(home) = self.held_home(round) {
            return Ok(home);
        }
        for (n, other) in self.claims() {
            let age = fs::metadata(self.claim_file(n))
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok());
            if age.is_some_and(|a| a > ABANDONED) && !(self.active)(&unit(&other)) {
                self.give_up(n, &other)?;
            }
        }
        let taken: Vec<u32> = self.claims().into_iter().map(|(n, _)| n).collect();
        let n = (WARM..).find(|n| !taken.contains(n)).unwrap_or(WARM);
        let home = homes.join(n.to_string());
        io(&home, fs::create_dir_all(&home))?;
        // rustup looks under the home it is run with, and the recipe filled only the VM's own.
        let rustup = home.join(RUSTUP);
        remove(&rustup)?;
        io(
            &rustup,
            std::os::unix::fs::symlink(Path::new(system_paths::ROOT_HOME).join(RUSTUP), &rustup),
        )?;
        let claim = self.claim_file(n);
        io(&claim, fs::write(&claim, round))?;
        Ok(home)
    }

    /// Ends the claim on home `n`; the caller holds the lock.
    fn give_up(&self, n: u32, round: &str) -> Result<(), String> {
        let home = self.root.join("homes").join(n.to_string());
        if n == WARM {
            for rel in RESULTS {
                remove(&home.join(rel))?;
            }
            round_vm::host::reclaim(&home);
        } else {
            remove(&home)?;
        }
        remove(&self.pass_dir(round))?;
        remove(&self.claim_file(n))
    }

    /// The commit the Mac pushed for `name`, checked out where the worker is told to look.
    fn checkout(&self, round: &str, name: &str) -> Result<(), String> {
        let tree = self.tree(round, name);
        remove(&tree)?;
        let parent = tree.parent().expect("a tree is under its pass");
        io(parent, fs::create_dir_all(parent))?;
        ok(Command::new("git")
            .args(["clone", "-q", "--shared", "--no-checkout"])
            .arg(self.store())
            .arg(&tree))?;
        let tags = format!("{}/*:refs/tags/*", pushed_tags(round, name));
        ok(Command::new("git").arg("-C").arg(&tree).args([
            "fetch",
            "-q",
            "origin",
            &pushed(round, name),
            &tags,
        ]))?;
        ok(Command::new("git").arg("-C").arg(&tree).args([
            "checkout",
            "-q",
            "--detach",
            "FETCH_HEAD",
        ]))
    }

    fn clear(&self, round: &str) -> Result<(), String> {
        let home = self.home(round)?;
        RESULTS.iter().try_for_each(|rel| remove(&home.join(rel)))
    }

    fn unpack_fixtures(&self, round: &str) -> Result<i32, String> {
        let into = self.home(round)?.join("round-fixtures");
        remove(&into)?;
        io(&into, fs::create_dir_all(&into))?;
        run(Command::new("tar").args(["-x", "-C"]).arg(&into))
    }

    fn take_job(&self, round: &str) -> Result<(), String> {
        let mut body = Vec::new();
        std::io::stdin()
            .read_to_end(&mut body)
            .map_err(|e| format!("the job on stdin: {e}"))?;
        let dir = self.pass_dir(round);
        io(&dir, fs::create_dir_all(&dir))?;
        remove(&dir.join("exit"))?;
        let job = dir.join("job.json");
        io(&job, fs::write(&job, body))
    }

    /// A service of its own, so a pass outlives the connection that asked for it and is ended whole.
    fn unit_command(&self, round: &str) -> Command {
        let mut c = Command::new("systemd-run");
        let runtime = Path::new(system_paths::RUN_USER).join("0");
        c.args(["--quiet", "--collect", "--unit", &unit(round)])
            .args(["-p", "Delegate=yes", "-p", "TasksMax=infinity"])
            .args(["-p", "KillMode=control-group", "-p", "TimeoutStopSec=60"])
            // A service has none of root's groups unless named, and this one opens the test daemon's socket.
            .args(["-p", &format!("SupplementaryGroups={DOCKER_GROUP}")]);
        for (k, v) in [
            ("HOME", system_paths::ROOT_HOME.to_string()),
            ("USER", "root".into()),
            ("LOGNAME", "root".into()),
            ("LANG", "C.UTF-8".into()),
            ("SHELL", system_paths::BIN_BASH.into()),
            ("PATH", system_paths::LOGIN_PATH.into()),
            ("XDG_RUNTIME_DIR", runtime.display().to_string()),
            (
                "DBUS_SESSION_BUS_ADDRESS",
                format!("unix:path={}", runtime.join("bus").display()),
            ),
        ]
        .into_iter()
        .chain(settings(&self.root))
        {
            c.arg(format!("--setenv={k}={v}"));
        }
        c
    }

    fn run(&self, round: &str) -> Result<i32, String> {
        self.take_job(round)?;
        self.home(round)?;
        run(self
            .unit_command(round)
            .args(["--wait", "--pipe", "--"])
            .arg(installed("round-lima"))
            .args(["guest", "pass", "--round", round])
            .stdin(Stdio::null()))
    }

    fn start(&self, round: &str) -> Result<(), String> {
        if self.status(round)? != "unknown" {
            return Ok(());
        }
        self.take_job(round)?;
        let log = self.home(round)?.join(PASS_LOG);
        ok(self
            .unit_command(round)
            .arg("-p")
            .arg(format!("StandardOutput=append:{}", log.display()))
            .args(["-p", "StandardError=inherit", "--"])
            .arg(installed("round-lima"))
            .args(["guest", "pass", "--round", round])
            .stdin(Stdio::null()))
    }

    /// The unit's own process.
    fn pass(&self, round: &str) -> Result<i32, String> {
        let job = self.pass_dir(round).join("job.json");
        let mut c = Command::new(installed("round-vm"));
        c.args(["worker", "batch", "--checkout"])
            .arg(self.tree(round, "round"))
            .arg("--home")
            .arg(self.home(round)?)
            .arg("--cargo-home")
            .arg(Path::new(system_paths::ROOT_HOME).join(".cargo"))
            .stdin(io(&job, fs::File::open(&job))?);
        let base = self.tree(round, "base");
        if base.is_dir() {
            c.arg("--base").arg(base);
        }
        let rc = run(&mut c)?;
        let (exit, part) = (
            self.pass_dir(round).join("exit"),
            self.pass_dir(round).join("exit.part"),
        );
        io(&part, fs::write(&part, format!("{rc}\n")))?;
        io(&exit, fs::rename(&part, &exit))?;
        Ok(rc)
    }

    fn finished(&self, round: &str) -> Option<i32> {
        let said = fs::read_to_string(self.pass_dir(round).join("exit")).ok()?;
        said.trim().parse().ok()
    }

    /// A pass whose unit is gone and left no exit was lost with the VM: unknown, so it is sent again.
    fn status(&self, round: &str) -> Result<String, String> {
        let running = (self.active)(&unit(round));
        Ok(match self.finished(round) {
            Some(rc) => format!("finished {rc}"),
            None if running => "running".into(),
            None => "unknown".into(),
        })
    }

    fn attr(&self, round: &str, name: &str) -> Result<i32, String> {
        let home = self.home(round)?;
        let err = Command::new(installed("round-vm"))
            .args(["worker", "attr", "--checkout"])
            .arg(self.tree(round, name))
            .arg("--home")
            .arg(home)
            .exec();
        Err(format!("round-vm: {err}"))
    }

    /// `rel` as a tar stream. A file that grows while a running pass writes it is no failure.
    fn fetch(&self, round: &str, rel: &str) -> Result<i32, String> {
        let Some(home) = self.held_home(round) else {
            eprintln!("pass {round} holds no home here");
            return Ok(NOTHING_THERE);
        };
        let from = within(&home, rel.trim_end_matches('/'))?;
        let mut c = Command::new("tar");
        c.args(["-c", "--ignore-failed-read", "--warning=no-file-changed"])
            .args(["--warning=no-file-removed", "-C"]);
        if rel.ends_with('/') {
            if !from.is_dir() {
                return Ok(NOTHING_THERE);
            }
            c.arg(&from).arg(".");
        } else {
            let (Some(dir), Some(name)) = (from.parent(), from.file_name()) else {
                return Ok(NOTHING_THERE);
            };
            if !from.exists() {
                return Ok(NOTHING_THERE);
            }
            c.arg(dir).arg("--").arg(name);
        }
        let rc = run(&mut c)?;
        let _ = std::io::stdout().flush();
        // tar's 1 is "some files differ", which only a file still being written makes it say.
        Ok(if rc == 1 { 0 } else { rc })
    }

    fn stop(&self, round: &str) -> Result<i32, String> {
        let unit = unit(round);
        if (self.active)(&unit) {
            ok(Command::new("systemctl").args(["stop", &unit]))?;
        }
        match self.held_home(round) {
            None => Ok(0),
            Some(home) => run(Command::new(installed("round-vm"))
                .arg("reap-checks")
                .env("HOME", home)),
        }
    }

    fn release(&self, round: &str) -> Result<(), String> {
        if (self.active)(&unit(round)) {
            return Err(format!("pass {round} is still running; stop it first"));
        }
        let _lock = FileLock::exclusive(&self.root.join("homes.lock"))?;
        let held = self.claims().into_iter().find(|(_, r)| r == round);
        match held {
            Some((n, _)) => self.give_up(n, round)?,
            None => remove(&self.pass_dir(round))?,
        }
        for refs in [PASSES, PASS_TAGS] {
            remove(&self.store().join(refs).join(round))?;
        }
        Ok(())
    }
}

/// The group the recipe puts root in, so that a pass reaches the rootless Docker of its tests.
const DOCKER_GROUP: &str = "spira-docker";
const RUSTUP: &str = ".rustup";
const PASSES: &str = "refs/passes";
const PASS_TAGS: &str = "refs/pass-tags";

/// Where the store keeps the commit sent for one checkout of a pass.
pub fn pushed(round: &str, name: &str) -> String {
    format!("{PASSES}/{round}/{name}")
}

/// Where it keeps that repository's tags: the store serves more than one repository, and a check of
/// a release compares with the tags of its own.
pub fn pushed_tags(round: &str, name: &str) -> String {
    format!("{PASS_TAGS}/{round}/{name}")
}

/// Where a program finds its settings: the registry and the complete fixture document of the tree
/// the driver was built from, and this VM's own values over them.
fn settings(root: &Path) -> [(&'static str, String); 2] {
    let home = root.join("src/spira");
    let layers = [home.join("testlib/complete.toml"), root.join("vm.toml")];
    [
        (HOME_ENV, home.display().to_string()),
        (TOML_ENV, layers.map(|l| l.display().to_string()).join(":")),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn site(dir: &testkit::TempDir, active: fn(&str) -> bool) -> Site {
        Site {
            root: dir.path().to_path_buf(),
            active,
        }
    }

    #[test_id(tmbp9b8)]
    #[test]
    fn a_pass_keeps_its_home_and_two_at_once_never_share_one() {
        let dir = testkit::TempDir::new("round-lima-homes");
        let s = site(&dir, |_| false);
        let a = s.home("a").unwrap();
        assert_eq!(s.home("a").unwrap(), a);
        assert_eq!(
            fs::read_link(a.join(RUSTUP)).unwrap(),
            Path::new(system_paths::ROOT_HOME).join(RUSTUP)
        );
        let b = s.home("b").unwrap();
        assert_ne!(a, b);
        s.release("a").unwrap();
        assert_eq!(s.home("c").unwrap(), a, "the freed home is taken again");
        assert_eq!(s.home("b").unwrap(), b);
    }

    #[test_id(t8cg8r1)]
    #[test]
    fn a_checkout_has_its_own_repositorys_tags_and_no_others() {
        let dir = testkit::TempDir::new("round-lima-tags");
        let s = site(&dir, |_| false);
        let git = |at: &Path, words: &[&str]| {
            let mut c = Command::new("git");
            c.args(["-c", "user.name=t", "-c", "user.email=t@t"]);
            ok(c.arg("-C").arg(at).args(words)).unwrap();
        };
        let work = dir.path().join("work");
        ok(Command::new("git")
            .args(["init", "-q", "--bare"])
            .arg(s.store()))
        .unwrap();
        ok(Command::new("git").args(["init", "-q"]).arg(&work)).unwrap();
        git(&work, &["commit", "-q", "--allow-empty", "-m", "one"]);
        git(&work, &["tag", "v1"]);
        let store = s.store().display().to_string();
        for (round, tag) in [("mine", "v1"), ("other", "w1")] {
            let commit = format!("HEAD:{}", pushed(round, "round"));
            let tags = format!("refs/tags/v1:{}/{tag}", pushed_tags(round, "round"));
            git(&work, &["push", "-q", &store, &commit, &tags]);
        }
        s.checkout("mine", "round").unwrap();
        let tags = Command::new("git")
            .arg("-C")
            .arg(s.tree("mine", "round"))
            .args(["tag", "--list"])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&tags.stdout), "v1\n");
        s.release("mine").unwrap();
        assert!(!s.store().join(PASS_TAGS).join("mine").exists());
        assert!(s.store().join(PASS_TAGS).join("other").exists());
    }

    #[test_id(thkura3)]
    #[test]
    fn a_release_keeps_the_warm_build_and_drops_what_was_the_passes_own() {
        let dir = testkit::TempDir::new("round-lima-release");
        let s = site(&dir, |_| false);
        let (a, b) = (s.home("a").unwrap(), s.home("b").unwrap());
        for home in [&a, &b] {
            fs::create_dir_all(home.join("round-work/target")).unwrap();
            fs::create_dir_all(home.join("round-work/.runtime/spira/batch-results")).unwrap();
        }
        fs::create_dir_all(s.tree("a", "round")).unwrap();
        s.release("a").unwrap();
        s.release("b").unwrap();
        assert!(a.join("round-work/target").is_dir());
        assert!(!a.join("round-work/.runtime/spira").exists());
        assert!(!s.pass_dir("a").exists());
        assert!(!b.exists(), "only one home stays between passes");
        s.release("a").unwrap();
    }

    #[test_id(ty67wwr)]
    #[test]
    fn a_running_pass_is_never_released() {
        let dir = testkit::TempDir::new("round-lima-busy");
        let s = site(&dir, |_| true);
        let home = s.home("a").unwrap();
        assert!(s.release("a").unwrap_err().contains("still running"));
        assert_eq!(s.held_home("a"), Some(home));
    }

    #[test_id(tozgxqh)]
    #[test]
    fn a_pass_is_unknown_until_its_unit_runs_and_finished_once_its_exit_is_written() {
        let dir = testkit::TempDir::new("round-lima-status");
        assert_eq!(site(&dir, |_| false).status("a").unwrap(), "unknown");
        assert_eq!(site(&dir, |_| true).status("a").unwrap(), "running");
        let s = site(&dir, |_| true);
        fs::create_dir_all(s.pass_dir("a")).unwrap();
        fs::write(s.pass_dir("a").join("exit"), "1\n").unwrap();
        assert_eq!(s.status("a").unwrap(), "finished 1");
    }

    #[test_id(tnb7end)]
    #[test]
    fn a_path_that_leaves_the_home_is_refused() {
        let home = Path::new("home");
        for bad in ["", "..", "a/../..", system_paths::ETC_PASSWD, "./a"] {
            assert!(within(home, bad).is_err(), "{bad:?}");
        }
        assert_eq!(within(home, "round-bins").unwrap(), home.join("round-bins"));
    }

    #[test_id(tyk9o5i)]
    #[test]
    fn a_fetch_for_a_pass_with_no_home_finds_nothing_and_claims_none() {
        let dir = testkit::TempDir::new("round-lima-fetch");
        let s = site(&dir, |_| false);
        assert_eq!(s.fetch("a", "round-bins/").unwrap(), NOTHING_THERE);
        assert!(s.claims().is_empty());
    }
}
