//! The source and worker programs a release ships, each started from the release's own files and
//! asked one real message over the real socket. The message names a fact no program publishes, so
//! it changes nothing anywhere; a program's refusal of it is an answer.

use runtime::programs::{declared, Declaration, Request, Response};
use spira_config::bounded::Counted as _;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt as _;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// The fact the check asks for: no program publishes it.
pub const PROBE_FACT: &str = "release.verify.probe";

const EXIT_POLL: Duration = Duration::from_millis(20);
const GONE_GRACE: Duration = Duration::from_millis(500);

/// How long a program has to answer, and to exit once its socket is closed.
#[derive(Clone, Copy)]
pub struct Limits {
    pub answer: Duration,
    pub exit: Duration,
}

pub const LIMITS: Limits = Limits {
    answer: Duration::from_secs(5),
    exit: Duration::from_secs(5),
};

/// For a test that expects every program to answer and exit: past these a program is hung, and the
/// check reports and reaps it well inside the integration harness's own deadline.
pub const HUNG: Limits = Limits {
    answer: Duration::from_secs(30),
    exit: Duration::from_secs(30),
};

/// What is wrong with one program.
#[derive(Debug, PartialEq, Eq)]
pub struct Problem {
    pub why: String,
    /// The program was still running and only missed its time limit, which a loaded host causes
    /// as readily as a hang does.
    pub late: bool,
}

impl Problem {
    fn broken(why: impl Into<String>) -> Problem {
        Problem {
            why: why.into(),
            late: false,
        }
    }

    fn late(why: impl Into<String>) -> Problem {
        Problem {
            why: why.into(),
            late: true,
        }
    }
}

/// [`faults`] as the lines alone.
pub fn problems(rel: &Path, env: &[(String, String)], limits: Limits) -> Vec<String> {
    faults(rel, env, limits)
        .into_iter()
        .map(|p| p.why)
        .collect()
}

/// A problem per program of release `rel` that does not start, answer or exit. `env` overrides the
/// caller's own, as pre-activate's does. A release with no declarations has none to check;
/// one whose declarations cannot be read is refused.
pub fn faults(rel: &Path, env: &[(String, String)], limits: Limits) -> Vec<Problem> {
    let found = match declared(rel) {
        Ok(found) => found,
        Err(e) => {
            return vec![Problem::broken(format!(
                "programs: cannot read the release's declarations: {e}"
            ))]
        }
    };
    std::thread::scope(|s| {
        let asked: Vec<_> = found
            .iter()
            .map(|d| s.spawn(move || check(rel, d, env, limits)))
            .collect();
        found
            .iter()
            .zip(asked)
            .filter_map(|(d, t)| {
                let why = t
                    .join()
                    .unwrap_or_else(|_| Err(Problem::broken("the check panicked")));
                why.err().map(|p| Problem {
                    why: format!("programs: {}: {}", d.program, p.why),
                    ..p
                })
            })
            .collect()
    })
}

fn check(
    rel: &Path,
    d: &Declaration,
    env: &[(String, String)],
    limits: Limits,
) -> Result<(), Problem> {
    let path = rel.join("bin").join(&d.program);
    let (ours, theirs) = UnixStream::pair().map_err(|e| Problem::broken(e.to_string()))?;
    // batch-job: the answer and the exit are each held to `limits`; the program is killed past them
    let child = Command::new(&path)
        .envs(env.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::from(std::os::fd::OwnedFd::from(theirs)))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .counted()
        .spawn()
        .map_err(|e| Problem::broken(format!("cannot start {}: {e}", path.display())))?;
    let mut child = Started(child);
    if let Err(gone) = ask(&ours, limits.answer) {
        return Err(match gone {
            Asked::Gone(how) => Problem::broken(match child.exits_within(GONE_GRACE) {
                Ok(status) => format!("exited ({status}): {how}"),
                Err(_) => how,
            }),
            Asked::Wrong(how) => Problem::broken(how),
            Asked::Late(how) => Problem::late(how),
        });
    }
    drop(ours);
    child
        .exits_within(limits.exit)
        .map(drop)
        .map_err(Problem::late)
}

/// Why a message got no answer: the program closed its socket, answered wrongly, or is there and
/// said nothing in time.
enum Asked {
    Gone(String),
    Wrong(String),
    Late(String),
}

fn ask(socket: &UnixStream, within: Duration) -> Result<(), Asked> {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |t| t.as_millis() as u64);
    let request = Request {
        id: 1,
        fact: PROBE_FACT.into(),
        input: String::new(),
        now_ms,
        deadline_ms: within.as_millis() as u64,
        because: None,
    };
    let sent = within.max(Duration::from_millis(1));
    socket
        .set_write_timeout(Some(sent))
        .and_then(|()| socket.set_read_timeout(Some(sent)))
        .map_err(|e| Asked::Wrong(e.to_string()))?;
    let line = serde_json::to_string(&request).map_err(|e| Asked::Wrong(e.to_string()))?;
    let mut to = socket;
    if let Err(e) = writeln!(to, "{line}").and_then(|()| to.flush()) {
        return Err(Asked::Gone(format!("it was not sent the message ({e})")));
    }
    let mut reply = String::new();
    match BufReader::new(socket).read_line(&mut reply) {
        Ok(0) => Err(Asked::Gone("its socket closed without an answer".into())),
        Ok(_) => match serde_json::from_str::<Response>(&reply) {
            Ok(r) if r.id == request.id => Ok(()),
            Ok(r) => Err(Asked::Wrong(format!(
                "answered message {} to message {}",
                r.id, request.id
            ))),
            Err(e) => Err(Asked::Wrong(format!(
                "answered something unreadable ({e}): {}",
                reply.trim()
            ))),
        },
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            ) =>
        {
            Err(Asked::Late(format!(
                "no answer within {}s",
                within.as_secs_f64()
            )))
        }
        Err(e) => Err(Asked::Gone(format!("its socket failed ({e})"))),
    }
}

/// A started program and everything it started, ended when this is dropped.
struct Started(Child);

impl Started {
    fn exits_within(&mut self, limit: Duration) -> Result<std::process::ExitStatus, String> {
        let began = Instant::now(); // clock-safe: caps a wait for the program's exit
        loop {
            if let Some(status) = self.0.try_wait().map_err(|e| e.to_string())? {
                return Ok(status);
            }
            if began.elapsed() >= limit {
                return Err(format!(
                    "still running {}s after its socket closed",
                    limit.as_secs_f64()
                ));
            }
            // waits-on: the program's exit; cap `limit`
            std::thread::sleep(EXIT_POLL);
        }
    }
}

impl Drop for Started {
    fn drop(&mut self) {
        // The program leads its own process group, so this reaches it and what it started.
        let _ = spira_provider_sdk::process::kill_group(self.0.id() as i32);
        let _ = self.0.wait();
    }
}
