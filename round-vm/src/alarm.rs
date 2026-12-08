//! The outage alarm (G6). Deciding WHEN to alarm (once per outage) is the pool's job; this
//! only delivers one.

use spira_config::bounded::Counted as _;
use std::io::Write;
use std::path::PathBuf;
use std::process::Stdio;

pub trait Alarm {
    fn raise(&self, reason: &str);
}

/// Mails through the harness's own `mail send` (a subprocess, never reimplemented),
/// invoked by name on the launcher's PATH (sp-gypjk); `mail` is a field only so a unit test
/// can hand in a recorder.
pub struct MailAlarm {
    pub mail: PathBuf,
    pub mailbox: String,
    pub retry_secs: u64,
}

pub fn alarm_body(reason: &str, retry_secs: u64) -> String {
    format!("## Alert\nround-vm: {reason}\n\nThe round has not started; retrying every {retry_secs}s.\n")
}

impl Alarm for MailAlarm {
    fn raise(&self, reason: &str) {
        eprintln!("round-vm: outage: {reason}");
        let mail = &self.mail;
        let child = crate::procs::command(mail)
            .arg("send")
            .arg(&self.mailbox)
            .arg("--from")
            .arg("Round VM <round-vm@spira>")
            .arg("--subject")
            .arg(format!("round VM outage: {reason}"))
            .arg("--kind")
            .arg("alert")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .counted()
            .spawn();
        match child {
            Ok(mut c) => {
                if let Some(mut si) = c.stdin.take() {
                    let _ = si.write_all(alarm_body(reason, self.retry_secs).as_bytes());
                }
                let _ = c.wait();
            }
            Err(e) => eprintln!("round-vm: cannot run {}: {e}", mail.display()),
        }
    }
}
