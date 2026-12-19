//! A session's shell command and its two bounds, run the way the client runs it: the hooks and
//! environment `dwarf_settings` gives the session, then the client's own behaviour at a time
//! limit (SIGTERM to the whole tree, SIGKILL a moment later).

use spira_test_id::test_id;
use std::io::{Read as _, Write as _};
use std::os::fd::AsRawFd as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use testkit::TempDir;

/// Caps a wait whose event never comes, so a failure is reported and not hung.
const GIVE_UP: Duration = Duration::from_secs(20);

struct Session {
    dir: TempDir,
    settings: serde_json::Value,
}

/// What a command came back with, as the client would report it.
#[derive(Debug)]
struct Back {
    code: i32,
    output: String,
    /// The client's own timer ran out.
    timed_out: bool,
}

struct Running {
    child: Child,
    output: PathBuf,
    ticks: Option<Ticks>,
}

/// The window clock of a driven command: a window ends when `scan` says so.
struct Ticks {
    tick: std::fs::File,
    done: std::fs::File,
}

fn fifo(path: &Path) {
    let c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: mkfifo reads a NUL-terminated path this test owns.
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
}

/// Spins until `ready`, and fails naming `what` if it has not come by `GIVE_UP`.
fn until(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + GIVE_UP;
    while !ready() {
        assert!(Instant::now() < deadline, "gave up waiting for {what}");
        std::thread::yield_now();
    }
}

fn poll_for(what: &str, fds: &mut [libc::pollfd]) {
    // SAFETY: the pollfds are ours, with their length.
    let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, GIVE_UP.as_millis() as _) };
    assert!(n != 0, "gave up waiting for {what}");
}

fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\"'\"'"))
}

fn tree(pid: u32, out: &mut Vec<u32>) {
    for c in spira_config::bounded::children(pid) {
        tree(c, out);
        out.push(c);
    }
}

fn kill(pid: u32, sig: i32) -> bool {
    // SAFETY: kill takes two integers.
    unsafe { libc::kill(pid as i32, sig) == 0 }
}

/// Whether the process still runs: a killed one awaiting its reaper is a zombie, and ended.
fn runs(pid: u32) -> bool {
    std::fs::read_to_string(Path::new(system_paths::PROC).join(format!("{pid}/stat")))
        .ok()
        .and_then(|t| t.rsplit(')').next().and_then(|r| r.trim().chars().next()))
        .is_some_and(|state| state != 'Z')
}

fn assert_ended(pid: u32, back: &Back) {
    until("the killed process to stop running", || !runs(pid));
    assert!(!runs(pid), "the detached process is left: {back:?}");
}

impl Session {
    fn new(tag: &str, still_secs: &str) -> Session {
        let dir = TempDir::new(tag);
        let home = dir.join("release/spira");
        let bin = dir.join("release/bin");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        std::os::unix::fs::symlink(testkit::bin_exe("dwarf"), bin.join("dwarf")).unwrap();
        let settings = dwarf::run::dwarf_settings(
            &home,
            &dir.join("run"),
            None,
            false,
            None,
            Some(dwarf::bound::silence_bound(still_secs)),
            None,
        );
        Session {
            settings: serde_json::from_str(&settings).unwrap(),
            dir,
        }
    }

    /// The Bash call's command after the session's `Bash` hooks have had their say.
    fn hooked(&self, command: &str) -> String {
        let mut command = command.to_string();
        for group in self.settings["hooks"]["PreToolUse"].as_array().unwrap() {
            if group["matcher"] != "Bash" {
                continue;
            }
            for hook in group["hooks"].as_array().unwrap() {
                let payload =
                    serde_json::json!({"tool_name": "Bash", "tool_input": {"command": command}});
                let mut child = Command::new("sh")
                    .args(["-c", hook["command"].as_str().unwrap()])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .spawn()
                    .unwrap();
                child
                    .stdin
                    .take()
                    .unwrap()
                    .write_all(payload.to_string().as_bytes())
                    .unwrap();
                let out = child.wait_with_output().unwrap().stdout;
                if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&out) {
                    command = v["hookSpecificOutput"]["updatedInput"]["command"]
                        .as_str()
                        .unwrap()
                        .to_string();
                }
            }
        }
        command
    }

    fn start(&self, name: &str, command: &str) -> Running {
        self.launch(name, command, None)
    }

    /// A command whose silence windows end only when its `scan` is called.
    fn start_driven(&self, name: &str, command: &str) -> Running {
        let dir = self.dir.join(format!("{name}.ticks"));
        std::fs::create_dir(&dir).unwrap();
        fifo(&dir.join("tick"));
        fifo(&dir.join("done"));
        let open = |n: &str, rw: bool| {
            std::fs::OpenOptions::new()
                .read(true)
                .write(rw)
                .custom_flags(libc::O_NONBLOCK)
                .open(dir.join(n))
                .unwrap()
        };
        let ticks = Ticks {
            tick: open("tick", true),
            done: open("done", false),
        };
        self.launch(name, command, Some((dir, ticks)))
    }

    fn launch(&self, name: &str, command: &str, driven: Option<(PathBuf, Ticks)>) -> Running {
        let env = self.settings["env"].as_object().unwrap();
        let shell_line = format!(
            "eval {} < /dev/null && pwd -P >| {}",
            quote(&self.hooked(command)),
            quote(&self.dir.join(format!("{name}.cwd")).display().to_string()),
        );
        let line = match env.get("CLAUDE_CODE_SHELL_PREFIX") {
            Some(p) => {
                let (program, args) = p.as_str().unwrap().rsplit_once(" -").unwrap();
                format!("{} -{args} {}", quote(program), quote(&shell_line))
            }
            None => shell_line,
        };
        let output = self.dir.join(format!("{name}.out"));
        let out = std::fs::File::create(&output).unwrap();
        let child = Command::new("bash")
            .args(["-c", &line])
            .current_dir(&*self.dir)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .envs(env.iter().map(|(k, v)| (k, v.as_str().unwrap())))
            .envs(driven.iter().map(|(d, _)| (dwarf::bound::TICKS_ENV, d)))
            .stdin(Stdio::null())
            .stdout(out.try_clone().unwrap())
            .stderr(out)
            .process_group(0)
            .spawn()
            .unwrap();
        Running {
            child,
            output,
            ticks: driven.map(|(_, t)| t),
        }
    }
}

impl Running {
    /// Ends one silence window, and returns once the command has been judged to have moved.
    fn scan(&mut self) {
        let t = self.ticks.as_mut().unwrap();
        t.tick.write_all(b"x").unwrap();
        let mut polled = [libc::pollfd {
            fd: t.done.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        }];
        poll_for("the command to be judged at a window", &mut polled);
        let mut byte = [0u8; 1];
        assert!(
            matches!(t.done.read(&mut byte), Ok(1)),
            "the command was ended at a window it moved in: {}",
            std::fs::read_to_string(&self.output).unwrap()
        );
    }

    /// Ends windows until the command is judged still and ended. A window may read the command's
    /// last output as movement, so how many it takes is not fixed.
    fn scan_until_ended(mut self) -> Back {
        let pid = self.child.id();
        // SAFETY: pidfd_open returns a new descriptor, closed below.
        let pidfd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) } as i32;
        assert!(pidfd >= 0, "{}", std::io::Error::last_os_error());
        let deadline = Instant::now() + GIVE_UP;
        loop {
            assert!(
                Instant::now() < deadline,
                "gave up waiting for the command to be judged still and ended: {}",
                std::fs::read_to_string(&self.output).unwrap()
            );
            let t = self.ticks.as_mut().unwrap();
            t.tick.write_all(b"x").unwrap();
            let mut polled = [
                libc::pollfd {
                    fd: t.done.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: pidfd,
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            poll_for("a window's verdict or the command's end", &mut polled);
            if polled[1].revents != 0 {
                break;
            }
            if !matches!(t.done.read(&mut [0u8; 1]), Ok(1)) {
                break;
            }
        }
        // SAFETY: the descriptor opened above.
        unsafe { libc::close(pidfd) };
        self.finish()
    }

    fn output_has(&self, text: &str, times: usize) {
        until(&format!("{text:?} x{times} in the output"), || {
            std::fs::read_to_string(&self.output).is_ok_and(|o| o.matches(text).count() >= times)
        });
    }

    /// The command's result, once it ends of itself.
    fn finish(mut self) -> Back {
        let mut status = None;
        until("the command to end", || {
            status = self.child.try_wait().unwrap();
            status.is_some()
        });
        let status = status.unwrap();
        Back {
            code: status
                .code()
                .unwrap_or_else(|| 128 + status.signal().unwrap()),
            output: std::fs::read_to_string(&self.output).unwrap(),
            timed_out: false,
        }
    }

    /// Waits for the command as the client does, ending its tree at `limit`.
    fn back(mut self, limit: Duration) -> Back {
        let pid = self.child.id();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || tx.send(self.child.wait().unwrap()));
        let (status, timed_out) = match rx.recv_timeout(limit) {
            Ok(s) => (s, false),
            Err(_) => {
                let mut pids = Vec::new();
                tree(pid, &mut pids);
                pids.push(pid);
                pids.iter().for_each(|&p| {
                    kill(p, libc::SIGTERM);
                });
                let status = rx.recv_timeout(Duration::from_secs(1)).unwrap_or_else(|_| {
                    pids.iter().for_each(|&p| {
                        kill(p, libc::SIGKILL);
                    });
                    rx.recv_timeout(GIVE_UP).unwrap()
                });
                (status, true)
            }
        };
        Back {
            code: status
                .code()
                .unwrap_or_else(|| 128 + status.signal().unwrap()),
            output: std::fs::read_to_string(&self.output).unwrap(),
            timed_out,
        }
    }
}

/// The incident's shape: a detached process in its own session, its parent gone, holding the pipe
/// open on a fifo nothing writes to. It reports its pid through `started`.
const DETACHED: &str = "mkfifo g started; sh -c \"setsid sh -c 'echo \\$\\$ > started; read _ <> g; echo second; exec 1>&- 2>&-' & echo first\" | cat";

/// The detached process's pid, once it says it runs.
fn detached_pid(dir: &Path) -> u32 {
    let fifo = dir.join("started");
    let mut pid = None;
    until("the detached process to say it runs", || {
        pid = std::fs::read_to_string(&fifo)
            .ok()
            .and_then(|t| t.trim().parse().ok());
        pid.is_some()
    });
    pid.unwrap()
}

/// A process's exit, as an event: the descriptor turns readable when it has ended.
struct Pidfd(i32);

impl Pidfd {
    fn open(pid: u32) -> Pidfd {
        // SAFETY: pidfd_open returns a new descriptor, closed on drop.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) } as i32;
        assert!(fd >= 0, "{}", std::io::Error::last_os_error());
        Pidfd(fd)
    }

    /// Whether the process has ended, waiting up to `GIVE_UP` for it to.
    fn exited(&self) -> bool {
        let mut fds = [libc::pollfd {
            fd: self.0,
            events: libc::POLLIN,
            revents: 0,
        }];
        let n = unsafe { libc::poll(fds.as_mut_ptr(), 1, GIVE_UP.as_millis() as _) };
        n == 1
    }
}

impl Drop for Pidfd {
    fn drop(&mut self) {
        unsafe { libc::close(self.0) };
    }
}

/// Ends a process a failed test would leave behind.
struct Leftover(u32);

impl Drop for Leftover {
    fn drop(&mut self) {
        kill(self.0, libc::SIGKILL);
    }
}

#[test_id(tmxzu65)]
#[test]
fn a_detached_process_is_ended_when_the_command_reaches_its_time_limit() {
    let s = Session::new("bounds-limit", "900");
    let running = s.start("a", DETACHED);
    let detached = Leftover(detached_pid(&s.dir));
    let gone = Pidfd::open(detached.0);
    let back = running.back(Duration::from_secs(1));
    assert!(back.timed_out, "{back:?}");
    assert!(back.output.contains("first"), "{back:?}");
    assert!(gone.exited(), "the detached process is left: {back:?}");
}

#[test_id(t0ibnf1)]
#[test]
fn a_silent_command_is_ended_at_the_silence_bound_and_told_so() {
    let s = Session::new("bounds-silent", "2");
    let running = s.start_driven("a", DETACHED);
    let detached = Leftover(detached_pid(&s.dir));
    running.output_has("first", 1);
    let back = running.scan_until_ended();
    assert_eq!(back.code, 124, "{back:?}");
    assert!(back.output.contains("first"), "{back:?}");
    assert!(
        back.output
            .contains("timed out: this command reached the silence bound after"),
        "{back:?}"
    );
    assert_ended(detached.0, &back);
}

#[test_id(tcu6vfw)]
#[test]
fn the_silence_bound_given_to_a_session_is_shorter_than_the_alarm_at_any_setting() {
    for still in ["900", "120"] {
        let s = Session::new("bounds-value", still);
        let prefix = s.settings["env"]["CLAUDE_CODE_SHELL_PREFIX"]
            .as_str()
            .unwrap();
        let ms: u64 = prefix.rsplit(' ').next().unwrap().parse().unwrap();
        assert!(ms < still.parse::<u64>().unwrap() * 1000, "{prefix}");
    }
}

#[test_id(tcvm5po)]
#[test]
fn a_command_that_moves_sleeps_as_declared_or_compiles_outlives_the_silence_bound() {
    const WINDOWS: usize = 4;
    let s = Session::new("bounds-moving", "2");
    let release = |name: &str| {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .open(s.dir.join(name))
            .unwrap();
        f.write_all(b"go\n").unwrap();
    };
    for name in ["step", "f"] {
        fifo(&s.dir.join(name));
    }

    let mut writes = s.start_driven(
        "writes",
        "for i in 1 2 3 4; do echo tick; read _ <> step; done; echo done",
    );
    for i in 1..=WINDOWS {
        writes.output_has("tick", i);
        writes.scan();
        release("step");
    }

    let mut sleeps = s.start_driven("sleeps", "sleep 3000; echo done");
    let mut sleeping = None;
    until("the sleep to run", || {
        let mut pids = Vec::new();
        tree(sleeps.child.id(), &mut pids);
        let found = pids.into_iter().find(|p| {
            std::fs::read(
                Path::new(system_paths::PROC)
                    .join(p.to_string())
                    .join("cmdline"),
            )
            .is_ok_and(|c| c.starts_with(b"sleep\x003000"))
        });
        sleeping = found;
        found.is_some()
    });
    let sleeping = sleeping.unwrap();
    for _ in 0..WINDOWS {
        sleeps.scan();
    }
    kill(sleeping, libc::SIGTERM);

    let mut compiles = s.start_driven(
        "compiles",
        "echo $(awk '{print $22}' /proc/$$/stat) > \"$WORK_COMPILE_MARKS/$$\"; : > marked; read _ <> f; echo done",
    );
    until("the compiling command to mark itself", || {
        s.dir.join("marked").exists()
    });
    for _ in 0..WINDOWS {
        compiles.scan();
    }
    release("f");

    for (name, r) in [
        ("writes", writes),
        ("sleeps", sleeps),
        ("compiles", compiles),
    ] {
        let back = r.finish();
        assert_eq!(back.code, 0, "{name}: {back:?}");
        assert!(back.output.ends_with("done\n"), "{name}: {back:?}");
    }
}

#[test_id(tefzvbu)]
#[test]
fn ending_one_command_leaves_the_sessions_other_commands_and_outsiders_running() {
    let s = Session::new("bounds-others", "2");
    let mut outsider = Command::new("sleep").arg("60").spawn().unwrap();
    let go = s.dir.join("go");
    fifo(&go);
    let mut other = s.start_driven("b", "sleep 60 & read _ <> go; kill $!; echo released");
    let mut a = s.start_driven("a", DETACHED);
    a.output_has("first", 1);
    a.scan();
    let back = a.scan_until_ended();
    assert_eq!(back.code, 124, "{back:?}");
    assert!(
        other.child.try_wait().unwrap().is_none(),
        "the other command"
    );
    let outsider_ran_on = outsider.try_wait().unwrap().is_none();
    outsider.kill().unwrap();
    outsider.wait().unwrap();
    assert!(outsider_ran_on, "the outside process");
    std::fs::write(go, "go\n").unwrap();
    let other = other.finish();
    assert_eq!(other.code, 0, "{other:?}");
    assert!(other.output.ends_with("released\n"), "{other:?}");
}

#[test_id(th9ffx0)]
#[test]
fn a_hook_sent_through_the_prefix_keeps_its_input_output_and_status_and_is_not_bounded() {
    let s = Session::new("bounds-hook", "2");
    let prefix = s.settings["env"]["CLAUDE_CODE_SHELL_PREFIX"]
        .as_str()
        .unwrap();
    let (program, args) = prefix.rsplit_once(" -").unwrap();
    // Silent for longer than two windows, with no mark of a shell-tool command.
    let hook = "mkfifo f; read -t 3 <> f; cat; exit 2";
    let line = format!("{} -{args} {}", quote(program), quote(hook));
    let mut child = Command::new("bash")
        .args(["-c", &line])
        .current_dir(&*s.dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"payload").unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(
        (out.status.code(), out.stdout.as_slice()),
        (Some(2), b"payload".as_slice())
    );
}

#[test_id(tswgo4t)]
#[test]
fn a_shell_that_dies_of_its_own_signal_in_time_leaves_its_background_process() {
    let s = Session::new("bounds-own-signal", "900");
    let back = s
        .start(
            "a",
            "sleep 60 >/dev/null 2>&1 & echo $! > bg; kill -TERM $$",
        )
        .back(GIVE_UP);
    let bg: u32 = std::fs::read_to_string(s.dir.join("bg"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let bg = Leftover(bg);
    assert_eq!(back.code, 143, "{back:?}");
    assert!(kill(bg.0, 0), "the background process was ended: {back:?}");
}

#[test_id(tkkplas)]
#[test]
fn a_command_that_ends_in_time_keeps_its_output_exit_status_and_directory() {
    let s = Session::new("bounds-in-time", "900");
    std::fs::create_dir(s.dir.join("sub")).unwrap();
    let back = s
        .start("a", "cd sub; echo out; echo err >&2; cat <<E\nheredoc\nE")
        .back(GIVE_UP);
    assert_eq!(
        (back.code, back.output.as_str()),
        (0, "out\nerr\nheredoc\n")
    );
    let cwd = std::fs::read_to_string(s.dir.join("a.cwd")).unwrap();
    assert!(cwd.trim_end().ends_with("/sub"), "{cwd}");
    let back = s.start("b", "echo out; exit 7").back(GIVE_UP);
    assert_eq!((back.code, back.output.as_str()), (7, "out\n"));
}
