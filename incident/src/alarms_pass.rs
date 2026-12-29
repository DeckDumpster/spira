//! Mail delivered to a person: the primary path, then the mailbox fallback, each attempt recorded
//! with its outcome. It pages on no condition.

use std::path::{Path, PathBuf};

use runtime::ports::Clock;
use tsd::alarm::{Attempt, Outcome};

pub use incident_pure::alarms_pass::*;

pub const FROM: &str = "Alarms <alarms@spira>";
pub const CALLER: &str = "alarms";

/// The primary path: `mail send`, which files a tracking bead for an operator ask.
pub trait Primary {
    /// The id the alarm was delivered as.
    fn send(&self, m: &Message) -> Result<String, String>;
}

/// The fallback: a direct write into the mailbox.
pub trait Fallback {
    fn deliver(&self, m: &Message) -> Result<String, String>;
}

/// `mail_deliver` straight into `<mail_root>/<mailbox>`.
pub struct MaildirFallback {
    pub mail_root: PathBuf,
    pub mute: bool,
}

impl Fallback for MaildirFallback {
    fn deliver(&self, m: &Message) -> Result<String, String> {
        use mail::maildir;
        maildir::mailbox_valid(&m.mailbox)?;
        let dir = self.mail_root.join(&m.mailbox);
        maildir::mail_ensure(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let msgid = maildir::mint_msgid();
        let mut text = String::new();
        for (h, v) in [
            ("From", FROM),
            ("Subject", m.subject.as_str()),
            ("X-Spira-Kind", m.kind.as_str()),
            ("X-Spira-Default", m.default.as_str()),
        ] {
            if !v.is_empty() {
                text.push_str(&mail::message::header(h, v)?);
            }
        }
        text.push_str(&format!(
            "X-Spira-Delivery: fallback\nMessage-ID: <{msgid}@spira>\n\n{}\n",
            m.body
        ));
        let tmp = dir.join("tmp").join(&msgid);
        std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
        maildir::mail_deliver(&dir, &msgid, self.mute).map_err(|e| e.to_string())?;
        Ok(msgid)
    }
}

/// The primary path in-process: the same `send` the `mail` CLI runs.
pub struct MailPrimary {
    pub env: mail::env::Env,
    pub bd: mail::bead::BdCli,
}

impl Primary for MailPrimary {
    fn send(&self, m: &Message) -> Result<String, String> {
        let args = mail::cmds::SendArgs {
            mailbox: &m.mailbox,
            from: Some(FROM),
            subject: &m.subject,
            kind: &m.kind,
            default: &m.default,
            class: m.class.as_deref().unwrap_or(""),
            bead: "",
            urgent: false,
            digest: false,
            dry_run: false,
            requested_by: "",
        };
        let out = mail::cmds::send(&self.bd, &self.env, &args, m.body.clone())?;
        Ok(out.x_bead.unwrap_or_else(|| {
            out.delivered_path
                .file_name()
                .map(|f| f.to_string_lossy().into_owned())
                .unwrap_or_default()
        }))
    }
}

pub struct Ports<'a> {
    pub primary: &'a dyn Primary,
    pub fallback: &'a dyn Fallback,
    pub clock: &'a dyn Clock,
}

pub struct Config {
    /// Where the attempt records and the page state live.
    pub run_dir: PathBuf,
    pub host: String,
    /// False is the forced mode: the primary path alone, so a failure is seen as one.
    pub fallback: bool,
}

fn now_secs(p: &Ports) -> u64 {
    p.clock.now_ms() / 1000
}

/// One attempt through the primary path, then — unless the forced mode is on — the fallback;
/// each attempt recorded. The id it was delivered as, or why it reached no one.
#[allow(clippy::too_many_arguments)]
pub fn deliver(
    p: &Ports,
    cfg: &Config,
    caller: &str,
    kind: &str,
    reference: &str,
    m: &Message,
    fallback: bool,
) -> Result<String, String> {
    let record = |outcome: Outcome, message: Option<Message>| {
        let a = Attempt {
            at: now_secs(p),
            caller: caller.into(),
            kind: kind.into(),
            reference: reference.into(),
            outcome,
            message,
        };
        if let Err(e) = a.write(&cfg.run_dir, &cfg.host) {
            eprintln!("incident: alarm attempt not recorded: {e}");
        }
    };
    let reason = match p.primary.send(m) {
        Ok(id) if !id.trim().is_empty() => {
            record(Outcome::Delivered { id: id.clone() }, None);
            return Ok(id);
        }
        Ok(_) => "the primary path returned no id".to_string(),
        Err(e) => e,
    };
    record(
        Outcome::Failed {
            reason: reason.clone(),
        },
        Some(m.clone()),
    );
    if !fallback {
        return Err(reason);
    }
    match p.fallback.deliver(m) {
        Ok(id) => {
            record(Outcome::DeliveredFallback, None);
            Ok(id)
        }
        Err(e) => {
            let reason = format!("{reason}; fallback: {e}");
            record(
                Outcome::Failed {
                    reason: reason.clone(),
                },
                Some(m.clone()),
            );
            Err(reason)
        }
    }
}

/// The ports a page delivers through: the store, mail in-process with its mailbox fallback, the
/// wall clock.
pub struct Delivery {
    pub primary: MailPrimary,
    pub fallback: MaildirFallback,
    pub cfg: Config,
}

impl Delivery {
    /// Delivery through the mail environment `env` and the run directory.
    pub fn of(env: mail::env::Env, run_dir: &Path) -> Result<Delivery, String> {
        let bd = mail::bead::BdCli::configured(env.bd_conn_retries)?;
        let fallback = MaildirFallback {
            mail_root: env.mail_root.clone(),
            mute: env.mute,
        };
        let cfg = Config {
            run_dir: run_dir.to_path_buf(),
            host: crate::intake::hostname(),
            fallback: true,
        };
        Ok(Delivery {
            primary: MailPrimary { env, bd },
            fallback,
            cfg,
        })
    }
}

/// A page, `deliver`ed (primary, then the fallback), which records each attempt itself and
/// answers the ask it was filed as.
pub fn send(d: &Delivery, input: &str) -> Result<String, String> {
    let s: Send = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let ports = Ports {
        primary: &d.primary,
        fallback: &d.fallback,
        clock: &runtime::ports::WallClock,
    };
    deliver(
        &ports,
        &d.cfg,
        CALLER,
        &s.kind,
        &s.reference,
        &s.message,
        d.cfg.fallback,
    )
}
