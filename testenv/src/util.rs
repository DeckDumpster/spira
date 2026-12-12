//! Small host readers: UTC timestamps, /proc/meminfo, /proc/stat, memory PSI, git.

use spira_config::bounded::Counted as _;
use std::path::Path;
use std::process::{Command, Stdio};

/// The directory under the scratch root that every podman child takes as `TMPDIR`, so its
/// image-copy scratch sits beside testenv's own and never falls to `/var/tmp`.
pub const PODMAN_TMP: &str = "podman-tmp";

/// How many podman commands this test process built: a run on another backend leaves it at zero.
#[cfg(test)]
pub static PODMAN_COMMANDS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// `podman` with `TMPDIR` under `scratch_root`, whatever environment the caller has.
pub fn podman_command(scratch_root: &Path) -> Result<Command, String> {
    #[cfg(test)]
    PODMAN_COMMANDS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let tmp = scratch_root.join(PODMAN_TMP);
    std::fs::create_dir_all(&tmp)
        .map_err(|e| format!("cannot make podman's TMPDIR {}: {e}", tmp.display()))?;
    // batch-job: podman runs for as long as its work does
    let mut c = Command::new("podman");
    c.env("TMPDIR", tmp);
    Ok(c)
}

/// [`podman_command`] on the root the config file declares; unset or relative refuses.
pub fn podman_command_from_env() -> Result<Command, String> {
    podman_command(&crate::worktree::scratch_root_declared()?)
}

/// `YYYY-MM-DDTHH:MM:SSZ` for a Unix epoch (proleptic Gregorian, UTC).
pub fn iso_utc(epoch: u64) -> String {
    let days = (epoch / 86_400) as i64;
    let rem = epoch % 86_400;
    let (h, m, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if mo <= 2 { y + 1 } else { y };
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{m:02}:{s:02}Z")
}

/// A `/proc/meminfo` field in kB.
pub fn meminfo_kb(text: &str, key: &str) -> Option<u64> {
    text.lines().find_map(|l| {
        let rest = l.strip_prefix(key)?.strip_prefix(':')?;
        rest.split_whitespace().next()?.parse().ok()
    })
}

/// `(total, idle)` jiffies from the aggregate `cpu ` line of `/proc/stat` (idle = idle + iowait).
pub fn cpu_jiffies(text: &str) -> Option<(u64, u64)> {
    let l = text.lines().find(|l| l.starts_with("cpu "))?;
    let v: Vec<u64> = l
        .split_whitespace()
        .skip(1)
        .filter_map(|x| x.parse().ok())
        .collect();
    if v.len() < 5 {
        return None;
    }
    Some((v.iter().sum(), v[3] + v[4]))
}

pub fn cpu_busy_pct(a: (u64, u64), b: (u64, u64)) -> Option<u64> {
    let dt = b.0.checked_sub(a.0)?;
    let di = b.1.checked_sub(a.1)?;
    (dt > 0).then(|| 100 * (dt.saturating_sub(di)) / dt)
}

/// `some avg10=` from `/proc/pressure/memory`.
pub fn psi_some_avg10(text: &str) -> Option<f64> {
    let l = text.lines().find(|l| l.starts_with("some"))?;
    l.split_whitespace()
        .find_map(|f| f.strip_prefix("avg10=")?.parse().ok())
}

pub fn read(path: &str) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

/// `command -v <name>` over `path` (a PATH value): the first executable `<dir>/<name>`.
/// Harness scripts and Spira tools are found this way — on the launcher's PATH (sp-gypjk) —
/// never joined under the harness directory.
pub fn which_in(path: &str, name: &str) -> Option<std::path::PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    std::env::split_paths(path).map(|d| d.join(name)).find(|p| {
        std::fs::metadata(p)
            .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    })
}

pub fn nproc() -> u32 {
    std::thread::available_parallelism()
        .map(|n| n.get() as u32)
        .unwrap_or(1)
}

/// `git -C <dir> <args>`: trimmed stdout on success. Never inherits a caller's GIT_DIR.
pub fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    // batch-job: part of a testenv trial, which is bounded by the trial deadline, not per call
    let o = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .stdin(Stdio::null())
        .counted()
        .output()
        .map_err(|e| format!("git: {e}"))?;
    if o.status.success() {
        Ok(String::from_utf8_lossy(&o.stdout).trim_end().to_string())
    } else {
        Err(String::from_utf8_lossy(&o.stderr).trim().to_string())
    }
}

/// `git -C <dir> <args>` bounded to 5s: untrimmed stdout, or Git's own error line. Never inherits a
/// caller's GIT_DIR, which would override `-C` and read another repository.
pub fn git_bounded(dir: &Path, args: &[&str]) -> Result<String, String> {
    let o = spira_config::bounded::bounded("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if o.status.success() {
        return Ok(String::from_utf8_lossy(&o.stdout).into_owned());
    }
    Err(git_failure(
        o.status.code(),
        &String::from_utf8_lossy(&o.stderr),
    ))
}

/// Why a bounded git call failed; 124 is `timeout`'s own status.
fn git_failure(code: Option<i32>, stderr: &str) -> String {
    if code == Some(124) {
        return "git timed out after 5s".to_string();
    }
    let mut lines = stderr.lines().filter(|l| !l.trim().is_empty());
    let first = lines.clone().next();
    lines
        .find(|l| l.starts_with("fatal:") || l.starts_with("error:"))
        .or(first)
        .map(str::to_string)
        .unwrap_or_else(|| match code {
            Some(c) => format!("git exited {c}"),
            None => "git was killed by a signal".to_string(),
        })
}

pub fn hostname() -> String {
    std::fs::read_to_string(format!("{}/kernel/hostname", system_paths::PROC_SYS))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("HOSTNAME").ok())
        .unwrap_or_else(|| "unknown-host".into())
}

/// Close every fd ≥ 3 in the child before it execs. This process's OWN fds are already
/// close-on-exec (Rust's std opens them that way), but a caller's lock fd this process
/// never opened itself — inherited from a bash caller's `exec 9>…` with no O_CLOEXEC, or
/// from any process up the chain that spawned this one — carries none of that protection,
/// and `podman run`'s conmon (or a cargo build's auto-started sccache server) daemonizes
/// and would hold it forever (sp-ohwg7). `close_range` is the fast path; a kernel too old
/// for it (< 5.9) falls back to `fcntl(F_SETFD)` per fd. Only async-signal-safe calls run
/// between fork and exec.
pub fn close_inherited_fds(cmd: &mut std::process::Command) {
    use std::os::unix::process::CommandExt;
    unsafe {
        cmd.pre_exec(cloexec_above_stderr);
    }
}

/// Detach a child: own session, and no inherited fd past stderr, so it never holds a
/// caller's `$(...)` pipe or a suite's lock fd.
pub(crate) fn detach(cmd: &mut std::process::Command) {
    use std::os::unix::process::CommandExt;
    // SAFETY: `detach_hook` makes only async-signal-safe calls between fork and exec.
    unsafe {
        cmd.pre_exec(detach_hook);
    }
}

pub(crate) fn detach_hook() -> std::io::Result<()> {
    // SAFETY: setsid is async-signal-safe and touches only this process.
    unsafe { libc::setsid() };
    cloexec_above_stderr()
}

/// The pre-exec hook [`close_inherited_fds`] installs: only async-signal-safe calls.
pub fn cloexec_above_stderr() -> std::io::Result<()> {
    const CLOSE_RANGE_CLOEXEC: libc::c_uint = 1 << 2;
    // SAFETY: close_range and fcntl take integers and touch only this process's fd table.
    unsafe {
        let r = libc::syscall(
            libc::SYS_close_range,
            3u32,
            libc::c_uint::MAX,
            CLOSE_RANGE_CLOEXEC,
        );
        if r != 0 {
            for fd in 3..4096 {
                libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tuocoa8)]
    #[test]
    fn iso_utc_matches_date() {
        assert_eq!(iso_utc(0), "1970-01-01T00:00:00Z");
        // date -u -d @1790000000 +%Y-%m-%dT%H:%M:%SZ
        assert_eq!(iso_utc(1_790_000_000), "2026-09-21T14:13:20Z");
        assert_eq!(iso_utc(951_782_400), "2000-02-29T00:00:00Z");
    }

    #[test_id(tuo68c7)]
    #[test]
    fn proc_readers() {
        let mi = "MemTotal:       65000000 kB\nMemAvailable:   32000000 kB\n";
        assert_eq!(meminfo_kb(mi, "MemAvailable"), Some(32_000_000));
        assert_eq!(meminfo_kb(mi, "Mem"), None);
        let a = cpu_jiffies("cpu  100 0 100 700 100 0 0 0 0 0\ncpu0 1 1 1 1 1\n").unwrap();
        assert_eq!(a, (1000, 800));
        assert_eq!(cpu_busy_pct(a, (2000, 1300)), Some(50));
        assert_eq!(cpu_busy_pct(a, a), None);
        assert_eq!(
            psi_some_avg10("some avg10=12.50 avg60=1.00 avg300=0.00 total=1\nfull avg10=0.00\n"),
            Some(12.5)
        );
    }
}

/// `podman run` treats an inherited `LISTEN_FDS` as fds to preserve into the container, which
/// breaks its libpod database when the caller is a socket-activated service.
pub fn drop_activation_env() {
    for k in [
        "LISTEN_FDS",
        "LISTEN_PID",
        "LISTEN_FDNAMES",
        "LISTEN_PIDFDID",
    ] {
        std::env::remove_var(k);
    }
}

#[cfg(test)]
mod activation_env_tests {
    #[test_id(t553aiw)]
    #[test]
    fn socket_activation_variables_are_dropped() {
        let _env = testkit::env(&[("LISTEN_FDS", Some("1"))]);
        super::super::drop_activation_env();
        assert!(std::env::var_os("LISTEN_FDS").is_none());
    }
}

#[cfg(test)]
mod git_failure_tests {
    use super::git_failure;

    #[test_id(t0qj9bi)]
    #[test]
    fn a_git_failure_is_named_by_its_error_line_and_a_timeout_by_the_timeout() {
        let noisy = "warning: w\nfatal: not a git repository\n";
        assert_eq!(git_failure(Some(128), noisy), "fatal: not a git repository");
        assert_eq!(git_failure(Some(124), noisy), "git timed out after 5s");
        assert_eq!(git_failure(Some(1), "\nodd\n"), "odd");
        assert_eq!(git_failure(Some(1), ""), "git exited 1");
    }
}
