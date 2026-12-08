//! A host `testenv` run lives in its own transient systemd scope whose `RuntimeMaxSec` the run
//! keeps equal to its cap, so systemd stops the run and every descendant together.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// Set to the scope's unit name inside the scope: the re-exec guard, and the proof a pid owns it.
pub const IN_SCOPE_ENV: &str = "SPIRA_TESTENV_IN_SCOPE";

static STARTED: OnceLock<Instant> = OnceLock::new();

pub fn mark_start() {
    STARTED.get_or_init(Instant::now);
}

/// How long this process has been in its scope.
pub fn elapsed() -> Duration {
    STARTED.get_or_init(Instant::now).elapsed()
}

/// The flat bound a run with no waits behind it gets: its cap, a suite run's load wait, the slot
/// wait and the grace.
pub fn initial_bound(
    suite_cap: u64,
    gate_cap: u64,
    load_wait: u64,
    slot_wait: u64,
    deadline: Option<u64>,
) -> u64 {
    let cap = crate::cap::limit(suite_cap, gate_cap, deadline).secs;
    cap + if deadline.is_some() { 0 } else { load_wait } + slot_wait + crate::cap::GRACE
}

/// The caller's own cgroup limits, carried to the scope, which systemd places elsewhere.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Quota {
    pub cpu_percent: Option<u64>,
    pub memory_max: Option<String>,
}

fn cpu_percent(cpu_max: &str) -> Option<u64> {
    let mut f = cpu_max.split_whitespace();
    let (quota, period) = (
        f.next()?.parse::<u64>().ok()?,
        f.next()?.parse::<u64>().ok()?,
    );
    (period > 0 && quota > 0)
        .then(|| quota * 100 / period)
        .filter(|p| *p > 0)
}

/// Reads `cpu.max` and `memory.max` in `dir`; `max` and unreadable files mean no limit.
pub fn quota_in(dir: &Path) -> Quota {
    let read = |f: &str| {
        std::fs::read_to_string(dir.join(f))
            .ok()
            .map(|t| t.trim().to_string())
    };
    Quota {
        cpu_percent: read("cpu.max").and_then(|t| cpu_percent(&t)),
        memory_max: read("memory.max").filter(|m| m.parse::<u64>().is_ok()),
    }
}

/// The directory of the cgroup named by a `/proc/<pid>/cgroup` body, under `root`.
pub fn cgroup_dir(proc_cgroup: &str, root: &Path) -> Option<PathBuf> {
    let path = proc_cgroup.lines().find_map(|l| l.strip_prefix("0::"))?;
    Some(root.join(path.trim().trim_start_matches('/')))
}

pub fn own_quota() -> Quota {
    let file = format!("{}/self/cgroup", system_paths::PROC);
    std::fs::read_to_string(file)
        .ok()
        .and_then(|t| cgroup_dir(&t, Path::new(system_paths::SYS_FS_CGROUP)))
        .map(|d| quota_in(&d))
        .unwrap_or_default()
}

pub fn scope_argv(
    pid: u32,
    exe: &Path,
    args: &[String],
    bound_secs: u64,
    quota: &Quota,
) -> Vec<String> {
    let mut v: Vec<String> = ["systemd-run", "--user", "--scope", "--collect", "--quiet"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    v.push(format!(
        "--unit={}",
        ::runtime::units::testenv_run_scope_unit(pid)
    ));
    v.push(format!("--property=RuntimeMaxSec={bound_secs}s"));
    if let Some(p) = quota.cpu_percent {
        v.push(format!("--property=CPUQuota={p}%"));
    }
    if let Some(m) = &quota.memory_max {
        v.push(format!("--property=MemoryMax={m}"));
    }
    v.push("--".into());
    v.push(exe.to_string_lossy().into_owned());
    v.extend(args.iter().cloned());
    v
}

/// Whether this process is the one a scope was made for.
pub fn this_scope() -> Option<String> {
    let unit = ::runtime::units::testenv_run_scope_unit(std::process::id());
    (std::env::var(IN_SCOPE_ENV).ok()? == unit).then_some(unit)
}

pub fn confined() -> bool {
    std::env::var_os(IN_SCOPE_ENV).is_some_and(|v| !v.is_empty())
}

/// Replaces this process with itself inside its scope; returns only on failure.
pub fn confine(args: &[String], bound_secs: u64) -> String {
    use std::os::unix::process::CommandExt;
    let exe = match std::env::current_exe() {
        Ok(e) => e,
        Err(e) => return format!("cannot resolve this executable: {e}"),
    };
    let pid = std::process::id();
    let argv = scope_argv(pid, &exe, args, bound_secs, &own_quota());
    // batch-job: exec-replaces this process with the run itself, which is not awaited under a deadline
    let err = std::process::Command::new(&argv[0])
        .args(&argv[1..])
        .env(IN_SCOPE_ENV, ::runtime::units::testenv_run_scope_unit(pid))
        .exec();
    format!("cannot exec {}: {err}", argv[0])
}

static SET_FAILED: AtomicBool = AtomicBool::new(false);

/// Sets the scope's `RuntimeMaxSec`; `None` is `infinity`. A failure is said once and the run goes on.
pub fn set_limit(unit: &str, secs: Option<u64>) {
    set_limit_via("systemctl", unit, secs, &SET_FAILED, &|m| eprintln!("{m}"));
}

fn set_limit_via(
    program: &str,
    unit: &str,
    secs: Option<u64>,
    said: &AtomicBool,
    say: &dyn Fn(&str),
) {
    let value = secs.map_or("infinity".to_string(), |s| format!("{s}s"));
    let out = spira_config::bounded::bounded(program)
        .args(["--user", "set-property", "--runtime", unit])
        .arg(format!("RuntimeMaxSec={value}"))
        .output();
    let why = match out {
        Ok(o) if o.status.success() => return,
        Ok(o) => String::from_utf8_lossy(&o.stderr).trim().to_string(),
        Err(e) => e.to_string(),
    };
    if !said.swap(true, Ordering::SeqCst) {
        say(&format!(
            "testenv: cannot set RuntimeMaxSec on {unit}: {why}; the in-run cap still holds"
        ));
    }
}

/// Whether a run is to re-exec into its scope: a run (not a subcommand) with the key on, outside one.
pub fn wanted(is_run: bool, key_on: bool, guard_set: bool) -> bool {
    is_run && key_on && !guard_set
}

pub const BUS_VARS: [&str; 2] = ["XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS"];

#[derive(Debug, PartialEq, Eq)]
pub enum Start {
    NoScope,
    Reexec(u64),
    Refuse(String),
}

/// The decision `main` makes before the re-exec; a missing user bus refuses rather than runs unscoped.
pub fn start(
    is_run: bool,
    key_on: bool,
    guard_set: bool,
    bound: u64,
    env: &dyn Fn(&str) -> Option<String>,
) -> Start {
    if !wanted(is_run, key_on, guard_set) {
        return Start::NoScope;
    }
    let missing: Vec<&str> = BUS_VARS
        .into_iter()
        .filter(|k| env(k).is_none_or(|v| v.is_empty()))
        .collect();
    if missing.is_empty() {
        return Start::Reexec(bound);
    }
    Start::Refuse(format!(
        "batch: cannot start its scope: the caller has no user bus ({} unset or empty); run from an environment that carries the user bus, such as a dwarf session or a login shell",
        missing.join(" and ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(deadline: Option<u64>, quota: &Quota) -> Vec<String> {
        let bound = initial_bound(900, 300, 240, 600, deadline);
        scope_argv(
            4242,
            Path::new("bin/testenv"),
            &["--mode".into(), "serial".into(), "b".into()],
            bound,
            quota,
        )
    }

    #[test_id(tksu6j3)]
    #[test]
    fn a_suite_run_scope_is_bounded_by_cap_load_wait_slot_wait_and_grace() {
        let got = argv(None, &Quota::default());
        assert!(got.contains(&"--scope".to_string()));
        assert!(
            got.contains(&"--unit=spira-testenv-4242".to_string()),
            "{got:?}"
        );
        assert!(
            got.contains(&format!(
                "--property=RuntimeMaxSec={}s",
                900 + 240 + 600 + 60
            )),
            "{got:?}"
        );
        assert_eq!(
            &got[got.len() - 4..],
            ["bin/testenv", "--mode", "serial", "b"]
        );
        assert!(
            !got.iter()
                .any(|a| a.contains("CPUQuota") || a.contains("MemoryMax")),
            "{got:?}"
        );
    }

    #[test_id(twmodvt)]
    #[test]
    fn a_deadline_run_scope_gets_the_gate_cap_and_no_load_wait() {
        let got = argv(Some(120), &Quota::default());
        assert!(
            got.contains(&format!(
                "--property=RuntimeMaxSec={}s",
                300 + crate::cap::SETTLE + 600 + 60
            )),
            "{got:?}"
        );
    }

    #[test_id(tduk12r)]
    #[test]
    fn the_scope_carries_the_cpu_and_memory_limits_of_the_callers_cgroup() {
        let dir = testkit::TempDir::new("scope-cgroup");
        std::fs::write(dir.path().join("cpu.max"), "160000 100000\n").unwrap();
        std::fs::write(dir.path().join("memory.max"), "2147483648\n").unwrap();
        let got = argv(None, &quota_in(dir.path()));
        assert!(
            got.contains(&"--property=CPUQuota=160%".to_string()),
            "{got:?}"
        );
        assert!(
            got.contains(&"--property=MemoryMax=2147483648".to_string()),
            "{got:?}"
        );
    }

    #[test_id(t8gr7hx)]
    #[test]
    fn an_unlimited_cgroup_carries_no_limit_and_the_own_cgroup_path_comes_from_proc_self_cgroup() {
        let dir = testkit::TempDir::new("scope-cgroup-max");
        std::fs::write(dir.path().join("cpu.max"), "max 100000\n").unwrap();
        std::fs::write(dir.path().join("memory.max"), "max\n").unwrap();
        assert_eq!(quota_in(dir.path()), Quota::default());
        assert_eq!(
            cgroup_dir("0::/user.slice/x.scope\n", Path::new("root")),
            Some(PathBuf::from("root/user.slice/x.scope"))
        );
    }

    #[test_id(tmo9lsq)]
    #[test]
    fn a_run_is_scoped_only_when_the_key_is_on_and_it_is_not_already_in_one() {
        assert!(wanted(true, true, false));
        assert!(!wanted(false, true, false), "a subcommand is never scoped");
        assert!(!wanted(true, false, false), "the key is off");
        assert!(
            !wanted(true, true, true),
            "the guard stops a second re-exec"
        );
    }

    #[test_id(t1sotep)]
    #[test]
    fn a_failing_limit_set_is_said_once_and_a_working_one_never() {
        let said = AtomicBool::new(false);
        let lines = std::sync::Mutex::new(Vec::new());
        let say = |m: &str| lines.lock().unwrap().push(m.to_string());
        set_limit_via("true", "u", Some(5), &said, &say);
        assert!(lines.lock().unwrap().is_empty());
        for secs in [Some(5), None] {
            set_limit_via("testenv-no-such-systemctl", "u", secs, &said, &say);
        }
        let got = lines.lock().unwrap().clone();
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(got[0].contains("cannot set RuntimeMaxSec on u"), "{got:?}");
    }

    fn env_of<'a>(set: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| {
            set.iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| v.to_string())
        }
    }

    #[test_id(t1y8oxc)]
    #[test]
    fn a_wanted_scope_without_the_user_bus_refuses_naming_the_missing_variables_and_the_way_through(
    ) {
        let Start::Refuse(both) = start(true, true, false, 7, &env_of(&[])) else {
            panic!("no refusal")
        };
        assert!(
            both.contains("XDG_RUNTIME_DIR") && both.contains("DBUS_SESSION_BUS_ADDRESS"),
            "{both}"
        );
        assert!(
            both.contains("no user bus") && both.contains("dwarf session or a login shell"),
            "{both}"
        );
        let Start::Refuse(empty) = start(
            true,
            true,
            false,
            7,
            &env_of(&[("XDG_RUNTIME_DIR", ""), ("DBUS_SESSION_BUS_ADDRESS", "")]),
        ) else {
            panic!("no refusal")
        };
        assert!(
            empty.contains("XDG_RUNTIME_DIR") && empty.contains("DBUS_SESSION_BUS_ADDRESS"),
            "{empty}"
        );
        for (have, lack) in [
            ("XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS"),
            ("DBUS_SESSION_BUS_ADDRESS", "XDG_RUNTIME_DIR"),
        ] {
            let Start::Refuse(one) = start(true, true, false, 7, &env_of(&[(have, "x")])) else {
                panic!("no refusal")
            };
            assert!(one.contains(lack) && !one.contains(have), "{one}");
        }
    }

    #[test_id(t4libjl)]
    #[test]
    fn with_the_bus_present_or_no_scope_wanted_the_start_is_as_before() {
        let bus = [
            ("XDG_RUNTIME_DIR", "runtime-dir"),
            ("DBUS_SESSION_BUS_ADDRESS", "unix:path=/x"),
        ];
        assert_eq!(start(true, true, false, 7, &env_of(&bus)), Start::Reexec(7));
        assert_eq!(start(true, false, false, 7, &env_of(&[])), Start::NoScope);
        assert_eq!(start(true, true, true, 7, &env_of(&[])), Start::NoScope);
        assert_eq!(start(false, true, false, 7, &env_of(&[])), Start::NoScope);
    }
}
