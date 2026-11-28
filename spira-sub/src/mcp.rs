//! `spira-sub channel`: a stdio MCP server, one JSON-RPC 2.0 message a line, that pushes each
//! delivery into the Concierge session and acks it once the transcript holds its row.

use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex, MutexGuard};

use serde_json::{json, Value};
use spira_pub::link::sleep_until_readable;

use crate::client::{self, Acker, Receiving};
use crate::protocol::Delivery;
use crate::transcript::{self, Watching};

/// The newest revision answered. A server on 2026-07-28 or later is silently not registered as
/// a channel.
pub const LEGACY: &str = "2025-11-25";
const KNOWN: [&str; 4] = ["2024-11-05", "2025-03-26", "2025-06-18", LEGACY];

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;

/// The client's offered revision when it is one this server knows, otherwise [`LEGACY`].
pub fn revision(offered: Option<&str>) -> &'static str {
    KNOWN.into_iter().find(|known| Some(*known) == offered).unwrap_or(LEGACY)
}

/// What one line of the client's calls for.
#[derive(Debug, Default, PartialEq)]
pub struct Answer {
    pub reply: Option<Value>,
    /// The client is ready to be sent notifications.
    pub ready: bool,
}

/// `declares_channel` is false outside the Concierge, where nothing may be pushed.
pub fn answer(line: &str, declares_channel: bool) -> Answer {
    let replying = |reply: Value| Answer { reply: Some(reply), ready: false };
    let error = |id: Value, code: i64, why: &str| replying(json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": why}}));
    let Ok(message) = serde_json::from_str::<Value>(line) else { return error(Value::Null, PARSE_ERROR, "parse error") };
    if !message.is_object() {
        return error(Value::Null, INVALID_REQUEST, "not a request object");
    }
    // A response has no method and a notification no id: neither is owed anything.
    let Some(method) = message.get("method").and_then(Value::as_str) else { return Answer::default() };
    let Some(id) = message.get("id") else {
        return Answer { reply: None, ready: method == "notifications/initialized" };
    };
    let capabilities = if declares_channel { json!({"experimental": {"claude/channel": {}}}) } else { json!({}) };
    let server = json!({"name": "spira-sub", "version": env!("CARGO_PKG_VERSION")});
    let result = match method {
        "initialize" => {
            let offered = message.pointer("/params/protocolVersion").and_then(Value::as_str);
            json!({"protocolVersion": revision(offered), "capabilities": capabilities, "serverInfo": server})
        }
        "server/discover" => {
            json!({"protocolVersion": LEGACY, "supportedVersions": [LEGACY], "capabilities": capabilities, "serverInfo": server})
        }
        "ping" => json!({}),
        _ => return error(id.clone(), METHOD_NOT_FOUND, "method not found"),
    };
    replying(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

/// One delivery as a channel event. A meta key may hold only letters, digits and `_`.
pub fn notification(delivery: &Delivery) -> Value {
    let meta = json!({"seq": delivery.seq.to_string(), "sub": delivery.subs.join(",")});
    json!({"jsonrpc": "2.0", "method": "notifications/claude/channel", "params": {"content": delivery.text, "meta": meta}})
}

/// A message as the one line it travels as.
pub fn frame(message: &Value) -> String {
    format!("{message}\n")
}

/// The Concierge session this server feeds.
pub struct Session {
    pub socket: PathBuf,
    pub run: PathBuf,
    pub projects: PathBuf,
}

type Out<W> = Arc<Mutex<W>>;
type Note = Arc<dyn Fn(&str) + Send + Sync>;

fn lock<T>(held: &Mutex<T>) -> MutexGuard<'_, T> {
    held.lock().unwrap_or_else(|e| e.into_inner())
}

fn send(out: &Out<impl Write>, message: &Value) -> std::io::Result<()> {
    let mut out = lock(out);
    out.write_all(frame(message).as_bytes())?;
    out.flush()
}

fn aside(name: &str, body: impl FnOnce() + Send + 'static) -> Result<(), String> {
    std::thread::Builder::new().name(name.into()).spawn(body).map(drop).map_err(|e| format!("cannot start {name}: {e}"))
}

/// The transcript watch, and where its acks go while a stream is attached.
struct Unacked {
    watching: Watching,
    acker: Option<Acker>,
}

impl Unacked {
    fn ack(&mut self, seqs: Vec<u64>, note: &Note) {
        let Some(acker) = self.acker.as_mut() else { return };
        for seq in seqs {
            if let Err(e) = acker.ack(seq) {
                note(&format!("cannot ack {seq}: {e}"));
            }
        }
    }
}

/// Pushes one attached stream's deliveries until it ends.
fn relay(receiving: &mut Receiving, unacked: &Mutex<Unacked>, out: &Out<impl Write>, note: &Note, ended: &Sender<Result<(), String>>) {
    {
        let mut unacked = lock(unacked);
        unacked.watching.forget();
        unacked.acker = receiving.acker().map_err(|e| note(&format!("cannot ack on this stream: {e}"))).ok();
    }
    while let Some(delivery) = receiving.next() {
        {
            let mut unacked = lock(unacked);
            let acked = unacked.watching.expect(delivery.seq, &mut |n| note(n));
            unacked.ack(acked, note);
        }
        if let Err(e) = send(out, &notification(&delivery)) {
            let _ = ended.send(Err(format!("cannot write to the client: {e}")));
            return;
        }
    }
    let mut unacked = lock(unacked);
    unacked.watching.forget();
    unacked.acker = None;
}

/// Starts the two threads that feed the session: one reads `run`, one watches the transcript.
fn attach(session: Session, out: Out<impl Write + Send + 'static>, note: Note, ended: Sender<Result<(), String>>) -> Result<(), String> {
    let run = session.run.clone();
    let watching = Watching::new(session.run, session.projects)?;
    let fd = watching.fd();
    let unacked = Arc::new(Mutex::new(Unacked { watching, acker: None }));
    let (looking, noting) = (unacked.clone(), note.clone());
    aside("spira-sub-transcript", move || loop {
        // With nothing unacked no watch is held, so this sleeps until a delivery makes one.
        sleep_until_readable([Some(fd), None], None);
        let mut unacked = lock(&looking);
        let acked = unacked.watching.look(&mut |n| noting(n));
        unacked.ack(acked, &noting);
    })?;
    aside("spira-sub-deliveries", move || {
        let recorded = || transcript::read_record(&run).map(|r| r.id);
        let refused = client::serve_channel(&session.socket, recorded, &mut |n| note(n), &mut |receiving| relay(receiving, &unacked, &out, &note, &ended));
        // Superseded, it stays up for the client: only stdin closing ends it.
        if let Err(why) = refused {
            let _ = ended.send(Err(why));
        }
    })
}

/// Serves the client until it closes its end. Without a `session` it declares no channel and
/// takes no deliveries. Nothing but JSON-RPC is written to `to_client`.
pub fn serve(session: Option<Session>, from_client: impl BufRead + Send + 'static, to_client: impl Write + Send + 'static, note: Note) -> Result<(), String> {
    let out = Arc::new(Mutex::new(to_client));
    let (ended, first) = channel();
    let client_ended = ended.clone();
    aside("spira-sub-client", move || {
        let declares = session.is_some();
        let mut session = session;
        let served = from_client.lines().try_for_each(|line| {
            let line = line.map_err(|e| format!("cannot read from the client: {e}"))?;
            if line.trim().is_empty() {
                return Ok(());
            }
            let answer = answer(&line, declares);
            if let Some(reply) = answer.reply {
                send(&out, &reply).map_err(|e| format!("cannot write to the client: {e}"))?;
            }
            match session.take_if(|_| answer.ready) {
                Some(session) => attach(session, out.clone(), note.clone(), client_ended.clone()),
                None => Ok(()),
            }
        });
        let _ = client_ended.send(served);
    })?;
    drop(ended);
    first.recv().map_err(|_| "the server's threads ended without a verdict".to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(method: &str, params: Value) -> Value {
        answer(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).to_string(), true).reply.expect("a reply")
    }

    #[test_id(t4ukts7)]
    #[test]
    fn a_revision_channels_are_not_registered_on_is_answered_with_the_legacy_one() {
        assert_eq!(asked("initialize", json!({"protocolVersion": "2026-07-28"}))["result"]["protocolVersion"], "2025-11-25");
        assert_eq!(asked("initialize", json!({"protocolVersion": "1999-01-01"}))["result"]["protocolVersion"], "2025-11-25");
        assert_eq!(asked("initialize", json!({"protocolVersion": "2025-06-18"}))["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(asked("server/discover", json!({}))["result"]["protocolVersion"], "2025-11-25");
    }

    #[test_id(tlp9t87)]
    #[test]
    fn the_channel_capability_is_declared_with_no_tools_and_only_to_the_concierge() {
        let inside = asked("initialize", json!({}))["result"]["capabilities"].clone();
        assert_eq!(inside, json!({"experimental": {"claude/channel": {}}}));
        let outside = answer(r#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#, false).reply.unwrap();
        assert_eq!(outside["result"]["capabilities"], json!({}));
    }

    #[test_id(ts9ij02)]
    #[test]
    fn ping_is_answered_an_unknown_method_is_refused_and_a_notification_is_owed_nothing() {
        assert_eq!(asked("ping", json!({}))["result"], json!({}));
        assert_eq!(asked("tools/list", json!({}))["error"]["code"], -32601);
        let ready = answer(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#, true);
        assert_eq!(ready, Answer { reply: None, ready: true });
        assert_eq!(answer(r#"{"jsonrpc":"2.0","method":"notifications/cancelled"}"#, true), Answer::default());
        assert_eq!(answer(r#"{"jsonrpc":"2.0","id":3,"result":{}}"#, true), Answer::default());
        assert_eq!(answer("not json", true).reply.unwrap()["error"]["code"], -32700);
    }

    #[test_id(tn6a208)]
    #[test]
    fn a_batch_travels_as_one_line_whose_meta_values_are_strings() {
        let delivery = Delivery { seq: 9, subs: vec!["s1".into(), "s2".into()], text: "[batch] n=2\na\nb".into() };
        let line = frame(&notification(&delivery));
        assert_eq!(line.matches('\n').count(), 1);
        let sent: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(sent["params"], json!({"content": "[batch] n=2\na\nb", "meta": {"seq": "9", "sub": "s1,s2"}}));
    }
}
