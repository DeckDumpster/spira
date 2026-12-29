//! The records and the calls to launchd.

use std::fs::{DirBuilder, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use spira_provider_sdk::process;

/// How long launchd has to answer a call, and a started unit to say it runs.
const ANSWER: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(5);
/// How long a run's end, and what it wrote, are kept for a reader that was not there.
const KEEP: Duration = Duration::from_secs(24 * 3600);
const SWEEP: Duration = Duration::from_secs(3600);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fault {
    /// The same call would be refused again.
    Refused(String),
    Failed(String),
}

impl std::fmt::Display for Fault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (Fault::Refused(why) | Fault::Failed(why)) = self;
        f.write_str(why)
    }
}

pub(crate) fn failed(what: &str, e: impl std::fmt::Display) -> Fault {
    Fault::Failed(format!("{what}: {e}"))
}

/// One command of a unit; one that may fail stops nothing by failing.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cmd {
    pub argv: Vec<String>,
    pub may_fail: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    /// Up as soon as it runs.
    #[default]
    Simple,
    /// Up once it says so.
    Notify,
    /// Runs to its end, and is not up before.
    Oneshot,
}

impl Kind {
    pub fn word(self) -> &'static str {
        match self {
            Kind::Simple => "simple",
            Kind::Notify => "notify",
            Kind::Oneshot => "oneshot",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Restart {
    #[default]
    No,
    OnFailure,
    Always,
}

/// When a timer starts its unit.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Timer {
    pub unit: String,
    pub calendars: Vec<String>,
    pub boot_ms: Option<u64>,
    pub start_ms: Option<u64>,
    pub every_ms: Option<u64>,
    /// An elapse the host slept or was off through is made up for.
    pub persistent: bool,
    pub random_ms: u64,
}

/// What a unit runs and what holds it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Spec {
    pub name: String,
    pub argv: Vec<String>,
    pub env: Vec<(String, String)>,
    pub cwd: Option<PathBuf>,
    /// 0 to 20.
    pub nice: i32,
    /// Its disk use gives way to everything else's.
    pub background_io: bool,
    pub runtime_max_ms: Option<u64>,
    /// Up until asked to end, once its command has ended well: what that left running stays.
    pub remain: bool,
    /// How long what it started has to end once asked, before it is killed.
    pub stop_ms: u64,
    /// Each runs once the command has ended, however it ended.
    pub stop_post: Vec<Vec<String>>,
    /// Both streams go to the end of this file, in place of the unit's own.
    pub output_append: Option<PathBuf>,
    /// The reader of its end is owed the tails of its output.
    pub capture: bool,
    pub invocation: String,

    /// It stands in a unit file, so what became of it is kept.
    pub installed: bool,
    pub kind: Kind,
    pub pre: Vec<Cmd>,
    /// What a oneshot runs after `argv`.
    pub more: Vec<Cmd>,
    pub post: Vec<Cmd>,
    pub stop: Vec<Cmd>,
    /// Read anew at each run; a leading `-` lets one be missing.
    pub env_files: Vec<String>,
    /// Where stderr goes when not where stdout does.
    pub error_append: Option<PathBuf>,
    pub restart: Restart,
    pub restart_ms: u64,
    /// More than `limit_burst` starts within this and it is left down; 0 for no limit.
    pub limit_ms: u64,
    pub limit_burst: usize,
    pub start_ms: Option<u64>,
    pub watchdog_ms: Option<u64>,
    /// Only the main process is asked to end; the rest are killed once it has.
    pub main_first: bool,
    pub runtime_dirs: Vec<(PathBuf, u32)>,
    /// Paths that must exist, or with a leading `!` must not.
    pub only_if: Vec<String>,
    pub timer: Option<Timer>,
    /// The folder of unit files a timer finds its unit in.
    pub units: Option<PathBuf>,
}

/// A process, named so that a reused pid is not taken for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Proc {
    pub pid: u32,
    pub start: u64,
}

impl Proc {
    pub fn of(pid: u32) -> Option<Proc> {
        let start = process::info(pid)?.start;
        Some(Proc { pid, start })
    }

    pub fn running(&self) -> bool {
        process::info(self.pid).is_some_and(|i| !i.ended && i.start == self.start)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum How {
    Code(i32),
    Signal(i32),
    /// It ran past its bound.
    TimedOut(i32),
    /// Its supervisor was killed, or the host went down.
    Unknown,
}

/// A unit that runs. Its file goes when it ends.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub name: String,
    pub invocation: String,
    pub started_ms: u64,
    pub supervisor: Proc,
    /// Coalitions are numbered anew at every boot, so this one means nothing in another.
    pub boot: String,
    pub coalition: u64,
    pub main: Option<Proc>,
    pub phase: Phase,
    /// When it entered `phase`.
    pub since_ms: u64,
    pub installed: bool,
    pub restarts: u32,
    /// When a timer next elapses, and last did.
    pub next_ms: Option<u64>,
    pub last_ms: Option<u64>,
    /// It holds a command somebody else started, who is `supervisor` and `main` both, with what
    /// descends from it, and lasts as long as the command. `coalition` is then nobody's.
    #[serde(default)]
    pub scope: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Phase {
    Starting,
    Up,
    Stopping,
    /// Between a run that ended and the next.
    Waiting,
}

impl Record {
    /// The processes the unit started that still run, its supervisor left out.
    pub fn members(&self) -> Vec<u32> {
        if process::boot_id().as_ref() != Some(&self.boot) {
            return Vec::new();
        }
        if self.scope {
            return match self.supervisor.running() {
                true => descent(self.supervisor.pid),
                false => Vec::new(),
            };
        }
        members(self.coalition, self.supervisor.pid)
    }
}

/// `root` and all that descends from it.
fn descent(root: u32) -> Vec<u32> {
    let living = |pid| process::info(pid).filter(|i| !i.ended);
    let parents: Vec<(u32, u32)> = process::all()
        .into_iter()
        .filter_map(|p| Some((p, living(p)?.parent)))
        .collect();
    let mut out = vec![root];
    let mut at = 0;
    while let Some(&parent) = out.get(at) {
        let children = parents.iter().filter(|(p, of)| *of == parent && *p != root);
        out.extend(children.map(|(p, _)| *p));
        at += 1;
    }
    out
}

/// How one run ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct End {
    pub name: String,
    pub invocation: String,
    pub started_ms: u64,
    pub at_ms: u64,
    pub how: How,
    /// The last of each stream, for a run whose reader is owed it.
    pub output: Option<(Vec<u8>, Vec<u8>)>,
    /// It ended too often too soon, and is left down.
    #[serde(default)]
    pub given_up: bool,
}

impl End {
    /// systemd's `Result`.
    pub fn result(&self) -> &'static str {
        match self.how {
            _ if self.given_up => "start-limit-hit",
            how if !crate::supervise::failure(how) => "success",
            How::Code(_) => "exit-code",
            How::Signal(_) => "signal",
            How::TimedOut(_) => "timeout",
            How::Unknown => "resources",
        }
    }
}

pub(crate) fn members(coalition: u64, but: u32) -> Vec<u32> {
    let mut all = process::all();
    all.retain(|p| {
        *p != but
            && process::coalition(*p) == Some(coalition)
            && process::info(*p).is_some_and(|i| !i.ended)
    });
    all
}

pub fn now_ms() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |d| d.as_millis() as u64)
}

/// Where units and their records are kept.
#[derive(Clone, Debug)]
pub struct Store {
    root: PathBuf,
}

impl Store {
    pub fn at(root: PathBuf) -> Store {
        Store { root }
    }

    /// The one every program of this user shares.
    pub fn shared() -> Result<Store, Fault> {
        let home = std::env::var_os("HOME")
            .filter(|h| !h.is_empty())
            .ok_or_else(|| Fault::Refused("HOME is not set, so no unit can be found".into()))?;
        let root = Path::new(&home).join("Library/Application Support/spira/units");
        Ok(Store::at(root))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn records(&self) -> PathBuf {
        self.root.join("live")
    }

    fn ends(&self) -> PathBuf {
        self.root.join("ended")
    }

    fn end_file(&self, invocation: &str) -> PathBuf {
        self.ends().join(json_name(invocation))
    }

    fn record_file(&self, name: &str) -> PathBuf {
        self.records().join(json_name(&file_name(name)))
    }

    pub(crate) fn job(&self, name: &str) -> PathBuf {
        self.root.join("jobs").join(file_name(name))
    }

    pub(crate) fn spec_file(&self, name: &str) -> PathBuf {
        self.job(name).join("spec.json")
    }

    pub fn output(&self, name: &str) -> (PathBuf, PathBuf) {
        let job = self.job(name);
        (job.join("stdout"), job.join("stderr"))
    }

    pub fn prepare(&self) -> Result<(), Fault> {
        for d in [
            self.records(),
            self.ends(),
            self.root.join("jobs"),
            self.root.join("locks"),
            self.root.join("last"),
            self.root.join("stamps"),
            self.root.join("say"),
        ] {
            let made = DirBuilder::new().recursive(true).mode(0o700).create(&d);
            made.map_err(|e| failed(&d.display().to_string(), e))?;
        }
        Ok(())
    }

    /// Held by a unit's supervisor from its start until launchd has let the job go.
    pub(crate) fn lock(&self, name: &str, within: Duration) -> Result<File, Fault> {
        lock_file(&self.root.join("locks").join(file_name(name)), within)
    }

    pub(crate) fn write(&self, r: &Record) -> Result<(), Fault> {
        let to = self.record_file(&r.name);
        let whole = serde_json::to_vec(r).map_err(|e| failed(&r.name, e))?;
        replace(&to, &whole).map_err(|e| failed(&to.display().to_string(), e))
    }

    fn last_file(&self, name: &str) -> PathBuf {
        self.root.join("last").join(json_name(&file_name(name)))
    }

    /// How an installed unit that is down last ended.
    pub fn last(&self, name: &str) -> Result<Option<End>, Fault> {
        read_json(&self.last_file(name))
    }

    pub fn forget_last(&self, name: &str) {
        let _ = std::fs::remove_file(self.last_file(name));
    }

    pub(crate) fn stamp_file(&self, name: &str) -> PathBuf {
        self.root.join("stamps").join(file_name(name))
    }

    /// Says once how `r` ended, then that it no longer runs. Its lock is held.
    pub(crate) fn finish(
        &self,
        r: &Record,
        how: How,
        output: Option<(Vec<u8>, Vec<u8>)>,
        given_up: bool,
    ) -> Result<(), Fault> {
        self.tell_end(r, how, output, given_up)?;
        // It holds the environment, which may hold secrets, and a unit that has ended needs none.
        let _ = std::fs::remove_file(self.spec_file(&r.name));
        self.gone(&r.name)
    }

    fn gone(&self, name: &str) -> Result<(), Fault> {
        let f = self.record_file(name);
        match std::fs::remove_file(&f) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => {
                Err(failed(&f.display().to_string(), e))
            }
            _ => Ok(()),
        }
    }

    pub(crate) fn tell_end(
        &self,
        r: &Record,
        how: How,
        output: Option<(Vec<u8>, Vec<u8>)>,
        given_up: bool,
    ) -> Result<(), Fault> {
        let end = End {
            name: r.name.clone(),
            invocation: r.invocation.clone(),
            started_ms: r.started_ms,
            at_ms: now_ms(),
            how,
            output,
            given_up,
        };
        if r.installed {
            let whole = serde_json::to_vec(&end).map_err(|e| failed(&r.name, e))?;
            replace(&self.last_file(&r.name), &whole).map_err(|e| failed(&r.name, e))?;
        }
        let to = self.end_file(&r.invocation);
        if !to.exists() {
            let whole = serde_json::to_vec(&end).map_err(|e| failed(&r.name, e))?;
            replace(&to, &whole).map_err(|e| failed(&to.display().to_string(), e))?;
        }
        Ok(())
    }

    /// Ends for a supervisor that was killed what it could not. The unit's lock is held.
    pub(crate) fn settle(&self, name: &str) -> Result<(), Fault> {
        let Some(r) = read_json::<Record>(&self.record_file(name))? else {
            return Ok(());
        };
        if r.supervisor.running() {
            return Ok(());
        }
        if r.scope {
            return self.gone(name);
        }
        // launchd starts a job anew in the coalition of the run that was killed, so the new
        // supervisor is among that run's processes.
        let left = r.members();
        for pid in left.into_iter().filter(|p| !self.supervises(*p, name)) {
            signal(pid, libc::SIGKILL);
        }
        // launchd is about to start anew one that is to be kept up, by the same spec.
        if self.spec(name).is_ok_and(|s| s.restart != Restart::No) {
            self.tell_end(&r, How::Unknown, None, false)?;
            return self.gone(name);
        }
        self.finish(&r, How::Unknown, None, false)
    }

    /// Whether `pid` is a `unit-supervise` of `name`: its arguments are this store and the unit.
    fn supervises(&self, pid: u32, name: &str) -> bool {
        let line = process::cmdline(pid).unwrap_or_default();
        let mut args = line.split(|b| *b == 0).skip(1);
        pid == std::process::id()
            || (args.next() == Some(self.root.as_os_str().as_encoded_bytes())
                && args.next() == Some(name.as_bytes()))
    }

    /// The unit's record while it runs.
    pub fn live(&self, name: &str) -> Result<Option<Record>, Fault> {
        self.living(&self.record_file(name))
    }

    fn living(&self, f: &Path) -> Result<Option<Record>, Fault> {
        let Some(r) = read_json::<Record>(f)? else {
            return Ok(None);
        };
        if r.supervisor.running() {
            // Its end is told a moment before its record goes.
            let ended = self.end_file(&r.invocation).exists();
            return Ok((!ended).then_some(r));
        }
        // Whoever holds the lock is starting it anew, and settles this run first.
        if let Ok(_held) = self.lock(&r.name, Duration::ZERO) {
            self.settle(&r.name)?;
            // launchd keeps a job whose program was killed; only one to be kept up is wanted.
            if !r.scope && self.spec(&r.name).is_err() {
                self.bootout(&r.name);
            }
        }
        Ok(None)
    }

    /// Every unit that runs, by name.
    pub fn all(&self) -> Result<Vec<Record>, Fault> {
        let mut out = Vec::new();
        for f in json_files(&self.records())? {
            out.extend(self.living(&f)?);
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    /// The invocations whose ends are still kept, in the order they started.
    pub fn ended(&self) -> Result<Vec<String>, Fault> {
        let files = json_files(&self.ends())?;
        let mut out: Vec<String> = files
            .iter()
            .filter_map(|f| Some(f.file_stem()?.to_str()?.to_string()))
            .collect();
        out.sort();
        Ok(out)
    }

    pub fn end(&self, invocation: &str) -> Result<Option<End>, Fault> {
        read_json(&self.end_file(invocation))
    }

    /// The live unit `pid` runs in, a scope inside it left out.
    pub fn unit_of(&self, pid: u32) -> Option<String> {
        let coalition = process::coalition(pid)?;
        let all = self.all().ok()?;
        let mine = |r: &Record| !r.scope && r.coalition == coalition;
        all.into_iter().find(mine).map(|r| r.name)
    }

    /// The spec of a unit that has not ended.
    pub fn spec(&self, name: &str) -> Result<Spec, Fault> {
        let f = self.spec_file(name);
        let whole = std::fs::read(&f).map_err(|e| failed(&f.display().to_string(), e))?;
        serde_json::from_slice(&whole).map_err(|e| failed(&f.display().to_string(), e))
    }

    /// Has launchd start `spec` under `supervisor`; returns its invocation once it runs or has run.
    pub fn start(&self, mut spec: Spec, supervisor: &Path) -> Result<String, Fault> {
        if spec.argv.is_empty() && spec.timer.is_none() {
            return Err(Fault::Refused(format!("{} has an empty argv", spec.name)));
        }
        if !supervisor.is_file() {
            let at = supervisor.display();
            return Err(Fault::Refused(format!("no unit supervisor at {at}")));
        }
        self.prepare()?;
        self.sweep();
        let running = || Fault::Refused(format!("{} is already running", spec.name));
        if self.live(&spec.name)?.is_some() {
            return Err(running());
        }
        let lock = self.lock(&spec.name, ANSWER)?;
        self.settle(&spec.name)?;
        if self.live(&spec.name)?.is_some() {
            return Err(running());
        }
        self.forget_last(&spec.name);
        spec.invocation = invocation().map_err(|e| failed("an invocation id", e))?;
        let job = self.job(&spec.name);
        let at = |e| failed(&job.display().to_string(), e);
        match std::fs::remove_dir_all(&job) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(at(e)),
            _ => {}
        }
        DirBuilder::new().mode(0o700).create(&job).map_err(at)?;
        let whole = serde_json::to_vec(&spec).map_err(|e| failed(&spec.name, e))?;
        replace(&self.spec_file(&spec.name), &whole).map_err(at)?;
        self.bootstrap(&spec, supervisor)?;
        // The supervisor takes the lock before it says anything.
        drop(lock);
        let until = Instant::now() + ANSWER;
        while Instant::now() < until {
            let runs = self.live(&spec.name)?;
            // What comes before the command may take as long as it likes; the command may not.
            let begun =
                |r: &Record| r.main.is_some() || r.phase != Phase::Starting || !spec.pre.is_empty();
            if runs.is_some_and(|r| r.invocation == spec.invocation && begun(&r))
                || self.end_file(&spec.invocation).exists()
            {
                return Ok(spec.invocation);
            }
            std::thread::sleep(POLL);
        }
        let log = std::fs::read_to_string(job.join("supervisor.log")).unwrap_or_default();
        self.bootout(&spec.name);
        let _ = std::fs::remove_file(self.spec_file(&spec.name));
        Err(Fault::Failed(format!(
            "launchd took {} and it said nothing within {ANSWER:?}: {}",
            spec.name,
            log.trim()
        )))
    }

    /// Holds this process, and the command that takes its place, as the scope `name`.
    pub fn enter_scope(&self, name: &str) -> Result<(), Fault> {
        self.prepare()?;
        let _lock = self.lock(name, ANSWER)?;
        self.settle(name)?;
        if self.live(name)?.is_some() {
            return Err(Fault::Refused(format!("{name} is already running")));
        }
        let me = Proc::of(std::process::id());
        let me = me.ok_or_else(|| failed(name, "this process is not listed"))?;
        self.write(&Record {
            name: name.into(),
            invocation: invocation().map_err(|e| failed("an invocation id", e))?,
            started_ms: now_ms(),
            supervisor: me,
            boot: process::boot_id().ok_or_else(|| failed(name, "this boot has no id"))?,
            coalition: 0,
            main: Some(me),
            phase: Phase::Up,
            since_ms: now_ms(),
            installed: false,
            restarts: 0,
            next_ms: None,
            last_ms: None,
            scope: true,
        })
    }

    /// Lets go of a scope whose command could not be run.
    pub fn leave_scope(&self, name: &str) {
        let _ = self.gone(name);
    }

    /// A desktop session's own domain, or the user's where nobody is logged in at the screen.
    fn bootstrap(&self, spec: &Spec, supervisor: &Path) -> Result<(), Fault> {
        let mut said = Vec::new();
        for domain in domains() {
            let plist = self.job(&spec.name).join("job.plist");
            let text = self.plist(spec, supervisor, &domain);
            std::fs::write(&plist, text).map_err(|e| failed(&plist.display().to_string(), e))?;
            // A job whose supervisor was killed is still loaded.
            let _ = launchctl(&["bootout", &format!("{domain}/{}", spec.name)]);
            match launchctl(&["bootstrap", &domain, &plist.to_string_lossy()]) {
                Ok(()) => return Ok(()),
                Err(e) => said.push(format!("{domain}: {e}")),
            }
        }
        let why = said.join("; ");
        Err(Fault::Failed(format!(
            "launchd would not take {}: {why}",
            spec.name
        )))
    }

    fn bootout(&self, name: &str) {
        for domain in domains() {
            let _ = launchctl(&["bootout", &format!("{domain}/{name}")]);
        }
    }

    fn plist(&self, spec: &Spec, supervisor: &Path, domain: &str) -> String {
        let log = self.job(&spec.name).join("supervisor.log");
        let string = |s: &str| format!("<string>{}</string>", xml(s));
        let args = [
            supervisor.to_string_lossy(),
            self.root.to_string_lossy(),
            spec.name.as_str().into(),
            domain.into(),
        ];
        let args: String = args.iter().map(|a| string(a)).collect();
        // launchd gives a job its user's home, which need not be the one this unit was read from.
        let env: String = ["HOME", "XDG_CONFIG_HOME"]
            .iter()
            .filter_map(|k| Some((k, std::env::var(k).ok()?)))
            .map(|(k, v)| format!("<key>{k}</key>{}", string(&v)))
            .collect();
        let patience = spec.stop_ms / 1000 + 30;
        // A supervisor that ends well has ended its unit too; one that was killed has not.
        let kept = match spec.restart {
            Restart::No => "",
            _ => "<key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>\n",
        };
        format!(
            concat!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
                "<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" ",
                "\"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n",
                "<plist version=\"1.0\"><dict>\n",
                "<key>Label</key>{label}\n",
                "<key>ProgramArguments</key><array>{args}</array>\n",
                "<key>EnvironmentVariables</key><dict>{env}</dict>\n",
                "<key>RunAtLoad</key><true/>\n",
                "<key>LimitLoadToSessionType</key>",
                "<array><string>Aqua</string><string>Background</string></array>\n",
                "<key>ProcessType</key><string>Interactive</string>\n",
                "<key>ExitTimeOut</key><integer>{patience}</integer>\n",
                "<key>StandardErrorPath</key>{log}\n{kept}",
                "</dict></plist>\n"
            ),
            label = string(&spec.name),
            args = args,
            env = env,
            patience = patience,
            kept = kept,
            log = string(&log.to_string_lossy()),
        )
    }

    /// Asks a unit to end; it has once it is no longer live. One that does not run is left so.
    pub fn stop(&self, name: &str) -> Result<(), Fault> {
        if let Some(r) = self.live(name)? {
            let asked = match r.scope {
                true => r.members(),
                false => vec![r.supervisor.pid],
            };
            for pid in asked {
                signal(pid, libc::SIGTERM);
            }
        } else if std::fs::remove_file(self.spec_file(name)).is_ok() {
            // Its supervisor was killed, and launchd is about to start another.
            self.bootout(name);
        }
        Ok(())
    }

    /// Removes what no reader will still ask for: old ends, and the files of units long ended.
    fn sweep(&self) {
        let old = |p: &Path, than: Duration| {
            let changed = std::fs::metadata(p).and_then(|m| m.modified());
            changed.is_ok_and(|at| at.elapsed().is_ok_and(|e| e > than))
        };
        let mark = self.root.join("swept");
        if mark.exists() && !old(&mark, SWEEP) {
            return;
        }
        let _ = std::fs::write(&mark, "");
        for f in json_files(&self.ends()).unwrap_or_default() {
            if old(&f, KEEP) {
                let _ = std::fs::remove_file(f);
            }
        }
        let locks = std::fs::read_dir(self.root.join("locks"));
        for f in locks.into_iter().flatten().flatten() {
            let name = f.file_name();
            let job = self.root.join("jobs").join(&name);
            if !old(&f.path(), KEEP) || (job.exists() && !old(&job, KEEP)) {
                continue;
            }
            // A unit's lock is held for as long as it runs.
            if let Ok(_held) = lock_file(&f.path(), Duration::ZERO) {
                if !self
                    .records()
                    .join(json_name(&name.to_string_lossy()))
                    .exists()
                {
                    let _ = std::fs::remove_dir_all(job);
                    let _ = std::fs::remove_file(f.path());
                }
            }
        }
    }

    /// The last `most` bytes of what a unit wrote to each stream.
    pub fn tails(&self, name: &str, most: u64) -> (Vec<u8>, Vec<u8>) {
        let (out, err) = self.output(name);
        (tail(&out, most), tail(&err, most))
    }
}

/// The supervisor beside the running program, as in a release, or the release's own.
pub fn supervisor() -> Result<PathBuf, Fault> {
    const NAME: &str = "unit-supervise";
    let beside = std::env::current_exe().ok().and_then(|e| {
        let real = e.canonicalize().ok()?;
        Some(real.parent()?.join(NAME))
    });
    let released = std::env::var_os(spira_provider_sdk::env_names::RELEASE)
        .map(|r| Path::new(&r).join("bin").join(NAME));
    let looked: Vec<PathBuf> = beside.into_iter().chain(released).collect();
    let found = looked.iter().find(|p| p.is_file()).cloned();
    found.ok_or_else(|| Fault::Refused(format!("no {NAME} at any of {looked:?}")))
}

pub(crate) fn signal(pid: u32, sig: libc::c_int) {
    if let Ok(pid) = libc::pid_t::try_from(pid) {
        // SAFETY: kill takes two integers and touches no memory of ours.
        unsafe { libc::kill(pid, sig) };
    }
}

fn lock_file(path: &Path, within: Duration) -> Result<File, Fault> {
    let at = |e| failed(&path.display().to_string(), e);
    let until = Instant::now() + within;
    loop {
        let opened = OpenOptions::new().create(true).append(true).open(path);
        let f = opened.map_err(at)?;
        // SAFETY: flock on a descriptor this function owns.
        if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            // A sweep may have removed the file between the two calls.
            let held = f.metadata().map_err(at)?.ino();
            if std::fs::metadata(path).is_ok_and(|m| m.ino() == held) {
                return Ok(f);
            }
        } else if Instant::now() >= until {
            let at = path.display();
            return Err(Fault::Failed(format!("{at} is held by another start")));
        } else {
            std::thread::sleep(POLL);
        }
    }
}

fn read_json<T: serde::de::DeserializeOwned>(f: &Path) -> Result<Option<T>, Fault> {
    match std::fs::read(f) {
        Ok(whole) => serde_json::from_slice(&whole)
            .map(Some)
            .map_err(|e| failed(&f.display().to_string(), e)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(failed(&f.display().to_string(), e)),
    }
}

fn json_files(dir: &Path) -> Result<Vec<PathBuf>, Fault> {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(failed(&dir.display().to_string(), e)),
    };
    let paths = entries.flatten().map(|e| e.path());
    Ok(paths
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect())
}

fn json_name(stem: &str) -> String {
    format!("{stem}.json")
}

pub(crate) fn replace(to: &Path, whole: &[u8]) -> io::Result<()> {
    let tmp = to.with_extension(format!("tmp.{}", std::process::id()));
    let mut f = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)?;
    f.write_all(whole)?;
    std::fs::rename(&tmp, to)
}

fn tail(p: &Path, most: u64) -> Vec<u8> {
    let mut out = Vec::new();
    if let Ok(mut f) = File::open(p) {
        let len = f.metadata().map_or(0, |m| m.len());
        let _ = f.seek(SeekFrom::Start(len.saturating_sub(most)));
        let _ = f.take(most).read_to_end(&mut out);
    }
    out
}

/// 32 hex digits that sort by when they were made.
pub(crate) fn invocation() -> io::Result<String> {
    let mut b = [0u8; 10];
    File::open(spira_provider_sdk::paths::DEV_URANDOM)?.read_exact(&mut b)?;
    let random: String = b.iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!("{:012x}{random}", now_ms()))
}

/// A unit's name as a file's: the longest a unit may have leaves no room for an extension.
fn file_name(name: &str) -> String {
    const MOST: usize = 200;
    let plain = name.replace('/', "_2f");
    if plain.len() <= MOST {
        return plain;
    }
    let mut cut = MOST - 17;
    while !plain.is_char_boundary(cut) {
        cut -= 1;
    }
    let hash = plain.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    });
    format!("{}~{hash:016x}", &plain[..cut])
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn domains() -> [String; 2] {
    // SAFETY: getuid has no preconditions.
    let uid = unsafe { libc::getuid() };
    [format!("gui/{uid}"), format!("user/{uid}")]
}

pub(crate) fn launchctl(args: &[&str]) -> Result<(), String> {
    let mut child = Command::new(spira_provider_sdk::paths::BIN_LAUNCHCTL)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("launchctl: {e}"))?;
    let until = Instant::now() + ANSWER;
    loop {
        match child.try_wait().map_err(|e| format!("launchctl: {e}"))? {
            Some(s) if s.success() => return Ok(()),
            Some(s) => {
                let mut said = String::new();
                if let Some(mut err) = child.stderr.take() {
                    let _ = err.read_to_string(&mut said);
                }
                return Err(format!("{s}: {}", said.lines().next().unwrap_or("").trim()));
            }
            None if Instant::now() >= until => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("launchctl {} took over {ANSWER:?}", args[0]));
            }
            None => std::thread::sleep(POLL),
        }
    }
}

/// Hears of every unit that starts, changes or ends.
pub struct Watch {
    queue: OwnedFd,
    _dirs: [File; 2],
}

impl Watch {
    pub fn open(store: &Store) -> Result<Watch, Fault> {
        store.prepare()?;
        let at = |e: io::Error| failed("watching the unit records", e);
        let open = |d: PathBuf| File::open(d).map_err(at);
        let dirs = [open(store.records())?, open(store.ends())?];
        // SAFETY: a new descriptor, owned from here on.
        let queue = unsafe { libc::kqueue() };
        if queue < 0 {
            return Err(at(io::Error::last_os_error()));
        }
        // SAFETY: kqueue has just returned it; the flag is set on a descriptor this frame owns.
        let queue = unsafe {
            libc::fcntl(queue, libc::F_SETFD, libc::FD_CLOEXEC);
            OwnedFd::from_raw_fd(queue)
        };
        let w = Watch { queue, _dirs: dirs };
        for d in &w._dirs {
            w.add(d.as_raw_fd() as usize, libc::EVFILT_VNODE, libc::NOTE_WRITE)
                .map_err(at)?;
        }
        Ok(w)
    }

    /// Also hears of the death of `p`, a supervisor, which writes nothing when it is killed;
    /// false when it is dead already.
    pub fn follow(&self, p: Proc) -> bool {
        self.add(p.pid as usize, libc::EVFILT_PROC, libc::NOTE_EXIT)
            .is_ok()
    }

    /// Readable while there is news [`Watch::clear`] has not taken. To wait on, never to read.
    pub fn fd(&self) -> io::Result<OwnedFd> {
        self.queue.try_clone()
    }

    fn add(&self, ident: usize, filter: i16, what: u32) -> io::Result<()> {
        let change = libc::kevent {
            ident,
            filter,
            flags: libc::EV_ADD | libc::EV_CLEAR,
            fflags: what,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        let q = self.queue.as_raw_fd();
        // SAFETY: one change read, no room given for events.
        let rc = unsafe { libc::kevent(q, &change, 1, std::ptr::null_mut(), 0, std::ptr::null()) };
        match rc {
            0 => Ok(()),
            _ => Err(io::Error::last_os_error()),
        }
    }

    /// Takes the news there is, without waiting; whether there was any.
    pub fn clear(&self) -> io::Result<bool> {
        const ROOM: usize = 32;
        // SAFETY: plain data, valid zeroed.
        let mut got: [libc::kevent; ROOM] = unsafe { std::mem::zeroed() };
        let now = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        let mut any = false;
        loop {
            let q = self.queue.as_raw_fd();
            let (none, room) = (std::ptr::null(), ROOM as libc::c_int);
            // SAFETY: the pointer and count are those of `got`, and no changes are given.
            let n = unsafe { libc::kevent(q, none, 0, got.as_mut_ptr(), room, &now) };
            match n {
                0 => return Ok(any),
                1.. => any = true,
                _ => {
                    let e = io::Error::last_os_error();
                    if e.kind() != io::ErrorKind::Interrupted {
                        return Err(e);
                    }
                }
            }
        }
    }
}
