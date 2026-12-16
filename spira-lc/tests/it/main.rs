//! `spira-lc` as a caller runs it: the built binary, a throwaway store and a throwaway config.
//! Nothing of the workspace is linked but `testkit` and `spira-test-id`.

#[macro_use]
extern crate spira_test_id;

mod change_verdict;
mod cli;
mod contract_burst;
mod contract_fix;
mod door;
mod events;
mod follow_up_pass;
mod hold;
mod issue_match;
mod issue_sourced;
mod lapsed_claim;
mod lc_backup_drill;
mod long_body;
mod refiling;
mod retire_ops;
mod review_plan;
mod seed;
mod serve;
mod served_clock;
mod store_outage;
mod submit;
mod submit_asks;
mod verbs;

use std::path::PathBuf;
use std::process::{Command, Output};
use testkit::TempDir;

/// One test's private world: a store path, a socket path, a config file and a home, all in one
/// temporary directory, and an environment that holds nothing else.
pub struct World {
    pub dir: TempDir,
    pub socket: PathBuf,
    pub store: PathBuf,
    pub runtime_socket: PathBuf,
    toml: PathBuf,
}

impl World {
    pub fn new(declare: &[(&str, &str)]) -> World {
        let dir = TempDir::new("spira-lc-it");
        let run = dir.join("run");
        std::fs::create_dir_all(&run).unwrap();
        std::fs::create_dir_all(dir.join("home")).unwrap();
        std::fs::create_dir_all(dir.join("release/bin")).unwrap();
        let socket = dir.join("lc.sock");
        let store = dir.join("control.db");
        let (workspaces, run_dir, store_path, sock) = (
            dir.display().to_string(),
            run.display().to_string(),
            store.display().to_string(),
            socket.display().to_string(),
        );
        let runtime_socket = dir.join("runtime.sock");
        let runtime = runtime_socket.display().to_string();
        let mut declared = vec![
            ("SPIRA_RUNTIME_SOCKET", runtime.as_str()),
            ("SPIRA_WORKSPACES", workspaces.as_str()),
            ("SPIRA_RUN", &run_dir),
            ("SPIRA_LC_STORE_PATH", &store_path),
            ("SPIRA_LC_SOCKET", &sock),
        ];
        declared.extend_from_slice(declare);
        let toml = testkit::config_fixture::fixture(&home(), &dir, &declared);
        World {
            dir,
            socket,
            store,
            runtime_socket,
            toml,
        }
    }

    /// `spira-lc <args>` with the world's environment and no other.
    pub fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(testkit::bin_exe("spira-lc"));
        cmd.args(args)
            .env_clear()
            .env("PATH", self.dir.join("release/bin"))
            .env("HOME", self.dir.join("home"))
            .env("SPIRA_TOML", &self.toml)
            .env("SPIRA_HOME", home())
            .env("SPIRA_RELEASE", self.dir.join("release"));
        cmd
    }

    pub fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().expect("spira-lc runs")
    }
}

pub fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// The scheduler's control socket, answering every request with one fixed document.
pub struct FakeControl;

impl FakeControl {
    pub fn answering(w: &World, doc: &'static str) -> FakeControl {
        use std::io::{BufRead, Write};
        let listener = std::os::unix::net::UnixListener::bind(&w.runtime_socket).unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut line = String::new();
                let _ = std::io::BufReader::new(&stream).read_line(&mut line);
                let frame = format!("{{\"exit_code\":0,\"len\":{}}}\n{doc}", doc.len());
                let _ = (&stream).write_all(frame.as_bytes());
            }
        });
        FakeControl
    }

    pub const RUNNING: &'static str =
        r#"{"at":1,"halted":false,"tasks":[{"name":"broker.exec","mode":"act"}]}"#;
}

/// `spira-lc serve` once it has said it is ready; ended with the test.
pub struct Server {
    child: std::process::Child,
}

impl Server {
    pub fn start(w: &World) -> Server {
        use std::io::BufRead;
        let created = w.run(&["admin-create-store"]);
        assert!(created.status.success(), "{}", text(&created.stderr));
        let mut child = w
            .command(&["serve"])
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("spira-lc serve runs");
        let mut stderr = std::io::BufReader::new(child.stderr.take().unwrap());
        let mut said = String::new();
        let mut line = String::new();
        while !line.contains(" ready after ") {
            line.clear();
            assert!(
                stderr.read_line(&mut line).expect("serve's stderr reads") > 0,
                "serve ended before it was ready: {said}"
            );
            said.push_str(&line);
        }
        std::thread::spawn(move || std::io::copy(&mut stderr, &mut std::io::sink()));
        Server { child }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The harness tree: `SPIRA_HOME`, else `$SPIRA_RELEASE/spira`.
fn home() -> PathBuf {
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty());
    match (var("SPIRA_HOME"), var("SPIRA_RELEASE")) {
        (Some(h), _) => PathBuf::from(h),
        (None, Some(r)) => PathBuf::from(r).join("spira"),
        _ => panic!("neither SPIRA_HOME nor SPIRA_RELEASE is set: run under `work test`"),
    }
}
