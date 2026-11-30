use std::io::Read;
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use spira_config::repos::Registry;

pub const PRODUCTION_LOCATORS: &[&str] = &["SPIRA_LC_PASSWORD_FILE", "SPIRA_LC_SOCKET", "SPIRA_RUN", "SPIRA_DB", "SPIRA_TOML"];
pub const MARKER: &str = spira_store::lc_call::SIM_WORLD_MARKER;
/// The world's landing ref: `repo.sim.base`, and the ref a LANDED bead's commit must reach.
pub const LANDING_BASE: &str = "local/main";
const CALL_DEADLINE: Duration = Duration::from_secs(120); // batch-job: git/tar/cp/testenv steps of building a world
const BUILD_DEADLINE: Duration = Duration::from_secs(3600); // batch-job: release build of the tree
/// A prebuilt release directory (shaped like `spira-releases/<sha>`: `bin/` and `spira/`) the
/// world runs instead of building one (sp-o4s4t4).
pub const RELEASE_ENV: &str = "SPIRA_SIM_RELEASE";
/// testenv's mark on every suite it runs (testenv/src/fixture.rs). It only ever widens the
/// refusal below, so a forged value can stop a build but never start one.
pub const TESTENV_ENV: &str = "SPIRA_IN_TESTENV";
/// Host-touching tools the loop calls by bare name at the end of a pass: `unit-ensure`
/// (re)installs the user's systemd units, `target-reap` removes shared build directories. In a
/// world each is `sim` invoked under that name, and does nothing. `spira-lint` is one too: the
/// dwarf's fast tier runs it over the diff, and a world's sparse checkout lacks the crates its
/// tree-wide rules judge (the commit hook puts the release's own on its PATH first and still runs).
pub const INERT_TOOLS: &[&str] = &["unit-ensure", "target-reap", "spira-lint"];
/// What the world's `SPIRA_CALL` runs: `sim` under this name, standing where `systemd-run` stands.
pub const CALL_TOOL: &str = "sim-call";
/// What the world's `SPIRA_LAUNCH` and `SPIRA_LAUNCH_CTL` run: `sim` under this name, standing
/// where `systemd-run` and `systemctl` stand for round-recert's launcher.
pub const LAUNCH_TOOL: &str = "sim-launch";

/// The world's `SPIRA_AGENT`: a launcher giving the stub agent the scenario and state paths the dwarf's restricted environment drops.
pub const AGENT_LAUNCHER: &str = "sim-dwarf-agent";

/// The script at [`AGENT_LAUNCHER`].
pub fn agent_launcher(agent: &Path, scenario: &Path, state: &Path) -> String {
    let q = |p: &Path| format!("'{}'", p.display().to_string().replace('\'', "'\\''"));
    format!("#!/bin/sh\nexport {}={} {}={}\nexec {} \"$@\"\n", crate::agent::SCENARIO_VAR, q(scenario), crate::agent::STATE_VAR, q(state), q(agent))
}
/// The release binaries the world itself calls; a prebuilt release without them is refused.
const RELEASE_BINS: &[&str] = &["bin/spira-config", "bin/spira-lc"];
/// The world's lifecycle service socket, under the world dir (sp-hq1v76).
const LC_SOCKET: &str = "lc.sock";
const HOME: &str = "home";
/// The file the legacy bash readers still require, with the one row the world registers.
const REGISTRY_ROWS: &str = "registry-rows";
/// The name the world's one repository is registered under (`repo.<name>` in its config).
pub const REPO_NAME: &str = "sim";
/// The land modes a world's repository may be registered under.
pub const MODES: &[&str] = &["push", "pr", "hold", "queue", "queue.forge", "queue.local"];
const DEFAULT_MODE: &str = "queue.local";
const DEFAULT_TRUNK: &str = "main";
/// Where the repositories beyond the world's own live: `repos/<name>/{work,origin.git}`.
const EXTRA_REPOS: &str = "repos";
/// The home every path in the complete fixture config is rooted at (spira-config/tests/fixtures).
const FIXTURE_HOME: &str = "fixture/userhome";
/// The PID world up recorded for the world's `spira-lc serve`; world down signals only it.
const LC_PID: &str = "lc-serve.pid";
const LC_LOG: &str = "lc-serve.log";
/// `sockaddr_un.sun_path` is 108 bytes with its NUL; a longer path cannot be bound.
const SUN_PATH_MAX: usize = 107;
const LC_READY_DEADLINE: Duration = Duration::from_secs(30); // batch-job: serve bind + first DB round trip
const LC_STOP_DEADLINE: Duration = Duration::from_secs(5); // batch-job: serve exit after SIGTERM
/// The PID world up recorded for the world's mosquitto; world down signals only it.
const BROKER_PID: &str = "broker.pid";
const BROKER_LOG: &str = "broker.log";
/// The program world up started the broker with.
const BROKER_PROGRAM: &str = "broker.program";
const BROKER_READY_DEADLINE: Duration = Duration::from_secs(30); // batch-job: mosquitto start to its READY=1
/// Every key declared: a process resolves its config only from a file that declares them all
/// (spira-config/src/process.rs), so the world's config starts from the complete fixture, read
/// from the harness tree the world is built from, and overrides each locator a world must own.
/// Its `lc_socket` is empty (direct mode) and is always overwritten below.
const CONFIG_BASE_PATH: &str = "spira/testlib/complete.toml";

/// One repository of a world: `<name>:<mode>[:<trunk>]`. The world's own repository (`sim`) is
/// always present, `queue.local` unless named; any other name is a repository of its own,
/// created empty with its trunk branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoSpec {
    pub name: String,
    pub mode: String,
    pub trunk: String,
}

impl RepoSpec {
    pub fn parse(spec: &str) -> Result<RepoSpec, String> {
        let bad = |why: &str| format!("usage: --repo {spec:?} is not <name>:<mode>[:<trunk>]: {why}");
        let parts: Vec<&str> = spec.split(':').collect();
        let (name, mode, trunk) = match parts.as_slice() {
            [n, m] => (*n, *m, DEFAULT_TRUNK),
            [n, m, t] => (*n, *m, *t),
            _ => return Err(bad("expected two or three fields")),
        };
        let word = |w: &str| !w.is_empty() && w.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_'));
        if !word(name) {
            return Err(bad("the name is lowercase letters, digits, - and _"));
        }
        if !MODES.contains(&mode) {
            return Err(bad(&format!("the mode is one of {}", MODES.join(", "))));
        }
        if !word(trunk) {
            return Err(bad("the trunk is a plain branch name"));
        }
        if name == REPO_NAME && trunk != DEFAULT_TRUNK {
            return Err(bad(&format!("the world's own repository keeps its {DEFAULT_TRUNK} trunk")));
        }
        Ok(RepoSpec { name: name.to_string(), mode: mode.to_string(), trunk: trunk.to_string() })
    }

    /// The ref its branches land on: a local branch for `queue.local`, the remote's trunk otherwise.
    pub fn base(&self) -> String {
        match self.mode.as_str() {
            "queue.local" => format!("local/{}", self.trunk),
            _ => format!("origin/{}", self.trunk),
        }
    }

    pub fn is_home(&self) -> bool {
        self.name == REPO_NAME
    }

    /// Its checkout inside `world`.
    pub fn work(&self, world: &Path) -> PathBuf {
        if self.is_home() { world.join("work") } else { world.join(EXTRA_REPOS).join(&self.name).join("work") }
    }

    pub fn origin(&self, world: &Path) -> PathBuf {
        if self.is_home() { world.join("origin.git") } else { world.join(EXTRA_REPOS).join(&self.name).join("origin.git") }
    }
}

/// The repositories of a world: the home repository first (as named, else `queue.local`), then
/// the others in the order given. A name given twice is refused.
pub fn repo_set(specs: &[RepoSpec]) -> Result<Vec<RepoSpec>, String> {
    let mut out: Vec<RepoSpec> = Vec::new();
    for s in specs {
        if out.iter().any(|o| o.name == s.name) {
            return Err(format!("usage: --repo names {} twice", s.name));
        }
        out.push(s.clone());
    }
    let home = match out.iter().position(RepoSpec::is_home) {
        Some(i) => out.remove(i),
        None => RepoSpec { name: REPO_NAME.to_string(), mode: DEFAULT_MODE.to_string(), trunk: DEFAULT_TRUNK.to_string() },
    };
    out.insert(0, home);
    Ok(out)
}

/// Where a world's release comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReleaseSource {
    /// `SPIRA_SIM_RELEASE`'s directory, canonical, used as is: no build.
    Prebuilt(PathBuf),
    /// A `release build` of the tree, cached by tree hash (the host only).
    Build,
}

/// Resolve the world's release before anything is built. Inside testenv an unset
/// `SPIRA_SIM_RELEASE` is refused: a cold workspace build alone outlasts the suite cap and is
/// an uncapped build on the shared host, so it is never done silently.
pub fn release_source(env: &dyn Fn(&str) -> Option<String>) -> Result<ReleaseSource, String> {
    let set = |k: &str| env(k).filter(|v| !v.is_empty());
    match set(RELEASE_ENV) {
        Some(dir) => prebuilt_release(Path::new(&dir)).map(ReleaseSource::Prebuilt),
        None if set(TESTENV_ENV).is_some() => Err(format!(
            "{RELEASE_ENV} is not set: inside testenv ({TESTENV_ENV} is set) a sim world runs a prebuilt release and never builds one; set {RELEASE_ENV}=<release dir with bin/ and spira/>, e.g. {RELEASE_ENV}=\"$SPIRA_RELEASE\""
        )),
        None => Ok(ReleaseSource::Build),
    }
}

/// Check that `dir` is a release (`bin/`, `spira/`, and the binaries a world calls) and return
/// it canonical, so the world's `release` link never depends on the caller's cwd.
pub fn prebuilt_release(dir: &Path) -> Result<PathBuf, String> {
    let shown = dir.display();
    let dir = dir.canonicalize().map_err(|e| format!("{RELEASE_ENV}={shown}: {e}"))?;
    for sub in ["bin", "spira"] {
        if !dir.join(sub).is_dir() {
            return Err(format!("{RELEASE_ENV}={shown} is not a release: it has no {sub}/"));
        }
    }
    for exe in RELEASE_BINS {
        if !dir.join(exe).is_file() {
            return Err(format!("{RELEASE_ENV}={shown} is not a release: it has no {exe}"));
        }
    }
    Ok(dir)
}

pub fn refuse_production(env: &dyn Fn(&str) -> Option<String>) -> Result<(), String> {
    let seen: Vec<&str> = PRODUCTION_LOCATORS
        .iter()
        .copied()
        .filter(|k| env(k).is_some_and(|v| !v.is_empty()))
        .collect();
    if seen.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "refusing to build a world while a production locator is set: {}; unset them (env -u {}) to build one, or build a pilgrim world with `sim world up --pilgrim`, which sets them aside itself",
            seen.join(", "),
            seen.join(" -u ")
        ))
    }
}

/// What `sim world up --pilgrim` does to its own environment before building: name the release
/// and set aside the production locators a pilgrim session always carries.
pub fn pilgrim_session_env(env: &dyn Fn(&str) -> Option<String>) -> (Vec<(&'static str, String)>, Vec<&'static str>) {
    let set = |k: &str| env(k).filter(|v| !v.is_empty());
    let sets = set("SPIRA_RELEASE").map(|r| (RELEASE_ENV, r)).into_iter().collect();
    let removes = PRODUCTION_LOCATORS.iter().copied().filter(|k| set(k).is_some()).collect();
    (sets, removes)
}

/// The beads store's schema, which `testdb up --schema` loads with dolt alone.
const BEADS_SCHEMA: &str = include_str!("../../../spira-lc/beads-schema.sql");

/// The `testenv` argv that brings up `world`'s Dolt fixture, its beads store built from the schema.
pub fn db_up_argv(world: &Path, env: &dyn Fn(&str) -> Option<String>) -> Result<Vec<String>, String> {
    let path = env("PATH").unwrap_or_default();
    let schema = world.join("beads-schema.sql");
    std::fs::write(&schema, BEADS_SCHEMA).map_err(|e| format!("{}: {e}", schema.display()))?;
    let dolt = on_path("dolt", &path).ok_or("dolt is not on PATH: a world's store is built on it")?;
    let mut argv: Vec<String> = ["testdb", "up", "--tag", "simworld", "--schema"].map(String::from).to_vec();
    argv.extend([schema.display().to_string(), "--dolt".to_string(), dolt.display().to_string(), "--root".to_string(), db_root(world, env).display().to_string()]);
    Ok(argv)
}

/// What a world needs from outside itself: a release build and a private Dolt server.
pub trait Steps {
    fn release(&self, repo: &Path, tree: &str, cache: &Path) -> Result<PathBuf, String>;
    fn db_up(&self, world: &Path) -> Result<String, String>;
    fn db_down(&self, fixture: &str) -> Result<(), String>;
    fn lifecycle(&self, release: &Path, fixture: &str, lifecycle: &Path, config: &Path) -> Result<(), String>;
    fn config_set(&self, release: &Path, file: &Path, key: &str, value: &str) -> Result<(), String>;
    fn config_set_all(&self, release: &Path, file: &Path, pairs: &[(String, String)]) -> Result<(), String> {
        pairs.iter().try_for_each(|(k, v)| self.config_set(release, file, k, v))
    }
    /// Create the world's empty control store at [`control_store`] with `spira-lc
    /// admin-create-store`, reading the world's config; the serve opens it, and opens no store
    /// that is not there.
    fn control_store(&self, release: &Path, world: &Path) -> Result<(), String>;
    /// Start the world's `spira-lc serve` on [`lc_socket`], write its PID to [`lc_pid_file`]
    /// as soon as it exists, and return once it answers a request.
    fn lc_serve(&self, world: &Path, fixture: &str) -> Result<(), String>;
    /// Stop the serve world up recorded as `pid`, only if `/proc/<pid>/cmdline` is that
    /// world's serve ([`is_world_serve`]); a PID that is gone or now another process is left alone.
    fn lc_stop(&self, world: &Path, pid: u32) -> Result<(), String>;
    /// Start the world's mosquitto on [`broker_socket`], write its PID to [`broker_pid_file`]
    /// as soon as it exists, and return once it reports ready.
    fn broker_up(&self, world: &Path) -> Result<(), String>;
    /// Stop the broker world up recorded as `pid`, only if `/proc/<pid>/cmdline` is that
    /// world's broker ([`is_world_broker`]); a PID that is gone or now another process is left alone.
    fn broker_stop(&self, world: &Path, pid: u32) -> Result<(), String>;
}

/// The world's declared environment: what every process run inside it inherits.
pub fn sim_env_text(dir: &Path, sim_exe: &Path, port: &str, fixture: &str) -> String {
    let run_dir = dir.join("run");
    let runner = dir.join("config/suite-runner");
    let gh_state = dir.join("gh");
    let bin = dir.join("bin");
    format!(
        "SPIRA_RUN={}\nSPIRA_HOME={}\nSPIRA_SIM_GATE_RUNNER={}\nSIM_GH_DIR={}\nSIM_BIN={}\nSIM_PROBE={}\n{}={}\nSPIRA_RELEASE={}\nSPIRA_LC_SOCKET={}\nSPIRA_LC_HOST=127.0.0.1\nSPIRA_LC_PORT={}\nSPIRA_LC_USER=root\nSIM_BEADS_DB={}\n{}={}\n{}={}\nSPIRA_BATCHER_POLL_SECS={}\nSPIRA_CALL={}\nSPIRA_LAUNCH={}\nSPIRA_LAUNCH_CTL={}\nXDG_RUNTIME_DIR={}\n{}={}\n",
        run_dir.display(),
        dir.join("release/spira").display(),
        runner.display(),
        gh_state.display(),
        bin.display(),
        probe_command(sim_exe, dir),
        crate::roundvm::WORLD_ENV,
        dir.display(),
        dir.join("release").display(),
        lc_socket(dir).display(),
        port,
        bead_db(fixture).display(),
        crate::agent::SCENARIO_VAR,
        dir.join("agent.scenario").display(),
        crate::agent::STATE_VAR,
        dir.join("agent-state").display(),
        BATCHER_POLL_SECS,
        bin.join(CALL_TOOL).display(),
        bin.join(LAUNCH_TOOL).display(),
        bin.join(LAUNCH_TOOL).display(),
        runtime_dir(dir).display(),
        spira_config::process::TOML_ENV,
        dir.join("config/sim.toml").display()
    )
}

/// The world's lifecycle socket.
pub fn lc_socket(world: &Path) -> PathBuf {
    world.join(LC_SOCKET)
}

/// Makes `world` a pilgrim world: its lifecycle service lets the pilgrim persona file, link and
/// close beads, which no production store does.
pub fn make_pilgrim_world(world: &Path) -> Result<(), String> {
    if !is_world(world) {
        return Err(format!("{} is not a sim world: a pilgrim marker is placed only beside a world's own socket", world.display()));
    }
    std::fs::write(spira_store::lc_call::pilgrim_world_marker(&lc_socket(world).display().to_string()), "").map_err(|e| e.to_string())
}

/// The world's control-plane store.
pub fn control_store(world: &Path) -> PathBuf {
    world.join("control.db")
}

/// Where world up records the PID of the world's `spira-lc serve`.
pub fn lc_pid_file(world: &Path) -> PathBuf {
    world.join(LC_PID)
}

/// The argv world up starts the world's serve with: the world's own release link, so the
/// command line names the world and no other world's serve (or production's) matches it.
pub fn serve_argv(world: &Path) -> Vec<String> {
    vec![
        world.join("release/bin/spira-lc").display().to_string(),
        "serve".to_string(),
        lc_socket(world).display().to_string(),
    ]
}

/// Whether a `/proc/<pid>/cmdline` (NUL-separated) is exactly this world's serve.
pub fn is_world_serve(cmdline: &[u8], world: &Path) -> bool {
    is_argv(cmdline, &serve_argv(world))
}

fn is_argv(cmdline: &[u8], want: &[String]) -> bool {
    let args: Vec<&[u8]> = cmdline.strip_suffix(&[0]).unwrap_or(cmdline).split(|b| *b == 0).collect();
    args.len() == want.len() && args.iter().zip(want).all(|(a, w)| *a == w.as_bytes())
}

/// The world's own MQTT broker socket.
pub fn broker_socket(world: &Path) -> PathBuf {
    world.join("run/broker.sock")
}

/// Where world up records the PID of the world's mosquitto.
pub fn broker_pid_file(world: &Path) -> PathBuf {
    world.join(BROKER_PID)
}

/// The broker a world runs: the pinned environment's `mosquitto` under `home`, never one found
/// on PATH. Refused, naming the path, when it is not there.
fn broker_program(home: &str) -> Result<String, String> {
    let program = format!("{}/mosquitto", spira_config::spira_env_bin(home));
    if !Path::new(&program).is_file() {
        return Err(format!("the world's broker needs {program}, which is not there"));
    }
    Ok(program)
}

/// The argv the world's broker is started with: `program` on a config inside the world.
pub fn broker_argv(program: &str, world: &Path) -> Vec<String> {
    vec![
        program.to_string(),
        "-c".to_string(),
        world.join("run").join(release::broker::CONF_FILE).display().to_string(),
    ]
}

/// Whether a `/proc/<pid>/cmdline` (NUL-separated) is exactly this world's broker.
pub fn is_world_broker(cmdline: &[u8], program: &str, world: &Path) -> bool {
    is_argv(cmdline, &broker_argv(program, world))
}

/// A world's socket path must fit `sun_path`; refused before anything is built.
pub fn check_socket_path(world: &Path) -> Result<(), String> {
    for (what, s) in [("lifecycle", lc_socket(world)), ("broker", broker_socket(world))] {
        let n = s.as_os_str().len();
        if n > SUN_PATH_MAX {
            return Err(format!("the world's {what} socket {} is {n} bytes, over the {SUN_PATH_MAX}-byte unix socket limit: use a shorter world dir", s.display()));
        }
    }
    Ok(())
}

extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
    fn waitpid(pid: i32, status: *mut i32, options: i32) -> i32;
}
const SIGTERM: i32 = 15;
const SIGKILL: i32 = 9;
const WNOHANG: i32 = 1;

/// Alive and not a zombie; reaps it first when it is this process's own child.
fn alive(pid: u32) -> bool {
    let mut status = 0;
    // SAFETY: waitpid with WNOHANG on a pid only reaps our own exited child; otherwise -1.
    unsafe { waitpid(pid as i32, &mut status, WNOHANG) };
    match std::fs::read_to_string(format!("{}/{pid}/stat", system_paths::PROC)) {
        Ok(stat) => stat.rsplit_once(')').and_then(|(_, rest)| rest.split_whitespace().next()).is_some_and(|st| st != "Z"),
        Err(_) => false,
    }
}

fn signal(pid: u32, sig: i32) {
    // SAFETY: kill(2) on one PID that was just checked to be this world's own process.
    unsafe { kill(pid as i32, sig) };
}

/// Send one request to the serve and read its reply: `Some(exit_code)` when it answered.
fn ask(socket: &Path, argv: &[&str]) -> Option<i64> {
    ask_body(socket, argv).map(|(code, _)| i64::from(code))
}

const PAGE_ROWS: usize = 1_000;

/// Every lifecycle row as one JSON array, read as pages by cursor through `ask`, which answers a
/// `list` argv with its stdout.
pub fn list_pages(ask: &mut dyn FnMut(&[&str]) -> Result<String, String>) -> Result<String, String> {
    let mut all: Vec<serde_json::Value> = Vec::new();
    loop {
        let limit = PAGE_ROWS.to_string();
        let after = all.last().and_then(|r| r["bead_id"].as_str()).map(str::to_string);
        let mut argv = vec!["list"];
        if let Some(a) = after.as_deref() {
            argv.extend(["--after", a]);
        }
        argv.extend(["--limit", &limit]);
        let page: Vec<serde_json::Value> = serde_json::from_str(ask(&argv)?.trim()).map_err(|e| format!("spira-lc list: not a JSON array: {e}"))?;
        let short = page.len() < PAGE_ROWS;
        all.extend(page);
        if short {
            return Ok(serde_json::Value::Array(all).to_string());
        }
    }
}

/// One request to a lifecycle serve, as the CLI's own socket client makes it: `(exit code, stdout)`.
pub fn ask_body(socket: &Path, argv: &[&str]) -> Option<(i32, String)> {
    use std::io::{BufRead, BufReader, Read, Write};
    let stream = std::os::unix::net::UnixStream::connect(socket).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    stream.set_write_timeout(Some(Duration::from_secs(5))).ok()?;
    writeln!(&stream, "{}", serde_json::to_string(argv).ok()?).ok()?;
    let mut reader = BufReader::new(&stream);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let resp: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
    let code = i32::try_from(resp.get("exit_code")?.as_i64()?).ok()?;
    let mut body = vec![0u8; usize::try_from(resp.get("len")?.as_u64()?).ok()?];
    reader.read_exact(&mut body).ok()?;
    Some((code, String::from_utf8(body).ok()?))
}

/// The real steps of a world.
pub struct ProcessSteps;

pub fn run(cmd: &mut Command, deadline: Duration) -> Result<String, String> {
    let name = format!("{:?}", cmd.get_program());
    let (status, stdout, stderr) = run_capture(cmd, deadline)?;
    if status.success() {
        Ok(stdout)
    } else {
        let why = if stderr.trim().is_empty() { stdout.trim() } else { stderr.trim() };
        Err(format!("{name}: {status}: {why}"))
    }
}

pub fn run_capture(cmd: &mut Command, deadline: Duration) -> Result<(std::process::ExitStatus, String, String), String> {
    run_capture_traced(cmd, deadline, None)
}

/// `run_capture`, and with `trace` set, the process tree the command spawned (`proctrace`).
pub fn run_capture_traced(cmd: &mut Command, deadline: Duration, trace: Option<(&Path, &str)>) -> Result<(std::process::ExitStatus, String, String), String> {
    let name = format!("{:?}", cmd.get_program());
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).stdin(Stdio::null());
    let mut child = cmd.spawn().map_err(|e| format!("{name}: {e}"))?;
    let tracer = trace.map(|_| crate::proctrace::start(child.id()));
    let mut out = child.stdout.take().ok_or("no stdout")?;
    let mut err = child.stderr.take().ok_or("no stderr")?;
    let t_out = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = out.read_to_string(&mut s);
        s
    });
    let t_err = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = err.read_to_string(&mut s);
        s
    });
    let start = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait().map_err(|e| e.to_string())? {
            break s;
        }
        if start.elapsed() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("{name}: no result within {}s", deadline.as_secs()));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let stdout = t_out.join().unwrap_or_default();
    let stderr = t_err.join().unwrap_or_default();
    if let (Some(t), Some((dir, label))) = (tracer, trace) {
        use std::io::Write;
        let text = crate::proctrace::render(label, &t.finish());
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join(crate::proctrace::TRACE_FILE)) {
            let _ = f.write_all(text.as_bytes());
        }
    }
    Ok((status, stdout, stderr))
}

pub fn git(repo: &Path, args: &[&str]) -> Result<String, String> {
    run(
        Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .env("GIT_AUTHOR_NAME", "sim")
            .env("GIT_AUTHOR_EMAIL", "sim@sim.invalid")
            .env("GIT_COMMITTER_NAME", "sim")
            .env("GIT_COMMITTER_EMAIL", "sim@sim.invalid")
            .env("GIT_AUTHOR_DATE", "2000-01-01T00:00:00Z")
            .env("GIT_COMMITTER_DATE", "2000-01-01T00:00:00Z"),
        CALL_DEADLINE,
    )
}

impl Steps for ProcessSteps {
    fn release(&self, repo: &Path, tree: &str, cache: &Path) -> Result<PathBuf, String> {
        let hash = git(repo, &["rev-parse", &format!("{tree}^{{tree}}")])?.trim().to_string();
        let out = cache.join(&hash);
        // A cached release with no `systemd/` has no broker config to render.
        if out.join(".complete").is_file() && out.join("systemd").is_dir() {
            return Ok(out);
        }
        let src = cache.join(format!("{hash}.src"));
        let _ = std::fs::remove_dir_all(&src);
        std::fs::create_dir_all(&src).map_err(|e| e.to_string())?;
        let tarball = cache.join(format!("{hash}.tar"));
        run(Command::new("git").arg("-C").arg(repo).args(["archive", "--format=tar", "-o"]).arg(&tarball).arg(tree), CALL_DEADLINE)?;
        run(Command::new("tar").arg("-xf").arg(&tarball).arg("-C").arg(&src), CALL_DEADLINE)?;
        run(
            Command::new("cargo").args(["build", "--release", "--workspace", "--bins"]).current_dir(&src),
            BUILD_DEADLINE,
        )?;
        let _ = std::fs::remove_dir_all(&out);
        std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
        run(Command::new("cp").arg("-r").arg(src.join("target/release")).arg(out.join("bin")), CALL_DEADLINE)?;
        run(Command::new("cp").arg("-r").arg(src.join("systemd")).arg(out.join("systemd")), CALL_DEADLINE)?;
        std::fs::write(out.join(".complete"), "").map_err(|e| e.to_string())?;
        let _ = std::fs::remove_dir_all(&src);
        let _ = std::fs::remove_file(&tarball);
        Ok(out)
    }
    fn db_up(&self, world: &Path) -> Result<String, String> {
        let argv = db_up_argv(world, &|k| std::env::var(k).ok())?;
        let out = run(Command::new(spira_config::release_env::tool("testenv")?).args(argv), CALL_DEADLINE)?;
        out.lines()
            .find_map(|l| l.strip_prefix("TESTDB_FIXTURE="))
            .map(str::to_string)
            .ok_or_else(|| "testenv testdb up printed no TESTDB_FIXTURE".to_string())
    }

    fn config_set(&self, release: &Path, file: &Path, key: &str, value: &str) -> Result<(), String> {
        self.config_set_all(release, file, &[(key.to_string(), value.to_string())])
    }

    fn config_set_all(&self, _release: &Path, file: &Path, pairs: &[(String, String)]) -> Result<(), String> {
        if !file.exists() {
            std::fs::write(file, "").map_err(|e| format!("{}: {e}", file.display()))?;
        }
        let pairs: Vec<(&str, &str)> = pairs.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        spira_config::set_paths_in_file(file, &pairs)
    }

    fn lifecycle(&self, release: &Path, _fixture: &str, _lifecycle: &Path, config: &Path) -> Result<(), String> {
        let toml = config.join("lc.toml");
        let credential = config.join("lc-credential");
        std::fs::write(&credential, "").map_err(|e| e.to_string())?;
        let ro = spira_config::process::ro_credential(&credential.display().to_string());
        std::fs::write(&ro, "").map_err(|e| format!("{ro}: {e}"))?;
        let world = config.parent().ok_or("config dir has no parent")?;
        // A complete config (spira-lc resolves only from one that declares every key) in
        // declared direct mode: a dead or absent socket is no longer a route to the store
        // (sp-yvyvzd), so these admin and probe reads name direct mode outright.
        if !toml.exists() {
            std::fs::write(&toml, base_config(release, &world.join(HOME))?).map_err(|e| format!("{}: {e}", toml.display()))?;
        }
        self.config_set(release, &toml, "spira.lc_password_file", &credential.display().to_string())?;
        self.config_set(release, &toml, "spira.lc_socket", "")?;
        self.config_set(release, &toml, "spira.lc_store_path", &control_store(world).display().to_string())?;
        self.config_set(release, &toml, "spira.lc_lifecycle_on_store", "1")?;
        Ok(())
    }

    fn db_down(&self, fixture: &str) -> Result<(), String> {
        run(Command::new(spira_config::release_env::tool("testenv")?).args(["testdb", "down", "--fixture", fixture]), CALL_DEADLINE).map(|_| ())
    }

    fn control_store(&self, release: &Path, world: &Path) -> Result<(), String> {
        run(
            Command::new(release.join("bin/spira-lc"))
                .arg("admin-create-store")
                .env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap_or_default())
                .env("SPIRA_TOML", world.join("config/sim.toml"))
                .env("SPIRA_RELEASE", release)
                .env("HOME", world.join(HOME)),
            CALL_DEADLINE,
        )
        .map(|_| ())
    }

    fn lc_serve(&self, world: &Path, fixture: &str) -> Result<(), String> {
        let port = std::fs::read_to_string(Path::new(fixture).join("server.port")).map_err(|e| format!("fixture has no server.port: {e}"))?;
        let socket = lc_socket(world);
        let argv = serve_argv(world);
        let log = std::fs::File::create(world.join(LC_LOG)).map_err(at(world))?;
        let mut child = Command::new(&argv[0])
            .args(&argv[1..])
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("SPIRA_TOML", world.join("config/sim.toml"))
            .env("SPIRA_RELEASE", world.join("release"))
            .env("HOME", world.join(HOME))
            .env("SPIRA_LC_HOST", "127.0.0.1")
            .env("SPIRA_LC_PORT", port.trim())
            .env("SPIRA_LC_USER", "root")
            .stdin(Stdio::null())
            .stdout(log.try_clone().map_err(|e| e.to_string())?)
            .stderr(log)
            .spawn()
            .map_err(|e| format!("{}: {e}", argv[0]))?;
        std::fs::write(lc_pid_file(world), child.id().to_string()).map_err(at(world))?;
        let start = Instant::now();
        loop {
            // `list` reads the bead table: an answer with exit 0 is a serve whose DB is reachable.
            if ask(&socket, &["list", "--live"]) == Some(0) {
                return start_runner(world, &argv[0], port.trim());
            }
            if let Some(st) = child.try_wait().map_err(|e| e.to_string())? {
                let log = std::fs::read_to_string(world.join(LC_LOG)).unwrap_or_default();
                return Err(format!("spira-lc serve exited before it answered: {st}: {}", log.trim()));
            }
            if start.elapsed() > LC_READY_DEADLINE {
                let log = std::fs::read_to_string(world.join(LC_LOG)).unwrap_or_default();
                return Err(format!("spira-lc serve on {} did not answer within {}s: {}", socket.display(), LC_READY_DEADLINE.as_secs(), log.trim()));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn lc_stop(&self, world: &Path, pid: u32) -> Result<(), String> {
        stop_runner(world);
        let cmdline = std::fs::read(format!("{}/{pid}/cmdline", system_paths::PROC)).unwrap_or_default();
        if !alive(pid) || !is_world_serve(&cmdline, world) {
            eprintln!("sim: lifecycle serve pid {pid} is gone or is no longer this world's serve; nothing signalled");
            return Ok(());
        }
        terminate(pid, "spira-lc serve")
    }

    fn broker_up(&self, world: &Path) -> Result<(), String> {
        start_broker(world, &broker_program(&invoking_home()?)?)
    }

    fn broker_stop(&self, world: &Path, pid: u32) -> Result<(), String> {
        // What up started, not what this caller would: a `down` under another HOME still stops it.
        let recorded = world.join(BROKER_PROGRAM);
        let program = std::fs::read_to_string(&recorded).map_err(at(&recorded))?;
        let cmdline = std::fs::read(format!("{}/{pid}/cmdline", system_paths::PROC)).unwrap_or_default();
        if !alive(pid) || !is_world_broker(&cmdline, &program, world) {
            eprintln!("sim: broker pid {pid} is gone or is no longer this world's broker; nothing signalled");
            return Ok(());
        }
        terminate(pid, "mosquitto")
    }
}

/// [`Steps::broker_up`] with the broker `program` named by the caller.
pub fn start_broker(world: &Path, program: &str) -> Result<(), String> {
    let argv = broker_argv(program, world);
    let run_dir = world.join("run");
    let socket = broker_socket(world);
    let socket = socket.to_str().ok_or_else(|| format!("{} is not UTF-8", socket.display()))?;
    release::broker::place_conf(&world.join("release/systemd"), socket, &run_dir)?;
    let notify = Readiness::bind(run_dir.join(BROKER_NOTIFY))?;
    let log_path = world.join(BROKER_LOG);
    let log = std::fs::File::create(&log_path).map_err(at(&log_path))?;
    let mut child = Command::new(&argv[0]) // batch-job: the world's broker lives as long as the world, and down stops it
        .args(&argv[1..])
        .env_clear()
        .env("NOTIFY_SOCKET", &notify.path)
        .stdin(Stdio::null())
        .stdout(log.try_clone().map_err(|e| e.to_string())?)
        .stderr(log)
        .spawn()
        .map_err(|e| format!("{}: {e}", argv[0]))?;
    std::fs::write(broker_pid_file(world), child.id().to_string()).map_err(at(world))?;
    std::fs::write(world.join(BROKER_PROGRAM), program).map_err(at(world))?;
    notify.wait(&mut child, "mosquitto", BROKER_READY_DEADLINE, &log_path)
}

/// The `sd_notify` socket a world process reports `READY=1` on.
struct Readiness {
    path: PathBuf,
    socket: UnixDatagram,
}

impl Readiness {
    fn bind(path: PathBuf) -> Result<Readiness, String> {
        let _ = std::fs::remove_file(&path);
        let socket = UnixDatagram::bind(&path).map_err(at(&path))?;
        socket.set_read_timeout(Some(Duration::from_millis(20))).map_err(at(&path))?;
        Ok(Readiness { path, socket })
    }

    /// Returns on `READY=1`; refuses, quoting `log`, when `child` exits first or says nothing in time.
    fn wait(self, child: &mut std::process::Child, what: &str, within: Duration, log: &Path) -> Result<(), String> {
        let said = |why: String| format!("the world's {what} {why}: {}", std::fs::read_to_string(log).unwrap_or_default().trim());
        let start = Instant::now();
        let mut buf = [0u8; 64];
        loop {
            if self.socket.recv(&mut buf).is_ok_and(|n| &buf[..n] == b"READY=1") {
                let _ = std::fs::remove_file(&self.path);
                return Ok(());
            }
            if let Some(st) = child.try_wait().map_err(|e| e.to_string())? {
                return Err(said(format!("exited before it was ready: {st}")));
            }
            if start.elapsed() > within {
                return Err(said(format!("was not ready within {}s", within.as_secs())));
            }
        }
    }
}

/// The readiness socket under the world's run dir: a name no longer than the broker socket's,
/// so [`check_socket_path`] covers it.
const BROKER_NOTIFY: &str = "ready.sock";

/// The caller's HOME, where the pinned environment's `mosquitto` is; the world's processes
/// get a HOME of their own.
fn invoking_home() -> Result<String, String> {
    std::env::var("HOME").ok().filter(|h| !h.is_empty()).ok_or_else(|| "HOME is not set: the world's broker is found under it".to_string())
}

/// SIGTERM, then SIGKILL. Each is repeated until the process exits: mosquitto can lose a
/// SIGTERM that arrives before its main loop starts.
fn terminate(pid: u32, what: &str) -> Result<(), String> {
    for sig in [SIGTERM, SIGKILL] {
        let start = Instant::now();
        while start.elapsed() < LC_STOP_DEADLINE {
            signal(pid, sig);
            std::thread::sleep(Duration::from_millis(50));
            if !alive(pid) {
                return Ok(());
            }
        }
    }
    Err(format!("the world's {what} (pid {pid}) survived SIGTERM and SIGKILL"))
}

const RUNNER_PID: &str = "lc-run.pid";

/// The world's stand-in for the scheduler's `broker.exec`: a world runs no scheduler, so this
/// process takes each request lc-serve recorded and runs it, as the scheduler does.
fn start_runner(world: &Path, lc: &str, port: &str) -> Result<(), String> {
    let log = std::fs::File::create(world.join("lc-run.log")).map_err(at(world))?;
    let child = Command::new(lc) // batch-job: the world's request runner lives as long as the world, and is killed with it
        .arg("work-run")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("SPIRA_TOML", world.join("config/sim.toml"))
        .env("SPIRA_RELEASE", world.join("release"))
        .env("HOME", world.join(HOME))
        .env("SPIRA_LC_HOST", "127.0.0.1")
        .env("SPIRA_LC_PORT", port)
        .env("SPIRA_LC_USER", "root")
        .stdin(Stdio::null())
        .stdout(log.try_clone().map_err(|e| e.to_string())?)
        .stderr(log)
        .spawn()
        .map_err(|e| format!("{lc} work-run: {e}"))?;
    std::fs::write(world.join(RUNNER_PID), child.id().to_string()).map_err(at(world))
}

fn stop_runner(world: &Path) {
    let Some(pid) = std::fs::read_to_string(world.join(RUNNER_PID)).ok().and_then(|p| p.trim().parse::<u32>().ok()) else { return };
    let cmdline = std::fs::read(format!("{}/{pid}/cmdline", system_paths::PROC)).unwrap_or_default();
    if alive(pid) && cmdline.split(|b| *b == 0).any(|a| a == b"work-run") {
        signal(pid, SIGKILL);
    }
}

const RUNTIME_PID: &str = "runtime.pid";
const RUNTIME_LOG: &str = "runtime.log";
const RUNTIME_READY_DEADLINE: Duration = Duration::from_secs(30); // batch-job: serve boot to its READY=1, past its own 20s boot deadline
/// Under the run dir, and no longer than the broker socket's name.
const RUNTIME_NOTIFY: &str = "rt.ready";
/// The world runtime's unit backend: child processes, so no unit reaches the host's systemd.
pub const RUNTIME_UNITS: &str = "process";

pub fn runtime_pid_file(world: &Path) -> PathBuf {
    world.join(RUNTIME_PID)
}

/// The runtime's control socket: no longer than the broker's, so [`check_socket_path`] covers it.
pub fn runtime_socket(world: &Path) -> PathBuf {
    world.join("run/rt.sock")
}

/// The one `XDG_RUNTIME_DIR` of a world, for its runtime and its commands, so neither reads or
/// writes the caller's.
pub fn runtime_dir(world: &Path) -> PathBuf {
    world.join("run/xdg")
}

fn create_runtime_dir(world: &Path) -> Result<(), String> {
    use std::os::unix::fs::DirBuilderExt;
    let xdg = runtime_dir(world);
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&xdg).map_err(at(&xdg))
}

/// Writes the cockpit document `lc-view` and Loom draw, gathered from the world's own lifecycle
/// socket: a world's runtime only observes the tiers that would write it.
pub fn publish_view(world: &Path) -> Result<(), String> {
    use cockpit_ops::lcgather;
    let client = spira_store::lc_call::LcClient::socket(lc_socket(world));
    let read = |args: &[&str]| cockpit_ops::lcio::answer(&client, args);
    let run_dir = world.join("run");
    let release = world.join("release");
    let vars: std::collections::BTreeMap<String, String> = runtime_env(world, &std::env::var("PATH").unwrap_or_default()).into_iter().map(|(k, v)| (k.to_string(), v)).collect();
    let home = spira_config::resolve::locate_home(&vars, Path::new(""))?;
    let config = spira_config::resolve::resolve_for_process(&home, &spira_config::resolve::derive_home_repo(&home, &vars), &vars)?;
    let cfg = |key: &str| config.values.get(key).cloned().ok_or_else(|| format!("{key} is not in the config of the world {}", world.display()));
    let repos = world_registry(world);
    let env = lcgather::Env { run_dir: &run_dir, lc: &read, units: None, vm_status: None, cfg: &cfg, release: Some(&release), repos: &repos };
    let now = spira_config::vtime::now_epoch() as i64;
    lcgather::publish_once(&env, now, &spira_config::cockpit_view_dir(&runtime_dir(world)))
}

/// The registry the world's own config names, whatever the calling process's environment says.
pub fn world_registry(world: &Path) -> Registry {
    let env = [(spira_config::process::TOML_ENV.to_string(), world.join("config/sim.toml").display().to_string())].into();
    Registry::from_env(env, &world.join(HOME))
}

fn runtime_argv(world: &Path) -> Vec<String> {
    vec![world.join("release/bin/spira-runtime").display().to_string(), "serve".to_string()]
}

/// The whole environment of the world's runtime. `serve` takes its backend from `sim.toml`;
/// `SPIRA_UNITS` here is for the host probes it runs in-process (`runtime::units::host`).
fn runtime_env(world: &Path, caller_path: &str) -> Vec<(&'static str, String)> {
    let at = |sub: &str| world.join(sub).display().to_string();
    vec![
        ("PATH", world_path(world, caller_path)),
        ("SPIRA_TOML", at("config/sim.toml")),
        ("SPIRA_RELEASE", at("release")),
        ("HOME", at(HOME)),
        ("XDG_RUNTIME_DIR", runtime_dir(world).display().to_string()),
        ("SPIRA_UNITS", RUNTIME_UNITS.to_string()),
    ]
}

/// Checks the runtime's config, then starts the world's `spira-runtime serve`, records its PID
/// and returns once it reports ready: its unit manager and control socket come after the check.
pub fn start_runtime(world: &Path) -> Result<(), String> {
    create_runtime_dir(world)?;
    let argv = runtime_argv(world);
    let env = runtime_env(world, &std::env::var("PATH").unwrap_or_default());
    run(Command::new(&argv[0]).arg("check-config").env_clear().envs(env.iter().map(|(k, v)| (*k, v))), CALL_DEADLINE)?;
    let notify = Readiness::bind(world.join("run").join(RUNTIME_NOTIFY))?;
    let log_path = world.join(RUNTIME_LOG);
    let log = std::fs::File::create(&log_path).map_err(at(&log_path))?;
    let mut child = Command::new(&argv[0]) // batch-job: the world's runtime lives as long as the world, and down stops it
        .args(&argv[1..])
        .env_clear()
        .envs(env)
        .env("NOTIFY_SOCKET", &notify.path)
        .stdin(Stdio::null())
        .stdout(log.try_clone().map_err(|e| e.to_string())?)
        .stderr(log)
        .spawn()
        .map_err(|e| format!("{}: {e}", argv[0]))?;
    std::fs::write(runtime_pid_file(world), child.id().to_string()).map_err(at(world))?;
    notify.wait(&mut child, "spira-runtime", RUNTIME_READY_DEADLINE, &log_path)
}

/// Stops the recorded PID only while it is still this world's runtime; a plain world records none.
fn stop_runtime(world: &Path) -> Result<(), String> {
    let Some(pid) = std::fs::read_to_string(runtime_pid_file(world)).ok().and_then(|p| p.trim().parse::<u32>().ok()) else { return Ok(()) };
    let cmdline = std::fs::read(format!("{}/{pid}/cmdline", system_paths::PROC)).unwrap_or_default();
    if !alive(pid) || !is_argv(&cmdline, &runtime_argv(world)) {
        eprintln!("sim: runtime pid {pid} is gone or is no longer this world's runtime; nothing signalled");
        return Ok(());
    }
    terminate(pid, "spira-runtime")
}

/// `PATH` inside a world: its stand-ins, then its release, then the caller's.
pub fn world_path(world: &Path, caller_path: &str) -> String {
    format!("{}:{}:{}:{caller_path}", world.join("bin").display(), world.join("release/bin").display(), world.join("release/spira").display())
}

/// `spira-lc` against the world's own lifecycle store and nothing else: a cleared environment
/// but for the world's release (where spira-lc locates its config registry), the world's
/// `config/lc.toml` (complete, direct mode), and its private Dolt server's port.
pub fn lc_command(release: &Path, config: &Path, port: &str) -> Command {
    let mut cmd = Command::new(release.join("bin/spira-lc"));
    cmd.env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("SPIRA_RELEASE", release)
        .env("SPIRA_TOML", config.join("lc.toml"))
        .env("HOME", config.join("..").join(HOME))
        .env("SPIRA_LC_HOST", "127.0.0.1")
        .env("SPIRA_LC_PORT", port.trim())
        .env("SPIRA_LC_USER", "root");
    cmd
}

/// How often the batcher polls a round's jobs inside a world: they finish in milliseconds.
const BATCHER_POLL_SECS: &str = "0.1";

pub const PROFILE: &str = "profile.tsv";

/// Appends `<phase>\t<ms since start>` to the world's profile; the phase costs of a run.
pub fn mark(dir: &Path, phase: &str, start: Instant) {
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join(PROFILE)) {
        let _ = writeln!(f, "{phase}\t{}", start.elapsed().as_millis());
    }
}

pub fn is_world(dir: &Path) -> bool {
    dir.join(MARKER).is_file()
}

pub fn up(repo: &Path, dir: &Path, tree: &str, env: &dyn Fn(&str) -> Option<String>, steps: &dyn Steps) -> Result<(), String> {
    up_resolving(repo, dir, tree, env, steps, &|_| Ok(()))
}

/// [`up`], and `resolved` runs once the world's files and seed are in place, beside the store's
/// schema: what a caller does to the world that does not need the store.
pub fn up_resolving(repo: &Path, dir: &Path, tree: &str, env: &dyn Fn(&str) -> Option<String>, steps: &dyn Steps, resolved: &(dyn Fn(&Path) -> Result<(), String> + Sync)) -> Result<(), String> {
    up_repos(repo, dir, tree, env, steps, &[], resolved)
}

/// [`up_resolving`] with the world's repositories named (see [`repo_set`]).
pub fn up_repos(repo: &Path, dir: &Path, tree: &str, env: &dyn Fn(&str) -> Option<String>, steps: &dyn Steps, repos: &[RepoSpec], resolved: &(dyn Fn(&Path) -> Result<(), String> + Sync)) -> Result<(), String> {
    let repos = repo_set(repos)?;
    refuse_production(env)?;
    let source = release_source(env)?;
    if let Ok(abs) = std::path::absolute(dir) {
        check_socket_path(&abs)?;
    }
    if dir.exists() && std::fs::read_dir(dir).map_err(|e| e.to_string())?.next().is_some() {
        return Err(format!("{} is not empty", dir.display()));
    }
    let repo = PathBuf::from(git(repo, &["rev-parse", "--show-toplevel"])?.trim());
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let dir = dir.canonicalize().map_err(|e| e.to_string())?;
    std::fs::write(dir.join(MARKER), "").map_err(|e| e.to_string())?;
    match build(&dir, &repo, tree, &source, steps, &repos, resolved) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = down(&dir, steps);
            Err(e)
        }
    }
}

fn build(dir: &Path, repo: &Path, tree: &str, source: &ReleaseSource, steps: &dyn Steps, repos: &[RepoSpec], resolved: &(dyn Fn(&Path) -> Result<(), String> + Sync)) -> Result<(), String> {
    check_socket_path(dir)?;
    let release = match source {
        ReleaseSource::Prebuilt(p) => p.clone(),
        ReleaseSource::Build => {
            let cache = cache_dir(dir);
            std::fs::create_dir_all(&cache).map_err(|e| e.to_string())?;
            steps.release(repo, tree, &cache)?
        }
    };
    // Held until the copy below is done, so no other world's prune removes it mid-copy.
    let held = ensure_seed(repo, tree)?;
    let seed = held.path.clone();
    // Named for a commit of the world's repository: `work submit` refuses any other release name.
    let sha = git(&seed.join("work"), &["rev-parse", "main"])?;
    let named = dir.join("releases").join(sha.trim());
    world_release(&release, &named, &std::env::current_exe().map_err(|e| e.to_string())?)?;
    link(&named, &dir.join("release"))?;

    let origin = dir.join("origin.git");
    let work = dir.join("work");
    let runner = dir.join("config/suite-runner");
    let run_dir = dir.join("run");
    let config = dir.join("config");
    std::fs::create_dir_all(&run_dir).map_err(|e| format!("{}: {e}", run_dir.display()))?;
    create_runtime_dir(dir)?;
    std::fs::create_dir_all(&config).map_err(|e| format!("{}: {e}", config.display()))?;
    let write_files = |fixture: &str| -> Result<(), String> {
        let runner = config.join("suite-runner");
        std::fs::write(&runner, SUITE_RUNNER).map_err(at(&runner))?;
        set_exec(&runner)?;
        let file = config.join("sim.toml");
        let gh_state = dir.join("gh");
        let bin = dir.join("bin");
        std::fs::create_dir_all(&gh_state).map_err(at(&gh_state))?;
        std::fs::create_dir_all(&bin).map_err(at(&bin))?;
        let gh_bin = bin.join("gh");
        let sim_exe = std::env::current_exe().map_err(|e| e.to_string())?;
        link(&sim_exe, &gh_bin)?;
        link(&sim_exe, &bin.join("round-vm"))?;
        link(&sim_exe, &bin.join("sim"))?;
        link(&sim_exe, &bin.join(CALL_TOOL))?;
        link(&sim_exe, &bin.join(LAUNCH_TOOL))?;
        let launcher = bin.join(AGENT_LAUNCHER);
        std::fs::write(&launcher, agent_launcher(&sim_exe.with_file_name("sim-agent"), &dir.join("agent.scenario"), &dir.join("agent-state"))).map_err(|e| e.to_string())?;
        set_exec(&launcher)?;
        for tool in INERT_TOOLS {
            link(&sim_exe, &bin.join(tool))?;
        }
        crate::roundvm::write_verdict(dir, &crate::roundvm::Verdict::Green)?;
        let home = dir.join(HOME);
        std::fs::create_dir_all(&home).map_err(at(&home))?;
        std::fs::write(home.join(REGISTRY_ROWS), registry_rows(dir, repos)).map_err(|e| e.to_string())?;
        std::fs::write(&file, base_config(repo, &home)?).map_err(|e| e.to_string())?;
        let t = Instant::now();
        let port = std::fs::read_to_string(Path::new(fixture).join("server.port")).unwrap_or_default();
        let settings: Vec<(String, String)> = config_settings(dir, repos, &gh_bin).into_iter().chain(home_settings(dir, fixture)).chain(lc_settings(dir)).chain(content_sql_settings(port.trim())).collect();
        steps.config_set_all(&release, &file, &settings)?;
        mark(dir, "up.config-set", t);
        std::fs::write(config.join("sim.env"), sim_env_text(dir, &sim_exe, port.trim(), fixture))
        .map_err(|e| e.to_string())?;
        Ok(())
    };
    // The seed copy and the store's schema do not meet until the config names the repo; the
    // resolved config needs only the seed and the written files, so it runs beside the schema.
    let fixture = std::thread::scope(|scope| -> Result<String, String> {
        // `written` drops with this closure, so a failure here releases the thread that waits on it.
        let (written, ready) = std::sync::mpsc::channel::<()>();
        let (seed_ref, origin_ref, work_ref, runner_ref) = (&seed, &origin, &work, &runner);
        let repos_ref = repos;
        let placed = scope.spawn(move || {
            let t = Instant::now();
            let r = place_seed(seed_ref, origin_ref, work_ref, runner_ref);
            mark(dir, "up.seed-repo", t);
            r?;
            for spec in repos_ref.iter().filter(|r| !r.is_home()) {
                place_extra(dir, spec, runner_ref)?;
            }
            ready.recv().map_err(|_| "the world's files were not written".to_string())?;
            let t = Instant::now();
            let r = resolved(dir);
            mark(dir, "up.conf-resolve", t);
            r
        });
        let t = Instant::now();
        let fixture = steps.db_up(dir)?;
        std::fs::write(dir.join("db.fixture"), &fixture).map_err(|e| e.to_string())?;
        mark(dir, "up.db", t);
        write_files(&fixture)?;
        let _ = written.send(());
        let t = Instant::now();
        steps.lifecycle(&release, &fixture, &seed.join("work/lifecycle"), &config)?;
        mark(dir, "up.lifecycle-schema", t);
        placed.join().map_err(|_| "the seed copy panicked".to_string())??;
        Ok(fixture)
    })?;
    let t = Instant::now();
    steps.control_store(&release, dir)?;
    mark(dir, "up.control-store", t);
    let t = Instant::now();
    steps.broker_up(dir)?;
    mark(dir, "up.broker", t);
    let t = Instant::now();
    let served = steps.lc_serve(dir, &fixture);
    mark(dir, "up.lc-serve", t);
    served
}

/// The most seeds a cache keeps. A seed is keyed on the tracked tree, so a run of one tree needs
/// one; the bound holds however many trees a cache meets, and a seed a world holds is never taken.
pub const SEED_KEEP: usize = 2;

/// Where seed repos are kept between worlds: `SPIRA_SIM_CACHE`, else a directory of the
/// temp dir, so every world of a run (and of a suite's TMPDIR) shares one.
fn seed_cache_dir() -> PathBuf {
    match std::env::var_os("SPIRA_SIM_CACHE") {
        Some(c) if !c.is_empty() => PathBuf::from(c),
        _ => std::env::temp_dir().join("sim-cache"),
    }
}

/// A world's landing repository: the seed copied in, plus the world's own `gate.steps` as one
/// commit, since that names the world's runner.
fn place_seed(seed: &Path, origin: &Path, work: &Path, runner: &Path) -> Result<(), String> {
    let p = |x: &Path| x.to_string_lossy().to_string();
    copy_repo(&seed.join("origin.git"), origin).map_err(|e| format!("{}: {e}", origin.display()))?;
    copy_repo(&seed.join("work"), work).map_err(|e| format!("{}: {e}", work.display()))?;
    git(work, &["remote", "set-url", "origin", &p(origin)])?;
    std::fs::write(work.join("gate.steps"), stub_gate_steps(runner)).map_err(|e| e.to_string())?;
    git(work, &["add", "gate.steps"])?;
    git(work, &["commit", "-q", "-m", "sim gate steps"])?;
    git(work, &["push", "-q", "origin", "main"])?;
    git(work, &["branch", LANDING_BASE, "main"])?;
    Ok(())
}

/// What a registered repository must hold to meet the landing contract, so `work file` accepts
/// the repositories a world registers.
const CONTRACT_FILES: &[(&str, &str)] = &[
    ("flake.nix", include_str!("../fixtures/world-repo/flake.nix")),
    ("flake.lock", include_str!("../fixtures/world-repo/flake.lock")),
    (".spira/checks.toml", include_str!("../fixtures/world-repo/.spira/checks.toml")),
    (".spira/testenv.toml", include_str!("../fixtures/world-repo/.spira/testenv.toml")),
    (".spira/deploy.toml", include_str!("../fixtures/world-repo/.spira/deploy.toml")),
];

/// A repository beyond the world's own: one commit (the stub gate string, so its gate runs the
/// world's runner) on its trunk, pushed to its bare origin; a `queue.local` one also gets its
/// local landing branch.
fn place_extra(world: &Path, spec: &RepoSpec, runner: &Path) -> Result<(), String> {
    let (origin, work) = (spec.origin(world), spec.work(world));
    let p = |x: &Path| x.to_string_lossy().to_string();
    let branch = format!("--initial-branch={}", spec.trunk);
    let parent = work.parent().ok_or("a repository has a parent directory")?;
    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    git(parent, &["init", "-q", &branch, &p(&work)])?;
    git(parent, &["init", "-q", "--bare", &branch, &p(&origin)])?;
    std::fs::write(work.join("gate.steps"), stub_gate_steps(runner)).map_err(|e| e.to_string())?;
    for (path, text) in CONTRACT_FILES {
        let file = work.join(path);
        std::fs::create_dir_all(file.parent().ok_or("a contract file has a directory")?).map_err(|e| e.to_string())?;
        std::fs::write(&file, text).map_err(|e| e.to_string())?;
    }
    git(&work, &["add", "-A"])?;
    git(&work, &["commit", "-q", "-m", &format!("sim repo {}", spec.name)])?;
    git(&work, &["remote", "add", "origin", &p(&origin)])?;
    git(&work, &["push", "-q", "-u", "origin", &spec.trunk])?;
    if spec.mode == "queue.local" {
        git(&work, &["branch", &spec.base(), &spec.trunk])?;
    }
    Ok(())
}

/// The landing repository's seed: the tree under test committed once with an origin it is
/// pushed to, built the first time a tree is seen. `sim world seed` builds it if no world has yet, so the worlds that
/// follow (side by side, or in a timed run) only copy it.
pub fn ensure_seed(repo: &Path, tree: &str) -> Result<HeldSeed, String> {
    ensure_seed_in(&seed_cache_dir(), repo, tree)
}

/// A seed in use: while it is held, no prune removes it. The hold is a shared lock on the
/// seed's `.complete`, which a prune must take exclusively before it removes the seed.
pub struct HeldSeed {
    pub path: PathBuf,
    _lock: std::fs::File,
}

/// `ensure_seed` with the cache named: the seed of `tree`, built if the cache lacks it, held,
/// marked most recently used, and the cache then cut to `SEED_KEEP`.
pub fn ensure_seed_in(cache: &Path, repo: &Path, tree: &str) -> Result<HeldSeed, String> {
    let repo = PathBuf::from(git(repo, &["rev-parse", "--show-toplevel"])?.trim());
    let hash = git(&repo, &["rev-parse", &format!("{tree}^{{tree}}")])?.trim().to_string();
    std::fs::create_dir_all(cache).map_err(|e| format!("{}: {e}", cache.display()))?;
    let seed = cache.join(format!("seed-{hash}"));
    // A prune can take the seed between the check and the hold; the hold sees that, and builds again.
    for _ in 0..3 {
        if !seed.join(".complete").is_file() {
            build_seed(&repo, tree, cache, &seed)?;
        }
        if let Some(held) = hold_seed(&seed)? {
            let _ = std::fs::File::open(&seed).and_then(|d| d.set_modified(std::time::SystemTime::now()));
            prune_seeds(cache, SEED_KEEP);
            return Ok(held);
        }
    }
    Err(format!("{}: removed each time it was built", seed.display()))
}

fn hold_seed(seed: &Path) -> Result<Option<HeldSeed>, String> {
    let lock = match std::fs::File::open(seed.join(".complete")) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", seed.display())),
    };
    lock.lock_shared().map_err(|e| format!("{}: {e}", seed.display()))?;
    // A prune that held the seed while this waited has removed it by now, and a rebuild may
    // stand at the same path: the hold is good only on the `.complete` that is there now.
    use std::os::unix::fs::MetadataExt;
    let same = |m: std::fs::Metadata| lock.metadata().is_ok_and(|l| l.ino() == m.ino() && l.dev() == m.dev());
    if !std::fs::metadata(seed.join(".complete")).is_ok_and(same) {
        return Ok(None);
    }
    Ok(Some(HeldSeed { path: seed.to_path_buf(), _lock: lock }))
}

/// The tree at `root` as one commit of a new repository at `dst`: the files git tracks there,
/// as the working tree holds them. An untracked or ignored file is left out, so a writer
/// elsewhere in a shared checkout (build output, results, a test's scratch) changes neither the
/// commit nor the seed keyed on its tree, and is never read while it is being written. A
/// checkout whose git directory cannot be read (a linked worktree mounted alone) is taken
/// whole, less what its `.gitignore` excludes.
pub fn fixture_repo(root: &Path, dst: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dst).map_err(|e| format!("{}: {e}", dst.display()))?;
    git(dst, &["init", "-q", "--initial-branch=main"])?;
    let root = root.canonicalize().map_err(|e| format!("{}: {e}", root.display()))?;
    let git_dir = dst.canonicalize().map_err(|e| format!("{}: {e}", dst.display()))?.join(".git");
    let root = root.as_path();
    // Run from the root: ls-files names paths from the top, and git reads a pathspec from its cwd.
    let from_root = |args: &[&str]| {
        let mut cmd = Command::new("git");
        cmd.current_dir(root).arg("--literal-pathspecs").arg("--git-dir").arg(&git_dir).arg("--work-tree").arg(root).args(args);
        run(&mut cmd, CALL_DEADLINE)
    };
    match git(root, &["ls-files", "-z", "--cached"]) {
        Ok(tracked) => {
            // A tracked file deleted from the working tree is not in it, so it is not in the commit.
            let present: Vec<&str> = tracked.split('\0').filter(|p| !p.is_empty() && root.join(p).symlink_metadata().is_ok()).collect();
            let list = git_dir.join("fixture-paths");
            std::fs::write(&list, present.join("\0")).map_err(|e| e.to_string())?;
            from_root(&["add", "-f", "--pathspec-file-nul", &format!("--pathspec-from-file={}", list.display())])?;
            let _ = std::fs::remove_file(&list);
        }
        Err(e) => {
            // Said, because here an untracked file enters the fixture and can move the seed key.
            eprintln!("sim: {} has no readable git index ({}); the fixture takes every file its .gitignore admits", root.display(), e.lines().next().unwrap_or(""));
            from_root(&["add", "-A"])?;
        }
    }
    git(dst, &["commit", "-q", "-m", "seed"])?;
    git(dst, &["reset", "-q", "--hard"])?;
    Ok(())
}

/// The release's own tree as one commit of a new repository at `dst`, less what a release build
/// adds and git never tracks: `bin/`, `model-bin/`, `MANIFEST` and the links into `../bin/`.
pub fn release_repo(release: &Path, dst: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    fn copy(from: &Path, to: &Path, top: bool) -> Result<(), String> {
        let io = |p: &Path, e: std::io::Error| format!("{}: {e}", p.display());
        std::fs::create_dir_all(to).map_err(|e| io(to, e))?;
        for entry in std::fs::read_dir(from).map_err(|e| io(from, e))? {
            let entry = entry.map_err(|e| io(from, e))?;
            let name = entry.file_name();
            if top && matches!(name.to_str(), Some("bin" | "model-bin" | "MANIFEST")) {
                continue;
            }
            let (src, out) = (entry.path(), to.join(&name));
            let kind = entry.file_type().map_err(|e| io(&src, e))?;
            if kind.is_symlink() {
                let target = std::fs::read_link(&src).map_err(|e| io(&src, e))?;
                if target.starts_with("../bin/") {
                    continue;
                }
                if !src.is_file() {
                    std::os::unix::fs::symlink(&target, &out).map_err(|e| io(&out, e))?;
                    continue;
                }
            }
            if kind.is_dir() {
                copy(&src, &out, false)?;
            } else {
                std::fs::copy(&src, &out).map_err(|e| io(&src, e))?;
                let exec = std::fs::metadata(&src).map_err(|e| io(&src, e))?.permissions().mode() & 0o111 != 0;
                std::fs::set_permissions(&out, std::fs::Permissions::from_mode(if exec { 0o755 } else { 0o644 })).map_err(|e| io(&out, e))?;
            }
        }
        Ok(())
    }
    copy(release, dst, true)?;
    git(dst, &["init", "-q", "--initial-branch=main"])?;
    git(dst, &["add", "-A", "-f"])?;
    git(dst, &["commit", "-q", "-m", "release"])?;
    Ok(())
}

/// What a world's checkouts hold: the root files and the directories a world path reads from a
/// worktree (workflows, lifecycle schema, the agent's `out/`, the sim's tables, timer units,
/// harness scripts, and the fence scripts and allow list the commit hook's fence-scripts rule reads),
/// not crate sources, docs, test suites or the config registry. A new
/// worktree inherits the patterns, so every checkout the landing code makes is a fraction of the tree.
const SPARSE_PATTERNS: &str = "/*\n!/*/\n/.github/\n/lifecycle/\n/out/\n/pilgrim-fixture/\n/sim/\n/spira/\n/systemd/\n!/spira/test-*.sh\n!/spira/conf.d/\n/spira/test-*-lint.sh\n/spira/test-*-fence.sh\n/spira-lint/fence-scripts-allow\n"; // not a path: gitignore patterns

/// A copy of a seed repo, its pack files linked rather than copied: a pack is never written to
/// again, where refs, the index and the reflogs are, and those are copied.
fn copy_repo(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let (src, dst) = (entry.path(), to.join(entry.file_name()));
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_repo(&src, &dst)?;
        } else if kind.is_symlink() {
            std::os::unix::fs::symlink(std::fs::read_link(&src)?, &dst)?;
        } else if src.parent().is_some_and(|d| d.ends_with("objects/pack")) && std::fs::hard_link(&src, &dst).is_ok() {
        } else {
            std::fs::copy(&src, &dst)?;
        }
    }
    Ok(())
}

fn build_seed(repo: &Path, tree: &str, cache: &Path, seed: &Path) -> Result<(), String> {
    let name = seed.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    static BUILDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = BUILDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = cache.join(format!("{name}.build-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let (origin, work) = (tmp.join("origin.git"), tmp.join("work"));
    let p = |x: &Path| x.to_string_lossy().to_string();
    std::fs::create_dir_all(&tmp).map_err(at(&tmp))?;
    git(&tmp, &["init", "--bare", "--initial-branch=main", &p(&origin)])?;
    git(&tmp, &["init", "--initial-branch=main", &p(&work)])?;
    let tarball = tmp.join("seed.tar");
    run(Command::new("git").arg("-C").arg(repo).args(["archive", "--format=tar", "-o"]).arg(&tarball).arg(tree), BUILD_DEADLINE)?;
    run(Command::new("tar").arg("-xf").arg(&tarball).arg("-C").arg(&work), CALL_DEADLINE)?;
    std::fs::remove_file(&tarball).map_err(at(&tarball))?;
    git(&work, &["add", "-A"])?;
    git(&work, &["commit", "-q", "-m", "sim seed"])?;
    git(&work, &["remote", "add", "origin", &p(&origin)])?;
    git(&work, &["push", "-q", "origin", "main"])?;
    git(&work, &["branch", "--set-upstream-to=origin/main", "main"])?;
    git(&work, &["config", "core.sparseCheckout", "true"])?;
    std::fs::write(work.join(".git/info/sparse-checkout"), SPARSE_PATTERNS).map_err(at(&work))?;
    git(&work, &["read-tree", "-mu", "HEAD"])?;
    // A pack is a file to copy where the loose objects were thousands.
    git(&work, &["repack", "-adq"])?;
    git(&origin, &["repack", "-adq"])?;
    std::fs::write(tmp.join(".complete"), "").map_err(at(&tmp))?;
    // A world that finished first already put the seed there: keep that one.
    if std::fs::rename(&tmp, seed).is_err() {
        let _ = std::fs::remove_dir_all(&tmp);
        if !seed.join(".complete").is_file() {
            return Err(format!("{}: could not be created", seed.display()));
        }
    }
    Ok(())
}

/// Cuts the cache to `keep` seeds, least recently used first. A seed a world holds is skipped,
/// so the cache can stand over its bound only while more than `keep` seeds are in use at once.
fn prune_seeds(cache: &Path, keep: usize) {
    // An eviction whose removal failed left its renamed copy, which no lookup can reach.
    for e in std::fs::read_dir(cache).into_iter().flatten().flatten().filter(|e| e.file_name().to_string_lossy().contains(".evict-")) {
        let _ = std::fs::remove_dir_all(e.path());
    }
    let mut seeds: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(cache)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("seed-") && !e.file_name().to_string_lossy().contains('.'))
        .filter(|e| e.path().join(".complete").is_file())
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    seeds.sort();
    let mut over = seeds.len().saturating_sub(keep);
    static EVICTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    for (_, path) in seeds {
        if over == 0 {
            break;
        }
        let Ok(lock) = std::fs::File::open(path.join(".complete")) else { continue };
        if lock.try_lock().is_err() {
            continue;
        }
        // Renamed first, so a world looking the seed up from here on builds a fresh one.
        let n = EVICTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let gone = cache.join(format!("{name}.evict-{}-{n}", std::process::id()));
        if std::fs::rename(&path, &gone).is_ok() {
            let _ = std::fs::remove_dir_all(&gone);
            over -= 1;
        }
    }
}

/// The world's suite runner. The last line of `gate-control` naming the branch's bead picks its verdict:
/// `fail` (exit 1), `fail-once` (exit 1, then passes), `no-verdict` (75, a timeout) or `infra` (75, a harness
/// fault); any other mode, or none, passes. Every run is appended to `gate-calls`.
pub const SUITE_RUNNER: &str = r#"#!/bin/sh
dir=$(dirname "$0")
bead=${SPIRA_GATE_BRANCH#spira/}
echo "$bead" >> "$dir/gate-calls"
mode=$(awk -v b="$bead" '$1 == b { m = $2 } END { print m }' "$dir/gate-control" 2>/dev/null)
case "$mode" in
fail) echo "gate: VERDICT=FAIL reason=suite-red suite=sim-planted.sh"; exit 1 ;;
fail-once) echo "$bead pass" >> "$dir/gate-control"; echo "gate: VERDICT=FAIL reason=suite-red suite=sim-planted.sh"; exit 1 ;;
no-verdict) echo "gate: VERDICT=NO_VERDICT reason=timeout"; exit 75 ;;
infra) echo "gate: VERDICT=NO_VERDICT reason=harness-fault"; exit 75 ;;
esac
exit 0
"#;

/// The gate string the tree under test carries inside a world: the stub suite runner alone, whose
/// verdict a scenario decides. The tree's own gate builds tools with cargo and runs suites.
pub fn stub_gate_steps(runner: &Path) -> String {
    format!("step \"{}\"\n", runner.display())
}

/// The registry rows of a world, one per repository: `name|path|land|base|format|gate|lanes`.
pub fn registry_rows(world: &Path, repos: &[RepoSpec]) -> String {
    repos.iter().map(|r| format!("{}|{}|{}|{}|||plan\n", r.name, r.work(world).display(), r.mode, r.base())).collect()
}

/// The complete base with every path of the fixture's home moved under the world's `home`,
/// and without the fixture's own `repo.spira`: a world registers only the repository it built.
pub fn base_config(harness: &Path, home: &Path) -> Result<String, String> {
    let release = home.parent().unwrap_or(home).join("release");
    let base_path = harness.join(CONFIG_BASE_PATH);
    let base = std::fs::read_to_string(&base_path).map_err(|e| format!("{}: {e}", base_path.display()))?;
    let fixture_home = format!("{}{FIXTURE_HOME}", std::path::MAIN_SEPARATOR);
    let moved = base
        .replace(&format!("{fixture_home}/spira/spira-releases/current"), &release.display().to_string())
        .replace(&fixture_home, &home.display().to_string());
    let mut out = String::new();
    let mut skipping = false;
    for line in moved.lines() {
        if line.starts_with('[') {
            skipping = line == "[repo.spira]";
        }
        if !skipping {
            out.push_str(line);
            out.push('\n');
        }
    }
    Ok(out)
}

/// The workspace of a testdb fixture: where the beads store is.
pub fn bead_db(fixture: &str) -> PathBuf {
    Path::new(fixture.trim()).join("ws")
}

/// `name` as an absolute path from `path`'s directories (a world's config names tools absolutely).
pub fn on_path(name: &str, path: &str) -> Option<PathBuf> {
    path.split(':').filter(|d| !d.is_empty()).map(|d| Path::new(d).join(name)).find(|p| p.is_file())
}

/// What the world's tools find at locators the base's moved paths leave empty: the release's
/// own harness tree, and the world's bead store.
pub fn home_settings(world: &Path, fixture: &str) -> Vec<(String, String)> {
    let spira = world.join("release/spira");
    vec![
        ("spira.prod".to_string(), spira.display().to_string()),
        ("spira.runes_dir".to_string(), spira.join("runes").display().to_string()),
        ("spira.db".to_string(), bead_db(fixture).display().to_string()),
        ("spira.repo_map".to_string(), world.join(HOME).join(REGISTRY_ROWS).display().to_string()),
        ("spira.home_repo".to_string(), REPO_NAME.to_string()),
        ("spira.agent".to_string(), world.join("bin").join(AGENT_LAUNCHER).display().to_string()),
        ("spira.dwarf_build_base".to_string(), world.join("build").display().to_string()),
        ("spira.call_jitter".to_string(), "0".to_string()),
    ]
}

/// The world's own lifecycle locators (sp-hq1v76), written over the complete base so none of
/// them is the base's value: its socket, the empty credential world up
/// wrote, its run dir and its control store, which holds the lifecycle. `SPIRA_LC_HOST`/`PORT`/
/// `USER` in `sim.env` name the world's own Dolt fixture, which serves planning reads, for a
/// reader that declares direct mode (`spira.lc_socket = ""`); a declared socket never falls back
/// to it (sp-yvyvzd).
pub fn lc_settings(world: &Path) -> Vec<(String, String)> {
    vec![
        ("spira.lc_socket".to_string(), lc_socket(world).display().to_string()),
        ("spira.lc_password_file".to_string(), world.join("config/lc-credential").display().to_string()),
        ("spira.beads_sql_writer_password_file".to_string(), world.join("config/lc-credential").display().to_string()),
        ("spira.run".to_string(), world.join("run").display().to_string()),
        ("spira.broker_socket".to_string(), broker_socket(world).display().to_string()),
        ("spira.lc_store_path".to_string(), control_store(world).display().to_string()),
        ("spira.lc_lifecycle_on_store".to_string(), "1".to_string()),
        ("spira.test_registry_path".to_string(), world.join("run/test-registry.sqlite").display().to_string()),
    ]
}

/// The world's content reads go to its own Dolt fixture as root, not to the base's port.
pub fn content_sql_settings(port: &str) -> Vec<(String, String)> {
    vec![
        ("spira.beads_sql_host".to_string(), "127.0.0.1".to_string()),
        ("spira.beads_sql_port".to_string(), port.to_string()),
        ("spira.beads_sql_user".to_string(), "root".to_string()),
    ]
}

/// The `SIM_PROBE` line's command: `sim probe <world>`, shell-quoted, since it runs under `sh -c`.
pub fn probe_command(sim: &Path, world: &Path) -> String {
    let q = |p: &Path| format!("'{}'", p.display().to_string().replace('\'', "'\\''"));
    format!("{} probe {}", q(sim), q(world))
}

/// The world's config settings, as `spira-config set` pairs. `spira-config set`
/// validates the whole document after every write, so the repository section goes in as
/// one JSON table: set field by field, `repo.sim.path` alone is refused (no `mode` yet).
/// The write regenerates [`registry_rows`]' file from the section, so both name one lane list.
pub fn config_settings(world: &Path, repos: &[RepoSpec], gh: &Path) -> Vec<(String, String)> {
    let section = |r: &RepoSpec| (format!("repo.{}", r.name), serde_json::json!({ "path": r.work(world).display().to_string(), "mode": r.mode, "base": r.base(), "lanes": ["plan"] }).to_string());
    repos
        .iter()
        .map(section)
        .chain([("spira.gh".to_string(), gh.display().to_string()), ("spira.batcher_enable".to_string(), "1".to_string()), ("spira.mail_mute".to_string(), "false".to_string()), ("spira.test_registry_path".to_string(), world.join("run/test-registry.sqlite").display().to_string())])
        .collect()
}

/// The root of the world's Maildirs: the complete base's `mail`, moved under the world's home.
pub fn mail_root(world: &Path) -> PathBuf {
    world.join(HOME).join("spira/run/mail")
}

/// Where the world's Dolt fixture lives. Nested inside testenv, `TESTDB_ROOT` is the
/// container's tmpfs root holding the template setup already built, and `testenv testdb`
/// there refuses (TESTDB_REQUIRE_TMPFS=1) any root not on a tmpfs; so a world uses that root
/// and a fixture costs a copy, not a fresh store. Elsewhere the world keeps its own.
pub fn db_root(world: &Path, env: &dyn Fn(&str) -> Option<String>) -> PathBuf {
    match env("TESTDB_ROOT").filter(|v| !v.is_empty()) {
        Some(root) => PathBuf::from(root),
        None => world.join("db"),
    }
}

fn cache_dir(dir: &Path) -> PathBuf {
    match std::env::var_os("SPIRA_SIM_CACHE") {
        Some(c) if !c.is_empty() => PathBuf::from(c),
        _ => dir.join("cache"),
    }
}

/// The world's release: the release under test linked file by file, with the world's stand-ins
/// for the release tools it fakes (`round-vm`, [`INERT_TOOLS`]) laid over its `bin/`. A binary
/// finds its tools only in the release it declares, so a stand-in must live there.
fn world_release(release: &Path, at: &Path, sim_exe: &Path) -> Result<(), String> {
    std::fs::create_dir_all(at.join("bin")).map_err(|e| e.to_string())?;
    let entries = |d: &Path| std::fs::read_dir(d).map_err(|e| format!("{}: {e}", d.display()));
    for e in entries(release)? {
        let e = e.map_err(|e| e.to_string())?;
        if e.file_name() != "bin" {
            link(&e.path(), &at.join(e.file_name()))?;
        }
    }
    for e in entries(&release.join("bin"))? {
        let e = e.map_err(|e| e.to_string())?;
        link(&e.path(), &at.join("bin").join(e.file_name()))?;
    }
    for stub in ["round-vm", "cargo"].iter().chain(INERT_TOOLS) {
        let p = at.join("bin").join(stub);
        let _ = std::fs::remove_file(&p);
        link(sim_exe, &p)?;
    }
    Ok(())
}

fn at(p: &Path) -> impl Fn(std::io::Error) -> String + '_ {
    move |e| format!("{}: {e}", p.display())
}

fn link(target: &Path, at: &Path) -> Result<(), String> {
    std::os::unix::fs::symlink(target, at).map_err(|e| format!("{}: {e}", at.display()))
}

fn set_exec(p: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).map_err(at(p))
}

pub fn down(dir: &Path, steps: &dyn Steps) -> Result<(), String> {
    if !is_world(dir) {
        return Err(format!("{} is not a sim world", dir.display()));
    }
    // Each process is recognised by its argv, which names the world by its canonical path.
    let dir = &dir.canonicalize().map_err(at(dir))?;
    // The runtime goes before the serve it reads through.
    stop_runtime(dir)?;
    // The serve goes before db_down: it holds a connection to the fixture that removes.
    if let Ok(pid) = std::fs::read_to_string(lc_pid_file(dir)) {
        let pid: u32 = pid.trim().parse().map_err(|e| format!("{}: {e}", lc_pid_file(dir).display()))?;
        steps.lc_stop(dir, pid)?;
    }
    if let Ok(pid) = std::fs::read_to_string(broker_pid_file(dir)) {
        let pid: u32 = pid.trim().parse().map_err(|e| format!("{}: {e}", broker_pid_file(dir).display()))?;
        steps.broker_stop(dir, pid)?;
    }
    if let Ok(fixture) = std::fs::read_to_string(dir.join("db.fixture")) {
        steps.db_down(fixture.trim())?;
    }
    std::fs::remove_dir_all(dir).map_err(|e| e.to_string())
}

#[cfg(test)]
mod locator_tests {
    use super::*;

    #[test_id(tljx42u)]
    #[test]
    fn a_registered_repository_commits_the_files_the_landing_contract_reads() {
        let t = testkit::TempDir::new("extra-contract");
        let spec = RepoSpec::parse(crate::pilgrim::FIXTURE_REPO).unwrap();
        place_extra(t.path(), &spec, Path::new("runner")).unwrap();
        let show = |f: &str| git(&spec.work(t.path()), &["show", &format!("HEAD:{f}")]).unwrap_or_else(|e| panic!("{f} is not committed: {e}"));
        assert!(show("flake.nix").contains("devShells"));
        show("flake.lock");
        assert!(show(".spira/checks.toml").parse::<toml::Table>().unwrap().contains_key("check"));
        assert!(show(".spira/testenv.toml").parse::<toml::Table>().unwrap()["default"].as_array().is_some_and(|d| !d.is_empty()));
        assert!(show(".spira/deploy.toml").parse::<toml::Table>().unwrap()["after_landing"].as_str().is_some_and(|d| !d.is_empty()));
        show("gate.steps");
    }

    #[test_id(twb1p8q)]
    #[test]
    fn a_worlds_sim_env_names_the_world_to_the_pilgrim_dwarf() {
        let text = sim_env_text(Path::new("w"), Path::new("w/sim"), "3306", "f");
        let env = dwarf::pilgrim_world::model_env(Path::new("w"), &text).unwrap();
        let get = |k: &str| env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        assert_eq!(get("PILGRIM_TOML"), Some("w/config/sim.toml".to_string()));
        assert_eq!(get("PILGRIM_LC_SOCKET"), Some(lc_socket(Path::new("w")).display().to_string()));
        assert!(text.lines().any(|l| l == "XDG_RUNTIME_DIR=w/run/xdg"), "a world's commands read their own cockpit document: {text}");
    }

    #[test_id(tc0u75o)]
    #[test]
    fn a_world_is_refused_while_spira_toml_names_a_config() {
        let e = refuse_production(&|k| (k == "SPIRA_TOML").then(|| "c/one-source.toml".to_string())).unwrap_err();
        assert!(e.contains("SPIRA_TOML"), "{e}");
    }

    #[test_id(titb9na)]
    #[test]
    fn a_worlds_test_registry_is_a_file_under_its_own_run_dir() {
        let s = lc_settings(Path::new("w"));
        assert!(s.contains(&("spira.test_registry_path".to_string(), "w/run/test-registry.sqlite".to_string())));
    }

    #[test_id(tzkx3ki)]
    #[test]
    fn a_world_names_a_broker_socket_of_its_own_under_its_run_dir() {
        let s = lc_settings(Path::new("w"));
        assert!(s.contains(&("spira.broker_socket".to_string(), "w/run/broker.sock".to_string())), "{s:?}");
    }

    #[test_id(th0w152)]
    #[test]
    fn only_this_worlds_broker_command_line_matches() {
        let w = Path::new("tmp/w1");
        let line = |args: &[&str]| args.iter().flat_map(|a| a.bytes().chain([0])).collect::<Vec<u8>>();
        let ours = "h/.local/lib/spira-env/bin/mosquitto";
        assert!(is_world_broker(&line(&[ours, "-c", "tmp/w1/run/mosquitto.conf"]), ours, w));
        assert_eq!(broker_argv(ours, w), vec![ours, "-c", "tmp/w1/run/mosquitto.conf"]);
        for other in [
            line(&[ours, "-c", "tmp/w2/run/mosquitto.conf"]), // another world
            line(&["mosquitto", "-c", "tmp/w1/run/mosquitto.conf"]), // one found on PATH
            line(&[ours, "-c", "tmp/w1/run/mosquitto.conf", "x"]),
            line(&["sleep", "30"]),
            Vec::new(), // a zombie's cmdline
        ] {
            assert!(!is_world_broker(&other, ours, w), "{other:?}");
        }
    }

    #[test_id(tcn1jbg)]
    #[test]
    fn a_worlds_broker_is_the_pinned_environments_and_its_absence_is_refused_naming_it() {
        let t = testkit::TempDir::new("simbp");
        let home = t.join("home").display().to_string();
        let want = format!("{}/mosquitto", spira_config::spira_env_bin(&home));
        assert!(broker_program(&home).unwrap_err().contains(&want));
        std::fs::create_dir_all(spira_config::spira_env_bin(&home)).unwrap();
        std::fs::write(&want, "").unwrap();
        assert_eq!(broker_program(&home).unwrap(), want);
    }

    #[test_id(t4qwhtr)]
    #[test]
    fn a_worlds_runtime_serves_the_worlds_config_with_its_runtime_dir_inside_it() {
        let w = Path::new("tmp/pw");
        assert_eq!(runtime_argv(w), ["tmp/pw/release/bin/spira-runtime", "serve"]);
        let env = runtime_env(w, "usr/bin");
        let get = |k: &str| env.iter().find(|(n, _)| *n == k).map(|(_, v)| v.as_str()).unwrap_or_else(|| panic!("{k} unset: {env:?}"));
        assert_eq!(get("SPIRA_TOML"), "tmp/pw/config/sim.toml");
        assert_eq!(get("SPIRA_RELEASE"), "tmp/pw/release");
        assert_eq!(get("HOME"), "tmp/pw/home");
        assert_eq!(get("XDG_RUNTIME_DIR"), "tmp/pw/run/xdg");
        assert_eq!(get("SPIRA_UNITS"), "process", "the in-process host probes read the unit backend from the environment");
        assert_eq!(get("PATH"), "tmp/pw/bin:tmp/pw/release/bin:tmp/pw/release/spira:usr/bin");
    }

    #[test_id(tm3eksw)]
    #[test]
    fn a_world_dir_too_long_for_the_broker_socket_is_refused_naming_it() {
        let fits_lc_only = "w".repeat(SUN_PATH_MAX - LC_SOCKET.len() - 1);
        let e = check_socket_path(Path::new(&fits_lc_only)).unwrap_err();
        assert!(e.contains("broker.sock"), "{e}");
    }

    #[test_id(tbczw37)]
    #[test]
    fn a_worlds_content_writes_name_its_own_writer_credential() {
        let s = lc_settings(Path::new("w"));
        assert!(s.contains(&("spira.beads_sql_writer_password_file".to_string(), "w/config/lc-credential".to_string())));
    }

    #[test_id(t1pjyim)]
    #[test]
    fn the_production_locator_refusal_names_its_exit() {
        let e = refuse_production(&|k| matches!(k, "SPIRA_TOML" | "SPIRA_LC_SOCKET").then(|| "x".to_string())).unwrap_err();
        assert!(e.contains("env -u SPIRA_LC_SOCKET -u SPIRA_TOML") && e.contains("--pilgrim"), "{e}");
    }

    #[test_id(tfh3ys7)]
    #[test]
    fn a_pilgrim_session_names_no_bd_and_sets_aside_the_production_locators() {
        let env = |k: &str| match k {
            "SPIRA_TOML" | "SPIRA_LC_SOCKET" => Some("p".to_string()),
            _ => None,
        };
        let (sets, removes) = pilgrim_session_env(&env);
        assert!(sets.is_empty(), "{sets:?}");
        assert_eq!(removes, vec!["SPIRA_LC_SOCKET", "SPIRA_TOML"]);
    }

    #[test_id(trsuwh5)]
    #[test]
    fn a_worlds_store_is_built_from_the_schema_with_only_dolt_on_path() {
        let t = testkit::TempDir::new("world-store");
        let d = t.path().to_path_buf();
        std::fs::write(d.join("dolt"), "").unwrap();
        let env = |k: &str| (k == "PATH").then(|| d.display().to_string());
        let argv = db_up_argv(&d, &env).unwrap();
        assert!(argv.iter().any(|a| a == "--schema") && !argv.iter().any(|a| a == "--bd"), "{argv:?}");
        assert!(std::fs::read_to_string(d.join("beads-schema.sql")).unwrap().contains("'issue_prefix'"));
        let refused = db_up_argv(&d, &|_| None).unwrap_err();
        assert!(refused.contains("dolt is not on PATH"), "{refused}");
    }

    #[test_id(tdjuyn8)]
    #[test]
    fn a_pilgrim_session_builds_its_world_from_the_active_release() {
        let env = |k: &str| (k == "SPIRA_RELEASE").then(|| "rel".to_string());
        let (sets, _) = pilgrim_session_env(&env);
        assert!(sets.contains(&(RELEASE_ENV, "rel".to_string())), "{sets:?}");
    }

    #[test_id(t7yfs71)]
    #[test]
    fn a_release_repo_holds_the_releases_tree_and_none_of_its_build_output() {
        let t = testkit::TempDir::new("release-repo");
        let rel = t.join("rel");
        for f in ["bin/x", "model-bin/work", "MANIFEST", "spira/testlib/complete.toml", "lifecycle/a.sql"] {
            std::fs::create_dir_all(rel.join(f).parent().unwrap()).unwrap();
            std::fs::write(rel.join(f), "x").unwrap();
        }
        std::os::unix::fs::symlink("../bin/x", rel.join("spira/tool")).unwrap();
        std::os::unix::fs::symlink("a.sql", rel.join("lifecycle/keep")).unwrap();
        std::fs::create_dir_all(rel.join("spira/deep")).unwrap();
        std::os::unix::fs::symlink("../bin/x", rel.join("spira/deep/tool")).unwrap();
        let dst = t.join("repo");
        release_repo(&rel, &dst).unwrap();
        let tree = git(&dst, &["ls-tree", "-r", "--name-only", "HEAD"]).unwrap();
        let files: Vec<&str> = tree.lines().collect();
        assert_eq!(files, vec!["lifecycle/a.sql", "lifecycle/keep", "spira/testlib/complete.toml"]);
        let linked = git(&dst, &["ls-tree", "HEAD", "lifecycle/keep"]).unwrap();
        assert!(linked.starts_with("100644 blob"), "a link to a file is the file, which a world can write: {linked}");
    }
}

#[cfg(test)]
mod world_registry_tests {
    use super::*;

    #[test_id(tlojdqx)]
    #[test]
    fn a_worlds_registry_names_its_own_home_repository_at_its_own_checkout() {
        let t = testkit::TempDir::new("world-registry");
        let w = t.path();
        let spec = repo_set(&[]).unwrap().remove(0);
        std::fs::create_dir_all(w.join(HOME)).unwrap();
        std::fs::write(w.join(HOME).join(REGISTRY_ROWS), registry_rows(w, std::slice::from_ref(&spec))).unwrap();
        let named: Vec<(String, String)> = home_settings(w, "fx")
            .into_iter()
            .filter(|(k, _)| k == "spira.repo_map" || k == "spira.home_repo")
            .map(|(k, v)| (k.replace("spira.", "SPIRA_").to_uppercase(), v))
            .chain([("SPIRA_WORKSPACES".to_string(), w.display().to_string())])
            .collect();
        let declare: Vec<(&str, &str)> = named.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let config = w.join("config/sim.toml");
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        std::fs::rename(spira_config::process::fixture_toml(w, &declare), &config).unwrap();

        let reg = world_registry(w);

        assert_eq!(reg.home_repo(), REPO_NAME);
        assert_eq!(reg.root(REPO_NAME), Some(spec.work(w).display().to_string()));
    }
}

#[cfg(test)]
mod content_sql_tests {
    use super::content_sql_settings;

    #[test_id(t6y1bak)]
    #[test]
    fn a_worlds_content_reads_name_its_fixtures_port_not_the_bases() {
        let s = content_sql_settings("41234");
        assert!(s.contains(&("spira.beads_sql_port".to_string(), "41234".to_string())));
        assert!(s.contains(&("spira.beads_sql_user".to_string(), "root".to_string())));
    }
}

#[cfg(test)]
mod list_pages_tests {
    #[test_id(tb37dmf)]
    #[test]
    fn the_probe_reads_every_row_as_pages_by_cursor_never_a_bare_list() {
        let ids: Vec<String> = (0..super::super::PAGE_ROWS + 3).map(|i| format!("sp-{i:05}")).collect();
        let mut sent: Vec<Vec<String>> = Vec::new();
        let all = super::super::list_pages(&mut |argv| {
            sent.push(argv.iter().map(|a| a.to_string()).collect());
            let after = argv.iter().position(|a| *a == "--after").map(|i| argv[i + 1]);
            let page: Vec<_> = ids.iter().filter(|i| after.is_none_or(|a| i.as_str() > a)).take(super::super::PAGE_ROWS).map(|i| serde_json::json!({ "bead_id": i })).collect();
            Ok(serde_json::Value::Array(page).to_string())
        })
        .unwrap();
        assert_eq!(serde_json::from_str::<Vec<serde_json::Value>>(&all).unwrap().len(), ids.len());
        assert_eq!(sent, [vec!["list", "--limit", "1000"], vec!["list", "--after", "sp-00999", "--limit", "1000"]]);
    }
}

#[cfg(test)]
mod seed_cache_tests {
    #[test_id(tpts335)]
    #[test]
    fn a_seed_cache_that_cannot_be_made_is_refused_naming_its_path() {
        let t = testkit::TempDir::new("seed-cache-refused");
        let file = t.path().join("a-file");
        std::fs::write(&file, "").unwrap();
        let cache = file.join("seed-cache");
        let err = super::super::ensure_seed_in(&cache, &testkit::manifest_dir(), "HEAD").err().expect("refused");
        assert!(err.starts_with(&format!("{}: ", cache.display())), "{err}");
    }
}
