//! [`LaunchdUnits`]: the units every program on a Mac shares, over `launchd-units`.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use launchd_units::{End, Fault, How, Installed, Record, Spec, State, Store, Watch};

use crate::ports::Clock;
use crate::units::*;
use crate::{Result, RuntimeError};

const NAME: &str = "launchd";
/// What systemd gives a unit by default between asking it to end and killing it.
const STOP_MS: u64 = 90_000;
/// systemd's own default share.
const EVEN_WEIGHT: u64 = 100;

fn fault(f: Fault) -> RuntimeError {
    match f {
        Fault::Refused(why) => RuntimeError::refused(why),
        Fault::Failed(why) => RuntimeError::new(why),
    }
}

fn exit_of(how: How) -> Exit {
    match how {
        How::Code(c) => Exit::Code(c),
        How::Signal(s) | How::TimedOut(s) => Exit::Signal(s),
        How::Unknown => Exit::Unknown,
    }
}

/// The nice value that gives about `weight`'s share against an even one: each step is a factor
/// of 1.25. A greater share than even takes root.
fn nice_of(weight: u64) -> i32 {
    let ratio = EVEN_WEIGHT as f64 / weight.max(1) as f64;
    (ratio.ln() / 1.25f64.ln()).round().clamp(0.0, 20.0) as i32
}

/// What no Mac can hold a process to.
fn refused(p: &UnitProps) -> Vec<&'static str> {
    [
        (
            p.io_class.as_deref() == Some("realtime"),
            "IOSchedulingClass",
        ),
        (p.io_weight.is_some(), "IOWeight"),
        (p.nice.is_some_and(|n| n < 0), "Nice"),
        (p.cpu_quota_pct.is_some(), "CPUQuota"),
        (p.cpu_weight.is_some_and(|w| w > EVEN_WEIGHT), "CPUWeight"),
        (p.memory_max_bytes.is_some(), "MemoryMax"),
    ]
    .into_iter()
    .filter(|(on, _)| *on)
    .map(|(_, n)| n)
    .collect()
}

/// Every unit that runs, each one's death now listened for.
fn living(store: &Store, watch: &Watch) -> std::result::Result<Vec<Record>, Fault> {
    loop {
        let live = store.all()?;
        // One that died between the two is read again, which settles it.
        let mut heard = true;
        for r in &live {
            heard &= watch.follow(r.supervisor) || r.supervisor.running();
        }
        if heard {
            return Ok(live);
        }
    }
}

/// The ends this reader is not owed again, by invocation.
#[derive(Default)]
struct Told {
    /// Ended before this reader was there.
    before: BTreeSet<String>,
    reported: BTreeSet<String>,
}

pub struct LaunchdUnits {
    units: Installed,
    watch: Watch,
    told: Mutex<Told>,
    pending: Arc<tokio::sync::Notify>,
}

impl LaunchdUnits {
    /// The units every program of this user shares.
    pub fn connect(_: Arc<dyn Clock>) -> Result<Self> {
        Self::over(Installed::shared().map_err(fault)?)
    }

    pub fn over(units: Installed) -> Result<Self> {
        let watch = Watch::open(&units.store).map_err(fault)?;
        let before = units.store.ended().map_err(fault)?.into_iter().collect();
        let units = LaunchdUnits {
            units,
            watch,
            told: Mutex::new(Told {
                before,
                reported: BTreeSet::new(),
            }),
            pending: Arc::default(),
        };
        units.living()?;
        Ok(units)
    }

    fn told(&self) -> std::sync::MutexGuard<'_, Told> {
        self.told.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn living(&self) -> Result<Vec<Record>> {
        living(&self.units.store, &self.watch).map_err(fault)
    }

    fn launch(&self, spec: &UnitSpec, props: &UnitProps, capture: bool) -> Result<UnitHandle> {
        let h = UnitHandle::of(&spec.task, &spec.key)?;
        props.io_class_number()?;
        let no = refused(props);
        if !no.is_empty() {
            return Err(RuntimeError::refused(format!(
                "{NAME} cannot honour {} for task {}",
                no.join(", "),
                spec.task
            )));
        }
        let shared = props.cpu_weight.map_or(0, nice_of);
        self.run(Spec {
            name: h.name.clone(),
            argv: spec.argv.clone(),
            env: spec.env.clone(),
            cwd: spec.cwd.clone(),
            nice: props.nice.unwrap_or(0).max(shared),
            background_io: props.io_class.as_deref() == Some("idle"),
            runtime_max_ms: props.runtime_max_ms,
            stop_ms: STOP_MS,
            stop_post: props.exec_stop_post.clone(),
            output_append: props.output_append.clone(),
            capture,
            ..Spec::default()
        })?;
        Ok(h)
    }

    fn run(&self, spec: Spec) -> Result<()> {
        let supervisor = self.units.supervisor().map_err(fault)?;
        self.units.store.start(spec, &supervisor).map_err(fault)?;
        Ok(())
    }

    /// How `name` stands; one that has ended and has no file is absent, as systemd collects a
    /// transient one.
    fn read(&self, name: &str) -> std::result::Result<UnitDetail, Fault> {
        let live = self.units.store.live(name)?;
        let file_state = self.units.file_state(name)?;
        if live.is_none() && file_state.is_none() {
            return Ok(UnitDetail::absent(name));
        }
        let last = self.units.store.last(name)?;
        let state = self.units.state(name)?;
        let spec = self.units.store.spec(name).ok();
        let started = live.as_ref().map(|r| r.started_ms);
        let ran = live.as_ref().map(|r| r.invocation.clone());
        Ok(UnitDetail {
            name: name.into(),
            state: match state {
                State::Activating => UnitState::Activating,
                State::Active => UnitState::Active,
                State::Deactivating => UnitState::Deactivating,
                State::Inactive => UnitState::Inactive,
                State::Failed => UnitState::Failed,
            },
            exit: last
                .as_ref()
                .filter(|_| live.is_none())
                .map(|e| exit_of(e.how)),
            since_ms: match (&live, &last) {
                (Some(r), _) if file_state.is_some() => Some(r.since_ms),
                (Some(r), _) => Some(r.started_ms),
                (None, last) => last.as_ref().map(|e| e.at_ms),
            },
            load_state: Some("loaded".into()),
            unit_file_state: Some(file_state.unwrap_or("transient").into()),
            active_state: Some(state.word().into()),
            sub_state: Some(self.units.sub_state(name)?.into()),
            result: Some(last.as_ref().map_or("success", End::result).into()),
            main_pid: live
                .as_ref()
                .and_then(|r| r.main)
                .filter(|m| m.running())
                .map(|m| m.pid),
            n_restarts: Some(live.as_ref().map_or(0, |r| r.restarts)),
            invocation_id: ran.or(last.as_ref().map(|e| e.invocation.clone())),
            exec_main_start_ms: started.or(last.as_ref().map(|e| e.started_ms)),
            control_group: None,
            environment: spec
                .map(|s| s.env)
                .unwrap_or_default()
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect(),
        })
    }

    fn ran_of(e: &End) -> UnitRan {
        UnitRan {
            handle: UnitHandle::named(&e.name),
            exit: exit_of(e.how),
            duration_ms: e.at_ms.saturating_sub(e.started_ms),
        }
    }
}

impl Units for LaunchdUnits {
    fn start(&self, spec: &UnitSpec) -> Result<UnitHandle> {
        self.launch(spec, &UnitProps::default(), false)
    }

    /// `CPUWeight` becomes a nice value, and an idle IO class throttled disk use; what macOS has
    /// no like of refuses.
    fn start_with(&self, spec: &UnitSpec, props: &UnitProps) -> Result<UnitHandle> {
        self.launch(spec, props, false)
    }

    /// Asks, as `StopUnit` does; the unit's end says it has.
    fn stop(&self, h: &UnitHandle) -> Result<()> {
        self.units.ask_down(&h.name).map_err(fault)
    }

    /// Returns once the new run has begun, so it waits for the old one to end.
    fn restart(&self, h: &UnitHandle) -> Result<()> {
        if self.units.read(&h.name).map_err(fault)?.is_some() {
            return self.units.restart(&h.name).map_err(fault);
        }
        let not_running = || RuntimeError::refused(format!("{} is not running", h.name));
        let live = self.units.store.live(&h.name).map_err(fault)?;
        let live = live.ok_or_else(not_running)?;
        let spec = self.units.store.spec(&h.name).map_err(fault)?;
        self.stop(h)?;
        let until = std::time::Instant::now()
            + std::time::Duration::from_millis(spec.stop_ms.saturating_mul(2));
        while self
            .units
            .store
            .end(&live.invocation)
            .map_err(fault)?
            .is_none()
        {
            if std::time::Instant::now() >= until {
                return Err(RuntimeError::new(format!("{} would not end", h.name)));
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        self.run(spec)
    }

    fn facts(&self, h: &UnitHandle) -> Result<UnitFacts> {
        self.detail(h).map(|d| d.facts())
    }

    fn detail(&self, h: &UnitHandle) -> Result<UnitDetail> {
        self.read(&h.name).map_err(fault)
    }

    fn list(&self, glob: &str) -> Result<Vec<UnitDetail>> {
        let mut out = Vec::new();
        for n in self.units.names().map_err(fault)? {
            if glob_match(glob, &n) {
                out.push(self.read(&n).map_err(fault)?);
            }
        }
        out.retain(|d| d.state != UnitState::Absent);
        Ok(out)
    }

    fn timers(&self, glob: &str) -> Result<Vec<TimerFacts>> {
        let mut out = Vec::new();
        for r in self.units.store.all().map_err(fault)? {
            if !r.name.ends_with(".timer") || !glob_match(glob, &r.name) {
                continue;
            }
            let spec = self.units.store.spec(&r.name).ok();
            out.push(TimerFacts {
                unit: spec.and_then(|s| s.timer).map(|t| t.unit),
                active_state: Some(self.units.state(&r.name).map_err(fault)?.word().into()),
                next_elapse_ms: r.next_ms,
                next_elapse_monotonic_ms: None,
                last_trigger_ms: self.units.last_elapse(&r.name),
                name: r.name,
            });
        }
        Ok(out)
    }

    fn start_installed(&self, h: &UnitHandle) -> Result<()> {
        self.units.request(&h.name).map_err(fault)
    }

    fn enable(&self, h: &UnitHandle) -> Result<()> {
        self.units.enable(&h.name).map_err(fault)
    }

    fn disable(&self, h: &UnitHandle) -> Result<()> {
        self.units.disable(&h.name).map_err(fault)
    }

    fn reset_failed(&self, h: &UnitHandle) -> Result<()> {
        if self.units.store.live(&h.name).map_err(fault)?.is_none() {
            self.units.store.forget_last(&h.name);
        }
        Ok(())
    }

    fn run_scope(&self, spec: &ScopeSpec) -> Result<ScopeHandle> {
        let props = UnitProps {
            cpu_quota_pct: spec.cpu_quota_pct,
            cpu_weight: spec.cpu_weight,
            memory_max_bytes: spec.memory_max_bytes,
            ..UnitProps::default()
        };
        let unit = self.launch(&spec.unit, &props, true)?;
        Ok(ScopeHandle { unit })
    }

    fn processes(&self, h: &UnitHandle) -> Result<Vec<UnitProcess>> {
        let live = self.units.store.live(&h.name).map_err(fault)?;
        let pids = live.map(|r| r.members()).unwrap_or_default();
        Ok(pids
            .into_iter()
            .filter_map(|pid| {
                let comm = spira_config::proc_table::name(pid)?;
                Some(UnitProcess { pid, comm })
            })
            .collect())
    }
}

impl UnitCompletions for LaunchdUnits {
    fn kind(&self) -> &'static str {
        NAME
    }

    fn wake(&self) -> Result<Option<Wake>> {
        Ok(Some(Wake::Bus(self.bus_wake()?)))
    }

    /// The last run of each that ended while no reader was there is owed to this one.
    fn follow(&self, names: &[String]) -> Result<()> {
        let mut told = self.told();
        let mut owed = false;
        let mut left: BTreeSet<&str> = names.iter().map(String::as_str).collect();
        for r in self.living()? {
            left.remove(r.name.as_str());
        }
        for id in self.units.store.ended().map_err(fault)?.iter().rev() {
            if left.is_empty() {
                break;
            }
            let Some(end) = self.units.store.end(id).map_err(fault)? else {
                continue;
            };
            if left.remove(end.name.as_str()) {
                owed |= told.before.remove(id);
            }
        }
        if owed {
            self.pending.notify_one();
        }
        Ok(())
    }

    fn following(&self) -> Result<Vec<String>> {
        let live = self.units.store.all().map_err(fault)?;
        Ok(live.into_iter().map(|r| r.name).collect())
    }

    fn ran(&self) -> Result<Vec<UnitRan>> {
        Ok(self.ended()?.into_iter().map(|(r, _)| r).collect())
    }

    fn ended(&self) -> Drained {
        let mut told = self.told();
        self.watch
            .clear()
            .map_err(|e| RuntimeError::new(format!("hearing of units: {e}")))?;
        // Read first: it writes the end of a unit whose supervisor was killed.
        self.living()?;
        let kept = self.units.store.ended().map_err(fault)?;
        let mut out = Vec::new();
        for id in &kept {
            if told.before.contains(id) || told.reported.contains(id) {
                continue;
            }
            match self.units.store.end(id) {
                Ok(Some(end)) => {
                    let said = end.output.as_ref();
                    let said = said.map(|(o, e)| RanOutput::captured(o, e));
                    out.push((Self::ran_of(&end), said.unwrap_or_default()));
                }
                Ok(None) => {}
                Err(e) => {
                    let error = fault(e);
                    return Err(DrainFailed { ends: out, error });
                }
            }
            told.reported.insert(id.clone());
        }
        // An end no longer kept will not be read again.
        let kept: BTreeSet<&String> = kept.iter().collect();
        told.before.retain(|id| kept.contains(id));
        told.reported.retain(|id| kept.contains(id));
        Ok(out)
    }
}

impl LaunchdUnits {
    fn bus_wake(&self) -> Result<BusWake> {
        let fd = self.watch.fd();
        let fd = fd.map_err(|e| RuntimeError::new(format!("hearing of units: {e}")))?;
        Ok(BusWake {
            fd,
            pending: self.pending.clone(),
        })
    }
}

impl UnitChanges for LaunchdUnits {
    fn follow_changes(&self) -> Result<BusWake> {
        self.living()?;
        self.bus_wake()
    }

    fn drain_changes(&self) -> Result<bool> {
        let any = self.watch.clear();
        let any = any.map_err(|e| RuntimeError::new(format!("hearing of units: {e}")))?;
        if any {
            self.living()?;
        }
        Ok(any)
    }
}

type Said<T> = std::result::Result<T, String>;

/// Each unit's invocation and state as they change.
pub struct UnitWatch {
    units: Installed,
    watch: Watch,
    seen: BTreeMap<String, UnitChange>,
    news: VecDeque<UnitChange>,
}

impl UnitWatch {
    pub fn open() -> Said<Self> {
        Self::over(Installed::shared().map_err(|e| e.to_string())?)
    }

    pub fn over(units: Installed) -> Said<Self> {
        let watch = Watch::open(&units.store).map_err(|e| e.to_string())?;
        let mut w = UnitWatch {
            units,
            watch,
            seen: BTreeMap::new(),
            news: VecDeque::new(),
        };
        w.look()?;
        w.news.clear();
        Ok(w)
    }

    fn look(&mut self) -> Said<()> {
        let live = living(&self.units.store, &self.watch).map_err(|e| e.to_string())?;
        let mut names: BTreeSet<String> = self.seen.keys().cloned().collect();
        names.extend(live.into_iter().map(|r| r.name));
        for n in names {
            let now = self.read(&n)?;
            if self.seen.get(&n) != Some(&now) {
                self.news.push_back(now.clone());
                self.seen.insert(n, now);
            }
        }
        Ok(())
    }

    pub fn read(&mut self, unit: &str) -> Said<UnitChange> {
        let read = || {
            let live = self.units.store.live(unit)?.map(|r| r.invocation);
            let invocation = match live {
                Some(i) => Some(i),
                None => self.units.store.last(unit)?.map(|e| e.invocation),
            };
            Ok(UnitChange {
                unit: unit.into(),
                invocation,
                active: Some(self.units.state(unit)?.word().into()),
            })
        };
        read().map_err(|e: Fault| e.to_string())
    }

    pub fn state(&mut self, unit: &str) -> Said<Option<ShownState>> {
        let read = || {
            let file = self.units.read(unit)?;
            if file.is_none() && self.units.store.live(unit)?.is_none() {
                return Ok(None);
            }
            let service = file.filter(|f| f.name.ends_with(".service"));
            let kind = match service {
                Some(f) => f.spec()?.kind.word(),
                None => "",
            };
            let last = self.units.store.last(unit)?;
            Ok(Some(ShownState {
                active: self.units.state(unit)?.word().into(),
                result: last.as_ref().map_or("success", End::result).into(),
                kind: kind.into(),
            }))
        };
        read().map_err(|e: Fault| e.to_string())
    }

    pub fn stop_bound(&mut self, unit: &str) -> Said<Option<Duration>> {
        let running = self.units.store.spec(unit).ok();
        let spec = match running {
            Some(s) => s,
            None => {
                let file = self.units.read(unit).map_err(|e| e.to_string())?;
                let file = file.ok_or_else(|| format!("{unit}: there is no such unit"))?;
                file.spec().map_err(|e| e.to_string())?
            }
        };
        Ok(Some(Duration::from_millis(spec.stop_ms)))
    }

    pub fn next(&mut self, wait: Duration) -> Said<Option<UnitChange>> {
        let until = Instant::now().checked_add(wait);
        let hearing = |e: std::io::Error| format!("hearing of units: {e}");
        loop {
            if let Some(c) = self.news.pop_front() {
                return Ok(Some(c));
            }
            self.watch.clear().map_err(hearing)?;
            self.look()?;
            if !self.news.is_empty() {
                continue;
            }
            let left = until.map(|u| u.saturating_duration_since(Instant::now()));
            if left.is_some_and(|l| l.is_zero()) {
                return Ok(None);
            }
            let ms = left.map_or(-1, |l| {
                i32::try_from(l.as_micros().div_ceil(1000)).unwrap_or(i32::MAX)
            });
            let fd = self.watch.fd().map_err(hearing)?;
            let mut p = libc::pollfd {
                fd: std::os::fd::AsRawFd::as_raw_fd(&fd),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one pollfd for the length of the call.
            unsafe { libc::poll(&mut p, 1, ms) };
        }
    }
}

/// The live unit `pid` runs in.
pub fn unit_of(pid: u32) -> Option<String> {
    Store::shared().ok()?.unit_of(pid)
}
