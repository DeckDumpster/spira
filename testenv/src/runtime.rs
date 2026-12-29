//! The container runtime seam. Everything the runner does to a container goes through
//! [`ContainerRuntime`]; [`Podman`] is the real one, and the orchestration is unit-tested
//! against a fake (fixture.rs, run.rs tests). DESIGN.md §4.2, decision D2.

use ports::Keep;
use spira_config::bounded::Counted as _;
use spira_config::container_backend::Backend;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Set by SIGINT/SIGTERM/SIGHUP: stop launching, kill what is running, tear down, exit.
pub static CANCEL: AtomicBool = AtomicBool::new(false);

#[cfg(not(test))]
pub fn cancelled() -> bool {
    CANCEL.load(Ordering::SeqCst) || crate::cap::tripped()
}

// The flag is process-global; under test only a thread that opted in via `OBSERVE_CANCEL`
// sees it, and a test that needs its own cancel installs a per-thread `LOCAL_CANCEL` token.
#[cfg(test)]
thread_local! {
    pub static OBSERVE_CANCEL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub static LOCAL_CANCEL: std::cell::RefCell<Option<std::sync::Arc<AtomicBool>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub static CANCEL_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
pub fn cancelled() -> bool {
    (OBSERVE_CANCEL.with(|o| o.get()) && CANCEL.load(Ordering::SeqCst))
        || LOCAL_CANCEL.with(|l| {
            l.borrow()
                .as_ref()
                .is_some_and(|t| t.load(Ordering::SeqCst))
        })
        || crate::cap::tripped()
}

extern "C" fn on_signal(_: libc::c_int) {
    CANCEL.store(true, Ordering::SeqCst);
}

/// TERM/INT/HUP (SIGKILL cannot be caught — `testenv wait` exists for that case, sp-tcarr).
pub fn install_signal_handlers() {
    // SAFETY: the handler only stores to an atomic, which is async-signal-safe.
    unsafe {
        for s in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            libc::signal(s, on_signal as *const () as usize);
        }
    }
}

/// rc for a run killed by the per-suite timeout (coreutils `timeout`'s own).
pub const RC_TIMEOUT: i32 = 124;
/// rc for a run killed because the batch was cancelled.
pub const RC_CANCELLED: i32 = 130;
/// rc for a run killed because the batch's `--deadline` passed (DESIGN.md D7). Outside
/// 0..=255, so no process can exit with it.
pub const RC_DEADLINE: i32 = -124;
/// rc for a tier the container backend could not host: unfit, or answering differently from its check.
pub const RC_BACKEND: i32 = -125;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecRequest {
    pub container: String,
    pub user: Option<String>,
    pub env: Vec<(String, String)>,
    pub argv: Vec<String>,
    pub timeout: Option<Duration>,
    /// The batch's hard deadline (`--deadline`): past it the exec is killed like a timeout,
    /// but reports [`RC_DEADLINE`]. None = no deadline.
    pub deadline: Option<Instant>,
    /// Compiling this exec does, which its `deadline` does not count.
    pub compile: Option<crate::unit::CompileTime>,
    /// Where the combined stdout+stderr goes; the outcome carries it too.
    pub output: Option<PathBuf>,
}

impl ExecRequest {
    pub fn new(container: &str, argv: &[&str]) -> Self {
        ExecRequest {
            container: container.into(),
            user: None,
            env: Vec::new(),
            argv: argv.iter().map(|s| s.to_string()).collect(),
            timeout: None,
            deadline: None,
            compile: None,
            output: None,
        }
    }
    /// `deadline` as it stands now: later by whatever this exec has spent compiling.
    pub fn live_deadline(&self) -> Option<Instant> {
        live_deadline(self.deadline, self.compile.as_ref())
    }
    pub fn user(mut self, u: &str) -> Self {
        self.user = Some(u.into());
        self
    }
    pub fn env(mut self, env: &[(String, String)]) -> Self {
        self.env.extend(env.iter().cloned());
        self
    }
    pub fn env_value(&self, key: &str) -> Option<&str> {
        self.env
            .iter()
            .rev()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ExecOutcome {
    pub rc: i32,
    pub output: String,
}

impl ExecOutcome {
    pub fn ok(&self) -> bool {
        self.rc == 0
    }

    /// The last `n` lines of the captured output, so a fault carries its evidence.
    pub fn tail(&self, n: usize) -> String {
        let lines: Vec<&str> = self.output.lines().collect();
        lines[lines.len().saturating_sub(n)..].join("\n")
    }
}

/// One throwaway container for a foreign repository's tier (`podman run --rm`): the tree
/// mounted at `workdir`, the declared argv, bounded like an exec.
#[derive(Debug, Clone, Default)]
pub struct RunRequest {
    pub name: String,
    pub image: String,
    pub mount: PathBuf,
    pub workdir: String,
    pub env: Vec<(String, String)>,
    /// Extra shared read-write volumes: (host path, container path).
    pub mounts: Vec<(PathBuf, String)>,
    /// Host paths mounted read-only: (host path, container path).
    pub ro_mounts: Vec<(PathBuf, String)>,
    /// Read-through overlay volumes: the run writes to its own upper layer and the lower
    /// directory is never touched, so nothing is copied.
    pub overlays: Vec<Overlay>,
    pub argv: Vec<String>,
    pub timeout: Option<Duration>,
    pub deadline: Option<Instant>,
    pub output: PathBuf,
    /// `podman run --cpus`: the container's share of the host's cores.
    pub cpus: Option<String>,
    /// `podman run --pids-limit`: the container's task limit; None leaves podman's default.
    pub pids_limit: Option<u64>,
    /// Pass `--timeout`: the container ends itself ([`RunRequest::container_end`]) with no
    /// `testenv` left to cut it.
    pub ends_itself: bool,
    /// The offline isolation profile: no network, no capabilities, no image pull, and only
    /// `mount` and `ro_mounts` mounted.
    pub offline: bool,
    /// `image` is a directory to run as the root, not an image.
    pub rootfs: bool,
    /// Memory-backed directories: (container path, options).
    pub tmpfs: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
pub struct Overlay {
    pub lower: PathBuf,
    pub upper: PathBuf,
    pub work: PathBuf,
    pub ctr: String,
}

/// A run's writable layer over `lower`. A Mac shares its folders with the containers' Linux VM
/// over a filesystem that cannot hold an overlay's upper layer: the kernel mounts such an overlay
/// read-only. There the layer is a copy-on-write clone of `lower`, mounted as it is.
impl Overlay {
    /// Makes the layers a run writes to; an upper layer already there is kept as it stands.
    pub fn lay(&self) -> std::io::Result<()> {
        #[cfg(target_os = "macos")]
        if !self.upper.exists() {
            if let Some(dir) = self.upper.parent() {
                std::fs::create_dir_all(dir)?;
            }
            clone_tree(&self.lower, &self.upper)?;
        }
        std::fs::create_dir_all(&self.upper)?;
        std::fs::create_dir_all(&self.work)
    }

    /// What podman's `-v` is given.
    #[cfg(not(target_os = "macos"))]
    fn volume(&self) -> String {
        format!(
            "{}:{}:O,upperdir={},workdir={}",
            self.lower.display(),
            self.ctr,
            self.upper.display(),
            self.work.display()
        )
    }

    #[cfg(target_os = "macos")]
    fn volume(&self) -> String {
        format!("{}:{}:z", self.upper.display(), self.ctr)
    }
}

/// Clones the tree `from` to `to`, which must not exist: the files share their blocks until one
/// side is written, and keep the modification times cargo judges freshness by.
#[cfg(target_os = "macos")]
fn clone_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let c = |p: &Path| std::ffi::CString::new(p.as_os_str().as_bytes());
    let (from, to) = (c(from)?, c(to)?);
    // SAFETY: both strings are NUL-terminated.
    match unsafe { libc::clonefile(from.as_ptr(), to.as_ptr(), 0) } {
        0 => Ok(()),
        _ => Err(std::io::Error::last_os_error()),
    }
}

pub use spira_config::check_policy::OFFLINE_FLAGS;
use spira_config::check_policy::{NEVER_PULL, PODMAN_NO_PROXY};
pub const PIDS_LIMIT_FLAG: &str = "--pids-limit";
pub const TIMEOUT_FLAG: &str = "--timeout";
const QUERY_DEADLINE: Duration = Duration::from_secs(5);
/// How long a cut client gets between SIGTERM and SIGKILL.
const KILL_DELAY: Duration = Duration::from_secs(10);
/// Past its own cut, so a live `testenv` always cuts first, with room for the kill, and reports the deadline.
pub const CONTAINER_END_GRACE: Duration = Duration::from_secs(KILL_DELAY.as_secs() + 5);

impl RunRequest {
    /// The shared read-write volumes this container gets: none under the offline profile.
    pub fn shared_mounts(&self) -> &[(PathBuf, String)] {
        if self.offline {
            &[]
        } else {
            &self.mounts
        }
    }

    /// The overlay volumes this container gets: none under the offline profile.
    pub fn overlay_mounts(&self) -> &[Overlay] {
        if self.offline {
            &[]
        } else {
            &self.overlays
        }
    }

    /// Seconds from `now` until the container ends itself: the sooner of the timeout and the
    /// deadline, plus [`CONTAINER_END_GRACE`]. conmon enforces it with no `testenv` alive.
    pub fn container_end(&self, now: Instant) -> Option<Duration> {
        let to_deadline = self.deadline.map(|d| d.saturating_duration_since(now));
        let cut = match (self.timeout, to_deadline) {
            (Some(t), Some(d)) => t.min(d),
            (t, d) => t.or(d)?,
        };
        Some(cut + CONTAINER_END_GRACE)
    }
}

pub fn podman_run_args(req: &RunRequest) -> Vec<String> {
    let owner = format!("{}={}", crate::docker::OWNER_LABEL, req.name);
    let mut a: Vec<String> = ["run", "--rm", "--name", &req.name, "--label", &owner, "-v"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    a.push(format!("{}:{}:Z", req.mount.display(), req.workdir));
    for (host, ctr) in req.shared_mounts() {
        a.push("-v".into());
        a.push(format!("{}:{ctr}:z", host.display()));
    }
    for (host, ctr) in &req.ro_mounts {
        a.push("-v".into());
        a.push(format!("{}:{ctr}:ro,z", host.display()));
    }
    for o in req.overlay_mounts() {
        a.push("-v".into());
        a.push(o.volume());
    }
    if let Some(c) = &req.cpus {
        a.push("--cpus".into());
        a.push(c.clone());
    }
    if let Some(n) = req.pids_limit {
        a.push(PIDS_LIMIT_FLAG.into());
        a.push(n.to_string());
    }
    if let Some(end) = req
        .container_end(Instant::now())
        .filter(|_| req.ends_itself)
    {
        a.push(TIMEOUT_FLAG.into());
        a.push(end.as_secs().max(1).to_string());
    }
    if req.offline {
        a.extend(OFFLINE_FLAGS.map(String::from));
        a.extend([NEVER_PULL, PODMAN_NO_PROXY].map(String::from));
    }
    a.push("-w".into());
    a.push(req.workdir.clone());
    for (k, v) in &req.env {
        a.push("-e".into());
        a.push(format!("{k}={v}"));
    }
    for (at, opts) in &req.tmpfs {
        a.push("--tmpfs".into());
        a.push(format!("{at}:{opts}"));
    }
    if req.rootfs {
        a.push("--rootfs".into());
    }
    a.push(req.image.clone());
    a.extend(req.argv.iter().cloned());
    a
}

/// The sooner of the probe's own bound and the run's deadline.
pub(crate) fn probe_deadline(probe: &RunRequest) -> Option<Instant> {
    let own = probe.timeout.map(|t| Instant::now() + t);
    [own, probe.deadline].into_iter().flatten().min()
}

/// The access probe on Podman: `ask` answers `podman <args>` by a deadline.
fn podman_access(
    ask: &dyn Fn(&[String], Option<Instant>) -> ExecOutcome,
    req: &RunRequest,
) -> ExecOutcome {
    let probe = crate::offline::probe(req);
    let args = crate::offline::with_sh_entrypoint(podman_run_args(&probe));
    let answer = ask(&args, probe_deadline(&probe));
    if !answer.ok() {
        let rm = ["rm", "-f", "-t", "0", &probe.name].map(String::from);
        ask(&rm, Some(Instant::now() + QUERY_DEADLINE));
    }
    answer
}

/// The offline profile's fitness on Podman: `ask` answers `podman <args>`.
fn podman_offline_fit(
    ask: &dyn Fn(&[&str]) -> ExecOutcome,
    images: &[String],
) -> Result<(), String> {
    let unverified = |what: &str, o: &ExecOutcome| {
        format!(
            "container backend podman: {what} cannot be verified (rc {}: {}). Check podman",
            o.rc,
            o.tail(1)
        )
    };
    let info = ask(&["info", "--format", "{{.Host.Security.Rootless}}"]);
    if !info.ok() {
        return Err(unverified("that it is rootless", &info));
    }
    if info.output.trim() != "true" {
        return Err(
            "container backend podman: it is not rootless. Run it as an unprivileged user".into(),
        );
    }
    for image in images {
        let found = ask(&["image", "exists", image]);
        match found.rc {
            0 => {}
            1 => {
                return Err(format!(
                    "container backend podman: the image {image} is not on the host, and the offline profile never pulls. Load it first"
                ))
            }
            _ => return Err(unverified(&format!("the image {image}"), &found)),
        }
    }
    Ok(())
}

pub trait ContainerRuntime: Send + Sync {
    /// Run `req` in a fresh container to completion, output to `req.output`.
    fn run_once(&self, req: &RunRequest) -> ExecOutcome;
    /// `podman exec [--user U] [-e K=V ...] <container> argv...`, bounded by `timeout`.
    fn exec(&self, req: &ExecRequest) -> ExecOutcome;
    /// `podman container inspect --format <format> <name>`; None on failure or empty output.
    fn inspect(&self, name: &str, format: &str) -> Option<String>;
    fn exists(&self, name: &str) -> bool;
    /// The daemon this runtime starts its containers on.
    fn daemon(&self) -> Option<Backend> {
        None
    }
    /// Whether the daemon itself says it holds no container `id` (or of that name); a call that
    /// fails is not that.
    fn gone(&self, _id: &str) -> bool {
        false
    }
    /// Every container (running or not) whose name starts with `prefix`.
    fn names_with_prefix(&self, prefix: &str) -> Vec<String>;
    /// Every container, running or not, by name; `Err` when the backend cannot list them.
    fn list_containers(&self) -> Result<Vec<String>, String>;
    /// What `name` is made of; `None` when no such container is left.
    fn inspect_container(&self, name: &str) -> Result<Option<crate::whose::Container>, String>;
    /// Force-remove with no stop grace (`rm -f -t 0`), then both cargo volumes — the orphan
    /// sweep's teardown.
    fn purge(&self, name: &str);
    /// `podman rename <from> <to>`: frees `from` for the next container at once (sp-ikh6qw).
    fn rename(&self, from: &str, to: &str) -> bool;
    /// `<this executable> container <args>` spawned detached — its own process group, no
    /// stdio of ours — and never waited on: the batch's teardown, off the run's critical
    /// path (sp-ikh6qw), the way the orphan sweep is spawned (DESIGN.md D12).
    fn testenv_detached(&self, args: &[String]);
    /// `<this executable> container <args>` (tag, up, probe, down; DESIGN.md §12, D17): stdout captured,
    /// stderr passed through. Past `deadline` it is killed (its whole process group) and
    /// reports [`RC_DEADLINE`] (DESIGN.md D9).
    fn testenv(&self, args: &[String], deadline: Option<Instant>) -> ExecOutcome;
    /// `podman cp <name>:<from> <to>`: a directory in the container (its tmpfs included)
    /// copied to `to` on the host, which must not exist yet. Killed past `deadline`.
    fn copy_out(
        &self,
        name: &str,
        from: &str,
        to: &Path,
        deadline: Option<Instant>,
    ) -> Result<(), String>;
    /// Before any tier starts: whether the backend is fit to run `images`, with what it
    /// found written under `results`. Err is the whole line, naming the cause.
    fn check_backend(&self, _images: &[String], _results: &Path) -> Result<(), String> {
        Ok(())
    }
    /// [`Self::check_backend`] for the offline isolation profile: the runtime is verified
    /// rootless and every image is already on it. Nothing is pulled.
    fn check_offline(&self, _images: &[String], _results: &Path) -> Result<(), String> {
        Err("this container backend cannot verify the offline isolation profile".into())
    }
    /// Whether the identity `req`'s container runs as can use its checkout and fixtures, asked
    /// of the runtime before the check starts. Rc 0 is yes; otherwise the output says why.
    fn check_access(&self, _req: &RunRequest) -> ExecOutcome {
        refused("this container backend cannot verify a check's access to its checkout")
    }
    /// Removes a run directory whose files a container's user namespace owns.
    fn tree_remover(&self) -> TreeRemover {
        podman_tree_remover()
    }
}

/// Removes everything under a directory, including files a mapped user owns; true when nothing is left.
pub type TreeRemover = std::sync::Arc<dyn Fn(&Path) -> bool + Send + Sync>;

/// `podman unshare rm -rf` after a plain removal that left something.
pub fn podman_tree_remover() -> TreeRemover {
    tree_remover_through(crate::util::podman_command_from_env)
}

/// [`podman_tree_remover`] with the `podman` command `podman` makes.
pub(crate) fn tree_remover_through(
    podman: impl Fn() -> Result<Command, String> + Send + Sync + 'static,
) -> TreeRemover {
    std::sync::Arc::new(move |run| {
        let _ = fs::remove_dir_all(run);
        if !run.exists() {
            return true;
        }
        if cfg!(target_os = "macos") {
            open_folders(run);
            let _ = fs::remove_dir_all(run);
            return !run.exists();
        }
        // batch-job: removing a multi-gigabyte run directory takes as long as its size
        match podman() {
            Ok(mut c) => {
                let _ = c.args(["unshare", "rm", "-rf"]).arg(run).counted().status();
            }
            Err(e) => eprintln!("testenv: {e}; {} left in place", run.display()),
        }
        !run.exists()
    })
}

/// Gives the owner every folder under `dir`. A Mac's containers run in a virtual machine, so what
/// they write there is the caller's own, but overlayfs leaves its work folder closed to everyone.
fn open_folders(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        // Not followed: a link's target is not this tree's.
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            open_folders(&entry.path());
        }
    }
}

/// The run-directory remover of the backend the config file selects.
pub fn declared_tree_remover() -> Result<TreeRemover, String> {
    let scratch_root = crate::worktree::scratch_root_declared()?;
    Ok(select(Default::default(), Default::default(), scratch_root)?.tree_remover())
}

/// The runtime the config file selects: Podman, or the rootless Docker daemon it names.
pub fn select(
    exe: PathBuf,
    harness: PathBuf,
    scratch_root: PathBuf,
) -> Result<Box<dyn ContainerRuntime>, String> {
    Ok(match Backend::declared()? {
        Backend::Podman => Box::new(Podman {
            exe,
            harness,
            scratch_root,
        }),
        Backend::Docker { endpoint } => Box::new(crate::docker::Docker::new(
            &endpoint,
            &scratch_root,
            exe,
            harness,
        )?),
    })
}

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

pub(crate) fn temp_output() -> PathBuf {
    std::env::temp_dir().join(format!(
        "testenv-exec-{}-{}",
        std::process::id(),
        TMP_SEQ.fetch_add(1, Ordering::SeqCst)
    ))
}

fn live_deadline(
    deadline: Option<Instant>,
    compile: Option<&crate::unit::CompileTime>,
) -> Option<Instant> {
    deadline.map(|d| compile.map_or(d, |c| c.push(d)))
}

/// Run `cmd` with stdout+stderr into `out` (created), bounded by `timeout` and `deadline`;
/// SIGTERM then, 10 s later, SIGKILL on expiry (rc 124), on the deadline (rc
/// [`RC_DEADLINE`]; the timeout wins a tie) or on cancellation (rc 130).
/// A program that cannot be started is [`RC_BACKEND`], never a code a test could have given.
pub fn run_bounded(
    cmd: Command,
    out: &Path,
    timeout: Option<Duration>,
    deadline: Option<Instant>,
) -> i32 {
    run_bounded_live(cmd, out, timeout, &|| deadline)
}

/// [`run_bounded`] with a deadline that may move while the child runs.
fn run_bounded_live(
    mut cmd: Command,
    out: &Path,
    timeout: Option<Duration>,
    deadline: &dyn Fn() -> Option<Instant>,
) -> i32 {
    let file = match File::create(out) {
        Ok(f) => f,
        Err(_) => return 127,
    };
    let (Ok(err), Ok(mut said)) = (file.try_clone(), file.try_clone()) else {
        return 127;
    };
    cmd.stdin(Stdio::null()).stdout(file).stderr(err);
    let mut child = match cmd.counted().spawn() {
        Ok(c) => c,
        Err(e) => {
            let program = cmd.get_program().to_string_lossy();
            use std::io::Write as _;
            let _ = writeln!(said, "testenv: cannot start {program}: {e}");
            return RC_BACKEND;
        }
    };
    let start = Instant::now();
    let mut killed: Option<(i32, Instant)> = None;
    loop {
        match child.try_wait() {
            Ok(Some(st)) => {
                if let Some((rc, _)) = killed {
                    return rc;
                }
                return st.code().unwrap_or_else(|| 128 + st_signal(&st));
            }
            Ok(None) => {}
            Err(_) => return 127,
        }
        match killed {
            None => {
                let expired = timeout.is_some_and(|t| start.elapsed() >= t);
                let cut = deadline().is_some_and(|d| Instant::now() >= d);
                if expired || cut || cancelled() {
                    // SAFETY: signalling our own child by pid.
                    unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
                    let rc = if expired {
                        RC_TIMEOUT
                    } else if cut {
                        RC_DEADLINE
                    } else {
                        RC_CANCELLED
                    };
                    killed = Some((rc, Instant::now()));
                }
            }
            Some((_, at)) if at.elapsed() >= KILL_DELAY => {
                let _ = child.kill();
            }
            _ => {}
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn st_signal(st: &std::process::ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    st.signal().unwrap_or(0)
}

pub(crate) fn read_lossy(p: &Path) -> String {
    let mut buf = Vec::new();
    if let Ok(mut f) = File::open(p) {
        let _ = std::io::copy(&mut f, &mut buf);
    }
    String::from_utf8_lossy(&buf).into_owned()
}

/// How much longer than podman's own CLI we wait for conmon's exit file before giving up
/// and calling the status genuinely lost (sp-3azqi): conmon has already written it by the
/// time podman's `exec` gives up under load, just not fast enough for podman's own,
/// shorter-fused wait — see [`recover_lost_exit`].
const EXEC_WAIT_RECOVERY_GRACE: Duration = Duration::from_secs(20);

/// podman's own `exec` gave up waiting for conmon to write the process's exit-status file
/// and exited 255 reporting so — a race under load, not a dead container: the file is
/// still being written and reads fine moments later (DESIGN.md: the fix removes the
/// cause, not just the symptom, by not trusting podman's own collection as the only
/// source). The error names the exact file podman was waiting on; this pulls it out of the
/// captured output so [`recover_lost_exit`] can keep watching it after podman's CLI quit.
fn exec_wait_timeout_file(output: &str) -> Option<PathBuf> {
    let marker = "Error: timed out waiting for file ";
    let line = output.lines().rev().find(|l| l.starts_with(marker))?;
    let path = line[marker.len()..].trim();
    (!path.is_empty()).then(|| PathBuf::from(path))
}

/// Poll `path` — conmon's own exit-status file, a plain decimal exit code with no
/// newline, the same file `exec_wait_timeout_file` named — for up to `grace`, returning the
/// real exit code the moment it appears and parses. `None` means it never showed up (or
/// never parsed) inside the grace period: the status really is lost, not merely slow.
fn recover_lost_exit(path: &Path, grace: Duration) -> Option<i32> {
    if grace.is_zero() {
        return None;
    }
    let deadline = Instant::now() + grace;
    loop {
        if let Ok(text) = fs::read_to_string(path) {
            if let Ok(code) = text.trim().parse::<i32>() {
                return Some(code);
            }
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The real runtime: podman on PATH; the container driver is this executable's own
/// `container` subcommand, run as a child against `harness` (DESIGN.md §12, D17).
pub struct Podman {
    pub exe: PathBuf,
    pub harness: PathBuf,
    pub scratch_root: PathBuf,
}

impl Podman {
    /// A podman command with `TMPDIR` on the scratch root.
    pub fn command(&self) -> Result<Command, String> {
        crate::util::podman_command(&self.scratch_root)
    }
    pub fn run_command(&self, req: &RunRequest) -> Result<Command, String> {
        let mut cmd = self.command()?;
        cmd.args(podman_run_args(req));
        Ok(cmd)
    }
    pub fn exec_command(&self, req: &ExecRequest) -> Result<Command, String> {
        let mut cmd = self.command()?;
        cmd.args(engine_exec_args(req));
        Ok(cmd)
    }
    fn podman_out(&self, args: &[&str]) -> Option<String> {
        let o = self
            .command()
            .ok()?
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .counted()
            .output()
            .ok()?;
        o.status
            .success()
            .then(|| String::from_utf8_lossy(&o.stdout).into_owned())
    }
    /// One query, cut at the call deadline: stdout on rc 0, podman's error text otherwise.
    fn podman_ask(&self, args: &[&str]) -> ExecOutcome {
        match self.command() {
            Ok(mut cmd) => {
                cmd.args(args);
                query(cmd, Some(Instant::now() + QUERY_DEADLINE))
            }
            Err(e) => refused(&e),
        }
    }
    fn podman_quiet(&self, args: &[&str]) -> bool {
        let Ok(mut cmd) = self.command() else {
            return false;
        };
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .counted()
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }
}

/// Whether an `inspect` answer is the daemon saying it holds no such container.
/// A `ps --format {{.Names}}` answer.
pub(crate) fn listed(o: &ExecOutcome) -> Result<Vec<String>, String> {
    if !o.ok() {
        return Err(o.output.trim().to_string());
    }
    Ok(o.output.split_whitespace().map(str::to_string).collect())
}

/// A `container inspect` answer for one name.
pub(crate) fn inspected(o: &ExecOutcome) -> Result<Option<crate::whose::Container>, String> {
    if answers_gone(o) {
        return Ok(None);
    }
    if !o.ok() {
        return Err(o.output.trim().to_string());
    }
    Ok(crate::whose::containers_of(&o.output)?.into_iter().next())
}

pub(crate) fn answers_gone(o: &ExecOutcome) -> bool {
    !o.ok() && spira_config::pass_fixtures::says_no_such(&o.output)
}

pub fn engine_exec_args(req: &ExecRequest) -> Vec<String> {
    let mut a = vec!["exec".to_string()];
    if let Some(u) = &req.user {
        a.push("--user".into());
        a.push(u.clone());
    }
    for (k, v) in &req.env {
        a.push("-e".into());
        a.push(format!("{k}={v}"));
    }
    a.push(req.container.clone());
    a.extend(req.argv.iter().cloned());
    a
}

/// One `podman exec`, cut at the request's deadline as it stands while the child runs.
pub(crate) fn exec_via(cmd: Command, req: &ExecRequest) -> ExecOutcome {
    let (path, temp) = match &req.output {
        Some(p) => (p.clone(), false),
        None => (temp_output(), true),
    };
    let mut rc = run_bounded_live(cmd, &path, req.timeout, &|| req.live_deadline());
    let output = read_lossy(&path);
    // sp-3azqi: podman's own exec lost the exit status — conmon's exit-file wait gave
    // up under load, rc 255, the file named in its own error. Give it a little more
    // patience than podman's CLI did (bounded by whatever's left of the batch's
    // deadline, never past it) before calling the status genuinely lost: this removes
    // the common case rather than merely relabeling it a fault downstream.
    if rc == 255 {
        if let Some(exit_file) = exec_wait_timeout_file(&output) {
            let grace = match req.live_deadline() {
                Some(d) => d
                    .saturating_duration_since(Instant::now())
                    .min(EXEC_WAIT_RECOVERY_GRACE),
                None => EXEC_WAIT_RECOVERY_GRACE,
            };
            if let Some(real_rc) = recover_lost_exit(&exit_file, grace) {
                rc = real_rc;
            }
        }
    }
    if temp {
        let _ = fs::remove_file(&path);
    }
    ExecOutcome { rc, output }
}

fn refused(why: &str) -> ExecOutcome {
    ExecOutcome {
        rc: 127,
        output: format!("testenv: {why}\n"),
    }
}

impl ContainerRuntime for Podman {
    fn run_once(&self, req: &RunRequest) -> ExecOutcome {
        let cmd = match self.run_command(req) {
            Ok(c) => c,
            Err(e) => return refused(&e),
        };
        let rc = run_bounded(cmd, &req.output, req.timeout, req.deadline);
        ExecOutcome {
            rc,
            output: read_lossy(&req.output),
        }
    }
    fn exec(&self, req: &ExecRequest) -> ExecOutcome {
        match self.exec_command(req) {
            Ok(cmd) => exec_via(cmd, req),
            Err(e) => refused(&e),
        }
    }

    fn inspect(&self, name: &str, format: &str) -> Option<String> {
        let s = self.podman_out(&["container", "inspect", "--format", format, name])?;
        let s = s.trim().to_string();
        (!s.is_empty()).then_some(s)
    }

    fn exists(&self, name: &str) -> bool {
        self.podman_quiet(&["container", "exists", name])
    }

    fn daemon(&self) -> Option<Backend> {
        Some(Backend::Podman)
    }

    fn gone(&self, id: &str) -> bool {
        answers_gone(&self.podman_ask(&["container", "inspect", "--format", "{{.Id}}", id]))
    }

    fn check_offline(&self, images: &[String], _results: &Path) -> Result<(), String> {
        podman_offline_fit(&|a| self.podman_ask(a), images)
    }

    fn check_access(&self, req: &RunRequest) -> ExecOutcome {
        podman_access(
            &|args, deadline| match self.command() {
                Ok(mut cmd) => {
                    cmd.args(args);
                    query(cmd, deadline)
                }
                Err(e) => refused(&e),
            },
            req,
        )
    }

    fn names_with_prefix(&self, prefix: &str) -> Vec<String> {
        let filter = format!("name=^{prefix}");
        self.podman_out(&["ps", "-a", "--filter", &filter, "--format", "{{.Names}}"])
            .map(|s| {
                s.lines()
                    .map(str::trim)
                    .filter(|l| l.starts_with(prefix))
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    }

    fn list_containers(&self) -> Result<Vec<String>, String> {
        listed(&self.podman_ask(&["ps", "-a", "--format", "{{.Names}}"]))
    }

    fn inspect_container(&self, name: &str) -> Result<Option<crate::whose::Container>, String> {
        inspected(&self.podman_ask(&["container", "inspect", "--format", "json", name]))
    }

    fn purge(&self, name: &str) {
        self.podman_quiet(&["rm", "-f", "-t", "0", name]);
        let base = crate::fixture::volume_base(name);
        self.podman_quiet(&["volume", "rm", &format!("{base}-cargo-reg")]);
        self.podman_quiet(&["volume", "rm", &format!("{base}-cargo-git")]);
    }

    fn rename(&self, from: &str, to: &str) -> bool {
        self.podman_quiet(&["rename", from, to])
    }

    fn testenv_detached(&self, args: &[String]) {
        testenv_detached(&self.exe, &self.harness, args)
    }

    fn testenv(&self, args: &[String], deadline: Option<Instant>) -> ExecOutcome {
        testenv_container(&self.exe, &self.harness, args, deadline)
    }

    fn copy_out(
        &self,
        name: &str,
        from: &str,
        to: &Path,
        deadline: Option<Instant>,
    ) -> Result<(), String> {
        let mut cmd = self.command()?;
        cmd.arg("cp")
            .arg(format!("{name}:{from}"))
            .arg(to)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        let out = capture_bounded(cmd, deadline);
        if out.ok() {
            Ok(())
        } else {
            Err(format!("podman cp {name}:{from} rc={}", out.rc))
        }
    }
}

/// `cmd` run to `deadline`: its stdout on rc 0, its error text otherwise, as
/// [`crate::docker::DockerCli::query`] answers.
pub(crate) fn query(mut cmd: Command, deadline: Option<Instant>) -> ExecOutcome {
    let errs = temp_output();
    let Ok(err_file) = File::create(&errs) else {
        return ExecOutcome {
            rc: 127,
            output: format!("cannot make {}", errs.display()),
        };
    };
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(err_file);
    let mut out = capture_bounded(cmd, deadline);
    if out.rc != 0 && out.rc != 127 {
        out.output = read_lossy(&errs);
    }
    let _ = fs::remove_file(&errs);
    out
}

/// `<exe> container <args>` spawned detached and never waited on.
pub(crate) fn testenv_detached(exe: &Path, harness: &Path, args: &[String]) {
    use std::os::unix::process::CommandExt;
    // batch-job: a detached teardown, bounded by the engine's own rm; the orphan sweep
    // removes whatever it leaves
    let _ = Command::new(exe)
        .arg("container")
        .args(args)
        .env("SPIRA_TESTENV_HARNESS", harness)
        .env_remove("SPIRA_ARTIFACTS")
        .env_remove("SPIRA_ARTIFACTS_ROOT")
        // Never the caller's cwd: a gate's is the worktree it is about to remove.
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .counted()
        .spawn();
}

/// `<exe> container <args>`, stdout captured, bounded by `deadline`.
pub(crate) fn testenv_container(
    exe: &Path,
    harness: &Path,
    args: &[String],
    deadline: Option<Instant>,
) -> ExecOutcome {
    let mut cmd = Command::new(exe);
    cmd.arg("container")
        .args(args)
        .env("SPIRA_TESTENV_HARNESS", harness)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    // Never let an inherited artifacts dir reach the driver (DESIGN.md §5).
    cmd.env_remove("SPIRA_ARTIFACTS")
        .env_remove("SPIRA_ARTIFACTS_ROOT");
    capture_bounded(cmd, deadline)
}

/// Run `cmd` (stdout piped by the caller) to completion or `deadline`, whichever is first;
/// at the deadline its process group is killed and the rc is [`RC_DEADLINE`].
pub fn capture_bounded(mut cmd: Command, deadline: Option<Instant>) -> ExecOutcome {
    use std::os::unix::process::CommandExt;
    cmd.process_group(0);
    let mut child = match cmd.counted().spawn() {
        Ok(c) => c,
        Err(e) => {
            return ExecOutcome {
                rc: 127,
                output: e.to_string(),
            }
        }
    };
    let reader = match child
        .stdout
        .take()
        .map(|out| ports::drain("testenv-stdout", out, Keep::All))
        .transpose()
    {
        Ok(r) => r,
        Err(e) => {
            let _ = spira_provider_sdk::process::kill_group(child.id() as i32);
            let _ = child.wait();
            return ExecOutcome {
                rc: 127,
                output: format!("output reader: {e}"),
            };
        }
    };
    let rc = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st.code().unwrap_or_else(|| 128 + st_signal(&st)),
            Ok(None) => {}
            Err(_) => break 127,
        }
        if deadline.is_some_and(|d| Instant::now() >= d) {
            let _ = spira_provider_sdk::process::kill_group(child.id() as i32);
            let _ = child.wait();
            break RC_DEADLINE;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let buf = reader.map(ports::Drain::join).unwrap_or_default();
    ExecOutcome {
        rc,
        output: String::from_utf8_lossy(&buf).into_owned(),
    }
}

#[cfg(test)]
mod tests {
    fn tmpdir(c: &std::process::Command) -> Option<std::path::PathBuf> {
        c.get_envs()
            .find(|(k, _)| *k == "TMPDIR")
            .and_then(|(_, v)| v)
            .map(std::path::PathBuf::from)
    }

    #[test_id(t0rfbce)]
    #[test]
    fn a_container_program_that_is_not_there_is_the_backends_fault_and_the_log_names_it() {
        let root = testkit::TempDir::new("no-client");
        let out = root.join("log");
        let absent = std::process::Command::new(root.join("podman"));
        assert_eq!(
            super::run_bounded(absent, &out, None, None),
            super::RC_BACKEND
        );
        let log = std::fs::read_to_string(&out).unwrap();
        assert!(
            log.contains("cannot start") && log.contains("podman"),
            "{log}"
        );
    }

    #[cfg(target_os = "macos")]
    #[test_id(tgfhplb)]
    #[test]
    fn a_mac_removes_a_closed_overlay_work_folder_without_podman_and_follows_no_link() {
        use std::os::unix::fs::PermissionsExt;
        let root = testkit::TempDir::new("closed-work");
        let (run, outside) = (root.join("run"), root.join("outside"));
        let closed = run.join("work/work");
        std::fs::create_dir_all(closed.join("inner")).unwrap();
        std::fs::create_dir(&outside).unwrap();
        std::fs::set_permissions(&outside, PermissionsExt::from_mode(0o500)).unwrap();
        std::os::unix::fs::symlink(&outside, run.join("link")).unwrap();
        std::fs::set_permissions(&closed, PermissionsExt::from_mode(0o000)).unwrap();
        let remove = super::tree_remover_through(|| panic!("a Mac's podman has no unshare"));
        assert!(remove(&run));
        assert_eq!(
            std::fs::metadata(&outside).unwrap().permissions().mode() & 0o777,
            0o500
        );
    }

    #[test_id(th30drm)]
    #[test]
    fn a_container_run_and_an_exec_take_tmpdir_on_the_scratch_root() {
        let root = testkit::TempDir::new("podman-tmp-runtime");
        let rt = super::Podman {
            exe: Default::default(),
            harness: Default::default(),
            scratch_root: root.path().to_path_buf(),
        };
        let want = Some(root.path().join(crate::util::PODMAN_TMP));
        let run = super::RunRequest {
            image: "ghcr.io/astral-sh/uv".into(),
            ..Default::default()
        };
        assert_eq!(tmpdir(&rt.run_command(&run).unwrap()), want);
        assert_eq!(
            tmpdir(
                &rt.exec_command(&super::ExecRequest::new("c", &["x"]))
                    .unwrap()
            ),
            want
        );
        assert_eq!(tmpdir(&rt.command().unwrap()), want);
        let blocked = root.path().join("file");
        std::fs::write(&blocked, "").unwrap();
        let bad = super::Podman {
            scratch_root: blocked,
            ..rt
        };
        assert!(bad.command().is_err());
        assert_eq!(bad.exec(&super::ExecRequest::new("c", &["x"])).rc, 127);
    }

    /// A stand-in for `podman exec` that outlives a deadline already 200 ms away.
    fn exec_past_a_deadline(compile: Option<crate::unit::CompileTime>) -> i32 {
        let d = testkit::TempDir::new("testenv-exec-live-deadline");
        let podman = d.path().join("podman");
        testkit::write_exe(&podman, "#!/bin/sh\nexec sleep 1\n");
        let mut req = super::ExecRequest::new("c", &["x"]);
        req.deadline = Some(std::time::Instant::now() + std::time::Duration::from_millis(200));
        req.compile = compile;
        let mut cmd = std::process::Command::new(&podman);
        cmd.args(super::engine_exec_args(&req));
        super::exec_via(cmd, &req).rc
    }

    #[test_id(tubg122)]
    #[test]
    fn only_the_daemons_own_no_such_container_answers_gone() {
        let says = |rc: i32, output: &str| {
            super::answers_gone(&super::ExecOutcome {
                rc,
                output: output.into(),
            })
        };
        assert!(says(1, "Error: no such container abc"));
        assert!(!says(0, "abc"), "still held");
        assert!(!says(125, "cannot connect to podman"), "a failed call");
    }

    #[test_id(tnbpppa)]
    #[test]
    fn an_execs_deadline_does_not_run_while_it_compiles() {
        assert_eq!(
            exec_past_a_deadline(None),
            super::RC_DEADLINE,
            "control: the deadline kills a child that outlives it"
        );
        let compiling = crate::unit::CompileTime::default();
        compiling.begin();
        assert_eq!(exec_past_a_deadline(Some(compiling)), 0);
    }

    #[test_id(tr7o0tf)]
    #[test]
    fn a_rootfs_run_names_its_root_after_the_flag_and_its_tmpfs_before_it() {
        let req = RunRequest {
            name: "n".into(),
            image: "root".into(),
            rootfs: true,
            tmpfs: vec![("tmp".into(), "rw".into())],
            argv: vec!["x".into()],
            ..Default::default()
        };
        let a = podman_run_args(&req);
        let at = |w: &str| a.iter().position(|x| x == w).unwrap();
        assert_eq!(a[at("--tmpfs") + 1], "tmp:rw");
        assert_eq!(a[at("--rootfs") + 1], "root");
        assert!(!podman_run_args(&RunRequest {
            rootfs: false,
            ..req
        })
        .contains(&"--rootfs".into()));
    }

    #[cfg(target_os = "macos")]
    #[test_id(tavw6rb)]
    #[test]
    fn a_mac_run_writes_to_its_own_clone_of_the_lower_layer_and_a_second_call_keeps_it() {
        let dir = testkit::TempDir::new("overlay-clone");
        let o = Overlay {
            lower: dir.join("target"),
            upper: dir.join("runs/c/upper"),
            work: dir.join("runs/c/work"),
            ctr: "c".into(),
        };
        std::fs::create_dir_all(o.lower.join("deps")).unwrap();
        let built = o.lower.join("deps/a.o");
        std::fs::write(&built, "warm").unwrap();
        let old = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        std::fs::File::options()
            .write(true)
            .open(&built)
            .unwrap()
            .set_modified(old)
            .unwrap();

        o.lay().unwrap();
        let cloned = o.upper.join("deps/a.o");
        assert_eq!(std::fs::read_to_string(&cloned).unwrap(), "warm");
        assert_eq!(
            cloned.metadata().unwrap().modified().unwrap(),
            old,
            "cargo judges freshness by it"
        );
        std::fs::write(&cloned, "the run's").unwrap();
        assert_eq!(std::fs::read_to_string(&built).unwrap(), "warm");

        o.lay().unwrap();
        assert_eq!(std::fs::read_to_string(&cloned).unwrap(), "the run's");
    }

    #[test_id(tlxs0hc)]
    #[test]
    fn an_overlay_volume_names_its_own_layers() {
        let req = RunRequest {
            name: "n".into(),
            image: "i".into(),
            mount: "t".into(),
            workdir: "w".into(),
            env: vec![],
            mounts: vec![],
            ro_mounts: vec![],
            overlays: vec![Overlay {
                lower: "l".into(),
                upper: "u".into(),
                work: "k".into(),
                ctr: "c".into(),
            }],
            argv: vec!["x".into()],
            timeout: None,
            deadline: None,
            output: "o".into(),
            cpus: Some("1.5".into()),
            pids_limit: Some(12345),
            ends_itself: false,
            offline: false,
            rootfs: false,
            tmpfs: Vec::new(),
        };
        #[cfg(not(target_os = "macos"))]
        let volume = "l:c:O,upperdir=u,workdir=k";
        #[cfg(target_os = "macos")]
        let volume = "u:c:z";
        assert!(podman_run_args(&req).contains(&volume.to_string()));
        let a = podman_run_args(&req);
        let i = a.iter().position(|x| x == "--cpus").expect("--cpus passed");
        assert_eq!(a[i + 1], "1.5");
        let i = a
            .iter()
            .position(|x| x == PIDS_LIMIT_FLAG)
            .expect("--pids-limit passed");
        assert_eq!(a[i + 1], "12345");
        assert!(
            !podman_run_args(&req).iter().any(|x| x == TIMEOUT_FLAG),
            "a request that does not end itself passes no end"
        );
        let timed = RunRequest {
            ends_itself: true,
            timeout: Some(Duration::from_secs(30)),
            ..req.clone()
        };
        assert!(podman_run_args(&timed).iter().any(|x| x == TIMEOUT_FLAG));
        let none = RunRequest {
            pids_limit: None,
            ..req
        };
        assert!(!podman_run_args(&none).iter().any(|x| x == PIDS_LIMIT_FLAG));
    }

    use super::*;

    #[test_id(tex38bc)]
    #[test]
    fn a_profiled_podman_run_has_no_network_or_capability_pulls_nothing_and_mounts_two_things() {
        let req = RunRequest {
            name: "n".into(),
            image: "i".into(),
            mount: "tree".into(),
            workdir: "w".into(),
            mounts: vec![("cargo".into(), "c".into())],
            ro_mounts: vec![("fix".into(), "f".into())],
            overlays: vec![Overlay {
                lower: "l".into(),
                upper: "u".into(),
                work: "k".into(),
                ctr: "t".into(),
            }],
            argv: vec!["x".into()],
            offline: true,
            ..Default::default()
        };
        let a = podman_run_args(&req);
        let at = |f: &str| a.iter().position(|x| x == f).map(|i| a[i + 1].clone());
        assert_eq!(at("--network").as_deref(), Some("none"));
        assert_eq!(at("--cap-drop").as_deref(), Some("ALL"));
        assert_eq!(at("--security-opt").as_deref(), Some("no-new-privileges"));
        assert!(a.contains(&"--pull=never".to_string()), "{a:?}");
        assert!(a.contains(&"--http-proxy=false".to_string()), "{a:?}");
        let mounts: Vec<_> = a
            .windows(2)
            .filter(|w| w[0] == "-v")
            .map(|w| w[1].clone())
            .collect();
        assert_eq!(mounts, ["tree:w:Z", "fix:f:ro,z"]);
        let plain = podman_run_args(&RunRequest {
            offline: false,
            rootfs: false,
            tmpfs: Vec::new(),
            ..req
        });
        for banned in ["--network", "--cap-drop", "--security-opt", "--pull=never"] {
            assert!(!plain.iter().any(|x| x == banned), "{banned}: {plain:?}");
        }
    }

    #[test_id(t1zcgv9)]
    #[test]
    fn a_podman_that_is_not_provably_rootless_or_lacks_the_image_is_refused_and_nothing_pulled() {
        let cases: [(&str, i32, &str, i32, &str); 5] = [
            ("rootful", 0, "false\n", 0, "not rootless"),
            ("unreadable", 125, "boom", 0, "cannot be verified"),
            ("garbled", 0, "<no value>", 0, "not rootless"),
            ("absent", 0, "true\n", 1, "img@sha256:1 is not on the host"),
            ("broken", 0, "true\n", 125, "cannot be verified"),
        ];
        for (what, info_rc, info, exists_rc, want) in cases {
            let calls = std::sync::Mutex::new(Vec::<Vec<String>>::new());
            let ask = |a: &[&str]| {
                calls
                    .lock()
                    .unwrap()
                    .push(a.iter().map(|s| s.to_string()).collect());
                let (rc, output) = if a[0] == "info" {
                    (info_rc, info.to_string())
                } else {
                    (exists_rc, String::new())
                };
                ExecOutcome { rc, output }
            };
            let e = podman_offline_fit(&ask, &["img@sha256:1".into()]).unwrap_err();
            assert!(e.contains("podman") && e.contains(want), "{what}: {e}");
            assert!(
                calls.lock().unwrap().iter().all(|c| c[0] != "pull"),
                "{what}"
            );
        }
        let fit = |a: &[&str]| ExecOutcome {
            rc: 0,
            output: if a[0] == "info" {
                "true\n".into()
            } else {
                String::new()
            },
        };
        assert_eq!(podman_offline_fit(&fit, &["img@sha256:1".into()]), Ok(()));
    }

    #[test_id(teuwnm2)]
    #[test]
    fn a_podman_access_probe_runs_sh_confined_and_a_refusal_keeps_its_words_and_removes_it() {
        let req = RunRequest {
            name: "n".into(),
            image: "i".into(),
            mount: "tree".into(),
            workdir: "w".into(),
            offline: true,
            ..Default::default()
        };
        let calls = std::sync::Mutex::new(Vec::<Vec<String>>::new());
        let ask = |a: &[String], _: Option<Instant>| {
            calls.lock().unwrap().push(a.to_vec());
            ExecOutcome {
                rc: i32::from(a[0] == "run"),
                output: "Permission denied".into(),
            }
        };
        let answer = podman_access(&ask, &req);
        assert_eq!(
            (answer.rc, answer.output.as_str()),
            (1, "Permission denied")
        );
        let calls = calls.lock().unwrap();
        assert_eq!(calls[0][..3], ["run", "--entrypoint", "sh"]);
        for want in ["tree:w:Z", "none", "ALL", "no-new-privileges"] {
            assert!(calls[0].iter().any(|a| a == want), "{want}: {calls:?}");
        }
        assert_eq!(calls[1], ["rm", "-f", "-t", "0", "n-access"]);
    }

    /// `install_signal_handlers` must cover HUP, not just INT/TERM (sp-tcarr: testenv was
    /// missing it — gate's own real.rs already caught all three). `raise()` delivers to the
    /// calling thread synchronously, so the flag is visible the instant it returns.
    #[test_id(tygrifw)]
    #[test]
    fn install_signal_handlers_catches_hup() {
        let _lock = CANCEL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        OBSERVE_CANCEL.with(|o| o.set(true));
        CANCEL.store(false, Ordering::SeqCst);
        install_signal_handlers();
        unsafe { libc::raise(libc::SIGHUP) };
        let caught = cancelled();
        CANCEL.store(false, Ordering::SeqCst); // never leak into another test
        assert!(caught, "SIGHUP should set the cancellation flag");
    }

    #[test_id(tlmmga1)]
    #[test]
    fn tail_keeps_only_the_last_lines_of_the_output() {
        let o = ExecOutcome {
            rc: 5,
            output: "a\nb\nc\nd".into(),
        };
        assert_eq!(o.tail(2), "c\nd");
        assert_eq!(o.tail(10), "a\nb\nc\nd");
        assert_eq!(
            ExecOutcome {
                rc: 1,
                output: String::new()
            }
            .tail(3),
            ""
        );
    }

    #[test_id(ti8jcgt)]
    #[test]
    fn exec_args_put_user_and_env_before_the_container() {
        let req = ExecRequest::new("c1", &["bash", "workspace/spira/test-a.sh"])
            .user("spirauser")
            .env(&[("A".into(), "1".into()), ("B".into(), "".into())]);
        assert_eq!(
            engine_exec_args(&req),
            vec![
                "exec",
                "--user",
                "spirauser",
                "-e",
                "A=1",
                "-e",
                "B=",
                "c1",
                "bash",
                "workspace/spira/test-a.sh"
            ]
        );
        assert_eq!(req.env_value("B"), Some(""));
    }

    // ---- sp-3azqi: recovering a podman exec-wait-timeout's lost exit status ----------

    #[test_id(t7j29pm)]
    #[test]
    fn exec_wait_timeout_file_names_the_exact_path_podman_gave_up_on() {
        let out = "TAP version 14\nok 1 - a\nError: timed out waiting for file var/lib/containers/storage/overlay-containers/deadbeef/userdata/abc/exit/deadbeef\n";
        assert_eq!(
            exec_wait_timeout_file(out),
            Some(PathBuf::from(
                "var/lib/containers/storage/overlay-containers/deadbeef/userdata/abc/exit/deadbeef"
            ))
        );
        assert_eq!(exec_wait_timeout_file("ok 1 - a\nFAIL something\n"), None);
    }

    #[test_id(ty5nulm)]
    #[test]
    fn recover_lost_exit_is_a_no_op_at_zero_grace() {
        let dir = testkit::TempDir::new("testenv-runtime-recover-zero");
        let exit_file = dir.join("exit-code");
        fs::write(&exit_file, "0").unwrap();
        // already written, but a zero grace (deadline already passed) never even looks
        assert_eq!(recover_lost_exit(&exit_file, Duration::ZERO), None);
    }
}
