//! Answering, listing and reading mail costs the same however much archived mail there is.

use std::fs;
use std::path::Path;

use crate::env::Env;
use crate::{cmds, maildir, reconcile, sendmail};

const ARCHIVED: usize = 20_000;
const BOUND: usize = 8;

fn env(root: &Path) -> Env {
    Env {
        mail_root: root.join("mail"),
        kinds_dir: root.join("kinds"),
        index_file: root.join("index"),
        mute: false,
        loom_budget_ms: 1000,
        repeat_window_s: 0,
        tidy_fresh_s: 0,
        id_prefix: "sp".into(),
        ask_label: "needs-ops".into(),
        db: "db".into(),
        bd_conn_retries: 0,
        operator_actor: "op".into(),
        run_dir: root.join("run"),
        home: root.to_path_buf(),
        mail_from: None,
        lint_considered: None,
        repeat_considered: None,
        operator_considered: None,
        statute_guards: String::new(),
        statute_dir: std::path::PathBuf::new(),
        statute_considered: None,
        allow_blocking: false,
        bead_id: None,
        lock_timeout_ms: 1000,
        condition: None,
    }
}

fn deliver(root: &Path, mailbox: &str, name: &str, id: &str, subject: &str) {
    let dir = root.join(mailbox);
    maildir::mail_ensure(&dir).unwrap();
    let text = format!(
        "From: Builder <builder@spira>\nSubject: {subject}\nX-Spira-Kind: question\nMessage-ID: <{id}>\n\nq\n"
    );
    fs::write(dir.join("tmp").join(name), text).unwrap();
    maildir::mail_deliver(&dir, name, false).unwrap();
}

fn reply(id: &str, to: &str) -> String {
    format!("From: Operator <operator@spira>\nSubject: Re: q\nMessage-ID: <{id}@spira>\nIn-Reply-To: <{to}>\n\nyes\n")
}

fn opened_by<T>(f: impl FnOnce() -> T) -> (T, usize) {
    let before = maildir::opened();
    let out = f();
    (out, maildir::opened() - before)
}

#[test_id(tm2k0a7)]
#[test]
fn no_mail_verb_opens_files_in_proportion_to_the_archive() {
    let t = testkit::TempDir::new("mail-scale");
    let e = env(t.path());
    let root = e.mail_root.clone();
    maildir::mail_ensure(&root.join("archive")).unwrap();
    let aged =
        std::time::SystemTime::now() - std::time::Duration::from_secs(reconcile::WINDOW_S + 3600);
    for n in 0..ARCHIVED {
        let name = format!("17000{n}.{n}.1:2,S");
        let id = format!("17000{n}.{n}.1@spira");
        let path = root.join("archive/cur").join(&name);
        fs::write(
            &path,
            format!("From: B <b@spira>\nSubject: old {n}\nMessage-ID: <{id}>\n\nq\n"),
        )
        .unwrap();
        fs::File::open(&path).unwrap().set_modified(aged).unwrap();
    }
    deliver(&root, "operator", "open1", "open1@spira", "open");
    deliver(&root, "operator", "open2", "open2@spira", "open two");
    deliver(
        &root,
        "archive",
        &maildir::name_of_id("x@other"),
        "x@other",
        "foreign",
    );
    let state = t.path().join("state");

    let (out, n) =
        opened_by(|| sendmail::sendmail(t.path(), &root, false, &reply("a1", "open1@spira")));
    assert!(out.unwrap().answered.unwrap().original.is_some());
    assert!(n <= BOUND, "reply to an open mail opened {n}");

    let (out, n) = opened_by(|| {
        sendmail::sendmail(t.path(), &root, false, &reply("a2", "17000500.500.1@spira"))
    });
    assert!(out.unwrap().answered.unwrap().original.is_some());
    assert!(n <= BOUND, "reply to an archived mail opened {n}");

    let (out, n) =
        opened_by(|| sendmail::sendmail(t.path(), &root, false, &reply("a3", "nobody@other")));
    assert!(out.unwrap().answered.unwrap().original.is_none());
    assert!(n <= BOUND, "reply to an unknown id opened {n}");

    let (found, n) = opened_by(|| sendmail::find_message_by_id(&root, "x@other"));
    assert!(
        found.is_some() && n == 0,
        "a foreign id is found by name, opened {n}"
    );

    let (listed, n) = opened_by(|| cmds::list(&e, "operator", false).unwrap());
    assert!(listed.lines().count() >= 2);
    assert_eq!(
        n,
        listed.lines().count(),
        "list opens each listed mail once"
    );

    let (_, n) = opened_by(|| cmds::read_cmd(&e, "operator", None).unwrap());
    assert!(n <= BOUND, "read opened {n}");

    let (_, n) = opened_by(|| cmds::done(&e, "operator", "open1", None).unwrap());
    assert!(n <= BOUND, "done opened {n}");

    let (seen, n) = opened_by(|| crate::tidy::scan(&root, "operator").unwrap());
    assert_eq!(
        n,
        seen.len(),
        "the tidy scan opens only the mailbox it tidies"
    );

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let (pending, n) = opened_by(|| reconcile::pending(&root, &state, now));
    assert!(!pending.is_empty());
    assert!(n <= BOUND + 3 * pending.len(), "pending opened {n}");

    let bd = crate::bead::fake::FakeBd::new(vec![crate::bead::BdOut::ok("[]")]);
    let keep_s = 86_400;
    let (_, n) = opened_by(|| crate::tidy::prune(&root, &t.path().join("index"), keep_s, now, &bd));
    assert!(n <= crate::tidy::PRUNE_BATCH, "prune opened {n}");
}
