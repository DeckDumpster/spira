//! A session in a box: a rootless podman container over a read-only rootfs of the host's toolchain,
//! with no network. The tool runs as the container's root (the host user) on its sign-in; the
//! commands it runs through a shell run as a second user ([`crate::boxed_init`]). What leaves the
//! box: the work tree, the session's own commits, `work` through the session door, and the
//! addresses the tool declares. See README.md.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream, ToSocketAddrs};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use spira_config::bounded::bounded_for;
use spira_config::build_dir as bd;
use spira_provider_sdk::env_names;
use spira_store::session_door::{
    AnswerHere, BeforeSubmit, Binding, DoorAnswer, Landing, SessionDoor, SubmitStep, LANDING_ASK,
};

use crate::box_review::{self, Reviewer};
use crate::session::{self, SessionClock, SessionSpec, Stop};

use system_paths::boxed::{
    AGY_WORK_CONFIG, BIN, BIN_WORK, CONFIG, GIT, GITCONFIG, HOME, HOOK_COMMAND, INIT, MAIL, MARKER,
    OBJECTS, REAL_SHELLS, RELEASE, RUN, SIGNIN, SIGNIN_DIR, SOCKETS, STATUS, TARGET, USAGE, WORK,
    WORK_DOTGIT,
};

pub const LABEL: &str = "spira.box";
pub const COMMAND_UID: u32 = 1000;
pub const NOT_SET_UP: i32 = 125;

/// Only stops a hung engine or git; none of these calls waits on the session.
const STEP_SECS: &str = "300";
// batch-job: a host run of the session's checks; each row and the contract check carry their own
// bound inside it.
const CHECKS_SECS: &str = "14400";
// batch-job: over the bound the host's `work` puts on a box start's fetches together.
const SUPPLY_SECS: &str = "900";

/// An address the tool may reach: a host name, never a literal address, and one port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Address {
    pub host: String,
    pub port: u16,
}

/// What a tool declares to run in the box.
#[derive(Debug, Clone, Default)]
pub struct Declares {
    /// A host directory or a podman volume holding the sign-in; it is the tool's `HOME`.
    pub signin: String,
    pub addresses: Vec<Address>,
    /// The tool's own install directories, mounted read-only where they are on the host.
    pub dirs: Vec<PathBuf>,
    pub env: BTreeMap<String, String>,
    /// The tool is `agy` and its pre-tool hook is installed, asking on the hook socket.
    pub hook: bool,
}

/// What one boxed session needs beyond its [`SessionSpec`].
#[derive(Debug, Clone)]
pub struct BoxSpec {
    pub tool: Declares,
    pub bead: String,
    pub id_prefix: String,
    /// This session's own scratch directory; emptied before and removed after.
    pub state: PathBuf,
    /// The `dwarf` binary, mounted in as the box's init and shell shim.
    pub init: PathBuf,
    pub command_uid: u32,
    /// A host program that speaks to the tool in the box over its own stdin and stdout: the
    /// engine's command line is appended to it. Empty, the engine is the session's process.
    pub outer: Vec<String>,
    /// The work tree is mounted read-only, nothing comes back from the box and `work` has no door.
    pub read_only: bool,
    /// Who `work review` in this box asks.
    pub reviewer: Option<Reviewer>,
    /// Where the box's build directory is leased from; `None` for a box that builds nothing.
    pub builds: Option<Builds>,
    /// The usage check the box makes before it starts the tool.
    pub usage: Option<UsageCheck>,
}

/// The sign-in's usage call, made in the box where the sign-in works.
#[derive(Debug, Clone)]
pub struct UsageCheck {
    /// The host's `tool-usage.d`: the sign-in's reading and lock live there, whichever box asks.
    pub dir: PathBuf,
    pub source: spira_config::tool_usage::Source,
}

/// The box ended before its tool started: the sign-in's usage is used up or could not be read.
pub const USAGE_REFUSED: i32 = 75;

/// The build folders a box's repository draws on.
#[derive(Debug, Clone)]
pub struct Builds {
    pub bases: Vec<PathBuf>,
    pub repo: String,
    pub ceiling: usize,
}

impl BoxSpec {
    /// What the box's container is named and labelled by.
    fn key(&self) -> String {
        match self.read_only {
            true => format!("{}-review", self.bead),
            false => self.bead.clone(),
        }
    }
}

/// What [`crate::boxed_init`] reads, root-only, from inside.
#[derive(Debug, Serialize, Deserialize)]
pub struct Inside {
    pub prog: String,
    pub args: Vec<String>,
    pub tool_env: BTreeMap<String, String>,
    pub command_env: BTreeMap<String, String>,
    pub uid: u32,
    /// What under the work tree is mounted read-only, so is nobody's to be handed.
    pub read_only: Vec<PathBuf>,
    /// The work tree is mounted read-only: nothing is handed over or given back.
    #[serde(default)]
    pub sealed: bool,
    /// Loopback listeners: address, port, and the socket each is forwarded to.
    pub listen: Vec<(String, u16, String)>,
    /// The usage check made before the tool starts; with no program the box only makes it.
    #[serde(default)]
    pub usage: Option<spira_config::tool_usage::Source>,
}

/// Runs the session in a box and removes the box. A box that cannot be set up as stated starts no
/// tool and is recorded on `stop` as the executor's failure, which charges no attempt.
pub fn run(spec: &SessionSpec, bx: &BoxSpec, stop: &Stop, clock: &dyn SessionClock) -> i32 {
    let refuse = |why: &str| {
        let why = format!("the box could not be set up: {why}");
        // The refusal can come before anything has made the trace, and `note` only appends.
        let _ = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&spec.log);
        session::note(&spec.log, &why);
        stop.fail_executor(&why);
        NOT_SET_UP
    };
    let prepared = match Prepared::new(spec, bx) {
        Ok(p) => p,
        Err(why) => return refuse(&why),
    };
    let rc = match prepared.command(spec) {
        Ok(cmd) => session::supervise(spec, stop, clock, cmd, None),
        Err(why) => return refuse(&why),
    };
    let status = |f: &str| std::fs::read_to_string(bx.state.join("status").join(f)).ok();
    let ready = status("ready").is_some();
    if let Some(refusal) = status("usage").and_then(|t| serde_json::from_str(&t).ok()) {
        stop.refuse_usage(refusal);
    }
    let failed = status("failed");
    drop(prepared);
    if !ready && stop.signalled().is_none() && stop.silent().is_none() {
        return refuse(failed.as_deref().unwrap_or(&format!(
            "the container engine ended rc={rc} before the box was ready"
        )));
    }
    rc
}

/// What a box that only reads a sign-in's usage is made of.
pub struct UsageRead {
    pub tool: Declares,
    pub usage: UsageCheck,
    pub state: PathBuf,
    pub init: PathBuf,
    pub id_prefix: String,
}

struct ReaderBox {
    key: String,
    state: PathBuf,
    relays: Option<Relays>,
}

impl Drop for ReaderBox {
    fn drop(&mut self) {
        let _ = call(
            "podman",
            &["rm", "-f", "--ignore", "-t", "0", &name_of(&self.key)],
        );
        drop(self.relays.take());
        let _ = std::fs::remove_dir_all(&self.state);
    }
}

/// Starts a box on the sign-in that makes the usage call and nothing else. The box keeps the
/// reading where every box and the host's picker find it; its own end says nothing more.
pub fn read_usage(r: &UsageRead) -> Result<(), String> {
    let name: String = r
        .usage
        .source
        .key
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let bx = BoxSpec {
        tool: r.tool.clone(),
        bead: format!("usage-{name}"),
        id_prefix: r.id_prefix.clone(),
        state: r.state.clone(),
        init: r.init.clone(),
        command_uid: COMMAND_UID,
        outer: Vec::new(),
        read_only: true,
        reviewer: None,
        builds: None,
        usage: Some(r.usage.clone()),
    };
    remove_stale(&bx.key())?;
    if bx.state.exists() {
        discard(&bx.state)?;
    }
    let mut held = ReaderBox {
        key: bx.key(),
        state: bx.state.clone(),
        relays: None,
    };
    for dir in [&bx.state, &bx.state.join("sock"), &bx.state.join("status")] {
        private(dir)?;
    }
    let mut mounts = Mounts::default();
    use system_paths::{ETC_ALTERNATIVES, ETC_SSL, NIX, USR};
    for p in [USR, NIX, ETC_ALTERNATIVES, ETC_SSL] {
        mounts.same(Path::new(p));
    }
    let env_bin = std::env::var("HOME")
        .ok()
        .filter(|h| !h.is_empty())
        .map(|h| PathBuf::from(spira_config::spira_env_bin(&h)));
    if let Some(p) = &env_bin {
        mounts.same(p);
    }
    for p in &bx.tool.dirs {
        if !p.is_dir() {
            return Err(format!("the tool's directory {} is missing", p.display()));
        }
        mounts.same(p);
    }
    mounts.add(&bx.state.join("sock"), SOCKETS, "rw");
    mounts.add(&bx.state.join("status"), STATUS, "rw");
    mounts.add(&bx.init, INIT, "ro");
    make(&r.usage.dir)?;
    mounts.add(
        &r.usage.dir,
        &format!("{USAGE}/{}", spira_config::tool_usage::DIR),
        "rw",
    );
    mounts.0.push(Mount {
        src: bx.tool.signin.clone(),
        dst: SIGNIN.to_string(),
        mode: "rw",
        file: false,
    });
    let root = bx.state.join("rootfs");
    lay_rootfs(&root, &mounts)?;
    lay_etc(&root, &bx)?;
    let (relays, listen, hosts) = relays(&bx)?;
    held.relays = Some(relays);
    put(&root.join("etc/hosts"), &hosts)?;
    let mut tool_env: BTreeMap<String, String> = BTreeMap::new();
    let path: Vec<String> = env_bin
        .iter()
        .map(|p| shown(p))
        .chain([system_paths::SYSTEM_PATH_MIN.to_string()])
        .collect();
    tool_env.insert("PATH".to_string(), path.join(":"));
    tool_env.extend(bx.tool.env.clone());
    tool_env.insert("HOME".to_string(), SIGNIN.to_string());
    let inside = Inside {
        prog: String::new(),
        args: Vec::new(),
        command_env: tool_env.clone(),
        usage: Some(spira_config::tool_usage::Source {
            env: tool_env.clone(),
            home: PathBuf::from(SIGNIN),
            ..r.usage.source.clone()
        }),
        tool_env,
        uid: bx.command_uid,
        read_only: Vec::new(),
        sealed: true,
        listen,
    };
    put(
        &bx.state.join("status/box.json"),
        &serde_json::to_string(&inside).map_err(|e| e.to_string())?,
    )?;
    let args = engine_args(&bx.key(), mounts, &root)?;
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let out = bounded_for("podman", "120")
        .args(&args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run podman: {e}"))?;
    let status = |f: &str| std::fs::read_to_string(bx.state.join("status").join(f)).ok();
    if status("ready").is_none() {
        return Err(status("failed").unwrap_or_else(|| {
            format!(
                "the container engine ended {} before the box was ready: {}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            )
        }));
    }
    Ok(())
}

fn name_of(bead: &str) -> String {
    format!("spira-box-{bead}-{}", std::process::id())
}

fn call(program: &str, args: &[&str]) -> Result<String, String> {
    let out = bounded_for(program, STEP_SECS)
        .args(args)
        .output()
        .map_err(|e| format!("cannot run {program}: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "`{program} {}` failed ({}): {}",
            args.join(" "),
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let dir = dir.display().to_string();
    let mut all = vec!["-C", dir.as_str()];
    all.extend(args);
    call("git", &all)
}

/// The session's tree, its branch and where the host keeps both.
#[derive(Clone)]
struct Tree {
    work: PathBuf,
    git_dir: PathBuf,
    common: PathBuf,
    branch: String,
}

impl Tree {
    fn of(work: &Path) -> Result<Tree, String> {
        if !work.join(".git").is_file() {
            return Err(format!("{} is not a linked git worktree", work.display()));
        }
        let at = |flag: &str| {
            git(work, &["rev-parse", "--path-format=absolute", flag]).map(PathBuf::from)
        };
        Ok(Tree {
            work: work.to_path_buf(),
            git_dir: at("--git-dir")?,
            common: at("--git-common-dir")?,
            branch: git(work, &["symbolic-ref", "-q", "HEAD"])
                .map_err(|e| format!("the work tree is on no branch: {e}"))?,
        })
    }

    /// A git directory of the box's own: the host's refs and index, none of its hooks or config,
    /// and the host's objects only to read.
    fn private_git(&self, to: &Path) -> Result<(), String> {
        let io = |e: std::io::Error| format!("cannot make the box's git directory: {e}");
        for d in ["objects", "refs/heads", "info", "hooks"] {
            std::fs::create_dir_all(to.join(d)).map_err(io)?;
        }
        // The one hook the box's commits run, and the host never does.
        let hook = to.join("hooks/prepare-commit-msg");
        std::fs::write(&hook, include_str!("../../spira/hooks/prepare-commit-msg")).map_err(io)?;
        std::fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .map_err(io)?;
        std::fs::write(to.join("HEAD"), format!("ref: {}\n", self.branch)).map_err(io)?;
        std::fs::write(
            to.join("config"),
            format!("[core]\n\trepositoryformatversion = 0\n\tbare = false\n\tworktree = {WORK}\n"),
        )
        .map_err(io)?;
        let refs = git(
            &self.work,
            &["for-each-ref", "--format=%(objectname) %(refname)"],
        )?;
        std::fs::write(to.join("packed-refs"), format!("{refs}\n")).map_err(io)?;
        std::fs::copy(self.git_dir.join("index"), to.join("index")).map_err(io)?;
        let _ = std::fs::copy(self.common.join("info/exclude"), to.join("info/exclude"));
        Ok(())
    }

    /// Brings the box's commits on the session's branch to the host: objects are copied, never
    /// fetched, so nothing in the box's git directory is ever run or read as config. A branch the
    /// box has not moved since the last time is left alone.
    fn sync(&self, state: &Path) -> Result<(), String> {
        let private = state.join("git");
        let tip = read_ref(&private, &self.branch)?;
        let brought = state.join("brought");
        let matched = std::fs::read_to_string(&brought).unwrap_or_default();
        if matched == tip {
            return Ok(());
        }
        let host = format!("--git-dir={}", self.git_dir.display());
        let now = call("git", &[&host, "rev-parse", &self.branch])?;
        if tip == now {
            return put(&brought, &tip);
        }
        // A commit of fixes the host made and the box took up leaves the box ahead of the host
        // tip, not of the tip it last matched.
        let ahead_of_host = || {
            bounded_for("git", STEP_SECS)
                .args([
                    &format!("--git-dir={}", self.common.display()),
                    "merge-base",
                    "--is-ancestor",
                    &now,
                    &tip,
                ])
                .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", private.join("objects"))
                .status()
                .is_ok_and(|s| s.success())
        };
        if matched != now && !ahead_of_host() {
            return Err(format!(
                "the host branch moved to {now} since the box last matched it"
            ));
        }
        let common = format!("--git-dir={}", self.common.display());
        let mut pack = bounded_for("git", STEP_SECS)
            .args([&common, "pack-objects", "-q", "--stdout", "--revs"])
            .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", private.join("objects"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|e| format!("git pack-objects: {e}"))?;
        if let Some(mut revs) = pack.stdin.take() {
            writeln!(revs, "{tip}\n^{now}").map_err(|e| format!("git pack-objects: {e}"))?;
        }
        let packed = pack
            .wait_with_output()
            .map_err(|e| format!("git pack-objects: {e}"))?;
        if !packed.status.success() {
            return Err(format!("the box's commits at {tip} cannot be read"));
        }
        let mut unpack = bounded_for("git", STEP_SECS)
            .args([&common, "unpack-objects", "-q"])
            .stdin(Stdio::piped())
            .spawn()
            .map_err(|e| format!("git unpack-objects: {e}"))?;
        if let Some(mut to) = unpack.stdin.take() {
            to.write_all(&packed.stdout)
                .map_err(|e| format!("git unpack-objects: {e}"))?;
        }
        if !unpack
            .wait()
            .map_err(|e| format!("git unpack-objects: {e}"))?
            .success()
        {
            return Err(format!("the box's commits at {tip} cannot be written"));
        }
        call("git", &[&host, "update-ref", &self.branch, &tip, &now])?;
        let work = format!("--work-tree={}", self.work.display());
        call("git", &[&host, &work, "read-tree", &tip])?;
        put(&brought, &tip)
    }
}

/// The `(name, commit)` of each line of a file of refs.
fn listed(file: &Path) -> Vec<(String, String)> {
    std::fs::read_to_string(file)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_once(' '))
        .map(|(sha, name)| (name.to_string(), sha.to_string()))
        .collect()
}

/// Where the host's landing ref is, for the box to bring its own up to. Each commit the box is
/// told of joins `state/refs`, what the host gave it, so a ref left there is not [`strays`].
fn landing_ref(tree: &Tree, state: &Path, name: &str) -> Result<Landing, String> {
    let root = tree.common.parent().unwrap_or(&tree.common);
    let qualified = spira_config::repos::qualify_base_ref(name, &shown(root));
    let common = format!("--git-dir={}", tree.common.display());
    let full = call(
        "git",
        &[&common, "rev-parse", "--symbolic-full-name", &qualified],
    )?;
    let commit = format!("{full}^{{commit}}");
    let now = call("git", &[&common, "rev-parse", "--verify", &commit])?;
    let refs = state.join("refs");
    let given: Vec<String> = listed(&refs)
        .into_iter()
        .filter(|(n, _)| *n == full)
        .map(|(_, sha)| sha)
        .collect();
    if !given.contains(&now) {
        std::fs::OpenOptions::new()
            .append(true)
            .open(&refs)
            .and_then(|mut f| writeln!(f, "{now} {full}"))
            .map_err(|e| cannot_write(&refs, e))?;
    }
    Ok(Landing {
        name: name.to_string(),
        full,
        now,
        given,
    })
}

/// The landing ref of the session's repository, as the box is told it.
fn land_of(spec: &SessionSpec, tree: &Tree) -> Option<String> {
    let root = tree.common.parent().unwrap_or(&tree.common);
    let reg = spira_config::repos::Registry::from_env_checkout(
        spec.env.clone().into_iter().collect(),
        root,
    );
    spira_config::repos::landref(&reg, &root.to_string_lossy())
}

/// What the box's git directory holds that [`Tree::sync`] does not bring over: a HEAD off the
/// session's branch, or another ref made or moved.
fn strays(state: &Path, branch: &str) -> Option<String> {
    let private = state.join("git");
    let head = std::fs::read_to_string(private.join("HEAD")).unwrap_or_default();
    if head.trim() != format!("ref: {branch}") {
        return Some(format!("the box's HEAD is not on {branch}"));
    }
    let mut now: BTreeMap<String, String> =
        listed(&private.join("packed-refs")).into_iter().collect();
    let mut dirs = vec![private.join("refs")];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                dirs.push(entry.path());
            } else if let Ok(name) = entry.path().strip_prefix(&private) {
                let sha = std::fs::read_to_string(entry.path()).unwrap_or_default();
                now.insert(shown(name), sha.trim().to_string());
            }
        }
    }
    let was: BTreeSet<(String, String)> = listed(&state.join("refs")).into_iter().collect();
    now.into_iter()
        .find(|at| at.0 != branch && !was.contains(at))
        .map(|(name, _)| format!("the box holds {name}, which was not brought over"))
}

/// An earlier box's scratch directory: removed once everything it holds is on the host, else set
/// aside under another name. Never deleted while it may hold the only copy of a commit.
fn clear_left(tree: &Tree, state: &Path, log: &Path) -> Result<(), String> {
    let private = state.join("git");
    let held = private.is_dir();
    give_back(&if held {
        vec![&tree.work, state]
    } else {
        vec![state]
    })?;
    let unbrought = held
        .then(|| {
            tree.sync(state)
                .err()
                .or_else(|| strays(state, &tree.branch))
        })
        .flatten();
    let Some(why) = unbrought else {
        return std::fs::remove_dir_all(state)
            .map_err(|e| format!("cannot empty {}: {e}", state.display()));
    };
    let aside = (1..)
        .map(|n| PathBuf::from(format!("{}.kept-{n}", state.display())))
        .find(|p| !p.exists())
        .ok_or("no name is left to set the earlier box aside under")?;
    std::fs::rename(state, &aside)
        .map_err(|e| format!("cannot set {} aside: {e}", state.display()))?;
    session::note(
        log,
        &format!(
            "box: an earlier box: {why}; it is kept at {}",
            aside.display()
        ),
    );
    Ok(())
}

/// The commit `name` points at in `git_dir`, read as text: a loose ref, else a packed one.
fn read_ref(git_dir: &Path, name: &str) -> Result<String, String> {
    let loose = std::fs::read_to_string(git_dir.join(name)).ok();
    let found = loose.or_else(|| {
        let packed = std::fs::read_to_string(git_dir.join("packed-refs")).ok()?;
        packed
            .lines()
            .find_map(|l| l.strip_suffix(name)?.strip_suffix(' ').map(str::to_string))
    });
    found
        .map(|t| t.trim().to_string())
        .filter(|t| t.len() >= 40 && t.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| format!("the box's {name} names no commit"))
}

trait Half: Read + Write + Send + Sized + 'static {
    fn split(&self) -> std::io::Result<Self>;
    fn done_writing(&self);
}

impl Half for UnixStream {
    fn split(&self) -> std::io::Result<Self> {
        self.try_clone()
    }
    fn done_writing(&self) {
        let _ = self.shutdown(Shutdown::Write);
    }
}

impl Half for TcpStream {
    fn split(&self) -> std::io::Result<Self> {
        self.try_clone()
    }
    fn done_writing(&self) {
        let _ = self.shutdown(Shutdown::Write);
    }
}

/// Copies both ways until both sides have finished writing.
fn join<A: Half, B: Half>(a: A, b: B) {
    let (Ok(mut from_a), Ok(mut to_b)) = (a.split(), b.split()) else {
        return;
    };
    let up = std::thread::spawn(move || {
        let _ = std::io::copy(&mut from_a, &mut to_b);
        to_b.done_writing();
    });
    let (mut from_b, mut to_a) = (b, a);
    let _ = std::io::copy(&mut from_b, &mut to_a);
    to_a.done_writing();
    let _ = up.join();
}

pub(crate) fn forward_tcp(listener: TcpListener, socket: PathBuf) {
    std::thread::spawn(move || {
        for client in listener.incoming().flatten() {
            let socket = socket.clone();
            std::thread::spawn(move || {
                if let Ok(up) = UnixStream::connect(&socket) {
                    join(client, up);
                }
            });
        }
    });
}

pub(crate) fn forward_unix(listener: UnixListener, socket: PathBuf) {
    std::thread::spawn(move || {
        for client in listener.incoming().flatten() {
            let socket = socket.clone();
            std::thread::spawn(move || {
                if let Ok(up) = UnixStream::connect(&socket) {
                    join(client, up);
                }
            });
        }
    });
}

/// The host's ends of the box's sockets. Dropping it closes the lifeline, on which a box whose
/// dwarf has gone ends itself, and stops every forwarder.
struct Relays {
    shut: Arc<AtomicBool>,
    paths: Vec<PathBuf>,
    threads: Vec<std::thread::JoinHandle<()>>,
    lifeline: Arc<Mutex<Vec<UnixStream>>>,
}

impl Relays {
    fn serve(
        &mut self,
        path: PathBuf,
        each: impl Fn(UnixStream) + Send + Sync + 'static,
    ) -> Result<(), String> {
        let listener = UnixListener::bind(&path)
            .map_err(|e| format!("the network: cannot listen on {}: {e}", path.display()))?;
        let (shut, each) = (Arc::clone(&self.shut), Arc::new(each));
        self.paths.push(path);
        self.threads.push(std::thread::spawn(move || {
            for stream in listener.incoming() {
                if shut.load(Ordering::SeqCst) {
                    return;
                }
                let Ok(stream) = stream else { continue };
                let each = Arc::clone(&each);
                std::thread::spawn(move || each(stream));
            }
        }));
        Ok(())
    }
}

impl Drop for Relays {
    fn drop(&mut self) {
        self.shut.store(true, Ordering::SeqCst);
        for path in &self.paths {
            let _ = UnixStream::connect(path);
        }
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
        self.lifeline
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }
}

/// A box ready to run. Dropping it removes the container, gives the tree back to the host user,
/// brings the commits over and removes the scratch directory.
struct Prepared {
    bx: BoxSpec,
    tree: Tree,
    log: PathBuf,
    work_mode: u32,
    args: Vec<String>,
    relays: Option<Relays>,
    door: Option<SessionDoor>,
    build: Option<bd::Lease>,
}

impl Prepared {
    fn new(spec: &SessionSpec, bx: &BoxSpec) -> Result<Prepared, String> {
        let tree = Tree::of(&spec.cwd)?;
        let rootless = call(
            "podman",
            &["info", "--format", "{{.Host.Security.Rootless}}"],
        )?;
        if rootless != "true" {
            return Err("podman is not rootless".to_string());
        }
        remove_stale(&bx.key())?;
        let work_mode = std::fs::metadata(&tree.work)
            .map_err(|e| format!("{}: {e}", tree.work.display()))?
            .permissions()
            .mode();
        if bx.state.exists() && bx.read_only {
            discard(&bx.state)?;
        } else if bx.state.exists() {
            clear_left(&tree, &bx.state, &spec.log)?;
        }
        let mut p = Prepared {
            bx: bx.clone(),
            tree,
            log: spec.log.clone(),
            work_mode,
            args: Vec::new(),
            relays: None,
            door: None,
            build: None,
        };
        p.lay_out(spec)?;
        Ok(p)
    }

    fn lay_out(&mut self, spec: &SessionSpec) -> Result<(), String> {
        let bx = &self.bx;
        let state = bx.state.clone();
        for dir in [&state, &state.join("sock"), &state.join("status")] {
            private(dir)?;
        }
        self.tree.private_git(&state.join("git"))?;
        std::fs::copy(state.join("git/packed-refs"), state.join("refs"))
            .map_err(|e| cannot_write(&state.join("refs"), e))?;
        put(
            &state.join("brought"),
            &read_ref(&state.join("git"), &self.tree.branch)?,
        )?;
        put(&state.join("dotgit"), &format!("gitdir: {GIT}\n"))?;
        if self.bx.tool.hook {
            // Over every fence's deadline: a hook the tool times out lets the call run.
            let hooks = serde_json::json!({"spira": {"PreToolUse": [{
                "matcher": "*",
                "hooks": [{"type": "command", "command": HOOK_COMMAND, "timeout": 600}],
            }]}});
            put(&state.join("hooks.json"), &hooks.to_string())?;
            seal_work_config(&self.tree.work)?;
        }
        // Both users of the box write it; the scratch directory above it is closed to the host.
        make(&state.join("mail"))?;
        std::fs::set_permissions(state.join("mail"), std::fs::Permissions::from_mode(0o777))
            .map_err(|e| cannot_write(&state.join("mail"), e))?;

        if let Some(builds) = &self.bx.builds {
            self.build = Some(lease(builds, &self.bx.bead, &self.tree.work)?);
        }
        let build = self.build.as_ref().map(|l| l.dir().to_path_buf());
        if let Some(dir) = &build {
            purge(dir)?;
        }

        let host = HostTools::of(spec)?;
        let mounts = mounts(&self.tree, &self.bx, &host, build.as_deref())?;
        let root = state.join("rootfs");
        lay_rootfs(&root, &mounts)?;
        lay_etc(&root, &self.bx)?;

        if !self.bx.read_only {
            self.door = Some(door(
                spec,
                &self.bx,
                self.tree.clone(),
                host.work.clone(),
                toolbox(&host),
            )?);
            supply_locked(spec, &self.tree, &host, &state.join("mail"))?;
        }
        let (relays, listen, hosts) = relays(&self.bx)?;
        self.relays = Some(relays);
        put(&root.join("etc/hosts"), &hosts)?;

        let mut inside = inside(spec, &self.bx, &host, &self.tree, listen);
        if build.is_some() {
            for env in [&mut inside.tool_env, &mut inside.command_env] {
                env.insert("CARGO_TARGET_DIR".to_string(), TARGET.to_string());
            }
        }
        let inside = serde_json::to_string(&inside).map_err(|e| e.to_string())?;
        put(&state.join("status/box.json"), &inside)?;
        self.args = engine_args(&self.bx.key(), mounts, &root)?;
        Ok(())
    }

    fn command(&self, spec: &SessionSpec) -> Result<Command, String> {
        let open = |e: std::io::Error| format!("cannot open the session's task or trace: {e}");
        let stdin = std::fs::File::open(&spec.stdin_file).map_err(open)?;
        let out = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&spec.log)
            .map_err(open)?;
        let err = out.try_clone().map_err(open)?;
        let mut cmd = match self.bx.outer.split_first() {
            None => Command::new("podman"),
            Some((program, rest)) => {
                let mut cmd = Command::new(program);
                cmd.args(rest)
                    .arg("podman")
                    .env_clear()
                    .envs(&spec.env)
                    .current_dir(&spec.cwd);
                // The engine is the host user's own.
                for key in ["HOME", "XDG_RUNTIME_DIR"] {
                    if let Ok(v) = std::env::var(key) {
                        cmd.env(key, v);
                    }
                }
                cmd
            }
        };
        cmd.args(&self.args)
            .stdin(stdin)
            .stdout(out)
            .stderr(err)
            .process_group(0);
        Ok(cmd)
    }
}

fn shown(p: &Path) -> String {
    p.display().to_string()
}

fn cannot_write(what: &Path, e: std::io::Error) -> String {
    format!("cannot write {}: {e}", what.display())
}

fn make(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| cannot_write(dir, e))
}

fn put(path: &Path, text: &str) -> Result<(), String> {
    std::fs::write(path, text).map_err(|e| cannot_write(path, e))
}

/// A directory only the host user, and so only the tool in the box, can enter.
fn private(dir: &Path) -> Result<(), String> {
    make(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
        .map_err(|e| cannot_write(dir, e))
}

/// What the box takes from the host's own install.
struct HostTools {
    cargo_bin: PathBuf,
    cargo_registry: PathBuf,
    cargo_git: PathBuf,
    rustup: PathBuf,
    env_bin: PathBuf,
    work: PathBuf,
    registry: PathBuf,
    toml_registry: Option<PathBuf>,
}

impl HostTools {
    fn of(spec: &SessionSpec) -> Result<HostTools, String> {
        let home = spec
            .env
            .get("HOME")
            .filter(|h| !h.is_empty())
            .ok_or("HOME is unset: the build tools cannot be found")?;
        let work = spec
            .env
            .get("PATH")
            .and_then(|p| crate::restrict::work_bin_dir(p, |f| f.is_file()))
            .map(|d| Path::new(&d).join("work"))
            .ok_or("`work` is not on the session's PATH")?;
        let work = std::fs::canonicalize(&work).map_err(|e| format!("{}: {e}", work.display()))?;
        let release = spec
            .env
            .get(env_names::RELEASE)
            .filter(|r| !r.is_empty())
            .map(PathBuf::from)
            .ok_or_else(|| format!("{} is unset: no config registry", env_names::RELEASE))?;
        let registry = release.join("spira/conf.d");
        let toml_registry = Some(release.join("spira/conf.toml.d")).filter(|r| r.is_dir());
        if !registry.is_dir() {
            return Err(format!("{} holds no config registry", registry.display()));
        }
        let cargo_home = spec
            .env
            .get("CARGO_HOME")
            .filter(|c| !c.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| Path::new(home).join(".cargo"));
        let cargo_registry = cargo_home.join("registry");
        let cargo_git = cargo_home.join("git");
        // Mounted even when empty: what the host supplies later has to show in the box.
        make(&cargo_registry)?;
        make(&cargo_git)?;
        Ok(HostTools {
            cargo_bin: Path::new(home).join(".cargo/bin"),
            cargo_registry,
            cargo_git,
            rustup: Path::new(home).join(".rustup"),
            env_bin: PathBuf::from(spira_config::spira_env_bin(home)),
            work,
            registry,
            toml_registry,
        })
    }
}

struct Mount {
    src: String,
    dst: String,
    mode: &'static str,
    file: bool,
}

/// In order: a later mount may sit inside an earlier one.
#[derive(Default)]
struct Mounts(Vec<Mount>);

impl Mounts {
    fn add(&mut self, src: &Path, dst: &str, mode: &'static str) {
        self.0.push(Mount {
            src: shown(src),
            dst: dst.to_string(),
            mode,
            file: src.is_file(),
        });
    }

    /// A host directory, read-only where the host has it; nothing when the host has none.
    fn same(&mut self, dir: &Path) {
        if dir.is_dir() {
            self.add(dir, &shown(dir), "ro");
        }
    }
}

fn mounts(
    tree: &Tree,
    bx: &BoxSpec,
    host: &HostTools,
    build: Option<&Path>,
) -> Result<Mounts, String> {
    let mut m = Mounts::default();
    use system_paths::{ETC_ALTERNATIVES, ETC_SSL, NIX, USR};
    for p in [USR, NIX, ETC_ALTERNATIVES, ETC_SSL] {
        m.same(Path::new(p));
    }
    for p in [&host.cargo_bin, &host.rustup, &host.env_bin] {
        m.same(p);
    }
    for p in &bx.tool.dirs {
        if !p.is_dir() {
            return Err(format!("the tool's directory {} is missing", p.display()));
        }
        m.same(p);
    }
    let borrowed = std::fs::read_to_string(tree.common.join("objects/info/alternates"));
    for p in borrowed.unwrap_or_default().lines() {
        m.same(Path::new(p));
    }
    m.add(
        &host.cargo_registry,
        &format!("{HOME}/.cargo/registry"),
        "ro",
    );
    m.add(&host.cargo_git, &format!("{HOME}/.cargo/git"), "ro");
    m.add(&tree.work, WORK, if bx.read_only { "ro" } else { "rw" });
    m.add(&bx.state.join("dotgit"), WORK_DOTGIT, "ro");
    m.add(&bx.state.join("git"), GIT, "rw");
    m.add(&tree.common.join("objects"), OBJECTS, "ro");
    m.add(&bx.state.join("sock"), SOCKETS, "rw");
    m.add(&bx.state.join("status"), STATUS, "rw");
    m.add(&bx.state.join("mail"), MAIL, "rw");
    if let Some(dir) = build {
        m.add(dir, TARGET, "rw");
    }
    m.add(&host.registry, &format!("{RELEASE}/spira/conf.d"), "ro");
    if let Some(r) = &host.toml_registry {
        m.add(r, &format!("{RELEASE}/spira/conf.toml.d"), "ro");
    }
    m.add(&host.work, BIN_WORK, "ro");
    m.add(&bx.init, INIT, "ro");
    if let Some(u) = &bx.usage {
        make(&u.dir)?;
        m.add(
            &u.dir,
            &format!("{USAGE}/{}", spira_config::tool_usage::DIR),
            "rw",
        );
    }
    shim_shells(&mut m, &bx.init)?;
    if bx.tool.signin.is_empty() || Path::new(&bx.tool.signin).starts_with(&tree.work) {
        return Err("the tool's sign-in is unset or inside the work tree".to_string());
    }
    m.0.push(Mount {
        src: bx.tool.signin.clone(),
        dst: SIGNIN.to_string(),
        mode: "rw",
        file: false,
    });
    if bx.tool.hook {
        // Both read-only, so that no command and no tool can turn the hook off.
        m.add(
            &bx.state.join("hooks.json"),
            &format!("{SIGNIN}/.gemini/config/hooks.json"),
            "ro",
        );
        for dir in AGY_WORK_CONFIG {
            m.add(&tree.work.join(dir), &format!("{WORK}/{dir}"), "ro");
        }
    }
    Ok(m)
}

/// Puts `init` where each shell is, and the shell itself where only `init` looks.
fn shim_shells(m: &mut Mounts, init: &Path) -> Result<(), String> {
    for shell in [system_paths::BIN_SH, system_paths::BIN_BASH] {
        let real = std::fs::canonicalize(shell).map_err(|e| format!("{shell}: {e}"))?;
        let name = real
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if !["sh", "bash", "dash"].contains(&name.as_str()) {
            return Err(format!(
                "the second user: no shim for the shell {}",
                real.display()
            ));
        }
        let kept = format!("{REAL_SHELLS}/{name}");
        if m.0.iter().all(|at| at.dst != kept) {
            m.add(&real, &kept, "ro");
            m.add(init, &shown(&real), "ro");
        }
    }
    Ok(())
}

/// Makes each place `agy` takes config from in the work tree a directory the box can mount
/// read-only, and refuses one that already holds more than instructions.
fn seal_work_config(work: &Path) -> Result<(), String> {
    for name in AGY_WORK_CONFIG {
        let dir = work.join(name);
        match std::fs::symlink_metadata(&dir) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => make(&dir)?,
            Ok(m) if m.is_dir() => {}
            _ => return Err(format!("the work tree's {name} is not a directory")),
        }
        for entry in std::fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))? {
            let held = entry.map_err(|e| format!("{}: {e}", dir.display()))?;
            let held = held.file_name();
            if !["skills", "rules", "rules.json"]
                .iter()
                .any(|ok| held == *ok)
            {
                return Err(format!(
                    "the work tree's {name}/{} could turn the tool's hook off or run a program \
                     outside the fences",
                    held.to_string_lossy()
                ));
            }
        }
    }
    Ok(())
}

/// The read-only root's own skeleton: every mount point, and the host's `/bin`-style links.
fn lay_rootfs(root: &Path, mounts: &Mounts) -> Result<(), String> {
    let at = |p: &str| root.join(p.trim_start_matches('/'));
    for d in [
        "proc", "sys", "dev", "tmp", "run", "var/tmp", "etc", "usr", RUN, HOME,
    ] {
        make(&at(d))?;
    }
    for m in &mounts.0 {
        // Already in the host's /usr, or inside the work tree.
        if Path::new(&m.dst).starts_with(system_paths::USR) && m.dst != system_paths::USR
            || m.dst == WORK_DOTGIT
        {
            continue;
        }
        if m.file {
            make(at(&m.dst).parent().unwrap_or(root))?;
            put(&at(&m.dst), "")?;
        } else {
            make(&at(&m.dst))?;
        }
    }
    for link in ["bin", "sbin", "lib", "lib32", "lib64"] {
        if let Ok(to) = std::fs::read_link(Path::new("/").join(link)) {
            std::os::unix::fs::symlink(&to, root.join(link)).map_err(|e| cannot_write(root, e))?;
        }
    }
    put(&at(MARKER), "")?;
    private(&at(SIGNIN_DIR))
}

fn lay_etc(root: &Path, bx: &BoxSpec) -> Result<(), String> {
    let uid = bx.command_uid;
    put(
        &root.join("etc/passwd"),
        &format!(
            "root:x:0:{uid}:tool:{SIGNIN}:{sh}\nworker:x:{uid}:{uid}::{HOME}:{sh}\n",
            sh = system_paths::BIN_SH
        ),
    )?;
    put(
        &root.join("etc/group"),
        &format!("root:x:0:\nworker:x:{uid}:\n"),
    )?;
    put(&root.join("etc/nsswitch.conf"), "hosts: files\n")?;
    put(&root.join(GITCONFIG.trim_start_matches('/')), BOX_GITCONFIG)?;
    put(
        &root.join(CONFIG.trim_start_matches('/')),
        &box_config(&bx.id_prefix, spira_config::process::cfg),
    )
}

/// Two users share one tree, so git's ownership check can only get in the way. The identity is
/// for the test sandbox, which takes a system git config that has one and else writes its own
/// under `/run`, where the box's commands cannot.
const BOX_GITCONFIG: &str = "[safe]\n\tdirectory = *\n\
    [user]\n\tname = spirauser\n\temail = spirauser@localhost\n";

/// The host's keys `work test` reads in the box; with one undeclared there, it refuses.
const TEST_KEYS: [&str; 5] = [
    spira_config::unit_tier::COMPILE_HANG_KEY,
    "SPIRA_UNIT_TEST_DEADLINE_SECS",
    "SPIRA_UNIT_TEST_DEADLINE_PERIODS",
    "SPIRA_INTEGRATION_TEST_DEADLINE_SECS",
    "SPIRA_INTEGRATION_TEST_DEADLINE_PERIODS",
];

fn box_config(id_prefix: &str, get: impl Fn(&str) -> Result<String, String>) -> String {
    let mut text = format!(
        "[spira]\ninstance = \"prod\"\nid_prefix = {}\nlc_socket = \"{RUN}/lc.sock\"\n",
        serde_json::json!(id_prefix)
    );
    for key in TEST_KEYS {
        if let Some(n) = get(key).ok().and_then(|v| v.trim().parse::<u64>().ok()) {
            text.push_str(&format!(
                "{} = {n}\n",
                spira_config::registry::field_of(key)
            ));
        }
    }
    text
}

type Listen = Vec<(String, u16, String)>;

/// The host's ends of the lifeline, the door and each declared address; with them the listeners
/// the box is to open and the names its `hosts` file holds.
fn relays(bx: &BoxSpec) -> Result<(Relays, Listen, String), String> {
    let sock = bx.state.join("sock");
    let mut relays = Relays {
        shut: Arc::default(),
        paths: Vec::new(),
        threads: Vec::new(),
        lifeline: Arc::default(),
    };
    let lifeline = Arc::clone(&relays.lifeline);
    relays.serve(sock.join("life.sock"), move |s| {
        lifeline.lock().unwrap_or_else(|e| e.into_inner()).push(s);
    })?;

    let mut hosts = "127.0.0.1 localhost\n".to_string();
    let mut listen = Vec::new();
    for (i, a) in bx.tool.addresses.iter().enumerate() {
        check_address(a)?;
        let ip = if a.host == "localhost" {
            "127.0.0.1".to_string()
        } else {
            let ip = format!("127.0.1.{}", i + 1);
            hosts.push_str(&format!("{ip} {}\n", a.host));
            ip
        };
        let to = a.clone();
        relays.serve(sock.join(format!("{i}.sock")), move |client| {
            if let Ok(up) = TcpStream::connect((to.host.as_str(), to.port)) {
                join(client, up);
            }
        })?;
        listen.push((ip, a.port, format!("{SOCKETS}/{i}.sock")));
    }
    Ok((relays, listen, hosts))
}

fn check_address(a: &Address) -> Result<(), String> {
    let named = !a.host.is_empty()
        && a.host.parse::<std::net::IpAddr>().is_err()
        && a.host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.');
    let resolves = (a.host.as_str(), a.port)
        .to_socket_addrs()
        .is_ok_and(|mut found| found.next().is_some());
    if named && a.port != 0 && resolves {
        Ok(())
    } else {
        Err(format!(
            "the network: {}:{} is not a host name that resolves and a port",
            a.host, a.port
        ))
    }
}

/// The session's `TMPDIR` is in its worktree, which the box hands to its second user, so the host
/// user cannot write there: the host's own temp root stands in for it.
fn host_user_env(env: &mut BTreeMap<String, String>, host: impl Fn(&str) -> Option<String>) {
    for key in ["HOME", "XDG_RUNTIME_DIR"] {
        if let Some(v) = host(key) {
            env.insert(key.to_string(), v);
        }
    }
    match host("TMPDIR") {
        Some(v) => env.insert("TMPDIR".to_string(), v),
        None => env.remove("TMPDIR"),
    };
}

/// What the host's `work` is run with for a verb the box's door answers itself.
fn host_argv<'a>(verb: &str, asked: &'a [String]) -> Vec<&'a str> {
    let host: [&str; 2] = match verb {
        "review" => ["review", "--input"],
        "test" => ["test", "--confined"],
        _ => ["checks", "--confined"],
    };
    host.into_iter()
        .chain(asked.iter().map(String::as_str))
        .collect()
}

/// What the host's `work` is run with on a box's behalf.
fn host_work_env(
    spec: &SessionSpec,
    toolbox: &spira_config::toolbox::Toolbox,
) -> BTreeMap<String, String> {
    let mut env = spec.env.clone();
    env.insert(
        system_paths::boxed::TOOLBOX_ENV.to_string(),
        toolbox.to_json(),
    );
    // The container engine of the confined runner is the host user's own, not the session's.
    host_user_env(&mut env, |k| std::env::var(k).ok());
    env
}

/// Supplies the crates of the branch's lock files that the host lacks, as an earlier box may have
/// added them elsewhere. The session is mailed what could not be: any `work` command prints it.
fn supply_locked(
    spec: &SessionSpec,
    tree: &Tree,
    host: &HostTools,
    mail: &Path,
) -> Result<(), String> {
    let out = bounded_for(&host.work, SUPPLY_SECS)
        .args(["test", "--confined", "--locked-crates"])
        .env_clear()
        .envs(host_work_env(spec, &toolbox(host)))
        .current_dir(&tree.work)
        .output()
        .map_err(|e| format!("cannot run `work` on the host: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let told = format!(
        "work crates: crates of this branch's Cargo.lock may be missing ({}). If a build cannot \
         find one, say so with `work blocked`; do not work around it.\n{}{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    session::note(&spec.log, &format!("box: {}", told.trim()));
    put(&mail.join("000000-crates.msg"), told.trim())
}

/// The box's own session door, in front of the session's: the same requests are admitted, and
/// before a submit is relayed the box's commits are brought to the host and the submit fences run
/// there. `work checks` is answered here: the host runs the rows, each in its confined runner, and
/// `work test` where the tree has no sandbox of its own: the host runs testenv.
fn door(
    spec: &SessionSpec,
    bx: &BoxSpec,
    tree: Tree,
    work: PathBuf,
    toolbox: spira_config::toolbox::Toolbox,
) -> Result<SessionDoor, String> {
    let need = |k: &str| {
        spec.env
            .get(k)
            .filter(|v| !v.is_empty())
            .cloned()
            .ok_or_else(|| format!("the session has no {k}, so `work` has no door"))
    };
    let (upstream, persona) = (need(env_names::LC_SOCKET)?, need(env_names::RUNE)?);
    let prefix = bx.id_prefix.clone();
    let state = bx.state.clone();
    let env = host_work_env(spec, &toolbox);
    let (land, refs_of, given_in) = (land_of(spec, &tree), tree.clone(), state.clone());
    let on_host = Arc::new(move |args: &[&str]| {
        tree.sync(&state)?;
        bounded_for(&work, CHECKS_SECS)
            .args(args)
            .env_clear()
            .envs(&env)
            .current_dir(&tree.work)
            .output()
            .map_err(|e| format!("`work {}` could not be run on the host: {e}", args[0]))
    });
    let judge = Arc::clone(&on_host);
    let fences: BeforeSubmit = Box::new(move |argv| {
        let mut args = vec!["submit", "--fences-only"];
        args.extend(argv.iter().skip(3).map(String::as_str));
        match judge(&args) {
            Ok(o) if o.status.success() => SubmitStep::Relay(None),
            Ok(o) => SubmitStep::Refused(
                format!(
                    "{}{}",
                    String::from_utf8_lossy(&o.stdout),
                    String::from_utf8_lossy(&o.stderr)
                )
                .trim()
                .to_string(),
            ),
            Err(e) => SubmitStep::Refused(e),
        }
    });
    let (session, session_box) = (spec.clone(), bx.clone());
    let answers: AnswerHere = Box::new(move |verb, asked| {
        if verb == "checks" && asked == [LANDING_ASK] {
            let at = land
                .as_deref()
                .ok_or_else(|| "the repository has no landing ref".to_string())
                .and_then(|name| landing_ref(&refs_of, &given_in, name))
                .and_then(|l| serde_json::to_string(&l).map_err(|e| e.to_string()));
            let (code, out, err) = match at {
                Ok(out) => (0, out, String::new()),
                Err(why) => (2, String::new(), why),
            };
            return DoorAnswer { code, out, err };
        }
        let args = host_argv(verb, asked);
        let ran = match on_host(&args) {
            Ok(o) => DoorAnswer {
                code: o.status.code().unwrap_or(2),
                out: String::from_utf8_lossy(&o.stdout).into_owned(),
                err: String::from_utf8_lossy(&o.stderr).into_owned(),
            },
            Err(why) => DoorAnswer {
                code: 2,
                out: String::new(),
                err: format!("work {verb}: {why}\n"),
            },
        };
        if verb != "review" || ran.code != 0 {
            return ran;
        }
        let secs = box_review::timeout_secs(asked);
        match box_review::run(&session, &session_box, &ran.out, secs) {
            Ok(findings) => DoorAnswer {
                code: 0,
                out: format!("{findings}\n"),
                err: ran.err,
            },
            Err(why) => DoorAnswer {
                code: 3,
                out: String::new(),
                err: format!("work review: {why}\n"),
            },
        }
    });
    let asks = spira_config::process::cfg("SPIRA_RUN")
        .ok()
        .filter(|r| !r.is_empty())
        .map(|r| spira_store::askers::path(Path::new(&r), &bx.bead));
    SessionDoor::open_asking(
        &bx.state.join("sock/door.sock"),
        Path::new(&upstream),
        Binding {
            item: bx.bead.clone(),
            persona,
            is_item_id: Box::new(move |s| bead::looks_like_bead_id(&prefix, s)),
        },
        Some(fences),
        Some(answers),
        asks,
    )
}

/// The box's own toolchain, for the checks that run beside it where the repository declares no image.
fn toolbox(host: &HostTools) -> spira_config::toolbox::Toolbox {
    use system_paths::{ETC_ALTERNATIVES, ETC_SSL, NIX, USR};
    let cargo_home = format!("{}/.cargo", system_paths::TMP);
    let dirs = [
        Path::new(USR),
        Path::new(NIX),
        Path::new(ETC_ALTERNATIVES),
        Path::new(ETC_SSL),
        &host.cargo_bin,
        &host.rustup,
        &host.env_bin,
    ];
    let path = [
        shown(&host.env_bin),
        system_paths::SYSTEM_PATH_MIN.to_string(),
        shown(&host.cargo_bin),
    ]
    .join(":");
    spira_config::toolbox::Toolbox {
        dirs: dirs
            .iter()
            .filter(|d| d.is_dir())
            .map(|d| d.to_path_buf())
            .collect(),
        mounts: vec![
            (
                host.cargo_registry.clone(),
                format!("{cargo_home}/registry"),
            ),
            (host.cargo_git.clone(), format!("{cargo_home}/git")),
        ],
        cargo_home: host
            .cargo_registry
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default(),
        env: [
            ("PATH", path),
            ("HOME", system_paths::TMP.to_string()),
            ("TMPDIR", system_paths::TMP.to_string()),
            ("RUSTUP_HOME", shown(&host.rustup)),
            ("CARGO_HOME", cargo_home.clone()),
        ]
        .map(|(k, v)| (k.to_string(), v))
        .to_vec(),
    }
}

/// The environments: the commands', and the tool's, which alone names the sign-in.
fn inside(
    spec: &SessionSpec,
    bx: &BoxSpec,
    host: &HostTools,
    tree: &Tree,
    listen: Listen,
) -> Inside {
    let path = [
        BIN.to_string(),
        shown(&host.env_bin),
        system_paths::SYSTEM_PATH_MIN.to_string(),
        shown(&host.cargo_bin),
    ]
    .join(":");
    let mut common: BTreeMap<String, String> = [
        env_names::RUNE,
        env_names::DWARF,
        env_names::BEAD_ID,
        env_names::WORK_BEAD_ID,
        "BEADS_ACTOR",
        "TERM",
        "LANG",
        "GIT_AUTHOR_NAME",
        "GIT_AUTHOR_EMAIL",
        "GIT_COMMITTER_NAME",
        "GIT_COMMITTER_EMAIL",
        spira_config::shares::JOBS_ENV,
        "RUST_TEST_THREADS",
        "NEXTEST_TEST_THREADS",
        spira_config::shares::TESTS_ENV,
    ]
    .iter()
    .filter_map(|k| Some((k.to_string(), spec.env.get(*k)?.clone())))
    .collect();
    if let Some(land) = land_of(spec, tree) {
        common.insert(system_paths::boxed::LANDREF_ENV.to_string(), land);
    }
    for (k, v) in [
        ("PATH", path.as_str()),
        ("HOME", HOME),
        ("TMPDIR", system_paths::TMP),
        (env_names::WORK, WORK),
        (env_names::LC_SOCKET, &format!("{RUN}/lc.sock")),
        (env_names::TOML, CONFIG),
        (env_names::RELEASE, RELEASE),
        ("GIT_ALTERNATE_OBJECT_DIRECTORIES", OBJECTS),
        ("RUSTUP_HOME", &shown(&host.rustup)),
        ("CARGO_HOME", &format!("{HOME}/.cargo")),
        ("CARGO_NET_OFFLINE", "true"),
        ("GIT_CONFIG_SYSTEM", GITCONFIG),
        (system_paths::boxed::MAIL_ENV, MAIL),
    ] {
        common.insert(k.to_string(), v.to_string());
    }
    let mut tool_env = common.clone();
    tool_env.extend(bx.tool.env.clone());
    tool_env.insert("HOME".to_string(), SIGNIN.to_string());
    if bx.tool.hook {
        // The commands write the box's git config, and git runs what it names.
        tool_env.insert("GIT_DIR".to_string(), system_paths::DEV_NULL.to_string());
    }
    let usage = bx.usage.as_ref().map(|u| spira_config::tool_usage::Source {
        env: tool_env.clone(),
        home: PathBuf::from(SIGNIN),
        ..u.source.clone()
    });
    Inside {
        usage,
        prog: spec.prog.clone(),
        args: spec.args.clone(),
        tool_env,
        command_env: common,
        uid: bx.command_uid,
        sealed: bx.read_only,
        read_only: std::iter::once(PathBuf::from(WORK_DOTGIT))
            .chain(
                AGY_WORK_CONFIG
                    .iter()
                    .filter(|_| bx.tool.hook)
                    .map(|c| Path::new(WORK).join(c)),
            )
            .collect(),
        listen,
    }
}

fn engine_args(bead: &str, mounts: Mounts, root: &Path) -> Result<Vec<String>, String> {
    let mut args: Vec<String> = [
        "run",
        "--rm",
        "-i",
        "--network",
        "none",
        "--no-hosts",
        "--read-only",
        "--security-opt",
        "no-new-privileges",
        "--http-proxy=false",
    ]
    .map(str::to_string)
    .to_vec();
    args.extend([
        "--tmpfs".to_string(),
        format!("{RUN}:rw,mode=0755"),
        "--tmpfs".to_string(),
        format!("{HOME}:rw,exec,mode=1777"),
        // Stated, or it takes the root-only mode of the rootfs directory and no command writes it.
        "--tmpfs".to_string(),
        format!("{}:rw,exec,mode=1777", system_paths::TMP),
        "--name".to_string(),
    ]);
    args.push(name_of(bead));
    args.extend(["--label".to_string(), format!("{LABEL}={bead}")]);
    for m in mounts.0 {
        if m.src.contains(':') {
            return Err(format!("cannot mount {}: its name holds a colon", m.src));
        }
        args.extend([
            "--volume".to_string(),
            format!("{}:{}:{}", m.src, m.dst, m.mode),
        ]);
    }
    args.extend([
        "--rootfs".to_string(),
        shown(root),
        INIT.to_string(),
        "box-init".to_string(),
    ]);
    Ok(args)
}

impl Drop for Prepared {
    fn drop(&mut self) {
        let note = |why: String| session::note(&self.log, &format!("box: {why}"));
        if let Err(why) = call(
            "podman",
            &["rm", "-f", "--ignore", "-t", "0", &name_of(&self.bx.key())],
        ) {
            note(why);
        }
        drop((self.relays.take(), self.door.take()));
        if let Some(lease) = self.build.take() {
            if let Err(why) = purge(lease.dir()) {
                note(why);
            }
            let report = lease.report(&self.bx.bead);
            lease.release();
            session::note(&self.log, &format!("box: {report}"));
            bd::meter_report(&report);
        }
        if self.bx.read_only {
            if let Err(why) = discard(&self.bx.state) {
                note(why);
            }
            return;
        }
        let private = self.bx.state.join("git");
        if private.is_dir() {
            if let Err(why) = give_back(&[&self.tree.work, &self.bx.state]) {
                note(why);
            }
            let mode = std::fs::Permissions::from_mode(self.work_mode);
            if let Err(e) = std::fs::set_permissions(&self.tree.work, mode) {
                note(format!("cannot restore the work tree's mode: {e}"));
            }
            let unbrought = self
                .tree
                .sync(&self.bx.state)
                .err()
                .or_else(|| strays(&self.bx.state, &self.tree.branch));
            if let Some(why) = unbrought {
                note(format!(
                    "{why}; its git directory is kept at {}",
                    private.display()
                ));
                return;
            }
        }
        if let Err(e) = std::fs::remove_dir_all(&self.bx.state) {
            note(format!("cannot remove {}: {e}", self.bx.state.display()));
        }
    }
}

fn lease(builds: &Builds, bead: &str, work: &Path) -> Result<bd::Lease, String> {
    let mut lease = bd::lease_for(
        &builds.bases,
        bead,
        &bd::boxed_pool(&builds.repo),
        builds.ceiling,
        bd::HolderKind::Dwarf,
    )
    .map_err(|e| format!("cannot lease a build directory: {e}"))?;
    lease.note_tree_path(work);
    Ok(lease)
}

/// Empties a box's build directory, whoever in the box made what it holds. Done before a box is
/// given it and after: the host's selective clean is not run on what a box can write, so nothing
/// vouches for it across sessions.
fn purge(dir: &Path) -> Result<(), String> {
    give_back(&[dir])?;
    let dir = shown(dir);
    call(
        "podman",
        &["unshare", "find", &dir, "-mindepth", "1", "-delete"],
    )
    .map(drop)
}

/// Files the second user made belong to a subordinate id on the host; make them the host user's.
fn give_back(paths: &[&Path]) -> Result<(), String> {
    let shown: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
    let mut args = vec!["unshare", "chown", "-Rh", "0:0"];
    args.extend(shown.iter().map(String::as_str));
    call("podman", &args).map(drop)
}

/// Removes a read-only box's scratch directory, which holds nothing to bring over.
fn discard(state: &Path) -> Result<(), String> {
    give_back(&[state])?;
    std::fs::remove_dir_all(state).map_err(|e| format!("cannot remove {}: {e}", state.display()))
}

/// A box an earlier session of this item left behind.
fn remove_stale(bead: &str) -> Result<(), String> {
    let filter = format!("label={LABEL}={bead}");
    let left = call("podman", &["ps", "-a", "-q", "--filter", &filter])?;
    for id in left.lines() {
        call("podman", &["rm", "-f", "--ignore", "-t", "0", id])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t4hb7nc)]
    #[test]
    fn each_verb_the_box_door_answers_runs_its_own_host_form_with_the_boxs_words_after_it() {
        let asked = ["x".to_string()];
        for (verb, flag) in [
            ("checks", "--confined"),
            ("review", "--input"),
            ("test", "--confined"),
        ] {
            assert_eq!(host_argv(verb, &asked), [verb, flag, "x"]);
        }
    }

    #[test_id(tm4kq7d)]
    #[test]
    fn the_usage_readers_folder_for_a_folder_sign_in_can_be_mounted() {
        let d = testkit::TempDir::new("box-reader");
        let entry = spira_config::SignInEntry {
            tool: "agy".into(),
            path: d.join("accounts/builder"),
        };
        let state = crate::usage_reader::state_dir(&d.join("run"), &entry);
        let mut mounts = Mounts::default();
        mounts.add(&state.join("sock"), SOCKETS, "rw");
        engine_args("usage-x", mounts, &state.join("rootfs")).unwrap();
    }

    #[test_id(tq9z1hm)]
    #[test]
    fn the_host_runner_gets_the_host_users_temp_root_not_the_sessions() {
        let session = |t: &str| {
            BTreeMap::from([
                ("TMPDIR".to_string(), t.to_string()),
                ("KEEP".to_string(), "1".to_string()),
            ])
        };
        let mut env = session("w/.runtime/session-tmp-1");
        host_user_env(&mut env, |k| {
            (k == "TMPDIR").then(|| "host-tmp".to_string())
        });
        assert_eq!(env["TMPDIR"], "host-tmp");
        assert_eq!(env["KEEP"], "1");
        let mut env = session("w/.runtime/session-tmp-1");
        host_user_env(&mut env, |_| None);
        assert!(!env.contains_key("TMPDIR"));
    }

    // covers: UC-safety-fences-39
    #[test_id(tacph03)]
    #[test]
    fn a_work_tree_holding_agy_config_that_runs_or_unhooks_gets_no_box() {
        let d = testkit::TempDir::new("box-seal");
        std::fs::create_dir_all(d.join(".agents/skills")).unwrap();
        seal_work_config(d.path()).unwrap();
        assert!(AGY_WORK_CONFIG.iter().all(|c| d.join(c).is_dir()));
        for file in [".agents/hooks.json", "_agent/mcp_config.json"] {
            std::fs::write(d.join(file), "{}").unwrap();
            let why = seal_work_config(d.path()).unwrap_err();
            assert!(why.contains(file), "{why}");
            std::fs::remove_file(d.join(file)).unwrap();
        }
        std::fs::remove_dir(d.join(".agent")).unwrap();
        std::os::unix::fs::symlink(d.join("_agents"), d.join(".agent")).unwrap();
        assert!(seal_work_config(d.path()).is_err());
    }

    const SHA: &str = "0123456789012345678901234567890123456789";

    #[test_id(tbx7c2q)]
    #[test]
    fn the_boxs_config_carries_the_hosts_test_deadlines_and_nothing_it_cannot_read() {
        let text = box_config("sp", |k| match k {
            "SPIRA_UNIT_TEST_DEADLINE_SECS" => Ok("7".to_string()),
            "SPIRA_UNIT_TEST_DEADLINE_PERIODS" => Err("unset".to_string()),
            _ => Ok("9".to_string()),
        });
        assert!(text.contains("unit_test_deadline_secs = 7\n"), "{text}");
        assert!(text.contains("testenv_build_hang_secs = 9\n"), "{text}");
        assert!(!text.contains("unit_test_deadline_periods"), "{text}");
    }

    #[test_id(tbito41)]
    #[test]
    fn a_ref_is_read_loose_then_packed_and_only_as_a_commit_id() {
        let d = testkit::TempDir::new("box-ref");
        let name = "refs/heads/spira/sp-x";
        std::fs::write(
            d.join("packed-refs"),
            format!("{SHA} refs/heads/spira/sp-x-2\n{SHA} {name}\n"),
        )
        .unwrap();
        assert_eq!(read_ref(&d, name).unwrap(), SHA);
        std::fs::create_dir_all(d.join("refs/heads/spira")).unwrap();
        std::fs::write(d.join(name), "ref: refs/heads/main\n").unwrap();
        assert!(read_ref(&d, name).is_err());
    }

    #[test_id(tbxch01)]
    #[test]
    fn host_tools_uses_configured_cargo_home_when_set_and_falls_back_to_home() {
        let d = testkit::TempDir::new("box-cargo-home");
        let home = d.join("home");
        let custom = d.join("custom-cargo");
        let bin = d.join("bin");
        let release = d.join("release");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("work"), "").unwrap();
        std::fs::create_dir_all(release.join("spira/conf.d")).unwrap();
        let make_spec = |cargo_home: Option<&Path>| SessionSpec {
            prog: String::new(),
            args: Vec::new(),
            stdin_file: d.join("task"),
            log: d.join("log"),
            cwd: d.path().to_path_buf(),
            env: [
                ("HOME", home.display().to_string()),
                ("PATH", bin.display().to_string()),
                (env_names::RELEASE, release.display().to_string()),
            ]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .chain(cargo_home.map(|c| ("CARGO_HOME".to_string(), c.display().to_string())))
            .collect(),
            timeout: None,
            halted: None,
            boxed: None,
        };
        let host = HostTools::of(&make_spec(Some(&custom))).unwrap();
        assert_eq!(host.cargo_registry, custom.join("registry"));
        assert_eq!(host.cargo_git, custom.join("git"));
        assert!(custom.join("registry").is_dir());
        assert!(custom.join("git").is_dir());
        assert!(!home.join(".cargo/registry").exists());
        assert!(!home.join(".cargo/git").exists());
        let tools = toolbox(&host);
        assert_eq!(tools.cargo_home, custom);
        assert!(tools
            .mounts
            .iter()
            .any(|(src, dst)| src == &custom.join("registry") && dst.ends_with("/registry")));
        assert!(tools
            .mounts
            .iter()
            .any(|(src, dst)| src == &custom.join("git") && dst.ends_with("/git")));

        let fallback = HostTools::of(&make_spec(None)).unwrap();
        assert_eq!(fallback.cargo_registry, home.join(".cargo/registry"));
        assert_eq!(fallback.cargo_git, home.join(".cargo/git"));
        assert_eq!(toolbox(&fallback).cargo_home, home.join(".cargo"));
    }
}
