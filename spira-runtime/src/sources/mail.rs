//! The real `mail.arrived` source (`tasks::g::mail_arrived`): watches on `<mailbox>/new` and
//! `<mailbox>/cur` per registered reader, a catch-up submit per mailbox already holding unread
//! mail, then one submit per wait that saw unread mail arrive. Replaces the watch half of
//! `spira/spira-mail-deliver.sh`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use runtime::host::Submit;
use runtime::sources::on_pool;
use tokio::sync::mpsc;

use super::watch::Watch;
use crate::tasks::g::mail_arrived::Arrived;

/// How long the source backs off after its watch fails.
const BACKOFF: Duration = Duration::from_millis(500);

/// The mailboxes [`mail::maildir::reader_mailboxes`] names in `readers`, each with its
/// directory under `mail_root`.
pub fn mailboxes(readers: &str, mail_root: &Path) -> Vec<(String, PathBuf)> {
    mail::maildir::reader_mailboxes(readers)
        .into_iter()
        .map(|m| (m.clone(), mail_root.join(m)))
        .collect()
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tvouois)]
    #[test]
    fn the_registered_readers_name_the_mailboxes_and_nothing_else() {
        let got = mailboxes(
            "# readers\nconcierge=\n\nops = wake ops\nconcierge=again\nbroken\n",
            Path::new("m"),
        );
        assert_eq!(
            got,
            vec![
                ("concierge".to_string(), PathBuf::from("m/concierge")),
                ("ops".to_string(), PathBuf::from("m/ops"))
            ]
        );
    }

    #[test_id(txy6bdd)]
    #[test]
    fn the_kind_header_is_read_from_the_headers_only() {
        assert_eq!(
            kind_of("From: x\nX-Spira-Kind: event\n\nbody").as_deref(),
            Some("event")
        );
        assert_eq!(kind_of("x-spira-kind:note\n\n").as_deref(), Some("note"));
        assert_eq!(
            kind_of("From: x\n\nX-Spira-Kind: event\n"),
            None,
            "a body line is not a header"
        );
    }

    /// A watch that says when the source first waits: by then every mailbox is added and caught up.
    struct Waiting {
        inner: crate::sources::watch::ListingWatch,
        first_wait: Option<tokio::sync::oneshot::Sender<()>>,
    }

    impl Watch for Waiting {
        fn add(&mut self, dir: &Path) -> Result<(), String> {
            self.inner.add(dir)
        }

        fn changed(&mut self) -> crate::sources::watch::Changed<'_> {
            if let Some(tx) = self.first_wait.take() {
                let _ = tx.send(());
            }
            self.inner.changed()
        }
    }

    #[test_id(t8n3n4g)]
    #[tokio::test]
    async fn a_delivery_after_the_catch_up_is_submitted_with_its_kind() {
        let dir = testkit::TempDir::new("mail-arrived-live");
        let new = dir.path().join("ops/new");
        std::fs::create_dir_all(&new).unwrap();
        let (tx, mut rx) = mpsc::channel(4);
        let boxes = vec![("ops".to_string(), dir.path().join("ops"))];
        let (waiting_tx, waiting) = tokio::sync::oneshot::channel();
        let watch = Waiting {
            inner: crate::sources::watch::ListingWatch::default(),
            first_wait: Some(waiting_tx),
        };
        let h = tokio::spawn(async move { run(&boxes, Box::new(watch), tx).await });
        waiting.await.expect("the source caught up and waits");
        let staged = dir.path().join("m1.staged");
        std::fs::write(&staged, "X-Spira-Kind: event\n\nhi\n").unwrap();
        std::fs::rename(&staged, new.join("m1")).unwrap();
        let got = rx.recv().await.expect("the arrival");
        drop(rx);
        h.await.unwrap();
        assert_eq!(
            got.id, "mail.arrived/ops/1",
            "no catch-up for an empty mailbox, so this is the first"
        );
        assert_eq!(
            crate::tasks::g::mail_arrived::Arrived::from_event_kind(&got.kind),
            Some(Arrived {
                mailbox: "ops".into(),
                kind_event: true
            })
        );
    }

    /// A mailbox `ops` with `new/` and `cur/`, in a scratch directory.
    fn full_mailbox(tag: &str) -> (testkit::TempDir, PathBuf) {
        let dir = testkit::TempDir::new(tag);
        let ops = dir.path().join("ops");
        mail::maildir::mail_ensure(&ops).unwrap();
        (dir, ops)
    }

    /// Writes a mail of `kind` beside the mailbox and renames it to `to`, as a delivery does.
    fn file_mail(ops: &Path, to: &str, kind: &str) {
        let staged = ops.join("staged");
        std::fs::write(&staged, format!("X-Spira-Kind: {kind}\n\nhi\n")).unwrap();
        std::fs::rename(&staged, ops.join(to)).unwrap();
    }

    /// Runs the source over `ops` on the listing watch, resolving the receiver at its first wait.
    fn start(
        ops: &Path,
    ) -> (
        mpsc::Receiver<Submit>,
        tokio::sync::oneshot::Receiver<()>,
        tokio::task::JoinHandle<()>,
    ) {
        let (tx, rx) = mpsc::channel(4);
        let boxes = vec![("ops".to_string(), ops.to_path_buf())];
        let (waiting_tx, waiting) = tokio::sync::oneshot::channel();
        let watch = Waiting {
            inner: crate::sources::watch::ListingWatch::default(),
            first_wait: Some(waiting_tx),
        };
        let h = tokio::spawn(async move { run(&boxes, Box::new(watch), tx).await });
        (rx, waiting, h)
    }

    fn assert_arrival(got: &Submit, id: &str, kind_event: bool) {
        assert_eq!(got.id, id);
        assert_eq!(
            Arrived::from_event_kind(&got.kind),
            Some(Arrived {
                mailbox: "ops".into(),
                kind_event
            })
        );
    }

    #[test_id(tuu9rwz)]
    #[tokio::test]
    async fn unflagged_mail_already_in_cur_is_caught_up_with_its_kind() {
        let (_dir, ops) = full_mailbox("mail-arrived-cur-catch-up");
        file_mail(&ops, "cur/m1:2,", "event");
        let (mut rx, waiting, h) = start(&ops);
        // The catch-up is sent before the first wait, so an empty channel there means none.
        waiting.await.expect("the source caught up and waits");
        let got = rx.try_recv().expect("the catch-up submit");
        drop(rx);
        h.await.unwrap();
        assert_arrival(&got, "mail.arrived/ops/1", true);
    }

    #[test_id(tzxeous)]
    #[tokio::test]
    async fn unflagged_mail_arriving_in_cur_is_submitted_with_its_kind() {
        let (_dir, ops) = full_mailbox("mail-arrived-cur-live");
        let (mut rx, waiting, h) = start(&ops);
        waiting.await.expect("the source caught up and waits");
        file_mail(&ops, "cur/m1", "event");
        let got = tokio::time::timeout(Duration::from_secs(10), rx.recv()).await;
        drop(rx);
        h.await.unwrap();
        assert_arrival(
            &got.expect("a submit for the arrival in cur/")
                .expect("the source runs"),
            "mail.arrived/ops/1",
            true,
        );
    }

    #[test_id(thom2q8)]
    #[tokio::test]
    async fn a_rename_into_cur_carrying_seen_submits_nothing() {
        let (_dir, ops) = full_mailbox("mail-arrived-cur-seen");
        let (mut rx, waiting, h) = start(&ops);
        waiting.await.expect("the source caught up and waits");
        file_mail(&ops, "new/m1", "note");
        assert_arrival(
            &rx.recv().await.expect("the first delivery"),
            "mail.arrived/ops/1",
            false,
        );
        std::fs::rename(ops.join("new/m1"), ops.join("cur/m1:2,S")).unwrap();
        file_mail(&ops, "new/m2", "event");
        let got = rx.recv().await.expect("the second delivery");
        let extra = rx.try_recv();
        drop(rx);
        h.await.unwrap();
        assert_arrival(&got, "mail.arrived/ops/2", true);
        assert!(extra.is_err(), "the seen rename submitted nothing");
    }

    #[test_id(tcvvj1y)]
    #[tokio::test]
    async fn seen_mail_already_in_cur_is_not_caught_up() {
        let (_dir, ops) = full_mailbox("mail-arrived-cur-seen-catch-up");
        file_mail(&ops, "cur/m0:2,S", "event");
        let (mut rx, waiting, h) = start(&ops);
        waiting.await.expect("the source caught up and waits");
        let caught_up = rx.try_recv();
        file_mail(&ops, "new/m1", "note");
        let got = rx.recv().await.expect("the delivery");
        drop(rx);
        h.await.unwrap();
        assert!(caught_up.is_err(), "seen mail submitted nothing");
        assert_arrival(&got, "mail.arrived/ops/1", false);
    }
}
