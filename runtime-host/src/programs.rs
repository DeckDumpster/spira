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
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ports::Counted as _;
use runtime::programs::{declared, Message, Programs, Reply, Request, Response};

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
            found.iter().map(|d| d.program.clone()),
            Arc::new(Binaries(bin.to_path_buf())),
        );
        for d in found {
            hosted = hosted.running(&d.program, d.effects);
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

pub struct Hosted {
    spawn: Arc<dyn Spawn>,
    /// Each program's started instance that waits for a message, at most one once a burst ends.
    programs: BTreeMap<String, Mutex<Vec<Running>>>,
    effects: BTreeMap<String, Vec<String>>,
    ids: AtomicU64,
}

impl Hosted {
    pub fn new(programs: impl IntoIterator<Item = String>, spawn: Arc<dyn Spawn>) -> Hosted {
        Hosted {
            spawn,
            programs: programs
                .into_iter()
                .map(|p| (p, Mutex::new(vec![])))
                .collect(),
            effects: BTreeMap::new(),
            ids: AtomicU64::new(1),
        }
    }

    /// Says `program` runs the effects `names` by their own names.
    pub fn running(mut self, program: &str, names: impl IntoIterator<Item = String>) -> Hosted {
        self.effects
            .entry(program.into())
            .or_default()
            .extend(names);
        self
    }

    /// Starts every program and returns. Nothing waits for one to answer; a program that cannot be
    /// started is started again by the message that finds it missing.
    pub fn start(&self) -> Vec<String> {
        let mut failed = vec![];
        for (program, idle) in &self.programs {
            match self.launch(program) {
                Ok(running) => idle.lock().unwrap_or_else(|e| e.into_inner()).push(running),
                Err(why) => failed.push(why),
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
        };
        let line = serde_json::to_string(&request).map_err(|e| Failure::Said(e.to_string()))?;
        let began = Instant::now();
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
            let left = deadline.saturating_sub(began.elapsed());
            if left.is_zero() {
                return Err(ended(running, &late, Duration::ZERO));
            }
            running
                .from
                .get_ref()
                .set_read_timeout(Some(left))
                .map_err(|e| Failure::Said(e.to_string()))?;
            reply.clear();
            match running.from.read_line(&mut reply) {
                Ok(0) => return Err(ended(running, "exited", EXIT_GRACE)),
                Ok(_) => match serde_json::from_str::<Response>(&reply) {
                    Ok(r) if r.id == id => {
                        return match (r.ok, r.err) {
                            (Some(ok), _) => Ok(ok),
                            (None, err) => Err(Failure::Said(format!(
                                "{program}: {}",
                                err.unwrap_or_default()
                            ))),
                        }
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
        self.programs.keys().cloned().collect()
    }

    fn runs(&self, program: &str, name: &str) -> bool {
        self.effects
            .get(program)
            .is_some_and(|names| names.iter().any(|n| n == name))
    }

    fn ask(&self, m: &Message) -> Reply {
        let Some(idle) = self.programs.get(&m.program) else {
            return Reply::Failed(format!("no program {} is hosted", m.program));
        };
        let waiting = idle.lock().unwrap_or_else(|e| e.into_inner()).pop();
        let mut running = match waiting {
            Some(mut running) => {
                if let Some(how) = running.child.exited() {
                    return Reply::Failed(format!("{} exited: {how}", m.program));
                }
                running
            }
            None => match self.launch(&m.program) {
                Ok(running) => running,
                Err(why) => return Reply::Failed(why),
            },
        };
        let (answer, alive) = match self.send(&m.program, &mut running, m) {
            Ok(ok) => (Reply::Answered(ok), true),
            Err(Failure::Ended(why)) => (Reply::Failed(why), false),
            Err(Failure::Said(why)) => (Reply::Failed(why), true),
        };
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
        /// Answers a message read within its deadline of its `now_ms`, and refuses a later one as late.
        RefusesLate,
        /// Takes one byte of a message, then closes with the rest unread.
        ClosesUnread,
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
                        Does::RefusesLate => {
                            // clock-safe: the fixture judges lateness as the worker does, by the wall clock
                            let read = runtime::ports::Clock::now_ms(&runtime::ports::WallClock);
                            let late = read.saturating_sub(request.now_ms) > request.deadline_ms;
                            let said = Response {
                                id: request.id,
                                ok: (!late).then(|| format!("{{\"fact\":\"{}\"}}", request.fact)),
                                err: late.then(|| "asked past its deadline".to_string()),
                            };
                            writeln!(to, "{}", serde_json::to_string(&said).unwrap()).unwrap();
                        }
                        Does::DiesOnTheFirst => {
                            *ends.lock().unwrap() = Some("exit status: 3".into());
                            return;
                        }
                        Does::Answers | Does::AnswersOnceThenExits => {
                            let said = Response {
                                id: request.id,
                                ok: Some(format!("{{\"fact\":\"{}\"}}", request.fact)),
                                err: None,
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
        });
        (
            Hosted::new(["source-fixture".to_string()], program.clone()),
            program,
        )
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

    #[test_id(tj8m3ra)]
    #[test]
    fn a_program_that_exits_mid_message_fails_it_by_name_and_status_and_is_started_again_for_the_next(
    ) {
        let (host, program) = hosted(&[Does::DiesOnTheFirst, Does::Answers]);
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

    #[test_id(tn4z9bw)]
    #[test]
    fn a_program_found_exited_between_messages_fails_the_next_one_and_is_started_again_after_it() {
        let (host, program) = hosted(&[Does::AnswersOnceThenExits, Does::Answers]);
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
        let (host, program) = hosted(&[Does::ClosesUnread, Does::Answers]);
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
        let (host, program) = hosted(&[Does::Silent, Does::RefusesLate]);
        let host = Arc::new(host);
        let busy = {
            let host = host.clone();
            std::thread::spawn(move || host.ask(&message(600)))
        };
        while program.started.load(Ordering::SeqCst) < 1 {
            std::thread::yield_now();
        }
        let mut short = message(200);
        short.now_ms = runtime::ports::Clock::now_ms(&runtime::ports::WallClock);
        assert_eq!(
            host.ask(&short),
            Reply::Answered(r#"{"fact":"wiki.dirty"}"#.into())
        );
        assert!(
            !busy.is_finished(),
            "answered only once the busy one gave up"
        );
        assert_eq!(program.started.load(Ordering::SeqCst), 2);
        assert!(matches!(busy.join().unwrap(), Reply::Failed(why) if why.contains("deadline")));
    }

    #[test_id(tdqx5fj)]
    #[test]
    fn an_instance_answered_while_another_waits_is_stopped_and_one_is_kept() {
        let (host, program) = hosted(&[Does::Answers]);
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
}
