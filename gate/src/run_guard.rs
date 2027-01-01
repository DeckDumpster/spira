//! `gate run-guard`: removes one `grafana-load.sh` run's containers when that run's process ends,
//! however it ends.
//!
//! `watch` waits on the run's pidfd. `client` is the run's container client: a `run` holds a
//! shared lock, so the watch removes what there is at once, waits for a start already asked for
//! and removes again; a later one is refused. Both move to a systemd scope of their own where
//! there is a user manager, so ending the run's unit does not end them.

use crate::alert_drill::Client;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const USAGE: &str = "usage: gate run-guard exe
       gate run-guard watch <dir> <pid> <log> <load-name> <drill-name> <remove-words> <start-secs> -- <client>
       gate run-guard client <dir> <start-secs> <client-words> <client> <args>...";
/// Longer than any run: past it the run is taken to be stuck and is left alone, said in the log.
const RUN_SECS: u64 = 6 * 3600;
/// How much longer than a start's own limit the watch waits for it.
const START_SPARE_SECS: u64 = 30;
const CALL_SECS: u64 = 30;
/// A full, slow disk takes most of a minute per container; a removal cut off leaves it behind.
const REMOVE_SECS: u64 = 600;
const LIST_ATTEMPTS: u32 = 3;
/// What `docker run` itself exits with when it starts nothing.
const REFUSED: i32 = 125;

/// The file whose lock a start holds; gone once the run is over.
fn starts(dir: &Path) -> PathBuf {
    dir.join("starts")
}

/// Present when the run's helpers can leave its cgroup.
fn scoped(dir: &Path) -> PathBuf {
    dir.join("scoped")
}

/// Where the user manager listens, for a caller whose environment does not say: a gate step's
/// does not.
pub(crate) fn user_runtime_dir() -> Option<String> {
    if std::env::var_os("XDG_RUNTIME_DIR").is_some() {
        return None;
    }
    // SAFETY: getuid takes nothing and cannot fail.
    let uid = unsafe { libc::getuid() };
    let dir = format!("{}/user/{uid}", system_paths::RUN);
    Path::new(&dir).join("bus").exists().then_some(dir)
}

/// `args` in a scope of its own, under the environment this process has.
fn in_own_scope(args: &[&str]) -> std::process::Command {
    // batch-job: exec-replaced or probed under systemd's own reply timeout
    let mut c = std::process::Command::new("systemd-run");
    c.args(["--user", "--scope", "--quiet", "--collect", "--"]);
    if let Some(dir) = user_runtime_dir() {
        c.env("XDG_RUNTIME_DIR", dir)
            .args(["env", "-u", "XDG_RUNTIME_DIR"]);
    }
    c.args(args);
    c
}

/// Err is why nothing here can leave the run's unit.
fn user_manager() -> Result<(), String> {
    if cfg!(target_os = "macos") {
        return Err("a Mac has no scopes".into());
    }
    let out = in_own_scope(&["true"])
        .output()
        .map_err(|e| format!("systemd-run: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&out.stderr);
    Err(said.trim().lines().last().unwrap_or("").to_string())
}

/// Out of the run's process group, so that a kill of the group is not a kill of this.
fn leave_the_group() {
    // SAFETY: setpgid on this process takes no pointer; a failure leaves the group as it was.
    unsafe { libc::setpgid(0, 0) };
}

/// Takes the lock, or says why not once `within` has passed.
fn lock(file: &File, operation: libc::c_int, within: Duration) -> Result<(), String> {
    let held = file.try_clone().map_err(|e| e.to_string())?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        // SAFETY: flock takes a descriptor this thread owns.
        let rc = unsafe { libc::flock(held.as_raw_fd(), operation) };
        let _ = tx.send(match rc {
            0 => Ok(()),
            _ => Err(std::io::Error::last_os_error().to_string()),
        });
    });
    rx.recv_timeout(within)
        .map_err(|_| format!("the lock was not free within {}s", within.as_secs()))?
}

/// The run's process, held so that its end is an event; `None` when it has already ended.
fn process(pid: u32) -> Result<Option<OwnedFd>, String> {
    match spira_provider_sdk::host::exit_fd(pid) {
        Ok(fd) => Ok(Some(fd)),
        Err(e) if e.raw_os_error() == Some(libc::ESRCH) => Ok(None),
        Err(e) => Err(format!("cannot watch process {pid}: {e}")),
    }
}

/// True once the process ends; false if `within` passes first.
fn ended(process: &OwnedFd, within: Duration) -> Result<bool, String> {
    let until = Instant::now() + within;
    loop {
        let ms = until.saturating_duration_since(Instant::now()).as_millis();
        let mut p = libc::pollfd {
            fd: process.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one pollfd, owned by this frame.
        let n = unsafe { libc::poll(&mut p, 1, ms.min(i32::MAX as u128) as i32) };
        if n >= 0 {
            return Ok(n > 0);
        }
        let e = std::io::Error::last_os_error();
        if e.kind() != std::io::ErrorKind::Interrupted {
            return Err(format!("poll: {e}"));
        }
    }
}

struct Run<'a> {
    client: Client<'a>,
    remove: Vec<&'a str>,
    load: &'a str,
    drill: &'a str,
}

impl Run<'_> {
    /// Asks again after a refusal: with no listing nothing is removed.
    fn listed(&self) -> Result<Vec<String>, String> {
        let mut listed = self.list();
        for _ in 1..LIST_ATTEMPTS {
            if listed.is_ok() {
                break;
            }
            listed = self.list();
        }
        listed
    }

    fn list(&self) -> Result<Vec<String>, String> {
        let mut found = Vec::new();
        for filter in [
            format!("name=^{}$", self.load),
            format!("name=^{}-", self.drill),
        ] {
            let args = ["ps", "-a", "--filter", &filter, "--format", "{{.Names}}"];
            let said = self.client.call(CALL_SECS, &args, "")?;
            found.extend(said.split_whitespace().map(str::to_string));
        }
        found.sort();
        found.dedup();
        Ok(found)
    }

    /// Removes every container of the run, naming on `log` each that stays.
    fn remove_all(&self, log: &mut dyn Write) {
        let listed = match self.listed() {
            Ok(l) => l,
            Err(why) => {
                let _ = writeln!(
                    log,
                    "run-guard: could not list the containers of {}: {why}",
                    self.load
                );
                return;
            }
        };
        // A drill's Grafana goes before the store whose network namespace it holds.
        let store = |n: &String| {
            n.strip_prefix(self.drill)
                .is_some_and(|part| part.starts_with("-v"))
        };
        let (stores, others): (Vec<String>, Vec<String>) = listed.into_iter().partition(store);
        for wave in [others, stores] {
            let kept = remove_wave(&wave, |name, secs| {
                self.client.remove(&self.remove, name, secs)
            });
            for why in kept {
                let _ = writeln!(log, "run-guard: {why}");
            }
        }
    }
}

/// Removes the containers together, each under `REMOVE_SECS`; returns why each that stays did.
fn remove_wave(
    names: &[String],
    remove: impl Fn(&str, u64) -> Result<(), String> + Sync,
) -> Vec<String> {
    let remove = &remove;
    std::thread::scope(|s| {
        let removing: Vec<_> = names
            .iter()
            .map(|name| s.spawn(move || remove(name, REMOVE_SECS).err()))
            .collect();
        removing
            .into_iter()
            .filter_map(|r| r.join().unwrap_or_default())
            .collect()
    })
}

fn watch(argv: &[String]) -> Result<(), String> {
    let at = argv.iter().position(|a| a == "--").ok_or(USAGE)?;
    let (words, client) = (&argv[..at], &argv[at + 1..]);
    let (words, already) = match words.split_last() {
        Some((last, rest)) if last == "--scoped" => (rest, true),
        _ => (words, false),
    };
    let [dir, pid, log, load, drill, remove, start_secs] = words else {
        return Err(USAGE.into());
    };
    if client.is_empty() {
        return Err(USAGE.into());
    }
    let dir = Path::new(dir);
    leave_the_group();
    // The run's working directory may be removed before it ends, and podman then refuses to start.
    std::env::set_current_dir("/").map_err(|e| format!("/: {e}"))?;
    let start_secs: u64 = start_secs
        .parse()
        .map_err(|e| format!("start-secs {start_secs}: {e}"))?;
    let manager = match already {
        true => Ok(()),
        false => user_manager(),
    };
    if let Err(why) = &manager {
        eprintln!("run-guard: no systemd user manager ({why}); ending this run's unit would end the guard with it");
    }
    if !already && manager.is_ok() {
        std::fs::write(scoped(dir), "").map_err(|e| e.to_string())?;
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let exe = exe.to_str().ok_or("the gate binary's path is not UTF-8")?;
        let mut again = vec![exe, "run-guard", "watch"];
        again.extend(words.iter().map(String::as_str));
        again.extend(["--scoped", "--"]);
        again.extend(client.iter().map(String::as_str));
        return Err(format!("systemd-run: {}", in_own_scope(&again).exec()));
    }
    let pid: u32 = pid.parse().map_err(|e| format!("pid {pid}: {e}"))?;
    let append = |path: &str| {
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map_err(|e| format!("{path}: {e}"))
    };
    let mut log = append(log)?;
    let held = OpenOptions::new()
        .create(true)
        .append(true)
        .open(starts(dir))
        .map_err(|e| e.to_string())?;
    let running = process(pid)?;
    // The run reads this line, and its own pipes must not wait on the watch.
    println!("ready");
    std::io::stdout().flush().map_err(|e| e.to_string())?;
    let null = OpenOptions::new()
        .write(true)
        .open(system_paths::DEV_NULL)
        .map_err(|e| e.to_string())?;
    // SAFETY: both descriptors are open; dup2 replaces the standard ones.
    unsafe {
        libc::dup2(null.as_raw_fd(), libc::STDOUT_FILENO);
        libc::dup2(log.as_raw_fd(), libc::STDERR_FILENO);
    }
    if let Some(running) = running {
        if !ended(&running, Duration::from_secs(RUN_SECS))? {
            return Err(format!(
                "run {pid} still alive after {RUN_SECS}s; its containers are no longer guarded"
            ));
        }
    }
    // Gone before anything is listed: a start asked for from here on finds no run.
    let _ = std::fs::remove_file(starts(dir));
    let run = Run {
        client: Client { argv: client },
        remove: remove.split_whitespace().collect(),
        load,
        drill,
    };
    run.remove_all(&mut log);
    let within = Duration::from_secs(start_secs + START_SPARE_SECS);
    if let Err(why) = lock(&held, libc::LOCK_EX, within) {
        let _ = writeln!(log, "run-guard: a start of run {pid} is still going: {why}");
    }
    run.remove_all(&mut log);
    Ok(())
}

/// The client's `run`, holding the run's start lock; refused once the run is over. The client
/// stays in this process's group and dies with it, so a caller's deadline reaches it.
fn start(dir: &Path, secs: u64, command: &[String]) -> Result<i32, String> {
    leave_the_group();
    let refused = || {
        eprintln!("run-guard: the run is over; starting no container");
        Ok(REFUSED)
    };
    let Ok(held) = File::open(starts(dir)) else {
        return refused();
    };
    let within = Duration::from_secs(secs);
    lock(&held, libc::LOCK_SH, within)?;
    if !starts(dir).exists() {
        return refused();
    }
    // batch-job: waited for on its pidfd below, under the caller's start limit
    let mut c = std::process::Command::new(&command[0]);
    c.args(&command[1..]);
    // SAFETY: prctl is async-signal-safe and touches no memory of the parent.
    unsafe {
        c.pre_exec(|| {
            spira_provider_sdk::host::die_with_parent();
            Ok(())
        })
    };
    let mut child = c.spawn().map_err(|e| format!("{}: {e}", command[0]))?;
    if let Some(running) = process(child.id())? {
        if !ended(&running, within)? {
            eprintln!("run-guard: the start was still going after {secs}s; ending it");
            let _ = child.kill();
        }
    }
    let status = child.wait().map_err(|e| format!("{}: {e}", command[0]))?;
    Ok(status.code().unwrap_or(1))
}

fn client(argv: &[String]) -> Result<i32, String> {
    let [dir, secs, words, rest @ ..] = argv else {
        return Err(USAGE.into());
    };
    let words: usize = words.parse().map_err(|e| format!("{words}: {e}"))?;
    let limit: u64 = secs.parse().map_err(|e| format!("{secs}: {e}"))?;
    if words == 0 || rest.len() <= words {
        return Err(USAGE.into());
    }
    let dir = Path::new(dir);
    let exec = |mut c: std::process::Command| {
        let why = c.exec();
        Err(format!("{:?}: {why}", c.get_program()))
    };
    if rest[words] != "run" {
        // batch-job: exec-replaced; the caller's deadline is on this process
        let mut c = std::process::Command::new(&rest[0]);
        c.args(&rest[1..]);
        return exec(c);
    }
    if !scoped(dir).exists() {
        return start(dir, limit, rest);
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let exe = exe.to_str().ok_or("the gate binary's path is not UTF-8")?;
    let dir = dir.to_str().ok_or("the guard directory is not UTF-8")?;
    let mut again = vec![exe, "run-guard", "start", dir, secs];
    again.extend(rest.iter().map(String::as_str));
    exec(in_own_scope(&again))
}

pub fn main(argv: &[String]) -> i32 {
    let done = match argv.split_first() {
        Some((verb, [])) if verb == "exe" => std::env::current_exe()
            .map(|p| {
                println!("{}", p.display());
                0
            })
            .map_err(|e| e.to_string()),
        Some((verb, rest)) if verb == "watch" => watch(rest).map(|()| 0),
        Some((verb, rest)) if verb == "client" => client(rest),
        Some((verb, [dir, secs, command @ ..])) if verb == "start" && !command.is_empty() => secs
            .parse()
            .map_err(|e| format!("{secs}: {e}"))
            .and_then(|secs| start(Path::new(dir), secs, command)),
        _ => Err(USAGE.into()),
    };
    done.unwrap_or_else(|e| {
        eprintln!("gate run-guard: {e}");
        2
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // covers: UC-safety-fences-36
    #[test_id(tpf5g2r)]
    #[test]
    fn a_removal_that_takes_forty_seconds_is_not_cut_off() {
        let slow = |name: &str, secs: u64| match secs >= 40 {
            true => Ok(()),
            false => Err(format!("{name} cut off at {secs}s")),
        };
        assert_eq!(remove_wave(&["a".into()], slow), Vec::<String>::new());
    }
}
