//! systemd, behind a trait: the real one runs `systemctl --user` (or `$SPIRA_SYSTEMCTL`);
//! unit tests use a fake.

/// What `systemctl show` says about a unit.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UnitState {
    /// `ActiveState`: active, inactive, activating, failed, ...
    pub active: String,
    /// `Result`: success, exit-code, ...
    pub result: String,
    /// `Type`: simple, oneshot, notify, ...
    pub kind: String,
}

/// Hard ceiling on one unit's wait when systemd reports no finite start budget.
pub const MAX_UNIT_WAIT: std::time::Duration = std::time::Duration::from_secs(900);

/// Poll `units` until each reports `active` or `failed`. Each unit is waited for up to its
/// own start budget (`RestartSec` + `TimeoutStartSec`, sp-1fzo3z), never less than `cap`
/// and never more than [`MAX_UNIT_WAIT`]; a unit still `activating` at that bound is
/// returned as it stood.
pub fn await_settled(
    sc: &dyn Systemctl,
    units: &[String],
    cap: std::time::Duration,
) -> Vec<(String, Result<UnitState, String>)> {
    await_settled_at(sc, units, cap, &std::time::Instant::now)
        .into_iter()
        .map(|s| (s.unit, s.state))
        .collect()
}

/// One unit's end of [`await_settled_at`].
pub struct Settled {
    pub unit: String,
    pub state: Result<UnitState, String>,
    /// When it was seen settled, or given up on.
    pub at: std::time::Instant,
    /// Whether the first look found it `active`: a restart that blocked until the unit was up.
    pub up_at_first_look: bool,
}

/// [`await_settled`], each unit with the instant it was seen settled. Units are polled in
/// turns, so one slow unit never delays another's instant.
pub fn await_settled_at(
    sc: &dyn Systemctl,
    units: &[String],
    cap: std::time::Duration,
    now: &dyn Fn() -> std::time::Instant,
) -> Vec<Settled> {
    let start = now();
    let budgets: Vec<std::time::Duration> = units
        .iter()
        .map(|u| {
            sc.start_budget(u)
                .unwrap_or(cap)
                .max(cap)
                .min(MAX_UNIT_WAIT)
        })
        .collect();
    let mut out: Vec<Option<Settled>> = units.iter().map(|_| None).collect();
    let mut first_look = true;
    while out.iter().any(Option::is_none) {
        for (i, u) in units.iter().enumerate() {
            if out[i].is_some() {
                continue;
            }
            let state = sc.state(u);
            let done = match &state {
                Ok(s) => matches!(s.active.as_str(), "active" | "failed"),
                Err(_) => true,
            };
            let at = now();
            if done || at >= start + budgets[i] {
                let up_at_first_look =
                    first_look && matches!(&state, Ok(s) if s.active == "active");
                out[i] = Some(Settled {
                    unit: u.clone(),
                    state,
                    at,
                    up_at_first_look,
                });
            }
        }
        first_look = false;
        if out.iter().any(Option::is_none) {
            let pause = budgets
                .iter()
                .zip(&out)
                .filter(|(_, o)| o.is_none())
                .map(|(b, _)| *b)
                .min()
                .unwrap_or_default()
                / 50;
            std::thread::sleep(pause.clamp(
                std::time::Duration::from_millis(10),
                std::time::Duration::from_millis(250),
            ));
        }
    }
    out.into_iter().flatten().collect()
}

/// Where each of `pids` is executing from, as `/proc/<pid>/exe` resolves; a pid that is gone
/// or unreadable is left out.
pub fn exes_of(pids: &[u32]) -> Vec<std::path::PathBuf> {
    pids.iter()
        .filter_map(|p| std::fs::read_link(format!("{}/{p}/exe", system_paths::PROC)).ok())
        .collect()
}

pub trait Systemctl {
    fn daemon_reload(&self) -> Result<(), String>;
    fn state(&self, unit: &str) -> Result<UnitState, String>;
    /// How long the unit may legitimately take to come up after a restart: its own
    /// `RestartSec` + `TimeoutStartSec` (sp-1fzo3z). None when systemd reports no finite
    /// budget, or the fake does not model one.
    fn start_budget(&self, _unit: &str) -> Option<std::time::Duration> {
        None
    }
    fn restart(&self, unit: &str) -> Result<(), String>;
    /// `systemctl --user start --no-block`: queues the start job and returns without waiting
    /// for the unit to finish.
    fn start_no_block(&self, unit: &str) -> Result<(), String>;
    /// A path whose bytes are the executable the unit's main process runs now
    /// (`/proc/<MainPID>/exe`, readable even when the release it came from was pruned), or
    /// `None` when the unit has no main process or the fake does not model one (sp-m9rruh).
    fn running_exe(&self, _unit: &str) -> Option<std::path::PathBuf> {
        None
    }
    /// Where each process in the unit's cgroup (else its main process) is executing from, as
    /// `/proc/<pid>/exe` resolves: empty when it has none or the fake does not model one.
    fn executables(&self, _unit: &str) -> Vec<std::path::PathBuf> {
        Vec::new()
    }
    /// `systemctl --user kill`: bypasses job control, for a unit that refuses a restart job.
    fn kill(&self, unit: &str) -> Result<(), String>;
    /// Names of the active units matching `glob` (`systemctl --user list-units
    /// --state=active --no-legend <glob>`), excluding a transient one (a `systemd-run`
    /// unit with no file of its own — `install::install`'s restart-all step must never
    /// touch one; DESIGN.md "install-tarball", the same exclusion `spira/activate.sh` made).
    fn list_active(&self, glob: &str) -> Result<Vec<String>, String>;
    /// `systemctl --user cat <unit>`: the merged unit text (base file plus every drop-in),
    /// whatever the instance's own run state — `intake::install`'s verify step reads this to
    /// confirm systemd actually shows the drop-in it just wrote (DESIGN.md "intake").
    fn cat(&self, unit: &str) -> Result<String, String>;
    /// `systemctl --user disable --now <unit>`: stop and disable in one call — sp-xtdqi-2,
    /// `activate::switch` retiring a unit whose template's gate has closed. Idempotent: a
    /// unit that was never enabled, or already stopped, is not an error.
    fn disable_now(&self, unit: &str) -> Result<(), String>;
    /// `systemctl --user is-enabled`: whether the unit is enabled to start on its own.
    fn is_enabled(&self, unit: &str) -> Result<bool, String>;
    /// `systemctl --user enable <unit>`.
    fn enable(&self, unit: &str) -> Result<(), String>;
    /// `systemctl --user enable --now <unit>`.
    fn enable_now(&self, unit: &str) -> Result<(), String>;
    /// Names of the failed units matching `glob`.
    fn list_failed(&self, _glob: &str) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }
    /// `systemctl --user reset-failed <unit>`: clears a start-limit hit so a restart is not refused.
    fn reset_failed(&self, _unit: &str) -> Result<(), String> {
        Ok(())
    }
}

/// `/proc/<pid>/exe` for the answer to `show -p MainPID --value`; `None` for no main process.
pub fn main_pid_exe(shown: &str) -> Option<std::path::PathBuf> {
    let pid: u32 = shown.trim().parse().ok()?;
    (pid > 0).then(|| std::path::PathBuf::from(format!("{}/{pid}/exe", system_paths::PROC)))
}

pub struct RealSystemctl {
    pub program: String,
    /// The generic per-call deadline, in `timeout` seconds.
    pub call_secs: String,
}

impl RealSystemctl {
    pub fn from_env() -> RealSystemctl {
        RealSystemctl {
            program: std::env::var("SPIRA_SYSTEMCTL")
                .ok()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "systemctl".into()),
            call_secs: spira_config::bounded::CALL_TIMEOUT_SECS.into(),
        }
    }

    fn run(&self, args: &[&str]) -> Result<String, String> {
        self.run_for(args, &self.call_secs)
    }

    fn run_for(&self, args: &[&str], secs: &str) -> Result<String, String> {
        let out = spira_config::bounded::bounded_for(&self.program, secs)
            .arg("--user")
            .args(args)
            .output()
            .map_err(|e| format!("cannot run {}: {e}", self.program))?;
        if !out.status.success() {
            return Err(format!(
                "{} --user {} failed ({}): {}",
                self.program,
                args.join(" "),
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).to_string())
    }
}

/// Parse `Key=Value` lines from `systemctl show -p ...`.
/// A systemd timespan as `systemctl show` prints it ("5s", "15min", "1min 30s", "100ms",
/// "infinity"). None for infinity or anything unparseable.
pub fn parse_timespan(v: &str) -> Option<std::time::Duration> {
    let v = v.trim();
    if v.is_empty() || v == "infinity" {
        return None;
    }
    let mut total = std::time::Duration::ZERO;
    for tok in v.split_whitespace() {
        let split = tok.find(|c: char| !c.is_ascii_digit() && c != '.')?;
        let (num, unit) = tok.split_at(split);
        let n: f64 = num.parse().ok()?;
        let secs = match unit {
            "us" | "usec" => n / 1_000_000.0,
            "ms" | "msec" => n / 1000.0,
            "s" | "sec" => n,
            "min" | "m" => n * 60.0,
            "h" | "hr" => n * 3600.0,
            "d" => n * 86400.0,
            _ => return None,
        };
        total += std::time::Duration::from_secs_f64(secs);
    }
    Some(total)
}

/// `RestartUSec` + `TimeoutStartUSec` from `systemctl show` text; None if either is infinite.
pub fn budget_from_show(text: &str) -> Option<std::time::Duration> {
    let (mut restart, mut start) = (None, None);
    for line in text.lines() {
        match line.split_once('=') {
            Some(("RestartUSec", v)) => restart = parse_timespan(v),
            Some(("TimeoutStartUSec", v)) => start = parse_timespan(v),
            _ => {}
        }
    }
    Some(restart? + start?)
}

/// `TimeoutStopUSec` + `TimeoutStartUSec` from `systemctl show` text: what a restart job may
/// take. None if either is infinite.
pub fn restart_budget_from_show(text: &str) -> Option<std::time::Duration> {
    let (mut stop, mut start) = (None, None);
    for line in text.lines() {
        match line.split_once('=') {
            Some(("TimeoutStopUSec", v)) => stop = parse_timespan(v),
            Some(("TimeoutStartUSec", v)) => start = parse_timespan(v),
            _ => {}
        }
    }
    Some(stop? + start?)
}

pub fn parse_show(text: &str) -> UnitState {
    let mut s = UnitState::default();
    for line in text.lines() {
        if let Some((k, v)) = line.split_once('=') {
            match k {
                "ActiveState" => s.active = v.to_string(),
                "Result" => s.result = v.to_string(),
                "Type" => s.kind = v.to_string(),
                _ => {}
            }
        }
    }
    s
}

impl Systemctl for RealSystemctl {
    fn daemon_reload(&self) -> Result<(), String> {
        self.run(&["daemon-reload"]).map(|_| ())
    }
    fn state(&self, unit: &str) -> Result<UnitState, String> {
        self.run(&[
            "show",
            unit,
            "-p",
            "ActiveState",
            "-p",
            "Result",
            "-p",
            "Type",
        ])
        .map(|t| parse_show(&t))
    }
    fn start_budget(&self, unit: &str) -> Option<std::time::Duration> {
        self.run(&["show", unit, "-p", "RestartUSec", "-p", "TimeoutStartUSec"])
            .ok()
            .and_then(|t| budget_from_show(&t))
    }
    fn running_exe(&self, unit: &str) -> Option<std::path::PathBuf> {
        main_pid_exe(&self.run(&["show", unit, "-p", "MainPID", "--value"]).ok()?)
    }
    fn executables(&self, unit: &str) -> Vec<std::path::PathBuf> {
        let show = |p: &str| {
            self.run(&["show", unit, "-p", p, "--value"])
                .ok()
                .map(|t| t.trim().to_string())
        };
        let mut pids: Vec<u32> = show("ControlGroup")
            .filter(|g| !g.is_empty())
            .and_then(|g| {
                std::fs::read_to_string(format!("{}{g}/cgroup.procs", system_paths::SYS_FS_CGROUP))
                    .ok()
            })
            .map(|t| t.lines().filter_map(|l| l.trim().parse().ok()).collect())
            .unwrap_or_default();
        if pids.is_empty() {
            pids = show("MainPID")
                .and_then(|p| p.parse().ok())
                .into_iter()
                .filter(|p| *p > 0)
                .collect();
        }
        exes_of(&pids)
    }
    fn start_no_block(&self, unit: &str) -> Result<(), String> {
        self.run(&["start", "--no-block", unit]).map(|_| ())
    }
    fn restart(&self, unit: &str) -> Result<(), String> {
        let budget = self
            .run(&[
                "show",
                unit,
                "-p",
                "TimeoutStopUSec",
                "-p",
                "TimeoutStartUSec",
            ])
            .ok()
            .and_then(|t| restart_budget_from_show(&t))
            .map(|b| b.min(MAX_UNIT_WAIT));
        match budget {
            Some(b) if b.as_secs_f64() > self.call_secs.parse::<f64>().unwrap_or(0.0) => self
                .run_for(&["restart", unit], &format!("{:.1}", b.as_secs_f64()))
                .map(|_| ()),
            _ => self.run(&["restart", unit]).map(|_| ()),
        }
    }
    fn kill(&self, unit: &str) -> Result<(), String> {
        self.run(&["kill", unit]).map(|_| ())
    }
    fn cat(&self, unit: &str) -> Result<String, String> {
        self.run(&["cat", unit])
    }
    fn disable_now(&self, unit: &str) -> Result<(), String> {
        self.run(&["disable", "--now", unit]).map(|_| ())
    }
    fn is_enabled(&self, unit: &str) -> Result<bool, String> {
        let out = spira_config::bounded::bounded_for(&self.program, &self.call_secs)
            .args(["--user", "is-enabled", unit])
            .output()
            .map_err(|e| format!("cannot run {}: {e}", self.program))?;
        let said = String::from_utf8_lossy(&out.stdout).trim().to_string();
        match said.as_str() {
            "enabled" | "enabled-runtime" | "static" | "alias" | "linked" | "generated" => Ok(true),
            "disabled" | "masked" | "not-found" | "indirect" | "" => Ok(false),
            other => Err(format!("{unit}: is-enabled said {other:?}")),
        }
    }
    fn enable(&self, unit: &str) -> Result<(), String> {
        self.run(&["enable", unit]).map(|_| ())
    }
    fn enable_now(&self, unit: &str) -> Result<(), String> {
        self.run(&["enable", "--now", unit]).map(|_| ())
    }
    fn reset_failed(&self, unit: &str) -> Result<(), String> {
        self.run(&["reset-failed", unit]).map(|_| ())
    }
    fn list_failed(&self, glob: &str) -> Result<Vec<String>, String> {
        let out = self.run(&[
            "list-units",
            "--state=failed",
            "--no-legend",
            "--plain",
            glob,
        ])?;
        Ok(out
            .lines()
            .filter_map(|l| l.split_whitespace().next())
            .map(String::from)
            .collect())
    }
    fn list_active(&self, glob: &str) -> Result<Vec<String>, String> {
        let out = self.run(&["list-units", "--state=active", "--no-legend", glob])?;
        let mut names = Vec::new();
        for line in out.lines() {
            let Some(unit) = line.split_whitespace().next() else {
                continue;
            };
            // A transient unit (systemd-run, e.g. spira-landing or spira-dwarf-*) has no unit
            // file of its own — restarting it re-execs whatever command line it was launched
            // with, which named files in the release being replaced (sp-hvtdj).
            let ufs = self
                .run(&["show", unit, "-p", "UnitFileState", "--value"])
                .unwrap_or_default();
            if ufs.trim() != "transient" {
                names.push(unit.to_string());
            }
        }
        Ok(names)
    }
}

#[cfg(test)]
mod main_pid_tests {
    use super::*;

    #[test_id(tlkj48g)]
    #[test]
    fn only_a_unit_with_a_main_process_has_a_running_executable() {
        assert_eq!(
            main_pid_exe("42\n"),
            Some(std::path::Path::new(system_paths::PROC).join("42/exe"))
        );
        for none in ["0\n", "", "not-a-pid"] {
            assert_eq!(main_pid_exe(none), None, "{none:?}");
        }
    }
}
