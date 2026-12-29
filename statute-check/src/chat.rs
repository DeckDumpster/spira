//! Decisions put to him in chat: a reply already delivered that asks him to decide, or hands him a
//! command to run, with no filed question. Each is recorded once, for the week's count, and the
//! session is told to file it. Nothing is held, filed or closed here.

use regex::Regex;
use saga_claude::Turn;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const ASKS_HIM: &str = r"waiting on you|needs your (decision|answer|call|approval|verdict|go-ahead)|your (call|decision|answer|verdict|approval|go-ahead)\b|decision (needed|for you|is yours)|for you to (decide|approve|rule)\b|(do|would) you (want|like|prefer)|want me to|should i\b|shall i\b|say (yes|the word)|until you (rule|decide|answer)|still (open|waiting) (on|for) you|\bratify|do you approve|(yes|no) to sp-|(on|with|after|await(ing)?|wait(ing)? for) (your|a) (yes|ok|okay)\b|if you (say yes|agree|approve)\b|(ok|okay|good) to (go ahead|proceed|file|build|land)\?";

const HANDS_HIM_A_COMMAND: &str = r"(please|can you|could you|would you|you(\s+will|'ll)? (need to|have to|should|must|can)) (now |then |just )?(re-?)?run\b|(^|[.:;!?]\s+|\n\s*([-*]\s+|\d+\.\s+)?)(then |now )?(re-?)?run (this\b|these\b|the following\b|it with\b|`)|\b(run|paste|type) (this|these|the following)( command)?s?\s*:|\bpaste (this|these|the following)\b";

/// "nothing is waiting on you" puts nothing to him; "no rush, but I need your decision" does.
const DENIED: &str = r"\b(nothing|none( of (this|these|them|it))?|no)(\s+(decision|question|item)s?)?(\s+(here|now|else|more))?(\s+(is|are|needs?))?(\s+(still|now))?\s*$";

fn pattern(p: &str) -> Regex {
    Regex::new(&format!("(?i){p}")).expect("a fixed pattern")
}

/// The reply with what it quotes as code left out, the marks kept.
fn prose(reply: &str) -> String {
    let fenced = pattern(r"(?s)```.*?(```|$)").replace_all(reply, "``");
    let inline = pattern(r"`[^`\n]+`").replace_all(&fenced, "``");
    inline.replace('’', "'")
}

/// The words of `reply` that put a decision or a command to him.
pub fn put_to_him(reply: &str) -> Option<String> {
    let text = prose(reply);
    let denied = pattern(DENIED);
    [ASKS_HIM, HANDS_HIM_A_COMMAND].iter().find_map(|p| {
        pattern(p)
            .find_iter(&text)
            .find(|m| !denied.is_match(&text[..m.start()]))
            .map(|m| m.as_str().split_whitespace().collect::<Vec<_>>().join(" "))
    })
}

/// A question is filed: this turn filed one to him, or the reply names one still open.
fn filed(turn: &Turn, open_asks: &dyn Fn() -> Vec<String>) -> bool {
    let sent = |l: &str| l.starts_with("mail send: sent ") && l.contains(" to operator; ask ");
    if turn.results.iter().any(|r| r.lines().any(sent)) {
        return true;
    }
    let named: Vec<&str> = turn
        .reply
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '.')
        .map(|w| w.trim_end_matches('.'))
        .collect();
    open_asks().iter().any(|id| named.contains(&id.as_str()))
}

fn records(run: &Path) -> PathBuf {
    run.join("statute-check").join("chat-decisions")
}

fn secs(at: SystemTime) -> u64 {
    at.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// One file per counted reply, so a hook registered twice counts it once.
fn record(
    run: &Path,
    session: &str,
    reply_id: &str,
    said: &str,
    at: SystemTime,
) -> std::io::Result<()> {
    let dir = records(run);
    std::fs::create_dir_all(&dir)?;
    let name: String = format!("{session}.{reply_id}")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let part = dir.join(format!(".{name}.{}", std::process::id()));
    std::fs::write(&part, format!("{}\t{session}\t{said}\n", secs(at)))?;
    let linked = std::fs::hard_link(&part, dir.join(name));
    std::fs::remove_file(&part)?;
    match linked {
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => Err(e),
        _ => Ok(()),
    }
}

/// The replies counted after `since`. No record yet is 0; a record that cannot be read is an error.
pub fn count_since(run: &Path, since: SystemTime) -> Result<usize, String> {
    let dir = records(run);
    let unread = |e: &dyn std::fmt::Display| format!("{}: {e}", dir.display());
    std::fs::metadata(run).map_err(|e| format!("{}: {e}", run.display()))?;
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(unread(&e)),
    };
    let mut n = 0;
    for entry in entries {
        let entry = entry.map_err(|e| unread(&e))?;
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let text = std::fs::read_to_string(entry.path()).map_err(|e| unread(&e))?;
        let at: u64 = text
            .split('\t')
            .next()
            .and_then(|t| t.parse().ok())
            .ok_or_else(|| unread(&format!("{:?} holds no time", entry.file_name())))?;
        n += usize::from(at > secs(since));
    }
    Ok(n)
}

/// What the Stop hook prints for this turn; `None` lets the reply end in silence.
pub fn stop(
    turn: &Turn,
    session: &str,
    run: &Path,
    open_asks: &dyn Fn() -> Vec<String>,
    at: SystemTime,
) -> Option<String> {
    let said = put_to_him(&turn.reply)?;
    if filed(turn, open_asks) {
        return None;
    }
    let uncounted = record(run, session, &turn.reply_id, &said, at)
        .err()
        .map(|e| format!(" It could not be counted ({e})."))
        .unwrap_or_default();
    let reason = format!(
        "Your reply puts a decision or a command to him in chat (\"{said}\") and names no filed question. A decision goes through a question that is filed: file it now with `mail send operator --kind question --default \"<what you would do>\"`. If it is already filed, name its id when you speak of it.{uncounted} Your reply has ALREADY been delivered to him: do NOT restate it. File the question and end with at most one line."
    );
    Some(serde_json::json!({ "decision": "block", "reason": reason }).to_string())
}

/// `hook --stop`. It never refuses: a Stop hook that does holds the session open.
pub fn hook(
    payload: &str,
    persona: Option<&str>,
    run: &dyn Fn() -> Result<PathBuf, String>,
    open_asks: &dyn Fn() -> Vec<String>,
    at: SystemTime,
) -> Option<String> {
    // A dwarf's last message is not chat to him.
    if persona.is_some_and(|p| p != "concierge") {
        return None;
    }
    let judged = saga_claude::hook_stop(payload).and_then(|stopping| {
        if stopping.again {
            return Ok(None);
        }
        let transcript = std::fs::read(&stopping.transcript)
            .map_err(|e| format!("{}: {e}", stopping.transcript))?;
        let turn = saga_claude::last_turn(&String::from_utf8_lossy(&transcript));
        Ok(stop(&turn, &stopping.session, &run()?, open_asks, at))
    });
    judged.unwrap_or_else(|why| {
        let note =
            format!("statute-check: this reply was not checked for a decision put to him: {why}");
        Some(serde_json::json!({ "systemMessage": note }).to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_test_id::test_id;
    use std::time::Duration;

    const WEEK: Duration = Duration::from_secs(7 * 86_400);

    fn turn(id: &str, reply: &str) -> Turn {
        Turn {
            reply: reply.into(),
            reply_id: id.into(),
            results: Vec::new(),
        }
    }

    // covers: UC-operator-channel-51
    #[test_id(tb6n2xq)]
    #[test]
    fn an_unfiled_decision_adds_one_to_the_week_and_a_report_or_a_filed_question_none() {
        let run = testkit::TempDir::new("chat-decisions");
        let run = run.path();
        let now = SystemTime::now();
        let week = || count_since(run, now - WEEK).unwrap();
        let open = || vec!["sp-ask01".to_string()];
        let say = |t: &Turn| stop(t, "s1", run, &open, now);

        assert_eq!(week(), 0, "a quiet week");
        let report = "Landed sp-work1. I ran `cargo test`; nothing is waiting on you.";
        assert_eq!(say(&turn("m1", report)), None);
        assert_eq!(say(&turn("m2", "sp-ask01 is still waiting on you.")), None);
        let mut sent = turn("m3", "Filed it: your call.");
        sent.results = vec!["mail send: sent 1.2 to operator; ask sp-new01".into()];
        assert_eq!(say(&sent), None);
        assert_eq!(week(), 0);
        let closed = "Following your answer on sp-old01, want me to delete the branch?";
        assert!(say(&turn("m0", closed)).is_some(), "sp-old01 is not open");
        assert_eq!(week(), 1);

        let asked = turn("m4", "Disk is full. Want me to prune sp-work1?");
        let out: serde_json::Value = serde_json::from_str(&say(&asked).unwrap()).unwrap();
        assert_eq!(out["decision"], "block");
        let reason = out["reason"].as_str().unwrap();
        assert!(reason.contains("--kind question"), "{reason}");
        assert!(reason.contains("do NOT restate"), "{reason}");
        assert_eq!(week(), 2);
        say(&asked);
        assert_eq!(week(), 2, "one reply is counted once");
        assert_eq!(count_since(run, now + WEEK).unwrap(), 0);
        let kept = std::fs::read_to_string(records(run).join("s1_m4")).unwrap();
        assert_eq!(kept, format!("{}\ts1\tWant me to\n", secs(now)));
    }

    // covers: UC-operator-channel-51
    #[test_id(th3v9ke)]
    #[test]
    fn a_command_handed_to_him_and_a_proposal_for_his_yes_count_and_a_mention_does_not() {
        for reply in [
            "Run `systemctl --user restart x` when you're back.",
            "Fixed. Then run this:\n```\nmake\n```",
            "You’ll need to run the installer.",
            "Can you run `aws sso login`?",
            "I would add a check to the gate. I'll file it on your yes.",
            "No tests fail; should I land it?",
            "No problem — want me to file it?",
            "There is no rush but I need your decision.",
        ] {
            assert!(put_to_him(reply).is_some(), "{reply}");
        }
        for reply in [
            "I ran `cargo test` and it passed.",
            "The hook will run `x` after each call.",
            "The log says:\n```\nshould I continue?\n```",
            "Nothing needs your decision.",
            "No decision needed, and none of this is waiting on you.",
        ] {
            assert_eq!(put_to_him(reply), None, "{reply}");
        }
    }

    #[test_id(ts7k3mv)]
    #[test]
    fn the_hook_judges_only_a_first_reply_to_him_and_says_when_it_cannot() {
        let dir = testkit::TempDir::new("chat-hook");
        let transcript = dir.path().join("t.jsonl");
        std::fs::write(
            &transcript,
            r#"{"type":"assistant","uuid":"u","message":{"content":[{"type":"text","text":"Should I?"}]}}"#,
        )
        .unwrap();
        let run = || Ok(dir.path().to_path_buf());
        let say = |persona: Option<&str>, again: bool, path: &Path| {
            let payload = serde_json::json!({
                "session_id": "s", "transcript_path": path, "stop_hook_active": again,
            });
            hook(
                &payload.to_string(),
                persona,
                &run,
                &Vec::new,
                SystemTime::now(),
            )
        };
        assert_eq!(say(Some("builder"), false, &transcript), None);
        assert_eq!(say(None, true, &transcript), None);
        assert_eq!(count_since(dir.path(), UNIX_EPOCH).unwrap(), 0);
        let unread = say(None, false, &dir.path().join("absent")).unwrap();
        assert!(
            unread.contains("systemMessage") && !unread.contains("block"),
            "{unread}"
        );
        assert!(say(Some("concierge"), false, &transcript)
            .unwrap()
            .contains("block"));
        assert_eq!(count_since(dir.path(), UNIX_EPOCH).unwrap(), 1);
    }

    #[test_id(tw4d7ra)]
    #[test]
    fn a_count_that_cannot_be_read_is_an_error_and_never_0() {
        let run = testkit::TempDir::new("chat-unread");
        let run = run.path();
        assert!(count_since(&run.join("absent"), UNIX_EPOCH).is_err());
        std::fs::create_dir_all(records(run)).unwrap();
        std::fs::write(records(run).join("s.m"), "torn").unwrap();
        assert!(count_since(run, UNIX_EPOCH).is_err());
    }
}
