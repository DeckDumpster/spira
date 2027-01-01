//! The real sccache and cargo around the shared server's unit. [`Unit`] stands in for the user
//! manager, running what [`server_unit_args`] asks for, on a port and store of the test's own.

use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::time::Duration;

use spira_config::build::{find_on, server_unit_args, Store, Wrapper};

struct World {
    dir: testkit::TempDir,
    sccache: PathBuf,
    port: u16,
}

impl World {
    fn new() -> World {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let w = World {
            dir: testkit::TempDir::new("cache-server"),
            sccache: find_on(&std::env::var("PATH").unwrap(), "sccache").expect("sccache on PATH"),
            port,
        };
        w.workspace();
        w
    }

    fn base_env(&self) -> Vec<(String, String)> {
        let mut env: Vec<(String, String)> = [
            "PATH",
            "HOME",
            "CARGO_HOME",
            "RUSTUP_HOME",
            "RUSTUP_TOOLCHAIN",
        ]
        .iter()
        .filter_map(|k| Some((k.to_string(), std::env::var(k).ok()?)))
        .collect();
        let under = |f: &str| self.dir.path().join(f).display().to_string();
        env.push(("SCCACHE_SERVER_PORT".into(), self.port.to_string()));
        env.push(("SCCACHE_DIR".into(), under("store")));
        env.push(("SCCACHE_CONF".into(), under("no-config")));
        env
    }

    fn command(&self, program: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut c = Command::new(program);
        c.env_clear().envs(self.base_env());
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
            "[workspace]\nmembers = [\"slow\", \"user\"]\nresolver = \"2\"\n",
        );
        for (name, more) in [
            ("slow", "[lib]\nproc-macro = true\n"),
            ("user", "[dependencies]\nslow = { path = \"../slow\" }\n"),
        ] {
            write(
                &format!("{name}/Cargo.toml"),
                &format!(
                    "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{more}"
                ),
            );
        }
        let dir = self.dir.path().display();
        write(
            "slow/src/lib.rs",
            &format!(
                r#"#[proc_macro]
pub fn wait(_: proc_macro::TokenStream) -> proc_macro::TokenStream {{
    std::fs::write("{dir}/compiling", "").unwrap();
    for _ in 0..3000 {{
        if std::path::Path::new("{dir}/go").exists() {{
            return "pub fn waited() {{}}".parse().unwrap();
        }}
        std::thread::sleep(std::time::Duration::from_millis(20));
    }}
    panic!("never told to go");
}}
"#
            ),
        );
        write("user/src/lib.rs", "slow::wait!();\n");
    }

    fn go(&self) {
        std::fs::write(self.dir.path().join("go"), "").unwrap();
    }

    /// `cargo build` with the variables a harness build gets on a host with a shared store.
    fn build(&self, without: &[&str]) -> Child {
        let store = Store {
            endpoint: "http://127.0.0.1:1".into(),
            key_prefix: "/".into(),
        };
        let mut vars = Wrapper::Sccache(self.sccache.clone()).vars(Some(&store));
        vars.retain(|(k, _)| !without.contains(&k.as_str()));
        self.command(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
            .envs(vars)
            .env("CARGO_INCREMENTAL", "0")
            .args(["build", "--offline"])
            .current_dir(self.dir.path().join("ws"))
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    }

    fn until_compiling(&self, build: &mut Child) {
        until("the compile to start", || {
            assert!(build.try_wait().unwrap().is_none(), "the build ended early");
            self.dir.path().join("compiling").exists()
        });
    }

    /// Whether any server holds this test's port: one at a time can.
    fn listening(&self) -> bool {
        std::net::TcpStream::connect(("127.0.0.1", self.port)).is_ok()
    }

    fn server(&self) -> Command {
        let mut c = self.command(&self.sccache);
        c.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        c
    }

    fn unit(&self) -> Unit<'_> {
        let store = Store {
            endpoint: "http://127.0.0.1:1".into(),
            key_prefix: "/".into(),
        };
        let mut args = server_unit_args(&self.sccache, &store, self.dir.path());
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
        let _ = self.server().arg("--stop-server").status();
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
    fn start(&mut self) {
        let command = |program: &str| {
            let mut c = self.world.command(program);
            c.envs(self.setenv.iter().cloned())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            c
        };
        let _ = command(&self.pre[0]).args(&self.pre[1..]).status().unwrap();
        self.child = Some(command(&self.exec).process_group(0).spawn().unwrap());
    }

    /// The whole group, as a unit's cgroup is: the server and the compilers under it.
    fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            // SAFETY: a plain signal to the group this unit made for its own child.
            unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
            let _ = child.wait();
        }
    }

    /// `Restart=always`, until the unit's process lives and its port answers.
    fn up(&mut self) {
        until("the unit's server to answer", || {
            let Some(child) = self.child.as_mut() else {
                self.start();
                return false;
            };
            if child.try_wait().unwrap().is_some() {
                self.child = None;
                return false;
            }
            self.world.listening()
        });
    }

    /// With the unit stopped nothing answers: the one server there was is the unit's.
    fn assert_holds_the_port(mut self) {
        assert!(self.child.as_mut().unwrap().try_wait().unwrap().is_none());
        assert!(self.world.listening());
        self.stop();
        until("the port to fall silent", || !self.world.listening());
    }
}

impl Drop for Unit<'_> {
    fn drop(&mut self) {
        self.stop();
    }
}

/// A wait with no bound of its own: the test runner's deadline ends one that never comes.
fn until(what: &str, mut done: impl FnMut() -> bool) {
    eprintln!("waiting for {what}");
    while !done() {
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn succeeded(build: Child) -> String {
    let Output { status, stderr, .. } = build.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&stderr).into_owned();
    assert!(status.success(), "{stderr}");
    stderr
}

#[test_id(tc4wq7n)]
#[test]
fn a_build_compiling_through_the_unit_survives_its_restart_and_leaves_only_the_units_server() {
    let w = World::new();
    let mut unit = w.unit();
    unit.up();
    let mut build = w.build(&[]);
    w.until_compiling(&mut build);
    unit.stop();
    unit.up();
    w.go();
    let said = succeeded(build);
    assert!(
        said.contains("compiling locally instead"),
        "the restart cut no compile: {said}"
    );
    unit.assert_holds_the_port();
}

#[test_id(tm9h2dk)]
#[test]
fn a_stray_server_on_the_port_gives_way_to_the_units_and_its_compile_does_not_fail() {
    let w = World::new();
    let mut stray = w
        .server()
        .env("SCCACHE_START_SERVER", "1")
        .env("SCCACHE_NO_DAEMON", "1")
        .env("SCCACHE_IDLE_TIMEOUT", "0")
        .spawn()
        .unwrap();
    until("the stray to answer", || w.listening());
    let mut build = w.build(&[]);
    w.until_compiling(&mut build);
    let mut unit = w.unit();
    unit.start();
    w.go();
    succeeded(build);
    until("the stray to exit", || stray.try_wait().unwrap().is_some());
    unit.up();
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
    // (Nor the stand-in store, which no server could start on.)
    succeeded(w.build(&[
        spira_config::build::NO_SERVER.0,
        "SCCACHE_WEBDAV_ENDPOINT",
        "SCCACHE_WEBDAV_KEY_PREFIX",
    ]));
    assert!(w.listening());
}
