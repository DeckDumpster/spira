//! The socket a served filing store's clients dial. A request the server answered only because
//! time passed is sent again, so a test's verdict is the code's and not the host's. Every other
//! answer reaches the client as the server wrote it.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::Signal;

/// How long one request may go on being answered by the clock before the test is told so.
pub const CAP: Duration = Duration::from_secs(45);
/// A client bounds each read it makes, not the whole answer: a space this often keeps it waiting.
/// The head line is trimmed before it is parsed.
const BEAT: Duration = Duration::from_millis(100);

/// What an answer the clock gave said.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Clock {
    /// A guard step ran past its bound.
    StepOverran,
    /// A guard step was not started, the guard's budget being spent.
    BudgetSpent,
    /// The request's deadline passed before the server had answered.
    DeadlineCut,
    /// The control store refused a commit begun past the deadline: nothing was written.
    DeadlineRefused,
    /// The content store ended a read at its read limit.
    ReadEnded,
    /// A filing stopped waiting on a landing-contract check that is still running.
    ContractRunning,
}

/// Every answer the clock gave, as `(verb, what it said)`, in the order seen.
pub type Cuts = Arc<Signal<Vec<(String, Clock)>>>;

#[derive(Clone)]
struct Request {
    argv: Vec<String>,
    head: serde_json::Map<String, Value>,
    body: Vec<u8>,
}

impl Request {
    fn read(from: &mut impl BufRead) -> Option<Request> {
        let mut line = String::new();
        from.read_line(&mut line).ok().filter(|n| *n > 0)?;
        let mut head = match serde_json::from_str(line.trim()).ok()? {
            Value::Object(o) => o,
            argv => serde_json::Map::from_iter([("argv".to_string(), argv)]),
        };
        let argv: Vec<String> = serde_json::from_value(head.get("argv")?.clone()).ok()?;
        let mut body = vec![0; head.get("len").and_then(Value::as_u64).unwrap_or(0) as usize];
        from.read_exact(&mut body).ok()?;
        // A write re-sent under one id is applied once, so every request carries one.
        static SENT: AtomicUsize = AtomicUsize::new(0);
        head.entry("request_id").or_insert_with(|| {
            json!(format!(
                "relay:{}:{}",
                std::process::id(),
                SENT.fetch_add(1, Ordering::Relaxed)
            ))
        });
        Some(Request { argv, head, body })
    }

    fn verb(&self) -> String {
        let words = if self.argv.first().is_some_and(|v| v == "content") {
            2
        } else {
            1
        };
        self.argv
            .iter()
            .take(words)
            .cloned()
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// A fresh id, for a request whose recorded answer is the clock's.
    fn renamed(&mut self, n: usize) {
        let id = self.head["request_id"].as_str().unwrap_or_default();
        self.head["request_id"] = json!(format!("{id}~{n}"));
    }
}

struct Reply {
    code: i64,
    out: String,
    err: String,
    read_ended: bool,
}

impl Reply {
    fn frame(&self) -> Vec<u8> {
        let mut head = json!({"exit_code": self.code, "len": self.out.len()});
        if !self.err.is_empty() {
            head["err_len"] = json!(self.err.len());
        }
        if self.read_ended {
            head["read_ended"] = json!(true);
        }
        format!("{head}\n{}{}", self.out, self.err).into_bytes()
    }
}

/// Which clock gave `reply` to `argv`; `None` for an answer the code gave. The texts are the ones
/// the server writes.
fn clock(argv: &[String], reply: &Reply) -> Option<Clock> {
    const CANNOT_TELL: i64 = 2;
    if reply.code != CANNOT_TELL {
        return None;
    }
    let said = format!("{}{}", reply.out.trim(), reply.err.trim());
    let content = argv.first().is_some_and(|v| v == "content");
    let read = matches!(
        argv.first().map(String::as_str),
        Some("show" | "list" | "history" | "claimable")
    ) || (content
        && matches!(
            argv.get(1).map(String::as_str),
            Some("show" | "list" | "search" | "events" | "memories" | "state")
        ));
    if said == "cannot tell: deadline" {
        Some(Clock::DeadlineCut)
    } else if said == r#"{"cannot_tell":"deadline"}"# {
        Some(Clock::DeadlineRefused)
    } else if content && said.contains("(SPIRA_LC_REQUEST_DEADLINE_MS)") {
        if said.contains(": the step took ") {
            Some(Clock::StepOverran)
        } else {
            said.contains(": the step did not start, ")
                .then_some(Clock::BudgetSpent)
        }
    } else if content
        && said.contains("the contract check for ")
        && said.contains("is still running; file again once it finishes")
    {
        Some(Clock::ContractRunning)
    } else {
        (reply.read_ended && read).then_some(Clock::ReadEnded)
    }
}

/// One send to the server, its answer read whole within `within`.
fn send(upstream: &Path, request: &Request, within: Duration) -> std::io::Result<Reply> {
    let stream = UnixStream::connect(upstream)?;
    stream.set_read_timeout(Some(within.max(Duration::from_millis(1))))?;
    let mut bytes = serde_json::to_vec(&request.head)?;
    bytes.push(b'\n');
    bytes.extend_from_slice(&request.body);
    (&stream).write_all(&bytes)?;
    let mut from = BufReader::new(&stream);
    let mut line = String::new();
    from.read_line(&mut line)?;
    let head: Value = serde_json::from_str(line.trim())?;
    let mut text = |key: &str| -> std::io::Result<String> {
        let mut bytes = vec![0; head[key].as_u64().unwrap_or(0) as usize];
        from.read_exact(&mut bytes)?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    };
    Ok(Reply {
        code: head["exit_code"].as_i64().unwrap_or(2),
        out: text("len")?,
        err: text("err_len")?,
        read_ended: head["read_ended"].as_bool().unwrap_or(false),
    })
}

/// The id a `content create` printed, when what it filed is owed a lifecycle row.
fn filed<'a>(argv: &[String], out: &'a str) -> Option<&'a str> {
    let creates = argv.len() > 1 && argv[0] == "content" && argv[1] == "create";
    let rowless = argv
        .iter()
        .any(|a| matches!(a.as_str(), "--type" | "-t" | "--status") || a.starts_with("--type="));
    (creates && !rowless)
        .then(|| out.trim().lines().last())
        .flatten()
        .filter(|id| !id.contains(char::is_whitespace))
}

/// The answer to `request` once the code gives one. A write the deadline cut leaves its
/// lifecycle row to be written after the reply, so that row is waited for too.
fn answer(upstream: &Path, mut request: Request, cuts: &Cuts, cap: Duration) -> Reply {
    let began = Instant::now();
    let verb = request.verb();
    let gave_up = |last: &str| {
        Reply {
        code: 2,
        out: String::new(),
        err: format!(
            "served filing store: waited {cap:?} for `{verb}` to be answered by the code; the last: {last}\n"
        ),
        read_ended: false,
    }
    };
    let mut cut = false;
    let mut last = "no answer".to_string();
    for n in 0.. {
        let left = cap.saturating_sub(began.elapsed());
        if left.is_zero() {
            break;
        }
        let reply = match send(upstream, &request, left) {
            Ok(reply) => reply,
            Err(e) => return gave_up(&format!("{e}, after {last}")),
        };
        let Some(kind) = clock(&request.argv, &reply) else {
            let owed = (cut && reply.code == 0)
                .then(|| filed(&request.argv, &reply.out))
                .flatten();
            if let Some(id) = owed {
                if !has_row(upstream, id, cap.saturating_sub(began.elapsed())) {
                    return gave_up(&format!("the lifecycle row of {id} was never written"));
                }
            }
            return reply;
        };
        cut |= kind == Clock::DeadlineCut;
        last = format!("{}{}", reply.out.trim(), reply.err.trim());
        cuts.tell(|seen| seen.push((verb.clone(), kind)));
        // A guard refusal and a cut are re-run or awaited under the same id; a refused commit is
        // the recorded answer of its id.
        if kind == Clock::DeadlineRefused {
            request.renamed(n);
        }
    }
    gave_up(&last)
}

fn has_row(upstream: &Path, id: &str, within: Duration) -> bool {
    let began = Instant::now();
    let show = Request {
        argv: vec!["show".into(), id.into()],
        // An object head needs a length, a caller, a task or an id.
        head: serde_json::Map::from_iter([
            ("argv".to_string(), json!(["show", id])),
            ("request_id".to_string(), json!(format!("relay:row:{id}"))),
        ]),
        body: Vec::new(),
    };
    while began.elapsed() < within {
        if send(upstream, &show, within).is_ok_and(|r| r.code == 0) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10)); // waits-on: the server's settler writing the owed row; cap CAP
    }
    false
}

fn relay(client: UnixStream, upstream: PathBuf, cuts: Cuts, cap: Duration) {
    let Some(request) = client
        .try_clone()
        .ok()
        .and_then(|c| Request::read(&mut BufReader::new(c)))
    else {
        return;
    };
    let (done, answered) = mpsc::channel();
    std::thread::spawn(move || done.send(answer(&upstream, request, &cuts, cap).frame()));
    loop {
        match answered.recv_timeout(BEAT) {
            Ok(frame) => return drop((&client).write_all(&frame)),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if (&client).write_all(b" ").is_err() {
                    return;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
    }
}

/// Serves `listen` by relaying each request to the server on `upstream`, until the process ends.
pub fn front(listen: &Path, upstream: PathBuf, cuts: Cuts, cap: Duration) {
    let listener =
        UnixListener::bind(listen).unwrap_or_else(|e| panic!("{}: {e}", listen.display()));
    std::thread::spawn(move || {
        for client in listener.incoming().flatten() {
            let (upstream, cuts) = (upstream.clone(), cuts.clone());
            std::thread::spawn(move || relay(client, upstream, cuts, cap));
        }
    });
}
