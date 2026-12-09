//! The real `mail.arrived` source (`tasks_cockpit::mail_arrived`): watches on `<mailbox>/new` and
//! `<mailbox>/cur` per registered reader, a catch-up submit per mailbox already holding unread
//! mail, then one submit per wait that saw unread mail arrive. Replaces the watch half of
//! `spira/spira-mail-deliver.sh`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use runtime::host::Submit;
use runtime::sources::on_pool;
use tokio::sync::mpsc;

use super::watch::Watch;
use runtime::sources::{Running, Source};
use tasks_cockpit::mail_arrived::{Arrived, NAME};

/// How long the source backs off after its watch fails.
const BACKOFF: Duration = Duration::from_millis(500);

/// The real source: one watch per registered mailbox directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MailArrived {
    pub mailboxes: Vec<(String, PathBuf)>,
}

impl Source for MailArrived {
    fn name(&self) -> &str {
        NAME
    }

    fn run(self: Box<Self>, tx: mpsc::Sender<Submit>) -> Running {
        Box::pin(async move {
            if tx.is_closed() {
                return;
            }
            match super::watch::platform() {
                Ok(watch) => run(&self.mailboxes, watch, tx).await,
                Err(e) => {
                    let _ = runtime::sources::on_pool(
                        NAME,
                        std::sync::Arc::new(move || eprintln!("spira-runtime: source {NAME}: {e}")),
                    )
                    .await;
                }
            }
        })
    }
}

pub use mail::maildir::mailboxes;

/// A message's `X-Spira-Kind` header, from the headers before the first blank line.
fn kind_of(text: &str) -> Option<String> {
    text.lines()
        .take_while(|l| !l.trim().is_empty())
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim()
                .eq_ignore_ascii_case("x-spira-kind")
                .then(|| v.trim().to_string())
        })
}

/// Whether any of `files` is a machine `--kind event` mail (the script's settle rule).
fn any_event(files: &[PathBuf]) -> bool {
    files.iter().any(|f| {
        std::fs::read_to_string(f)
            .ok()
            .and_then(|t| kind_of(&t))
            .is_some_and(|k| k == "event")
    })
}

async fn say(what: String) {
    let _ = on_pool(
        "mail.arrived",
        Arc::new(move || eprintln!("spira-runtime: source mail.arrived: {what}")),
    )
    .await;
}

async fn send(
    tx: &mpsc::Sender<Submit>,
    seq: &mut BTreeMap<String, u64>,
    mailbox: &str,
    kind_event: bool,
) -> bool {
    let n = seq.entry(mailbox.to_string()).or_default();
    *n += 1;
    tx.send(
        Arrived {
            mailbox: mailbox.to_string(),
            kind_event,
        }
        .submit(*n),
    )
    .await
    .is_ok()
}

async fn event_among(files: Vec<PathBuf>) -> bool {
    on_pool("mail.arrived", Arc::new(move || any_event(&files)))
        .await
        .unwrap_or(false)
}

async fn add(watch: &Arc<tokio::sync::Mutex<Box<dyn Watch>>>, dir: PathBuf) -> Result<(), String> {
    let watch = watch.clone();
    on_pool(
        "mail.arrived",
        Arc::new(move || watch.blocking_lock().add(&dir)),
    )
    .await
    .map_err(|e| e.to_string())?
}

/// Runs the source over `mailboxes` on `watch` until `tx` closes. A mailbox whose `new/` cannot
/// be watched is said once on stderr and left out; the rest are still watched. One whose `cur/`
/// cannot be watched is said once and keeps its `new/`. A full channel holds this source at its
/// send; arrivals wait in the watch.
pub async fn run(mailboxes: &[(String, PathBuf)], watch: Box<dyn Watch>, tx: mpsc::Sender<Submit>) {
    if tx.is_closed() {
        return;
    }
    let watch = Arc::new(tokio::sync::Mutex::new(watch));
    let mut seq: BTreeMap<String, u64> = BTreeMap::new();
    let mut by_dir: BTreeMap<PathBuf, String> = BTreeMap::new();
    for (mailbox, dir) in mailboxes {
        let (new, cur) = (dir.join("new"), dir.join("cur"));
        if let Err(e) = add(&watch, new.clone()).await {
            say(format!("{mailbox}: not watched: {e}")).await;
            continue;
        }
        by_dir.insert(new, mailbox.clone());
        match add(&watch, cur.clone()).await {
            Ok(()) => {
                by_dir.insert(cur, mailbox.clone());
            }
            Err(e) => say(format!("{mailbox}: cur/ not watched: {e}")).await,
        }
        let files = {
            let dir = dir.clone();
            on_pool(
                "mail.arrived",
                Arc::new(move || mail::maildir::unread_entries(&dir)),
            )
            .await
            .unwrap_or_default()
        };
        if !files.is_empty() {
            let kind_event = event_among(files).await;
            if !send(&tx, &mut seq, mailbox, kind_event).await {
                return;
            }
        }
    }
    let mut watch = watch.lock().await;
    loop {
        let changed = tokio::select! {
            _ = tx.closed() => return,
            c = watch.changed() => c,
        };
        let changed = match changed {
            Ok(c) => c,
            Err(e) => {
                say(e).await;
                tokio::time::sleep(BACKOFF).await; // clock-safe: backs off a failing watch on the source's own task
                continue;
            }
        };
        for (dir, files) in changed {
            let Some(mailbox) = by_dir.get(&dir) else {
                continue;
            };
            let unread: Vec<PathBuf> = files
                .iter()
                .map(|f| dir.join(&f.name))
                .filter(|p| mail::maildir::is_unread(p))
                .collect();
            if unread.is_empty() {
                continue;
            }
            let kind_event = event_among(unread).await;
            if !send(&tx, &mut seq, mailbox, kind_event).await {
                return;
            }
        }
    }
}

