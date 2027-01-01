//! The lifecycle service's address for one session: it carries only the requests that session
//! may make, as its own persona on its own item, and answers nothing once it is dropped.
//!
//! A request is forwarded byte for byte and its answer is relayed byte for byte, so a body,
//! `caller`, `task` and `request_id` arrive as sent and a replay under one `request_id` is the
//! same request to the service.

use crate::lc_call::{queued_id, DEADLINE, RECORD_WAIT, REFUSED};
use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// The service's bound on one request's body.
const MAX_BODY: u64 = 16 << 20;
const CANNOT_TELL: i32 = 2;

pub const BOUND_VERBS: &[&str] = &[
    "show",
    "note",
    "submit",
    "done",
    "blocked",
    "file-followup",
    "split",
    "superseded-by",
    "stack-on",
    "ack",
    "logs",
    "cite-check",
    "sheet",
    "issue",
];

pub const LANE_VERBS: &[&str] = &[
    "ask",
    "read",
    "list",
    "search",
    "open-items",
    "note-on",
    "file",
    "sop",
    "mender",
    "skuld-file",
    "skuld-amend",
    "skuld-redraft",
    "skuld-decline",
    "skuld-held",
];

const UNIT_RED_ON_BASE: &str = "--unit-red-on-base";
const TARGET_EXIT_FLAGS: &[&str] = &["--follow-on", "--escalation"];

/// What a session is: the item it holds, the persona it runs as, and how an item id is told.
pub struct Binding {
    pub item: String,
    pub persona: String,
    pub is_item_id: Box<dyn Fn(&str) -> bool + Send + Sync>,
}

pub struct SessionDoor {
    path: PathBuf,
    shut: Arc<AtomicBool>,
    accepting: Option<std::thread::JoinHandle<()>>,
}

/// The ask a `work submit` is: the attempt that holds it and its identity there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskIdentity {
    pub attempt: String,
    pub ask: String,
}

/// What a step before a `work submit` decided.
pub enum SubmitStep {
    /// Relay the submit, as the ask `ask` names when it is one.
    Relay(Option<AskIdentity>),
    /// The submit is recorded and not applied: the session reads exit 3 with this text.
    Recorded(String),
    /// The submit is refused and nothing was recorded or applied.
    Refused(String),
}

/// Runs, with the request's argv, before a `work submit` is relayed.
pub type BeforeSubmit = Box<dyn Fn(&[String]) -> SubmitStep + Send + Sync>;

/// The one argument of the `work checks` with which a box asks what the host's landing ref is at.
pub const LANDING_ASK: &str = "--landing-ref";

/// The host's landing ref, as its answer to [`LANDING_ASK`] says it.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Landing {
    /// The ref as the session knows it, and its full name.
    pub name: String,
    pub full: String,
    /// The commit the host has it at.
    pub now: String,
    /// Every commit the box has been told it was at, the one it started with first.
    pub given: Vec<String>,
}

/// What the door answers itself: exit status, stdout, stderr.
pub struct DoorAnswer {
    pub code: i32,
    pub out: String,
    pub err: String,
}

/// Answers `work checks`, `work review` and `work test`, given the verb and the arguments after it. The service
/// never sees the request.
pub type AnswerHere = Box<dyn Fn(&str, &[String]) -> DoorAnswer + Send + Sync>;

const ANSWERED_HERE: [&str; 3] = ["checks", "review", "test"];
const ASK_FLAGS: [&str; 2] = ["--ask-attempt", "--ask-id"];

struct Shared {
    binding: Binding,
    before_submit: Option<BeforeSubmit>,
    checks: Option<AnswerHere>,
    upstream: PathBuf,
    shut: Arc<AtomicBool>,
    made: Mutex<BTreeSet<String>>,
    /// Where the session's calls and what the store answered them are kept for `edda`.
    asks: Option<PathBuf>,
}

impl SessionDoor {
    /// Listens on `path` (owner only), relaying admitted requests to the service at `upstream`.
    pub fn open(path: &Path, upstream: &Path, binding: Binding) -> Result<SessionDoor, String> {
        Self::open_with(path, upstream, binding, None, None)
    }

    /// [`open`](Self::open), with a step that must succeed before a `work submit` is relayed and
    /// what answers `work checks`.
    pub fn open_with(
        path: &Path,
        upstream: &Path,
        binding: Binding,
        before_submit: Option<BeforeSubmit>,
        checks: Option<AnswerHere>,
    ) -> Result<SessionDoor, String> {
        Self::open_asking(path, upstream, binding, before_submit, checks, None)
    }

    /// [`open_with`](Self::open_with), naming each write the session makes to the store and
    /// keeping what it was answered in `asks`.
    pub fn open_asking(
        path: &Path,
        upstream: &Path,
        binding: Binding,
        before_submit: Option<BeforeSubmit>,
        checks: Option<AnswerHere>,
        asks: Option<PathBuf>,
    ) -> Result<SessionDoor, String> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|e| format!("the session door cannot make {}: {e}", dir.display()))?;
        }
        let _ = std::fs::remove_file(path);
        let listener = UnixListener::bind(path)
            .map_err(|e| format!("the session door cannot listen on {}: {e}", path.display()))?;
        std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o600))
            .map_err(|e| {
                format!(
                    "the session door {} cannot be made private: {e}",
                    path.display()
                )
            })?;
        let shut = Arc::new(AtomicBool::new(false));
        let shared = Arc::new(Shared {
            binding,
            before_submit,
            checks,
            upstream: upstream.to_path_buf(),
            shut: Arc::clone(&shut),
            made: Mutex::new(BTreeSet::new()),
            asks,
        });
        let accepting = std::thread::spawn(move || {
            for stream in listener.incoming() {
                if shared.shut.load(Ordering::SeqCst) {
                    return;
                }
                let Ok(stream) = stream else { continue };
                let shared = Arc::clone(&shared);
                std::thread::spawn(move || relay(&shared, stream));
            }
        });
        Ok(SessionDoor {
            path: path.to_path_buf(),
            shut,
            accepting: Some(accepting),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for SessionDoor {
    fn drop(&mut self) {
        self.shut.store(true, Ordering::SeqCst);
        let woke = wake(&self.path);
        if let Some(t) = self.accepting.take().filter(|_| woke) {
            let _ = t.join();
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

fn wake(path: &Path) -> bool {
    UnixStream::connect(path).is_ok_and(|s| s.set_read_timeout(Some(DEADLINE)).is_ok())
}

struct Request {
    line: String,
    argv: Vec<String>,
    body: Vec<u8>,
}

enum Unreadable {
    Silent,
    Bad(String),
}

fn read_request(client: &UnixStream) -> Result<Request, Unreadable> {
    let mut reader = BufReader::new(client.take(MAX_BODY + 1));
    let mut line = String::new();
    if reader.read_line(&mut line).unwrap_or(0) == 0 {
        return Err(Unreadable::Silent);
    }
    let bad = |why: String| Unreadable::Bad(format!("bad request: {why}"));
    let head: serde_json::Value =
        serde_json::from_str(line.trim()).map_err(|e| bad(e.to_string()))?;
    let (argv, len) = match &head {
        serde_json::Value::Array(_) => (head.clone(), None),
        serde_json::Value::Object(o) => {
            let len = match o.get("len") {
                None => None,
                Some(l) => Some(l.as_u64().ok_or_else(|| bad("len is a number".into()))?),
            };
            (o.get("argv").cloned().unwrap_or_default(), len)
        }
        _ => {
            return Err(bad(
                "a request is an argv array or an {argv, len} object".into()
            ))
        }
    };
    let argv: Vec<String> = serde_json::from_value(argv).map_err(|e| bad(e.to_string()))?;
    let mut body = Vec::new();
    if let Some(n) = len {
        if n > MAX_BODY {
            return Err(bad(format!(
                "a {n}-byte body is over the {MAX_BODY}-byte bound"
            )));
        }
        body = vec![0u8; n as usize];
        reader
            .read_exact(&mut body)
            .map_err(|e| bad(format!("the {n}-byte body: {e}")))?;
    }
    Ok(Request { line, argv, body })
}

fn relay(shared: &Shared, client: UnixStream) {
    let _ = client.set_read_timeout(Some(DEADLINE));
    let _ = client.set_write_timeout(Some(DEADLINE));
    let request = match read_request(&client) {
        Ok(r) => r,
        Err(Unreadable::Silent) => return,
        Err(Unreadable::Bad(why)) => return reply(&client, CANNOT_TELL, &why),
    };
    if let Err(why) = judge(shared, &request.argv) {
        return reply(&client, REFUSED, &refusal(&shared.binding, &why));
    }
    if shared.shut.load(Ordering::SeqCst) {
        return;
    }
    let mut request = request;
    if let (Some(answer), [work, _, verb, args @ ..]) = (&shared.checks, request.argv.as_slice()) {
        if work == "work" && ANSWERED_HERE.contains(&verb.as_str()) {
            let a = answer(verb, args);
            let head = serde_json::json!({
                "exit_code": a.code, "len": a.out.len(), "err_len": a.err.len()
            });
            let _ = (&client).write_all(format!("{head}\n{}{}", a.out, a.err).as_bytes());
            return;
        }
    }
    if let (Some(step), [work, _, verb, ..]) = (&shared.before_submit, request.argv.as_slice()) {
        if work == "work" && verb == "submit" {
            match step(&request.argv) {
                SubmitStep::Relay(None) => {}
                SubmitStep::Relay(Some(ask)) => match with_ask(&request, &ask) {
                    Ok(asked) => request = asked,
                    Err(why) => return reply(&client, CANNOT_TELL, &why),
                },
                SubmitStep::Recorded(why) => return reply(&client, REFUSED, &why),
                SubmitStep::Refused(why) => {
                    return reply(&client, REFUSED, &refusal(&shared.binding, &why))
                }
            }
        }
    }
    let call = asked(shared, &mut request);
    let Ok(mut service) = UnixStream::connect(&shared.upstream) else {
        return;
    };
    let _ = service.set_write_timeout(Some(DEADLINE));
    let _ = service.set_read_timeout(Some(RECORD_WAIT));
    let sent = service
        .write_all(request.line.as_bytes())
        .and_then(|()| service.write_all(&request.body));
    if sent.is_err() {
        return;
    }
    let mut answer = Vec::new();
    if service.read_to_end(&mut answer).is_err() || answer.is_empty() {
        if let Some(call) = call {
            call.keep(None);
        }
        return;
    }
    if let Some(call) = call {
        call.keep(Some(&answer));
    }
    if request.argv.first().map(String::as_str) == Some("work") {
        if let Some(id) = queued_in(&answer) {
            shared
                .made
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(id);
        }
    }
    let _ = (&client).write_all(&answer);
}

/// Verbs that only read: a call of one is not a thing the store was asked to change.
const READ_VERBS: &[&str] = &[
    "show",
    "logs",
    "read",
    "list",
    "search",
    "open-items",
    "cite-check",
];

/// A write the session sent, named by the id it was sent under.
struct Call<'a> {
    shared: &'a Shared,
    id: String,
    verb: String,
    at_ms: u64,
    /// The session's own start, which these calls follow from.
    session: Option<String>,
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// Names `request` to the store as the call it is, when it is a write under a request id.
fn asked<'a>(shared: &'a Shared, request: &mut Request) -> Option<Call<'a>> {
    shared.asks.as_ref()?;
    let [work, _, verb, ..] = request.argv.as_slice() else {
        return None;
    };
    if work != "work" || READ_VERBS.contains(&verb.as_str()) {
        return None;
    }
    let head: serde_json::Value = serde_json::from_str(request.line.trim()).ok()?;
    let id = format!("work:{}", head["request_id"].as_str()?);
    request.line = format!(
        "{}\n",
        crate::lc_call::with_because(request.line.trim().into(), &id)
    );
    Some(Call {
        shared,
        id,
        verb: verb.clone(),
        at_ms: now_ms(),
        session: crate::askers::started_by_run(),
    })
}

impl Call<'_> {
    /// Keeps that the call was made, and, from the reply `answer` when there was one, what the
    /// store made of it. A service that keeps no asker answers with no numbers, and nothing
    /// is kept of the answer.
    fn keep(&self, answer: Option<&[u8]>) {
        let Some(file) = &self.shared.asks else {
            return;
        };
        let b = &self.shared.binding;
        let head = answer
            .and_then(|a| a.split(|c| *c == b'\n').next())
            .and_then(|l| serde_json::from_slice::<serde_json::Value>(l).ok());
        let made = head.as_ref().and_then(crate::lc_call::made_of);
        if answer.is_some() && made.is_none() {
            return;
        }
        let line = |kind: &str, at: u64| {
            serde_json::json!({
                "id": self.id, "kind": kind, "at": at, "who": b.persona, "item": b.item,
                "verb": self.verb, "because": self.session,
            })
        };
        crate::askers::append(file, &line("asked", self.at_ms));
        if let (Some(head), Some((revs, seen))) = (&head, made) {
            let mut answered = line("answered", now_ms());
            answered["code"] = head["exit_code"].clone();
            answered["revs"] = revs.into();
            answered["seen"] = seen.into();
            crate::askers::append(file, &answered);
        }
    }
}

/// The request with the ask's identity added to its argv, after the verb.
fn with_ask(request: &Request, ask: &AskIdentity) -> Result<Request, String> {
    let mut argv = request.argv.clone();
    let at = 3.min(argv.len());
    let added = [
        ASK_FLAGS[0].to_string(),
        ask.attempt.clone(),
        ASK_FLAGS[1].to_string(),
        ask.ask.clone(),
    ];
    argv.splice(at..at, added);
    let mut head: serde_json::Value =
        serde_json::from_str(request.line.trim()).map_err(|e| format!("bad request: {e}"))?;
    match &mut head {
        serde_json::Value::Array(_) => head = serde_json::json!(argv),
        serde_json::Value::Object(o) => {
            o.insert("argv".into(), serde_json::json!(argv));
        }
        _ => return Err("bad request: a request is an argv array or an object".into()),
    }
    Ok(Request {
        line: format!("{head}\n"),
        argv,
        body: request.body.clone(),
    })
}

fn queued_in(answer: &[u8]) -> Option<String> {
    let nl = answer.iter().position(|b| *b == b'\n')?;
    let head: serde_json::Value = serde_json::from_slice(&answer[..nl]).ok()?;
    if head["exit_code"].as_i64()? != 0 {
        return None;
    }
    let len = head["len"].as_u64()? as usize;
    let out = std::str::from_utf8(answer.get(nl + 1..nl + 1 + len)?).ok()?;
    queued_id(out).map(str::to_string)
}

fn reply(client: &UnixStream, code: i32, text: &str) {
    let head = serde_json::json!({"exit_code": code, "len": text.len()});
    let _ = (&*client).write_all(format!("{head}\n{text}").as_bytes());
}

fn refusal(b: &Binding, why: &str) -> String {
    format!(
        "refused: {why}. This session holds {item} as {persona}: it may run `work` verbs on {item} as {persona}, and read a request it made with `work-request show <id>`; nothing was applied.",
        item = b.item,
        persona = b.persona
    )
}

/// Why `argv` is not a request this session may make, or `Ok`.
fn judge(shared: &Shared, argv: &[String]) -> Result<(), String> {
    let b = &shared.binding;
    match argv.first().map(String::as_str) {
        Some("work-request") => match argv {
            [_, show, id] if show == "show" => {
                let made = shared.made.lock().unwrap_or_else(|e| e.into_inner());
                if made.contains(id) {
                    Ok(())
                } else {
                    Err(format!("request {id} was not made by this session"))
                }
            }
            _ => Err("only `work-request show <id>` is open to a session".into()),
        },
        Some("work") => match &argv[1..] {
            [slot, verb, ..]
                if shared.checks.is_some() && ANSWERED_HERE.contains(&verb.as_str()) =>
            {
                if slot.eq_ignore_ascii_case(&b.item) {
                    Ok(())
                } else {
                    Err(format!(
                        "`work {verb}` names {slot}, which is not this session's item"
                    ))
                }
            }
            rest => judge_work(b, rest),
        },
        other => Err(format!(
            "{} is not a `work` request",
            other.map_or("an empty request".to_string(), |v| format!("`{v}`"))
        )),
    }
}

fn judge_work(b: &Binding, rest: &[String]) -> Result<(), String> {
    let [slot, verb, args @ ..] = rest else {
        return Err("a `work` request names an item and a verb".into());
    };
    let bound = BOUND_VERBS.contains(&verb.as_str());
    if !bound && !LANE_VERBS.contains(&verb.as_str()) {
        return Err(format!("`work {verb}` is not a `work` verb"));
    }
    let own = slot.eq_ignore_ascii_case(&b.item);
    if !own && !(slot == "-" && !bound) {
        return Err(format!(
            "`work {verb}` names {slot}, which is not this session's item"
        ));
    }
    if args.iter().any(|a| ASK_FLAGS.contains(&a.as_str())) {
        return Err("a submit's ask identity is the door's to add, never the session's".into());
    }
    for (i, a) in args.iter().enumerate() {
        let flag_for =
            |flag: &str| a == flag && args.get(i + 1).map(String::as_str) != Some(&b.persona);
        let session_note = verb == "note"
            && a == "--writer"
            && args.get(i + 1).map(String::as_str) != Some("session");
        if session_note {
            return Err("`--writer` names a writer other than this session".to_string());
        }
        if flag_for("--actor") {
            return Err(format!(
                "`--actor` names a persona other than {}",
                b.persona
            ));
        }
        if matches!(verb.as_str(), "file-followup" | "split") && flag_for("--for") {
            return Err(format!("`--for` names a persona other than {}", b.persona));
        }
    }
    if bound && verb != "sheet" {
        if let Some(other) = foreign_item(b, verb, args) {
            return Err(format!(
                "`work {verb}` names {other}, which is not this session's item"
            ));
        }
    }
    Ok(())
}

/// The first argument of a bound verb naming an item other than the session's, outside the
/// trailing `--stdin <text> --actor <persona>` the client appends and the places a verb names a
/// second item by design.
fn foreign_item<'a>(b: &Binding, verb: &str, args: &'a [String]) -> Option<&'a str> {
    let mut args = args;
    if let [rest @ .., flag, _] = args {
        if flag == "--actor" {
            args = rest;
        }
    }
    if let [rest @ .., flag, _] = args {
        if flag == "--stdin" {
            args = rest;
        }
    }
    args.iter().enumerate().find_map(|(i, a)| {
        let prev = i.checked_sub(1).map(|p| args[p].as_str());
        let by_design = (i == 0 && matches!(verb, "superseded-by" | "stack-on"))
            || (verb == "submit" && prev == Some(UNIT_RED_ON_BASE))
            || (verb == "file-followup" && prev == Some("--blocks"))
            || (matches!(verb, "submit" | "done")
                && prev.is_some_and(|p| TARGET_EXIT_FLAGS.contains(&p)));
        (!by_design && (b.is_item_id)(a) && !a.eq_ignore_ascii_case(&b.item)).then_some(a.as_str())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    struct Rig {
        door: Option<SessionDoor>,
        _dir: testkit::TempDir,
        path: PathBuf,
        seen: mpsc::Receiver<Vec<u8>>,
    }

    fn answered(stdout: &str, stderr: &str) -> Vec<u8> {
        let head = serde_json::json!({
            "exit_code": 0, "len": stdout.len(), "err_len": stderr.len(), "read_ended": true
        });
        format!("{head}\n{stdout}{stderr}").into_bytes()
    }

    /// A service that keeps what each request sent, byte for byte, and answers `answer` to a
    /// `work` request and a bare `queued wr-7` receipt when asked to `file`.
    fn rig(answer: Vec<u8>) -> Rig {
        rig_before(answer, None)
    }

    fn rig_before(answer: Vec<u8>, before: Option<BeforeSubmit>) -> Rig {
        rig_asking(answer, before, false)
    }

    fn rig_asking(answer: Vec<u8>, before: Option<BeforeSubmit>, asking: bool) -> Rig {
        let dir = testkit::TempDir::new("session-door");
        let upstream = dir.join("lc.sock");
        let service = UnixListener::bind(&upstream).unwrap();
        let (tx, seen) = mpsc::channel();
        std::thread::spawn(move || {
            for stream in service.incoming() {
                let mut stream = stream.unwrap();
                let mut got = Vec::new();
                let mut line = Vec::new();
                let mut reader = BufReader::new(&mut stream);
                reader.read_until(b'\n', &mut line).unwrap();
                got.extend_from_slice(&line);
                let head: serde_json::Value = serde_json::from_slice(&line).unwrap();
                if let Some(n) = head.get("len").and_then(serde_json::Value::as_u64) {
                    let mut body = vec![0u8; n as usize];
                    reader.read_exact(&mut body).unwrap();
                    got.extend_from_slice(&body);
                }
                let reply = if line.windows(4).any(|w| w == b"file") {
                    answered("queued wr-7", "")
                } else {
                    answer.clone()
                };
                tx.send(got).unwrap();
                stream.write_all(&reply).unwrap();
            }
        });
        let path = dir.join("door.sock");
        let door = SessionDoor::open_asking(
            &path,
            &upstream,
            Binding {
                item: "sp-a".into(),
                persona: "builder".into(),
                is_item_id: Box::new(|s| s.starts_with("sp-")),
            },
            before,
            None,
            asking.then(|| dir.join("sp-a.asks")),
        )
        .unwrap();
        Rig {
            _dir: dir,
            door: Some(door),
            path,
            seen,
        }
    }

    fn send(path: &Path, request: &[u8]) -> Vec<u8> {
        let mut s = UnixStream::connect(path).unwrap();
        s.write_all(request).unwrap();
        let mut out = Vec::new();
        s.read_to_end(&mut out).unwrap();
        out
    }

    fn argv_line(argv: &[&str]) -> Vec<u8> {
        format!("{}\n", serde_json::json!(argv)).into_bytes()
    }

    fn refused(answer: &[u8]) -> String {
        let text = String::from_utf8_lossy(answer).into_owned();
        assert!(text.starts_with("{\"exit_code\":3,"), "{text}");
        text
    }

    fn made(revs: &[u64], seen: u64) -> Vec<u8> {
        let head = serde_json::json!({"exit_code": 0, "len": 2, "revs": revs, "seen": seen});
        format!("{head}\nok").into_bytes()
    }

    fn asks_of(rig: &Rig) -> Vec<serde_json::Value> {
        std::fs::read_to_string(rig._dir.join("sp-a.asks"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn write(id: &str, verb: &str) -> Vec<u8> {
        let head = serde_json::json!({
            "argv": ["work", "sp-a", verb, "--actor", "builder"], "request_id": id,
        });
        format!("{head}\n").into_bytes()
    }

    #[test_id(t9m4ghz)]
    #[test]
    fn a_write_crosses_the_door_named_by_its_request_id_and_the_door_keeps_what_it_was_answered() {
        let rig = rig_asking(made(&[7, 8], 8), None, true);
        send(&rig.path, &write("c1", "submit"));
        let sent: serde_json::Value = serde_json::from_slice(&rig.seen.recv().unwrap()).unwrap();
        assert_eq!(sent["because"], "work:c1");
        assert_eq!(sent["request_id"], "c1");
        let kept = asks_of(&rig);
        assert_eq!(
            kept.iter()
                .map(|k| k["kind"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["asked", "answered"]
        );
        assert_eq!(
            (kept[0]["id"].as_str(), kept[0]["verb"].as_str()),
            (Some("work:c1"), Some("submit"))
        );
        assert_eq!(kept[1]["revs"], serde_json::json!([7, 8]));
        assert_eq!(
            (kept[1]["seen"].as_u64(), kept[1]["who"].as_str()),
            (Some(8), Some("builder"))
        );
    }

    #[test_id(tj3c8kd)]
    #[test]
    fn a_read_is_not_named_and_a_service_that_names_no_numbers_leaves_nothing_kept() {
        let rig = rig_asking(made(&[], 0), None, true);
        send(&rig.path, &write("r1", "show"));
        let sent: serde_json::Value = serde_json::from_slice(&rig.seen.recv().unwrap()).unwrap();
        assert!(sent.get("because").is_none(), "{sent}");
        assert!(asks_of(&rig).is_empty());
        let off = rig_asking(answered("ok", ""), None, true);
        send(&off.path, &write("c2", "done"));
        let sent: serde_json::Value = serde_json::from_slice(&off.seen.recv().unwrap()).unwrap();
        assert_eq!(
            sent["because"], "work:c2",
            "the call is still relayed, named"
        );
        assert!(
            asks_of(&off).is_empty(),
            "nothing was told back, so nothing is kept"
        );
    }

    #[test_id(tf7y1nb)]
    #[test]
    fn a_refused_write_is_kept_as_refused_with_no_numbers_and_a_lost_reply_as_an_ask_alone() {
        let refused = {
            let head = serde_json::json!({"exit_code": 3, "len": 1, "revs": [], "seen": 40});
            format!("{head}\nx").into_bytes()
        };
        let rig = rig_asking(refused, None, true);
        send(&rig.path, &write("c3", "done"));
        let kept = asks_of(&rig);
        assert_eq!(kept[1]["code"], 3);
        assert_eq!(kept[1]["revs"], serde_json::json!([]));
        let lost = rig_asking(Vec::new(), None, true);
        send(&lost.path, &write("c4", "done"));
        let kept = asks_of(&lost);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0]["kind"], "asked");
    }

    #[test_id(tuoaw57)]
    #[test]
    fn a_plain_argv_request_and_its_answer_cross_the_door_byte_for_byte() {
        let answer = answered("out\n", "err\n");
        let rig = rig(answer.clone());
        let request = argv_line(&["work", "sp-a", "show"]);
        assert_eq!(send(&rig.path, &request), answer);
        assert_eq!(rig.seen.recv().unwrap(), request);
    }

    #[test_id(taj52lf)]
    #[test]
    fn an_object_head_with_a_body_caller_task_and_request_id_crosses_the_door_unchanged() {
        let answer = answered("noted", "");
        let rig = rig(answer.clone());
        let body = "a body\nof two lines";
        let head = serde_json::json!({
            "argv": ["work", "sp-a", "note", "-", "--stdin", "x", "--actor", "builder"],
            "len": body.len(),
            "caller": {"SPIRA_RUNE": "builder"},
            "task": "a-task",
            "request_id": "req-1",
        });
        let request = format!("{head}\n{body}").into_bytes();
        assert_eq!(send(&rig.path, &request), answer);
        assert_eq!(rig.seen.recv().unwrap(), request);
        assert_eq!(
            send(&rig.path, &request),
            answer,
            "a replay is the same request"
        );
        assert_eq!(rig.seen.recv().unwrap(), request);
    }

    #[test_id(t8e3u6f)]
    #[test]
    fn a_note_on_another_item_is_refused_with_exit_3_and_never_reaches_the_service() {
        let rig = rig(answered("", ""));
        let said = refused(&send(
            &rig.path,
            &argv_line(&["work", "sp-b", "note", "hi"]),
        ));
        assert!(
            said.contains("sp-b") && said.contains("sp-a") && said.contains("builder"),
            "{said}"
        );
        let own = argv_line(&["work", "sp-a", "show"]);
        send(&rig.path, &own);
        assert_eq!(
            rig.seen.recv().unwrap(),
            own,
            "the refused request sent nothing before it"
        );
    }

    #[test_id(t82i70i)]
    #[test]
    fn a_session_note_names_no_writer_but_the_session() {
        let rig = rig(answered("", ""));
        let said = refused(&send(
            &rig.path,
            &argv_line(&["work", "sp-a", "note", "hi", "--writer", "dwarf"]),
        ));
        assert!(said.contains("--writer"), "{said}");
        let own = argv_line(&["work", "sp-a", "note", "hi", "--writer", "session"]);
        send(&rig.path, &own);
        assert_eq!(rig.seen.recv().unwrap(), own);
    }

    #[test_id(tuallqk)]
    #[test]
    fn another_persona_and_a_verb_that_is_not_work_are_refused() {
        let rig = rig(answered("", ""));
        for argv in [
            &["work", "sp-a", "done", "--actor", "steward"][..],
            &[
                "work",
                "sp-a",
                "file-followup",
                "t",
                "--for",
                "steward",
                "--actor",
                "builder",
            ],
            &["event", "sp-a", "drop"],
            &["content", "list"],
            &["work-request", "show", "wr-1"],
            &["work", "-", "show"],
            &["work", "sp-a", "unheard-of"],
        ] {
            refused(&send(&rig.path, &argv_line(argv)));
        }
        let own = argv_line(&["work", "sp-a", "show"]);
        send(&rig.path, &own);
        assert_eq!(
            rig.seen.recv().unwrap(),
            own,
            "no refused request reached the service"
        );
    }

    #[test_id(tyj0ada)]
    #[test]
    fn a_second_item_named_by_design_is_carried_and_one_named_elsewhere_is_not() {
        let rig = rig(answered("", ""));
        for argv in [
            &[
                "work",
                "sp-a",
                "superseded-by",
                "sp-b",
                "--actor",
                "builder",
            ][..],
            &[
                "work",
                "sp-a",
                "done",
                "--follow-on",
                "sp-b",
                "--actor",
                "builder",
            ],
            &[
                "work", "sp-a", "note", "-", "--stdin", "see sp-b", "--actor", "builder",
            ],
            &["work", "-", "list", "--ids", "sp-b", "--actor", "builder"],
            &[
                "work", "sp-a", "note-on", "sp-b", "hi", "--actor", "builder",
            ],
        ] {
            let request = argv_line(argv);
            send(&rig.path, &request);
            assert_eq!(rig.seen.recv().unwrap(), request);
        }
        refused(&send(
            &rig.path,
            &argv_line(&["work", "sp-a", "note", "sp-b"]),
        ));
    }

    #[test_id(toi9q08)]
    #[test]
    fn a_recorded_request_is_read_only_by_the_session_that_made_it() {
        let rig = rig(answered("shown", ""));
        let made = argv_line(&["work", "sp-a", "file-followup", "t"]);
        assert!(String::from_utf8_lossy(&send(&rig.path, &made)).contains("queued wr-7"));
        rig.seen.recv().unwrap();
        let mine = argv_line(&["work-request", "show", "wr-7"]);
        send(&rig.path, &mine);
        assert_eq!(rig.seen.recv().unwrap(), mine);
        refused(&send(
            &rig.path,
            &argv_line(&["work-request", "show", "wr-8"]),
        ));
    }

    #[test_id(txa2xgp)]
    #[test]
    fn a_request_that_arrives_as_the_door_closes_is_not_applied() {
        let mut rig = rig(answered("", ""));
        let mut early = UnixStream::connect(&rig.path).unwrap();
        drop(rig.door.take());
        let _ = early.write_all(&argv_line(&["work", "sp-a", "show"]));
        let mut said = Vec::new();
        let _ = early.read_to_end(&mut said);
        assert!(said.is_empty(), "{said:?}");
        assert!(rig.seen.try_recv().is_err());
    }

    fn submit() -> Vec<u8> {
        argv_line(&[
            "work", "sp-a", "submit", "--tip", "abc", "--actor", "builder",
        ])
    }

    #[test_id(t1niswm)]
    #[test]
    fn a_submit_that_is_an_ask_is_relayed_with_the_ask_identity_after_its_verb() {
        let ask = AskIdentity {
            attempt: "at-1".into(),
            ask: "ask-1".into(),
        };
        let rig = rig_before(
            answered("queued wr-7", ""),
            Some(Box::new(move |_| SubmitStep::Relay(Some(ask.clone())))),
        );
        send(&rig.path, &submit());
        let seen = String::from_utf8(rig.seen.recv().unwrap()).unwrap();
        let argv: Vec<String> = serde_json::from_str(seen.trim()).unwrap();
        assert_eq!(
            argv,
            [
                "work",
                "sp-a",
                "submit",
                "--ask-attempt",
                "at-1",
                "--ask-id",
                "ask-1",
                "--tip",
                "abc",
                "--actor",
                "builder"
            ]
        );
    }

    #[test_id(tcxexm9)]
    #[test]
    fn a_submit_recorded_and_not_applied_reaches_the_session_as_exit_3_and_never_the_service() {
        let rig = rig_before(
            answered("", ""),
            Some(Box::new(|_| {
                SubmitStep::Recorded("recorded, not applied".into())
            })),
        );
        let said = refused(&send(&rig.path, &submit()));
        assert!(said.ends_with("recorded, not applied"), "{said}");
        let own = argv_line(&["work", "sp-a", "show"]);
        send(&rig.path, &own);
        assert_eq!(rig.seen.recv().unwrap(), own, "the submit sent nothing");
    }

    #[test_id(tut07sy)]
    #[test]
    fn a_session_never_names_an_ask_identity_itself() {
        let rig = rig_before(
            answered("", ""),
            Some(Box::new(|_| SubmitStep::Relay(None))),
        );
        refused(&send(
            &rig.path,
            &argv_line(&[
                "work",
                "sp-a",
                "submit",
                "--ask-id",
                "ask-9",
                "--ask-attempt",
                "at-9",
                "--actor",
                "builder",
            ]),
        ));
    }

    #[test_id(te68rxy)]
    #[test]
    fn a_door_that_has_closed_answers_nothing_and_applies_nothing() {
        let mut rig = rig(answered("", ""));
        drop(rig.door.take());
        assert!(UnixStream::connect(&rig.path).is_err());
        assert!(rig.seen.try_recv().is_err());
    }

    #[test_id(tk4zp6r)]
    #[test]
    fn work_checks_and_review_are_answered_by_the_door_for_its_own_item_alone_and_never_relayed() {
        let dir = testkit::TempDir::new("door-checks");
        let path = dir.join("door.sock");
        let _door = SessionDoor::open_with(
            &path,
            &dir.join("no-service.sock"),
            Binding {
                item: "sp-x".into(),
                persona: "builder".into(),
                is_item_id: Box::new(|s| s.starts_with("sp-")),
            },
            None,
            Some(Box::new(|verb, args| DoorAnswer {
                code: 3,
                out: format!("ran {verb} {args:?}"),
                err: "failed: a".into(),
            })),
        )
        .unwrap();
        let ask = |item: &str, verb: &str| {
            let argv = ["work", item, verb, "--uncommitted", "f"].map(String::from);
            let stream = crate::lc_call::connect_within(&path, DEADLINE).unwrap();
            crate::lc_call::exchange_once(stream, &argv, None).unwrap()
        };
        for verb in ["checks", "review", "test"] {
            let own = ask("sp-x", verb);
            assert_eq!(
                (own.code, own.out, own.err.as_str()),
                (
                    3,
                    format!("ran {verb} [\"--uncommitted\", \"f\"]"),
                    "failed: a"
                )
            );
        }
        let other = ask("sp-y", "checks");
        assert_eq!(other.code, REFUSED);
        assert!(
            other.out.contains("not this session's item"),
            "{}",
            other.out
        );
    }
}
