//! The socket a served store's clients dial. A request the server answered only because
//! time passed is sent again, so a test's verdict is the code's and not the host's. Every other
//! answer reaches the client as the server wrote it.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use nonwork_pure::{is_closed, is_work_type, Kind};
use serde_json::{json, Value};

use crate::Signal;

/// How long one request may go on being answered by the clock before the test is told so.
pub const CAP: Duration = Duration::from_secs(45);
/// A client bounds each read it makes, not the whole answer: a space this often keeps it waiting.
/// The head line is trimmed before it is parsed. A call dropped before the first space reaches
/// the client as a drop, which it sends again by its own rules.
const BEAT: Duration = Duration::from_secs(1);
/// Between two sends of a request whose answer can be given again at once.
const PACE: Duration = Duration::from_millis(50);
/// Where a client's connection stands: nothing written to it, kept waiting by a space, or closed.
const SILENT: u8 = 0;
const BEATEN: u8 = 1;
const DROPPED: u8 = 2;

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
    /// A filing was recorded to be made once its landing-contract check settles.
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
        head.entry("request_id").or_insert_with(|| json!(mint()));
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
        // An object head needs a length, a caller, a task or an id. The server records the answer
        // of a `watch` under its id, so each needs its own.
        let head = [("argv", json!(argv)), ("request_id", json!(mint()))];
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

/// `spira-store`'s client has these, and cannot be depended on here: it sits above
/// `spira-config`, which depends on this crate.
const CANNOT_TELL: i64 = 2;
const DEADLINE_ANSWERS: [&str; 2] = ["cannot tell: deadline", "cannot tell: Deadline"];

#[derive(Default)]
struct Reply {
    code: i64,
    out: String,
    err: String,
    read_ended: bool,
}

impl Reply {
    fn text(&self) -> String {
        format!("{}{}", self.out.trim(), self.err.trim())
    }
}

/// An id no other request of this process carries.
fn mint() -> String {
    static SENT: AtomicUsize = AtomicUsize::new(0);
    let n = SENT.fetch_add(1, Ordering::Relaxed);
    format!("relay:{}:{n}", std::process::id())
}

fn frame(reply: &Reply) -> Vec<u8> {
    let mut head = json!({"exit_code": reply.code, "len": reply.out.len()});
    if !reply.err.is_empty() {
        head["err_len"] = json!(reply.err.len());
    }
    if reply.read_ended {
        head["read_ended"] = json!(true);
    }
    format!("{head}\n{}{}", reply.out, reply.err).into_bytes()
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

/// Runs what `make` builds. A `spira-lc content` run with no server for [`front`] to stand
/// before times the guard itself; one refused by that clock has written nothing and is run again.
/// Any other program may have written before the refusal, so it runs once.
pub fn rerun(make: impl Fn() -> Command, cap: Duration) -> Output {
    let began = Instant::now();
    loop {
        let mut command = make();
        let one_write = Path::new(command.get_program())
            .file_name()
            .is_some_and(|n| n == "spira-lc")
            && command.get_args().next().is_some_and(|a| a == "content");
        #[allow(
            clippy::disallowed_methods,
            reason = "test scaffolding: no scheduler task starts it"
        )]
        let mut out = command.output().expect("the program runs");
        let said = [&out.stdout[..], &out.stderr[..]].concat();
        let said = String::from_utf8_lossy(&said);
        // The relay's own giving up quotes the refusal it gave up on.
        if !one_write
            || out.status.success()
            || guard_cut(&said).is_none()
            || said.contains("served store: ")
        {
            return out;
        }
        if began.elapsed() >= cap {
            let waited = format!("served store: waited {cap:?} for the code to answer\n");
            out.stderr.extend_from_slice(waited.as_bytes());
            return out;
        }
    }
}

/// Which clock gave `reply` to `argv`; `None` for an answer the code gave. The texts are the ones
/// the server writes.
fn clock(argv: &[String], reply: &Reply) -> Option<Clock> {
    if reply.code != CANNOT_TELL {
        return None;
    }
    let said = reply.text();
    let content = argv.first().is_some_and(|v| v == "content");
    if DEADLINE_ANSWERS.contains(&said.as_str()) {
        Some(Clock::DeadlineCut)
    } else if said == r#"{"cannot_tell":"deadline"}"# {
        Some(Clock::DeadlineRefused)
    } else if content && guard_cut(&said).is_some() {
        guard_cut(&said)
    } else if (content || argv.first().is_some_and(|v| v == "contract-verdict"))
        && reply.out.starts_with("parked wf-")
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
        code: head["exit_code"].as_i64().unwrap_or(CANNOT_TELL),
        out: text("len")?,
        err: text("err_len")?,
        read_ended: head["read_ended"].as_bool().unwrap_or(false),
    })
}

/// What a write the deadline cut still owes the store once it has replied: the server writes the
/// row, the edge and the claim inputs after the reply when the deadline refuses them inline.
/// Closes and reopens are written after the reply whether or not a clock cut anything.
#[derive(Debug, PartialEq)]
enum Owed {
    Row(String),
    Blocker {
        id: String,
        on: String,
        held: bool,
    },
    Label {
        id: String,
        label: String,
        held: bool,
    },
    Parent {
        id: String,
        parent: String,
    },
}

/// Each value `flags` gives `long` or `short`, spaced or with `=`.
fn values<'a>(flags: &[&'a str], long: &str, short: &str) -> Vec<&'a str> {
    let spaced = flags
        .windows(2)
        .filter(|w| w[0] == long || w[0] == short)
        .map(|w| w[1]);
    let joined = flags
        .iter()
        .filter_map(|f| f.strip_prefix(long)?.strip_prefix('='));
    spaced.chain(joined).collect()
}

impl Owed {
    fn of(argv: &[String], out: &str) -> Vec<Owed> {
        let words: Vec<&str> = argv.iter().map(String::as_str).collect();
        let blocker = |id: &str, on: &str, held| Owed::Blocker {
            id: id.to_string(),
            on: on.to_string(),
            held,
        };
        let label = |id: &str, label: &str, held| Owed::Label {
            id: id.to_string(),
            label: label.to_string(),
            held,
        };
        match words.as_slice() {
            ["content", "create" | "create-form" | "q", flags @ ..] => {
                let rowless = values(flags, "--type", "-t")
                    .first()
                    .is_some_and(|t| !is_work_type(Some(t)))
                    || values(flags, "--status", "--status")
                        .first()
                        .is_some_and(|s| is_closed(Kind::Insight, s));
                created(out)
                    .filter(|_| !rowless)
                    .map(Owed::Row)
                    .into_iter()
                    .collect()
            }
            ["content", "dep", "add", id, on, flags @ ..] => {
                let blocks = values(flags, "--type", "-t")
                    .first()
                    .is_none_or(|t| *t == "blocks");
                vec![blocker(id, on, blocks)]
            }
            ["content", "dep", "remove", id, on] => vec![blocker(id, on, false)],
            ["content", "label", "add", id, l] => vec![label(id, l, true)],
            ["content", "label", "remove" | "rm", id, l] => vec![label(id, l, false)],
            ["content", "update", id, flags @ ..] => {
                let added = values(flags, "--add-label", "--add-label");
                let removed = values(flags, "--remove-label", "--remove-label");
                let parent = values(flags, "--parent", "--parent");
                (added.iter().map(|l| label(id, l, true)))
                    .chain(removed.iter().map(|l| label(id, l, false)))
                    .chain(parent.iter().map(|p| Owed::Parent {
                        id: id.to_string(),
                        parent: p.to_string(),
                    }))
                    .collect()
            }
            _ => Vec::new(),
        }
    }

    fn id(&self) -> &str {
        match self {
            Owed::Row(id)
            | Owed::Blocker { id, .. }
            | Owed::Label { id, .. }
            | Owed::Parent { id, .. } => id,
        }
    }

    /// Whether `shown`, what `show` answered of the item, holds it. An item with no record is
    /// owed nothing but its row.
    fn is_in(&self, shown: &Reply) -> bool {
        const NO_ROW: i64 = 1;
        if shown.code == NO_ROW {
            return !matches!(self, Owed::Row(_));
        }
        let Ok(record) = serde_json::from_str::<Value>(&shown.out) else {
            return false;
        };
        let claim = &record["bead"]["claim"];
        if shown.code != 0 || claim.is_null() {
            return false;
        }
        let listed = |key: &str, value: &str| {
            claim[key]
                .as_array()
                .is_some_and(|all| all.iter().any(|v| v == value))
        };
        match self {
            Owed::Row(_) => true,
            Owed::Blocker { on, held, .. } => listed("blocks", on) == *held,
            Owed::Label { label, held, .. } => listed("labels", label) == *held,
            Owed::Parent { parent, .. } => claim["parent"].as_str().unwrap_or("") == parent,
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

fn pause() {
    #[allow(
        clippy::disallowed_methods,
        reason = "test scaffolding: paces re-sends, decides no verdict"
    )]
    std::thread::sleep(PACE);
}

/// The code's answer to a read of the relay's own.
fn own(upstream: &Path, argv: &[&str], until: Instant) -> Result<Reply, String> {
    loop {
        let request = Request::own(argv);
        let left = until.saturating_duration_since(Instant::now());
        let reply = send(upstream, &request, left).map_err(|e| e.to_string());
        match &reply {
            Ok(r) if clock(&request.argv, r).is_none() => return reply,
            _ if Instant::now() >= until => {
                let last = reply.map(|r| r.text()).unwrap_or_else(|e| e);
                return Err(format!("`{}` was not answered: {last}", argv.join(" ")));
            }
            _ => pause(),
        }
    }
}

/// Waits until the store holds `owed`: each look is followed by a `watch` of the item's record,
/// which answers when the record next changes.
fn arrived(upstream: &Path, owed: &Owed, until: Instant) -> Result<(), String> {
    let record = format!("lifecycle/{}", owed.id());
    let mut from = 0;
    loop {
        let shown = own(upstream, &["show", owed.id()], until)?;
        if owed.is_in(&shown) {
            return Ok(());
        }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(format!("the store never held {owed:?}"));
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
        let seen = own(upstream, &watch, until)?;
        let Ok(v) = serde_json::from_str::<Value>(&seen.out) else {
            return Err(format!("`watch {record}` answered {}", seen.text()));
        };
        from = ["through", "progress_rev", "list_rev"]
            .iter()
            .find_map(|k| v[k].as_u64())
            .unwrap_or(from);
    }
}

/// The answer to `request` once the code gives one, with whatever a cut write owes the store.
/// `None` when the server dropped a call whose client has been written nothing: the client is
/// dropped too, and sends it again by its own rules. A client already kept waiting would read the
/// drop as a broken answer, so its request is sent again from here, under the same id.
fn answer(
    upstream: &Path,
    mut request: Request,
    cuts: &Cuts,
    cap: Duration,
    client: &AtomicU8,
) -> Option<Reply> {
    let began = Instant::now();
    let until = began + cap;
    let verb = request.verb();
    let gave_up = |last: &str| {
        Some(Reply {
            code: CANNOT_TELL,
            err: format!(
                "served store: waited {cap:?} for `{verb}` to be answered by the code; the last: {last}\n"
            ),
            ..Default::default()
        })
    };
    let mut cut = false;
    let mut last = "no answer".to_string();
    for n in 0.. {
        // The first send has the whole cap to be read, however short this one is.
        let left = if n == 0 {
            cap.max(CAP)
        } else {
            until.saturating_duration_since(Instant::now())
        };
        if left.is_zero() {
            break;
        }
        let reply = match send(upstream, &request, left) {
            Ok(reply) => reply,
            Err(e) if Instant::now() >= until => return gave_up(&format!("{e}, after {last}")),
            Err(e) => {
                if n == 0
                    && client
                        .compare_exchange(SILENT, DROPPED, Ordering::SeqCst, Ordering::SeqCst)
                        .is_ok()
                {
                    return None;
                }
                last = format!("{e}, after {last}");
                pause();
                continue;
            }
        };
        let Some(kind) = clock(&request.argv, &reply) else {
            if cut && reply.code == 0 {
                for owed in Owed::of(&request.argv, &reply.out) {
                    if let Err(why) = arrived(upstream, &owed, until) {
                        return gave_up(&why);
                    }
                }
            }
            return Some(reply);
        };
        cut |= kind == Clock::DeadlineCut;
        last = reply.text();
        cuts.tell(|seen| seen.push((verb.clone(), kind)));
        // A recorded filing is the client's to wait for, with `filing-await`.
        if kind == Clock::ContractRunning {
            return Some(reply);
        }
        // A guard refusal and a cut are re-run or awaited under the same id; a refused commit is
        // the recorded answer of its id.
        if kind == Clock::DeadlineRefused {
            request.renamed(n);
        }
        pause();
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
    let state = Arc::new(AtomicU8::new(SILENT));
    let (done, answered) = mpsc::channel();
    let seen = state.clone();
    std::thread::spawn(move || {
        done.send(answer(&upstream, request, &cuts, cap, &seen).map(|r| frame(&r)))
    });
    loop {
        match answered.recv_timeout(BEAT) {
            Ok(Some(frame)) => return drop((&client).write_all(&frame)),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let was =
                    state.compare_exchange(SILENT, BEATEN, Ordering::SeqCst, Ordering::SeqCst);
                if was != Err(DROPPED) && (&client).write_all(b" ").is_err() {
                    return;
                }
            }
            Ok(None) | Err(mpsc::RecvTimeoutError::Disconnected) => return,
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

/// Moves the server bound on `socket` behind a relay that takes its place there.
pub fn interpose(socket: &Path, cuts: Cuts) {
    let upstream = socket.with_extension("served");
    std::fs::rename(socket, &upstream).expect("the server's socket");
    front(socket, upstream, cuts, CAP);
}
