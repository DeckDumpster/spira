//! Checkpointing a session across a world stop: the session id recorded at launch, the
//! decision to resume it or fall back cold, the turn boundary a stop waits for, and the
//! message that tells a resumed model the world was down.
//!
//! The facts are `session` (`<uuid> <rune> <persona hash> <worktree>`) and `checkpointed`
//! (`<epoch>`), appended to the lifecycle event log; a checkpoint is pending while the last
//! `checkpointed` fact is newer than the last `session` fact.

use std::path::{Path, PathBuf};

use serde_json::Value;
use sha2::{Digest, Sha256};
use spira_config::fact_kind::{self, FactKind};

/// A stopped world that is never started again releases its checkpoints after this long.
pub const HOLD_SECS: i64 = 7 * 24 * 3600;
/// How long a stop waits for a turn boundary; below `slay`'s 60s before KILL.
pub const BOUNDARY_WAIT_SECS: u64 = 30;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Fact {
    pub kind: String,
    pub cause: String,
    pub actor: String,
    pub at_epoch: i64,
}

/// `spira-lc fact list` output (an array of `{event_type, new_value}`, oldest first).
pub fn parse_facts(json: &str) -> Vec<Fact> {
    let Ok(Value::Array(rows)) = serde_json::from_str::<Value>(json.trim()) else {
        return Vec::new();
    };
    rows.iter()
        .filter_map(|r| {
            let s = |k: &str| r.get(k).and_then(Value::as_str).map(str::to_string);
            Some(Fact {
                kind: s("event_type")?,
                cause: s("new_value").unwrap_or_default(),
                actor: s("actor").unwrap_or_default(),
                at_epoch: s("created_at")
                    .and_then(|t| crate::trace::parse_iso(&t))
                    .unwrap_or(0),
            })
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionFact {
    pub id: String,
    pub rune: String,
    pub persona: String,
    pub worktree: String,
}

impl SessionFact {
    pub fn cause(&self) -> String {
        format!(
            "{} {} {} {}",
            self.id, self.rune, self.persona, self.worktree
        )
    }

    pub fn parse(cause: &str) -> Option<Self> {
        let mut p = cause.splitn(4, ' ');
        let (id, rune, persona) = (p.next()?, p.next()?, p.next()?);
        if !is_uuid(id) {
            return None;
        }
        Some(Self {
            id: id.into(),
            rune: rune.into(),
            persona: persona.into(),
            worktree: p.next().unwrap_or("").into(),
        })
    }
}

pub fn is_uuid(s: &str) -> bool {
    let parts: Vec<&str> = s.split('-').collect();
    parts.len() == 5
        && [8, 4, 4, 4, 12]
            .iter()
            .zip(&parts)
            .all(|(n, p)| p.len() == *n && p.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// A random (v4) session id, as `claude --session-id` requires.
pub fn new_session_id() -> String {
    use std::io::Read;
    let mut b = [0u8; 16];
    let read =
        std::fs::File::open(system_paths::DEV_URANDOM).and_then(|mut f| f.read_exact(&mut b));
    if read.is_err() {
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        b = (t ^ ((std::process::id() as u128) << 64)).to_le_bytes();
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    )
}

/// A short fingerprint of the persona template a session ran under.
pub fn persona_hash(template: &[u8]) -> String {
    Sha256::digest(template)
        .iter()
        .take(6)
        .map(|x| format!("{x:02x}"))
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    Fresh,
    Resume {
        session: SessionFact,
        stopped_at: Option<i64>,
    },
    Cold {
        reason: String,
    },
}

/// What this claim does with a checkpoint left by an earlier stop.
pub fn plan(
    facts: &[Fact],
    rune: &str,
    persona: &str,
    worktree_present: bool,
    transcript_present: impl Fn(&str) -> bool,
) -> Plan {
    let last = |kind: FactKind| facts.iter().rposition(|f| f.kind == kind.as_str());
    let Some(ck) = last(fact_kind::CHECKPOINTED) else {
        return Plan::Fresh;
    };
    let ses = last(fact_kind::SESSION);
    if ses.is_some_and(|s| s > ck) {
        return Plan::Fresh;
    }
    let stopped_at = facts[ck].cause.trim().parse().ok();
    let cold = |r: &str| Plan::Cold {
        reason: r.to_string(),
    };
    let Some(session) = ses.and_then(|s| SessionFact::parse(&facts[s].cause)) else {
        return cold("the checkpoint names no recorded session");
    };
    if session.rune != rune {
        return cold(&format!(
            "the session ran as {} and this is {rune}",
            session.rune
        ));
    }
    if session.persona != persona {
        return cold("the persona changed since the session was recorded (a new release)");
    }
    if !worktree_present {
        return cold("the kept worktree is gone");
    }
    if !transcript_present(&session.id) {
        return cold("the session transcript is gone (expired)");
    }
    Plan::Resume {
        session,
        stopped_at,
    }
}

/// The claude config dir's `projects/*/<id>.jsonl`, wherever claude encoded the cwd.
pub fn transcript_exists(config_dir: &Path, id: &str) -> bool {
    let Ok(rd) = std::fs::read_dir(config_dir.join("projects")) else {
        return false;
    };
    rd.flatten()
        .any(|d| d.path().join(format!("{id}.jsonl")).is_file())
}

/// Where the session's transcript lives: the rune's configured directory, else the client's own
/// default.
pub fn config_dir(
    configured: Option<&Path>,
    env: &std::collections::BTreeMap<String, String>,
) -> PathBuf {
    if let Some(d) = configured {
        return d.to_path_buf();
    }
    match env.get("CLAUDE_CONFIG_DIR").filter(|d| !d.is_empty()) {
        Some(d) => PathBuf::from(d),
        None => PathBuf::from(env.get("HOME").cloned().unwrap_or_default()).join(".claude"),
    }
}

/// True unless a tool call is in flight: the last whole message in the stream-json trace is
/// an assistant turn that asked for a tool and has had no result yet.
pub fn at_boundary(trace_tail: &str) -> bool {
    for line in trace_tail.lines().rev() {
        let Ok(v) = serde_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        match v.get("type").and_then(Value::as_str) {
            Some("stream_event") | None => continue,
            Some("assistant") => {
                let blocks = v.pointer("/message/content").and_then(Value::as_array);
                return !blocks.is_some_and(|b| {
                    b.iter()
                        .any(|c| c.get("type").and_then(Value::as_str) == Some("tool_use"))
                });
            }
            Some(_) => return true,
        }
    }
    true
}

/// The last 64 KiB of the trace, cut to whole lines.
pub fn trace_tail(log: &Path) -> String {
    String::from_utf8_lossy(&tail_bytes(log).1).into_owned()
}

/// The byte offset where the trace's last whole line that is not a client heartbeat ends; the
/// tail's own start when it holds only heartbeats, 0 for an unreadable trace.
pub fn trace_progress(log: &Path) -> u64 {
    let (start, tail) = tail_bytes(log);
    let (mut end, mut offset) = (start, start);
    for line in tail.split_inclusive(|&c| c == b'\n') {
        offset += line.len() as u64;
        if line.ends_with(b"\n") && !is_client_heartbeat(line) {
            end = offset;
        }
    }
    end
}

fn is_client_heartbeat(line: &[u8]) -> bool {
    serde_json::from_slice::<Value>(line)
        .is_ok_and(|v| v["type"] == "tool_progress" && v["heartbeat"] == true)
}

/// `(offset, bytes)` of the trace's last 64 KiB, cut to start on a line.
fn tail_bytes(log: &Path) -> (u64, Vec<u8>) {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(log) else {
        return (0, Vec::new());
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let from = len.saturating_sub(64 * 1024);
    let mut buf = Vec::new();
    if f.seek(SeekFrom::Start(from)).is_err() || f.read_to_end(&mut buf).is_err() {
        return (0, Vec::new());
    }
    if from == 0 {
        return (0, buf);
    }
    let cut = buf
        .iter()
        .position(|&c| c == b'\n')
        .map_or(buf.len(), |i| i + 1);
    buf.drain(..cut);
    (from + cut as u64, buf)
}

pub fn resume_message(stopped_at: Option<i64>, now: i64, branch: &str) -> String {
    let down = match stopped_at {
        Some(t) if now >= t => format!(" for {}", duration(now - t)),
        _ => String::new(),
    };
    format!(
        "The world was stopped while you worked{down}, and has started again. This is your own session, resumed: \
         your worktree and branch {branch} are as you left them, and nothing was charged for the stop. \
         Anything you were running when it stopped did not finish — check before you rely on it, then carry on from where you were.\n"
    )
}

fn duration(secs: i64) -> String {
    match secs {
        s if s < 90 => format!("{s}s"),
        s if s < 90 * 60 => format!("{}m", s / 60),
        s if s < 48 * 3600 => format!("{}h {}m", s / 3600, s % 3600 / 60),
        s => format!("{}d {}h", s / 86400, s % 86400 / 3600),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tqx6q7k)]
    #[test]
    fn client_heartbeats_do_not_move_the_trace_progress() {
        use std::io::Write;
        let d = testkit::TempDir::new("dwarf-progress");
        let log = d.join("trace.log");
        let call = "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"tool_use\",\"name\":\"Bash\"}]}}\n";
        let beat = "{\"type\":\"tool_progress\",\"tool_name\":\"Bash\",\"elapsed_time_seconds\":30,\"heartbeat\":true}\n";
        std::fs::write(&log, format!("{call}{beat}{beat}{beat}")).unwrap();
        assert_eq!(trace_progress(&log), call.len() as u64);

        let result = "{\"type\":\"user\",\"message\":{\"content\":[{\"type\":\"tool_result\"}]}}\n";
        std::fs::OpenOptions::new()
            .append(true)
            .open(&log)
            .unwrap()
            .write_all(result.as_bytes())
            .unwrap();
        assert_eq!(trace_progress(&log), std::fs::metadata(&log).unwrap().len());

        // Past 64 KiB the offset is still a position in the file, not in the tail.
        let long = call.repeat(2000);
        std::fs::write(&log, format!("{long}{beat}")).unwrap();
        assert_eq!(trace_progress(&log), long.len() as u64);

        // A tail of nothing but heartbeats answers where that tail starts.
        let beats = beat.repeat(1000);
        std::fs::write(&log, &beats).unwrap();
        let from = beats.len() - 64 * 1024;
        assert_eq!(
            trace_progress(&log),
            (from + beats[from..].find('\n').unwrap() + 1) as u64
        );
    }

    #[test_id(t7p13f9)]
    #[test]
    fn a_configured_config_dir_is_the_one_the_transcript_is_looked_for_in() {
        let env: std::collections::BTreeMap<String, String> =
            [("CLAUDE_CONFIG_DIR", "env/dir"), ("HOME", "h")]
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .into();
        assert_eq!(
            config_dir(Some(Path::new("conf/dir")), &env),
            PathBuf::from("conf/dir")
        );
        assert_eq!(config_dir(None, &env), PathBuf::from("env/dir"));
    }

    #[test_id(th4a1hd)]
    #[test]
    fn facts_carry_their_actor_and_time() {
        let f = parse_facts(
            r#"[{"issue_id":"sp-a","event_type":"send-back","new_value":"tip t\n\nwhy","actor":"concierge","created_at":"2001-09-09T01:46:40Z"}]"#,
        );
        assert_eq!(
            (f[0].actor.as_str(), f[0].at_epoch, f[0].cause.as_str()),
            ("concierge", 1_000_000_000, "tip t\n\nwhy")
        );
    }

    const ID: &str = "0b9d6f3a-1c2e-4f5a-8b7c-9d0e1f2a3b4c";

    fn session(rune: &str, persona: &str) -> Fact {
        Fact {
            kind: fact_kind::SESSION.as_str().into(),
            cause: SessionFact {
                id: ID.into(),
                rune: rune.into(),
                persona: persona.into(),
                worktree: "w/sp-a".into(),
            }
            .cause(),
            ..Fact::default()
        }
    }

    fn ck(at: i64) -> Fact {
        Fact {
            kind: fact_kind::CHECKPOINTED.as_str().into(),
            cause: at.to_string(),
            ..Fact::default()
        }
    }

    #[test_id(t5yn76f)]
    #[test]
    fn a_session_id_is_a_v4_uuid_and_differs_each_time() {
        let (a, b) = (new_session_id(), new_session_id());
        assert!(is_uuid(&a) && a.as_bytes()[14] == b'4' && a != b, "{a} {b}");
    }

    #[test_id(t5eckyn)]
    #[test]
    fn the_session_fact_round_trips_and_keeps_a_worktree_with_spaces() {
        let f = SessionFact {
            id: ID.into(),
            rune: "builder".into(),
            persona: "abc123".into(),
            worktree: "a b/c".into(),
        };
        assert_eq!(SessionFact::parse(&f.cause()), Some(f));
        assert_eq!(SessionFact::parse("not-a-uuid builder x /w"), None);
    }

    #[test_id(t60uml8)]
    #[test]
    fn facts_parse_from_the_lc_listing() {
        let j = format!(
            r#"[{{"issue_id":"sp-a","event_type":"session","new_value":"{ID} b p /w","actor":"x"}},{{"issue_id":"sp-a","event_type":"checkpointed","new_value":"100"}}]"#
        );
        let f = parse_facts(&j);
        assert_eq!(
            (f[0].kind.as_str(), f[1].cause.as_str()),
            (fact_kind::SESSION.as_str(), "100")
        );
        assert!(parse_facts("garbage").is_empty());
    }

    fn decide(facts: &[Fact], rune: &str, persona: &str, wt: bool, tr: bool) -> Plan {
        plan(facts, rune, persona, wt, |_| tr)
    }

    #[test_id(ts3rlsb)]
    #[test]
    fn a_pending_checkpoint_resumes_its_session() {
        let facts = [session("builder", "p1"), ck(100)];
        assert_eq!(
            decide(&facts, "builder", "p1", true, true),
            Plan::Resume {
                session: SessionFact::parse(&facts[0].cause).unwrap(),
                stopped_at: Some(100)
            }
        );
    }

    #[test_id(tibw4r4)]
    #[test]
    fn no_checkpoint_or_an_already_consumed_one_is_a_fresh_claim() {
        assert_eq!(decide(&[], "builder", "p1", true, true), Plan::Fresh);
        assert_eq!(
            decide(&[session("builder", "p1")], "builder", "p1", true, true),
            Plan::Fresh
        );
        assert_eq!(
            decide(
                &[session("builder", "p1"), ck(100), session("builder", "p1")],
                "builder",
                "p1",
                true,
                true
            ),
            Plan::Fresh
        );
    }

    #[test_id(t3nus6o)]
    #[test]
    fn every_unresumable_session_falls_back_cold_and_says_why() {
        let facts = [session("builder", "p1"), ck(100)];
        for (rune, persona, wt, tr, why) in [
            ("ops", "p1", true, true, "ran as builder"),
            ("builder", "p2", true, true, "persona changed"),
            ("builder", "p1", false, true, "worktree"),
            ("builder", "p1", true, false, "transcript"),
        ] {
            match decide(&facts, rune, persona, wt, tr) {
                Plan::Cold { reason } => assert!(reason.contains(why), "{reason}"),
                other => panic!("{other:?}"),
            }
        }
        assert!(matches!(
            decide(&[ck(100)], "builder", "p1", true, true),
            Plan::Cold { .. }
        ));
    }

    #[test_id(tv0gmu0)]
    #[test]
    fn the_transcript_is_found_under_any_encoded_cwd() {
        let d = testkit::TempDir::new("ckpt-transcript");
        std::fs::create_dir_all(d.join("projects/-w-sp-a")).unwrap();
        assert!(!transcript_exists(&d, ID));
        std::fs::write(
            d.join("projects/-w-sp-a").join(format!("{ID}.jsonl")),
            "{}\n",
        )
        .unwrap();
        assert!(transcript_exists(&d, ID));
    }

    #[test_id(t1lqlzd)]
    #[test]
    fn a_stop_waits_only_while_a_tool_is_in_flight() {
        let tool = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"x"},{"type":"tool_use","id":"t","name":"Bash","input":{}}]}}"#;
        let result =
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t"}]}}"#;
        let text = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"done"}]}}"#;
        let partial = r#"{"type":"stream_event","event":{}}"#;
        assert!(
            !at_boundary(&format!("{tool}\n{partial}\n")),
            "tool_use with no result is mid-tool"
        );
        assert!(at_boundary(&format!("{tool}\n{result}\n")));
        assert!(at_boundary(&format!(
            "{tool}\n{result}\n{text}\n{partial}\n"
        )));
        assert!(at_boundary(""));
    }

    #[test_id(t48jmbh)]
    #[test]
    fn the_resume_message_says_the_world_was_down_and_for_how_long() {
        let m = resume_message(Some(1000), 1000 + 3 * 3600 + 120, "spira/sp-a");
        assert!(
            m.contains("world was stopped") && m.contains("3h 2m") && m.contains("spira/sp-a"),
            "{m}"
        );
        assert!(resume_message(None, 5, "b").contains("worked, and has started"));
    }
}
