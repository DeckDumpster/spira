//! A throwaway lifecycle store served by the `spira-lc` binary, for a test that reads it through
//! the socket the scheduler does, behind [`crate::clock_relay`]. The test crate lists
//! `spira-config` and `spira-lc` among its `test-bins`.

use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};

use crate::clock_relay::{self, Cuts};
use crate::{Signal, TempDir};

pub struct LcStore {
    dir: TempDir,
    socket: PathBuf,
    toml: PathBuf,
    child: Option<Child>,
    lock_clock: Option<LockClock>,
}

struct LockClock {
    file: PathBuf,
    now_ms: std::cell::Cell<u64>,
}

/// Far past the end of any lock a test takes, so one move lapses every lock held.
const LAPSE_MS: u64 = 3_600_000;

pub(super) fn home() -> PathBuf {
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty());
    match (var("SPIRA_HOME"), var("SPIRA_RELEASE")) {
        (Some(h), _) => PathBuf::from(h),
        (None, Some(r)) => PathBuf::from(r).join("spira"),
        _ => panic!("neither SPIRA_HOME nor SPIRA_RELEASE is set: run under `work test`"),
    }
}

fn signal(pid: i32, what: libc::c_int) {
    // SAFETY: kill takes no pointer; the pid is a fixture's own child, alive until it is torn down.
    let sent = unsafe { libc::kill(pid, what) };
    assert_eq!(sent, 0, "kill {pid}: {}", std::io::Error::last_os_error());
}

/// A fixture's server process, stopped until this drops.
pub struct Stalled(i32);

impl Stalled {
    pub(super) fn stop(pid: i32) -> Stalled {
        signal(pid, libc::SIGSTOP);
        Stalled(pid)
    }
}

impl Drop for Stalled {
    fn drop(&mut self) {
        signal(self.0, libc::SIGCONT);
    }
}

pub(super) fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

impl LcStore {
    /// A created store, served until the value drops.
    pub fn serving(tag: &str) -> LcStore {
        LcStore::serving_with(tag, &[])
    }

    /// [`LcStore::serving`] with `extra` config keys declared, such as a backup destination,
    /// which starts the store's shipper.
    pub fn serving_with(tag: &str, extra: &[(&str, &str)]) -> LcStore {
        LcStore::create(tag, extra, false)
    }

    /// [`LcStore::serving_with`] with the clock its locks are judged on held still at zero until
    /// [`LcStore::lapse_locks`] moves it, so a lock lives exactly as long as the test lets it.
    pub fn serving_on_lock_clock(tag: &str, extra: &[(&str, &str)]) -> LcStore {
        LcStore::create(tag, extra, true)
    }

    fn create(tag: &str, extra: &[(&str, &str)], moved_clock: bool) -> LcStore {
        let dir = TempDir::new(tag);
        let run = dir.join("run");
        std::fs::create_dir_all(&run).unwrap();
        std::fs::create_dir_all(dir.join("home")).unwrap();
        std::fs::create_dir_all(dir.join("release/bin")).unwrap();
        let socket = dir.join("lc.sock");
        let lock_clock = moved_clock.then(|| {
            let file = dir.join("lock_now_ms");
            std::fs::write(&file, "0").unwrap();
            LockClock {
                file,
                now_ms: std::cell::Cell::new(0),
            }
        });
        let clock_file = lock_clock
            .as_ref()
            .map(|c| c.file.display().to_string())
            .unwrap_or_default();
        let declared = [
            ("SPIRA_WORKSPACES", dir.display().to_string()),
            ("SPIRA_RUN", run.display().to_string()),
            (
                "SPIRA_LC_STORE_PATH",
                dir.join("control.db").display().to_string(),
            ),
            ("SPIRA_LC_SOCKET", socket.display().to_string()),
            ("SPIRA_LC_LOCK_CLOCK_FILE", clock_file),
        ];
        let declared: Vec<(&str, &str)> = declared
            .iter()
            .map(|(k, v)| (*k, v.as_str()))
            .chain(extra.iter().copied())
            .collect();
        let toml = crate::config_fixture::fixture(&home(), &dir, &declared);
        let mut store = LcStore {
            dir,
            socket,
            toml,
            child: None,
            lock_clock,
        };
        let created = store.lc(&["admin-create-store"]);
        assert!(created.status.success(), "{}", text(&created.stderr));
        store.serve(None);
        store
    }

    fn serve(&mut self, now: Option<u64>) {
        let mut command = self.command(&["serve"]);
        if let Some(now) = now {
            command.env("SPIRA_NOW", now.to_string());
        }
        #[allow(
            clippy::disallowed_methods,
            reason = "test scaffolding: no scheduler task starts it"
        )]
        let mut child = command
            .stderr(Stdio::piped())
            .spawn()
            .expect("spira-lc serve runs");
        let mut stderr = std::io::BufReader::new(child.stderr.take().unwrap());
        let (mut said, mut line) = (String::new(), String::new());
        while !line.contains(" ready after ") {
            line.clear();
            assert!(
                stderr.read_line(&mut line).expect("serve's stderr reads") > 0,
                "serve ended before it was ready: {said}"
            );
            said.push_str(&line);
        }
        std::thread::spawn(move || std::io::copy(&mut stderr, &mut std::io::sink()));
        self.child = Some(child);
        clock_relay::interpose(&self.socket, Cuts::new(Signal::new(Vec::new())));
    }

    /// Serves the same store again with its clock pinned at `now` epoch seconds, so what it holds
    /// has aged to that moment.
    pub fn serve_again_at(&mut self, now: u64) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        std::fs::remove_file(&self.socket).expect("the served socket");
        self.serve(Some(now));
    }

    /// Moves the clock the store judges locks on past the end of every lock it holds and every
    /// lock it grants until the next call, while the store stays open.
    pub fn lapse_locks(&self) {
        let clock = self
            .lock_clock
            .as_ref()
            .expect("served by serving_on_lock_clock");
        let to = clock.now_ms.get() + LAPSE_MS;
        clock.now_ms.set(to);
        let staged = clock.file.with_extension("new");
        std::fs::write(&staged, to.to_string()).unwrap();
        std::fs::rename(staged, &clock.file).unwrap();
    }

    /// The config the store is served under, for another program that reads it.
    pub fn toml(&self) -> &Path {
        &self.toml
    }

    /// Stops the server's process until the answer drops: a host that gives it no time.
    pub fn stall(&self) -> Stalled {
        Stalled::stop(self.child.as_ref().expect("a served store").id() as i32)
    }

    /// The socket the store is served on.
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(crate::bin_exe("spira-lc"));
        cmd.args(args)
            .env_clear()
            .env("PATH", self.dir.join("release/bin"))
            .env("HOME", self.dir.join("home"))
            .env("SPIRA_TOML", &self.toml)
            .env("SPIRA_HOME", home())
            .env("SPIRA_RELEASE", self.dir.join("release"));
        cmd
    }

    fn lc(&self, args: &[&str]) -> Output {
        #[allow(
            clippy::disallowed_methods,
            reason = "test scaffolding: no scheduler task starts it"
        )]
        let out = self.command(args).output().expect("spira-lc runs");
        out
    }

    /// What `spira-lc <args>` printed; it must have succeeded.
    pub fn ok(&self, args: &[&str]) -> String {
        let mut out = self.lc(args);
        if args.first() == Some(&"create-bead") {
            for _ in 0..5 {
                if out.status.success()
                    || !(text(&out.stdout) + &text(&out.stderr)).contains("cannot tell")
                {
                    break;
                }
                out = self.lc(args);
            }
        }
        assert!(
            out.status.success(),
            "{args:?}: {}{}",
            text(&out.stdout),
            text(&out.stderr)
        );
        text(&out.stdout)
    }

    /// [`LcStore::ok`] for an idempotent setup write, asked again while the store cannot tell
    /// (exit 2): a loaded host can lapse the first call's deadline.
    pub fn seed(&self, args: &[&str]) -> String {
        for _ in 0..20 {
            let out = self.lc(args);
            if out.status.code() != Some(2) {
                break;
            }
        }
        self.ok(args)
    }

    /// A live item that has been claimed by a builder `claims` times and released each time.
    pub fn claimed(&self, id: &str, claims: u32) {
        self.ok(&["create-bead", id, "--repo", "spira", "--ready"]);
        let claim =
            r#"{"Claim":{"holder":"dwarf-1","lease_until":4102444800,"persona":"builder"}}"#;
        for n in 0..claims {
            let at = (2 * n).to_string();
            let next = (2 * n + 1).to_string();
            let event = |expect: &str, version: &str, kind: &str| {
                self.ok(&[
                    "event",
                    "bead",
                    id,
                    "--expect",
                    expect,
                    "--version",
                    version,
                    "--actor",
                    "t",
                    "--kind",
                    kind,
                ]);
            };
            event("READY", &at, claim);
            event("WORKING", &next, r#""Release""#);
        }
    }
}

impl Drop for LcStore {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}
