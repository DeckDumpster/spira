//! The real sccache and cargo around the shared server's unit. [`Unit`] stands in for the user
//! manager, running what [`server_unit_args`] asks for, on a port and store of the test's own.

use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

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

    /// The processes serving this test's port.
    fn servers(&self) -> Vec<u32> {
        let port = format!("SCCACHE_SERVER_PORT={}", self.port);
        std::fs::read_dir("/proc")
            .unwrap()
            .flatten()
            .filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok())
            .filter(|pid| {
                let env = std::fs::read(format!("/proc/{pid}/environ")).unwrap_or_default();
                let has = |want: &str| env.split(|b| *b == 0).any(|v| v == want.as_bytes());
                has(&port) && has("SCCACHE_START_SERVER=1")
            })
            .collect()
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
        for pid in self.servers() {
            // SAFETY: a plain signal to a server this test's own port identifies.
            unsafe { libc::kill(pid as i32, libc::SIGKILL) };
        }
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

    /// `Restart=always`, until the unit's server is the only one and answers.
    fn up(&mut self) {
        until("the unit's server to hold the port alone", || {
            let Some(child) = self.child.as_mut() else {
                self.start();
                return false;
            };
            if child.try_wait().unwrap().is_some() {
                self.child = None;
                return false;
            }
            let id = child.id();
            self.world.servers() == [id]
                && std::net::TcpStream::connect(("127.0.0.1", self.world.port)).is_ok()
        });
    }

    fn pid(&self) -> u32 {
        self.child.as_ref().unwrap().id()
    }
}

impl Drop for Unit<'_> {
    fn drop(&mut self) {
        self.stop();
    }
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(
            start.elapsed() < Duration::from_secs(60),
            "waited for {what}"
        );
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
    assert_eq!(w.servers(), [unit.pid()]);
}

#[test_id(tm9h2dk)]
#[test]
fn a_stray_server_on_the_port_gives_way_to_the_units_and_its_compile_does_not_fail() {
    let w = World::new();
    let out = w
        .command(&w.sccache)
        .env("SCCACHE_IDLE_TIMEOUT", "0")
        .arg("--start-server")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let stray = w.servers();
    assert_eq!(stray.len(), 1, "{stray:?}");
    let mut build = w.build(&[]);
    w.until_compiling(&mut build);
    let mut unit = w.unit();
    unit.start();
    w.go();
    succeeded(build);
    unit.up();
    assert!(!w.servers().contains(&stray[0]));
}

#[test_id(tz5r8fb)]
#[test]
fn a_build_while_the_unit_is_stopped_compiles_uncached_and_starts_no_server() {
    let w = World::new();
    w.go();
    let said = succeeded(w.build(&[]));
    assert!(said.contains("a-build-starts-no-server"), "{said}");
    assert_eq!(w.servers(), Vec::<u32>::new());
    // What `doctor` asks.
    let out = w.command(&w.sccache).arg("--show-stats").output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(w.servers(), Vec::<u32>::new());
    // Without the guard the same build does start one, and it is found.
    std::fs::remove_dir_all(w.dir.path().join("ws/target")).unwrap();
    // (Nor the stand-in store, which no server could start on.)
    succeeded(w.build(&[
        spira_config::build::NO_SERVER.0,
        "SCCACHE_WEBDAV_ENDPOINT",
        "SCCACHE_WEBDAV_KEY_PREFIX",
    ]));
    assert_eq!(w.servers().len(), 1);
}
