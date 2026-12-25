//! Which processes are, or hold, a Concierge.

use std::path::Path;

use spira_config::proc_table;

use crate::{record, tmux::Tmux, var, Site};

const CLIENT: &str = "claude";

fn argv(cmdline: &[u8]) -> Vec<String> {
    cmdline
        .split(|b| *b == 0)
        .map(|a| String::from_utf8_lossy(a).into_owned())
        .collect()
}

fn is_client(argv0: &str) -> bool {
    argv0.rsplit('/').next() == Some(CLIENT)
}

/// The client that holds session `id`: it keeps the transcript open for as long as it runs, and
/// need not have the id among its arguments. A reader of the transcript is no client.
pub fn of_session(s: &Site, id: &str) -> Option<u32> {
    let transcript = record::transcript(s, id)?.canonicalize().ok()?;
    let all: Vec<u32> = proc_table::cmdlines()
        .into_iter()
        .filter(|(_, c)| argv(c).first().is_some_and(|a| is_client(a)))
        .map(|(pid, _)| pid)
        .filter(|pid| proc_table::open_files(*pid).is_ok_and(|files| files.contains(&transcript)))
        .collect();
    // A child has its parent's name and files until it becomes the program it was started for.
    let child = |pid: &u32| proc_table::info(*pid).is_none_or(|i| all.contains(&i.parent));
    all.iter().copied().find(|pid| !child(pid))
}

/// Every process but this one that has `file` open.
pub fn of_file(file: &Path) -> Vec<u32> {
    let Ok(file) = file.canonicalize() else {
        return Vec::new();
    };
    let mut all = proc_table::all();
    all.retain(|pid| {
        *pid != std::process::id()
            && proc_table::open_files(*pid).is_ok_and(|files| files.contains(&file))
    });
    all
}

/// Clients that answer to the session's Remote Control name outside its own tmux server.
pub fn strays(s: &Site) -> Vec<u32> {
    let managed = under(&panes(s));
    let named = |argv: &[String]| {
        argv.windows(2)
            .any(|w| w[0] == "--remote-control" && w[1] == s.session)
    };
    proc_table::cmdlines()
        .into_iter()
        .filter(|(_, c)| named(&argv(c)))
        .map(|(pid, _)| pid)
        .filter(|pid| !managed.contains(pid))
        .collect()
}

fn panes(s: &Site) -> Vec<u32> {
    let said = Tmux::of(s).panes("#{pane_pid}");
    said.iter().filter_map(|p| p.trim().parse().ok()).collect()
}

/// `roots` and everything they started. A pane's process may be what runs the client, not the
/// client itself.
fn under(roots: &[u32]) -> Vec<u32> {
    let parents: Vec<(u32, u32)> = proc_table::all()
        .into_iter()
        .filter_map(|pid| Some((pid, proc_table::info(pid)?.parent)))
        .collect();
    let mut found = roots.to_vec();
    let mut next = 0;
    while let Some(of) = found.get(next).copied() {
        let started = parents.iter().filter(|(_, parent)| *parent == of);
        let new: Vec<u32> = started
            .map(|(pid, _)| *pid)
            .filter(|pid| !found.contains(pid))
            .collect();
        found.extend(new);
        next += 1;
    }
    found
}

/// What must end for the session to have ended, and when each began: its panes' own processes and
/// every client under them. What a client left running is not waited for.
pub fn of_panes(s: &Site) -> Vec<(u32, u64)> {
    let panes = panes(s);
    let mut all = under(&panes);
    all.retain(|pid| {
        panes.contains(pid)
            || proc_table::cmdline(*pid).is_ok_and(|c| is_client(&argv(&c).swap_remove(0)))
    });
    all.into_iter()
        .filter_map(|pid| Some((pid, proc_table::info(pid)?.start)))
        .collect()
}

/// The terminal `pid` runs on.
pub fn tty(pid: u32) -> Option<String> {
    let said = ps(pid, "tty=")?;
    // Linux and macOS each have their own mark for none.
    (!said.is_empty() && !said.starts_with('?')).then_some(said)
}

pub fn ps(pid: u32, columns: &str) -> Option<String> {
    let o = crate::call("ps", &["-o", columns, "-p", &pid.to_string()], 10).ok()?;
    Some(String::from_utf8_lossy(&o.stdout).trim().to_string())
}

/// The nearest ancestor that is a client, with its program; an error at the pid that could not
/// be read.
pub fn claude_ancestor() -> Result<Option<(u32, String)>, u32> {
    let mut pid = std::os::unix::process::parent_id();
    let elsewhere = var("CONCIERGE_PROC");
    while pid > 1 {
        let read = match &elsewhere {
            Some(root) => recorded(Path::new(root), pid),
            None => proc_table::info(pid).map(|i| {
                let argv0 = proc_table::cmdline(pid).map(|c| argv(&c).swap_remove(0));
                (i.parent, argv0.unwrap_or_default())
            }),
        };
        let (parent, argv0) = read.ok_or(pid)?;
        if is_client(&argv0) {
            return Ok(Some((pid, argv0)));
        }
        pid = parent;
    }
    Ok(None)
}

/// `pid`'s parent and program from a directory laid out as Linux lays out `/proc`.
fn recorded(root: &Path, pid: u32) -> Option<(u32, String)> {
    let dir = root.join(pid.to_string());
    let stat = std::fs::read_to_string(dir.join("stat")).ok()?;
    let parent = stat.rsplit_once(") ")?.1.split(' ').nth(1)?.parse().ok()?;
    let argv0 = argv(&std::fs::read(dir.join("cmdline")).ok()?).swap_remove(0);
    Some((parent, argv0))
}
