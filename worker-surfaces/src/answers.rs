//! `mail.answers.*`: the replies the Concierge's mail answers read from the maildirs and the
//! reply ledger, and the store, bead and ledger steps each reply takes.

use deciders::mail_answers::{Job, ObserveIn, OBSERVE};
use mail::reconcile::ledger_under;
use serde_json::json;
use spira_store::lc_call::LcError;

use crate::env::Env;

fn unread(readers: &str, mail_root: &std::path::Path) -> serde_json::Value {
    use mail::{maildir, message};
    let boxes: serde_json::Map<String, serde_json::Value> = maildir::mailboxes(readers, mail_root)
        .into_iter()
        .map(|(mailbox, dir)| {
            let files = ["new", "cur"]
                .iter()
                .flat_map(|sub| maildir::sorted_entries(&dir.join(sub)));
            let messages: serde_json::Map<String, serde_json::Value> = files
                .filter(|f| maildir::is_unread(f))
                .filter_map(|f| {
                    let name = f.file_name()?.to_str()?;
                    let id = name.split_once(":2,").map_or(name, |(id, _)| id).to_string();
                    let text = String::from_utf8_lossy(&std::fs::read(&f).ok()?).into_owned();
                    let header = |h: &str| message::header_ci_before_blank(&text, h);
                    Some((
                        id,
                        json!({"from": header("from"), "subject": header("subject"), "kind": header("x-spira-kind"), "at": maildir::mtime_secs(&f)}),
                    ))
                })
                .collect();
            (mailbox, messages.into())
        })
        .collect();
    boxes.into()
}

/// The replies still owed a step and the unread mail of the readers' mailboxes; a delivery's
/// observe asks for the unread mail alone.
pub fn observe(env: &Env, input: &str) -> Result<String, String> {
    let asked: ObserveIn =
        serde_json::from_str(input).map_err(|err| format!("{OBSERVE}: bad input: {err}"))?;
    let now = env.clock.now_ms() / 1000;
    let replies = if asked.mail_only {
        vec![]
    } else {
        // A forward that fails is retried next pass; it must not hold up his answers.
        let open = |ask: &str| {
            let shown = env.lc.call(&["show-ask", ask]).ok()?;
            let row: serde_json::Value = serde_json::from_str(shown.out.trim()).ok()?;
            Some(row["state"].as_str()? == "OPEN")
        };
        if let Err(why) = mail::thread::carry(&env.mail_root, &env.run_dir, &open) {
            eprintln!("{OBSERVE}: {why}");
        }
        mail::reconcile::pending(&env.mail_root, &ledger_under(&env.run_dir), now)
    };
    let snapshot = json!({ "replies": replies, "unread": unread(&asked.readers, &env.mail_root) });
    serde_json::to_string(&snapshot).map_err(|e| e.to_string())
}

/// One reply's step against the store or its beads; `what` names it as the request does.
fn step(
    env: &Env,
    input: &str,
    what: impl FnOnce(&Job, &mail::lc::Routed<'_>) -> Result<bool, String>,
) -> Result<String, String> {
    let j: Job = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let tag = format!("{}/{}", j.key, j.step);
    let lc = mail::lc::Routed {
        client: Ok(&env.lc),
        unserved: &mail::lc::LcProgram,
    };
    match what(&j, &lc) {
        Ok(false) => Ok(tag),
        Ok(true) => Ok(format!("{}/close:refused", j.key)),
        Err(why) => Err(format!("{tag}: {why}")),
    }
}

fn bd(j: &Job) -> Result<mail::bead::BdCli, String> {
    mail::bead::BdCli::configured(j.conn_retries.max(1))
}

pub fn note(env: &Env, input: &str) -> Result<String, String> {
    step(env, input, |j, _| {
        let bead = if j.step == "note-work" {
            &j.work_bead
        } else {
            &j.bead
        };
        mail::bead::note(&bd(j)?, bead, &j.text).map(|_| false)
    })
}

/// The reply's bead closed; a bead already closed, or one the store refuses to close, ends the
/// step as it stands, the refusal reported.
pub fn close(env: &Env, input: &str) -> Result<String, String> {
    step(env, input, |j, lc| close_reply(j, lc, &bd(j)?))
}

/// A question's answer is recorded first: closing the bead of a still-open ask withdraws it, and
/// the answer would then find it closed.
fn close_reply(j: &Job, lc: &dyn mail::lc::Lc, bd: &dyn mail::bead::Bd) -> Result<bool, String> {
    if matches!(j.kind.as_str(), "question" | "decision") {
        record(j, lc)?;
    }
    match mail::bead::sendmail_close_bead(bd, true, &j.bead, &j.kind, &j.para, &j.body) {
        Ok(_) => Ok(false),
        Err(_) if mail::bead::bead_status(bd, true, &j.bead).as_deref() == Some("closed") => {
            Ok(false)
        }
        Err(LcError::Refused(_)) => Ok(true),
        Err(e) => Err(e.to_string()),
    }
}

fn record(j: &Job, lc: &dyn mail::lc::Lc) -> Result<(), String> {
    let channel = if j.channel.is_empty() {
        "mail"
    } else {
        &j.channel
    };
    mail::lc::answer_ask(lc, &j.bead, &j.para, &j.actor, channel, &j.key).map_or(Ok(()), Err)
}

pub fn lift(env: &Env, input: &str) -> Result<String, String> {
    step(env, input, |j, lc| {
        mail::lc::lift_ask(
            lc,
            &j.work_bead,
            mail::lc::Lift::Reply { message_id: &j.key },
            &j.actor,
        )
        .map_or(Ok(false), Err)
    })
}

pub fn answer(env: &Env, input: &str) -> Result<String, String> {
    step(env, input, |j, lc| record(j, lc).map(|()| false))
}

/// The step the input names, marked in the reply ledger.
pub fn mark(env: &Env, input: &str) -> Result<String, String> {
    let j: Job = serde_json::from_str(input).map_err(|e| e.to_string())?;
    mail::reconcile::mark(&ledger_under(&env.run_dir), &j.key, &j.step);
    Ok(format!("{}/{}", j.key, j.step))
}

/// The reply the input holds, filed as a row of the Concierge's inbox.
pub fn inbox(env: &Env, input: &str) -> Result<String, String> {
    let j: Job = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let tag = format!("{}/{}", j.key, j.step);
    mail::reconcile::inbox_row(&env.mail_root, &j.subject, &j.text)
        .map(|()| tag.clone())
        .map_err(|why| format!("{tag}: {why}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_store::lc_call::{Reply, ThreadReads};
    use spira_test_id::test_id;
    use std::sync::Mutex;

    /// The store's two doors as one call log.
    #[derive(Default)]
    struct Calls(Mutex<Vec<String>>);

    impl Calls {
        fn said(&self, line: String) {
            self.0.lock().unwrap().push(line);
        }
    }

    impl mail::lc::Lc for Calls {
        fn call(&self, args: &[String]) -> (i32, String) {
            self.said(args.join(" "));
            (0, String::new())
        }
    }

    impl mail::bead::Bd for Calls {
        fn run(&self, args: &[String], _: Option<&str>) -> mail::bead::BdOut {
            self.said(format!("content {}", args.join(" ")));
            Default::default()
        }
        fn close(&self, id: &str, _: &str) -> Result<(), LcError> {
            self.said(format!("close {id}"));
            Ok(())
        }
        fn ensure_ask(&self, _: &str, _: &str, _: &str) -> Result<(), String> {
            Ok(())
        }
    }

    #[test_id(tsgo9jy)]
    #[test]
    fn a_questions_answer_is_recorded_with_its_channel_before_its_bead_is_closed() {
        for (named, channel) in [("loom", "loom"), ("", "mail")] {
            let calls = Calls::default();
            let job = Job {
                key: "m".into(),
                bead: "sp-ask".into(),
                kind: "question".into(),
                actor: "boss".into(),
                para: "yes".into(),
                channel: named.into(),
                ..Job::default()
            };
            assert_eq!(close_reply(&job, &calls, &calls), Ok(false));
            let got = calls.0.into_inner().unwrap();
            assert_eq!(
                got[..2],
                [
                    format!("close-ask sp-ask --exit answered --quote yes --actor boss --channel {channel} --message-id m"),
                    "close sp-ask".to_string()
                ]
            );
        }
    }

    // covers: UC-operator-channel-12
    #[test_id(t6fd3jw)]
    #[test]
    fn the_observe_carries_an_ask_back_whose_session_ended_to_the_concierge() {
        let t = testkit::TempDir::new("answers-carry");
        let root = t.path().join("mail");
        let pending = root.join("thread/pending");
        let thread = root.join("thread/sp-ask");
        for dir in [&pending, &thread] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(pending.join("b1"), "sp-ask").unwrap();
        std::fs::write(
            thread.join("b1"),
            "X-Spira-Kind: ask-back\nX-Spira-To: dwarf-sp-work\nMessage-ID: <b1@spira>\n\nwhy?\n",
        )
        .unwrap();
        let env = crate::run::tests::env(t.path(), &Default::default(), &[]);
        // The store does not answer: nothing is known, so nothing moves and nothing is dropped.
        observe(&env, "{}").unwrap();
        assert!(pending.join("b1").is_file());
        assert!(!root.join("concierge/new/b1").exists());

        let _held = ThreadReads::begin(|_| {
            Some(Ok(Reply {
                code: 0,
                out: r#"{"state":"OPEN"}"#.into(),
                ..Reply::default()
            }))
        });
        observe(&env, "{}").unwrap();
        assert!(root.join("concierge/new/b1").is_file());
        assert!(!pending.join("b1").exists());
    }
}
