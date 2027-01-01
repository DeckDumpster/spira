//! A content store a test files work into: a private dolt, a control store and a product
//! repository `demo`, empty and with no brief until the test writes one. Served, `spira-lc serve`
//! runs over it and, unless unrun, `spira-lc work-run` runs what it records as the scheduler's
//! `work-exec` does.
//! The test crate lists `bead`, `spira-config`, `spira-lc` and `testenv` among its `test-bins`.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::symlink;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};

use crate::clock_relay::{self, Clock, Cuts};
use crate::{Signal, TempDir};

use super::lc_store::{home, text, Stalled};

pub struct FilingStore {
    dir: TempDir,
    toml: PathBuf,
    socket: PathBuf,
    fixture: String,
    database: String,
    port: String,
    children: Vec<Child>,
    override_contract: bool,
    dolt_pid: i32,
    cuts: Cuts,
}

/// A file made a pipe: whoever reads it is held until the test hands it the text.
pub struct HeldFile {
    path: PathBuf,
    text: Vec<u8>,
}

impl HeldFile {
    /// Waits for a reader, runs `while_held`, then gives it the file's text and leaves the file as
    /// it was for every later reader.
    pub fn release(self, while_held: impl FnOnce()) {
        let (opened, reader) = std::sync::mpsc::channel();
        let path = self.path.clone();
        std::thread::spawn(move || opened.send(std::fs::OpenOptions::new().write(true).open(path)));
        let mut pipe = reader
            .recv_timeout(clock_relay::CAP)
            .unwrap_or_else(|e| panic!("nothing opened {}: {e}", self.path.display()))
            .expect("the pipe opens");
        while_held();
        let beside = self.path.with_extension("released");
        std::fs::write(&beside, &self.text).unwrap();
        std::fs::rename(&beside, &self.path).unwrap();
        pipe.write_all(&self.text).expect("the reader takes it");
    }
}

/// The dolt a private store is run by; `None` where there is none.
pub fn dolt() -> Option<String> {
    let var = |k: &str| std::env::var(k).unwrap_or_default();
    Some(var("TESTDB_DOLT"))
        .filter(|d| !d.is_empty())
        .or_else(|| {
            format!("{}:{}/spira-env/bin", var("PATH"), var("HOME"))
                .split(':')
                .map(|d| Path::new(d).join("dolt"))
                .find(|p| p.is_file())
                .map(|p| p.display().to_string())
        })
}

fn declare(toml: &Path, key: &str, value: &str) {
    let name = key
        .strip_prefix("SPIRA_")
        .unwrap_or(key)
        .to_ascii_lowercase();
    let out = output(
        Command::new(crate::bin_exe("spira-config"))
            .arg("set")
            .arg(format!("spira.{name}"))
            .arg(value)
            .arg(toml),
    );
    assert!(out.status.success(), "set {key}: {}", text(&out.stderr));
}

fn output(command: &mut Command) -> Output {
    #[allow(
        clippy::disallowed_methods,
        reason = "test scaffolding: no scheduler task starts it"
    )]
    let out = command.output().expect("the program runs");
    out
}

/// Answers `scheduler status` as a scheduler that would run any request.
fn answer_status(listener: UnixListener) {
    for stream in listener.incoming().flatten() {
        let mut head = String::new();
        if BufReader::new(&stream).read_line(&mut head).is_err() {
            continue;
        }
        let body = r#"{"halted":false,"tasks":[]}"#;
        let _ = write!(
            &stream,
            "{{\"exit_code\":0,\"len\":{}}}\n{body}",
            body.len()
        );
    }
}

impl FilingStore {
    /// Served until the value drops, with `extra` config keys declared.
    pub fn serving(tag: &str, extra: &[(&str, &str)]) -> FilingStore {
        FilingStore::served(tag, extra, true, " ready after ").with_runner()
    }

    /// [`serving`](Self::serving) with no `work-run`: a recorded request stays queued until the
    /// test takes it.
    pub fn serving_unrun(tag: &str, extra: &[(&str, &str)]) -> FilingStore {
        FilingStore::served(tag, extra, true, " ready after ")
    }

    /// [`serving`](Self::serving), returning once the server's stderr holds `said`.
    pub fn serving_until(tag: &str, said: &str) -> FilingStore {
        FilingStore::served(tag, &[], true, said).with_runner()
    }

    /// [`serving`](Self::serving) with no override of the landing contract, which `demo` fails.
    pub fn serving_enforcing_contract(tag: &str, extra: &[(&str, &str)]) -> FilingStore {
        FilingStore::served(tag, extra, false, " ready after ").with_runner()
    }

    fn served(
        tag: &str,
        extra: &[(&str, &str)],
        override_contract: bool,
        said: &str,
    ) -> FilingStore {
        let dir = TempDir::new(tag);
        let scheduler = dir.join("scheduler.sock");
        let listener = UnixListener::bind(&scheduler).expect("a socket");
        std::thread::spawn(move || answer_status(listener));
        let socket = dir.join("lc.sock");
        let served = [
            ("SPIRA_LC_SOCKET", socket.display().to_string()),
            ("SPIRA_RUNTIME_SOCKET", scheduler.display().to_string()),
        ];
        let declared: Vec<(&str, &str)> = served
            .iter()
            .map(|(k, v)| (*k, v.as_str()))
            .chain(extra.iter().copied())
            .collect();
        let mut store = FilingStore::build(dir, tag, &declared);
        store.override_contract = override_contract;
        store.socket = socket;
        store.start("serve", Some(said));
        clock_relay::interpose(&store.socket, store.cuts.clone());
        store
    }

    fn with_runner(mut self) -> FilingStore {
        self.start("work-run", None);
        self
    }

    /// Stops the server a [`serving`](Self::serving) store started and starts another, returning
    /// once its stderr holds `said`.
    pub fn restart_serve(&mut self, said: &str) {
        let mut old = self.children.remove(0);
        let _ = old.kill();
        let _ = old.wait();
        std::fs::remove_file(&self.socket).expect("the served socket");
        self.start("serve", Some(said));
        clock_relay::interpose(&self.socket, self.cuts.clone());
    }

    /// Declares `key` as `value` in the fixture's config and serves again under it.
    pub fn redeclare(&mut self, key: &str, value: &str) {
        declare(&self.toml, key, value);
        self.restart_serve(" ready after ");
    }

    /// [`command`](Self::command) for a client whose config names `socket` as the service's:
    /// a copy of the fixture's, so the service itself is not served again.
    pub fn command_via(&self, program: &Path, socket: &Path, declared: &[(&str, &str)]) -> Command {
        let copy = self.dir.join("client.toml");
        std::fs::copy(&self.toml, &copy).expect("the client config");
        declare(&copy, "SPIRA_LC_SOCKET", &socket.display().to_string());
        for (key, value) in declared {
            declare(&copy, key, value);
        }
        let mut c = self.command(program);
        c.env("SPIRA_TOML", &copy);
        c
    }

    /// Every answer the clock gave a request of this store, as `(verb, what it said)`.
    pub fn clock_cuts(&self) -> Vec<(String, Clock)> {
        self.cuts.read().clone()
    }

    /// Blocks until the server has given `verb` the `kind` answer.
    pub fn await_clock_cut(&self, verb: &str, kind: Clock) {
        self.await_clock_cuts(0, verb, kind);
    }

    /// [`await_clock_cut`](Self::await_clock_cut), past the first `from` answers the clock gave.
    pub fn await_clock_cuts(&self, from: usize, verb: &str, kind: Clock) {
        self.cuts.wait(clock_relay::CAP, |seen| {
            seen.iter()
                .skip(from)
                .any(|(v, k)| v == verb && *k == kind)
                .then_some(())
                .ok_or_else(|| format!("the server never gave `{verb}` {kind:?}; it gave {seen:?}"))
        });
    }

    /// Blocks until the server has given `verb` the `kind` answer `count` times.
    pub fn await_clock_cut_count(&self, verb: &str, kind: Clock, count: usize) {
        self.cuts.wait(clock_relay::CAP, |seen| {
            let given = seen.iter().filter(|(v, k)| v == verb && *k == kind).count();
            (given >= count)
                .then_some(())
                .ok_or_else(|| format!("`{verb}` was given {kind:?} {given} of {count} times"))
        });
    }

    /// Stops the content store's server until the answer drops.
    pub fn pause_content(&self) -> Stalled {
        Stalled::stop(self.dolt_pid)
    }

    /// Makes `name`, a file of the fixture, hold whoever next reads it.
    pub fn hold_file(&self, name: &str) -> HeldFile {
        let path = self.dir.join(name);
        let text = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        std::fs::remove_file(&path).unwrap();
        let c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: mkfifo reads a NUL-terminated path this fixture owns.
        let made = unsafe { libc::mkfifo(c.as_ptr(), 0o600) };
        assert_eq!(
            made,
            0,
            "mkfifo {name}: {}",
            std::io::Error::last_os_error()
        );
        HeldFile { path, text }
    }

    /// The store with nothing serving it: each `spira-lc` run opens it itself.
    pub fn unserved(tag: &str, extra: &[(&str, &str)]) -> FilingStore {
        FilingStore::build(TempDir::new(tag), tag, extra)
    }

    fn build(dir: TempDir, tag: &str, extra: &[(&str, &str)]) -> FilingStore {
        crate::pinned_tools_in(&dir.join("home"));
        let up = output(
            Command::new(crate::bin_exe("testenv"))
                .args(["testdb", "up", "--tag", tag, "--dolt"])
                .arg(dolt().expect("no dolt: set TESTDB_DOLT or put it on PATH"))
                .arg("--schema")
                .arg(crate::manifest_dir().join("../spira-lc/beads-schema.sql"))
                .arg("--root")
                .arg(dir.join("db")),
        );
        let said = text(&up.stdout);
        assert!(up.status.success(), "testdb up: {said}{}", text(&up.stderr));
        let value = |key: &str| {
            said.lines()
                .find_map(|l| l.strip_prefix(&format!("{key}=")))
                .unwrap_or_default()
                .to_string()
        };
        let fixture = value("TESTDB_FIXTURE");
        for sub in ["run", "home", "release/bin", "repo"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        symlink(home(), dir.join("release/spira")).unwrap();
        for bin in ["bead", "spira-lc", "spira-config"] {
            symlink(crate::bin_exe(bin), dir.join("release/bin").join(bin)).unwrap();
        }
        let path = |p: &str| dir.join(p).display().to_string();
        std::fs::write(
            dir.join("repos"),
            format!("demo|{}|push|local/main||true|self\n", path("repo")),
        )
        .unwrap();
        std::fs::write(
            dir.join("guards"),
            "law-fixture | refuse | forbidden phrase\n",
        )
        .unwrap();
        let declared = [
            ("SPIRA_DB", value("TESTDB_DIR")),
            ("SPIRA_BEADS_SQL_HOST", "127.0.0.1".into()),
            ("SPIRA_BEADS_SQL_PORT", value("TESTDB_SERVER_PORT")),
            ("SPIRA_BEADS_SQL_USER", "spira_lc_ro".into()),
            ("SPIRA_BEADS_SQL_PASSWORD_FILE", path("reader.credential")),
            (
                "SPIRA_BEADS_SQL_WRITER_PASSWORD_FILE",
                path("writer.credential"),
            ),
            (
                "SPIRA_RUNES_DIR",
                home().join("runes").display().to_string(),
            ),
            ("SPIRA_STATUTE_GUARDS", path("guards")),
            ("SPIRA_WORKSPACES", dir.path().display().to_string()),
            ("SPIRA_RUN", path("run")),
            ("SPIRA_LC_STORE_PATH", path("control.db")),
            ("SPIRA_REPO_MAP", path("repos")),
            ("SPIRA_HOME_REPO", "elsewhere".into()),
            ("SPIRA_OPERATOR_ACTOR", "pat".into()),
            ("SPIRA_VICTORIALOGS_URL", "http://127.0.0.1:9".into()),
        ];
        let declared: Vec<(&str, &str)> = declared
            .iter()
            .map(|(k, v)| (*k, v.as_str()))
            .chain(extra.iter().copied())
            .collect();
        let toml = crate::config_fixture::fixture(&home(), &dir, &declared);
        let store = FilingStore {
            socket: PathBuf::new(),
            dir,
            toml,
            fixture,
            database: value("TESTDB_DIR"),
            port: value("TESTDB_SERVER_PORT"),
            children: vec![],
            override_contract: true,
            dolt_pid: value("TESTDB_SERVER_PID")
                .parse()
                .expect("testdb names its server"),
            cuts: Cuts::new(Signal::new(Vec::new())),
        };
        for verb in [
            "admin-create-store",
            "admin-provision-reader",
            "admin-provision-writer",
        ] {
            store.ok(&[verb]);
        }
        store
    }

    /// Commits `brief` as `demo`'s product brief on its landing ref.
    pub fn write_brief(&self, brief: &str) {
        let repo = self.dir.join("repo");
        std::fs::create_dir_all(repo.join(".spira")).expect("the brief's directory");
        std::fs::write(repo.join(".spira/product.md"), brief).expect("the brief is written");
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["add", "-A"],
            &["commit", "-q", "-m", "brief"],
            &["update-ref", "refs/remotes/local/main", "HEAD"],
        ] {
            #[allow(
                clippy::disallowed_methods,
                reason = "test scaffolding: no scheduler task starts it"
            )]
            let done = Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args)
                .status()
                .expect("git runs");
            assert!(done.success(), "git {args:?}");
        }
    }

    /// The config the store is served under, for a client run in this process.
    pub fn toml(&self) -> &Path {
        &self.toml
    }

    /// The fixture's own directory: `repo`, `repos`, `release`, `home` and `run` are under it.
    pub fn dir(&self) -> &TempDir {
        &self.dir
    }

    /// The beads database the store reads content from, and the port its server listens on.
    pub fn database(&self) -> (&str, u16) {
        (
            &self.database,
            self.port.parse().expect("testdb names its port"),
        )
    }

    /// Closes `id`'s content row in the content store, leaving its lifecycle row as it is.
    pub fn close_content_row(&self, id: &str) {
        self.content_sql(&format!(
            "UPDATE issues SET status = 'closed' WHERE id = '{id}'"
        ));
    }

    /// Runs `statement` on the content store, past everything that serves it.
    pub fn content_sql(&self, statement: &str) {
        let metadata = std::fs::read(Path::new(&self.database).join(".beads/metadata.json"))
            .expect("the workspace names its database");
        let metadata: serde_json::Value = serde_json::from_slice(&metadata).expect("json");
        let name = metadata["dolt_database"].as_str().expect("a database name");
        let out = output(Command::new(dolt().expect("no dolt")).args([
            "--host",
            "127.0.0.1",
            "--port",
            &self.port,
            "--no-tls",
            "-u",
            "root",
            "-p",
            "",
            "--use-db",
            name,
            "sql",
            "-q",
            statement,
        ]));
        assert!(out.status.success(), "{statement}: {}", text(&out.stderr));
    }

    /// The socket the store is served on.
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// Starts `spira-lc <verb>`, returning once its stderr holds `ready`.
    fn start(&mut self, verb: &str, ready: Option<&str>) {
        #[allow(
            clippy::disallowed_methods,
            reason = "test scaffolding: no scheduler task starts it"
        )]
        let mut child = self
            .command(&crate::bin_exe("spira-lc"))
            .arg(verb)
            .stderr(Stdio::piped())
            .spawn()
            .expect("spira-lc runs");
        let mut stderr = BufReader::new(child.stderr.take().unwrap());
        let (mut said, mut line) = (String::new(), String::new());
        while let Some(ready) = ready.filter(|r| !line.contains(r)) {
            line.clear();
            assert!(
                stderr.read_line(&mut line).expect("stderr reads") > 0,
                "{verb} ended before it said {ready:?}: {said}"
            );
            said.push_str(&line);
        }
        std::thread::spawn(move || std::io::copy(&mut stderr, &mut std::io::stderr()));
        self.children.push(child);
    }

    /// `program` in the fixture's own environment and no other.
    pub fn command(&self, program: &Path) -> Command {
        let bins = crate::bin_exe("bead");
        let mut c = Command::new(program);
        c.env_clear()
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    bins.parent().expect("a bin dir").display(),
                    std::env::var("PATH").unwrap_or_default()
                ),
            )
            .env("SPIRA_TOML", &self.toml)
            .env("SPIRA_HOME", home())
            .env("SPIRA_RELEASE", self.dir.join("release"))
            .env("SPIRA_REPO_MAP", self.dir.join("repos"))
            .env("SPIRA_LC_BIN", crate::bin_exe("spira-lc"))
            .env("HOME", self.dir.join("home"))
            .env("TMPDIR", self.dir.path());
        if self.override_contract {
            c.env("BEAD_CONTRACT_CONSIDERED", "a fixture repository");
        }
        c
    }

    /// What `make`'s command answered once the code, not a clock, answered it. A served store's
    /// relay sees to that for what crosses the socket; with nothing serving, the guard is timed in
    /// the command's own process and a `spira-lc content` command it refused is run again.
    pub fn run(&self, make: impl Fn() -> Command) -> Output {
        clock_relay::rerun(make, clock_relay::CAP)
    }

    /// What `spira-lc <args>` printed; it must have succeeded.
    pub fn ok(&self, args: &[&str]) -> String {
        let out = self.run(|| {
            let mut c = self.command(&crate::bin_exe("spira-lc"));
            c.args(args);
            c
        });
        assert!(
            out.status.success(),
            "{args:?}: {}{}",
            text(&out.stdout),
            text(&out.stderr)
        );
        text(&out.stdout)
    }

    /// `bead.sh <args>` as the Concierge runs it by hand; it must have succeeded.
    pub fn concierge(&self, args: &[&str]) {
        let script = self.dir.join("release/spira/bead.sh");
        let out = self.run(|| {
            let mut c = self.command(&script);
            c.env("SPIRA_CONCIERGE", "1").args(args);
            c
        });
        assert!(out.status.success(), "{args:?}: {}", text(&out.stderr));
    }
}

impl Drop for FilingStore {
    fn drop(&mut self) {
        for child in self.children.iter_mut().rev() {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = output(Command::new(crate::bin_exe("testenv")).args([
            "testdb",
            "down",
            "--fixture",
            &self.fixture,
        ]));
    }
}
