//! A private Dolt server and a port in front of it, for the binaries that serve against one.
#![allow(dead_code)] // each binary uses its own part

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::time::Duration;

/// The tool on this process's PATH, else on the harness's declared tool path (`spira.path`) or
/// the round VM's `~/spira-env/bin`. A tool found nowhere is `None`: the caller skips, as the
/// other real-tool integration tests do when their binary is absent.
pub fn tool(name: &str) -> Option<String> {
    let on = |dirs: &str| {
        dirs.split(':')
            .filter(|d| !d.is_empty())
            .map(|d| Path::new(d).join(name))
            .find(|p| p.is_file())
    };
    let declared = spira_config::process::cfg("SPIRA_PATH").unwrap_or_default();
    let env_bin = std::env::var("HOME")
        .map(|h| format!("{h}/spira-env/bin"))
        .unwrap_or_default();
    let found = on(&std::env::var("PATH").unwrap_or_default())
        .or_else(|| on(&declared))
        .or_else(|| on(&env_bin));
    found.map(|p| p.display().to_string())
}

fn report(text: &str, key: &str) -> String {
    text.lines()
        .find_map(|l| l.strip_prefix(&format!("{key}=")))
        .unwrap_or_default()
        .to_string()
}

pub struct Store {
    pub dir: testkit::TempDir,
    pub fixture: String,
    pub db: String,
    pub port: String,
    pub seeded: std::sync::atomic::AtomicU64,
}

impl Store {
    pub fn up() -> Option<Store> {
        Store::loading(&testkit::manifest_dir().join("beads-schema.sql"))
    }

    /// A private server holding no beads store: only the one empty database testdb makes.
    pub fn empty() -> Option<Store> {
        let dir = testkit::TempDir::new("lcw-empty");
        let schema = dir.join("empty.sql");
        std::fs::write(&schema, "SELECT 1;\n").unwrap();
        Store::loading(&schema)
    }

    pub fn loading(schema: &Path) -> Option<Store> {
        let dir = testkit::TempDir::new("lcw");
        let Some(dolt) = std::env::var("TESTDB_DOLT")
            .ok()
            .filter(|b| !b.is_empty())
            .or_else(|| tool("dolt"))
        else {
            eprintln!("SKIP: no dolt on PATH, spira.path or ~/spira-env/bin");
            return None;
        };
        let mut up = Command::new(testkit::bin_exe("testenv"));
        up.args(["testdb", "up", "--tag", "content-writes", "--dolt", &dolt])
            .arg("--schema")
            .arg(schema);
        let root = std::env::var("TESTDB_ROOT")
            .ok()
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| dir.join("db").display().to_string());
        up.args(["--root", &root]);
        let out = up.output().expect("testenv runs");
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(
            out.status.success(),
            "testdb up: {text}{}",
            String::from_utf8_lossy(&out.stderr)
        );
        Some(Store {
            dir,
            fixture: report(&text, "TESTDB_FIXTURE"),
            db: report(&text, "TESTDB_DIR"),
            port: report(&text, "TESTDB_SERVER_PORT"),
            seeded: Default::default(),
        })
    }

    /// A statement on the fixture's server as its root user: how a test plants state the writer
    /// never writes, such as a stale `is_blocked` flag, and settles it into a Dolt commit.
    /// `run_committer` commits this branch concurrently, so a test-side commit passes `--allow-empty`.
    pub fn sql(&self, statement: &str) {
        self.sql_said(statement);
    }

    pub fn sql_said(&self, statement: &str) -> String {
        self.dolt_sql(statement, &[])
    }

    pub fn dolt_sql(&self, statement: &str, format: &[&str]) -> String {
        let dolt = std::env::var("TESTDB_DOLT")
            .ok()
            .filter(|b| !b.is_empty())
            .or_else(|| tool("dolt"))
            .expect("dolt, as the store came up with it");
        let out = Command::new(dolt)
            .args([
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
                "sptest",
                "sql",
            ])
            .args(format)
            .args(["-q", statement])
            .output()
            .expect("dolt runs");
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.status.success(), "{statement}: {said}");
        said
    }

    /// Whether the store holds `id` as blocked: its flag, as every ready query reads it.
    pub fn is_blocked(&self, id: &str) -> bool {
        let said = self.dolt_sql(
            &format!("SELECT is_blocked FROM issues WHERE id = '{id}'"),
            &["-r", "csv"],
        );
        match said.lines().nth(1).map(str::trim) {
            Some("1") => true,
            Some("0") => false,
            _ => panic!("no flag for {id}: {said}"),
        }
    }

    /// A bead the writes land on, planted as a row: the writer under test is never its author.
    pub fn create_bead(&self) -> String {
        self.create_bead_under("sp")
    }

    pub fn create_bead_under(&self, prefix: &str) -> String {
        let id = format!(
            "{prefix}-seed{}",
            self.seeded
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        self.sql(&format!("INSERT INTO issues (id, title, description, design, acceptance_criteria, notes) VALUES ('{id}', 'a bead the writes land on', '', '', '', '')"));
        id
    }

    /// A gate bead holding `blocked`, planted as the rows a gate leaves.
    pub fn gate(&self, blocked: &str, await_type: &str, await_id: &str, timeout_ns: u64) -> String {
        let id = format!(
            "sp-gate{}",
            self.seeded
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        self.sql(&format!(
            "INSERT INTO issues (id, title, description, design, acceptance_criteria, notes, issue_type, await_type, await_id, timeout_ns, created_at) VALUES ('{id}', 'a gate', '', '', '', '', 'gate', '{await_type}', '{await_id}', {timeout_ns}, UTC_TIMESTAMP()); \
             INSERT INTO dependencies (id, issue_id, type, created_by, depends_on_issue_id) VALUES (UUID(), '{blocked}', 'blocks', 'test', '{id}'); \
             UPDATE issues SET is_blocked = 1 WHERE id = '{blocked}'"
        ));
        id
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        let _ = Command::new(testkit::bin_exe("testenv"))
            .args(["testdb", "down", "--fixture", &self.fixture])
            .output();
    }
}

/// A port in front of the store that refuses every connection until it is opened.
pub struct Gate {
    pub port: u16,
    store: String,
    /// How long each piece of the store's answers is held before it is passed on.
    pub slow_ms: std::sync::Arc<std::sync::atomic::AtomicU64>,
    open: Option<(
        std::sync::Arc<std::sync::atomic::AtomicBool>,
        std::thread::JoinHandle<()>,
    )>,
}

impl Gate {
    pub fn shut(store: &Store) -> Gate {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        Gate {
            port,
            store: format!("127.0.0.1:{}", store.port),
            slow_ms: Default::default(),
            open: None,
        }
    }

    pub fn open(&mut self) {
        let listener = std::net::TcpListener::bind(("127.0.0.1", self.port)).unwrap();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (stopped, store) = (stop.clone(), self.store.clone());
        let slow_ms = self.slow_ms.clone();
        let accepting = std::thread::spawn(move || {
            for client in listener.incoming() {
                if stopped.load(std::sync::atomic::Ordering::SeqCst) {
                    return;
                }
                let (client, server) = (
                    client.unwrap(),
                    std::net::TcpStream::connect(&store).unwrap(),
                );
                let answers = (
                    server.try_clone().unwrap(),
                    client.try_clone().unwrap(),
                    slow_ms.clone(),
                );
                for (from, to, slow) in [(client, server, Default::default()), answers] {
                    std::thread::spawn(move || pass_on(from, to, &slow));
                }
            }
        });
        self.open = Some((stop, accepting));
    }

    pub fn close(&mut self) {
        let Some((stop, accepting)) = self.open.take() else {
            return;
        };
        stop.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = std::net::TcpStream::connect(("127.0.0.1", self.port));
        accepting.join().unwrap();
    }
}

fn pass_on(mut from: TcpStream, mut to: TcpStream, slow_ms: &AtomicU64) {
    let mut piece = [0u8; 8192];
    while let Ok(n @ 1..) = from.read(&mut piece) {
        std::thread::sleep(Duration::from_millis(slow_ms.load(SeqCst))); // clock-safe: the slow server under test, not a wait for one
        if to.write_all(&piece[..n]).is_err() {
            break;
        }
    }
    let _ = to.shutdown(std::net::Shutdown::Both);
}
