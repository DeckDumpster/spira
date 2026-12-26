//! The units that stand in files: the same folder and the same files systemd reads on Linux.

use std::collections::BTreeSet;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::mac::*;
use crate::supervise::failure;
use crate::unit_file::{Place, UnitFile};

const POLL: Duration = Duration::from_millis(10);
/// What a start or a stop may take past the unit's own bound.
const MARGIN: Duration = Duration::from_secs(30);
const AGENT: &str = "spira-units";

/// `ActiveState`, as systemd words it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Activating,
    Active,
    Deactivating,
    Inactive,
    Failed,
}

impl State {
    pub fn word(self) -> &'static str {
        match self {
            State::Activating => "activating",
            State::Active => "active",
            State::Deactivating => "deactivating",
            State::Inactive => "inactive",
            State::Failed => "failed",
        }
    }
}

pub struct Installed {
    pub store: Store,
    dir: PathBuf,
    place: Place,
    supervisor: Option<PathBuf>,
    /// The folder launchd reads at login.
    agents: Option<PathBuf>,
}

impl Installed {
    /// The one every program of this user shares.
    pub fn shared() -> Result<Installed, Fault> {
        let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
        let config = std::env::var_os("XDG_CONFIG_HOME").filter(|c| !c.is_empty());
        let config = config.map_or_else(|| home.join(".config"), PathBuf::from);
        let store = Store::shared()?;
        let mut units = Installed::at(store, config.join("systemd/user"), None)?;
        units.agents = Some(home.join("Library/LaunchAgents"));
        Ok(units)
    }

    /// The units of `dir`, kept in `store`, run by `supervisor` or else the one released with
    /// this program.
    pub fn at(store: Store, dir: PathBuf, supervisor: Option<PathBuf>) -> Result<Installed, Fault> {
        let home = std::env::var_os("HOME").filter(|h| !h.is_empty());
        let home = PathBuf::from(home.ok_or_else(|| Fault::Refused("HOME is not set".into()))?);
        // SAFETY: takes nothing and cannot fail.
        let runtime = spira_provider_sdk::host::runtime_dir(unsafe { libc::getuid() });
        Ok(Installed {
            store,
            dir,
            place: Place { home, runtime },
            supervisor,
            agents: None,
        })
    }

    pub fn read(&self, name: &str) -> Result<Option<UnitFile>, Fault> {
        UnitFile::read(&self.dir, name, &self.place)
    }

    fn known(&self, name: &str) -> Result<UnitFile, Fault> {
        let unit = self.read(name)?;
        unit.ok_or_else(|| Fault::Refused(format!("Unit {name} not found.")))
    }

    /// The names of the unit files there are, templates included.
    pub fn files(&self) -> Vec<String> {
        let entries = std::fs::read_dir(&self.dir).into_iter().flatten().flatten();
        let mut out: Vec<String> = entries
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| n.ends_with(".service") || n.ends_with(".timer"))
            .collect();
        out.sort();
        out
    }

    /// Every unit there is something to say of: installed, enabled, running or lately ended.
    pub fn names(&self) -> Result<Vec<String>, Fault> {
        let mut out: BTreeSet<String> = self.files().into_iter().collect();
        out.retain(|n| !n.contains("@."));
        out.extend(self.enabled());
        out.extend(self.store.all()?.into_iter().map(|r| r.name));
        Ok(out.into_iter().collect())
    }

    fn links(&self) -> Vec<PathBuf> {
        let entries = std::fs::read_dir(&self.dir).into_iter().flatten().flatten();
        entries
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "wants"))
            .flat_map(|d| std::fs::read_dir(d).into_iter().flatten().flatten())
            .map(|e| e.path())
            .collect()
    }

    pub fn enabled(&self) -> BTreeSet<String> {
        let links = self.links().into_iter();
        links
            .filter_map(|l| l.file_name()?.to_str().map(String::from))
            .collect()
    }

    /// `is-enabled`'s word for it; none when it has no file.
    pub fn file_state(&self, name: &str) -> Result<Option<&'static str>, Fault> {
        let Some(u) = self.read(name)? else {
            return Ok(None);
        };
        Ok(Some(if u.masked() {
            "masked"
        } else if self.enabled().contains(name) {
            "enabled"
        } else if u.wanted_by().is_empty() {
            "static"
        } else {
            "disabled"
        }))
    }

    /// Has it started at login, by the links systemd itself would make.
    pub fn enable(&self, name: &str) -> Result<(), Fault> {
        let u = self.known(name)?;
        for target in u.wanted_by() {
            let dir = self.dir.join(format!("{target}.wants"));
            let at = |e: std::io::Error| failed(&dir.display().to_string(), e);
            std::fs::create_dir_all(&dir).map_err(at)?;
            let link = dir.join(name);
            let _ = std::fs::remove_file(&link);
            std::os::unix::fs::symlink(&u.files[0], link).map_err(at)?;
        }
        self.at_login()
    }

    pub fn disable(&self, name: &str) -> Result<(), Fault> {
        for l in self.links() {
            if l.file_name().is_some_and(|n| n == name) {
                std::fs::remove_file(&l).map_err(|e| failed(&l.display().to_string(), e))?;
            }
        }
        self.at_login()
    }

    /// One launchd agent starts every enabled unit at login; there is none when none is enabled.
    fn at_login(&self) -> Result<(), Fault> {
        let Some(dir) = &self.agents else {
            return Ok(());
        };
        let file = dir.join(format!("{AGENT}.plist"));
        let at = |e: std::io::Error| failed(&file.display().to_string(), e);
        if self.enabled().is_empty() {
            return match std::fs::remove_file(&file) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(at(e)),
                _ => Ok(()),
            };
        }
        let program = self.supervisor()?.with_file_name("unitctl");
        std::fs::create_dir_all(dir).map_err(at)?;
        replace(&file, agent(&program).as_bytes()).map_err(at)
    }

    /// The program that runs each unit.
    pub fn supervisor(&self) -> Result<PathBuf, Fault> {
        match &self.supervisor {
            Some(s) => Ok(s.clone()),
            None => supervisor(),
        }
    }

    /// Starts `argv` under `name` as `settings`, lines of a `[Service]` section, say. `argv` and
    /// `env` are taken as they are. Returns the settings a Mac does not hold it to.
    pub fn run(
        &self,
        name: &str,
        settings: &[String],
        env: Vec<(String, String)>,
        argv: Vec<String>,
    ) -> Result<Vec<&'static str>, Fault> {
        // Its command is given apart, so that no word of it is read as a setting.
        let text = format!("[Service]\nExecStart=/\n{}\n", settings.join("\n"));
        let unit = UnitFile::of_text(name, &text, &self.place);
        let mut spec = unit.spec()?;
        spec.argv = argv;
        spec.env.extend(env);
        spec.installed = false;
        self.store.start(spec, &self.supervisor()?)?;
        Ok(unit.not_held())
    }

    /// What login does. A drop-in in the runtime folder lasts no longer than the last one.
    pub fn start_enabled(&self) -> Result<(), Fault> {
        let _ = std::fs::remove_dir_all(self.place.runtime.join(crate::unit_file::RUNTIME_UNITS));
        let mut said = Vec::new();
        for name in self.enabled() {
            if self.store.live(&name)?.is_none() {
                said.extend(self.start(&name).err().map(|e| e.to_string()));
            }
        }
        match said.is_empty() {
            true => Ok(()),
            false => Err(Fault::Failed(said.join("\n"))),
        }
    }

    /// Has launchd start it, and waits for no more than that.
    pub fn begin(&self, name: &str) -> Result<(), Fault> {
        let u = self.known(name)?;
        if u.masked() {
            return Err(Fault::Refused(format!("Unit {name} is masked.")));
        }
        let mut spec = u.spec()?;
        spec.units = Some(self.dir.clone());
        let runtime = &self.place.runtime;
        if !runtime.is_dir() {
            let made = std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(runtime);
            made.map_err(|e| failed(&runtime.display().to_string(), e))?;
        }
        self.store.start(spec, &self.supervisor()?).map(|_| ())
    }

    /// Starts it after what it wants, and returns once it is up; a oneshot once it has run.
    pub fn start(&self, name: &str) -> Result<(), Fault> {
        self.start_after(name, &mut BTreeSet::new())
    }

    fn start_after(&self, name: &str, begun: &mut BTreeSet<String>) -> Result<(), Fault> {
        if !begun.insert(name.to_string()) {
            return Ok(());
        }
        let u = self.known(name)?;
        for n in u.needs() {
            if self.store.live(&n)?.is_none() && self.read(&n)?.is_some() {
                // What is only wanted holds nothing up by failing.
                let _ = self.start_after(&n, begun);
            }
        }
        if self.store.live(name)?.is_none() {
            self.begin(name)?;
        }
        self.await_up(name, &u)
    }

    fn await_up(&self, name: &str, u: &UnitFile) -> Result<(), Fault> {
        let bound = match u.name.ends_with(".timer") {
            true => None,
            false => u.spec()?.start_ms,
        };
        let until = bound.map(|m| Instant::now() + Duration::from_millis(m) + MARGIN);
        let first = self.store.live(name)?.map(|r| r.invocation);
        loop {
            match self.store.live(name)? {
                Some(r) if r.phase == Phase::Up => return Ok(()),
                // It is on its next run, so the one waited for failed.
                Some(r) if first.as_ref().is_some_and(|f| *f != r.invocation) => break,
                Some(_) => {}
                None => break,
            }
            if until.is_some_and(|u| Instant::now() >= u) {
                return Err(Fault::Failed(format!("{name} did not come up in time")));
            }
            std::thread::sleep(POLL);
        }
        match self.store.last(name)? {
            Some(e) if failure(e.how) || e.given_up => Err(Fault::Failed(format!(
                "Job for {name} failed: it ended with {:?}",
                e.how
            ))),
            _ => Ok(()),
        }
    }

    /// Has it started after what it wants, and waits for that alone.
    pub fn request(&self, name: &str) -> Result<(), Fault> {
        let u = self.known(name)?;
        for n in u.needs() {
            if self.store.live(&n)?.is_none() && self.read(&n)?.is_some() {
                let _ = self.start(&n);
            }
        }
        match self.store.live(name)? {
            Some(_) => Ok(()),
            None => self.begin(name),
        }
    }

    /// Those that go down and come back with `name`.
    fn parts(&self, name: &str) -> Result<Vec<String>, Fault> {
        let mut out = Vec::new();
        for r in self.store.all()? {
            let part = self.read(&r.name)?.is_some_and(|u| {
                let whole = u.lines.all("Unit", "PartOf").into_iter();
                whole.flat_map(str::split_whitespace).any(|w| w == name)
            });
            if part {
                out.push(r.name);
            }
        }
        Ok(out)
    }

    /// Returns once it is down.
    pub fn stop(&self, name: &str) -> Result<(), Fault> {
        self.may_stop(name)?;
        for p in self.parts(name)? {
            self.bring_down(&p)?;
        }
        self.bring_down(name)
    }

    fn may_stop(&self, name: &str) -> Result<(), Fault> {
        if self.read(name)?.is_some_and(|u| u.refuses_stop()) {
            return Err(Fault::Refused(format!(
                "Failed to stop {name}: Operation refused, unit {name} may be requested by \
                 dependency only (it is configured to refuse manual start/stop)."
            )));
        }
        Ok(())
    }

    /// Asks it to end, and waits for nothing.
    pub fn ask_down(&self, name: &str) -> Result<(), Fault> {
        self.may_stop(name)?;
        for p in self.parts(name)? {
            self.store.stop(&p)?;
        }
        self.store.stop(name)
    }

    fn bring_down(&self, name: &str) -> Result<(), Fault> {
        let stop_ms = self.store.spec(name).map_or(0, |s| s.stop_ms);
        self.store.stop(name)?;
        // The stop commands, the unit and what follows its end may each take as long.
        let until = Instant::now() + Duration::from_millis(stop_ms).saturating_mul(3) + MARGIN;
        while self.store.live(name)?.is_some() {
            if Instant::now() >= until {
                return Err(Fault::Failed(format!("{name} would not end")));
            }
            std::thread::sleep(POLL);
        }
        Ok(())
    }

    pub fn restart(&self, name: &str) -> Result<(), Fault> {
        self.known(name)?;
        let parts = self.parts(name)?;
        self.stop(name)?;
        self.start(name)?;
        for p in parts {
            self.start(&p)?;
        }
        Ok(())
    }

    /// Signals the processes of `name`; its restart rule then decides, as nobody asked it down.
    pub fn kill(&self, name: &str, sig: i32) -> Result<(), Fault> {
        let live = self.store.live(name)?;
        let live = live.ok_or_else(|| Fault::Refused(format!("Unit {name} is not running.")))?;
        for pid in live.members() {
            signal(pid, sig);
        }
        Ok(())
    }

    pub fn state(&self, name: &str) -> Result<State, Fault> {
        if let Some(r) = self.store.live(name)? {
            return Ok(match r.phase {
                Phase::Up => State::Active,
                Phase::Stopping => State::Deactivating,
                Phase::Starting | Phase::Waiting => State::Activating,
            });
        }
        Ok(match self.store.last(name)? {
            Some(e) if failure(e.how) || e.given_up => State::Failed,
            _ => State::Inactive,
        })
    }

    /// systemd's `SubState`.
    pub fn sub_state(&self, name: &str) -> Result<&'static str, Fault> {
        let live = self.store.live(name)?;
        Ok(match live.map(|r| r.phase) {
            Some(Phase::Up) if name.ends_with(".timer") => "waiting",
            Some(Phase::Up) => "running",
            Some(Phase::Starting) => "start",
            Some(Phase::Stopping) => "stop-sigterm",
            Some(Phase::Waiting) => "auto-restart",
            None => match self.state(name)? {
                State::Failed => "failed",
                _ => "dead",
            },
        })
    }

    /// When a timer last elapsed, in milliseconds since the epoch.
    pub fn last_elapse(&self, timer: &str) -> Option<u64> {
        let stamp = std::fs::read_to_string(self.store.stamp_file(timer)).ok()?;
        stamp.trim().parse().ok()
    }
}

fn agent(program: &Path) -> String {
    let program = program.to_string_lossy();
    let program = program.replace('&', "&amp;").replace('<', "&lt;");
    format!(
        concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
            "<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" ",
            "\"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n",
            "<plist version=\"1.0\"><dict>\n",
            "<key>Label</key><string>{label}</string>\n",
            "<key>ProgramArguments</key><array><string>{program}</string>",
            "<string>start-enabled</string></array>\n",
            "<key>RunAtLoad</key><true/>\n",
            "</dict></plist>\n"
        ),
        label = AGENT,
        program = program,
    )
}
