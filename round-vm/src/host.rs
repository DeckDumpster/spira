//! A round on this host (DESIGN.md §2.6a): the VM round script run in the testenv container here,
//! under a home of its own so the build target stays warm between rounds. One host round at a
//! time, held by a kernel lock that dies with its holder; a second round waits for it.

use spira_config::bounded::{bounded_for, Counted as _, CALL_TIMEOUT_SECS};
use spira_config::container_backend::Backend;
use std::fs;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use crate::pressure::HostLoad;
use crate::procs::{command, command_within, feed_script, FileLock};
use crate::run::{
    remote_command, BatchJob, Remote, FOREIGN_SCRIPT, REMOTE_EXIT_FILE, REMOTE_SCRIPT,
};

pub fn image_ref(tag: &str) -> String {
    format!("localhost/spira-testenv:{tag}")
}

use spira_config::container_backend::CLIENT_ENV;

/// The fitness probe's own deadline: a daemon builds the whole `info` reply, helper package
/// lookups included, whatever the client's format asks for, so a busy one outlasts an ordinary call.
const FIT_TIMEOUT_SECS: &str = "60";

/// The container client of one backend. Nothing but the declared endpoint chooses the daemon.
pub struct Client {
    program: String,
    backend: Backend,
    runner: Option<Runner>,
    fit_secs: String,
}

/// Answers a client call from its full argv instead of starting the program.
pub type Runner =
    std::sync::Arc<dyn Fn(&[String]) -> std::io::Result<std::process::Output> + Send + Sync>;

/// What a finished client call looks like to the caller: its exit code and its two streams.
pub fn reply(code: i32, stdout: &str, stderr: &str) -> std::process::Output {
    use std::os::unix::process::ExitStatusExt;
    std::process::Output {
        status: std::process::ExitStatus::from_raw(code << 8),
        stdout: stdout.as_bytes().to_vec(),
        stderr: stderr.as_bytes().to_vec(),
    }
}

impl Client {
    pub fn of(backend: &Backend) -> Client {
        let program = match backend {
            Backend::Podman => "podman",
            Backend::Docker { .. } => "docker",
        };
        Client::at(backend, program)
    }

    pub fn at(backend: &Backend, program: &str) -> Client {
        Client {
            program: program.into(),
            backend: backend.clone(),
            runner: None,
            fit_secs: FIT_TIMEOUT_SECS.into(),
        }
    }

    /// A client whose calls `runner` answers, given each call's argv, program first.
    pub fn scripted(backend: &Backend, runner: Runner) -> Client {
        Client {
            runner: Some(runner),
            ..Client::of(backend)
        }
    }

    /// This client with `secs` as its fitness probe's deadline.
    pub fn fit_within(self, secs: &str) -> Client {
        Client {
            fit_secs: secs.into(),
            ..self
        }
    }

    /// `backend`, and the endpoint a Docker one is declared at.
    pub fn label(&self) -> String {
        match &self.backend {
            Backend::Podman => "podman".into(),
            Backend::Docker { endpoint } => format!("docker at {endpoint}"),
        }
    }

    pub(crate) fn fault(&self, cause: &str) -> String {
        format!("container backend {}: {cause}", self.label())
    }

    fn call(&self, config_dir: &Path, args: &[&str]) -> Result<std::process::Output, String> {
        self.call_within(CALL_TIMEOUT_SECS, config_dir, args)
    }

    fn call_within(
        &self,
        secs: &str,
        config_dir: &Path,
        args: &[&str],
    ) -> Result<std::process::Output, String> {
        let not_runnable = |why: String| {
            self.fault(&format!(
                "the {} client is not runnable: {why}",
                self.backend.name()
            ))
        };
        let o = match &self.runner {
            Some(run) => {
                let mut argv = vec![self.program.clone()];
                if let Backend::Docker { endpoint } = &self.backend {
                    argv.extend(["-H".into(), endpoint.clone()]);
                }
                argv.extend(args.iter().map(|a| a.to_string()));
                run(&argv)
            }
            None => {
                let mut c = bounded_for(&self.program, secs);
                if let Backend::Docker { endpoint } = &self.backend {
                    c.arg("-H").arg(endpoint);
                    for k in CLIENT_ENV {
                        c.env_remove(k);
                    }
                    c.env("DOCKER_CONFIG", config_dir);
                }
                c.args(args).stdin(Stdio::null());
                c.output()
            }
        }
        .map_err(|e| not_runnable(e.to_string()))?;
        match o.status.code() {
            Some(126 | 127) => Err(not_runnable(format!("exit {}", o.status))),
            _ => Ok(o),
        }
    }

    /// `Ok` when the daemon answers and, for Docker, is rootless.
    pub fn fit(&self, config_dir: &Path) -> Result<(), String> {
        // Docker reports rootlessness in `info` alone; Podman needs only to open its store.
        let probe: &[&str] = match self.backend {
            Backend::Podman => &["ps", "--quiet"],
            Backend::Docker { .. } => &["info", "--format", "{{.SecurityOptions}}"],
        };
        let o = self.call_within(&self.fit_secs, config_dir, probe)?;
        if !o.status.success() {
            return Err(self.fault(&format!(
                "the daemon does not answer ({})",
                last_line(&o.stderr)
            )));
        }
        if matches!(self.backend, Backend::Docker { .. })
            && !String::from_utf8_lossy(&o.stdout).contains("name=rootless")
        {
            return Err(self.fault("the daemon is not rootless"));
        }
        Ok(())
    }

    /// Whether the store holds `reference`: `Err` when the backend cannot say, never `Ok(false)`.
    pub fn holds(&self, config_dir: &Path, reference: &str) -> Result<bool, String> {
        self.fit(config_dir)?;
        let o = self.call(
            config_dir,
            &["image", "inspect", "--format", "{{.Id}}", reference],
        )?;
        if o.status.success() {
            return Ok(true);
        }
        let err = String::from_utf8_lossy(&o.stderr).to_lowercase();
        if err.contains("no such image") || err.contains("image not known") {
            return Ok(false);
        }
        Err(self.fault(&format!(
            "the image check failed ({})",
            last_line(&o.stderr)
        )))
    }
}

fn last_line(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("no output")
        .to_string()
}

/// Whether the declared backend's store holds the testenv image `tag`.
pub fn image_present(tag: &str) -> Result<bool, String> {
    image_present_on(&Client::of(&declared_backend()?), tag)
}

/// Whether the store `client` reaches holds the testenv image `tag`.
pub fn image_present_on(client: &Client, tag: &str) -> Result<bool, String> {
    with_config_dir(client, |scratch| client.holds(scratch, &image_ref(tag)))
}

/// Whether the declared backend answers a pass placed on this host.
pub fn backend_fit() -> Result<(), String> {
    let client = Client::of(&declared_backend()?);
    with_config_dir(&client, |scratch| client.fit(scratch))
}

/// The backend the environment or the config file declares: the environment's value wins.
pub fn declared_backend() -> Result<Backend, String> {
    use spira_config::container_backend::{BACKEND_KEY, DOCKER_HOST_KEY};
    Backend::parse(
        &crate::config::declared(BACKEND_KEY).unwrap_or_default(),
        &crate::config::declared(DOCKER_HOST_KEY).unwrap_or_default(),
    )
}

/// A scripted client reads no client config, so it gets no scratch directory.
fn with_config_dir<T>(
    client: &Client,
    f: impl FnOnce(&Path) -> Result<T, String>,
) -> Result<T, String> {
    if client.runner.is_some() {
        return f(Path::new(""));
    }
    let scratch = crate::procs::scratch_dir("container-client");
    let out = f(&scratch);
    let _ = fs::remove_dir_all(&scratch);
    out
}

pub const HOST_HANDLE: &str = "host";
pub const SLOT_FILE: &str = "host-round.lock";
pub const PASS_GROUP_FILE: &str = "round-pass.group";
/// The prefix of a foreign entry's records under its home: `<record>.cid` is the container's id,
/// `<record>` the daemon that started it. Each launch takes a name of its own: podman deletes a
/// container's cidfile with the container, which would take a later launch's at the same path.
#[macro_export]
macro_rules! entry_record {
    () => {
        "round-entry"
    };
}

/// The home a host round runs under: one per `run_dir`, shared by every pass on this host.
pub fn round_home(run_dir: &Path) -> PathBuf {
    run_dir.join("host-round")
}

/// A foreign round's home: [`FOREIGN_SCRIPT`] removes `~/round-work`, which under [`round_home`]
/// holds the harness round's warm build target.
pub fn foreign_home(run_dir: &Path) -> PathBuf {
    run_dir.join("host-round-foreign")
}

pub struct HostPlan {
    pub home: PathBuf,
    /// The gate target root, where a round's build is kept for the landing to hand to gates.
    pub target_root: Option<PathBuf>,
    /// The backend a pass on this host starts its containers on.
    pub container: Backend,
    pub load: Box<dyn Fn() -> HostLoad + Sync>,
    pub remote: Box<dyn Remote>,
    /// [`Remote`] over [`foreign_home`].
    pub foreign_remote: Box<dyn Remote>,
    /// How a round waits between attempts at the foreign cache's exclusive lock.
    pub cache_pause: Box<dyn Fn(Duration) + Sync>,
}

impl HostPlan {
    /// `None` when `SPIRA_ROUND_VM_HOST` is `off`; any other word is refused rather than read as on.
    pub fn from_config(
        run_dir: &Path,
        get: &dyn Fn(&str) -> Option<String>,
    ) -> Result<Option<HostPlan>, String> {
        match get("SPIRA_ROUND_VM_HOST").as_deref().unwrap_or("on") {
            "off" => return Ok(None),
            "on" => {}
            other => {
                return Err(format!(
                    "round-vm: SPIRA_ROUND_VM_HOST = {other:?} is not on or off"
                ))
            }
        }
        let container = Backend::parse(
            &get(spira_config::container_backend::BACKEND_KEY).unwrap_or_default(),
            &get(spira_config::container_backend::DOCKER_HOST_KEY).unwrap_or_default(),
        )?;
        Ok(Some(HostPlan {
            home: round_home(run_dir),
            target_root: gate::target::root(
                &get("SPIRA_GATE_TARGET_ROOT").unwrap_or_default(),
                &run_dir.to_string_lossy(),
                gate::target::on_tmpfs(Path::new(system_paths::TMP)),
            ),
            container,
            remote: Box::new(LocalRemote {
                home: round_home(run_dir),
            }),
            foreign_remote: Box::new(LocalRemote {
                home: foreign_home(run_dir),
            }),
            load: Box::new(crate::pressure::host_load),
            cache_pause: Box::new(std::thread::sleep),
        }))
    }
}

/// The host round slot. Dropping it, or the holder dying, frees it.
pub struct HostSlot {
    _lock: FileLock,
}

impl HostSlot {
    /// `None` when another host round holds it. `repo` is the repository the round is for, so a
    /// gate of any other repository is not held back by it.
    pub fn try_take(state_dir: &Path, repo: Option<&str>) -> Result<Option<HostSlot>, String> {
        let path = state_dir.join(SLOT_FILE);
        Ok(FileLock::try_exclusive(&path)?.map(|_lock| {
            let text = match repo {
                Some(r) => format!("pid {} repo {r}", std::process::id()),
                None => format!("pid {}", std::process::id()),
            };
            let _ = fs::write(&path, text);
            HostSlot { _lock }
        }))
    }

    /// Whether a host round holds the slot now. Holds nothing past the call and writes nothing; an
    /// unreadable slot reads as free.
    pub fn is_held(state_dir: &Path) -> bool {
        let path = state_dir.join(SLOT_FILE);
        path.exists() && matches!(FileLock::try_exclusive(&path), Ok(None))
    }

    /// Whether a round holds the slot, and the repository it recorded; `None` there is a holder
    /// that named none, which holds back every repository.
    pub fn state(state_dir: &Path) -> (bool, Option<String>) {
        if !Self::is_held(state_dir) {
            return (false, None);
        }
        let text = fs::read_to_string(state_dir.join(SLOT_FILE)).unwrap_or_default();
        let repo = text
            .split_once(" repo ")
            .map(|(_, r)| r.trim().to_string())
            .filter(|r| !r.is_empty());
        (true, repo)
    }

    /// Who holds the slot, as its holder recorded it.
    pub fn holder(state_dir: &Path) -> String {
        fs::read_to_string(state_dir.join(SLOT_FILE))
            .ok()
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| "a holder that recorded no pid".into())
    }
}

/// Where waiters for the host slot line up: one ticket file per waiter, named by when it asked,
/// held under a lock that dies with the waiter.
pub use round_codes::SLOT_WAIT_FILE;
pub const QUEUE_DIR: &str = "host-round-queue";

/// A place in the line for the host slot. Dropping it, or the waiter dying, leaves the line.
pub struct SlotTicket {
    name: String,
    dir: PathBuf,
    _lock: FileLock,
}

impl SlotTicket {
    pub fn join(state_dir: &Path) -> Result<SlotTicket, String> {
        let dir = state_dir.join(QUEUE_DIR);
        loop {
            let asked = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            let name = format!("{asked:039}-{}", std::process::id());
            if let Some(_lock) = FileLock::try_exclusive(&dir.join(&name))? {
                return Ok(SlotTicket { name, dir, _lock });
            }
        }
    }

    /// How many live waiters asked before this one. A ticket whose waiter died is removed.
    pub fn ahead(&self) -> Result<usize, String> {
        let mut earlier: Vec<String> = fs::read_dir(&self.dir)
            .map_err(|e| format!("{}: {e}", self.dir.display()))?
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .filter(|n| *n < self.name)
            .collect();
        earlier.sort();
        let mut live = 0;
        for name in earlier {
            let path = self.dir.join(&name);
            match FileLock::try_exclusive(&path)? {
                Some(_dead) => {
                    let _ = fs::remove_file(&path);
                }
                None => live += 1,
            }
        }
        Ok(live)
    }
}

impl Drop for SlotTicket {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.dir.join(&self.name));
    }
}

/// What the round's private `HOME` would hide that the host already has: the operator's own
/// container store and container config. Declared here, once; the round's `HOME` stays its own.
pub fn operator_dirs(get: &dyn Fn(&str) -> Option<String>) -> Vec<(&'static str, String)> {
    let Some(home) = get("HOME").filter(|h| !h.is_empty()) else {
        return Vec::new();
    };
    let pick = |key: &str, rel: &str| {
        get(key)
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| format!("{home}/{rel}"))
    };
    vec![
        ("XDG_DATA_HOME", pick("XDG_DATA_HOME", ".local/share")),
        ("XDG_CONFIG_HOME", pick("XDG_CONFIG_HOME", ".config")),
    ]
}

/// The search path a round script starts with on this host: what a fresh login on a round VM has.
/// The script sets its own `PATH` in its preflight; nothing of the caller's is on it.
pub const LOGIN_PATH: &str = system_paths::LOGIN_PATH;

/// [`LOGIN_PATH`], with the folder of the pinned tools before it where the system has none of its
/// own: the scripts detach with `setsid`, which this process's `path` finds and a Mac lacks.
fn login_path(path: Option<&str>) -> String {
    let pinned = path
        .filter(|_| cfg!(target_os = "macos"))
        .and_then(|p| std::env::split_paths(p).find(|d| d.join("setsid").is_file()));
    match pinned {
        Some(d) => format!("{}:{LOGIN_PATH}", d.display()),
        None => LOGIN_PATH.to_string(),
    }
}

/// The caller's variables a host round is started with, besides its own `HOME`. A round VM's
/// script starts in a fresh login, so this one starts with a cleared environment and these alone:
/// who the user is, the user's session bus and runtime directory (rootless podman and
/// `systemctl --user` need both), the operator's container store ([`operator_dirs`]) and
/// [`login_path`]. Nothing the scheduler exports for itself reaches the round: an inherited
/// `SPIRA_HOME` once made a round read its tree's config against the active release's registry.
pub fn round_env(get: &dyn Fn(&str) -> Option<String>) -> Vec<(&'static str, String)> {
    let mut env: Vec<(&'static str, String)> = vec![("PATH", login_path(get("PATH").as_deref()))];
    for key in [
        "USER",
        "LOGNAME",
        "LANG",
        "SHELL",
        "XDG_RUNTIME_DIR",
        "DBUS_SESSION_BUS_ADDRESS",
    ] {
        if let Some(v) = get(key).filter(|v| !v.is_empty()) {
            env.push((key, v));
        }
    }
    env.extend(operator_dirs(get));
    env
}

/// The host's test-only daemon, which a host round's script hands to the tests that declare the
/// need, and the directory of the `docker` client this process finds, which the script's cleared
/// `PATH` does not hold. A refused socket is handed on as the refusal, so the script's fault
/// names it; with no run directory the script faults on the round image's endpoint.
pub fn test_daemon_env(
    declared: &dyn Fn(&str) -> Option<String>,
    path: Option<&std::ffi::OsStr>,
) -> Vec<(&'static str, String)> {
    use spira_config::container_backend::{test_docker_socket, TEST_SOCKET_KEY};
    let Some(run) = declared("SPIRA_RUN") else {
        return Vec::new();
    };
    let host = match test_docker_socket(&declared(TEST_SOCKET_KEY).unwrap_or_default(), &run) {
        Ok(socket) => format!("unix://{socket}"),
        Err(refused) => return vec![("ROUND_TEST_DOCKER_HOST", format!("unusable: {refused}"))],
    };
    let mut env = vec![("ROUND_TEST_DOCKER_HOST", host)];
    let client = path.and_then(|p| {
        std::env::split_paths(p)
            .map(|d| d.join("docker"))
            .find(|c| c.is_file())
    });
    if let Some(dir) = client
        .and_then(|c| c.canonicalize().ok())
        .and_then(|c| c.parent().map(Path::to_path_buf))
    {
        env.push(("ROUND_TEST_DOCKER_BIN", dir.display().to_string()));
    }
    env
}

/// What a host round leaves under its home that nothing reads again: the testenv scratch and the
/// attribution work trees, results and build. The warm build target, resume store and releases stay.
pub const RECLAIMED: [&str; 4] = ["round-scratch", "attr", "attr-results", "attr-target"];

/// Removes [`RECLAIMED`] from `home`, saying how many bytes each held and any it could not remove.
/// The caller holds the host slot, so nothing else is running in the home.
pub fn reclaim(home: &Path) {
    use std::os::unix::fs::MetadataExt;
    for name in RECLAIMED {
        let path = home.join(name);
        let Ok(meta) = path.symlink_metadata() else {
            continue;
        };
        let bytes = crate::run::tree_bytes(&path, meta.dev());
        let removed = fs::remove_dir_all(&path).or_else(|first| {
            let made_writable = command("chmod")
                .arg("-R")
                .arg("u+rwX")
                .arg(&path)
                .counted()
                .status()
                .is_ok_and(|s| s.success());
            if made_writable {
                fs::remove_dir_all(&path)
            } else {
                Err(first)
            }
        });
        match removed {
            Ok(()) => eprintln!("round-vm: reclaimed {} ({bytes} bytes)", path.display()),
            Err(e) => eprintln!("round-vm: could not reclaim {}: {e}", path.display()),
        }
    }
}

/// [`Remote`] over this machine: the VM's `$HOME` is `home`, and no ssh or rsync is involved.
pub struct LocalRemote {
    pub home: PathBuf,
}

/// A signalled pass's bounds: the containers' removal, then the results' copy.
pub struct SignalBounds {
    pub reap: Duration,
    pub copy_by: Instant,
}

impl SignalBounds {
    /// A hung removal leaves the copy a third of what is left.
    fn until(deadline: Instant, now: Instant) -> Self {
        SignalBounds {
            reap: deadline.saturating_duration_since(now) * 2 / 3,
            copy_by: deadline,
        }
    }
}

impl LocalRemote {
    pub(crate) fn script(job: &BatchJob) -> &'static str {
        if job.ci_entry.is_some() {
            FOREIGN_SCRIPT
        } else {
            REMOTE_SCRIPT
        }
    }

    fn at(&self, rel: &str) -> PathBuf {
        let p = Path::new(rel);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            self.home.join(p)
        }
    }

    fn shell(&self, script: &str) -> std::process::Command {
        self.shell_declaring(script, &crate::config::declared)
    }

    fn shell_declaring(
        &self,
        script: &str,
        declared: &dyn Fn(&str) -> Option<String>,
    ) -> std::process::Command {
        let mut c = command("bash");
        c.arg("-c")
            .arg(script)
            .current_dir(&self.home)
            .env_clear()
            .env("HOME", &self.home);
        for (k, v) in round_env(&|k| std::env::var(k).ok()) {
            c.env(k, v);
        }
        for (k, v) in test_daemon_env(declared, std::env::var_os("PATH").as_deref()) {
            c.env(k, v);
        }
        c
    }

    fn group_file(&self) -> PathBuf {
        self.home.join(PASS_GROUP_FILE)
    }

    /// Kills the pass script this home last started, with everything it started. A pass left
    /// running here shares the checkout, the build target and the results of the pass after it,
    /// and writes a warm cache its dead round no longer locks.
    pub fn stop_pass(&self) {
        self.stop_pass_of(None);
    }

    /// [`Self::stop_pass`], only when the recorded pass was started by `owner`: a round that
    /// ends must not kill the pass of another round-vm process. Returns, and prints, a line for
    /// each entry or fixture container that could not be removed; its record stays.
    pub fn stop_pass_of(&self, owner: Option<u32>) -> Vec<String> {
        self.halt(owner, true, None)
    }

    /// `say`: whether a check container left behind is printed here, or only in the results.
    /// `within`: how long the caller can wait for their removal.
    fn halt(&self, owner: Option<u32>, say: bool, within: Option<Duration>) -> Vec<String> {
        let text = fs::read_to_string(self.group_file()).unwrap_or_default();
        let mut words = text.split_whitespace();
        let pgid = words
            .next()
            .and_then(|p| p.parse::<i32>().ok())
            .filter(|p| *p > 1);
        let started = words.next().map(str::to_string);
        if owner.is_some() && self.pass_owner() != owner {
            return Vec::new();
        }
        let _ = fs::remove_file(self.group_file());
        if let Some(pgid) = pgid {
            Self::kill_pass(pgid, started);
        }
        let by = within.map(|w| Instant::now() + w);
        let mut left = self.remove_entry_containers(within);
        for line in &left {
            eprintln!("{line}");
        }
        self.remove_check_containers(say, by.map(|b| b.saturating_duration_since(Instant::now())));
        let fixtures =
            self.remove_fixtures(by.map(|b| b.saturating_duration_since(Instant::now())));
        for line in &fixtures {
            eprintln!("{line}");
        }
        left.extend(fixtures);
        left
    }

    /// [`crate::fixtures::reap`] over this home, not joined past `within`.
    fn remove_fixtures(&self, within: Option<Duration>) -> Vec<String> {
        let client = entry_client();
        let ended: crate::fixtures::Ended =
            |pid| i32::try_from(pid).ok().and_then(proc_start).is_none();
        let lines = |left: Vec<crate::fixtures::Left>| left.iter().map(|l| l.line()).collect();
        let Some(within) = within else {
            return lines(crate::fixtures::reap(&self.home, ended, &client));
        };
        let held = crate::fixtures::held(&self.home, ended);
        let home = self.home.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(crate::fixtures::reap(&home, ended, &client)));
        lines(rx.recv_timeout(within).unwrap_or_else(|_| {
            held.into_iter()
                .map(|(record, id)| crate::fixtures::Left {
                    container: spira_config::pass_fixtures::container(&record),
                    id: id.unwrap_or_else(|| crate::fixtures::NO_ID.into()),
                    why: "its removal was not confirmed before the pass had to end".into(),
                })
                .collect()
        }))
    }

    /// [`reap_entry_containers`] over this home, not joined past `within`.
    fn remove_entry_containers(&self, within: Option<Duration>) -> Vec<String> {
        let client = entry_client();
        let Some(within) = within else {
            return reap_entry_containers(&self.home, &client);
        };
        let home = self.home.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(reap_entry_containers(&home, &client)));
        rx.recv_timeout(within).unwrap_or_else(|_| {
            entry_records(&self.home)
                .iter()
                .filter_map(|r| r.id())
                .map(|id| {
                    unremoved_entry(
                        &id,
                        "its removal was not confirmed before the pass had to end",
                    )
                })
                .collect()
        })
    }

    /// The check containers a killed policy entry left recorded under this home.
    fn remove_check_containers(&self, say: bool, within: Option<Duration>) {
        let records = self.home.join(crate::policy_run::CHECK_RECORDS);
        // The fixtures' own directory in there is not a check record.
        if fs::read_dir(records).map_or(true, |d| d.flatten().all(|e| e.path().is_dir())) {
            return;
        }
        let mut reap = self.shell(&crate::policy_run::reap_script());
        reap.stdin(Stdio::null());
        // Not joined past `within`: a daemon that hangs must not spend what the caller has left.
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(reap.counted().output()));
        let done = match within {
            Some(within) => rx.recv_timeout(within).ok(),
            None => rx.recv().ok(),
        };
        match done {
            Some(Ok(o)) if !o.status.success() && say => {
                eprint!("{}", String::from_utf8_lossy(&o.stderr))
            }
            Some(Ok(_)) => {}
            Some(Err(e)) => eprintln!("round-vm: could not remove the check containers: {e}"),
            None => self.say_unconfirmed(),
        }
    }

    fn say_unconfirmed(&self) {
        let results = self.at(crate::run::REMOTE_RESULTS);
        let why = "its removal was not confirmed before the pass had to end";
        for (name, id) in crate::policy_run::recorded_containers(&self.home) {
            eprintln!("round-vm: check {name}: container {id} could not be removed: {why}");
            if results.is_dir() {
                if let Err(e) = crate::policy_run::write_unremoved(&results, &name, &id, why) {
                    eprintln!("round-vm: {}: {e}", results.display());
                }
            }
        }
    }

    /// Ends the pass a signalled round-vm has running here, keeping what a signalled VM run
    /// keeps. A home running another's pass, or none, holds some other round's results.
    pub fn end_signalled_pass(
        &self,
        owner: u32,
        results_dir: &Path,
        scratch: &Path,
        deadline: Instant,
    ) {
        let bounds = SignalBounds::until(deadline, Instant::now());
        self.end_signalled_pass_within(owner, results_dir, scratch, bounds);
    }

    /// [`Self::end_signalled_pass`] with its bounds given. The copy returns as soon as it is done.
    pub fn end_signalled_pass_within(
        &self,
        owner: u32,
        results_dir: &Path,
        scratch: &Path,
        bounds: SignalBounds,
    ) {
        let ours = self.pass_owner() == Some(owner);
        // Stopped before the copy: a slow copy must not outlast the caller's kill-after with the
        // pass and its container still running. The files stay on disk.
        self.halt(Some(owner), true, Some(bounds.reap));
        if ours {
            let home = std::sync::Arc::new(LocalRemote {
                home: self.home.clone(),
            });
            match crate::run::salvage_results(home, "", results_dir, scratch, bounds.copy_by.saturating_duration_since(Instant::now())) {
                Some(n) => eprintln!("round-vm run: salvaged {n} suite result(s) from the host pass before stopping it"),
                None => eprintln!("round-vm run: the host pass's results could not be copied; they stay under {}", self.home.display()),
            }
        }
    }

    fn pass_owner(&self) -> Option<u32> {
        fs::read_to_string(self.group_file())
            .ok()?
            .split_whitespace()
            .nth(2)?
            .parse()
            .ok()
    }

    fn kill_pass(pgid: i32, started: Option<String>) {
        let ours = match (proc_start(pgid), started) {
            (Some(now), Some(then)) => now == then,
            (None, _) => true,
            (Some(_), None) => false,
        };
        if !ours || !group_live(pgid) {
            return;
        }
        // The launcher detaches its runner into a session of its own: found by descent, while
        // the launcher still lives to be the parent.
        let groups = groups_under(pgid);
        for g in &groups {
            // A process group this home's pass script leads or started.
            let _ = spira_provider_sdk::process::kill_group(*g);
        }
        // clock-safe: a cap on the wait for the killed groups to be reaped
        for _ in 0..500 {
            if !groups.iter().any(|g| group_live(*g)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn start_pass(&self, mut cmd: std::process::Command) -> std::io::Result<std::process::Child> {
        self.stop_pass();
        let child = cmd.process_group(0).counted().spawn()?;
        let id = child.id();
        let line = format!(
            "{id} {} {}\n",
            proc_start(id as i32).unwrap_or_default(),
            std::process::id()
        );
        let _ = fs::write(self.group_file(), line);
        Ok(child)
    }

    fn pull_from(
        &self,
        remote_path: &str,
        local: &Path,
        within: Option<Duration>,
    ) -> Result<(), crate::run::PullError> {
        let from = self.at(remote_path);
        if !from.exists() {
            return Err(crate::run::PullError::Missing(format!(
                "{}: no such file or directory",
                from.display()
            )));
        }
        if from.is_dir() {
            Ok(Self::copy_dir(&from, local, within)?)
        } else {
            fs::create_dir_all(local).map_err(|e| format!("{}: {e}", local.display()))?;
            let to = local.join(
                from.file_name()
                    .ok_or_else(|| format!("{remote_path}: no file name"))?,
            );
            Ok(fs::copy(&from, &to)
                .map(|_| ())
                .map_err(|e| format!("{}: {e}", from.display()))?)
        }
    }

    fn copy_dir(from: &Path, to: &Path, within: Option<Duration>) -> Result<(), String> {
        fs::create_dir_all(to).map_err(|e| format!("{}: {e}", to.display()))?;
        let st = command_within("cp", within)
            .arg("-a")
            .arg(format!("{}/.", from.display()))
            .arg(to)
            .stdin(Stdio::null())
            .counted()
            .output()
            .map_err(|e| format!("cp: {e}"))?;
        if st.status.success() {
            Ok(())
        } else {
            Err(format!(
                "cp {} exited {}: {}",
                from.display(),
                st.status.code().unwrap_or(-1),
                String::from_utf8_lossy(&st.stderr).trim()
            ))
        }
    }
}

impl Remote for LocalRemote {
    fn reachable(&self, _addr: &str) -> bool {
        fs::create_dir_all(&self.home).is_ok()
    }

    fn run_batch(&self, _addr: &str, job: &BatchJob) -> Result<i32, String> {
        fs::create_dir_all(&self.home).map_err(|e| format!("{}: {e}", self.home.display()))?;
        let mut shell = self.shell(&remote_command(job));
        shell.stdin(Stdio::piped());
        let mut child = self.start_pass(shell).map_err(|e| format!("bash: {e}"))?;
        feed_script(&mut child, Self::script(job).as_bytes()).map_err(|e| format!("stdin: {e}"))?;
        loop {
            if let Some(st) = child.try_wait().map_err(|e| format!("bash: {e}"))? {
                // The pass ended by itself: what it could not remove is in its results.
                self.halt(None, false, None);
                return Ok(st.code().unwrap_or(255));
            }
            if job.cancel.is_raised() {
                self.stop_pass();
                let _ = child.wait();
                return Ok(255);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn clear_results(&self, _addr: &str) -> Result<(), String> {
        let dir = self.at(crate::run::REMOTE_RESULTS);
        match fs::remove_dir_all(&dir) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(format!("{}: {e}", dir.display()))
            }
            _ => Ok(()),
        }
    }

    fn round_started(&self, _addr: &str) -> bool {
        fs::metadata(self.home.join(crate::vm_fault::SCRIPT_LOG_FILE))
            .map(|m| m.len() > 0)
            .unwrap_or(false)
    }

    fn boot_log_tail(&self, _addr: &str) -> Result<String, String> {
        Ok(String::new())
    }

    fn pull(
        &self,
        _addr: &str,
        remote_path: &str,
        local: &Path,
    ) -> Result<(), crate::run::PullError> {
        self.pull_from(remote_path, local, None)
    }

    fn pull_within(
        &self,
        _addr: &str,
        remote_path: &str,
        local: &Path,
        within: Duration,
    ) -> Result<(), crate::run::PullError> {
        self.pull_from(remote_path, local, Some(within))
    }

    fn push(&self, _addr: &str, local: &Path, remote_path: &str) -> Result<(), String> {
        Self::copy_dir(local, &self.at(remote_path), None)
    }

    fn await_exit(
        &self,
        _addr: &str,
        within: Duration,
        _ssh_log: &Path,
    ) -> Result<Option<i32>, String> {
        let deadline = Instant::now() + within;
        let file = self.home.join(REMOTE_EXIT_FILE);
        loop {
            if let Ok(text) = fs::read_to_string(&file) {
                return match text
                    .trim()
                    .strip_prefix("rc=")
                    .and_then(|n| n.parse::<i32>().ok())
                {
                    Some(rc) => Ok(Some(rc)),
                    None => Err(format!(
                        "{REMOTE_EXIT_FILE} holds {:?}, not rc=N",
                        text.trim()
                    )),
                };
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
            std::thread::sleep(
                Duration::from_millis(200).min(deadline.saturating_duration_since(Instant::now())),
            );
        }
    }

    fn run_attr(&self, _addr: &str, job: &crate::spool::AttrJob) -> Result<i32, String> {
        let mut child = self
            .shell(&crate::spool::attr_command(job))
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .counted()
            .spawn()
            .map_err(|e| format!("bash: {e}"))?;
        feed_script(&mut child, crate::spool::REMOTE_ATTR_SCRIPT.as_bytes())
            .map_err(|e| format!("stdin: {e}"))?;
        Ok(child
            .wait()
            .map_err(|e| format!("bash: {e}"))?
            .code()
            .unwrap_or(255))
    }
}

/// One foreign entry record under a pass's home.
struct EntryRecord {
    cid_file: PathBuf,
    daemon_file: PathBuf,
}

impl EntryRecord {
    fn id(&self) -> Option<String> {
        let id = fs::read_to_string(&self.cid_file).ok()?.trim().to_string();
        (!id.is_empty()).then_some(id)
    }

    /// The daemon that started the container, never the one declared now.
    fn backend(&self) -> Result<Backend, String> {
        let text = fs::read_to_string(&self.daemon_file).map_err(|e| {
            format!(
                "{} records no daemon ({e}); remove the container by hand, then delete {}",
                self.daemon_file.display(),
                self.cid_file.display()
            )
        })?;
        // Written by bash's `%q`.
        let value = |key: &str| {
            text.lines()
                .find_map(|l| l.strip_prefix(key)?.strip_prefix('='))
                .map(|v| {
                    if v == "''" {
                        String::new()
                    } else {
                        v.replace('\\', "")
                    }
                })
                .unwrap_or_default()
        };
        Backend::parse(
            &value("SPIRA_CONTAINER_BACKEND"),
            &value("SPIRA_DOCKER_HOST"),
        )
        .map_err(|e| format!("{}: {e}", self.daemon_file.display()))
    }

    /// The id goes first: a daemon record with no id is nothing to remove. A podman daemon has
    /// already deleted the id's file when it removed the container.
    fn discard(&self) -> std::io::Result<()> {
        for file in [&self.cid_file, &self.daemon_file] {
            match fs::remove_file(file) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        Ok(())
    }
}

/// The record files under `home`: the id files, or the daemon files.
fn entry_files(home: &Path, ids: bool) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = fs::read_dir(home)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            let name = e.file_name();
            let name = name.to_string_lossy();
            name.starts_with(entry_record!()) && name.ends_with(".cid") == ids
        })
        .map(|e| e.path())
        .collect();
    files.sort();
    files
}

fn entry_records(home: &Path) -> Vec<EntryRecord> {
    entry_files(home, true)
        .into_iter()
        .map(|cid_file| EntryRecord {
            daemon_file: cid_file.with_extension(""),
            cid_file,
        })
        .collect()
}

fn unremoved_entry(id: &str, why: &str) -> String {
    format!("round-vm: could not remove the entry's container {id}: {why}")
}

/// Removes each foreign entry container recorded under `home`, on the daemon that started it, and
/// drops a record only once that daemon no longer holds the id. Returns a line for each one left.
/// No pass may be running in `home`: a daemon file with no id yet is dropped.
pub fn reap_entry_containers(home: &Path, client: &dyn Fn(&Backend) -> Client) -> Vec<String> {
    for file in entry_files(home, false) {
        if !file.with_extension("cid").exists() {
            let _ = fs::remove_file(&file);
        }
    }
    entry_records(home)
        .iter()
        .filter_map(|record| {
            let Some(id) = record.id() else {
                let _ = record.discard();
                return None;
            };
            let removed = record.backend().and_then(|backend| {
                let client = client(&backend);
                remove_confirmed(&client, &id).map_err(|why| client.fault(&why))
            });
            removed
                .and_then(|()| record.discard().map_err(|e| e.to_string()))
                .err()
                .map(|why| unremoved_entry(&id, &why))
        })
        .collect()
}

/// The deadline of each call that removes a container.
const REMOVE_TIMEOUT_SECS: &str = "30";

/// `Ok` only when the daemon answers that it holds no container `reference`, an ID or a name.
pub(crate) fn confirm_gone(client: &Client, reference: &str) -> Result<(), String> {
    with_config_dir(client, |scratch| answers_gone(client, scratch, reference))
}

fn answers_gone(client: &Client, scratch: &Path, reference: &str) -> Result<(), String> {
    let o = client.call_within(
        REMOVE_TIMEOUT_SECS,
        scratch,
        &["container", "inspect", "--format", "{{.Id}}", reference],
    )?;
    if o.status.success() {
        return Err("the daemon still holds it".into());
    }
    if spira_config::pass_fixtures::says_no_such(&String::from_utf8_lossy(&o.stderr)) {
        return Ok(());
    }
    Err(last_line(&o.stderr))
}

/// `Ok` only when the daemon answers that it holds no container of that id.
pub(crate) fn remove_confirmed(client: &Client, id: &str) -> Result<(), String> {
    with_config_dir(client, |scratch| {
        let call = |args: &[&str]| client.call_within(REMOVE_TIMEOUT_SECS, scratch, args);
        let gone = || answers_gone(client, scratch, id);
        if gone().is_ok() {
            return Ok(());
        }
        let removal: &[&str] = match client.backend {
            Backend::Podman => &["rm", "--force", "--ignore", "--time", "0", id],
            // `docker rm --force` may first wait out the stop timeout; `kill` does not.
            Backend::Docker { .. } => {
                let _ = call(&["kill", id]);
                &["rm", "--force", "--volumes", id]
            }
        };
        let said = match call(removal) {
            Ok(o) if o.status.success() => None,
            Ok(o) => Some(last_line(&o.stderr)),
            Err(e) => Some(e),
        };
        // A removal already under way, as `--rm` starts one, is waited for.
        if said
            .as_deref()
            .is_some_and(|s| s.contains("already in progress"))
        {
            // clock-safe: a cap on the wait for the daemon to finish its own removal
            for _ in 0..50 {
                if gone().is_ok() {
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        }
        gone().map_err(|held| said.unwrap_or(held))
    })
}

#[cfg(test)]
thread_local! {
    static SCRIPTED_ENTRY_DAEMON: std::cell::RefCell<Option<Runner>> = const { std::cell::RefCell::new(None) };
}

/// The client of a recorded backend; a test on this thread may script its daemon.
fn entry_client() -> impl Fn(&Backend) -> Client + Send + 'static {
    #[cfg(test)]
    let scripted = SCRIPTED_ENTRY_DAEMON.with(|s| s.borrow().clone());
    #[cfg(not(test))]
    let scripted: Option<Runner> = None;
    move |backend| match &scripted {
        Some(runner) => Client::scripted(backend, runner.clone()),
        None => Client::of(backend),
    }
}

/// `pgid` and the group of every descendant of the process leading it.
fn groups_under(pgid: i32) -> std::collections::BTreeSet<i32> {
    // SAFETY: getpgrp has no preconditions.
    let own = unsafe { libc::getpgrp() };
    groups_by_descent(pgid, own, spira_config::bounded::children, |pid| {
        i32::try_from(spira_config::proc_table::info(pid)?.group).ok()
    })
}

fn groups_by_descent(
    pgid: i32,
    own: i32,
    children: impl Fn(u32) -> Vec<u32>,
    group: impl Fn(u32) -> Option<i32>,
) -> std::collections::BTreeSet<i32> {
    let mut groups = std::collections::BTreeSet::from([pgid]);
    let mut tree = vec![pgid as u32];
    while let Some(at) = tree.pop() {
        for pid in children(at) {
            groups.extend(group(pid).filter(|g| *g > 1));
            tree.push(pid);
        }
    }
    groups.remove(&own);
    groups
}

/// Whether process group `pgid` has a member that is not its killed, unreaped leader.
fn group_live(pgid: i32) -> bool {
    // SAFETY: signal 0 sends nothing.
    let any = unsafe { libc::kill(-pgid, 0) == 0 };
    any && !leader_is_zombie(pgid)
}

fn leader_is_zombie(pid: i32) -> bool {
    u32::try_from(pid)
        .ok()
        .and_then(spira_config::proc_table::info)
        .is_some_and(|i| i.ended)
}

/// When the process started, which tells a pid's reuse.
fn proc_start(pid: i32) -> Option<String> {
    use spira_config::admission::{Procs, RealProcs};
    RealProcs
        .start_of(u32::try_from(pid).ok()?)
        .map(|t| t.to_string())
}

#[cfg(test)]
mod tests {
    #[test_id(ttqpvte)]
    #[test]
    fn a_host_pass_is_handed_the_configured_test_daemon_and_the_client_it_finds() {
        let d = crate::testutil::TempDir::new();
        std::fs::write(d.path().join("docker"), "").unwrap();
        let root = d.path().display().to_string();
        let run = |k: &str| (k == "SPIRA_RUN").then(|| root.clone());
        let env = super::test_daemon_env(&run, Some(d.path().as_os_str()));
        let client = d.path().canonicalize().unwrap().display().to_string();
        assert_eq!(
            env,
            [
                (
                    "ROUND_TEST_DOCKER_HOST",
                    format!("unix://{root}/test-docker/spira-test-docker.sock")
                ),
                ("ROUND_TEST_DOCKER_BIN", client),
            ]
        );
        let own = |k: &str| match k {
            "SPIRA_RUN" => Some(root.clone()),
            "SPIRA_TEST_DOCKER_SOCKET" => Some(d.path().join("docker.sock").display().to_string()),
            _ => None,
        };
        let refused = super::test_daemon_env(&own, None);
        assert!(
            matches!(&refused[..], [(_, why)] if why.starts_with("unusable: ")
                && why.contains("SPIRA_TEST_DOCKER_SOCKET") && why.contains("docker.sock")),
            "never another daemon: {refused:?}"
        );
        let child = super::LocalRemote {
            home: d.path().to_path_buf(),
        }
        .shell_declaring("echo \"$ROUND_TEST_DOCKER_HOST\"", &run)
        .output()
        .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&child.stdout).trim(),
            format!("unix://{root}/test-docker/spira-test-docker.sock")
        );
    }

    #[test_id(t1poxqo)]
    #[test]
    fn a_pass_stop_finds_the_groups_below_its_leader_by_descent_and_leaves_out_its_own() {
        let kids = |p: u32| match p {
            10 => vec![11],
            11 => vec![12, 13],
            _ => vec![],
        };
        let group = |p: u32| {
            Some(match p {
                11 => 10,
                12 => 12,
                _ => 99,
            })
        };
        assert_eq!(
            groups_by_descent(10, 1234, kids, group),
            [10, 12, 99].into()
        );
        assert_eq!(groups_by_descent(10, 99, kids, group), [10, 12].into());
    }

    #[test_id(tga6f59)]
    #[test]
    fn a_group_is_live_until_its_last_member_is_reaped() {
        let mut leader = std::process::Command::new("sleep")
            .arg("60")
            .process_group(0)
            .spawn()
            .expect("sleep");
        let pgid = leader.id() as i32;
        assert!(group_live(pgid));
        leader.kill().expect("kill");
        wait_until_exited(pgid);
        assert!(
            !group_live(pgid),
            "a killed leader its parent has not reaped still holds the group live"
        );
        leader.wait().expect("reap");
        assert!(!group_live(pgid));
    }

    #[test_id(tm2u53p)]
    #[test]
    fn finding_a_childless_leaders_groups_reads_no_proc_table() {
        let mut leader = std::process::Command::new("sleep")
            .arg("60")
            .process_group(0)
            .spawn()
            .expect("sleep");
        let me = leader.id() as i32;
        let before = runtime::ports::thread_read_calls().expect("syscr is readable");
        let groups = groups_under(me);
        let reads = runtime::ports::read_calls_since(before).expect("syscr is readable");
        let _ = leader.kill();
        let _ = leader.wait();
        assert!(groups.contains(&me));
        // its one `children` file and its end-of-file read, and no `stat` of anything: not a table walk
        assert!(reads <= 2, "{reads} read calls");
    }

    use super::*;

    fn free(d: &Path) -> bool {
        matches!(HostSlot::try_take(d, None), Ok(Some(_)))
    }

    fn wait_until_free(d: &Path) {
        use std::os::fd::AsRawFd;
        let f = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(d.join(SLOT_FILE))
            .unwrap();
        // SAFETY: a blocking flock on a descriptor this function owns; it returns when every holder of the lock has closed it.
        assert_eq!(unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) }, 0);
    }

    fn fifo(path: &Path) {
        let c = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        // SAFETY: a NUL-terminated path owned by this frame.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    }

    fn wait_until_exited(pid: i32) {
        use std::os::fd::AsRawFd;
        let pidfd = testkit::pidfd(pid as u32).expect("a child not yet reaped");
        let mut p = libc::pollfd {
            fd: pidfd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one pollfd, owned by this frame; readable once the process has exited, reaped or not.
        assert_eq!(unsafe { libc::poll(&mut p, 1, -1) }, 1);
    }

    fn dir(tag: &str) -> testkit::TempDir {
        testkit::TempDir::new(&format!("round-vm-host-{tag}"))
    }

    const ENDPOINT: &str = "unix:///run/user/1/docker.sock";
    const ENTRY_CID_FILE: &str = concat!(entry_record!(), ".cid");

    fn docker() -> Backend {
        Backend::Docker {
            endpoint: ENDPOINT.into(),
        }
    }

    /// A scripted daemon: it holds `images`, answers `info` as rootless unless `down`, and records
    /// every call's argv.
    fn daemon(
        images: &'static [&'static str],
        down: bool,
    ) -> (Client, std::sync::Arc<std::sync::Mutex<Vec<Vec<String>>>>) {
        let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = calls.clone();
        let runner: Runner = std::sync::Arc::new(move |argv: &[String]| {
            log.lock().unwrap().push(argv.to_vec());
            let verb = argv
                .iter()
                .position(|a| a == "info" || a == "image")
                .unwrap();
            Ok(match argv[verb].as_str() {
                "info" if down => reply(1, "", "Cannot connect to the Docker daemon"),
                "info" => reply(0, "[name=seccomp name=rootless]", ""),
                _ if images.contains(&argv.last().unwrap().as_str()) => reply(0, "sha256:id", ""),
                _ => reply(
                    1,
                    "",
                    &format!(
                        "Error response from daemon: No such image: {}",
                        argv.last().unwrap()
                    ),
                ),
            })
        });
        (Client::scripted(&docker(), runner), calls)
    }

    #[test_id(t9w9ojo)]
    #[test]
    fn a_docker_store_answers_present_or_absent_and_a_dead_daemon_is_a_fault_not_an_absence() {
        let scratch = Path::new("config");
        let (client, calls) = daemon(&["localhost/spira-testenv:held"], false);
        assert_eq!(client.holds(scratch, &image_ref("held")), Ok(true));
        assert_eq!(client.holds(scratch, &image_ref("other")), Ok(false));
        assert!(calls
            .lock()
            .unwrap()
            .iter()
            .all(|a| a[..3] == ["docker", "-H", ENDPOINT]));
        let (dead, _) = daemon(&[], true);
        let e = dead.holds(scratch, &image_ref("held")).unwrap_err();
        assert!(
            e.contains("container backend docker at") && e.contains(ENDPOINT),
            "{e}"
        );
        let missing: Runner = std::sync::Arc::new(|_| {
            Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "no such file",
            ))
        });
        let e = Client::scripted(&docker(), missing)
            .holds(scratch, &image_ref("held"))
            .unwrap_err();
        assert!(e.contains(ENDPOINT) && e.contains("not runnable"), "{e}");
        let gone: Runner = std::sync::Arc::new(|_| Ok(reply(127, "", "")));
        let e = Client::scripted(&docker(), gone)
            .holds(scratch, &image_ref("held"))
            .unwrap_err();
        assert!(e.contains("not runnable"), "{e}");
    }

    #[test_id(tsrd7bg)]
    #[test]
    fn the_declared_docker_backend_answers_the_image_check_with_no_podman_on_the_path() {
        let c = Client::of(&docker());
        assert_eq!(c.program, "docker");
        assert_eq!(c.label(), format!("docker at {ENDPOINT}"));
        assert_eq!(Client::of(&Backend::Podman).program, "podman");
        let (runner, calls) = entry_daemon(true);
        assert_eq!(
            remove_confirmed(&Client::scripted(&docker(), runner), "ours"),
            Ok(())
        );
        let calls = calls.lock().unwrap();
        assert!(calls.contains(&argv(&["rm", "--force", "--volumes", "ours"])));
        assert!(calls.iter().all(|a| a[0] == "docker"), "{calls:?}");
    }

    #[test_id(tqlrd89)]
    #[test]
    fn a_stopped_pass_removes_its_entry_container_on_the_declared_daemon_and_keeps_an_unrelated_one(
    ) {
        let (runner, calls) = entry_daemon(true);
        remove_confirmed(&Client::scripted(&docker(), runner), "ours").unwrap();
        let calls = calls.lock().unwrap();
        assert!(calls.contains(&argv(&["rm", "--force", "--volumes", "ours"])));
        assert!(!format!("{calls:?}").contains("unrelated"));
        assert!(calls.iter().all(|a| a[..3] == ["docker", "-H", ENDPOINT]));
        let home = dir("stop-docker-home");
        fs::write(home.path().join(ENTRY_CID_FILE), "\n").unwrap();
        let remote = LocalRemote {
            home: home.path().to_path_buf(),
        };
        let left = reap_entry_containers(&remote.home, &|_| panic!("an empty id needs no client"));
        assert!(left.is_empty(), "{left:?}");
        assert!(!home.path().join(ENTRY_CID_FILE).exists());
    }

    type Calls = std::sync::Arc<std::sync::Mutex<Vec<Vec<String>>>>;

    fn argv(verb: &[&str]) -> Vec<String> {
        ["docker", "-H", ENDPOINT]
            .iter()
            .chain(verb)
            .map(|a| a.to_string())
            .collect()
    }

    /// Holds one container until `rm`, which it refuses when `removes` is false.
    fn entry_daemon(removes: bool) -> (Runner, Calls) {
        let calls: Calls = Default::default();
        let (log, held) = (calls.clone(), std::sync::atomic::AtomicBool::new(true));
        let runner: Runner = std::sync::Arc::new(move |argv: &[String]| {
            use std::sync::atomic::Ordering::SeqCst;
            log.lock().unwrap().push(argv.to_vec());
            Ok(if argv.iter().any(|a| a == "inspect") {
                if held.load(SeqCst) {
                    reply(0, "id", "")
                } else {
                    reply(1, "", "Error: No such container: id")
                }
            } else if argv.iter().any(|a| a == "rm") {
                if removes {
                    held.store(false, SeqCst);
                    reply(0, "", "")
                } else {
                    reply(1, "", "Error response from daemon: permission denied")
                }
            } else {
                reply(0, "", "")
            })
        });
        (runner, calls)
    }

    #[test_id(tx00yt9)]
    #[test]
    fn a_refused_entry_removal_keeps_the_record_until_its_own_daemon_confirms_the_id_gone() {
        let _env = testkit::env(&[
            ("SPIRA_CONTAINER_BACKEND", Some("docker")),
            ("SPIRA_DOCKER_HOST", Some("unix:///declared/docker.sock")),
        ]);
        let home = dir("entry-kept");
        let remote = LocalRemote {
            home: home.path().to_path_buf(),
        };
        let cid = home.path().join(ENTRY_CID_FILE);
        let record = home.path().join(entry_record!());
        let daemon = format!("SPIRA_CONTAINER_BACKEND=docker\nSPIRA_DOCKER_HOST={ENDPOINT}\n");
        fs::write(&cid, "abc123").unwrap();
        fs::write(&record, &daemon).unwrap();
        fs::write(home.path().join(PASS_GROUP_FILE), "999999999 1 7\n").unwrap();

        let (refusing, _) = entry_daemon(false);
        SCRIPTED_ENTRY_DAEMON.set(Some(refusing));
        let left = remote.stop_pass_of(Some(7));
        assert_eq!(left.len(), 1, "{left:?}");
        assert!(
            left[0].contains("abc123") && left[0].contains("permission denied"),
            "{left:?}"
        );
        assert_eq!(fs::read_to_string(&cid).unwrap(), "abc123");
        assert_eq!(fs::read_to_string(&record).unwrap(), daemon);

        let (removing, calls) = entry_daemon(true);
        SCRIPTED_ENTRY_DAEMON.set(Some(removing));
        let left = remote.stop_pass_of(None);
        SCRIPTED_ENTRY_DAEMON.set(None);
        assert!(left.is_empty(), "{left:?}");
        assert!(!cid.exists() && !record.exists());
        let calls = calls.lock().unwrap();
        assert!(calls.contains(&argv(&["rm", "--force", "--volumes", "abc123"])));
        assert!(
            calls.iter().all(|a| a[..3] == ["docker", "-H", ENDPOINT]),
            "{calls:?}"
        );
    }

    #[test_id(tappp38)]
    #[test]
    fn a_daemon_that_deletes_the_cidfile_with_the_container_leaves_no_record() {
        let home = dir("entry-podman");
        let cid = home.path().join(ENTRY_CID_FILE);
        fs::write(&cid, "abc123").unwrap();
        fs::write(
            home.path().join(entry_record!()),
            format!("SPIRA_CONTAINER_BACKEND=docker\nSPIRA_DOCKER_HOST={ENDPOINT}\n"),
        )
        .unwrap();
        let (daemon, _) = entry_daemon(true);
        let deleted = cid.clone();
        let podman: Runner = std::sync::Arc::new(move |argv: &[String]| {
            if argv.iter().any(|a| a == "rm") {
                fs::remove_file(&deleted)?;
            }
            daemon(argv)
        });
        let left = reap_entry_containers(home.path(), &|b| Client::scripted(b, podman.clone()));
        assert!(left.is_empty(), "{left:?}");
        assert_eq!(fs::read_dir(home.path()).unwrap().count(), 0);
    }

    #[test_id(tleq8oa)]
    #[test]
    fn a_removal_already_under_way_is_waited_for_before_the_record_is_dropped() {
        let inspected = std::sync::atomic::AtomicUsize::new(0);
        let runner: Runner = std::sync::Arc::new(move |argv: &[String]| {
            Ok(if argv.iter().any(|a| a == "inspect") {
                // Held before the removal and on the first look after it.
                if inspected.fetch_add(1, std::sync::atomic::Ordering::SeqCst) < 2 {
                    reply(0, "id", "")
                } else {
                    reply(1, "", "Error: No such container: id")
                }
            } else if argv.iter().any(|a| a == "rm") {
                reply(1, "", "removal of container id is already in progress")
            } else {
                reply(0, "", "")
            })
        });
        assert_eq!(
            remove_confirmed(&Client::scripted(&docker(), runner), "id"),
            Ok(())
        );
    }

    #[test_id(tm5uqk9)]
    #[test]
    fn an_entry_record_that_names_no_daemon_is_kept_and_asks_none() {
        let home = dir("entry-no-daemon");
        let cid = home.path().join(ENTRY_CID_FILE);
        fs::write(&cid, "abc123").unwrap();
        let left = reap_entry_containers(home.path(), &|_| panic!("no daemon is recorded"));
        assert!(left[0].contains("abc123"), "{left:?}");
        assert!(cid.exists());
    }

    #[test_id(t6u4qx5)]
    #[test]
    fn a_removal_that_outlasts_the_callers_deadline_keeps_the_record_and_names_the_id() {
        let home = dir("entry-late");
        let remote = LocalRemote {
            home: home.path().to_path_buf(),
        };
        let cid = home.path().join(ENTRY_CID_FILE);
        fs::write(&cid, "abc123").unwrap();
        fs::write(
            home.path().join(entry_record!()),
            "SPIRA_CONTAINER_BACKEND=podman\nSPIRA_DOCKER_HOST=''\n",
        )
        .unwrap();
        let (release, held) = std::sync::mpsc::channel::<()>();
        let held = std::sync::Mutex::new(held);
        SCRIPTED_ENTRY_DAEMON.set(Some(std::sync::Arc::new(move |_: &[String]| {
            let _ = held.lock().unwrap().recv();
            Ok(reply(1, "", "cannot say"))
        })));
        let left = remote.halt(None, true, Some(Duration::ZERO));
        SCRIPTED_ENTRY_DAEMON.set(None);
        assert_eq!(left.len(), 1, "{left:?}");
        assert!(
            left[0].contains("abc123") && left[0].contains("not confirmed"),
            "{left:?}"
        );
        assert!(cid.exists(), "an unconfirmed removal keeps the record");
        drop(release);
    }

    fn fixture_record(home: &Path, container: &str, id: &str) -> PathBuf {
        use spira_config::pass_fixtures as records;
        let record = records::create(home, container, 7, &Backend::Podman).unwrap();
        records::set_id(&record, id).unwrap();
        record
    }

    #[test_id(t8rjduc)]
    #[test]
    fn a_fixture_removal_that_outlasts_the_callers_deadline_keeps_the_record_and_names_it() {
        let home = dir("fixture-late");
        let remote = LocalRemote {
            home: home.path().to_path_buf(),
        };
        let record = fixture_record(home.path(), "spira-batch-aa", "abc123");
        let (release, held) = std::sync::mpsc::channel::<()>();
        let held = std::sync::Mutex::new(held);
        SCRIPTED_ENTRY_DAEMON.set(Some(std::sync::Arc::new(move |_: &[String]| {
            let _ = held.lock().unwrap().recv();
            Ok(reply(1, "", "cannot say"))
        })));
        let left = remote.halt(None, true, Some(Duration::ZERO));
        SCRIPTED_ENTRY_DAEMON.set(None);
        assert_eq!(left.len(), 1, "{left:?}");
        assert!(
            left[0].contains("spira-batch-aa")
                && left[0].contains("abc123")
                && left[0].contains("not confirmed"),
            "{left:?}"
        );
        assert!(record.exists(), "an unconfirmed removal keeps the record");
        drop(release);
    }

    #[test_id(ty2asyf)]
    #[test]
    fn a_stop_reaps_an_attribution_reruns_fixture_only_once_its_testenv_has_ended() {
        use spira_config::pass_fixtures as records;
        let home = dir("fixture-rerun");
        let remote = LocalRemote {
            home: home.path().to_path_buf(),
        };
        let reruns = home.path().join(records::RERUN_HOME);
        let record = |owner: u32, id: &str| {
            let r = records::create(&reruns, id, owner, &Backend::Podman).unwrap();
            records::set_id(&r, id).unwrap();
            r
        };
        let live = record(std::process::id(), "live");
        // No process has a pid past the kernel's ceiling.
        let dead = record(u32::try_from(i32::MAX).unwrap(), "dead");
        SCRIPTED_ENTRY_DAEMON.set(Some(std::sync::Arc::new(|_: &[String]| {
            Ok(reply(1, "", "Error: No such container: x"))
        })));
        let left = remote.stop_pass_of(None);
        SCRIPTED_ENTRY_DAEMON.set(None);
        assert!(left.is_empty(), "{left:?}");
        assert!(live.exists() && !dead.exists());
    }

    #[test_id(th4dmfh)]
    #[test]
    fn the_round_keeps_the_operators_container_store_not_the_one_under_its_own_home() {
        let env = |k: &str| match k {
            "HOME" => Some("ops/home".to_string()),
            _ => None,
        };
        assert_eq!(
            operator_dirs(&env),
            vec![
                ("XDG_DATA_HOME", "ops/home/.local/share".to_string()),
                ("XDG_CONFIG_HOME", "ops/home/.config".to_string())
            ]
        );
        let set = |k: &str| match k {
            "HOME" => Some("ops/home".to_string()),
            "XDG_DATA_HOME" => Some("data".to_string()),
            _ => None,
        };
        assert_eq!(
            operator_dirs(&set)[0],
            ("XDG_DATA_HOME", "data".to_string())
        );
        assert!(operator_dirs(&|_| None).is_empty());
    }

    #[test_id(t3i1auf)]
    #[test]
    fn a_host_round_starts_with_a_login_environment_not_the_callers() {
        let caller = |k: &str| match k {
            "HOME" => Some("ops/home".to_string()),
            "USER" => Some("ops".to_string()),
            "XDG_RUNTIME_DIR" => Some("run/user/7".to_string()),
            "PATH" => Some("active/release/bin:usr/bin".to_string()),
            "SPIRA_HOME" | "SPIRA_RELEASE" | "SPIRA_TOML" | "SPIRA_DB" | "SPIRA_RUN"
            | "SSH_AUTH_SOCK" | "NOTIFY_SOCKET" => Some("leak".to_string()),
            _ => None,
        };
        let env = round_env(&caller);
        let names: Vec<&str> = env.iter().map(|(k, _)| *k).collect();
        assert_eq!(
            names,
            vec![
                "PATH",
                "USER",
                "XDG_RUNTIME_DIR",
                "XDG_DATA_HOME",
                "XDG_CONFIG_HOME"
            ]
        );
        assert_eq!(env[0].1, LOGIN_PATH, "the caller's PATH is not the round's");
        assert!(env.iter().all(|(_, v)| v != "leak"), "{env:?}");

        // Through the real spawn: a variable the caller exports is not in the script's environment.
        let home = testkit::TempDir::new("host-round-env");
        let remote = LocalRemote {
            home: home.path().to_path_buf(),
        };
        let _probe = testkit::env(&[("SPIRA_ROUND_ENV_LEAK_PROBE", Some("leak"))]);
        let out = remote
            .shell("printf '%s|%s|%s' \"${SPIRA_ROUND_ENV_LEAK_PROBE-unset}\" \"$PATH\" \"$HOME\"")
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            format!(
                "unset|{}|{}",
                login_path(std::env::var("PATH").ok().as_deref()),
                home.path().display()
            )
        );
    }

    #[test_id(tlildv0)]
    #[test]
    fn the_slot_reads_as_held_only_while_a_round_holds_it_and_is_not_taken_by_the_asking() {
        let d = dir("slot-held");
        assert!(!HostSlot::is_held(d.path()), "no slot file yet");
        let held = HostSlot::try_take(d.path(), None).unwrap().expect("free");
        assert!(HostSlot::is_held(d.path()));
        drop(held);
        assert!(!HostSlot::is_held(d.path()));
        assert!(free(d.path()), "asking left the slot free");
    }

    #[test_id(tq5n3bg)]
    #[test]
    fn the_slot_names_the_repository_its_round_is_for_and_a_nameless_round_names_none() {
        let d = dir("slot-repo");
        assert_eq!(HostSlot::state(d.path()), (false, None));
        let held = HostSlot::try_take(d.path(), Some("alpha"))
            .unwrap()
            .expect("free");
        assert_eq!(HostSlot::state(d.path()), (true, Some("alpha".into())));
        drop(held);
        let _held = HostSlot::try_take(d.path(), None).unwrap().expect("free");
        assert_eq!(HostSlot::state(d.path()), (true, None));
    }

    #[test_id(tzk2yvj)]
    #[test]
    fn a_second_host_round_finds_the_slot_taken_until_the_first_ends() {
        let d = dir("slot");
        let first = HostSlot::try_take(d.path(), None).unwrap();
        assert!(first.is_some());
        assert!(!free(d.path()));
        assert!(HostSlot::try_take(d.path(), None).unwrap().is_none());
        drop(first);
        // A sibling test's fork holds the descriptor until its exec closes it.
        wait_until_free(d.path());
        assert!(
            free(d.path()),
            "the slot stayed taken after its holder dropped it"
        );
    }

    #[test_id(tptyiig)]
    #[test]
    fn the_host_is_on_unless_the_operator_says_off_and_a_stray_word_is_refused() {
        let run = Path::new("r");
        let get = |v: Option<&'static str>| {
            move |k: &str| match k {
                "SPIRA_ROUND_VM_HOST" => v.map(String::from),
                "SPIRA_CONTAINER_BACKEND" => Some("podman".into()),
                _ => None,
            }
        };
        assert!(HostPlan::from_config(run, &get(None)).unwrap().is_some());
        assert!(HostPlan::from_config(run, &get(Some("on")))
            .unwrap()
            .is_some());
        assert!(HostPlan::from_config(run, &get(Some("off")))
            .unwrap()
            .is_none());
        assert!(HostPlan::from_config(run, &get(Some("yes")))
            .err()
            .is_some_and(|e| e.contains("SPIRA_ROUND_VM_HOST")));
    }

    #[test_id(tezk9xm)]
    #[test]
    fn the_plan_takes_its_home_from_the_run_dir_and_reads_no_pressure_threshold() {
        let asked = std::cell::RefCell::new(Vec::new());
        let get = |k: &str| {
            asked.borrow_mut().push(k.to_string());
            (k == "SPIRA_CONTAINER_BACKEND").then(|| "podman".to_string())
        };
        let p = HostPlan::from_config(Path::new("some/run"), &get)
            .unwrap()
            .unwrap();
        assert_eq!(p.home, Path::new("some/run/host-round"));
        assert_eq!(
            *asked.borrow(),
            vec![
                "SPIRA_ROUND_VM_HOST",
                "SPIRA_CONTAINER_BACKEND",
                "SPIRA_DOCKER_HOST",
                "SPIRA_GATE_TARGET_ROOT"
            ]
        );
    }

    #[test_id(tkp2k71)]
    #[test]
    fn a_local_remote_drops_the_earlier_rounds_results_before_the_next_pull() {
        let d = dir("clear");
        let r = LocalRemote {
            home: d.path().to_path_buf(),
        };
        let res = d.path().join(crate::run::REMOTE_RESULTS);
        fs::create_dir_all(&res).unwrap();
        fs::write(res.join("test-old.sh.result"), "ok 1 3 - p e 0\n").unwrap();
        r.clear_results("").unwrap();
        r.clear_results("").unwrap();
        let got = d.path().join("got");
        fs::create_dir_all(&res).unwrap();
        fs::write(res.join("test-new.sh.result"), "ok 1 3 - p e 0\n").unwrap();
        r.pull("", crate::run::REMOTE_RESULTS, &got).unwrap();
        assert!(got.join("test-new.sh.result").exists());
        assert!(!got.join("test-old.sh.result").exists());
    }

    #[test_id(tjqgmil)]
    #[test]
    fn a_local_remote_pulls_and_pushes_paths_relative_to_its_home_and_reads_the_exit_file() {
        let d = dir("remote");
        let home = d.path().join("home");
        fs::create_dir_all(home.join("round-work/results")).unwrap();
        fs::write(home.join("round-work/results/a.result"), "ok").unwrap();
        fs::write(home.join(REMOTE_EXIT_FILE), "rc=5\n").unwrap();
        let r = LocalRemote { home: home.clone() };
        let out = d.path().join("out");
        r.pull("127.0.0.1", "round-work/results", &out).unwrap();
        assert_eq!(fs::read_to_string(out.join("a.result")).unwrap(), "ok");
        r.push("127.0.0.1", &out, "staged").unwrap();
        assert_eq!(
            fs::read_to_string(home.join("staged/a.result")).unwrap(),
            "ok"
        );
        assert_eq!(
            r.await_exit("127.0.0.1", Duration::from_secs(1), Path::new(""))
                .unwrap(),
            Some(5)
        );
        assert!(!r.round_started("x"));
        fs::write(home.join(crate::vm_fault::SCRIPT_LOG_FILE), "x").unwrap();
        assert!(r.round_started("x"));
    }

    #[test_id(tmpfjev)]
    #[test]
    fn a_foreign_round_never_shares_the_harness_rounds_home() {
        assert_ne!(foreign_home(Path::new("r")), round_home(Path::new("r")));
        assert!(!foreign_home(Path::new("r")).starts_with(round_home(Path::new("r"))));
    }

    #[test_id(tyibcfb)]
    #[test]
    fn a_pull_of_a_folder_the_round_never_made_is_settled_not_retried() {
        let d = dir("pull-missing");
        let r = LocalRemote {
            home: d.path().to_path_buf(),
        };
        let got = r.pull("", "round-bins/", &d.path().join("to"));
        assert!(
            matches!(got, Err(crate::run::PullError::Missing(_))),
            "{got:?}"
        );
    }

    #[test_id(t0zfyai)]
    #[test]
    fn an_attribution_job_runs_under_the_round_home() {
        let d = dir("attr");
        let r = LocalRemote {
            home: d.path().to_path_buf(),
        };
        let mut c = r.shell("pwd; echo $HOME");
        let out = c.output().unwrap();
        let said = String::from_utf8_lossy(&out.stdout).to_string();
        assert_eq!(
            said.lines().collect::<Vec<_>>(),
            vec![d.path().to_str().unwrap(); 2]
        );
    }

    #[test_id(tpghpq1)]
    #[test]
    fn starting_a_pass_kills_what_the_earlier_pass_left_running_in_the_home() {
        let home = dir("stop-pass");
        let remote = LocalRemote {
            home: home.path().to_path_buf(),
        };
        fifo(&home.path().join("straggler"));
        let mut sh = remote.shell("sleep 300 & echo $! > straggler; wait");
        sh.stdin(Stdio::null());
        let mut child = remote.start_pass(sh).unwrap();
        let straggler: i32 = fs::read_to_string(home.path().join("straggler"))
            .expect("the script started its job")
            .trim()
            .parse()
            .unwrap();
        assert!(testkit::alive(straggler as u32));
        let mut next = remote.shell("exit 0");
        next.stdin(Stdio::null());
        let mut second = remote.start_pass(next).unwrap();
        // A missed kill leaves the job alive for its 300s; a killed one that /proc still shows exiting is gone within the cap.
        let gone = testkit::gone(straggler as u32);
        remote.stop_pass();
        let _ = child.kill();
        let _ = child.wait();
        let _ = second.wait();
        assert!(
            gone,
            "the earlier pass's job outlived the start of the next pass"
        );
    }

    #[test_id(thfciw3)]
    #[test]
    fn stopping_a_pass_kills_the_runner_the_launcher_detached_into_its_own_session() {
        let home = dir("stop-detached");
        let remote = LocalRemote {
            home: home.path().to_path_buf(),
        };
        fifo(&home.path().join("straggler"));
        let mut sh = remote.shell(&format!(
            "bash -c {} launcher",
            crate::run::shell_quote(crate::run::REMOTE_LAUNCHER)
        ));
        sh.stdin(Stdio::piped());
        let mut child = remote.start_pass(sh).unwrap();
        feed_script(
            &mut child,
            b"sleep 300 & echo $! > \"$HOME/straggler\"; wait\n",
        )
        .unwrap();
        let straggler: i32 = fs::read_to_string(home.path().join("straggler"))
            .expect("the script started its job")
            .trim()
            .parse()
            .unwrap();
        remote.stop_pass();
        let _ = child.wait();
        // A killed job can still be exiting after its group's leader is an unreaped zombie.
        let gone = testkit::gone_in(straggler as u32, Duration::from_secs(3));
        if !gone {
            // SAFETY: SIGKILL to the one process this test started and found still running.
            unsafe { libc::kill(straggler, libc::SIGKILL) };
        }
        assert!(
            gone,
            "the detached runner's job outlived the stop of its pass"
        );
    }

    #[test_id(t0g7pei)]
    #[test]
    fn a_stopped_pass_forgets_its_entry_container_and_another_round_vms_end_leaves_it() {
        let home = dir("entry-cid");
        let remote = LocalRemote {
            home: home.path().to_path_buf(),
        };
        let cid = home.path().join(ENTRY_CID_FILE);
        fs::write(home.path().join(PASS_GROUP_FILE), "999999999 1 7\n").unwrap();
        fs::write(&cid, "").unwrap();
        remote.stop_pass_of(Some(8));
        assert!(cid.exists());
        remote.stop_pass_of(Some(7));
        assert!(!cid.exists());
        let (runner, calls) = entry_daemon(true);
        remove_confirmed(&Client::scripted(&Backend::Podman, runner), "abc").unwrap();
        assert!(calls.lock().unwrap().contains(
            &["podman", "rm", "--force", "--ignore", "--time", "0", "abc"]
                .map(String::from)
                .to_vec()
        ));
    }

    // Spawns `cp`: copying the results folder is the host's real pull.
    #[test_id(tjvqrkz)]
    #[test]
    fn a_signalled_host_pass_leaves_its_log_and_phase_stamps_in_the_results_and_only_its_owner_takes_them(
    ) {
        let d = dir("signalled-host");
        let home = d.path().join("home");
        let stamps = home.join(crate::run::REMOTE_RESULTS);
        fs::create_dir_all(&stamps).unwrap();
        fs::write(stamps.join(crate::run::PHASE_TIMES), "entry 2 - -\n").unwrap();
        fs::write(home.join("round-batch.out"), "the entry's output\n").unwrap();
        fs::write(home.join("round-batch.err"), "round-vm: PHASE entry\n").unwrap();
        fs::write(home.join(PASS_GROUP_FILE), "999999999 1 7\n").unwrap();
        let remote = LocalRemote { home: home.clone() };
        let (dest, scratch) = (d.path().join("results"), d.path().join("scratch"));
        remote.end_signalled_pass(8, &dest, &scratch, Instant::now() + Duration::from_secs(5));
        assert!(
            !dest.exists() && home.join(PASS_GROUP_FILE).exists(),
            "another round-vm's pass is neither read nor stopped"
        );
        remote.end_signalled_pass(7, &dest, &scratch, Instant::now() + Duration::from_secs(5));
        let read =
            |f: &str| fs::read_to_string(dest.join(f)).unwrap_or_else(|e| panic!("{f}: {e}"));
        assert_eq!(read(crate::run::PHASE_TIMES), "entry 2 - -\n");
        assert_eq!(
            read(crate::vm_fault::LAUNCHER_OUT_FILE),
            "the entry's output\n"
        );
        assert_eq!(
            read(crate::vm_fault::LAUNCHER_ERR_FILE),
            "round-vm: PHASE entry\n"
        );
        assert!(!home.join(PASS_GROUP_FILE).exists(), "the pass is stopped");
    }

    #[test_id(tvdo1ps)]
    #[test]
    fn a_hung_removal_leaves_the_copy_a_third_of_the_time_left() {
        let now = Instant::now();
        let deadline = now + Duration::from_secs(30);
        let bounds = SignalBounds::until(deadline, now);
        assert_eq!(bounds.reap, Duration::from_secs(20));
        assert_eq!(bounds.copy_by, deadline);
    }

    #[test_id(tpj36ml)]
    #[test]
    fn a_round_that_ends_stops_its_own_pass_and_leaves_another_round_vms_running() {
        let home = dir("owner");
        let remote = LocalRemote {
            home: home.path().to_path_buf(),
        };
        let mut sh = remote.shell("sleep 300");
        sh.stdin(Stdio::null());
        let mut child = remote.start_pass(sh).unwrap();
        let id = child.id() as i32;
        remote.stop_pass_of(Some(std::process::id() + 1));
        assert!(
            testkit::alive(id as u32),
            "another round-vm's end killed this pass"
        );
        remote.stop_pass_of(Some(std::process::id()));
        let _ = child.wait();
        assert!(!testkit::alive(id as u32));
    }

    #[test_id(t6yqag9)]
    #[test]
    fn a_group_file_naming_a_recycled_pid_kills_nothing() {
        let home = dir("recycled");
        let remote = LocalRemote {
            home: home.path().to_path_buf(),
        };
        let mut bystander = command("sleep")
            .arg("300")
            .process_group(0)
            .spawn()
            .unwrap();
        let id = bystander.id();
        fs::write(home.path().join(PASS_GROUP_FILE), format!("{id} 1 1\n")).unwrap();
        remote.stop_pass();
        assert!(
            testkit::alive(id),
            "a process that is not the recorded script was killed"
        );
        let _ = bystander.kill();
        let _ = bystander.wait();
    }

    fn attr_job() -> crate::spool::AttrJob {
        crate::spool::AttrJob {
            host_addr: "h".into(),
            mirror_port: 1,
            job: "j".into(),
            mirror_ref: "r".into(),
            suites: String::new(),
            build: crate::spool::Build::Artifacts,
            toolchain: None,
        }
    }

    #[test_id(thmkj07)]
    #[test]
    fn a_host_script_that_refuses_before_reading_itself_is_reported_by_its_exit_not_as_a_stdin_error(
    ) {
        let home = dir("attr-refuses");
        let remote = LocalRemote {
            home: home.path().to_path_buf(),
        };
        let rc = remote
            .run_attr("h", &attr_job())
            .expect("the script's exit, not a stdin error");
        assert_ne!(rc, 0);
    }

    #[test_id(t8saj9s)]
    #[test]
    fn the_plans_load_ignores_a_samples_file_and_reads_the_kernels_five_minute_average() {
        let tmp = testkit::TempDir::new("host-plan-load");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let body: String = (0..30u64)
            .map(|i| format!("{} 95 1\n", now - 10 * i))
            .collect();
        std::fs::write(tmp.path().join("psi-samples"), body).unwrap();
        let plan = HostPlan::from_config(tmp.path(), &|k| {
            (k == "SPIRA_CONTAINER_BACKEND").then(|| "podman".to_string())
        })
        .unwrap()
        .unwrap();
        let load = (plan.load)();
        assert!(load.io_full.is_none_or(|p| p.value != 95.0), "{load:?}");
        let readable =
            crate::pressure::read_psi(crate::pressure::PSI_IO, "full", "avg300").is_some();
        assert_eq!(load.io_full.is_some(), readable, "{load:?}");
    }
}

#[cfg(test)]
mod slot_ticket_tests {
    use super::*;

    #[test_id(tsltk01)]
    #[test]
    fn a_ticket_counts_the_live_waiters_before_it_and_sweeps_the_dead() {
        let d = crate::procs::scratch_dir("slot-ticket");
        let first = SlotTicket::join(&d).unwrap();
        let second = SlotTicket::join(&d).unwrap();
        assert_eq!(first.ahead().unwrap(), 0);
        assert_eq!(second.ahead().unwrap(), 1);
        fs::write(d.join(QUEUE_DIR).join(format!("{:039}-1", 1)), "").unwrap();
        assert_eq!(
            second.ahead().unwrap(),
            1,
            "an unlocked ticket is a dead waiter"
        );
        assert_eq!(fs::read_dir(d.join(QUEUE_DIR)).unwrap().count(), 2);
        drop(first);
        assert_eq!(second.ahead().unwrap(), 0);
        let _ = fs::remove_dir_all(&d);
    }
}
