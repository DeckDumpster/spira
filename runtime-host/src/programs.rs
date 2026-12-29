//! The source programs the scheduler hosts, each on a socket pair private to this scheduler: a
//! program of an older release never answers it, and exits when the scheduler's end closes. A
//! message that finds the program exited or late fails naming it; the next one starts it again.
//! A message sent while every started instance of its program is busy starts one more, so a long
//! run never holds a short one up; once answered, an instance beyond the one kept waiting exits.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use ports::Counted as _;
use runtime::ports::{Clock as _, VirtualClock};
use runtime::programs::{declared, Message, Programs, Reply, Request, Response};

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A program that reads nothing cannot hold a write past this.
const WRITE_TIMEOUT: Duration = Duration::from_millis(runtime::programs::DEADLINE_MAX_MS);

/// How long a program that closed its socket is given to be seen to exit.
const EXIT_GRACE: Duration = Duration::from_millis(500);
const EXIT_POLL: Duration = Duration::from_millis(5);

/// A started program as far as the host sees it.
pub trait Child: Send {
    /// How it ended, once it has.
    fn exited(&mut self) -> Option<String>;
    /// Says how it ended, killing it if it is still running after `grace`.
    fn stop(&mut self, grace: Duration) -> String;
}

pub struct Started {
    pub socket: UnixStream,
    pub child: Box<dyn Child>,
}

pub trait Spawn: Send + Sync {
    fn start(&self, program: &str) -> Result<Started, String>;
}

/// Starts `<dir>/<program>` with its end of a fresh socket pair as its standard input.
pub struct Binaries(pub PathBuf);

struct Process(std::process::Child);

fn how(status: std::process::ExitStatus) -> String {
    status.to_string()
}

impl Child for Process {
    fn exited(&mut self) -> Option<String> {
        self.0.try_wait().ok().flatten().map(how)
    }

    fn stop(&mut self, grace: Duration) -> String {
        let began = Instant::now();
        while began.elapsed() < grace {
            if let Some(how) = self.exited() {
                return how;
            }
            // waits-on: the program's exit; cap `grace`
            std::thread::sleep(EXIT_POLL);
        }
        let _ = self.0.kill();
        self.0.wait().map_or_else(|e| e.to_string(), how)
    }
}

/// This process's life, as [`runtime::programs::LIFE_ENV`] says it.
fn life() -> &'static str {
    static LIFE: OnceLock<String> = OnceLock::new();
    LIFE.get_or_init(|| format!("{}-{}", std::process::id(), now_ms()))
}

impl Spawn for Binaries {
    fn start(&self, program: &str) -> Result<Started, String> {
        let (ours, theirs) = UnixStream::pair().map_err(|e| e.to_string())?;
        ours.set_write_timeout(Some(WRITE_TIMEOUT))
            .map_err(|e| e.to_string())?;
        let child = std::process::Command::new(self.0.join(program))
            .stdin(std::process::Stdio::from(std::os::fd::OwnedFd::from(
                theirs,
            )))
            .stdout(std::process::Stdio::null())
            .env(runtime::programs::LIFE_ENV, life())
            .counted()
            .spawn()
            .map_err(|e| format!("{}: {e}", self.0.join(program).display()))?;
        Ok(Started {
            socket: ours,
            child: Box::new(Process(child)),
        })
    }
}

/// Why a message got no fact: the program is gone (and is started again for the next message), or
/// it said so itself.
enum Failure {
    Ended(String),
    Said(String),
}

/// The programs this release ships: its declarations, and its own `bin/` to start them from, so
/// no release but this scheduler's own answers it. None when the release has no declarations.
pub fn of_this_release() -> Option<Hosted> {
    of_release_bin(std::env::current_exe().ok()?.parent()?)
}

fn of_release_bin(bin: &std::path::Path) -> Option<Hosted> {
    let found = declared(bin.parent()?).ok()?;
    (!found.is_empty()).then(|| {
        let mut hosted = Hosted::new(
            found
                .iter()
                .filter(|d| d.resident.is_none())
                .map(|d| d.program.clone()),
            Arc::new(Binaries(bin.to_path_buf())),
        );
        for d in found {
            hosted = match d.resident {
                Some(start) => hosted.resident(&d.program, &start, d.effects),
                None => hosted.running(&d.program, d.effects),
            };
        }
        hosted
    })
}

/// The reply to the message `spec` is, from the program that publishes what it names or runs it.
pub fn ask(programs: Option<&dyn Programs>, spec: &runtime::EffectSpec) -> Result<String, String> {
    let programs =
        programs.ok_or_else(|| format!("no source program is hosted for {}", spec.name))?;
    let now_ms = runtime::ports::Clock::now_ms(&runtime::ports::WallClock);
    match runtime::programs::route(programs, spec, now_ms) {
        Some(m) => match programs.ask(&m) {
            Reply::Answered(ok) => Ok(ok),
            Reply::Failed(why) => Err(why),
            Reply::Withheld => Err(format!("{} was not answered", spec.name)),
        },
        None => Err(format!("no source program is hosted for {}", spec.name)),
    }
}

struct Running {
    to: UnixStream,
    from: BufReader<UnixStream>,
    child: Box<dyn Child>,
}

/// What the host last saw of one program: requests in flight, and how and when it ended unless
/// it has been started since.
#[derive(Default)]
struct Seen {
    busy: usize,
    stopped: Option<Stop>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stop {
    pub how: String,
    pub at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    Waiting,
    Running(usize),
    Stopped(Stop),
}

/// One hosted program as the status document lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub program: String,
    pub kind: &'static str,
    pub state: State,
}

pub(crate) fn kind_of(program: &str) -> &'static str {
    if program.starts_with("worker-") {
        "worker"
    } else {
        "source"
    }
}

pub(crate) fn now_ms() -> u64 {
    runtime::ports::Clock::now_ms(&runtime::ports::WallClock)
}

/// One reply's wait, on the clock its deadline is judged on.
pub(crate) enum Wait<'a> {
    Wall(Instant),
    Virtual(&'a VirtualClock, u64),
}

impl<'a> Wait<'a> {
    pub(crate) fn begin(clock: Option<&'a VirtualClock>) -> Wait<'a> {
        match clock {
            Some(clock) => Wait::Virtual(clock, clock.now_ms()),
            None => Wait::Wall(Instant::now()),
        }
    }

    fn left(&self, deadline: Duration) -> Duration {
        let gone = match self {
            Wait::Wall(began) => began.elapsed(),
            Wait::Virtual(clock, began) => {
                Duration::from_millis(clock.now_ms().saturating_sub(*began))
            }
        };
        deadline.saturating_sub(gone)
    }

    /// Whether a reply now in hand is past `deadline` with no read timeout to have said so. On the
    /// wall clock the read timeout is the judge.
    pub(crate) fn lapsed(&self, deadline: Duration) -> bool {
        matches!(self, Wait::Virtual(..)) && self.left(deadline).is_zero()
    }

    /// How long a wait may block in real time with `left` to run. A virtual clock does not move
    /// with real time, so there only the reply or the program's end ends the wait.
    pub(crate) fn block_for(&self, left: Duration) -> Option<Duration> {
        match self {
            Wait::Wall(_) => Some(left),
            Wait::Virtual(..) => None,
        }
    }
}

pub struct Hosted {
    spawn: Arc<dyn Spawn>,
    seen: BTreeMap<String, Mutex<Seen>>,
    /// Each program's started instance that waits for a message, at most one once a burst ends.
    programs: BTreeMap<String, Mutex<Vec<Running>>>,
    effects: BTreeMap<String, Vec<String>>,
    ids: AtomicU64,
    /// Programs that stay running, each held by its own supervising source.
    residents: BTreeMap<String, Arc<crate::resident::Handle>>,
    supervisors: Mutex<Vec<crate::resident::Resident>>,
    /// The clock reply deadlines are judged on; the wall clock when none.
    clock: Option<VirtualClock>,
}

impl Hosted {
    pub fn new(programs: impl IntoIterator<Item = String>, spawn: Arc<dyn Spawn>) -> Hosted {
        let programs: Vec<String> = programs.into_iter().collect();
        Hosted {
            spawn,
            seen: programs
                .iter()
                .map(|p| (p.clone(), Mutex::new(Seen::default())))
                .collect(),
            programs: programs
                .into_iter()
                .map(|p| (p, Mutex::new(vec![])))
                .collect(),
            effects: BTreeMap::new(),
            ids: AtomicU64::new(1),
            residents: BTreeMap::new(),
            supervisors: Mutex::new(vec![]),
            clock: None,
        }
    }

    /// Judges every reply's deadline on `clock` instead of the wall clock.
    pub fn on_virtual_clock(mut self, clock: VirtualClock) -> Hosted {
        self.clock = Some(clock);
        self
    }

    /// Hosts `program` as one that stays running: its source ([`Hosted::sources`]) starts it, sends
    /// it `start` after each start and starts it again when it ends. It runs the effects `names`.
    pub fn resident(
        mut self,
        program: &str,
        start: &str,
        names: impl IntoIterator<Item = String>,
    ) -> Hosted {
        let (handle, source) = crate::resident::resident(
            program,
            start,
            self.spawn.clone(),
            (crate::resident::BACKOFF_FIRST, crate::resident::BACKOFF_CAP),
        );
        self.residents.insert(program.into(), handle);
        lock(&self.supervisors).push(source);
        self.running(program, names)
    }

    /// The sources that run the resident programs; each is taken once.
    pub fn sources(&self) -> Vec<Box<dyn runtime::sources::Source>> {
        std::mem::take(&mut *lock(&self.supervisors))
            .into_iter()
            .map(|s| Box::new(s) as Box<dyn runtime::sources::Source>)
            .collect()
    }

    /// Says `program` runs the effects `names` by their own names.
    pub fn running(mut self, program: &str, names: impl IntoIterator<Item = String>) -> Hosted {
        self.effects
            .entry(program.into())
            .or_default()
            .extend(names);
        self
    }

    fn seen(&self, program: &str) -> Option<std::sync::MutexGuard<'_, Seen>> {
        self.seen
            .get(program)
            .map(|m| m.lock().unwrap_or_else(|e| e.into_inner()))
    }

    fn stopped(&self, program: &str, how: &str) {
        if let Some(mut seen) = self.seen(program) {
            seen.stopped.get_or_insert(Stop {
                how: how.to_string(),
                at_ms: now_ms(),
            });
        }
    }

    /// Every hosted program with the state the host last saw it in. A waiting instance that has
    /// exited since is seen to have by this look.
    pub fn rows(&self) -> Vec<Row> {
        let mut rows: Vec<Row> = self
            .residents
            .iter()
            .map(|(program, handle)| Row {
                program: program.clone(),
                kind: kind_of(program),
                state: handle.state(),
            })
            .collect();
        rows.extend(self.programs.iter().map(|(program, idle)| {
            let gone = {
                let mut idle = idle.lock().unwrap_or_else(|e| e.into_inner());
                let ended: Vec<_> = idle.iter_mut().map(|r| r.child.exited()).collect();
                ended
                    .iter()
                    .all(Option::is_some)
                    .then(|| ended.into_iter().flatten().next())
                    .flatten()
            };
            if let Some(how) = gone {
                self.stopped(program, &how);
            }
            let seen = self.seen(program).expect("a seen record per program");
            let state = match (&seen.stopped, seen.busy) {
                (_, n) if n > 0 => State::Running(n),
                (Some(stop), _) => State::Stopped(stop.clone()),
                _ => State::Waiting,
            };
            Row {
                program: program.clone(),
                kind: kind_of(program),
                state,
            }
        }));
        rows.sort_by(|a, b| a.program.cmp(&b.program));
        rows
    }

    /// Starts every program and returns. Nothing waits for one to answer; a program that cannot be
    /// started is started again by the message that finds it missing.
    pub fn start(&self) -> Vec<String> {
        let mut failed = vec![];
        for (program, idle) in &self.programs {
            match self.launch(program) {
                Ok(running) => idle.lock().unwrap_or_else(|e| e.into_inner()).push(running),
                Err(why) => {
                    self.stopped(program, &why);
                    failed.push(why)
                }
            }
        }
        failed
    }

    fn launch(&self, program: &str) -> Result<Running, String> {
        let started = self
            .spawn
            .start(program)
            .map_err(|e| format!("{program} could not be started: {e}"))?;
        let from = started
            .socket
            .try_clone()
            .map_err(|e| format!("{program}: {e}"))?;
        if let Some(mut seen) = self.seen(program) {
            seen.stopped = None;
        }
        Ok(Running {
            to: started.socket,
            from: BufReader::new(from),
            child: started.child,
        })
    }

    fn send(&self, program: &str, running: &mut Running, m: &Message) -> Result<String, Failure> {
        let id = self.ids.fetch_add(1, Ordering::Relaxed);
        let request = Request {
            id,
            fact: m.fact.clone(),
            input: m.input.clone(),
            now_ms: m.now_ms,
            deadline_ms: m.deadline_ms,
            because: ports::asker::current().map(|a| a.because().to_string()),
        };
        let line = serde_json::to_string(&request).map_err(|e| Failure::Said(e.to_string()))?;
        let wait = Wait::begin(self.clock.as_ref());
        let deadline = Duration::from_millis(m.deadline_ms);
        let ended = |running: &mut Running, what: &str, grace: Duration| {
            Failure::Ended(format!("{program} {what}: {}", running.child.stop(grace)))
        };
        if writeln!(running.to, "{line}").is_err() {
            return Err(ended(running, "exited", EXIT_GRACE));
        }
        let late = format!(
            "did not answer within {} ms (the deadline passed)",
            m.deadline_ms
        );
        let mut reply = String::new();
        loop {
            let left = wait.left(deadline);
            if left.is_zero() {
                return Err(ended(running, &late, Duration::ZERO));
            }
            running
                .from
                .get_ref()
                .set_read_timeout(wait.block_for(left))
                .or_else(|e| match e.raw_os_error() {
                    // A Mac refuses it once the program has closed its end, and then no read waits.
                    Some(libc::EINVAL) if cfg!(target_os = "macos") => Ok(()),
                    _ => Err(Failure::Said(e.to_string())),
                })?;
            reply.clear();
            match running.from.read_line(&mut reply) {
                Ok(0) => return Err(ended(running, "exited", EXIT_GRACE)),
                Ok(_) => match serde_json::from_str::<Response>(&reply) {
                    Ok(r) if r.id == id => {
                        if wait.lapsed(deadline) {
                            return Err(ended(running, &late, Duration::ZERO));
                        }
                        if let (Some((revs, seen)), Some(ask)) = (r.made, ports::asker::current()) {
                            ask.hear(revs, seen);
                        }
                        return match (r.ok, r.err) {
                            (Some(ok), _) => Ok(ok),
                            (None, err) => Err(Failure::Said(format!(
                                "{program}: {}",
                                err.unwrap_or_default()
                            ))),
                        };
                    }
                    Ok(_) | Err(_) => continue,
                },
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    return Err(ended(running, &late, Duration::ZERO))
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::BrokenPipe
                    ) =>
                {
                    return Err(ended(running, "exited", EXIT_GRACE))
                }
                Err(e) => return Err(Failure::Said(format!("{program}: {e}"))),
            }
        }
    }
}

impl Programs for Hosted {
    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .programs
            .keys()
            .chain(self.residents.keys())
            .cloned()
            .collect();
        names.sort();
        names
    }

    fn runs(&self, program: &str, name: &str) -> bool {
        self.effects
            .get(program)
            .is_some_and(|names| names.iter().any(|n| n == name))
    }

    fn ask(&self, m: &Message) -> Reply {
        if let Some(resident) = self.residents.get(&m.program) {
            let wait = Wait::begin(self.clock.as_ref());
            return resident.ask(m, &wait);
        }
        let Some(idle) = self.programs.get(&m.program) else {
            return Reply::Failed(format!("no program {} is hosted", m.program));
        };
        let waiting = idle.lock().unwrap_or_else(|e| e.into_inner()).pop();
        let mut running = match waiting {
            Some(mut running) => {
                if let Some(how) = running.child.exited() {
                    self.stopped(&m.program, &how);
                    return Reply::Failed(format!("{} exited: {how}", m.program));
                }
                running
            }
            None => match self.launch(&m.program) {
                Ok(running) => running,
                Err(why) => {
                    self.stopped(&m.program, &why);
                    return Reply::Failed(why);
                }
            },
        };
        if let Some(mut seen) = self.seen(&m.program) {
            seen.busy += 1;
        }
        let (answer, alive) = match self.send(&m.program, &mut running, m) {
            Ok(ok) => (Reply::Answered(ok), true),
            Err(Failure::Ended(why)) => (Reply::Failed(why), false),
            Err(Failure::Said(why)) => (Reply::Failed(why), true),
        };
        if let Some(mut seen) = self.seen(&m.program) {
            seen.busy -= 1;
        }
        if let (Reply::Failed(why), false) = (&answer, alive) {
            let others = !idle.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
                || self.seen(&m.program).is_some_and(|s| s.busy > 0);
            if !others {
                self.stopped(&m.program, why);
            }
        }
        if alive {
            let mut waiting = idle.lock().unwrap_or_else(|e| e.into_inner());
            if waiting.is_empty() {
                waiting.push(running);
            } else {
                drop(waiting);
                let Running {
                    to,
                    from,
                    mut child,
                } = running;
                drop((to, from));
                child.stop(EXIT_GRACE);
            }
        }
        answer
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Barrier;

    use runtime::ports::VirtualClock;

    use super::*;

    #[derive(Clone, Copy)]
    enum Does {
        /// Answers every message with its fact, until the socket closes.
        Answers,
        /// Reads one message, answers it, then ends with status 9.
        AnswersOnceThenExits,
        /// Reads one message and ends with status 3 without answering.
        DiesOnTheFirst,
        /// Reads and never answers.
        Silent,
        /// Answers every message, the first only between two waits on the program's gate: one
        /// says it has been read, the next releases the reply.
        HoldsTheFirst,
        /// Takes one byte of a message, then closes with the rest unread.
        ClosesUnread,
        /// Answers every message only after many times its deadline of real time.
        AnswersLate,
        /// Advances the program's clock by the message's deadline, then answers it.
        AnswersOnceItsClockHasMoved,
    }

    struct Fake(Arc<Mutex<Option<String>>>);

    impl Child for Fake {
        fn exited(&mut self) -> Option<String> {
            self.0.lock().unwrap().clone()
        }

        fn stop(&mut self, _: Duration) -> String {
            self.0
                .lock()
                .unwrap()
                .get_or_insert_with(|| "killed".into())
                .clone()
        }
    }

    struct Program {
        does: Mutex<Vec<Does>>,
        started: AtomicU64,
        clock: VirtualClock,
        gate: Arc<Barrier>,
    }

    impl Spawn for Program {
        fn start(&self, _: &str) -> Result<Started, String> {
            self.started.fetch_add(1, Ordering::SeqCst);
            let does = {
                let mut all = self.does.lock().unwrap();
                if all.len() > 1 {
                    all.remove(0)
                } else {
                    all[0]
                }
            };
            let (ours, theirs) = UnixStream::pair().unwrap();
            let status = Arc::new(Mutex::new(None));
            let ends = status.clone();
            let clock = self.clock.clone();
            let gate = self.gate.clone();
            std::thread::spawn(move || {
                if matches!(does, Does::ClosesUnread) {
                    let mut byte = [0u8; 1];
                    let _ = std::io::Read::read(&mut &theirs, &mut byte);
                    drop(theirs);
                    *ends.lock().unwrap() = Some("exit status: 4".into());
                    return;
                }
                let mut to = theirs.try_clone().unwrap();
                let mut asked = 0;
                for line in BufReader::new(theirs).lines() {
                    let Ok(request) = serde_json::from_str::<Request>(&line.unwrap()) else {
                        continue;
                    };
                    asked += 1;
                    match does {
                        Does::Silent | Does::ClosesUnread => continue,
                        Does::AnswersLate => {
                            // clock-safe: what is tested is a reply that real time has made late
                            std::thread::sleep(Duration::from_millis(500));
                            let said = Response {
                                id: request.id,
                                ok: Some(format!("{{\"fact\":\"{}\"}}", request.fact)),
                                err: None,
                                made: None,
                            };
                            // A host that gave up has closed its end.
                            let _ = writeln!(to, "{}", serde_json::to_string(&said).unwrap());
                        }
                        Does::AnswersOnceItsClockHasMoved => {
                            clock.advance(request.deadline_ms);
                            let said = Response {
                                id: request.id,
                                ok: Some(String::new()),
                                err: None,
                                made: None,
                            };
                            // A host that gave up has closed its end.
                            let _ = writeln!(to, "{}", serde_json::to_string(&said).unwrap());
                        }
                        Does::DiesOnTheFirst => {
                            *ends.lock().unwrap() = Some("exit status: 3".into());
                            return;
                        }
                        Does::Answers | Does::AnswersOnceThenExits | Does::HoldsTheFirst => {
                            if matches!(does, Does::HoldsTheFirst) && asked == 1 {
                                gate.wait();
                                gate.wait();
                            }
                            let said = Response {
                                id: request.id,
                                ok: Some(format!("{{\"fact\":\"{}\"}}", request.fact)),
                                err: None,
                                made: None,
                            };
                            writeln!(to, "{}", serde_json::to_string(&said).unwrap()).unwrap();
                            if matches!(does, Does::AnswersOnceThenExits) && asked == 1 {
                                *ends.lock().unwrap() = Some("exit status: 9".into());
                                return;
                            }
                        }
                    }
                }
            });
            Ok(Started {
                socket: ours,
                child: Box::new(Fake(status)),
            })
        }
    }

    fn hosted(does: &[Does]) -> (Hosted, Arc<Program>) {
        let program = Arc::new(Program {
            does: Mutex::new(does.to_vec()),
            started: AtomicU64::new(0),
            clock: VirtualClock::new(0),
            gate: Arc::new(Barrier::new(2)),
        });
        (
            Hosted::new(["source-fixture".to_string()], program.clone()),
            program,
        )
    }

    /// As [`hosted`], on a clock that stands still: no load on this box can make a reply late.
    fn unhurried(does: &[Does]) -> (Hosted, Arc<Program>) {
        let (host, program) = hosted(does);
        (host.on_virtual_clock(program.clock.clone()), program)
    }

    fn message(deadline_ms: u64) -> Message {
        Message {
            program: "source-fixture".into(),
            fact: "wiki.dirty".into(),
            input: String::new(),
            now_ms: 0,
            deadline_ms,
        }
    }

    #[test_id(tv5kq2e)]
    #[test]
    fn starting_the_programs_returns_while_none_has_answered_and_a_silent_one_fails_its_message_at_the_deadline(
    ) {
        let (host, program) = hosted(&[Does::Silent]);
        assert!(host.start().is_empty());
        assert_eq!(program.started.load(Ordering::SeqCst), 1);
        let Reply::Failed(why) = host.ask(&message(30)) else {
            panic!("a silent program answers nothing");
        };
        assert!(
            why.contains("source-fixture") && why.contains("30 ms") && why.contains("deadline"),
            "{why}"
        );
    }

    #[test_id(tv46nef)]
    #[test]
    fn a_reply_is_late_only_by_the_clock_the_host_judges_it_on() {
        let answered = Reply::Answered(r#"{"fact":"wiki.dirty"}"#.into());
        let on_a_standing_clock = |does| hosted(does).0.on_virtual_clock(VirtualClock::new(0));
        assert_eq!(
            on_a_standing_clock(&[Does::AnswersLate]).ask(&message(10)),
            answered
        );
        let exited = on_a_standing_clock(&[Does::DiesOnTheFirst]).ask(&message(10));
        assert!(
            matches!(&exited, Reply::Failed(why) if why.contains("source-fixture exited")),
            "{exited:?}"
        );
        let late = hosted(&[Does::AnswersLate]).0.ask(&message(10));
        assert!(
            matches!(&late, Reply::Failed(why) if why.starts_with(
                "source-fixture did not answer within 10 ms (the deadline passed)"
            )),
            "{late:?}"
        );
    }

    #[test_id(t93dqno)]
    #[test]
    fn a_resident_programs_reply_is_waited_for_on_the_same_clock() {
        let (_, program) = hosted(&[Does::AnswersLate]);
        let (host, _running) = hosted_resident(program, VirtualClock::new(0));
        assert_eq!(
            host.ask(&message(10)),
            Reply::Answered(r#"{"fact":"wiki.dirty"}"#.into())
        );
    }

    #[test_id(t23t7bt)]
    #[test]
    fn a_reply_the_virtual_clock_has_left_behind_is_late_from_a_started_or_resident_program() {
        let late = |reply: Reply| {
            assert!(
                matches!(&reply, Reply::Failed(why) if why.starts_with(
                    "source-fixture did not answer within 10 ms (the deadline passed)"
                )),
                "{reply:?}"
            )
        };
        let (host, program) = hosted(&[Does::AnswersOnceItsClockHasMoved]);
        late(
            host.on_virtual_clock(program.clock.clone())
                .ask(&message(10)),
        );
        let (_, program) = hosted(&[Does::AnswersOnceItsClockHasMoved]);
        let clock = program.clock.clone();
        let (host, _running) = hosted_resident(program.clone(), clock);
        late(host.ask(&message(10)));
    }

    /// `program` hosted as a resident on `clock`, once its supervisor has started it.
    fn hosted_resident(
        program: Arc<Program>,
        clock: VirtualClock,
    ) -> (Hosted, tokio::runtime::Runtime) {
        let host = Hosted::new([], program.clone())
            .resident("source-fixture", "listen", [])
            .on_virtual_clock(clock);
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        let running = host.sources().remove(0).run(tx);
        runtime.spawn(async move {
            let _open = rx;
            running.await
        });
        // waits-on: the supervisor starting the program; cap the test's own deadline
        while program.started.load(Ordering::SeqCst) < 1 {
            std::thread::yield_now();
        }
        (host, runtime)
    }

    #[test_id(tj8m3ra)]
    #[test]
    fn a_program_that_exits_mid_message_fails_it_by_name_and_status_and_is_started_again_for_the_next(
    ) {
        let (host, program) = unhurried(&[Does::DiesOnTheFirst, Does::Answers]);
        host.start();
        let Reply::Failed(why) = host.ask(&message(2_000)) else {
            panic!("it died");
        };
        assert!(
            why.contains("source-fixture exited") && why.contains("exit status: 3"),
            "{why}"
        );
        assert_eq!(
            host.ask(&message(2_000)),
            Reply::Answered(r#"{"fact":"wiki.dirty"}"#.into())
        );
        assert_eq!(program.started.load(Ordering::SeqCst), 2);
    }

    #[test_id(tbqitn5)]
    #[test]
    fn a_program_late_with_its_reply_is_stopped_and_the_next_message_starts_another() {
        let (host, program) = unhurried(&[Does::AnswersOnceItsClockHasMoved, Does::Answers]);
        let Reply::Failed(why) = host.ask(&message(10)) else {
            panic!("it was late");
        };
        assert!(why.contains("deadline"), "{why}");
        assert!(matches!(host.ask(&message(10)), Reply::Answered(_)));
        assert_eq!(program.started.load(Ordering::SeqCst), 2);
    }

    #[test_id(tn4z9bw)]
    #[test]
    fn a_program_found_exited_between_messages_fails_the_next_one_and_is_started_again_after_it() {
        let (host, program) = unhurried(&[Does::AnswersOnceThenExits, Does::Answers]);
        host.start();
        assert!(matches!(host.ask(&message(2_000)), Reply::Answered(_)));
        // The fake records its status after it has answered; wait for that signal, not a time.
        let status = loop {
            let found = host.ask(&message(2_000));
            if let Reply::Failed(why) = found {
                break why;
            }
            std::thread::yield_now();
        };
        assert!(
            status.contains("source-fixture") && status.contains("exit status: 9"),
            "{status}"
        );
        assert!(matches!(host.ask(&message(2_000)), Reply::Answered(_)));
        assert_eq!(program.started.load(Ordering::SeqCst), 2);
    }

    #[test_id(tpjjrru)]
    #[test]
    fn a_program_that_closes_with_a_message_unread_fails_it_as_exited_and_is_started_again() {
        let (host, program) = unhurried(&[Does::ClosesUnread, Does::Answers]);
        host.start();
        let Reply::Failed(why) = host.ask(&message(2_000)) else {
            panic!("it closed");
        };
        assert!(why.contains("source-fixture exited"), "{why}");
        assert!(matches!(host.ask(&message(2_000)), Reply::Answered(_)));
        assert_eq!(program.started.load(Ordering::SeqCst), 2);
    }

    #[test_id(t5jo4o6)]
    #[test]
    fn a_message_sent_while_the_only_instance_is_busy_is_answered_by_another_it_starts() {
        let (host, program) = unhurried(&[Does::HoldsTheFirst, Does::Answers]);
        let host = Arc::new(host);
        let answered = Reply::Answered(r#"{"fact":"wiki.dirty"}"#.into());
        let busy = {
            let host = host.clone();
            std::thread::spawn(move || host.ask(&message(600)))
        };
        program.gate.wait();
        assert_eq!(host.ask(&message(200)), answered);
        assert_eq!(program.started.load(Ordering::SeqCst), 2);
        program.gate.wait();
        assert_eq!(busy.join().unwrap(), answered);
    }

    #[test_id(tdqx5fj)]
    #[test]
    fn an_instance_answered_while_another_waits_is_stopped_and_one_is_kept() {
        let (host, program) = unhurried(&[Does::Answers]);
        host.start();
        host.start();
        assert_eq!(program.started.load(Ordering::SeqCst), 2);
        assert!(matches!(host.ask(&message(2_000)), Reply::Answered(_)));
        assert_eq!(host.programs["source-fixture"].lock().unwrap().len(), 1);
        assert!(matches!(host.ask(&message(2_000)), Reply::Answered(_)));
        assert_eq!(program.started.load(Ordering::SeqCst), 2);
    }

    #[test_id(tq1c6xd)]
    #[test]
    fn a_message_to_a_program_nobody_hosts_fails_naming_it() {
        let (host, _) = hosted(&[Does::Answers]);
        let mut m = message(100);
        m.program = "source-net".into();
        assert!(matches!(host.ask(&m), Reply::Failed(why) if why.contains("source-net")));
    }

    #[test_id(t51eihz)]
    #[test]
    fn every_declared_program_is_a_binary_of_the_workspace_the_release_builds() {
        let tree = testkit::manifest_dir().join("..");
        let declared = declared(&tree).unwrap();
        assert!(!declared.is_empty());
        for d in declared {
            let wanted = format!("name = \"{}\"\npath = \"src/main.rs\"", d.program);
            let built = std::fs::read_dir(&tree).unwrap().any(|e| {
                std::fs::read_to_string(e.unwrap().path().join("Cargo.toml"))
                    .is_ok_and(|manifest| manifest.contains(&wanted))
            });
            assert!(built, "{}", d.program);
        }
    }

    #[test_id(ttli1h7)]
    #[test]
    fn a_release_hosts_the_programs_its_directories_declare_and_one_that_declares_none_hosts_nothing(
    ) {
        let release = testkit::TempDir::new("release-programs");
        std::fs::create_dir_all(release.path().join("bin")).unwrap();
        let bin = release.path().join("bin");
        assert!(of_release_bin(&bin).is_none());
        let dir = release.path().join("source-fixture");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("program.json"),
            r#"{"program":"fixture-source","facts":["f"]}"#,
        )
        .unwrap();
        assert_eq!(of_release_bin(&bin).unwrap().names(), ["fixture-source"]);
    }

    #[test_id(t3eh8ll)]
    #[test]
    fn a_declared_resident_program_is_hosted_by_its_own_source_and_never_started_by_a_message() {
        let release = testkit::TempDir::new("release-resident");
        let bin = release.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let dir = release.path().join("source-fixture");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("program.json"),
            r#"{"program":"source-fixture","resident":"listen","effects":["fixture.reload"]}"#,
        )
        .unwrap();
        let host = of_release_bin(&bin).unwrap();
        assert_eq!(host.names(), ["source-fixture"]);
        assert!(host.runs("source-fixture", "fixture.reload"));
        assert!(
            host.start().is_empty(),
            "no start of its own: the source starts it"
        );
        let rows = host.rows();
        assert_eq!((rows.len(), rows[0].kind), (1, "source"));
        let sources = host.sources();
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].name(), "source-fixture");
        assert!(host.sources().is_empty(), "the supervisors are taken once");
    }

    fn state(host: &Hosted) -> State {
        host.rows().remove(0).state
    }

    #[test_id(tit11nw)]
    #[test]
    fn a_hosted_program_is_listed_waiting_running_in_flight_stopped_with_its_status_and_waiting_once_restarted(
    ) {
        let (host, program) = unhurried(&[Does::DiesOnTheFirst, Does::HoldsTheFirst]);
        let host = Arc::new(host);
        assert_eq!(host.rows()[0].kind, "source");
        assert_eq!(state(&host), State::Waiting);
        let Reply::Failed(_) = host.ask(&message(2_000)) else {
            panic!("it died");
        };
        let State::Stopped(stop) = state(&host) else {
            panic!("it died on its first message");
        };
        assert!(stop.how.contains("exit status: 3"), "{}", stop.how);
        assert!(stop.at_ms > 0);
        let in_flight = {
            let host = host.clone();
            std::thread::spawn(move || host.ask(&message(300)))
        };
        program.gate.wait();
        assert_eq!(state(&host), State::Running(1));
        program.gate.wait();
        assert!(matches!(in_flight.join().unwrap(), Reply::Answered(_)));
        assert!(matches!(host.ask(&message(2_000)), Reply::Answered(_)));
        assert_eq!(state(&host), State::Waiting);
    }

    #[test_id(t4vj2jn)]
    #[test]
    fn an_instance_beyond_the_first_that_exits_after_a_burst_is_not_a_stop() {
        let (host, _) = unhurried(&[Does::Answers]);
        host.start();
        host.start();
        assert!(matches!(host.ask(&message(2_000)), Reply::Answered(_)));
        assert_eq!(state(&host), State::Waiting);
    }

    #[test_id(temq3vr)]
    #[test]
    fn a_program_whose_binary_is_absent_is_listed_stopped_with_the_reason() {
        let bin = testkit::TempDir::new("absent-binary");
        let host = Hosted::new(
            ["worker-absent".to_string()],
            Arc::new(Binaries(bin.path().to_path_buf())),
        );
        assert_eq!(host.start().len(), 1);
        let row = host.rows().remove(0);
        assert_eq!(row.kind, "worker");
        let State::Stopped(stop) = row.state else {
            panic!("never started");
        };
        assert!(
            stop.how.contains("worker-absent could not be started"),
            "{}",
            stop.how
        );
    }
}
