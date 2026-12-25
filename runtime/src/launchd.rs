//! [`LaunchdUnits`]: the units every program on a Mac shares, over `launchd-units`.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use launchd_units::{End, Fault, How, Record, Spec, Store, Watch};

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

/// The ends this reader is not owed again, by invocation.
#[derive(Default)]
struct Told {
    /// Ended before this reader was there.
    before: BTreeSet<String>,
    reported: BTreeSet<String>,
}

pub struct LaunchdUnits {
    store: Store,
    supervisor: Option<PathBuf>,
    watch: Watch,
    told: Mutex<Told>,
    pending: Arc<tokio::sync::Notify>,
}

impl LaunchdUnits {
    /// The units every program of this user shares.
    pub fn connect(_: Arc<dyn Clock>) -> Result<Self> {
        Self::over(Store::shared().map_err(fault)?, None)
    }

    /// Those in `store`, started under `supervisor` or else the one released with this program.
    pub fn over(store: Store, supervisor: Option<PathBuf>) -> Result<Self> {
        let watch = Watch::open(&store).map_err(fault)?;
        let before = store.ended().map_err(fault)?.into_iter().collect();
        let units = LaunchdUnits {
            store,
            supervisor,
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

    /// Every unit that runs, each one's death now listened for.
    fn living(&self) -> Result<Vec<Record>> {
        loop {
            let live = self.store.all().map_err(fault)?;
            // One that died between the two is read again, which settles it.
            let mut heard = true;
            for r in &live {
                heard &= self.watch.follow(r.supervisor) || r.supervisor.running();
            }
            if heard {
                return Ok(live);
            }
        }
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
        let supervisor = match &self.supervisor {
            Some(s) => s.clone(),
            None => launchd_units::supervisor().map_err(fault)?,
        };
        self.store.start(spec, &supervisor).map_err(fault)?;
        Ok(())
    }

    fn detail_of(&self, r: &Record) -> UnitDetail {
        let state = if r.phase == launchd_units::Phase::Stopping {
            UnitState::Deactivating
        } else {
            UnitState::Active
        };
        let (active, sub) = match state {
            UnitState::Active => ("active", "running"),
            _ => ("deactivating", "stop"),
        };
        let env = self.store.spec(&r.name).map(|s| s.env).unwrap_or_default();
        UnitDetail {
            name: r.name.clone(),
            state,
            exit: None,
            since_ms: Some(r.started_ms),
            load_state: Some("loaded".into()),
            unit_file_state: Some("transient".into()),
            active_state: Some(active.into()),
            sub_state: Some(sub.into()),
            result: Some("success".into()),
            main_pid: r.main.filter(|m| m.running()).map(|m| m.pid),
            n_restarts: Some(0),
            invocation_id: Some(r.invocation.clone()),
            exec_main_start_ms: Some(r.started_ms),
            control_group: None,
            environment: env.iter().map(|(k, v)| format!("{k}={v}")).collect(),
        }
    }

    fn ran_of(e: &End) -> UnitRan {
        UnitRan {
            handle: UnitHandle::named(&e.name),
            exit: exit_of(e.how),
            duration_ms: e.at_ms.saturating_sub(e.started_ms),
        }
    }

    /// Installed units need what launchd is not yet given here.
    fn no_files<T>(&self, what: &str, h: &UnitHandle) -> Result<T> {
        Err(RuntimeError::refused(format!(
            "{NAME} cannot {what} {}: it has no installed units yet",
            h.name
        )))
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
        self.store.stop(&h.name).map_err(fault)
    }

    /// Returns once the new run has begun, so it waits for the old one to end.
    fn restart(&self, h: &UnitHandle) -> Result<()> {
        let not_running = || RuntimeError::refused(format!("{} is not running", h.name));
        let live = self.store.live(&h.name).map_err(fault)?;
        let live = live.ok_or_else(not_running)?;
        let spec = self.store.spec(&h.name).map_err(fault)?;
        self.stop(h)?;
        let until = std::time::Instant::now()
            + std::time::Duration::from_millis(spec.stop_ms.saturating_mul(2));
        while self.store.end(&live.invocation).map_err(fault)?.is_none() {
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

    /// A unit that has ended is absent, as systemd collects a transient one.
    fn detail(&self, h: &UnitHandle) -> Result<UnitDetail> {
        let live = self.store.live(&h.name).map_err(fault)?;
        Ok(live.map_or_else(|| UnitDetail::absent(&h.name), |r| self.detail_of(&r)))
    }

    fn list(&self, glob: &str) -> Result<Vec<UnitDetail>> {
        let live = self.store.all().map_err(fault)?;
        Ok(live
            .iter()
            .filter(|r| glob_match(glob, &r.name))
            .map(|r| self.detail_of(r))
            .collect())
    }

    fn start_installed(&self, h: &UnitHandle) -> Result<()> {
        self.no_files("start", h)
    }

    fn enable(&self, h: &UnitHandle) -> Result<()> {
        self.no_files("enable", h)
    }

    fn disable(&self, h: &UnitHandle) -> Result<()> {
        self.no_files("disable", h)
    }

    /// A failed run leaves nothing to forget.
    fn reset_failed(&self, _: &UnitHandle) -> Result<()> {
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
        let live = self.store.live(&h.name).map_err(fault)?;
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
        for id in self.store.ended().map_err(fault)?.iter().rev() {
            if left.is_empty() {
                break;
            }
            let Some(end) = self.store.end(id).map_err(fault)? else {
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
        let live = self.store.all().map_err(fault)?;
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
        let kept = self.store.ended().map_err(fault)?;
        let mut out = Vec::new();
        for id in &kept {
            if told.before.contains(id) || told.reported.contains(id) {
                continue;
            }
            match self.store.end(id) {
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

/// The live unit `pid` runs in.
pub fn unit_of(pid: u32) -> Option<String> {
    Store::shared().ok()?.unit_of(pid)
}
