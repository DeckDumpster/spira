//! The real sccache and cargo around the shared server's unit. [`Unit`] stands in for the user
//! manager, running what [`server_unit_args`] asks for, on a socket and store of the test's own.
//! A port would have to be picked before the server binds it, and could be taken in between.
#![cfg(target_os = "linux")]

use std::cell::RefCell;
use std::io::Read;
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::thread::JoinHandle;

use spira_config::build::{find_on, server_unit_args, Store, Wrapper};

/// Read at run time: a path baked in is the compiling host's.
fn cargo() -> PathBuf {
    std::env::var_os("CARGO")
        .map(PathBuf::from)
        .or_else(|| find_on(&std::env::var("PATH").ok()?, "cargo"))
        .expect("CARGO, or cargo on PATH")
}

struct World {
    dir: testkit::TempDir,
    sccache: PathBuf,
    /// Where a server says it is up (`SCCACHE_STARTUP_NOTIFY`).
    ready: UnixListener,
    /// Where a compile of the workspace calls in, and stays until its connection is closed.
    compiles: UnixListener,
    held: RefCell<Vec<UnixStream>>,
}

fn store() -> Store {
    Store {
        endpoint: "http://127.0.0.1:1".into(),
        key_prefix: "/".into(),
    }
}

impl World {
    fn new() -> World {
        let dir = testkit::TempDir::new("cache-server");
        let listen = |name: &str| UnixListener::bind(dir.path().join(name)).unwrap();
        let (ready, compiles) = (listen("ready"), listen("compiles"));
        let w = World {
            sccache: find_on(&std::env::var("PATH").unwrap(), "sccache").expect("sccache on PATH"),
            dir,
            ready,
            compiles,
            held: RefCell::default(),
        };
        w.require_sccache();
        w.workspace();
        w
    }

    /// The release whose behaviour these tests are about, or a later one.
    fn require_sccache(&self) {
        let out = self
            .command(&self.sccache)
            .arg("--version")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stdout).into_owned();
        let mut parts = said.trim().trim_start_matches("sccache ").split('.');
        let mut number = || parts.next().and_then(|n| n.parse::<u32>().ok());
        assert!(
            (number(), number()) >= (Some(0), Some(21)),
            "sccache 0.21.0 or later is needed, found {said:?}"
        );
    }

    fn path(&self, name: &str) -> String {
        self.dir.path().join(name).display().to_string()
    }

    /// Everything a process here sees: this test's directory and the toolchain running it,
    /// nothing else of the caller's.
    fn command(&self, program: impl AsRef<std::ffi::OsStr>) -> Command {
        let cargo = cargo();
        let toolchain = cargo.parent().unwrap();
        let mut c = Command::new(program);
        c.env_clear()
            .env(
                "PATH",
                format!(
                    "{}:{}:{}",
                    toolchain.display(),
                    system_paths::USR_BIN,
                    system_paths::BIN
                ),
            )
            .env("HOME", self.path("home"))
            .env("CARGO_HOME", self.path("cargo-home"))
            .env("SCCACHE_SERVER_UDS", self.path("sccache"))
            .env("SCCACHE_DIR", self.path("store"))
            .env("SCCACHE_CONF", self.path("no-config"));
        c
    }

    /// A library whose compile waits, inside whichever rustc runs it, until [`World::go`].
    fn workspace(&self) {
        let write = |file: &str, text: &str| {
            let p = self.dir.path().join("ws").join(file);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        };
        write(
            "Cargo.toml",
            "[workspace]\nmembers = [\"after\", \"slow\", \"user\"]\nresolver = \"2\"\n",
        );
        for (name, more) in [
            ("slow", "[lib]\nproc-macro = true\n"),
            ("user", "[dependencies]\nslow = { path = \"../slow\" }\n"),
            ("after", "[dependencies]\nuser = { path = \"../user\" }\n"),
        ] {
            write(
                &format!("{name}/Cargo.toml"),
                &format!(
                    "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{more}"
                ),
            );
        }
        let compiles = self.path("compiles");
        write(
            "slow/src/lib.rs",
            &format!(
                r#"use std::io::{{Read, Write}};

#[proc_macro]
pub fn wait(_: proc_macro::TokenStream) -> proc_macro::TokenStream {{
    let mut test = std::os::unix::net::UnixStream::connect("{compiles}").unwrap();
    // `go` may have closed its end already.
    let _ = test.write_all(b"c");
    let _ = test.read(&mut [0]);
    "pub fn waited() {{}}".parse().unwrap()
}}
"#
            ),
        );
        write("user/src/lib.rs", "slow::wait!();\n");
        // Starts only once `user` has compiled.
        write("after/src/lib.rs", "pub use user::waited;\n");
    }

    /// Lets every compile finish, those waiting and those still to come.
    fn go(&self) {
        self.held.borrow_mut().clear();
        let compiles = self.compiles.try_clone().unwrap();
        std::thread::spawn(move || compiles.incoming().for_each(drop));
    }

    /// `cargo build` with the variables a harness build gets on a host with a shared store.
    fn build(&self, without: &[&str]) -> JoinHandle<Output> {
        let mut vars = Wrapper::Sccache(self.sccache.clone()).vars(Some(&store()));
        // Nor the stand-in store, which no server could start on: a stray would go unseen.
        vars.retain(|(k, _)| !without.contains(&k.as_str()) && !k.starts_with("SCCACHE_WEBDAV_"));
        let build = self
            .command(cargo())
            .envs(vars)
            .env("CARGO_INCREMENTAL", "0")
            .args(["build", "--offline"])
            .current_dir(self.dir.path().join("ws"))
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let compiles = self.path("compiles");
        std::thread::spawn(move || {
            let out = build.wait_with_output().unwrap();
            // Says nothing: ends a wait for a compile that will now never call.
            drop(UnixStream::connect(compiles));
            out
        })
    }

    fn until_compiling(&self) {
        let (mut compile, _) = self.compiles.accept().unwrap();
        let called = compile.read(&mut [0]).unwrap();
        assert_eq!(called, 1, "the build ended before its compile started");
        self.held.borrow_mut().push(compile);
    }

    /// Blocks until a server reports how its start went: false when the socket was still held.
    fn until_serving(&self) -> bool {
        let (mut server, _) = self.ready.accept().unwrap();
        let mut status = Vec::new();
        server.read_to_end(&mut status).unwrap();
        // A length, then the variant's number: `Ok` or `AddrInUse`.
        match status.get(4..8) {
            Some([0, 0, 0, 0]) => true,
            Some([0, 0, 0, 1] | [1, 0, 0, 0]) => false,
            _ => panic!("the server did not start: {status:?}"),
        }
    }

    fn listening(&self) -> bool {
        UnixStream::connect(self.path("sccache")).is_ok()
    }

    /// A server that runs as the unit's child does: in the foreground, until told to stop.
    fn server(&self, program: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut c = self.command(program);
        c.env("SCCACHE_STARTUP_NOTIFY", self.path("ready"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        c
    }

    fn compile_requests(&self) -> u64 {
        let out = self
            .command(&self.sccache)
            .args(["--show-stats", "--stats-format", "json"])
            .output()
            .unwrap();
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        v["stats"]["compile_requests"].as_u64().unwrap()
    }

    fn unit(&self) -> Unit<'_> {
        let mut args = server_unit_args(&self.sccache, &store(), self.dir.path());
        let exec = args.pop().unwrap();
        let setenv = args
            .iter()
            .filter_map(|a| a.strip_prefix("--setenv=")?.split_once('='))
            // No store backend here: the unit's server keeps to the test's directory.
            .filter(|(k, _)| !k.starts_with("SCCACHE_WEBDAV_"))
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let pre = args
            .iter()
            .find_map(|a| a.strip_prefix("--property=ExecStartPre=-"))
            .expect("the unit clears its port before it starts")
            .split(' ')
            .map(String::from)
            .collect();
        Unit {
            world: self,
            pre,
            exec,
            setenv,
            child: None,
        }
    }
}

impl Drop for World {
    fn drop(&mut self) {
        self.go();
        let _ = self.command(&self.sccache).arg("--stop-server").output();
    }
}

struct Unit<'a> {
    world: &'a World,
    pre: Vec<String>,
    exec: String,
    setenv: Vec<(String, String)>,
    child: Option<Child>,
}

impl Unit<'_> {
    /// `ExecStartPre`, then the server, again as `Restart=always` would until one serves: a
    /// server told to stop may answer before it has let go of the socket.
    fn start(&mut self) {
        for _ in 0..200 {
            let _ = self
                .world
                .command(&self.pre[0])
                .args(&self.pre[1..])
                .envs(self.setenv.iter().cloned())
                .output()
                .unwrap();
            let child = self.child.insert(
                self.world
                    .server(&self.exec)
                    .envs(self.setenv.iter().cloned())
                    .process_group(0)
                    .spawn()
                    .unwrap(),
            );
            if self.world.until_serving() {
                return;
            }
            let _ = child.wait();
        }
        panic!("the socket was still held after 200 starts of the unit");
    }

    /// The whole group, as a unit's cgroup is: the server and the compilers under it.
    fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            // SAFETY: a plain signal to the group this unit made for its own child.
            unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
            let _ = child.wait();
        }
    }

    /// With the unit stopped nothing answers: the one server there was is the unit's.
    fn assert_holds_the_port(mut self) {
        assert!(self.child.as_mut().unwrap().try_wait().unwrap().is_none());
        assert!(self.world.listening());
        self.stop();
        assert!(!self.world.listening());
    }
}

impl Drop for Unit<'_> {
    fn drop(&mut self) {
        self.stop();
    }
}

fn succeeded(build: JoinHandle<Output>) -> String {
    let Output { status, stderr, .. } = build.join().unwrap();
    let stderr = String::from_utf8_lossy(&stderr).into_owned();
    assert!(status.success(), "{stderr}");
    stderr
}

#[test_id(tc4wq7n)]
#[test]
fn a_build_compiling_through_the_unit_survives_its_restart_and_leaves_only_the_units_server() {
    let w = World::new();
    let mut unit = w.unit();
    unit.start();
    let build = w.build(&[]);
    w.until_compiling();
    unit.stop();
    w.go();
    let said = succeeded(build);
    assert!(
        said.contains("compiling locally instead"),
        "the restart cut no compile: {said}"
    );
    assert!(
        !w.listening(),
        "a compile with the unit away started a server"
    );
    unit.start();
    unit.assert_holds_the_port();
}

#[test_id(tm9h2dk)]
#[test]
fn a_stray_server_on_the_port_gives_way_to_the_units_and_its_compile_does_not_fail() {
    let w = World::new();
    let mut stray = w
        .server(&w.sccache)
        .env("SCCACHE_START_SERVER", "1")
        .env("SCCACHE_NO_DAEMON", "1")
        .env("SCCACHE_IDLE_TIMEOUT", "0")
        .spawn()
        .unwrap();
    assert!(w.until_serving(), "no stray");
    let build = w.build(&[]);
    w.until_compiling();
    assert!(w.compile_requests() > 0, "the compile is not the stray's");
    let mut unit = w.unit();
    unit.start();
    w.go();
    succeeded(build);
    stray.wait().unwrap();
    unit.assert_holds_the_port();
}

#[test_id(tz5r8fb)]
#[test]
fn a_build_while_the_unit_is_stopped_compiles_uncached_and_starts_no_server() {
    let w = World::new();
    w.go();
    let said = succeeded(w.build(&[]));
    assert!(said.contains("a-build-starts-no-server"), "{said}");
    assert!(!w.listening());
    // What `doctor` asks.
    let out = w.command(&w.sccache).arg("--show-stats").output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(!w.listening());
    // Without the guard the same build does start one, and it is found.
    std::fs::remove_dir_all(w.dir.path().join("ws/target")).unwrap();
    succeeded(w.build(&[spira_config::build::NO_SERVER.0]));
    assert!(w.listening());
}
