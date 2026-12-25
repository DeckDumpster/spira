//! One unit's run, from inside the job launchd started for it.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use spira_provider_sdk::{exit_fd::exit_fd, host, process};

use crate::mac::{failed, members, now_ms, signal, Fault, How, Proc, Record, Spec, Store};

/// A command that could not be run, as systemd numbers it.
const NOT_RUN: i32 = 203;
/// How long a run after the end may take.
const POST: Duration = Duration::from_secs(90);
const LOCK: Duration = Duration::from_secs(10);
const LOOK: Duration = Duration::from_millis(20);
/// The most of a stream an end carries.
const TAIL: u64 = 4096;

/// Runs unit `name` to its end and leaves launchd's list; returns only why it could not.
pub fn supervise(store: &Store, name: &str, domain: &str) -> Fault {
    match run(store, name) {
        Ok(lock) => {
            // The lock goes with this process, so a new start waits until launchd let go of it.
            // SAFETY: clears close-on-exec on a descriptor this function holds.
            unsafe { libc::fcntl(lock.as_raw_fd(), libc::F_SETFD, 0) };
            let job = format!("{domain}/{name}");
            let e = Command::new("/bin/launchctl")
                .args(["bootout", &job])
                .exec();
            failed("launchctl bootout", e)
        }
        Err(e) => e,
    }
}

fn run(store: &Store, name: &str) -> Result<File, Fault> {
    let lock = store.lock(name, LOCK)?;
    let spec = store.spec(name)?;
    let asked = host::on_signal(libc::SIGTERM).map_err(|e| failed("SIGTERM", e))?;
    let me = std::process::id();
    let supervisor = Proc::of(me).ok_or_else(|| failed(name, "its supervisor is not listed"))?;
    let coalition =
        process::coalition(me).ok_or_else(|| failed(name, "launchd gave it no coalition"))?;
    let boot = process::boot_id().ok_or_else(|| failed(name, "this boot has no id"))?;
    limits(&spec);
    let mut record = Record {
        name: spec.name.clone(),
        invocation: spec.invocation.clone(),
        started_ms: now_ms(),
        supervisor,
        boot,
        coalition,
        main: None,
        stopping: false,
    };
    let how = match start(store, &spec) {
        Ok(mut child) => {
            record.main = Proc::of(child.id());
            store.write(&record)?;
            let how = follow(store, &spec, &mut record, &mut child, asked.as_fd());
            if !record.stopping {
                record.stopping = true;
                store.write(&record)?;
            }
            end_all(coalition, me, spec.stop_ms);
            how
        }
        Err(e) => {
            store.write(&record)?;
            eprintln!("unit-supervise: {name}: {e}");
            How::Code(NOT_RUN)
        }
    };
    for argv in &spec.stop_post {
        after(&spec, argv, how);
    }
    end_all(coalition, me, spec.stop_ms);
    let output = spec.capture.then(|| store.tails(name, TAIL));
    store.finish(&record, how, output)?;
    Ok(lock)
}

fn limits(spec: &Spec) {
    const OPEN_FILES: libc::rlim_t = 65_536;
    const IO_DISK: libc::c_int = 0;
    const SCOPE_PROCESS: libc::c_int = 0;
    const THROTTLE: libc::c_int = 3;
    extern "C" {
        fn setiopolicy_np(kind: libc::c_int, scope: libc::c_int, how: libc::c_int) -> libc::c_int;
    }
    // SAFETY: each call reads integers or a struct this frame owns; what is set is inherited.
    unsafe {
        let mut files: libc::rlimit = std::mem::zeroed();
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut files) == 0 {
            files.rlim_cur = OPEN_FILES.min(files.rlim_max);
            libc::setrlimit(libc::RLIMIT_NOFILE, &files);
        }
        if spec.nice > 0 {
            libc::setpriority(libc::PRIO_PROCESS, 0, spec.nice);
        }
        if spec.background_io {
            setiopolicy_np(IO_DISK, SCOPE_PROCESS, THROTTLE);
        }
    }
}

fn command(spec: &Spec, argv: &[String]) -> io::Result<Command> {
    let (program, args) = argv
        .split_first()
        .ok_or_else(|| io::Error::other("an empty argv"))?;
    let mut c = Command::new(program);
    c.args(args).stdin(Stdio::null());
    c.env_remove("XPC_SERVICE_NAME").env_remove("XPC_FLAGS");
    c.envs(spec.env.iter().map(|(k, v)| (k, v)));
    if let Some(d) = &spec.cwd {
        c.current_dir(d);
    }
    // SAFETY: only async-signal-safe calls: a session of its own, and the signal this process
    // set aside for itself back to its default.
    unsafe {
        c.pre_exec(|| {
            libc::signal(libc::SIGTERM, libc::SIG_DFL);
            libc::setsid();
            Ok(())
        });
    }
    Ok(c)
}

fn start(store: &Store, spec: &Spec) -> io::Result<Child> {
    let open = |p: &std::path::Path| OpenOptions::new().create(true).append(true).open(p);
    let (out, err) = match &spec.output_append {
        Some(p) => (p.clone(), p.clone()),
        None => store.output(&spec.name),
    };
    let mut c = command(spec, &spec.argv)?;
    c.stdout(open(&out)?).stderr(open(&err)?);
    c.spawn()
        .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", spec.argv[0])))
}

fn how_of(s: ExitStatus) -> How {
    match (s.code(), s.signal()) {
        (Some(c), _) => How::Code(c),
        (None, Some(sig)) => How::Signal(sig),
        _ => How::Unknown,
    }
}

/// Waits for the command to end, for a stop, or for its bound.
fn follow(
    store: &Store,
    spec: &Spec,
    record: &mut Record,
    child: &mut Child,
    asked: BorrowedFd<'_>,
) -> How {
    let began = Instant::now();
    let ended = exit_fd(child.id()).ok();
    let bound = spec
        .runtime_max_ms
        .map(|m| began + Duration::from_millis(m));
    loop {
        if let Ok(Some(s)) = child.try_wait() {
            return how_of(s);
        }
        let mut fds = [
            poll_in(Some(asked)),
            poll_in(ended.as_ref().map(AsFd::as_fd)),
        ];
        let left = bound.map(|b| b.saturating_duration_since(Instant::now()));
        // Without a descriptor for its end, it is looked at again and again.
        let wait = match (&ended, left) {
            (None, l) => l.map_or(LOOK, |l| l.min(LOOK)),
            (Some(_), Some(l)) => l,
            (Some(_), None) => Duration::MAX,
        };
        let ms = i32::try_from(wait.as_millis()).unwrap_or(if wait == Duration::MAX {
            -1
        } else {
            i32::MAX
        });
        // SAFETY: two pollfds for the length of the call.
        unsafe { libc::poll(fds.as_mut_ptr(), 2, ms) };
        let late = bound.is_some_and(|b| Instant::now() >= b);
        if fds[0].revents != 0 || late {
            record.stopping = true;
            let _ = store.write(record);
            end_all(record.coalition, record.supervisor.pid, spec.stop_ms);
            let how = child.wait().map_or(How::Unknown, how_of);
            return match how {
                How::Signal(s) if late => How::TimedOut(s),
                How::Code(_) if late => How::TimedOut(libc::SIGTERM),
                how => how,
            };
        }
    }
}

fn poll_in(fd: Option<BorrowedFd<'_>>) -> libc::pollfd {
    libc::pollfd {
        fd: fd.map_or(-1, |f| f.as_raw_fd()),
        events: libc::POLLIN,
        revents: 0,
    }
}

/// Asks every process of the unit to end, and kills those that have not once `grace_ms` is up.
fn end_all(coalition: u64, me: u32, grace_ms: u64) {
    let until = Instant::now() + Duration::from_millis(grace_ms);
    let mut told = Vec::new();
    loop {
        let left = members(coalition, me);
        if left.is_empty() {
            return;
        }
        let late = Instant::now() >= until;
        for pid in left {
            if late {
                signal(pid, libc::SIGKILL);
            } else if !told.contains(&pid) {
                signal(pid, libc::SIGTERM);
                told.push(pid);
            }
        }
        std::thread::sleep(LOOK);
    }
}

/// A command run once the unit's own has ended, told how, as systemd tells `ExecStopPost`.
fn after(spec: &Spec, argv: &[String], how: How) {
    let (result, code, status) = match how {
        How::Code(0) => ("success", "exited", "0".to_string()),
        How::Code(c) => ("exit-code", "exited", c.to_string()),
        How::Signal(s) => ("signal", "killed", signal_name(s)),
        How::TimedOut(s) => ("timeout", "killed", signal_name(s)),
        How::Unknown => ("exit-code", "exited", "255".to_string()),
    };
    let ran = command(spec, argv).and_then(|mut c| {
        c.stdout(Stdio::null()).stderr(Stdio::inherit());
        c.env("SERVICE_RESULT", result);
        c.env("EXIT_CODE", code).env("EXIT_STATUS", status);
        c.spawn()
    });
    match ran {
        Ok(mut child) => {
            let until = Instant::now() + POST;
            while matches!(child.try_wait(), Ok(None)) {
                if Instant::now() >= until {
                    let _ = child.kill();
                    let _ = child.wait();
                    eprintln!("unit-supervise: {}: {argv:?} took over {POST:?}", spec.name);
                }
                std::thread::sleep(LOOK);
            }
        }
        Err(e) => eprintln!("unit-supervise: {}: {argv:?}: {e}", spec.name),
    }
}

/// systemd names the signal without its `SIG`.
fn signal_name(s: i32) -> String {
    let name = match s {
        libc::SIGHUP => "HUP",
        libc::SIGINT => "INT",
        libc::SIGQUIT => "QUIT",
        libc::SIGABRT => "ABRT",
        libc::SIGKILL => "KILL",
        libc::SIGSEGV => "SEGV",
        libc::SIGPIPE => "PIPE",
        libc::SIGTERM => "TERM",
        _ => return s.to_string(),
    };
    name.into()
}
