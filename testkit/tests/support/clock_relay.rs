//! The socket a served filing store's clients dial. A request the server answered only because
//! time passed is sent again, so a test's verdict is the code's and not the host's. Every other
//! answer reaches the client as the server wrote it.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use nonwork_pure::{is_closed, is_work_type, Kind};
use serde_json::{json, Value};

use crate::Signal;

/// How long one request may go on being answered by the clock before the test is told so.
pub const CAP: Duration = Duration::from_secs(45);
/// A client bounds each read it makes, not the whole answer: a space this often keeps it waiting.
/// The head line is trimmed before it is parsed.
const BEAT: Duration = Duration::from_millis(100);
/// How often running a request again may give the same read-limit answer before it is the
/// request's answer: a write's is recorded under its id and comes back unchanged.
const SAME_ANSWERS: u32 = 20;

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

    /// A read of the relay's own.
    fn own(argv: &[&str]) -> Request {
        // An object head needs a length, a caller, a task or an id.
        let head = [("argv", json!(argv)), ("request_id", json!("relay:own"))];
        Request {
            argv: argv.iter().map(|a| a.to_string()).collect(),
            head: head.map(|(k, v)| (k.to_string(), v)).into_iter().collect(),
            body: Vec::new(),
        }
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

/// Which clock the guard's refusal in `said` names, if it is one. Given before anything is written.
fn guard_cut(said: &str) -> Option<Clock> {
    if !said.contains("(SPIRA_LC_REQUEST_DEADLINE_MS)") {
        None
    } else if said.contains(": the step took ") {
        Some(Clock::StepOverran)
    } else {
        said.contains(": the step did not start, ")
            .then_some(Clock::BudgetSpent)
    }
}

/// Runs what `make` builds, again while it answers with a guard step's clock. For a program that
/// times the guard itself, with no server for [`front`] to stand before.
pub fn rerun(make: impl Fn() -> Command, cap: Duration) -> Output {
    let began = Instant::now();
    loop {
        #[allow(
            clippy::disallowed_methods,
            reason = "test scaffolding: no scheduler task starts it"
        )]
        let mut out = make().output().expect("the program runs");
        let said = [&out.stdout[..], &out.stderr[..]].concat();
        let said = String::from_utf8_lossy(&said);
        // The relay's own giving up quotes the refusal it gave up on.
        if guard_cut(&said).is_none() || said.contains("served filing store: ") {
            return out;
        }
        if began.elapsed() >= cap {
            let waited = format!("served filing store: waited {cap:?} for the code to answer\n");
            out.stderr.extend_from_slice(waited.as_bytes());
            return out;
        }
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
    if said == "cannot tell: deadline" {
        Some(Clock::DeadlineCut)
    } else if said == r#"{"cannot_tell":"deadline"}"# {
        Some(Clock::DeadlineRefused)
    } else if content && guard_cut(&said).is_some() {
        guard_cut(&said)
    } else if content
        && said.contains("the contract check for ")
        && said.contains("is still running; file again once it finishes")
    {
        Some(Clock::ContractRunning)
    } else {
        reply.read_ended.then_some(Clock::ReadEnded)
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

/// What a write the deadline cut still owes the store once it has replied: the server writes these
/// after the reply.
#[derive(Debug, PartialEq)]
enum Owed {
    Row(String),
    Edge { id: String, on: String },
}

impl Owed {
    fn of(argv: &[String], out: &str) -> Option<Owed> {
        let words: Vec<&str> = argv.iter().map(String::as_str).collect();
        match words.as_slice() {
            ["content", "create" | "create-form" | "q", flags @ ..] => {
                let value = |long: &str, short: &str| {
                    flags.iter().enumerate().find_map(|(i, f)| {
                        if *f == long || *f == short {
                            flags.get(i + 1).copied()
                        } else {
                            f.strip_prefix(long)?.strip_prefix('=')
                        }
                    })
                };
                let rowless = !is_work_type(value("--type", "-t"))
                    || value("--status", "--status").is_some_and(|s| is_closed(Kind::Insight, s));
                created(out).filter(|_| !rowless).map(Owed::Row)
            }
            ["content", "dep", "add", id, on]
            | ["content", "dep", "add", id, on, "--type", "blocks"] => Some(Owed::Edge {
                id: id.to_string(),
                on: on.to_string(),
            }),
            _ => None,
        }
    }

    fn id(&self) -> &str {
        match self {
            Owed::Row(id) | Owed::Edge { id, .. } => id,
        }
    }

    /// Whether `shown`, what `show` printed of the item, holds it.
    fn is_in(&self, shown: &str) -> bool {
        match self {
            Owed::Row(_) => true,
            Owed::Edge { on, .. } => shown.contains(&format!("\"{on}\"")),
        }
    }
}

/// The id a create printed, plain or as `--json`.
fn created(out: &str) -> Option<String> {
    let out = out.trim();
    let id = if out.starts_with(['{', '[']) {
        let v: Value = serde_json::from_str(out).ok()?;
        v.get(0).unwrap_or(&v)["id"].as_str()?.to_string()
    } else {
        out.lines().last()?.to_string()
    };
    (!id.is_empty() && !id.contains(char::is_whitespace)).then_some(id)
}

/// Waits until the store holds `owed`: each look is followed by a `watch` of the item's record,
/// which answers when the record next changes.
fn arrived(upstream: &Path, owed: &Owed, within: Duration) -> bool {
    let began = Instant::now();
    let record = format!("lifecycle/{}", owed.id());
    let mut from = 0;
    loop {
        let left = within.saturating_sub(began.elapsed());
        if left.is_zero() {
            return false;
        }
        let Ok(shown) = send(upstream, &Request::own(&["show", owed.id()]), left) else {
            return false;
        };
        if shown.code == 0 && owed.is_in(&shown.out) {
            return true;
        }
        let wait = left.min(Duration::from_secs(30)).as_millis().to_string();
        let watch = [
            "watch",
            &record,
            "--from-rev",
            &from.to_string(),
            "--wait-ms",
            &wait,
        ];
        let Ok(seen) = send(upstream, &Request::own(&watch), left) else {
            return false;
        };
        let Ok(v) = serde_json::from_str::<Value>(&seen.out) else {
            return false;
        };
        from = ["through", "progress_rev", "list_rev"]
            .iter()
            .find_map(|k| v[k].as_u64())
            .unwrap_or(from);
    }
}

/// The answer to `request` once the code gives one, with whatever a cut write owes the store.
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
    let mut same = 0;
    for n in 0.. {
        let left = cap.saturating_sub(began.elapsed());
        if left.is_zero() {
            break;
        }
        let reply = match send(upstream, &request, left) {
            Ok(reply) => reply,
            Err(e) => return gave_up(&format!("{e}, after {last}")),
        };
        let said = format!("{}{}", reply.out.trim(), reply.err.trim());
        same = if said == last { same + 1 } else { 0 };
        let kind =
            clock(&request.argv, &reply).filter(|k| *k != Clock::ReadEnded || same < SAME_ANSWERS);
        let Some(kind) = kind else {
            let owed = (cut && reply.code == 0)
                .then(|| Owed::of(&request.argv, &reply.out))
                .flatten();
            if let Some(owed) = owed {
                if !arrived(upstream, &owed, cap.saturating_sub(began.elapsed())) {
                    return gave_up(&format!("the store never held {owed:?}"));
                }
            }
            return reply;
        };
        cut |= kind == Clock::DeadlineCut;
        last = said;
        cuts.tell(|seen| seen.push((verb.clone(), kind)));
        // A guard refusal and a cut are re-run or awaited under the same id; a refused commit is
        // the recorded answer of its id.
        if kind == Clock::DeadlineRefused {
            request.renamed(n);
        }
    }
    gave_up(&last)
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
