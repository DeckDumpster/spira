//! The readings: each fact is what the host says now, and the deciding is the row's. A reading
//! taken while the world is halted or the remedies lane is stopped carries why, so the row takes
//! no step on it.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::CString;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, UNIX_EPOCH};

use deciders::host_wire::{
    Activation, CockpitAsk, CockpitSeen, DiskAsk, DiskSeen, ImagesSeen, LockSeen, LocksSeen,
    PathSeen, ReleaseSeen, UnitSeen, UnitsSeen, READ_DEADLINE_MS,
};
use ports::{Clock, WallClock};
use spira_config::cockpit_hooks;
use spira_config::container_backend::{Backend, BACKEND_KEY, CLIENT_ENV, DOCKER_HOST_KEY};
use spira_otel::metrics::MetricsSink;
use unit_run::dbus::{bus_path, Conn, Val};

const SYSTEMD: &str = "org.freedesktop.systemd1";
const MANAGER_PATH: &str = "/org/freedesktop/systemd1"; // not a path: a D-Bus object path
const MANAGER: &str = "org.freedesktop.systemd1.Manager";

/// What the user manager lists: each loaded unit's active state, and each unit file's state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Listing {
    pub active: BTreeMap<String, String>,
    pub files: BTreeMap<String, String>,
}

/// One client command run off the reply path: every reading that asks for it waits on the same run.
#[derive(Default)]
pub struct Later {
    said: Mutex<Option<Result<String, String>>>,
    came: Condvar,
}

impl Later {
    pub fn say(&self, answer: Result<String, String>) {
        *self.said.lock().unwrap_or_else(|p| p.into_inner()) = Some(answer);
        self.came.notify_all();
    }

    /// How the run ended, if it has or does within `wait`.
    fn within(&self, wait: Duration) -> Option<Result<String, String>> {
        let said = self.said.lock().unwrap_or_else(|p| p.into_inner());
        self.came
            .wait_timeout_while(said, wait, |said| said.is_none())
            .unwrap_or_else(|p| p.into_inner())
            .0
            .clone()
    }
}

/// A count of dangling images still running, under the storage stamp it was asked at.
#[derive(Clone)]
struct Counting {
    key: Option<String>,
    since_ms: u64,
    run: Arc<Later>,
}

/// How a count ended: the number, with the storage stamp it was counted under (none where the
/// backend has no stamp), or why there is none.
type Counted = Result<(Option<String>, u64), String>;

/// What the program has kept between messages: the backend's storage root and the `info` asking
/// for it, how the last dangling count ended and the count now running; the cockpit identity last
/// found whole.
#[derive(Default)]
pub struct Memo {
    /// The backend the root and counts below were asked of.
    backend: Option<Backend>,
    graph_root: Option<String>,
    root_asked: Option<Arc<Later>>,
    root_failed: Option<String>,
    last_count: Option<Counted>,
    counting: Option<Counting>,
    cockpit_whole: Option<String>,
}

/// The container client the declared backend names: the program `Seams` resolved for it.
pub struct Client {
    pub backend: Backend,
    pub program: String,
}

impl Client {
    pub fn of(backend: Backend, seams: &reconciler::Seams) -> Client {
        let program = match backend {
            Backend::Podman => seams.podman.clone(),
            Backend::Docker { .. } => seams.docker.clone(),
        };
        Client { backend, program }
    }

    /// `rest` as the client is called: Docker is told its declared endpoint.
    pub fn argv(&self, rest: &[&str]) -> Vec<String> {
        let mut argv = vec![];
        if let Backend::Docker { endpoint } = &self.backend {
            argv.extend(["-H".to_string(), endpoint.clone()]);
        }
        argv.extend(rest.iter().map(|a| a.to_string()));
        argv
    }

    /// The environment variables removed from every call of this client.
    pub fn scrub(&self) -> &'static [&'static str] {
        match self.backend {
            Backend::Podman => &[],
            Backend::Docker { .. } => &CLIENT_ENV,
        }
    }

    fn root_args(&self) -> [&'static str; 3] {
        match self.backend {
            Backend::Podman => ["info", "--format", "{{.Store.GraphRoot}}"],
            Backend::Docker { .. } => ["info", "--format", "{{.DockerRootDir}}"],
        }
    }
}

/// The backend the config declares, refused by name when it cannot be read or parsed.
pub fn declared(host: &dyn Host) -> Result<Backend, String> {
    Backend::parse(&host.cfg(BACKEND_KEY)?, &host.cfg(DOCKER_HOST_KEY)?)
}

/// The declared backend's client program, or why none can be named.
pub fn client(host: &dyn Host) -> Result<Client, String> {
    let backend = declared(host)?;
    Ok(Client::of(backend, &host.seams()?))
}

/// Everything outside the program a reading or a step goes through.
pub trait Host: Sync {
    fn cfg(&self, key: &str) -> Result<String, String>;
    fn run_dir(&self) -> Result<PathBuf, String>;
    fn home(&self) -> Result<PathBuf, String>;
    /// Why no step may be taken now, if one may not.
    fn held(&self) -> Option<String> {
        match self.run_dir() {
            Ok(run) => reconciler::held_in(&run),
            Err(e) => Some(format!("reconciler: refused — {e}")),
        }
    }
    /// The installed names of every unit the installer enables.
    fn enabled(&self, instance: &str) -> Vec<String>;
    fn listing(&self) -> Result<Listing, String>;
    /// A unit file's state, asked of systemd when the listing has none.
    fn file_state(&self, unit: &str) -> Result<String, String>;
    fn activation(&self) -> Result<Option<Activation>, String>;
    fn free_pct(&self, path: &str) -> Option<i64>;
    /// Runs the container client `program` with `args`, without `scrub` in its environment, off
    /// the reply path: what it printed when it exited zero, or how it failed, is said later.
    fn container_later(
        &self,
        program: &str,
        args: &[&str],
        scrub: &'static [&'static str],
    ) -> Arc<Later>;
    /// How long one reading waits, in all, on the client commands it needs.
    fn client_wait(&self) -> Duration;
    /// The clock a client command's run is aged by.
    fn clock(&self) -> &dyn Clock;
    /// A request that takes longer than this is said.
    fn slow_after(&self) -> Duration;
    /// Where this program's own readings of itself are pushed.
    fn metrics(&self) -> MetricsSink;
    /// Puts `line` in the program's log.
    fn say(&self, line: String);
    /// Whether `program` is there to be run at all.
    fn installed(&self, program: &str) -> bool;
    fn tmux_ok(&self, args: &[&str]) -> bool;
    fn tmux(&self, args: &[&str]) -> String;
    fn tmux_server(&self) -> Option<String>;
    /// Whether the checkout at `path` is on `main`; none when its branch is unreadable.
    fn on_main(&self, path: &Path) -> Option<bool>;
    /// Runs one step's program without `scrub` in its environment; the error names it and how it
    /// failed.
    fn run(&self, program: &str, args: &[&str], scrub: &[&str]) -> Result<(), String>;
    /// [`Host::run`] for a command whose output the step reads.
    fn output(&self, program: &str, args: &[&str], scrub: &[&str]) -> Result<String, String>;
    /// The images the registered offline check policies name.
    fn offline_images(&self) -> Result<BTreeSet<String>, String>;
    /// The program a step names, resolved as the reconciler's seams resolve it.
    fn seams(&self) -> Result<reconciler::Seams, String>;
    fn memo(&self) -> &Mutex<Memo>;
}

fn memo(host: &dyn Host) -> std::sync::MutexGuard<'_, Memo> {
    host.memo().lock().unwrap_or_else(|p| p.into_inner())
}

/// The suspension covering `unit`, as `<subject>: <reason>`. A subject names a unit by its full
/// name, its name without the extension, or that without the instance suffix.
fn suspension(ctrl: &spira_ctrl::CtrlData, instance: &str, unit: &str) -> Option<String> {
    let subjects = [
        unit.to_string(),
        unit.rsplit_once('.')
            .map_or_else(|| unit.to_string(), |(b, _)| b.to_string()),
        spira_ctrl::subject_of_masked_unit(unit, instance),
    ];
    subjects
        .into_iter()
        .find_map(|s| spira_ctrl::reason(ctrl, &s).map(|r| format!("{s}: {r}")))
}

fn state_word(verb: &str, unit: &str, word: Result<String, String>) -> Result<String, String> {
    let word = word?;
    if reconciler::is_state_word(&word) {
        Ok(word)
    } else {
        Err(format!(
            "systemd {verb} {unit}: unrecognised state {word:?}"
        ))
    }
}

/// `units.read`: every unit the installer enables but the scheduler's own, its suspension and its
/// state, and the running activation when a wanted daemon is activating.
pub fn units(host: &dyn Host) -> UnitsSeen {
    let held = host.held();
    let instance = host.cfg("SPIRA_INSTANCE").unwrap_or_default();
    let own = spira_config::unit::unit_name("runtime", "service", &instance);
    let ctrl = host
        .cfg("SPIRA_CTRL")
        .and_then(|p| spira_ctrl::read(Path::new(&p)).map_err(|e| e.to_string()))
        .unwrap_or_else(|_| spira_ctrl::CtrlData::new());
    let store = reconciler::Seams::bare().store_unit;
    let names: Vec<String> = host
        .enabled(&instance)
        .into_iter()
        .filter(|u| !u.is_empty() && *u != own)
        .collect();
    let mut seen = UnitsSeen {
        held,
        ..UnitsSeen::default()
    };
    let listing = host.listing();
    for name in names {
        let suspended = suspension(&ctrl, &instance, &name);
        let (enabled, active) = match (&listing, &suspended) {
            (Ok(l), None) => (
                state_word(
                    "is-enabled",
                    &name,
                    l.files
                        .get(&name)
                        .cloned()
                        .map_or_else(|| host.file_state(&name), Ok),
                ),
                state_word(
                    "is-active",
                    &name,
                    Ok(l.active
                        .get(&name)
                        .cloned()
                        .unwrap_or_else(|| "inactive".into())),
                ),
            ),
            _ => (Err("not read".into()), Err("not read".into())),
        };
        seen.units.push(UnitSeen {
            store: name == store,
            name,
            suspended,
            enabled,
            active,
        });
    }
    if let Err(e) = listing {
        seen.unlisted = Some(e);
        return seen;
    }
    let activating = seen.units.iter().any(|u| {
        !u.store
            && u.suspended.is_none()
            && !u.name.ends_with(".timer")
            && u.active.as_deref() == Ok("activating")
    });
    if activating {
        seen.activation = Some(host.activation());
    }
    seen
}

/// `disk.read`: free space on the operator's paths, the store's data directory and the declared
/// container backend's storage root, each once.
pub fn disk(host: &dyn Host, ask: &DiskAsk) -> DiskSeen {
    let store = host.cfg("SPIRA_DOLT_DATA").unwrap_or_default();
    let mut paths: Vec<String> = ask.paths.clone();
    paths.extend(Some(store.clone()).filter(|s| !s.is_empty()));
    let mut backend_refused = None;
    let until = Instant::now() + host.client_wait();
    match client(host).and_then(|c| graph_root(host, &c, until)) {
        Ok(root) => paths.extend(root),
        Err(e) => backend_refused = Some(e),
    }
    let mut out: Vec<PathSeen> = vec![];
    for path in paths {
        if out.iter().any(|p| p.path == path) {
            continue;
        }
        out.push(PathSeen {
            free_pct: host.free_pct(&path),
            configured: ask.paths.contains(&path),
            store: !store.is_empty() && Path::new(&path) == Path::new(&store),
            path,
        });
    }
    DiskSeen {
        held: host.held(),
        paths: out,
        backend_refused,
    }
}

fn start(host: &dyn Host, client: &Client, rest: &[&str]) -> Arc<Later> {
    let argv = client.argv(rest);
    let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
    host.container_later(&client.program, &argv, client.scrub())
}

fn left(until: Instant) -> Duration {
    until.saturating_duration_since(Instant::now())
}

fn named(answer: Result<String, String>) -> Result<String, String> {
    answer.and_then(|out| match out.trim() {
        "" => Err("it named no root".to_string()),
        root => Ok(root.to_string()),
    })
}

/// The backend's storage root, none when its client is not installed, and why not when `info`
/// failed or has yet to answer by `until`: neither of those is an absent backend. A named root is
/// kept for good, being configuration, and a failed `info` is asked again by the next reading.
fn graph_root(host: &dyn Host, client: &Client, until: Instant) -> Result<Option<String>, String> {
    let info = format!("{} info", client.backend.name());
    let run = {
        let mut m = memo(host);
        if m.backend.as_ref() != Some(&client.backend) {
            *m = Memo {
                backend: Some(client.backend.clone()),
                cockpit_whole: m.cockpit_whole.take(),
                ..Memo::default()
            };
        }
        if let Some(root) = &m.graph_root {
            return Ok(Some(root.clone()));
        }
        // A run that ended with nobody waiting: a root is taken, a failure is stale.
        let ended = m.root_asked.as_ref().and_then(|l| l.within(Duration::ZERO));
        if let Some(answer) = ended {
            m.root_asked = None;
            match named(answer) {
                Ok(root) => {
                    m.graph_root = Some(root.clone());
                    return Ok(Some(root));
                }
                Err(why) => m.root_failed = Some(why),
            }
        }
        match &m.root_asked {
            Some(run) => run.clone(),
            None => {
                if !host.installed(&client.program) {
                    return Ok(None);
                }
                let run = start(host, client, &client.root_args());
                m.root_asked = Some(run.clone());
                run
            }
        }
    };
    let answer = run.within(left(until));
    let mut m = memo(host);
    let Some(answer) = answer else {
        let last = m.root_failed.as_ref();
        let last = last.map_or_else(String::new, |why| format!("; the last one failed: {why}"));
        return Err(format!("{info} has not answered yet{last}"));
    };
    if m.root_asked.as_ref().is_some_and(|l| Arc::ptr_eq(l, &run)) {
        m.root_asked = None;
    }
    match named(answer) {
        Ok(root) => {
            m.graph_root = Some(root.clone());
            Ok(Some(root))
        }
        Err(why) => {
            m.root_failed = Some(why.clone());
            Err(format!("{info} failed: {why}"))
        }
    }
}

fn counted(answer: Result<String, String>, key: Option<String>) -> Counted {
    let n = answer?.lines().filter(|l| !l.trim().is_empty()).count();
    Ok((key, n as u64))
}

/// The dangling images, or why the client could not list them. A count still running at `until`
/// is answered with the last one, and is an error when there is none or the last run failed: it
/// says how long this run has been going and why that one failed.
fn dangling(
    host: &dyn Host,
    client: &Client,
    key: Option<String>,
    until: Instant,
) -> Result<u64, String> {
    let Counting { key, since_ms, run } = {
        let mut m = memo(host);
        let ended = m
            .counting
            .as_ref()
            .and_then(|c| Some((c.key.clone(), c.run.within(Duration::ZERO)?)));
        if let Some((k, answer)) = ended {
            m.counting = None;
            m.last_count = Some(counted(answer, k));
        }
        match &m.last_count {
            Some(Ok((k, n))) if key.is_some() && *k == key => return Ok(*n),
            _ => {}
        }
        m.counting
            .get_or_insert_with(|| {
                let rest = ["images", "--quiet", "--filter", "dangling=true"];
                Counting {
                    key,
                    since_ms: host.clock().now_ms(),
                    run: start(host, client, &rest),
                }
            })
            .clone()
    };
    let answer = run.within(left(until));
    let mut m = memo(host);
    let Some(answer) = answer else {
        let failed = match &m.last_count {
            Some(Ok((_, n))) => return Ok(*n),
            Some(Err(why)) => format!("; the last one failed: {why}"),
            None => String::new(),
        };
        let ran = host.clock().now_ms().saturating_sub(since_ms) / 1000;
        return Err(format!(
            "{} images has not answered yet, running for {ran} s{failed}",
            client.backend.name()
        ));
    };
    if m.counting
        .as_ref()
        .is_some_and(|c| Arc::ptr_eq(&c.run, &run))
    {
        m.counting = None;
    }
    let ended = counted(answer, key);
    m.last_count = Some(ended.clone());
    ended
        .map(|(_, n)| n)
        .map_err(|why| format!("{} images failed: {why}", client.backend.name()))
}

fn images_stamp(graph_root: &str) -> Option<String> {
    let mut stamps: Vec<String> = fs::read_dir(graph_root)
        .ok()?
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().ends_with("-images"))
        .filter_map(|e| {
            let m = fs::metadata(e.path().join("images.json")).ok()?;
            Some(format!(
                "{}:{}.{}:{}",
                e.file_name().to_string_lossy(),
                m.mtime(),
                m.mtime_nsec(),
                m.len()
            ))
        })
        .collect();
    stamps.sort();
    (!stamps.is_empty()).then(|| stamps.join(","))
}

/// What moves when the store's images do, from stats alone: the image indexes, else the root's
/// own mtime; none when the root cannot be stat'ed, and then the count is asked every time.
fn storage_stamp(graph_root: &str) -> Option<String> {
    images_stamp(graph_root).or_else(|| {
        fs::metadata(graph_root)
            .ok()
            .map(|m| format!("root:{}.{}", m.mtime(), m.mtime_nsec()))
    })
}

/// `images.read`: the declared backend's dangling images. Podman's are counted again only when
/// the store's images moved; Docker's root has no such stamp, so its count is asked every time.
pub fn images(host: &dyn Host) -> Result<ImagesSeen, String> {
    let held = host.held();
    let client = client(host)?;
    let backend = Some(client.backend.name().to_string());
    let until = Instant::now() + host.client_wait();
    let root = match graph_root(host, &client, until) {
        Ok(Some(root)) => root,
        // A held world is judged by no row, so it is said rather than the failure.
        Err(why) if held.is_none() => return Err(why),
        _ => {
            return Ok(ImagesSeen {
                held,
                backend,
                ..ImagesSeen::default()
            })
        }
    };
    let stamped = matches!(client.backend, Backend::Podman);
    let key = stamped
        .then(|| storage_stamp(&root).map(|s| format!("{root}:{s}")))
        .flatten();
    let dangling = match dangling(host, &client, key, until) {
        Ok(n) => Some(n),
        Err(why) if held.is_none() => return Err(why),
        Err(_) => None,
    };
    Ok(ImagesSeen {
        held,
        root: Some(root),
        dangling,
        backend,
    })
}

/// `cockpit.read`: the cockpit's state, down to the first thing missing. A server whose identity,
/// sessions, dashboards and change stamp are what they were when it was last found whole is
/// whole without asking tmux again.
pub fn cockpit(host: &dyn Host, ask: &CockpitAsk) -> CockpitSeen {
    let held = host.held();
    let run = host.run_dir().unwrap_or_default();
    if run.join("cockpit.down").exists() {
        return CockpitSeen {
            held,
            stood_down: true,
            ..CockpitSeen::default()
        };
    }
    let Some(server) = host.tmux_server() else {
        return CockpitSeen {
            held,
            ..CockpitSeen::default()
        };
    };
    let moved = fs::metadata(cockpit_hooks::stamp(&run)).map_or_else(
        |_| "absent".to_string(),
        |m| format!("{}.{}", m.mtime(), m.mtime_nsec()),
    );
    let identity = format!(
        "{server}:{}:{}:{moved}",
        ask.sessions.join(","),
        ask.dashboards.join(",")
    );
    let mut seen = CockpitSeen {
        held,
        server_up: true,
        ..CockpitSeen::default()
    };
    if memo(host).cockpit_whole.replace(String::new()).as_ref() == Some(&identity) {
        memo(host).cockpit_whole = Some(identity);
        seen.tags = ask.dashboards.clone();
        return seen;
    }
    let dash = ask.sessions.first().map_or("brain", String::as_str);
    for s in ask.sessions.iter().map(String::as_str).chain(["cockpit"]) {
        if !host.tmux_ok(&["has-session", "-t", &format!("={s}")]) {
            seen.missing_session = Some(s.to_string());
            return seen;
        }
    }
    seen.tags = host
        .tmux(&[
            "list-panes",
            "-t",
            &format!("{dash}:0"),
            "-F",
            "#{@cockpit}",
        ])
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect();
    if ask.dashboards.iter().any(|d| !seen.tags.contains(d)) {
        return seen;
    }
    let hooks = host.tmux(&cockpit_hooks::SHOW);
    seen.missing_hook = cockpit_hooks::missing(&hooks, &run)
        .first()
        .map(|(name, _)| name.to_string());
    if seen.missing_hook.is_none() {
        memo(host).cockpit_whole = Some(identity);
    }
    seen
}

/// `release.read`: where the harness home and `releases/current` resolve to, and whether the home
/// is on `main`.
pub fn release(host: &dyn Host) -> ReleaseSeen {
    let home = host.home().ok().and_then(|h| fs::canonicalize(h).ok());
    let current = host
        .cfg("SPIRA_RELEASES")
        .ok()
        .filter(|r| !r.is_empty())
        .and_then(|r| fs::canonicalize(Path::new(&r).join("current")).ok());
    let on_main = host.home().ok().and_then(|h| host.on_main(&h));
    let text = |p: PathBuf| p.to_string_lossy().into_owned();
    ReleaseSeen {
        held: host.held(),
        home: home.map(text),
        current: current.map(text),
        on_main,
    }
}

/// Whether someone else holds `file`'s lock: taken at once and released when no one does.
fn held_by_another(file: &fs::File) -> bool {
    // SAFETY: flock on a descriptor this function's caller owns.
    let held = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0;
    if !held {
        // SAFETY: as above; releases the lock just taken.
        unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
    }
    held
}

/// `queue-locks.read`: each queue lock someone holds, with the newer mtime of it and its heartbeat.
pub fn locks(host: &dyn Host) -> LocksSeen {
    let queue = PathBuf::from(host.cfg("SPIRA_QUEUE_DIR").unwrap_or_default());
    let mut repos: Vec<String> = fs::read_dir(&queue)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().to_str().map(String::from))
        .collect();
    repos.sort();
    let mut seen = LocksSeen {
        held: host.held(),
        locks: vec![],
    };
    for repo in repos {
        let lock = queue.join(&repo).join("lock");
        let Ok(file) = fs::File::open(&lock) else {
            continue;
        };
        if !held_by_another(&file) {
            continue;
        }
        let mtime = [lock.clone(), queue.join(&repo).join("lock.beat")]
            .iter()
            .filter_map(|p| fs::metadata(p).ok()?.modified().ok())
            .filter_map(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .max();
        seen.locks.push(LockSeen { repo, mtime });
    }
    seen
}

/// The host as the harness has it: systemd over D-Bus, statvfs, the container client, tmux and git by name.
#[derive(Default)]
pub struct Real {
    memo: Mutex<Memo>,
}

fn listing_of(bus: &str) -> Result<Listing, String> {
    let mut conn = Conn::connect(bus)?;
    let mut out = Listing::default();
    let listed = conn.call(SYSTEMD, MANAGER_PATH, MANAGER, "ListUnits", None)?;
    let Some(Val::Arr(units)) = listed.first() else {
        return Err("ListUnits: unexpected reply".into());
    };
    for u in units {
        if let Some(f) = u.fields() {
            if let (Some(name), Some(state)) = (
                f.first().and_then(Val::as_str),
                f.get(3).and_then(Val::as_str),
            ) {
                out.active.insert(name.into(), state.into());
            }
        }
    }
    let listed = conn.call(SYSTEMD, MANAGER_PATH, MANAGER, "ListUnitFiles", None)?;
    let Some(Val::Arr(entries)) = listed.first() else {
        return Err("ListUnitFiles: unexpected reply".into());
    };
    for e in entries {
        if let Some(f) = e.fields() {
            if let (Some(path), Some(state)) = (
                f.first().and_then(Val::as_str),
                f.get(1).and_then(Val::as_str),
            ) {
                let name = path.rsplit('/').next().unwrap_or(path);
                out.files.insert(name.into(), state.into());
            }
        }
    }
    Ok(out)
}

impl Host for Real {
    /// Read from the files each time: this instance outlives a config change.
    fn cfg(&self, key: &str) -> Result<String, String> {
        spira_config::process::with_fresh(|| spira_config::process::cfg(key))?
    }

    fn run_dir(&self) -> Result<PathBuf, String> {
        spira_config::resolve::run_dir_for_process()
    }

    fn home(&self) -> Result<PathBuf, String> {
        spira_config::resolve::locate_home_for_process()
    }

    fn enabled(&self, instance: &str) -> Vec<String> {
        spira_config::process::with_fresh(|| install::bootstrap::manifest_from_env(instance))
            .and_then(|m| m)
            .map(|m| m.enable(instance))
            .unwrap_or_default()
    }

    fn listing(&self) -> Result<Listing, String> {
        listing_of(&bus_path()?)
    }

    fn file_state(&self, unit: &str) -> Result<String, String> {
        let mut conn = Conn::connect(&bus_path()?)?;
        let reply = conn.call(
            SYSTEMD,
            MANAGER_PATH,
            MANAGER,
            "GetUnitFileState",
            Some(unit),
        )?;
        reply
            .first()
            .and_then(Val::as_str)
            .map(str::to_string)
            .ok_or_else(|| format!("GetUnitFileState {unit}: no state in reply"))
    }

    fn activation(&self) -> Result<Option<Activation>, String> {
        let run = self.run_dir()?;
        release::waiting::query(&run.join("release")).map(|w| {
            w.map(|w| Activation {
                sha: w.sha,
                units: w.units,
            })
        })
    }

    fn free_pct(&self, path: &str) -> Option<i64> {
        let c = CString::new(path).ok()?;
        // SAFETY: a zeroed statvfs is a valid out-parameter, and `c` is a NUL-terminated path.
        let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 {
            return None;
        }
        let frsize = s.f_frsize as u128;
        let total = s.f_blocks as u128 * frsize / 1024;
        let avail = s.f_bavail as u128 * frsize / 1024;
        (total > 0).then(|| (avail * 100 / total) as i64)
    }

    fn container_later(
        &self,
        program: &str,
        args: &[&str],
        scrub: &'static [&'static str],
    ) -> Arc<Later> {
        let later = Arc::new(Later::default());
        let said = later.clone();
        let program = program.to_string();
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        // Only `info` is asked again: a cold one can outlast its bound and finds the cache warm.
        let again = args.iter().any(|a| a == "info");
        std::thread::spawn(move || {
            let began = Instant::now();
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            let run = || reconciler::run_cmd_stdout_without(&program, &args, scrub);
            said.say(run().or_else(|e| if again { run() } else { Err(e) }));
            let what = format!("{program} {}", args.join(" "));
            if let Some(slow) = crate::slow(&what, began.elapsed(), crate::SLOW) {
                eprintln!("{slow}"); // loop-safe: no event loop here
            }
        });
        later
    }

    fn client_wait(&self) -> Duration {
        Duration::from_millis(READ_DEADLINE_MS / 2)
    }

    fn clock(&self) -> &dyn Clock {
        &WallClock
    }

    fn slow_after(&self) -> Duration {
        crate::SLOW
    }

    fn metrics(&self) -> MetricsSink {
        spira_otel::metrics::sink_for(
            self.cfg("SPIRA_METRICS_ENDPOINT").ok().as_deref(),
            crate::NAME,
        )
    }

    fn say(&self, line: String) {
        eprintln!("{line}"); // loop-safe: no event loop here
    }

    fn installed(&self, program: &str) -> bool {
        let path = std::env::var("PATH").unwrap_or_default();
        spira_config::deps::which(&path, program).is_some()
    }

    fn tmux_ok(&self, args: &[&str]) -> bool {
        reconciler::run_cmd_ok("tmux", args)
    }

    fn tmux(&self, args: &[&str]) -> String {
        reconciler::run_cmd("tmux", args)
    }

    fn tmux_server(&self) -> Option<String> {
        cockpit_hooks::server_identity()
    }

    fn on_main(&self, path: &Path) -> Option<bool> {
        if let Some(branch) = spira_config::git_refs::head_branch(path) {
            return Some(branch == "main");
        }
        if !path.ancestors().any(|dir| dir.join(".git").exists()) {
            return None;
        }
        let path = path.to_string_lossy();
        reconciler::run_cmd_stdout("git", &["-C", &path, "rev-parse", "--abbrev-ref", "HEAD"])
            .ok()
            .map(|b| b.trim() == "main")
    }

    fn run(&self, program: &str, args: &[&str], scrub: &[&str]) -> Result<(), String> {
        reconciler::run_remedy_step_without(program, args, scrub)
    }

    fn output(&self, program: &str, args: &[&str], scrub: &[&str]) -> Result<String, String> {
        reconciler::run_cmd_stdout_without(program, args, scrub)
    }

    fn offline_images(&self) -> Result<BTreeSet<String>, String> {
        let spec = spira_config::process::spec()?;
        spira_config::check_policy::offline_images_in(Path::new(&spec))
    }

    fn seams(&self) -> Result<reconciler::Seams, String> {
        reconciler::Seams::production()
    }

    fn memo(&self) -> &Mutex<Memo> {
        &self.memo
    }
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::fake::Fake;

    fn listing(active: &[(&str, &str)], files: &[(&str, &str)]) -> Listing {
        let map = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> {
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        };
        Listing {
            active: map(active),
            files: map(files),
        }
    }

    #[test_id(t5yjhcq)]
    #[test]
    fn each_enabled_unit_but_the_schedulers_own_is_read_from_the_listing() {
        let mut host = Fake::default();
        host.enabled = vec![
            "spira-runtime-k.service".into(),
            "a.service".into(),
            "b.timer".into(),
            "dolt-beads.service".into(),
        ];
        host.config.insert("SPIRA_INSTANCE".into(), "k".into());
        host.listing = Ok(listing(
            &[("a.service", "active")],
            &[("a.service", "enabled")],
        ));
        host.file_states.insert("b.timer".into(), "disabled".into());
        host.file_states
            .insert("dolt-beads.service".into(), "enabled".into());
        let seen = units(&host);
        let names: Vec<_> = seen.units.iter().map(|u| u.name.as_str()).collect();
        assert_eq!(names, ["a.service", "b.timer", "dolt-beads.service"]);
        assert_eq!(seen.units[0].active, Ok("active".into()));
        assert_eq!(seen.units[1].enabled, Ok("disabled".into()));
        assert_eq!(
            seen.units[1].active,
            Ok("inactive".into()),
            "an unlisted unit is inactive"
        );
        assert!(seen.units[2].store && !seen.units[0].store);
        assert_eq!(seen.activation, None);
    }

    #[test_id(tdwg99e)]
    #[test]
    fn a_state_systemd_does_not_name_is_unreadable_and_an_unanswered_listing_reads_no_unit() {
        let mut host = Fake::default();
        host.enabled = vec!["a.service".into()];
        host.listing = Ok(listing(
            &[("a.service", "weird")],
            &[("a.service", "enabled")],
        ));
        assert!(units(&host).units[0].active.is_err());
        host.listing = Err("no bus".into());
        let seen = units(&host);
        assert_eq!(seen.unlisted.as_deref(), Some("no bus"));
        assert!(seen.units[0].active.is_err());
    }

    #[test_id(tbrrxy3)]
    #[test]
    fn the_activation_is_read_only_when_a_wanted_daemon_is_activating() {
        let mut host = Fake::default();
        host.enabled = vec!["a.service".into()];
        host.listing = Ok(listing(
            &[("a.service", "activating")],
            &[("a.service", "enabled")],
        ));
        assert_eq!(units(&host).activation, Some(Ok(None)));
    }

    #[test_id(tz2zv7s)]
    #[test]
    fn a_unit_the_operator_suspended_carries_its_reason() {
        let dir = testkit::TempDir::new("source-host-ctrl");
        let ctrl = dir.path().join("ctrl");
        let mut data = spira_ctrl::CtrlData::new();
        spira_ctrl::suspend(
            &mut data,
            "a",
            "operator: maintenance",
            "ops",
            "2026-12-09",
            "ops",
        );
        spira_ctrl::write_atomic(&ctrl, &data).unwrap();
        let mut host = Fake::default();
        host.enabled = vec!["a.service".into()];
        host.config
            .insert("SPIRA_CTRL".into(), ctrl.to_string_lossy().into());
        let seen = units(&host);
        assert_eq!(
            seen.units[0].suspended.as_deref(),
            Some("a: operator: maintenance")
        );
    }

    #[test_id(tm3lcwh)]
    #[test]
    fn the_disk_reads_each_path_once_with_the_stores_and_podmans_beside_the_operators() {
        let mut host = Fake::declaring("podman", "");
        host.config.insert("SPIRA_DOLT_DATA".into(), "dolt".into());
        host.podman_out.insert("info".into(), "graph\n".into());
        host.free.insert("var".into(), 40);
        host.free.insert("dolt".into(), 3);
        let seen = disk(
            &host,
            &DiskAsk {
                paths: vec!["var".into(), "dolt".into()],
            },
        );
        let got: Vec<_> = seen
            .paths
            .iter()
            .map(|p| (p.path.as_str(), p.free_pct, p.configured, p.store))
            .collect();
        assert_eq!(
            got,
            [
                ("var", Some(40), true, false),
                ("dolt", Some(3), true, true),
                ("graph", None, false, false)
            ]
        );
    }

    #[test_id(tv976sn)]
    #[test]
    fn a_failed_info_is_not_reported_as_no_check() {
        let host = Fake::declaring("podman", "");
        let why = images(&host).expect_err("a failed probe is not an absent backend");
        assert!(why.contains("podman info failed: exit 1"), "{why}");
        let seen = disk(&host, &DiskAsk::default());
        assert!(seen.backend_refused.unwrap().contains("podman info"));
    }

    #[test_id(t1e4kw1)]
    #[test]
    fn a_failed_info_is_asked_again_by_the_next_reading() {
        let mut host = Fake::declaring("podman", "");
        assert!(images(&host).is_err());
        host.podman_out.insert("images".into(), String::new());
        host.podman_out.insert("info".into(), "graph".into());
        assert_eq!(images(&host).unwrap().root.as_deref(), Some("graph"));
        images(&host).unwrap();
        assert_eq!(host.podman_asked("info"), 2);
    }

    #[test_id(tmc73m4)]
    #[test]
    fn an_info_still_running_is_not_asked_twice_and_its_answer_is_taken() {
        let mut host = Fake::declaring("podman", "");
        host.info_hangs = true;
        host.podman_out.insert("images".into(), String::new());
        for _ in 0..2 {
            let why = images(&host).unwrap_err();
            assert!(why.contains("has not answered yet"), "{why}");
        }
        assert_eq!(host.podman_asked("info"), 1);
        host.finish_info(Some("graph"));
        assert_eq!(images(&host).unwrap().root.as_deref(), Some("graph"));
        assert_eq!(host.podman_asked("info"), 1);
    }

    #[test_id(tltlhbe)]
    #[test]
    fn a_failure_that_finished_unread_is_not_reported_in_place_of_a_fresh_answer() {
        let mut host = Fake::declaring("podman", "");
        host.info_hangs = true;
        host.podman_out.insert("images".into(), String::new());
        assert!(images(&host).is_err());
        host.finish_info(None);
        let why = images(&host).unwrap_err();
        assert!(why.contains("the last one failed: exit 1"), "{why}");
        host.finish_info(None);
        host.info_hangs = false;
        host.podman_out.insert("info".into(), "graph".into());
        assert_eq!(images(&host).unwrap().root.as_deref(), Some("graph"));
    }

    #[test_id(tlbcj47)]
    #[test]
    fn a_client_that_is_not_installed_is_an_absent_backend_and_is_not_run() {
        let mut host = Fake::declaring("podman", "");
        host.absent = vec!["podman".into()];
        let seen = images(&host).unwrap();
        assert_eq!((seen.root, seen.backend.as_deref()), (None, Some("podman")));
        assert_eq!(disk(&host, &DiskAsk::default()).backend_refused, None);
        assert!(host.client_calls().is_empty());
    }

    #[test_id(tdnknh0)]
    #[test]
    fn a_halted_world_with_a_failed_info_is_still_said_to_be_halted() {
        let dir = testkit::TempDir::new("source-host-halt-info");
        fs::write(dir.path().join("world.halted"), "").unwrap();
        let mut host = Fake::declaring("podman", "");
        host.run = dir.path().to_path_buf();
        host.held_from_run = true;
        assert!(images(&host).unwrap().held.is_some());
    }

    #[test_id(tyhx473)]
    #[test]
    fn dangling_images_are_counted_again_only_when_the_stores_images_moved() {
        let dir = testkit::TempDir::new("source-host-graph");
        let root = dir.path().to_string_lossy().into_owned();
        fs::create_dir_all(dir.path().join("overlay-images")).unwrap();
        fs::write(dir.path().join("overlay-images/images.json"), "[]").unwrap();
        let mut host = Fake::declaring("podman", "");
        host.podman_out.insert("info".into(), root.clone());
        host.podman_out.insert("images".into(), "a\nb\n".into());
        assert_eq!(images(&host).unwrap().dangling, Some(2));
        assert_eq!(images(&host).unwrap().dangling, Some(2));
        assert_eq!(host.podman_asked("images"), 1);
        fs::write(dir.path().join("overlay-images/images.json"), "[1]").unwrap();
        images(&host).unwrap();
        assert_eq!(host.podman_asked("images"), 2);
    }

    #[test_id(tua0afy)]
    #[test]
    fn a_recount_still_running_is_answered_with_the_last_count_and_is_not_asked_twice() {
        let mut host = Fake::declaring("docker", "unix:///run/docker.sock");
        host.docker_out.insert("info".into(), "droot".into());
        host.docker_out.insert("images".into(), "a\nb\n".into());
        assert_eq!(images(&host).unwrap().dangling, Some(2));
        host.images_hang = true;
        assert_eq!(images(&host).unwrap().dangling, Some(2));
        assert_eq!(images(&host).unwrap().dangling, Some(2));
        assert_eq!(host.docker_asked("images"), 2);
        host.finish_images(Some("a\n"));
        assert_eq!(images(&host).unwrap().dangling, Some(1));
    }

    #[test_id(t8bfwej)]
    #[test]
    fn a_count_that_failed_is_not_covered_by_the_one_before_it() {
        let mut host = Fake::declaring("docker", "unix:///run/docker.sock");
        host.docker_out.insert("info".into(), "droot".into());
        host.docker_out.insert("images".into(), "a\n".into());
        assert_eq!(images(&host).unwrap().dangling, Some(1));
        host.images_hang = true;
        assert_eq!(images(&host).unwrap().dangling, Some(1));
        host.finish_images(None);
        assert!(images(&host).is_err());
    }

    #[test_id(t22r8cw)]
    #[test]
    fn a_failed_count_is_named_while_the_next_one_is_still_running() {
        let mut host = Fake::declaring("podman", "");
        host.podman_out.insert("info".into(), "graph".into());
        host.images_hang = true;
        assert!(images(&host).is_err());
        host.finish_images(None);
        let why = images(&host).unwrap_err();
        assert!(why.contains("has not answered yet"), "{why}");
        assert!(why.contains("the last one failed: exit 1"), "{why}");
    }

    #[test_id(tm42xto)]
    #[test]
    fn a_count_that_failed_in_time_is_named_by_a_later_one_that_does_not_answer() {
        let mut host = Fake::declaring("podman", "");
        host.podman_out.insert("info".into(), "graph".into());
        let why = images(&host).expect_err("a failed count is not an answer");
        assert!(why.contains("podman images failed: exit 1"), "{why}");
        host.images_hang = true;
        let why = images(&host).unwrap_err();
        assert!(why.contains("the last one failed: exit 1"), "{why}");
    }

    #[test_id(tf2k7fr)]
    #[test]
    fn a_count_that_never_returns_is_said_with_how_long_it_has_run() {
        let mut host = Fake::declaring("podman", "");
        host.podman_out.insert("info".into(), "graph".into());
        host.images_hang = true;
        assert!(images(&host).is_err());
        host.clock.advance(300_000);
        let why = images(&host).unwrap_err();
        assert!(why.contains("running for 300 s"), "{why}");
        assert_eq!(host.podman_asked("images"), 1);
    }

    #[test_id(tecnkjc)]
    #[test]
    fn a_first_count_still_running_is_taken_by_the_reading_after_it_ends() {
        let mut host = Fake::declaring("podman", "");
        host.podman_out.insert("info".into(), "graph".into());
        host.images_hang = true;
        assert!(images(&host).is_err());
        host.finish_images(Some("a\n"));
        host.images_hang = false;
        host.podman_out.insert("images".into(), "a\n".into());
        assert_eq!(images(&host).unwrap().dangling, Some(1));
    }

    #[test_id(t4tpt3w)]
    #[test]
    fn a_changed_backend_is_asked_for_its_own_root_and_count() {
        let mut host = Fake::declaring("podman", "");
        host.podman_out.insert("info".into(), "proot".into());
        host.podman_out.insert("images".into(), "a\n".into());
        assert_eq!(images(&host).unwrap().dangling, Some(1));
        host.config
            .insert("SPIRA_CONTAINER_BACKEND".into(), "docker".into());
        host.config
            .insert("SPIRA_DOCKER_HOST".into(), "unix:///run/docker.sock".into());
        host.docker_out.insert("info".into(), "droot".into());
        host.docker_out.insert("images".into(), "a\nb\n".into());
        let seen = images(&host).unwrap();
        assert_eq!(
            (seen.root.as_deref(), seen.dangling),
            (Some("droot"), Some(2))
        );
    }

    const ENDPOINT: &str = "unix:///run/docker.sock";

    fn docker_host() -> Fake {
        let mut host = Fake::declaring("docker", ENDPOINT);
        host.docker_out.insert("info".into(), "droot\n".into());
        host.docker_out.insert("images".into(), "a\nb\n".into());
        host
    }

    #[test_id(t9870hz)]
    #[test]
    fn docker_declared_asks_only_docker_at_its_endpoint_for_the_root_and_the_count() {
        let host = docker_host();
        let seen = images(&host).unwrap();
        assert_eq!(
            (seen.root.as_deref(), seen.dangling, seen.backend.as_deref()),
            (Some("droot"), Some(2), Some("docker"))
        );
        assert!(host.with("podman ").is_empty());
        assert!(host
            .with("docker ")
            .iter()
            .all(|c| c.starts_with(&format!("-H {ENDPOINT} "))));
    }

    #[test_id(twrm5km)]
    #[test]
    fn the_count_under_docker_is_asked_again_on_every_read() {
        let mut host = docker_host();
        assert_eq!(images(&host).unwrap().dangling, Some(2));
        host.docker_out.insert("images".into(), "a\n".into());
        assert_eq!(images(&host).unwrap().dangling, Some(1));
        assert_eq!(host.docker_asked("images"), 2);
    }

    #[test_id(t6xa8jk)]
    #[test]
    fn a_docker_that_did_not_answer_never_falls_back_to_podman() {
        let mut host = docker_host();
        host.docker_out.clear();
        host.podman_out.insert("info".into(), "proot".into());
        assert!(images(&host).unwrap_err().contains("docker info"));
        let seen = disk(&host, &DiskAsk::default());
        assert!(seen.paths.is_empty() && seen.backend_refused.is_some());
        assert_eq!(host.podman_asked("info"), 0);
    }

    fn refused_hosts() -> Vec<(Fake, &'static str)> {
        let mut absent = Fake::default();
        absent
            .config
            .insert("SPIRA_DOCKER_HOST".into(), String::new());
        let mut no_seams = Fake::declaring("podman", "");
        no_seams.seams_refused =
            Some("target-reap is not in SPIRA_RELEASE (/r) bin/ or spira/".into());
        vec![
            (Fake::declaring("docker", ""), "SPIRA_DOCKER_HOST"),
            (Fake::declaring("containerd", ""), "SPIRA_CONTAINER_BACKEND"),
            (absent, "SPIRA_CONTAINER_BACKEND"),
            (no_seams, "target-reap is not in SPIRA_RELEASE"),
        ]
    }

    #[test_id(toi7e0w)]
    #[test]
    fn a_refused_declaration_still_measures_the_paths_adds_no_root_and_runs_no_client() {
        for (mut host, named) in refused_hosts() {
            host.config.insert("SPIRA_DOLT_DATA".into(), "dolt".into());
            host.free.insert("var".into(), 40);
            host.free.insert("dolt".into(), 3);
            let ask = DiskAsk {
                paths: vec!["var".into()],
            };
            let seen = disk(&host, &ask);
            let got: Vec<_> = seen
                .paths
                .iter()
                .map(|p| (p.path.as_str(), p.free_pct))
                .collect();
            assert_eq!(got, [("var", Some(40)), ("dolt", Some(3))], "{named}");
            assert!(seen.backend_refused.unwrap().contains(named), "{named}");
            let why = images(&host).unwrap_err();
            assert!(why.contains(named), "{why}");
            assert!(host.client_calls().is_empty(), "{named}");
        }
    }

    #[test_id(tqr7vw0)]
    #[test]
    fn a_cockpit_stood_down_or_without_a_server_says_so_and_asks_no_session() {
        let dir = testkit::TempDir::new("source-host-cockpit");
        let mut host = Fake::default();
        host.run = dir.path().to_path_buf();
        let ask = CockpitAsk {
            sessions: vec!["desk".into()],
            dashboards: vec!["board".into()],
        };
        assert!(!cockpit(&host, &ask).server_up);
        fs::write(dir.path().join("cockpit.down"), "").unwrap();
        assert!(cockpit(&host, &ask).stood_down);
        assert!(host.tmux_asked().is_empty());
    }

    #[test_id(t0umw9x)]
    #[test]
    fn a_whole_cockpit_is_not_asked_about_again_until_something_moves() {
        let dir = testkit::TempDir::new("source-host-cockpit-whole");
        let mut host = Fake::default();
        host.run = dir.path().to_path_buf();
        host.server = Some("srv".into());
        host.sessions = vec!["desk".into(), "cockpit".into()];
        host.panes = "board\nqueue\n".into();
        let all: String = cockpit_hooks::HOOKS
            .iter()
            .map(|(h, _)| format!("{h}[0] {}\n", cockpit_hooks::command(dir.path())))
            .collect();
        host.hooks = all;
        let ask = CockpitAsk {
            sessions: vec!["desk".into()],
            dashboards: vec!["board".into()],
        };
        let whole = cockpit(&host, &ask);
        assert_eq!((whole.missing_session, whole.missing_hook), (None, None));
        let asked = host.tmux_asked().len();
        let again = cockpit(&host, &ask);
        assert_eq!(again.tags, ["board"]);
        assert_eq!(host.tmux_asked().len(), asked, "held, nothing asked");
        let gone = CockpitAsk {
            sessions: vec!["desk".into(), "ops".into()],
            dashboards: vec!["board".into()],
        };
        assert_eq!(
            cockpit(&host, &gone).missing_session.as_deref(),
            Some("ops")
        );
    }

    #[test_id(tnbr778)]
    #[test]
    fn the_release_reading_resolves_the_home_and_the_current_release() {
        let dir = testkit::TempDir::new("source-host-release");
        let r9 = dir.path().join("releases/r9");
        fs::create_dir_all(r9.join("spira")).unwrap();
        std::os::unix::fs::symlink(&r9, dir.path().join("releases/current")).unwrap();
        let mut host = Fake::default();
        host.home = r9.join("spira");
        host.config.insert(
            "SPIRA_RELEASES".into(),
            dir.path().join("releases").to_string_lossy().into(),
        );
        let seen = release(&host);
        let canon = fs::canonicalize(&r9).unwrap();
        assert_eq!(seen.current, Some(canon.to_string_lossy().into_owned()));
        assert!(Path::new(seen.home.as_deref().unwrap()).starts_with(&canon));
        assert_eq!(seen.on_main, None);
    }

    #[test_id(t55wrk2)]
    #[test]
    fn only_a_lock_another_process_holds_is_read_with_the_newer_of_its_mtimes() {
        let dir = testkit::TempDir::new("source-host-locks");
        for repo in ["free", "held"] {
            fs::create_dir_all(dir.path().join(repo)).unwrap();
            fs::write(dir.path().join(repo).join("lock"), "").unwrap();
        }
        let holder = fs::File::open(dir.path().join("held/lock")).unwrap();
        // SAFETY: an exclusive lock on a descriptor this test owns, standing in for another holder.
        assert_eq!(unsafe { libc::flock(holder.as_raw_fd(), libc::LOCK_EX) }, 0);
        let mut host = Fake::default();
        host.config.insert(
            "SPIRA_QUEUE_DIR".into(),
            dir.path().to_string_lossy().into(),
        );
        let seen = locks(&host);
        assert_eq!(seen.locks.len(), 1);
        assert_eq!(seen.locks[0].repo, "held");
        assert!(seen.locks[0].mtime.is_some());
        drop(holder);
        assert!(locks(&host).locks.is_empty());
    }

    #[test_id(t7vys53)]
    #[test]
    fn a_halted_world_is_said_in_every_reading() {
        let dir = testkit::TempDir::new("source-host-halt");
        fs::write(dir.path().join("world.halted"), "").unwrap();
        let mut host = Fake::default();
        host.run = dir.path().to_path_buf();
        host.held_from_run = true;
        assert!(units(&host).held.is_some());
        assert!(locks(&host).held.is_some());
        assert!(release(&host).held.is_some());
    }
}
