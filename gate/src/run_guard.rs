//! `gate run-guard`: removes one `grafana-load.sh` run's containers when that run's process ends,
//! however it ends.
//!
//! `watch` waits on the run's pidfd. `client` is the run's container client: a `run` holds a
//! shared lock that the watch takes exclusively before it lists, so a start already asked for is
//! waited for and a later one is refused. Both move to a systemd scope of their own where there
//! is a user manager, so ending the run's unit does not end them.

use crate::alert_drill::Client;
use spira_config::bounded::bounded_for;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::mpsc;
use std::time::{Duration, Instant};

const USAGE: &str = "usage: gate run-guard exe
       gate run-guard watch <dir> <pid> <log> <load-name> <drill-name> <remove-words> -- <client>
       gate run-guard client <dir> <client-words> <client> <args>...";
/// Longer than any run: past it the run is taken to be stuck and is left alone, said in the log.
const RUN_SECS: u64 = 6 * 3600;
const START_SECS: u64 = 120;
/// Outlasts a start at its own limit.
const STARTS_DONE_SECS: u64 = START_SECS + 30;
const CALL_SECS: u64 = 30;
const REMOVE_ATTEMPTS: u32 = 3;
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

fn in_own_scope(args: &[&str]) -> std::process::Command {
    // batch-job: exec-replaced or probed under systemd's own reply timeout
    let mut c = std::process::Command::new("systemd-run");
    c.args(["--user", "--scope", "--quiet", "--collect", "--"])
        .args(args);
    c
}

fn has_user_manager() -> bool {
    in_own_scope(&["true"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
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
    // SAFETY: pidfd_open takes no pointer; the descriptor it returns is owned below.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) };
    if fd >= 0 {
        // SAFETY: a new descriptor nothing else owns.
        return Ok(Some(unsafe { OwnedFd::from_raw_fd(fd as i32) }));
    }
    let e = std::io::Error::last_os_error();
    match e.raw_os_error() {
        Some(libc::ESRCH) => Ok(None),
        _ => Err(format!("pidfd_open {pid}: {e}")),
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
    fn listed(&self) -> Result<Vec<String>, String> {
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
            let kept: Vec<String> = std::thread::scope(|s| {
                let removing: Vec<_> = wave
                    .iter()
                    .map(|name| s.spawn(move || self.remove_one(name).err()))
                    .collect();
                removing
                    .into_iter()
                    .filter_map(|r| r.join().unwrap_or_default())
                    .collect()
            });
            for why in kept {
                let _ = writeln!(log, "run-guard: {why}");
            }
        }
    }

    fn remove_one(&self, name: &str) -> Result<(), String> {
        let mut args = self.remove.clone();
        args.push(name);
        let mut said = String::new();
        for _ in 0..REMOVE_ATTEMPTS {
            if let Err(e) = self.client.call(CALL_SECS, &args, "") {
                said = e;
            }
            if self.client.is_gone(name) {
                return Ok(());
            }
        }
        Err(format!("could not remove {name}: {said}"))
    }
}

fn watch(argv: &[String]) -> Result<(), String> {
    let at = argv.iter().position(|a| a == "--").ok_or(USAGE)?;
    let (words, client) = (&argv[..at], &argv[at + 1..]);
    let (words, already) = match words.split_last() {
        Some((last, rest)) if last == "--scoped" => (rest, true),
        _ => (words, false),
    };
    let [dir, pid, log, load, drill, remove] = words else {
        return Err(USAGE.into());
    };
    if client.is_empty() {
        return Err(USAGE.into());
    }
    let dir = Path::new(dir);
    leave_the_group();
    if !already && has_user_manager() {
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
    if let Err(why) = lock(&held, libc::LOCK_EX, Duration::from_secs(STARTS_DONE_SECS)) {
        let _ = writeln!(log, "run-guard: a start of run {pid} is still going: {why}");
    }
    // Gone before anything is listed: a start that gets the lock later finds no run.
    let _ = std::fs::remove_file(starts(dir));
    Run {
        client: Client { argv: client },
        remove: remove.split_whitespace().collect(),
        load,
        drill,
    }
    .remove_all(&mut log);
    Ok(())
}

/// The client's `run`, holding the run's start lock; refused once the run is over.
fn start(dir: &Path, command: &[String]) -> Result<i32, String> {
    leave_the_group();
    let refused = || Ok(REFUSED);
    let Ok(held) = File::open(starts(dir)) else {
        eprintln!("run-guard: the run is over; starting no container");
        return refused();
    };
    lock(&held, libc::LOCK_SH, Duration::from_secs(STARTS_DONE_SECS))?;
    if !starts(dir).exists() {
        eprintln!("run-guard: the run is over; starting no container");
        return refused();
    }
    let status = bounded_for(&command[0], &START_SECS.to_string())
        .args(&command[1..])
        .status()
        .map_err(|e| format!("{}: {e}", command[0]))?;
    Ok(status.code().unwrap_or(1))
}

fn client(argv: &[String]) -> Result<i32, String> {
    let [dir, words, rest @ ..] = argv else {
        return Err(USAGE.into());
    };
    let words: usize = words.parse().map_err(|e| format!("{words}: {e}"))?;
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
        return start(dir, rest);
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let exe = exe.to_str().ok_or("the gate binary's path is not UTF-8")?;
    let dir = dir.to_str().ok_or("the guard directory is not UTF-8")?;
    let mut again = vec![exe, "run-guard", "start", dir];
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
        Some((verb, [dir, command @ ..])) if verb == "start" && !command.is_empty() => {
            start(Path::new(dir), command)
        }
        _ => Err(USAGE.into()),
    };
    done.unwrap_or_else(|e| {
        eprintln!("gate run-guard: {e}");
        2
    })
}
