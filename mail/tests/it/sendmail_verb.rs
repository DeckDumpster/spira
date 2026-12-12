//! The `mail sendmail` verb is the subject (the binary-spawning exception): its stdout line is
//! printed by `main`, which no in-process call reaches.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

#[test_id(tosutr0)]
#[test]
fn the_verb_prints_one_line_naming_the_mailbox_and_the_unmatched_id() {
    let t = testkit::TempDir::new("mail-sendmail-verb");
    let over = t.path().join("over.toml");
    std::fs::write(
        &over,
        format!(
            "[spira]\nmail = \"{0}/mail\"\nrun = \"{0}/run\"\nmail_mute = false\n",
            t.path().display()
        ),
    )
    .unwrap();
    let base = t.path().join("base.toml");
    std::fs::write(&base, spira_config::process::complete_fixture_text()).unwrap();
    let home = spira_config::resolve::locate_home_for_process().unwrap();
    let mut child = Command::new(testkit::bin_exe("mail"))
        .arg("sendmail")
        .env_clear()
        .env("HOME", t.path())
        .env("PATH", system_paths::USR_BIN)
        .env("SPIRA_HOME", &home)
        .env("SPIRA_RELEASE", home.parent().unwrap())
        .env(
            "SPIRA_TOML",
            format!("{}:{}", base.display(), over.display()),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"From: A <a@spira>\nSubject: s\nIn-Reply-To: <nosuch@spira>\n\nb\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "delivered to concierge; In-Reply-To <nosuch@spira> matches no mail: no bead changes\n"
    );
    assert_eq!(
        std::fs::read_dir(t.path().join("mail/concierge/new"))
            .unwrap()
            .count(),
        1
    );
}

struct Verb {
    t: testkit::TempDir,
}

impl Verb {
    fn new() -> Verb {
        let t = testkit::TempDir::new("mail-sendmail-verb");
        std::fs::write(
            t.path().join("over.toml"),
            format!(
                "[spira]\nmail = \"{0}/mail\"\nrun = \"{0}/run\"\nmail_mute = false\n",
                t.path().display()
            ),
        )
        .unwrap();
        std::fs::write(
            t.path().join("base.toml"),
            spira_config::process::complete_fixture_text(),
        )
        .unwrap();
        Verb { t }
    }

    fn mail_root(&self) -> PathBuf {
        self.t.path().join("mail")
    }

    fn run(&self, args: &[&str], stdin: &str) -> Output {
        let home = spira_config::resolve::locate_home_for_process().unwrap();
        let mut child = Command::new(testkit::bin_exe("mail"))
            .arg("sendmail")
            .args(args)
            .env_clear()
            .env("HOME", self.t.path())
            .env("PATH", system_paths::USR_BIN)
            .env("SPIRA_HOME", &home)
            .env("SPIRA_RELEASE", home.parent().unwrap())
            .env(
                "SPIRA_TOML",
                format!(
                    "{}:{}",
                    self.t.path().join("base.toml").display(),
                    self.t.path().join("over.toml").display()
                ),
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // A refusal exits without reading stdin.
        let _ = child.stdin.take().unwrap().write_all(stdin.as_bytes());
        child.wait_with_output().unwrap()
    }

    /// Every message in every mailbox's `new/` and `cur/`.
    fn delivered(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for mbox in std::fs::read_dir(self.mail_root())
            .into_iter()
            .flatten()
            .flatten()
        {
            for sub in ["new", "cur"] {
                for f in std::fs::read_dir(mbox.path().join(sub))
                    .into_iter()
                    .flatten()
                    .flatten()
                {
                    out.push(f.path());
                }
            }
        }
        out
    }

    fn only_delivery_to(&self, mailbox: &str) -> String {
        let all = self.delivered();
        assert_eq!(all.len(), 1, "{all:?}");
        assert!(
            all[0].starts_with(self.mail_root().join(mailbox)),
            "{all:?}"
        );
        std::fs::read_to_string(&all[0]).unwrap()
    }
}

fn stdout(out: &Output) -> String {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test_id(t3n2woi)]
#[test]
fn a_body_answering_with_the_flags_is_a_reply_the_next_pass_lifts() {
    let v = Verb::new();
    let id = "<1.0.1@spira>";
    let concierge = v.mail_root().join("concierge");
    mail::maildir::mail_ensure(&concierge).unwrap();
    std::fs::write(
        concierge.join("cur").join("1.0.1:2,S"),
        format!("From: Builder <builder@spira>\nSubject: May I?\nX-Spira-Kind: question\nX-Spira-Work-Bead: sp-work1\nMessage-ID: {id}\n\nq\n"),
    )
    .unwrap();

    let out = v.run(
        &[
            "--from",
            "Concierge <concierge@spira>",
            "--to",
            "builder",
            "--in-reply-to",
            id,
        ],
        "Go ahead.\n",
    );

    assert_eq!(
        stdout(&out),
        format!("delivered to builder; answers {id} (work bead sp-work1): the next mail.answers pass notes the answer and lifts its ask hold\n")
    );
    let sent: Vec<PathBuf> = v
        .delivered()
        .into_iter()
        .filter(|p| p.starts_with(v.mail_root().join("builder")))
        .collect();
    assert_eq!(sent.len(), 1, "{sent:?}");
    let text = std::fs::read_to_string(&sent[0]).unwrap();
    let (headers, body) = mail::message::split_headers_body(&text);
    let header = |n| mail::message::header_ci_before_blank(headers, n);
    assert_eq!(header("in-reply-to"), id, "{text}");
    assert_eq!(header("from"), "Concierge <concierge@spira>", "{text}");
    assert!(!header("message-id").is_empty(), "{text}");
    assert_eq!(body, "Go ahead.\n");

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let pending = mail::reconcile::pending(&v.mail_root(), &v.t.path().join("ledger"), now);
    assert_eq!(pending.len(), 1, "{pending:?}");
    assert_eq!(pending[0].orig.as_ref().unwrap().work_bead, "sp-work1");
    assert_eq!(pending[0].actor, "concierge");
}

#[test_id(tfvyxrt)]
#[test]
fn a_message_answering_nothing_says_it_lifts_no_hold() {
    let v = Verb::new();
    let out = v.run(&["--to", "builder"], "Go ahead.\n");
    assert_eq!(
        stdout(&out),
        "delivered to builder; answers nothing: no ask hold is lifted\n"
    );
    let text = v.only_delivery_to("builder");
    assert!(
        !mail::message::header_ci_before_blank(&text, "message-id").is_empty(),
        "{text}"
    );
    assert!(text.ends_with("\n\nGo ahead.\n"), "{text}");
}

#[test_id(tis2dmn)]
#[test]
fn a_complete_message_is_delivered_byte_for_byte() {
    let v = Verb::new();
    let raw = "From: A <a@spira>\r\nSubject: s\r\nIn-Reply-To: <nosuch@spira>\r\nMessage-ID: <2.0.1@spira>\r\n\r\nb\r\n";
    stdout(&v.run(&[], raw));
    assert_eq!(v.only_delivery_to("concierge"), raw);
}

#[test_id(t58w0ub)]
#[test]
fn an_argument_the_verb_does_not_serve_is_refused_and_nothing_is_delivered() {
    let v = Verb::new();
    let out = v.run(&["--bogus", "x"], "Go ahead.\n");
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    for word in ["--bogus", "--to", "--check", "--from", "--in-reply-to"] {
        assert!(err.contains(word), "{word}: {err}");
    }
    assert!(v.delivered().is_empty());
}

#[test_id(txic9en)]
#[test]
fn a_flag_that_contradicts_the_stdin_header_is_refused_naming_both_values() {
    let v = Verb::new();
    let out = v.run(
        &["--in-reply-to", "<flag@spira>"],
        "In-Reply-To: <stdin@spira>\n\nb\n",
    );
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("<flag@spira>"), "{err}");
    assert!(err.contains("<stdin@spira>"), "{err}");
    assert!(v.delivered().is_empty());
}

#[test_id(tv1su4b)]
#[test]
fn a_flag_with_no_value_or_given_twice_is_refused_and_nothing_is_delivered() {
    let v = Verb::new();
    for args in [
        &["--in-reply-to", "--to", "builder"][..],
        &["--to", "builder", "--to", "concierge"][..],
    ] {
        let out = v.run(args, "Go ahead.\n");
        assert!(!out.status.success(), "{args:?}");
        assert!(v.delivered().is_empty(), "{args:?}");
    }
}
