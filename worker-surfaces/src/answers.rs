//! `mail.answers.*`: the replies the Concierge's mail answers read from the maildirs and the
//! reply ledger, and the store, bead and ledger steps each reply takes.

use deciders::mail_answers::{Job, ObserveIn, OBSERVE};
use serde_json::json;
use spira_store::lc_call::LcError;

use crate::env::Env;

/// The reply ledger: one line per step taken, which a reply resumes from.
pub fn ledger_under(run_dir: &std::path::Path) -> std::path::PathBuf {
    run_dir.join("mail-reconcile")
}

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
    step(env, input, |j, _| {
        let bd = bd(j)?;
        match mail::bead::sendmail_close_bead(&bd, true, &j.bead, &j.kind, &j.para, &j.body) {
            Ok(_) => Ok(false),
            Err(_) if mail::bead::bead_status(&bd, true, &j.bead).as_deref() == Some("closed") => {
                Ok(false)
            }
            Err(LcError::Refused(_)) => Ok(true),
            Err(e) => Err(e.to_string()),
        }
    })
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
    step(env, input, |j, lc| {
        let channel = if j.channel.is_empty() {
            "mail"
        } else {
            &j.channel
        };
        mail::lc::answer_ask(lc, &j.bead, &j.para, &j.actor, channel, &j.key).map_or(Ok(false), Err)
    })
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
