//! The inside of a box ([`crate::boxed`]): `dwarf` mounted in as PID 1 and over each shell.
//!
//! Init sets up the forwarders and the second user, proves both, and only then starts the tool.
//! A shell started by the container's root drops to that user before it runs anything.

use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{lchown, FileExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use spira_config::bounded::{bounded, how_it_ended, Bounded, Counted as _};

use system_paths::boxed::{
    GIT, HOOK_COMMAND, HOOK_SOCKET, INIT, REAL_SHELLS, RESUME_COMMAND, RUN, SIGNIN, SOCKETS,
    STATUS, TARGET, USAGE, WORK,
};

use crate::boxed::{forward_tcp, forward_unix, Inside, NOT_SET_UP, USAGE_REFUSED};

/// How long the tool has to end after a TERM before the box ends anyway.
const TERM_GRACE: Duration = Duration::from_secs(5);

/// The exit code when this process is one of the box's own roles, else `None`.
pub fn dispatch() -> Option<i32> {
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    let name = Path::new(args.first()?).file_name()?.to_str()?;
    if ["sh", "bash", "dash"].contains(&name.trim_start_matches('-'))
        && Path::new(REAL_SHELLS).is_dir()
    {
        return Some(shell(&args));
    }
    if std::env::current_exe().ok()? != Path::new(INIT) {
        return None;
    }
    match args.get(1)?.to_str()? {
        "box-init" => Some(init()),
        "box-probe" => Some(probe(args.get(2).is_none())),
        "box-hook" => Some(hook()),
        "box-resume" => Some(resume()),
        "box-signal" => Some(signal_all(args.get(2)?.to_str()?)),
        _ => None,
    }
}

fn inside() -> Result<Inside, String> {
    let file = format!("{STATUS}/box.json");
    let text = std::fs::read_to_string(&file).map_err(|e| format!("{file}: {e}"))?;
    serde_json::from_str(&text).map_err(|e| format!("{file}: {e}"))
}

/// Stands where a shell was: the real one, as the second user when root asked.
fn shell(args: &[std::ffi::OsString]) -> i32 {
    // The two shell commands that stay the tool's user: its hooks, run without a shell.
    if args.len() == 3 && args[1] == "-c" {
        if args[2] == HOOK_COMMAND {
            return hook();
        }
        if args[2] == RESUME_COMMAND {
            return resume();
        }
    }
    let fail = |why: String| {
        eprintln!("box shell: {why}");
        126
    };
    let exe = match std::env::current_exe() {
        Ok(e) => e,
        Err(e) => return fail(e.to_string()),
    };
    let Some(real) = exe.file_name().map(|n| Path::new(REAL_SHELLS).join(n)) else {
        return fail(format!("{} names no shell", exe.display()));
    };
    let mut cmd = Command::new(real);
    cmd.arg0(&args[0]).args(&args[1..]);
    // SAFETY: getuid only reads this process's id.
    if unsafe { libc::getuid() } == 0 {
        let inside = match inside() {
            Ok(i) => i,
            Err(why) => return fail(why),
        };
        cmd.env_clear()
            .envs(inside.command_env)
            .uid(inside.uid)
            .gid(inside.uid);
        // SAFETY: umask and close_range are async-signal-safe and touch no memory.
        unsafe {
            cmd.pre_exec(|| {
                libc::umask(0o002);
                // Nothing the tool holds open passes to a command.
                spira_provider_sdk::host::cloexec_above_stderr();
                Ok(())
            });
        }
    }
    fail(cmd.exec().to_string())
}

/// Over the fences' own deadlines, under the hook's.
const HOOK_ANSWER: Duration = Duration::from_secs(300);

/// The stop's whole bound, its turn and its signal: the tool runs a call whose hook times out.
const STOP_LIMIT: Duration = Duration::from_secs(5);

/// The tool's pre-tool hook.
fn hook() -> i32 {
    let mut said = String::new();
    let read = std::io::stdin().read_to_string(&mut said);
    let answer = match path_calls().and_then(|calls| {
        read.map_err(|e| e.to_string())?;
        Ok(calls)
    }) {
        Ok(calls) => calls.judged(&said, ask_the_fences),
        Err(why) => deny(&why),
    };
    println!("{answer}");
    0
}

/// After a tool: its path is used.
fn resume() -> i32 {
    let mut said = String::new();
    let _ = std::io::stdin().read_to_string(&mut said);
    let payload: serde_json::Value = serde_json::from_str(&said).unwrap_or_default();
    let id = payload["toolCall"]["id"].as_str();
    if let Err(why) = path_calls().and_then(|calls| calls.done(id)) {
        eprintln!("box hook: {why}");
    }
    println!("{{}}");
    0
}

fn deny(why: &str) -> String {
    let reason = format!("the call could not be put to the fences: {why}");
    serde_json::json!({"decision": "deny", "reason": reason}).to_string()
}

fn path_calls() -> Result<PathCalls<impl Fn(&str) -> Bounded>, String> {
    // SAFETY: getuid only reads this process's id.
    if unsafe { libc::getuid() } != 0 {
        return Err("the hook is not the tool's own".to_string());
    }
    let uid = inside()?.uid;
    Ok(PathCalls {
        file: Path::new(RUN).join("path-calls"),
        limit: STOP_LIMIT,
        signal: move |signal: &str| {
            let mut helper = bounded(INIT);
            helper.args(["box-signal", signal]);
            // SAFETY: the three calls are async-signal-safe and touch no memory.
            unsafe {
                helper.pre_exec(move || {
                    let dropped = libc::setgroups(0, std::ptr::null()) == 0
                        && libc::setgid(uid) == 0
                        && libc::setuid(uid) == 0;
                    dropped
                        .then_some(())
                        .ok_or_else(std::io::Error::last_os_error)
                });
            }
            helper
        },
    })
}

/// The path calls being judged or not yet used, in a file the commands cannot open. A command
/// left running could swap a path for a link in that time, so the commands' user is stopped while
/// there is one. One signal is sent at a time: its sender is a process of that user, which
/// another's stop would stop too.
struct PathCalls<S> {
    file: PathBuf,
    signal: S,
    limit: Duration,
}

impl<S: Fn(&str) -> Bounded> PathCalls<S> {
    /// The answer to the hook. Every end but the fences' own `allow` is a `deny`.
    fn judged(
        &self,
        said: &str,
        ask: impl FnOnce(&serde_json::Value) -> Result<String, String>,
    ) -> String {
        let payload: serde_json::Value = serde_json::from_str(said).unwrap_or_default();
        let call = &payload["toolCall"];
        let id = call["id"].as_str().unwrap_or_default();
        let held = if payload.is_null() {
            Err("the hook was given no JSON".to_string())
        } else if call["args"].get("Path").is_some() {
            // Stopped before any path is followed.
            self.hold(id)
        } else {
            Ok(())
        };
        let answer = held
            .and_then(|()| ask(&payload))
            .unwrap_or_else(|why| deny(&why));
        let decided: serde_json::Value = serde_json::from_str(&answer).unwrap_or_default();
        if decided["decision"] != "allow" {
            if let Err(why) = self.done(Some(id)) {
                eprintln!("box hook: {why}");
            }
        }
        answer
    }

    /// Stops the commands for `id`.
    fn hold(&self, id: &str) -> Result<(), String> {
        self.locked(|open, until| {
            open.insert(id.to_string());
            self.send("STOP", until)
        })
    }

    /// `id` is used or refused; the commands go on once no call is left. An end that names no
    /// call ends them all.
    fn done(&self, id: Option<&str>) -> Result<(), String> {
        self.locked(|open, until| {
            match id {
                Some(id) => drop(open.remove(id)),
                None => open.clear(),
            }
            Ok(open.is_empty().then(|| self.send("CONT", until)))
        })?
        .unwrap_or(Ok(()))
    }

    /// Runs `change` on the open calls as their only writer, and keeps them if it succeeds.
    fn locked<T>(
        &self,
        change: impl FnOnce(&mut BTreeSet<String>, Instant) -> Result<T, String>,
    ) -> Result<T, String> {
        let until = Instant::now() + self.limit;
        let io = |e: std::io::Error| format!("{}: {e}", self.file.display());
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&self.file)
            .map_err(io)?;
        // SAFETY: flock on a descriptor `file` keeps open; closing it unlocks.
        while unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            if Instant::now() >= until {
                return Err("another hook holds the commands".to_string());
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        let mut text = String::new();
        file.read_to_string(&mut text).map_err(io)?;
        let mut open: BTreeSet<String> = text.lines().map(str::to_string).collect();
        let made = change(&mut open, until)?;
        let text: String = open.iter().map(|id| format!("{id}\n")).collect();
        file.set_len(0)
            .and_then(|()| file.write_all_at(text.as_bytes(), 0))
            .map_err(io)?;
        Ok(made)
    }

    fn send(&self, signal: &str, until: Instant) -> Result<(), String> {
        let sent = (self.signal)(signal)
            .deadline(until.saturating_duration_since(Instant::now()))
            .status()
            .map_err(|e| format!("cannot signal the commands: {e}"))?;
        if sent.success() {
            Ok(())
        } else {
            let secs = self.limit.as_secs().to_string();
            let ended = how_it_ended(sent.code(), &secs);
            Err(format!("cannot signal the commands: the signal {ended}"))
        }
    }
}

/// Run as the commands' user, so that one `kill` reaches all of them and nothing else, with no
/// fork able to slip past it.
fn signal_all(signal: &str) -> i32 {
    let signal = match signal {
        "STOP" => libc::SIGSTOP,
        "CONT" => libc::SIGCONT,
        _ => return 2,
    };
    // SAFETY: from a process of that user, -1 is the user's other processes; the root's are not.
    let sent = unsafe { libc::getuid() != 0 && libc::kill(-1, signal) == 0 };
    // Nobody to signal is not a failure.
    i32::from(!sent && std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH))
}

fn ask_the_fences(payload: &serde_json::Value) -> Result<String, String> {
    // Where each path the call names really leads, which only this side of the box can say.
    let resolved: serde_json::Map<String, serde_json::Value> = payload["toolCall"]["args"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(k, v)| Some((k.clone(), serde_json::json!(leads_to(v.as_str()?)))))
        .collect();
    let line = serde_json::json!({"payload": payload, "resolved": resolved}).to_string();
    let socket = format!("{RUN}/{HOOK_SOCKET}");
    let io = |e: std::io::Error| format!("{socket}: {e}");
    let mut door = UnixStream::connect(&socket).map_err(io)?;
    door.set_read_timeout(Some(HOOK_ANSWER)).map_err(io)?;
    writeln!(door, "{line}").map_err(io)?;
    let mut answer = String::new();
    door.read_to_string(&mut answer).map_err(io)?;
    let read: serde_json::Value =
        serde_json::from_str(&answer).map_err(|e| format!("no answer: {e}"))?;
    Ok(read.to_string())
}

/// `path` with every link followed, when it is absolute, has no `.` or `..` for the tool to
/// read differently, and everything that exists of it can be followed.
fn leads_to(path: &str) -> Option<PathBuf> {
    let dotted = path.split('/').any(|part| part == "." || part == "..");
    if !path.starts_with('/') || dotted {
        return None;
    }
    fn follow(p: &Path) -> Option<PathBuf> {
        match std::fs::canonicalize(p) {
            Ok(real) => Some(real),
            Err(e)
                if e.kind() == std::io::ErrorKind::NotFound
                    // A link that leads nowhere yet is not a name that does not exist.
                    && std::fs::symlink_metadata(p).is_err() =>
            {
                Some(follow(p.parent()?)?.join(p.file_name()?))
            }
            Err(_) => None,
        }
    }
    follow(Path::new(path))
}

/// Run as the second user: the sign-in must be closed to it and the work tree open, unless the
/// box is read-only.
fn probe(writes: bool) -> i32 {
    let denied = |p: &str| matches!(std::fs::read_dir(p), Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied);
    if !denied(SIGNIN) {
        eprintln!("the second user can read the sign-in");
        return 1;
    }
    if !writes {
        return 0;
    }
    let written = Path::new(WORK).join(format!(".box-probe-{}", std::process::id()));
    if let Err(e) = std::fs::write(&written, "").and_then(|()| std::fs::remove_file(&written)) {
        eprintln!("the second user cannot write the work tree: {e}");
        return 1;
    }
    0
}

/// Gives everything under `dir` to `uid`, following no link. `keep` are read-only mounts.
fn own(dir: &Path, uid: u32, keep: &[PathBuf]) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if keep.contains(&path) {
            continue;
        }
        lchown(&path, Some(uid), Some(uid))?;
        if entry.file_type()?.is_dir() {
            own(&path, uid, keep)?;
        }
    }
    Ok(())
}

/// The work tree and the box's git directory, handed to `uid`. The tree's own top stays the
/// tool user's, shared by group, so both users write it.
fn hand_over(uid: u32, keep: &[PathBuf]) -> std::io::Result<()> {
    own(Path::new(WORK), uid, keep)?;
    own(Path::new(GIT), uid, keep)?;
    lchown(GIT, Some(uid), Some(uid))?;
    // Handed out empty, so only the directory itself.
    if Path::new(TARGET).is_dir() {
        lchown(TARGET, Some(uid), Some(uid))?;
    }
    lchown(WORK, None, Some(uid))?;
    let mode = std::fs::metadata(WORK)?.permissions().mode();
    std::fs::set_permissions(WORK, PermissionsExt::from_mode(mode | 0o2070))
}

/// Undoes [`hand_over`]: everything is the tool user's, so the host user's, again.
fn give_back(keep: &[PathBuf]) -> std::io::Result<()> {
    own(Path::new(WORK), 0, keep)?;
    own(Path::new(GIT), 0, keep)?;
    lchown(GIT, Some(0), Some(0))?;
    if Path::new(TARGET).is_dir() {
        own(Path::new(TARGET), 0, keep)?;
        lchown(TARGET, Some(0), Some(0))?;
    }
    lchown(WORK, None, Some(0))
}

fn only_loopback() -> Result<(), String> {
    let dev = std::fs::read_to_string(system_paths::PROC_NET_DEV)
        .map_err(|e| format!("the network: cannot read the interfaces: {e}"))?;
    let others: Vec<&str> = dev
        .lines()
        .skip(2)
        .filter_map(|l| l.split(':').next())
        .map(str::trim)
        .filter(|i| *i != "lo")
        .collect();
    if others.is_empty() {
        Ok(())
    } else {
        Err(format!("the network: the box has {}", others.join(", ")))
    }
}

fn set_up(inside: &Inside) -> Result<(), String> {
    only_loopback()?;
    for (ip, port, socket) in &inside.listen {
        let listener = TcpListener::bind((ip.as_str(), *port))
            .map_err(|e| format!("the network: cannot listen on {ip}:{port}: {e}"))?;
        forward_tcp(listener, PathBuf::from(socket));
    }
    let lc = format!("{RUN}/lc.sock");
    let listener = UnixListener::bind(&lc).map_err(|e| format!("{lc}: {e}"))?;
    std::fs::set_permissions(&lc, PermissionsExt::from_mode(0o666))
        .map_err(|e| format!("{lc}: {e}"))?;
    forward_unix(listener, PathBuf::from(format!("{SOCKETS}/door.sock")));

    // The hook alone asks here, as the tool's user, so the socket is closed to the commands.
    let hook = format!("{RUN}/{HOOK_SOCKET}");
    let listener = UnixListener::bind(&hook).map_err(|e| format!("{hook}: {e}"))?;
    std::fs::set_permissions(&hook, PermissionsExt::from_mode(0o600))
        .map_err(|e| format!("{hook}: {e}"))?;
    forward_unix(listener, PathBuf::from(format!("{SOCKETS}/{HOOK_SOCKET}")));

    let uid = inside.uid;
    let second = |why: String| format!("the second user (uid {uid}): {why}");
    if uid == 0 {
        return Err(second("is the tool's own user".to_string()));
    }
    if !inside.sealed {
        hand_over(uid, &inside.read_only)
            .map_err(|e| second(format!("cannot be given the work tree: {e}")))?;
    }
    let proof = Command::new(INIT)
        .arg("box-probe")
        .args(inside.sealed.then_some("sealed"))
        .uid(uid)
        .gid(uid)
        .counted()
        .output()
        .map_err(|e| second(format!("cannot be run as: {e}")))?;
    if !proof.status.success() {
        return Err(second(
            String::from_utf8_lossy(&proof.stderr).trim().to_string(),
        ));
    }
    Ok(())
}

/// Ends when dwarf does: its end of this socket closes with it, however it dies.
fn lifeline(gone: Arc<AtomicBool>) -> Result<(), String> {
    let mut life = UnixStream::connect(format!("{SOCKETS}/life.sock"))
        .map_err(|e| format!("the lifeline to dwarf: {e}"))?;
    std::thread::spawn(move || {
        let _ = life.read(&mut [0u8; 1]);
        gone.store(true, Ordering::SeqCst);
    });
    Ok(())
}

fn init() -> i32 {
    let fail = |why: String| {
        eprintln!("box: {why}");
        let _ = std::fs::write(format!("{STATUS}/failed"), &why);
        NOT_SET_UP
    };
    let inside = match inside() {
        Ok(i) => i,
        Err(why) => return fail(why),
    };
    let asked = Arc::new(AtomicBool::new(false));
    for sig in [signal_hook::consts::SIGTERM, signal_hook::consts::SIGINT] {
        if let Err(e) = signal_hook::flag::register(sig, Arc::clone(&asked)) {
            return fail(format!("cannot watch signals: {e}"));
        }
    }
    if let Err(why) = set_up(&inside).and_then(|()| lifeline(Arc::clone(&asked))) {
        return fail(why);
    }
    if let Err(e) = std::fs::write(format!("{STATUS}/ready"), "") {
        return fail(format!("cannot say the box is ready: {e}"));
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let code = match refused_by_usage(&inside, Path::new(USAGE), Path::new(STATUS), now) {
        Some(code) => code,
        None => tool(&inside, &asked),
    };
    // SAFETY: from PID 1, -1 is every other process in the box and no other.
    unsafe { libc::kill(-1, libc::SIGKILL) };
    // Here as well as on the host: a box whose dwarf is gone has nobody else to do it.
    if let Some(e) = (!inside.sealed)
        .then(|| give_back(&inside.read_only).err())
        .flatten()
    {
        eprintln!("box: cannot give the work tree back: {e}");
    }
    code
}

/// The exit code of a box whose sign-in has no usage left or whose usage cannot be read, and which
/// so starts no tool; `None` when it may go on. A box that only reads the usage ends here either way.
fn refused_by_usage(inside: &Inside, usage: &Path, status: &Path, now: i64) -> Option<i32> {
    use spira_config::tool_usage::{gate, Gate};
    let verdict = gate(usage, inside.usage.as_ref()?, now);
    if verdict == Gate::Open && !inside.prog.is_empty() {
        return None;
    }
    if verdict != Gate::Open {
        let text = serde_json::to_string(&verdict).unwrap_or_default();
        if let Err(e) = std::fs::write(status.join("usage"), text) {
            eprintln!("box: cannot say the usage is refused: {e}");
        }
    }
    Some(if inside.prog.is_empty() {
        0
    } else {
        USAGE_REFUSED
    })
}

/// Runs the tool to its end, reaping as PID 1 must; its exit code.
fn tool(inside: &Inside, asked: &AtomicBool) -> i32 {
    let mut cmd = Command::new(&inside.prog);
    cmd.args(&inside.args)
        .env_clear()
        .envs(&inside.tool_env)
        .current_dir(WORK)
        .gid(inside.uid);
    // SAFETY: umask is async-signal-safe and touches no memory.
    unsafe {
        cmd.pre_exec(|| {
            libc::umask(0o002);
            Ok(())
        });
    }
    let child = match cmd.counted().spawn() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("box: cannot start {}: {e}", inside.prog);
            return 127;
        }
    };
    let mut ending: Option<Instant> = None;
    loop {
        let mut status = 0;
        // SAFETY: waitpid writes only to the status we pass.
        let ended = unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) };
        if ended == child.id() as i32 {
            return if libc::WIFSIGNALED(status) {
                128 + libc::WTERMSIG(status)
            } else {
                libc::WEXITSTATUS(status)
            };
        }
        if ended > 0 {
            continue;
        }
        if asked.load(Ordering::SeqCst) {
            let since = *ending.get_or_insert_with(|| {
                // SAFETY: as above, every other process in the box.
                unsafe { libc::kill(-1, libc::SIGTERM) };
                Instant::now()
            });
            if since.elapsed() >= TERM_GRACE {
                return 128 + libc::SIGTERM;
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_test_id::test_id;
    use std::collections::BTreeMap;

    // covers: UC-safety-fences-39
    #[test_id(tacph02)]
    #[test]
    fn a_path_leads_where_its_links_go_and_nowhere_it_cannot_be_followed() {
        let d = testkit::TempDir::new("leads-to");
        let root = std::fs::canonicalize(d.path()).unwrap();
        std::fs::create_dir(root.join("work")).unwrap();
        std::fs::create_dir(root.join("outside")).unwrap();
        std::fs::write(root.join("outside/secret"), "").unwrap();
        for (link, to) in [("link", "outside/secret"), ("dangling", "outside/none")] {
            std::os::unix::fs::symlink(root.join(to), root.join("work").join(link)).unwrap();
        }
        let at = |p: &str| leads_to(&format!("{}/{p}", root.display()));
        assert_eq!(at("work/new/file"), Some(root.join("work/new/file")));
        assert_eq!(at("work/link"), Some(root.join("outside/secret")));
        assert_eq!(at("work/dangling"), None);
        assert_eq!(at("work/../outside/secret"), None);
        assert_eq!(leads_to("work/link"), None);
        assert_eq!(leads_to("~/token"), None);
    }

    // Exception to law-a-unit-test-calls-no-binary: a helper process that never returns is the
    // case under test.
    #[test_id(tsp0o01)]
    #[test]
    fn a_hook_whose_stop_never_returns_refuses_the_call_and_asks_nothing() {
        let d = testkit::TempDir::new("box-stuck-stop");
        let calls = PathCalls {
            file: d.path().join("path-calls"),
            limit: Duration::from_millis(100),
            signal: |_: &str| {
                let mut helper = bounded(system_paths::BIN_SH);
                helper.args(["-c", "exec sleep infinity"]);
                helper
            },
        };
        let said = r#"{"toolCall":{"id":"c1","name":"read_file","args":{"Path":"/work/a"}}}"#;
        let answer = calls.judged(said, |_| panic!("an unstopped path was put to the fences"));
        let answer: serde_json::Value = serde_json::from_str(&answer).unwrap();
        assert_eq!(answer["decision"], "deny", "{answer}");
        assert!(answer["reason"].as_str().unwrap().contains("signal"));
    }

    fn inside_with(usage: &Path, command: &str, prog: &str) -> Inside {
        Inside {
            prog: prog.into(),
            args: Vec::new(),
            tool_env: BTreeMap::new(),
            command_env: BTreeMap::new(),
            uid: 1000,
            read_only: Vec::new(),
            sealed: false,
            listen: Vec::new(),
            usage: Some(spira_config::tool_usage::Source {
                key: "agy:agy-home".into(),
                command: vec!["sh".into(), "-c".into(), command.into()],
                home: usage.to_path_buf(),
                window_secs: 60,
                ..Default::default()
            }),
        }
    }

    #[test_id(tbu0001)]
    #[test]
    fn a_box_starts_no_tool_on_a_used_up_or_unreadable_sign_in_and_says_why_and_a_reading_box_ends_clean(
    ) {
        const NOW: i64 = 2_000_000;
        let d = testkit::TempDir::new("box-init-usage");
        let status = d.path().join("status");
        std::fs::create_dir_all(&status).unwrap();
        let said = || std::fs::read_to_string(status.join("usage")).ok();
        let used = format!(
            r#"echo '{{"five_hour":{{"utilization":1.0,"resets_at":{}}}}}'"#,
            NOW + 900
        );
        let open = format!(
            r#"echo '{{"five_hour":{{"utilization":0.2,"resets_at":{}}}}}'"#,
            NOW + 900
        );
        let cases: [(&str, &str, Option<i32>, bool); 4] = [
            ("1", open.as_str(), None, false),
            ("2", used.as_str(), Some(USAGE_REFUSED), true),
            (
                "3",
                "echo 'Error: Please sign in' >&2; exit 1",
                Some(USAGE_REFUSED),
                true,
            ),
            ("4", open.as_str(), None, false),
        ];
        for (n, command, want, says) in cases {
            let run = d.path().join(format!("run{n}"));
            let inside = inside_with(d.path(), command, "agy");
            let _ = std::fs::remove_file(status.join("usage"));
            assert_eq!(
                refused_by_usage(&inside, &run, &status, NOW),
                want,
                "{command}"
            );
            assert_eq!(said().is_some(), says, "{command}");
            if n == "3" {
                assert!(said().unwrap().contains("Please sign in"));
            }
        }
        let reading = inside_with(d.path(), &used, "");
        assert_eq!(
            refused_by_usage(&reading, &d.path().join("run5"), &status, NOW),
            Some(0)
        );
    }
}
