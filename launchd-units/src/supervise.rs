//! One unit's life, from inside the job launchd started for it.

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::net::UnixDatagram;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use spira_provider_sdk::{exit_fd::exit_fd, host, process};

use crate::calendar::Calendar;
use crate::installed::Installed;
use crate::mac::*;
use crate::unit_file::{env_file, expand};

/// A command that could not be run, as systemd numbers it.
const NOT_RUN: i32 = 203;
/// How long a run after the end may take.
const POST: Duration = Duration::from_secs(90);
const LOCK: Duration = Duration::from_secs(10);
const LOOK: Duration = Duration::from_millis(20);
/// The most of a stream an end carries.
const TAIL: u64 = 4096;
/// A Mac that slept keeps no other clock a timer could wait on whole.
const TIMER_LOOK: Duration = Duration::from_secs(20);

/// Runs unit `name` to its end and leaves launchd's list; returns only why it could not.
pub fn supervise(store: &Store, name: &str, domain: &str) -> Fault {
    let ran = run(store, name);
    let lock = match ran {
        Ok(lock) => lock,
        // launchd starts a killed supervisor again, perhaps after its unit was stopped.
        Err(_) if !store.spec_file(name).exists() => None,
        Err(e) => return e,
    };
    if let Some(lock) = lock {
        // The lock goes with this process, so a new start waits until launchd let go of it.
        // SAFETY: clears close-on-exec on a descriptor this function holds.
        unsafe { libc::fcntl(lock.as_raw_fd(), libc::F_SETFD, 0) };
        std::mem::forget(lock);
    }
    let job = format!("{domain}/{name}");
    let e = Command::new(spira_provider_sdk::paths::BIN_LAUNCHCTL)
        .args(["bootout", &job])
        .exec();
    failed("launchctl bootout", e)
}

fn run(store: &Store, name: &str) -> Result<Option<File>, Fault> {
    let lock = store.lock(name, LOCK)?;
    store.settle(name)?;
    let spec = store.spec(name)?;
    let asked = host::on_signal(libc::SIGTERM).map_err(|e| failed("SIGTERM", e))?;
    let me = std::process::id();
    let supervisor = Proc::of(me).ok_or_else(|| failed(name, "its supervisor is not listed"))?;
    let coalition =
        process::coalition(me).ok_or_else(|| failed(name, "launchd gave it no coalition"))?;
    let boot = process::boot_id().ok_or_else(|| failed(name, "this boot has no id"))?;
    limits(&spec);
    let mut s = Supervisor {
        record: Record {
            name: spec.name.clone(),
            invocation: spec.invocation.clone(),
            started_ms: now_ms(),
            supervisor,
            boot,
            coalition,
            main: None,
            phase: Phase::Starting,
            since_ms: now_ms(),
            installed: spec.installed,
            restarts: 0,
            next_ms: None,
            last_ms: None,
            scope: false,
        },
        store,
        spec: &spec,
        asked,
        stopped: false,
        unmet: false,
        says: None,
        env: Vec::new(),
    };
    if store.end(&spec.invocation)?.is_some() {
        s.record.invocation = invocation().map_err(|e| failed("an invocation id", e))?;
    }
    match &spec.timer {
        Some(t) => s.keep_time(t)?,
        None => s.keep_up()?,
    }
    Ok(Some(lock))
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

enum Woke {
    Ended(How),
    Asked,
    Said,
    Late,
}

struct Supervisor<'a> {
    store: &'a Store,
    spec: &'a Spec,
    record: Record,
    asked: OwnedFd,
    /// It was asked to end, so it is not started again.
    stopped: bool,
    /// A condition of its start is not met, so starting it again would change nothing.
    unmet: bool,
    /// Where its processes say they are ready, and still well.
    says: Option<(UnixDatagram, PathBuf)>,
    env: Vec<(String, String)>,
}

impl Supervisor<'_> {
    fn enter(&mut self, phase: Phase) -> Result<(), Fault> {
        self.record.phase = phase;
        self.record.since_ms = now_ms();
        self.store.write(&self.record)
    }

    fn end_all(&self, grace_ms: u64) {
        end_all(self.record.coalition, self.record.supervisor.pid, grace_ms);
    }

    /// Runs the unit again for as long as its restart rule says to.
    fn keep_up(&mut self) -> Result<(), Fault> {
        let mut starts = VecDeque::new();
        loop {
            starts.push_back(Instant::now());
            let how = self.once()?;
            let again = !self.stopped
                && !self.unmet
                && match self.spec.restart {
                    Restart::No => false,
                    Restart::Always => true,
                    Restart::OnFailure => failure(how),
                };
            let window = Duration::from_millis(self.spec.limit_ms);
            starts.retain(|s: &Instant| s.elapsed() < window);
            let given_up = again
                && self.spec.limit_ms > 0
                && self.spec.limit_burst > 0
                && starts.len() >= self.spec.limit_burst;
            let capture = self.spec.capture;
            let output = capture.then(|| self.store.tails(&self.spec.name, TAIL));
            if !again || given_up {
                return self.store.finish(&self.record, how, output, given_up);
            }
            let ended = self.record.clone();
            // The next run is on record before this one's end is told, so it never reads as down.
            self.record.invocation = invocation().map_err(|e| failed("an invocation id", e))?;
            self.record.main = None;
            self.record.restarts += 1;
            self.enter(Phase::Waiting)?;
            self.store.tell_end(&ended, how, output, false)?;
            if self.asked_within(Duration::from_millis(self.spec.restart_ms)) {
                self.record.started_ms = now_ms();
                return self.store.finish(&self.record, How::Code(0), None, false);
            }
        }
    }

    /// Waits this long to be asked to end; whether it was.
    fn asked_within(&mut self, wait: Duration) -> bool {
        let mut fds = [poll_in(Some(self.asked.as_fd()))];
        poll(&mut fds, Some(wait));
        self.stopped |= fds[0].revents != 0;
        self.stopped
    }

    /// One run, from its first command to the last after its end.
    fn once(&mut self) -> Result<How, Fault> {
        self.record.started_ms = now_ms();
        self.record.main = None;
        self.enter(Phase::Starting)?;
        let how = match self.body() {
            Ok(how) => how,
            Err(e) => {
                eprintln!("unit-supervise: {}: {e}", self.spec.name);
                How::Code(NOT_RUN)
            }
        };
        if self.record.phase != Phase::Stopping {
            self.enter(Phase::Stopping)?;
        }
        self.end_all(self.spec.stop_ms);
        for argv in &self.spec.stop_post {
            self.after(argv, how);
        }
        self.end_all(self.spec.stop_ms);
        if let Some((_, at)) = self.says.take() {
            let _ = std::fs::remove_file(at);
        }
        Ok(how)
    }

    fn body(&mut self) -> io::Result<How> {
        let spec = self.spec;
        for c in &spec.only_if {
            let (wanted, path) = match c.strip_prefix('!') {
                Some(p) => (false, p),
                None => (true, c.as_str()),
            };
            if Path::new(path).exists() != wanted {
                eprintln!("unit-supervise: {}: not run, for {c}", spec.name);
                self.unmet = true;
                return Ok(How::Code(0));
            }
        }
        for (dir, mode) in &spec.runtime_dirs {
            let made = std::fs::DirBuilder::new()
                .recursive(true)
                .mode(*mode)
                .create(dir);
            made.map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", dir.display())))?;
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(*mode))?;
        }
        self.env = self.environment()?;
        let began = Instant::now();
        let start = spec.start_ms.map(|m| began + Duration::from_millis(m));
        for c in &spec.pre {
            let how = self.step(c, start)?;
            if self.stopped || (failure(how) && !c.may_fail) {
                return Ok(how);
            }
        }
        let main = Cmd {
            argv: spec.argv.clone(),
            may_fail: false,
        };
        let mut how = How::Code(0);
        for c in std::iter::once(&main).chain(&spec.more) {
            how = self.main(&c.argv, began, start)?;
            if self.stopped || (failure(how) && !c.may_fail) {
                return Ok(how);
            }
        }
        if spec.remain && !failure(how) {
            let up = self.enter(Phase::Up);
            up.map_err(|e| io::Error::other(e.to_string()))?;
            while !self.asked_within(Duration::from_secs(3600)) {}
        }
        Ok(how)
    }

    fn environment(&mut self) -> io::Result<Vec<(String, String)>> {
        let mut env = self.spec.env.clone();
        for f in &self.spec.env_files {
            let path = f.trim_start_matches('-');
            match std::fs::read_to_string(path) {
                Ok(text) => env.extend(env_file(&text)),
                Err(_) if f.starts_with('-') => {}
                Err(e) => return Err(io::Error::new(e.kind(), format!("{path}: {e}"))),
            }
        }
        env.push(("INVOCATION_ID".into(), self.record.invocation.clone()));
        if self.spec.kind == Kind::Notify || self.spec.watchdog_ms.is_some() {
            let at = self
                .store
                .root()
                .join("say")
                .join(std::process::id().to_string());
            let _ = std::fs::remove_file(&at);
            let socket = UnixDatagram::bind(&at)
                .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", at.display())))?;
            socket.set_nonblocking(true)?;
            env.push(("NOTIFY_SOCKET".into(), at.to_string_lossy().into_owned()));
            self.says = Some((socket, at));
        }
        if let Some(ms) = self.spec.watchdog_ms {
            env.push(("WATCHDOG_USEC".into(), (ms * 1000).to_string()));
        }
        Ok(env)
    }

    fn command(&self, argv: &[String]) -> io::Result<Command> {
        let get = |name: &str| {
            let set = self.env.iter().rev().find(|(k, _)| k == name);
            set.map(|(_, v)| v.clone())
                .or_else(|| std::env::var(name).ok())
        };
        // Only a unit file's commands name variables.
        let argv = match self.spec.installed {
            true => expand(argv, &get),
            false => argv.to_vec(),
        };
        let (program, args) = argv
            .split_first()
            .ok_or_else(|| io::Error::other("an empty argv"))?;
        let mut c = Command::new(program);
        c.args(args).stdin(Stdio::null());
        c.env_remove("XPC_SERVICE_NAME").env_remove("XPC_FLAGS");
        c.envs(self.env.iter().map(|(k, v)| (k, v)));
        if let Some(main) = self.record.main {
            c.env("MAINPID", main.pid.to_string());
        }
        if let Some(d) = &self.spec.cwd {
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

    fn spawn(&self, argv: &[String]) -> io::Result<Child> {
        let open = |p: &Path| {
            let f = OpenOptions::new().create(true).append(true).open(p);
            f.map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", p.display())))
        };
        let (out, err) = self.store.output(&self.spec.name);
        let to = self.spec.output_append.as_ref();
        let out = to.unwrap_or(&out);
        let err = self.spec.error_append.as_ref().or(to).unwrap_or(&err);
        let mut c = self.command(argv)?;
        c.stdout(open(out)?).stderr(open(err)?);
        c.spawn()
            .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", argv[0])))
    }

    /// Runs a command that comes before or beside the main one to its end.
    fn step(&mut self, c: &Cmd, until: Option<Instant>) -> io::Result<How> {
        let mut child = match self.spawn(&c.argv) {
            Err(e) if c.may_fail => {
                eprintln!("unit-supervise: {}: {e}", self.spec.name);
                return Ok(How::Code(NOT_RUN));
            }
            other => other?,
        };
        loop {
            let late = match self.wait(&mut child, until) {
                Woke::Ended(how) => return Ok(how),
                Woke::Said => continue,
                Woke::Asked => false,
                Woke::Late => true,
            };
            signal(child.id(), libc::SIGTERM);
            let grace = Instant::now() + Duration::from_millis(self.spec.stop_ms);
            let how = self.end_of(&mut child, grace);
            return Ok(if late { timed_out(how) } else { how });
        }
    }

    fn end_of(&self, child: &mut Child, until: Instant) -> How {
        loop {
            match child.try_wait() {
                Ok(Some(s)) => return how_of(s),
                Ok(None) if Instant::now() < until => std::thread::sleep(LOOK),
                _ => {
                    let _ = child.kill();
                    return child.wait().map_or(How::Unknown, how_of);
                }
            }
        }
    }

    fn main(&mut self, argv: &[String], began: Instant, start: Option<Instant>) -> io::Result<How> {
        let lost = |e: Fault| io::Error::other(e.to_string());
        let mut child = self.spawn(argv)?;
        self.record.main = Proc::of(child.id());
        let mut up = false;
        if self.spec.kind == Kind::Simple {
            up = true;
            if !self.spec.post.is_empty() {
                self.store.write(&self.record).map_err(lost)?;
            }
            if let Some(how) = self.now_up(&mut child, start)? {
                return Ok(how);
            }
        } else {
            self.store.write(&self.record).map_err(lost)?;
        }
        let bound = self.spec.runtime_max_ms;
        let bound = bound.map(|m| began + Duration::from_millis(m));
        let watchdog = self.spec.watchdog_ms.map(Duration::from_millis);
        let mut well = Instant::now();
        loop {
            let starting = start.filter(|_| !up);
            let quiet = watchdog.filter(|_| up).map(|w| well + w);
            let until = [bound, starting, quiet].into_iter().flatten().min();
            match self.wait(&mut child, until) {
                // A unit that is to say it is up, and ended without, did not start.
                Woke::Ended(How::Code(0)) if self.spec.kind == Kind::Notify && !up => {
                    return Ok(How::Unknown)
                }
                Woke::Ended(how) => return Ok(how),
                Woke::Asked => return Ok(self.stop(&mut child)),
                Woke::Late => {
                    eprintln!("unit-supervise: {}: past its bound", self.spec.name);
                    return Ok(timed_out(self.stop(&mut child)));
                }
                Woke::Said => {
                    let said = self.heard();
                    if said.iter().any(|l| l == "WATCHDOG=1") {
                        well = Instant::now();
                    }
                    if !up && said.iter().any(|l| l == "READY=1") {
                        (up, well) = (true, Instant::now());
                        if let Some(how) = self.now_up(&mut child, start)? {
                            return Ok(how);
                        }
                    }
                }
            }
        }
    }

    /// Runs what follows a start; an end when that failed the unit.
    fn now_up(&mut self, child: &mut Child, until: Option<Instant>) -> io::Result<Option<How>> {
        let spec = self.spec;
        for c in &spec.post {
            let how = self.step(c, until)?;
            if self.stopped || (failure(how) && !c.may_fail) {
                let main = self.stop(child);
                return Ok(Some(if self.stopped { main } else { how }));
            }
        }
        let up = self.enter(Phase::Up);
        up.map_err(|e| io::Error::other(e.to_string()))?;
        Ok(None)
    }

    fn heard(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut buf = [0u8; 4096];
        while let Some(Ok(n)) = self.says.as_ref().map(|(s, _)| s.recv(&mut buf)) {
            let text = String::from_utf8_lossy(&buf[..n]);
            out.extend(text.lines().map(String::from));
        }
        out
    }

    /// Ends the main process as the unit says to.
    fn stop(&mut self, child: &mut Child) -> How {
        let _ = self.enter(Phase::Stopping);
        let grace = Duration::from_millis(self.spec.stop_ms);
        let spec = self.spec;
        for c in &spec.stop {
            let _ = self.step(c, Some(Instant::now() + grace));
        }
        if self.spec.main_first {
            signal(child.id(), libc::SIGTERM);
            let how = self.end_of(child, Instant::now() + grace);
            self.end_all(0);
            return how;
        }
        self.end_all(self.spec.stop_ms);
        child.wait().map_or(How::Unknown, how_of)
    }

    /// Waits for the child to end, for word from it, to be asked to end, or for `until`.
    fn wait(&mut self, child: &mut Child, until: Option<Instant>) -> Woke {
        let ended = exit_fd(child.id()).ok();
        loop {
            if let Ok(Some(s)) = child.try_wait() {
                return Woke::Ended(how_of(s));
            }
            let mut fds = [
                poll_in((!self.stopped).then(|| self.asked.as_fd())),
                poll_in(ended.as_ref().map(AsFd::as_fd)),
                poll_in(self.says.as_ref().map(|(s, _)| s.as_fd())),
            ];
            let left = until.map(|u| u.saturating_duration_since(Instant::now()));
            // Without a descriptor for its end, it is looked at again and again.
            let left = match ended {
                Some(_) => left,
                None => Some(left.map_or(LOOK, |l| l.min(LOOK))),
            };
            poll(&mut fds, left);
            if fds[0].revents != 0 {
                self.stopped = true;
                return Woke::Asked;
            }
            if fds[2].revents != 0 {
                return Woke::Said;
            }
            if until.is_some_and(|u| Instant::now() >= u) {
                return Woke::Late;
            }
        }
    }

    /// A command run once the unit's own has ended, told how, as systemd tells `ExecStopPost`.
    fn after(&self, argv: &[String], how: How) {
        let (result, code, status) = match how {
            How::Code(0) => ("success", "exited", "0".to_string()),
            How::Code(c) => ("exit-code", "exited", c.to_string()),
            How::Signal(s) if !failure(how) => ("success", "killed", signal_name(s)),
            How::Signal(s) => ("signal", "killed", signal_name(s)),
            How::TimedOut(s) => ("timeout", "killed", signal_name(s)),
            How::Unknown => ("exit-code", "exited", "255".to_string()),
        };
        let ran = self.command(argv).and_then(|mut c| {
            c.stdout(Stdio::null()).stderr(Stdio::inherit());
            c.env("SERVICE_RESULT", result);
            c.env("EXIT_CODE", code).env("EXIT_STATUS", status);
            c.spawn()
        });
        match ran {
            Ok(mut child) => {
                self.end_of(&mut child, Instant::now() + POST);
            }
            Err(e) => eprintln!("unit-supervise: {}: {argv:?}: {e}", self.spec.name),
        }
    }

    /// Starts the timer's unit each time it elapses, until asked to end.
    fn keep_time(&mut self, t: &Timer) -> Result<(), Fault> {
        let began = now_ms();
        let stamp = self.store.stamp_file(&self.spec.name);
        let stamped = std::fs::read_to_string(&stamp).ok();
        let mut last = stamped.and_then(|s| s.trim().parse::<u64>().ok());
        let made_up = last.filter(|_| t.persistent);
        let mut from = made_up.unwrap_or(began);
        // Another's elapse is not this one's start.
        let mut ran_here = false;
        let calendars: Vec<Calendar> = t
            .calendars
            .iter()
            .filter_map(|c| Calendar::parse(c))
            .collect();
        let jitter = if t.random_ms > 0 {
            random() % t.random_ms
        } else {
            0
        };
        loop {
            let mut due: Vec<u64> = calendars
                .iter()
                .filter_map(|c| c.next((from / 1000) as i64))
                .map(|s| s as u64 * 1000 + jitter)
                .collect();
            if ran_here {
                due.extend(t.every_ms.zip(last).map(|(every, last)| last + every));
            } else {
                due.extend(t.boot_ms.zip(booted_ms()).map(|(after, at)| at + after));
                due.extend(t.start_ms.map(|after| began + after));
                if due.is_empty() {
                    due.extend(t.every_ms.map(|every| began + every));
                }
            }
            let next = due.into_iter().min();
            self.record.next_ms = next;
            self.record.last_ms = last;
            self.enter(Phase::Up)?;
            while next.is_none_or(|n| now_ms() < n) {
                let left = next.map_or(TIMER_LOOK, |n| {
                    Duration::from_millis(n.saturating_sub(now_ms())).min(TIMER_LOOK)
                });
                if self.asked_within(left) {
                    return self.store.finish(&self.record, How::Code(0), None, false);
                }
            }
            let now = now_ms();
            (last, from, ran_here) = (Some(now), now, true);
            let _ = replace(&stamp, now.to_string().as_bytes());
            if let Err(e) = self.elapse(&t.unit) {
                eprintln!("unit-supervise: {}: {e}", self.spec.name);
            }
        }
    }

    fn elapse(&self, unit: &str) -> Result<(), Fault> {
        let me = std::env::current_exe().map_err(|e| failed("this program", e))?;
        let dir = self
            .spec
            .units
            .clone()
            .ok_or_else(|| failed(unit, "no folder of units"))?;
        let units = Installed::at(self.store.clone(), dir, Some(me))?;
        if self.store.live(unit)?.is_some() {
            return Ok(());
        }
        units.begin(unit)
    }
}

/// Whether systemd would call this end a failure: a service asked to end did not fail.
pub(crate) fn failure(how: How) -> bool {
    const CLEAN: [i32; 4] = [libc::SIGHUP, libc::SIGINT, libc::SIGTERM, libc::SIGPIPE];
    match how {
        How::Code(c) => c != 0,
        How::Signal(s) => !CLEAN.contains(&s),
        How::TimedOut(_) | How::Unknown => true,
    }
}

fn timed_out(how: How) -> How {
    match how {
        How::Signal(s) => How::TimedOut(s),
        _ => How::TimedOut(libc::SIGTERM),
    }
}

fn how_of(s: ExitStatus) -> How {
    match (s.code(), s.signal()) {
        (Some(c), _) => How::Code(c),
        (None, Some(sig)) => How::Signal(sig),
        _ => How::Unknown,
    }
}

fn poll_in(fd: Option<BorrowedFd<'_>>) -> libc::pollfd {
    libc::pollfd {
        fd: fd.map_or(-1, |f| f.as_raw_fd()),
        events: libc::POLLIN,
        revents: 0,
    }
}

fn poll(fds: &mut [libc::pollfd], wait: Option<Duration>) {
    // Rounded up, or the last part of a millisecond is spent looking again and again.
    let ms = wait.map_or(-1, |w| {
        i32::try_from(w.as_micros().div_ceil(1000)).unwrap_or(i32::MAX)
    });
    // SAFETY: the pointer and count are those of `fds`.
    unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, ms) };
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

fn booted_ms() -> Option<u64> {
    // SAFETY: plain data, valid zeroed.
    let mut at: libc::timeval = unsafe { std::mem::zeroed() };
    let mut size = std::mem::size_of_val(&at);
    let (out, none) = ((&mut at as *mut libc::timeval).cast(), std::ptr::null_mut());
    // SAFETY: the pointer and size are those of `at`.
    let rc = unsafe { libc::sysctlbyname(c"kern.boottime".as_ptr(), out, &mut size, none, 0) };
    (rc == 0).then_some(at.tv_sec as u64 * 1000)
}

fn random() -> u64 {
    let id = invocation().unwrap_or_default();
    id.get(16..)
        .and_then(|h| u64::from_str_radix(h, 16).ok())
        .unwrap_or(0)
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
