//! `mail.answers`'s row: its decision is the `mail.answers` decider's, called on the decider
//! contract; here are the runners that read the maildir and the reply ledger for it and make the
//! store writes it asks for.

use std::collections::BTreeMap;

use decider::{Decider, Values};
pub use deciders::mail_answers::*;
use runtime::event::*;
use serde_json::json;
use spira_store::lc_call::LcError;
use task_kernel::decide::{Decides, Wiring};
use task_kernel::watch_topics;

/// The decider on its own stream.
pub fn registration(pinned: &BTreeMap<String, String>) -> Registration {
    let values = Values::of(pinned.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    let config = Decide::configure(&values).unwrap_or_else(|e| panic!("{NAME}: {e}"));
    let wiring = Wiring {
        stream: STREAM,
        wake: TICK,
        state: STATE,
        heard: "mail.answers.heard",
        source: None,
    };
    Registration::new(NAME, Decides::new(Decide, config, wiring))
        .with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
}

pub fn boot() -> (&'static str, &'static str, EventKind) {
    ("mail.answers/boot", STREAM, EventKind::new(TICK, ""))
}

fn mail_prefix(mailbox: &str) -> String {
    format!("mail/{mailbox}")
}

/// The ledger directory under the run dir (`main.rs`'s `<SPIRA_RUN>/mail-reconcile`).
fn ledger(e: &impl crate::Host) -> std::path::PathBuf {
    ledger_under(e.run_dir())
}

/// The reply ledger under `run_dir`.
pub fn ledger_under(run_dir: &std::path::Path) -> std::path::PathBuf {
    run_dir.join("mail-reconcile")
}

/// The unread mail of each mailbox `readers` registers. `new/` is listed first, so a message
/// read as it moves to `cur/` is seen in one of the two.
fn unread(readers: &str, mail_root: &std::path::Path) -> Mailboxes {
    use mail::{maildir, message};
    mail::maildir::mailboxes(readers, mail_root)
        .into_iter()
        .map(|(mailbox, dir)| {
            let files = ["new", "cur"].iter().flat_map(|sub| maildir::sorted_entries(&dir.join(sub)));
            let messages = files.filter(|f| maildir::is_unread(f)).filter_map(|f| {
                let name = f.file_name()?.to_str()?;
                let id = name.split_once(":2,").map_or(name, |(id, _)| id).to_string();
                let text = String::from_utf8_lossy(&std::fs::read(&f).ok()?).into_owned();
                let header = |h: &str| message::header_ci_before_blank(&text, h);
                Some((id, json!({"from": header("from"), "subject": header("subject"), "kind": header("x-spira-kind"), "at": maildir::mtime_secs(&f)})))
            });
            (mailbox, messages.collect())
        })
        .collect()
}

/// The observe: the maildir and the ledger, read in-process. What `input` says was published
/// is handed to the publisher first, so a restarted process says it again.
pub fn observe(e: &(impl crate::Host + Needs), input: &str) -> Result<String, String> {
    let asked: ObserveIn =
        serde_json::from_str(input).map_err(|err| format!("{OBSERVE}: bad input: {err}"))?;
    for (mailbox, published) in asked.published {
        e.watch_track(&watch_topics::carried_under(
            &mail_prefix(&mailbox),
            published,
        ));
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let replies = if asked.mail_only {
        vec![]
    } else {
        mail::reconcile::pending(e.mail_root(), &ledger(e), now)
    };
    let snapshot = json!({ "replies": replies, "unread": unread(&asked.readers, e.mail_root()) });
    serde_json::to_string(&snapshot).map_err(|e| e.to_string())
}

/// Every act's runner, by `spec.name`: the mail library's own steps. Success answers
/// `key/step`; a failure is `key/step: why`, so the outcome marks the ledger.
pub fn run(e: &(impl crate::Host + Needs), spec: &runtime::EffectSpec) -> Result<String, String> {
    if spec.name == OBSERVE {
        return observe(e, &spec.input);
    }
    if spec.name == PUBLISH {
        return e.watch_publish(&spec.input);
    }
    let j: Job = serde_json::from_str(&spec.input).map_err(|e| e.to_string())?;
    let tag = format!("{}/{}", j.key, j.step);
    let bd = || -> Result<mail::bead::BdCli, String> {
        mail::bead::BdCli::configured(j.conn_retries.max(1))
    };
    let client = crate::lc(e);
    let lc = mail::lc::Routed {
        client: Ok(&client),
        unserved: &mail::lc::LcProgram,
    };
    let mut refused = false;
    let out = match spec.name.as_str() {
        NOTE => bd().and_then(|bd| {
            mail::bead::note(
                &bd,
                if j.step == "note-work" {
                    &j.work_bead
                } else {
                    &j.bead
                },
                &j.text,
            )
        }),
        CLOSE => bd().and_then(|bd| {
            match mail::bead::sendmail_close_bead(&bd, true, &j.bead, &j.kind, &j.para, &j.body) {
                Ok(_) => Ok(()),
                Err(_)
                    if mail::bead::bead_status(&bd, true, &j.bead).as_deref() == Some("closed") =>
                {
                    Ok(())
                }
                Err(LcError::Refused(_)) => {
                    refused = true;
                    Ok(())
                }
                Err(e) => Err(e.to_string()),
            }
        }),
        LIFT => mail::lc::lift_ask(
            &lc,
            &j.work_bead,
            mail::lc::Lift::Reply { message_id: &j.key },
            &j.actor,
        )
        .map_or(Ok(()), Err),
        ANSWER => mail::lc::answer_ask(&lc, &j.bead, &j.para, &j.actor, "mail", &j.key)
            .map_or(Ok(()), Err),
        other => Err(format!("{NAME}: no runner for {other}")),
    };
    out.map(|_| {
        if refused {
            format!("{}/close:refused", j.key)
        } else {
            tag.clone()
        }
    })
    .map_err(|why| format!("{tag}: {why}"))
}

const ROW_PARTS: &[runtime::rows::Part] = &[
    runtime::rows::Part::Map {
        name: "published",
        drop: &[],
    },
    runtime::rows::Part::Field("seq"),
];

/// Every mailbox `new/` and `cur/` under `mail_root` that exists now, and the root itself, so a
/// mailbox made later wakes the row; the readers' directories are named too.
pub fn watched(mail_root: &std::path::Path, readers: &str) -> Vec<std::path::PathBuf> {
    let mut dirs: Vec<std::path::PathBuf> = std::fs::read_dir(mail_root)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.extend(
        mail::maildir::mailboxes(readers, mail_root)
            .into_iter()
            .map(|(_, dir)| dir),
    );
    dirs.sort();
    dirs.dedup();
    let mut out: Vec<std::path::PathBuf> = dirs
        .iter()
        .flat_map(|d| ["new", "cur"].map(|sub| d.join(sub)))
        .collect();
    out.insert(0, mail_root.to_path_buf());
    out
}

// ---- the task's row ----

/// What this task needs of the host beyond the group's `Host`.
pub trait Needs: 'static {
    fn mail_root(&self) -> &std::path::Path;
    fn watch_publish(&self, input: &str) -> Result<String, String>;
}

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host + Needs> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::None,
        plane: runtime::Plane::Work,
        signal: &[],
        boot,
        cadence_ms: |s| task_kernel::decide::min_gap_ms::<Decide>(NAME, KEYS, s.task_config()),
        files,
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: None,
        effects: EFFECTS,
        runners: &[
            (OBSERVE, |e, _, s| run(e, s)),
            (NOTE, |e, _, s| run(e, s)),
            (CLOSE, |e, _, s| run(e, s)),
            (LIFT, |e, _, s| run(e, s)),
            (ANSWER, |e, _, s| run(e, s)),
            (PUBLISH, |e, _, s| run(e, s)),
        ],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |s| registration(&task_kernel::shape::pin(s, NAME, KEYS)),
    };
}

#[cfg(test)]
impl Needs for crate::tests::Nowhere {
    fn mail_root(&self) -> &std::path::Path {
        std::path::Path::new("")
    }
    fn watch_publish(&self, _: &str) -> Result<String, String> {
        unreachable!()
    }
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("mail.publish", runtime::pools::EffectClass::Host),
    ("mail.answers.answer", runtime::pools::EffectClass::Store),
    ("mail.answers.close", runtime::pools::EffectClass::Store),
    ("mail.answers.inbox", runtime::pools::EffectClass::Host),
    ("mail.answers.lift", runtime::pools::EffectClass::Store),
    ("mail.answers.mark", runtime::pools::EffectClass::Host),
    ("mail.answers.note", runtime::pools::EffectClass::Store),
    ("mail.answers.observe", runtime::pools::EffectClass::Store),
];

pub(crate) fn files(s: &impl task_kernel::Settings) -> Vec<std::path::PathBuf> {
    let config = s.task_config();
    watched(
        std::path::Path::new(config.get("SPIRA_MAIL").map_or("", String::as_str)),
        config.get(READERS_KEY).map_or("", String::as_str),
    )
}

