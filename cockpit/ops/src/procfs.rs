//! Shared process-table reads for `layout` and `rebuild`. No subprocess spawned for any of
//! these — `pgrep`/`ps` get slow and drop requests under load, and a caller of the bash
//! equivalent (`proc_start`, reached through `ps -o etimes=`) once respawned its subject
//! 2212 times in 70 minutes on failed probes alone when `ps` stopped answering in time. A
//! direct read cannot be starved the same way a forked `ps` can.

#[cfg(not(target_os = "macos"))]
use std::fs;

/// argv of `pid`, or `None` if it cannot be read (process gone, or no permission).
pub fn cmdline(pid: i32) -> Option<Vec<String>> {
    let raw = spira_config::proc_table::cmdline(u32::try_from(pid).ok()?).ok()?;
    if raw.is_empty() {
        return None;
    }
    Some(
        raw.split(|&b| b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| String::from_utf8_lossy(s).into_owned())
            .collect(),
    )
}

/// The parent pid of `pid`. `None` if unreadable.
pub fn ppid(pid: i32) -> Option<i32> {
    let seen = spira_config::proc_table::info(u32::try_from(pid).ok()?)?;
    i32::try_from(seen.parent).ok()
}

/// Every pid there is.
pub fn all_pids() -> Vec<i32> {
    let all = spira_config::proc_table::all().into_iter();
    all.filter_map(|p| i32::try_from(p).ok()).collect()
}

/// The immediate children of `pid` (what `pgrep -P <pid>` prints), from the pid's own
/// `task/<tid>/children` lists, not a scan of the process table.
pub fn children_of(pid: i32) -> Vec<i32> {
    spira_config::bounded::children(pid as u32)
        .into_iter()
        .map(|c| c as i32)
        .collect()
}

/// How many currently-running processes have `root` anywhere in their ancestor chain. The
/// IO (a full `/proc` walk for every pid's ppid) lives here; the walk itself is
/// `crate::tmux::descendants_of`, shared with that module's own (synthetic-table) tests.
pub fn descendant_count(root: i32) -> usize {
    let pairs: Vec<(u32, u32)> = all_pids()
        .into_iter()
        .filter_map(|p| ppid(p).map(|pp| (p as u32, pp as u32)))
        .collect();
    crate::tmux::descendants_of(root as u32, &pairs)
}

/// The inode of the LISTENING unix socket bound to `path`. The IO (reading `/proc/net/unix`)
/// lives here; the parse itself is `crate::tmux::find_listening_inode`, shared so the parse
/// logic is tested once and used identically by every caller that needs it with different
/// input (a real read here, a synthetic table in that module's own tests).
#[cfg(not(target_os = "macos"))]
fn listening_socket_inode(path: &str) -> Option<String> {
    let net_unix = fs::read_to_string(format!("{}/net/unix", system_paths::PROC)).ok()?;
    crate::tmux::find_listening_inode(&net_unix, path)
}

/// The pid holding the LISTENING unix socket at `path` — by inode, never by pattern.
/// `pgrep -f tmux` matches this program's own argv and every attached client; a `pkill -f`
/// on that basis once killed the shell that invoked it
/// (law: never pgrep/pkill -f on the pattern alone). Exactly one process can hold a
/// listening socket's inode open, found by scanning every pid's open fds for it.
#[cfg(target_os = "macos")]
pub fn listening_socket_holder(path: &str) -> Option<i32> {
    use spira_config::proc_table::{listening, Listening};
    let want = Listening::Unix(path.into());
    let holds = |p: &i32| u32::try_from(*p).is_ok_and(|p| listening(p).contains(&want));
    all_pids().into_iter().find(holds)
}

/// The same, by the socket's inode in `/proc`.
#[cfg(not(target_os = "macos"))]
pub fn listening_socket_holder(path: &str) -> Option<i32> {
    let inode = listening_socket_inode(path)?;
    let needle = format!("socket:[{inode}]");
    for pid in all_pids() {
        let fd_dir = format!("{}/{pid}/fd", system_paths::PROC);
        let Ok(rd) = fs::read_dir(&fd_dir) else {
            continue;
        };
        for ent in rd.flatten() {
            if let Ok(target) = fs::read_link(ent.path()) {
                if target.to_string_lossy() == needle {
                    return Some(pid);
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t0wfsoy)]
    #[test]
    fn cmdline_of_pid_1_is_readable_or_permission_denied_not_a_panic() {
        // pid 1 always exists on a real kernel; this just proves the function does not
        // panic either way (permission may or may not be granted in a test sandbox).
        let _ = cmdline(1);
    }

    #[cfg(target_os = "linux")]
    #[test_id(ts3bz9q)]
    #[test]
    fn children_of_reads_only_the_pids_own_task_files() {
        let tasks = || {
            fs::read_dir(format!("{}/self/task", system_paths::PROC))
                .unwrap()
                .count() as u64
        };
        let ceiling = tasks();
        let before = runtime::ports::thread_read_calls().expect("thread io is readable");
        let _ = children_of(std::process::id() as i32);
        let reads = runtime::ports::read_calls_since(before).unwrap();
        let ceiling = ceiling.max(tasks());
        let bound = 2 * ceiling;
        assert!(
            reads <= bound,
            "{reads} reads, bound {bound} (two per task file: data and EOF)"
        );
    }

    #[test_id(t642fw2)]
    #[test]
    fn ppid_of_pid_1_is_zero_or_none() {
        // pid 1's parent is PID 0 (not a real process) or unreadable — either way, never a
        // crash, and never confused for a real ancestor by descendant_count's root check.
        let p = ppid(1);
        assert!(p.is_none() || p == Some(0));
    }
}
