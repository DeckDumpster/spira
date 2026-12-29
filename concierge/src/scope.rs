//! The unit the session's client runs in. It lives while any process is in it, so on Linux what an
//! earlier session left there keeps the name taken.

use crate::Said;

pub const UNIT: &str = "spira-concierge-session";

/// A scope there ends with the command it was made for, so nothing is ever left holding it.
#[cfg(target_os = "macos")]
pub fn free() -> Said<()> {
    Ok(())
}

/// What `systemctl` calls the state of a unit.
#[cfg(not(target_os = "macos"))]
#[derive(Clone, Copy, PartialEq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
enum State {
    Active,
    Activating,
    Deactivating,
    Failed,
    Inactive,
}

/// Moves what an earlier session left out of the scope, never signalling it; a scope with a client
/// in it is left alone.
#[cfg(not(target_os = "macos"))]
pub fn free() -> Said<()> {
    use crate::{call, seconds, stop};
    use std::io::BufRead as _;

    const MANAGER: [&str; 3] = [
        "org.freedesktop.systemd1",
        "/org/freedesktop/systemd1",
        "org.freedesktop.systemd1.Manager",
    ];
    let scope = format!("{UNIT}.scope");
    let state = || {
        let args = ["--user", "show", &scope, "-p", "ActiveState", "--value"];
        let o = call("systemctl", &args, 20).ok()?;
        let word = String::from_utf8_lossy(&o.stdout).trim().to_string();
        serde_json::from_value::<State>(word.into()).ok()
    };
    let reset = || drop(call("systemctl", &["--user", "reset-failed", &scope], 20));
    match state() {
        Some(State::Active | State::Activating | State::Deactivating) => {}
        Some(State::Failed) => {
            reset();
            return Ok(());
        }
        Some(State::Inactive) | None => return Ok(()),
    }
    let mut ask = vec!["--user", "call"];
    ask.extend(MANAGER);
    ask.extend(["GetUnitProcesses", "s", &scope]);
    let held = call("busctl", &ask, 20)
        .map(|o| members(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or_default();
    let client = |pid: &u32| spira_config::proc_table::name(*pid).as_deref() == Some("claude");
    if held.iter().any(client) {
        return Ok(());
    }
    let within = seconds("CONCIERGE_SCOPE_FREE_DEADLINE", 10.0);
    let path = format!(
        "/org/freedesktop/systemd1/unit/{}",
        scope.replace('-', "_2d").replace('.', "_2e")
    );
    let changes = format!("type='signal',path='{path}',member='PropertiesChanged'");
    let mut heard =
        spira_config::bounded::bounded_for("busctl", &format!("{}s", within.as_secs_f64()))
            .args(["--user", "monitor", "--match", &changes])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| stop(1, format!("busctl: {e}")))?;
    let moved = if held.is_empty() {
        let _ = call("systemctl", &["--user", "stop", &scope], 20);
        true
    } else {
        eprintln!(
            "concierge: {scope} holds no claude, only {} process(es) an earlier session left; moving them aside",
            held.len()
        );
        let aside = format!("spira-concierge-leftovers-{}.scope", crate::launch::uuid()?);
        let pids: Vec<String> = held.iter().map(u32::to_string).collect();
        let count = pids.len().to_string();
        let mut ask = vec!["--user", "--quiet", "call"];
        ask.extend(MANAGER);
        ask.extend(["StartTransientUnit", "ssa(sv)a(sa(sv))", &aside, "fail"]);
        ask.extend(["1", "PIDs", "au", &count]);
        ask.extend(pids.iter().map(String::as_str));
        ask.push("0");
        call("busctl", &ask, 20).is_ok_and(|o| o.status.success())
    };
    let freed = moved && {
        let mut lines = heard
            .stdout
            .take()
            .map(|o| std::io::BufReader::new(o).lines());
        loop {
            match state() {
                Some(State::Inactive) => break true,
                Some(State::Failed) => {
                    reset();
                    break true;
                }
                _ => {}
            }
            // The monitor ends at the deadline.
            if !matches!(lines.as_mut().and_then(Iterator::next), Some(Ok(_))) {
                break false;
            }
        }
    };
    // SAFETY: asks a child of this process, not yet waited for, to end.
    unsafe { libc::kill(heard.id() as libc::pid_t, libc::SIGTERM) };
    let _ = heard.wait();
    match (moved, freed) {
        (false, _) => Err(stop(
            1,
            format!("could not move the leftovers out of {scope}"),
        )),
        (_, false) => Err(stop(
            1,
            format!(
                "{scope} is still held after {} seconds",
                within.as_secs_f64()
            ),
        )),
        _ => Ok(()),
    }
}

/// The pids of a `GetUnitProcesses` answer: each follows its quoted cgroup path.
#[cfg(any(test, not(target_os = "macos")))]
fn members(answer: &str) -> Vec<u32> {
    answer
        .split('"')
        .collect::<Vec<_>>()
        .windows(2)
        .filter(|w| w[0].starts_with('/'))
        .filter_map(|w| w[1].split_whitespace().next()?.parse().ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t8jeif0)]
    #[test]
    fn a_scopes_members_are_the_pids_after_each_path() {
        let answer =
            "a(sus) 2 \"/u/a.scope\" 41 \"conmon --api 1\" \"/u/a.scope\" 42 \"sh /x 9\"\n";
        assert_eq!(members(answer), [41, 42]);
    }
}
