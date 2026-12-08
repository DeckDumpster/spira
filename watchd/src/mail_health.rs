//! The aged-unread check over every registered mailbox, run in the
//! scheduler's process. Exit 0: nothing to report. 1: mailed. 3: could not check.
//!
//! State under `$SPIRA_RUN/mail-health/<name>` holds what was last mailed; the `mail.tidy` task reads it
//! through [`mail::tidy::mail_health_raised`] to end an alarm whose state is gone.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const FROM: &str = "Mail health <health@spira>";
const RETIRED_OUTBOUND_STATE: &str = "outbound";

pub struct Config {
    pub mail_root: PathBuf,
    pub run_dir: PathBuf,
    pub readers: Vec<String>,
    pub unread_age_s: u64,
}

impl Config {
    pub fn load() -> Result<Config, String> {
        Config::load_from(&spira_config::process::cfg)
    }

    fn load_from(cfg: &dyn Fn(&str) -> Result<String, String>) -> Result<Config, String> {
        Ok(Config {
            mail_root: PathBuf::from(cfg("SPIRA_MAIL")?),
            run_dir: PathBuf::from(cfg("SPIRA_RUN")?),
            readers: mail::maildir::reader_mailboxes(&cfg("SPIRA_MAIL_READERS")?),
            unread_age_s: spira_config::process::parse_declared(
                "SPIRA_MAIL_UNREAD_AGE",
                &cfg("SPIRA_MAIL_UNREAD_AGE")?,
            )?,
        })
    }

    fn state_dir(&self) -> PathBuf {
        self.run_dir.join("mail-health")
    }
}

pub trait Mailer {
    fn send(&self, subject: &str, condition: &str, body: &str) -> Result<(), String>;
}

/// The operator mail, sent in process through the `mail` library.
pub struct LibMailer;

impl Mailer for LibMailer {
    fn send(&self, subject: &str, condition: &str, body: &str) -> Result<(), String> {
        let env = mail::env::Env::load()?;
        let bd = mail::bead::BdCli::configured(env.bd_conn_retries)?;
        alert(&bd, env, subject, condition, body)
    }
}

fn alert(
    bd: &dyn mail::bead::Bd,
    mut env: mail::env::Env,
    subject: &str,
    condition: &str,
    body: &str,
) -> Result<(), String> {
    env.condition = Some(condition.to_string());
    env.operator_considered = Some("mail-health alerts the operator about unread mailboxes".into());
    env.repeat_considered = Some("mail-health has own dedup".into());
    mail::maildir::mailbox_valid("operator")?;
    let args = mail::cmds::SendArgs {
        mailbox: "operator",
        from: Some(FROM),
        subject,
        kind: "alert",
        default: "",
        class: "",
        bead: "",
        urgent: false,
        digest: false,
        dry_run: false,
        requested_by: "",
    };
    mail::cmds::send_recorded(bd, &env, &args, body.to_string()).map(|_| ())
}

/// The check as production runs it: mail sent in process.
pub fn run() -> i32 {
    match Config::load() {
        Ok(cfg) => check(&cfg, &LibMailer),
        Err(e) => {
            eprintln!("mail-health: {e}");
            3
        }
    }
}

pub fn check(cfg: &Config, mailer: &dyn Mailer) -> i32 {
    let (mut found, mut err) = (false, false);
    let _ = std::fs::remove_file(cfg.state_dir().join(RETIRED_OUTBOUND_STATE));
    for mailbox in &cfg.readers {
        match mailbox_pass(cfg, mailer, mailbox) {
            Pass::Quiet => {}
            Pass::Mailed => found = true,
            Pass::Failed => err = true,
        }
    }
    if err {
        3
    } else if found {
        1
    } else {
        0
    }
}

pub struct Inputs {
    /// Moves with the stats and listings [`check`] reads.
    pub fingerprint: String,
    /// Ascending: the second at which each unread mailbox's oldest message reaches the age.
    pub due: Vec<u64>,
}

/// No process is started and nothing is mailed.
pub fn inputs(cfg: &Config) -> Inputs {
    let mut seen = String::new();
    let mut due = vec![];
    for mailbox in &cfg.readers {
        let unread = unread_mail(cfg, mailbox);
        seen.push_str(&format!("{mailbox} {unread:?}\n"));
        if let Some((_, Some(oldest))) = unread {
            due.push(oldest.saturating_add(cfg.unread_age_s));
        }
    }
    due.sort_unstable();
    Inputs {
        fingerprint: crate::notify::fingerprint(&seen),
        due,
    }
}

/// A mailbox's unread count and oldest unread mtime; `None` when it cannot be read.
fn unread_mail(cfg: &Config, mailbox: &str) -> Option<(usize, Option<u64>)> {
    let dir = cfg.mail_root.join(mailbox);
    if mail::maildir::mailbox_valid(mailbox).is_err() || !mail::maildir::mailbox_exists(&dir) {
        return None;
    }
    let unread = mail::maildir::unread_entries(&dir);
    Some((
        unread.len(),
        unread.iter().map(|p| mail::maildir::mtime_secs(p)).min(),
    ))
}

enum Pass {
    Quiet,
    Mailed,
    Failed,
}

fn mailbox_pass(cfg: &Config, mailer: &dyn Mailer, mailbox: &str) -> Pass {
    let state = cfg.state_dir().join(mailbox);
    let Some((count, oldest)) = unread_mail(cfg, mailbox) else {
        eprintln!("mail-health: mailbox {mailbox} cannot be read");
        return Pass::Failed;
    };
    let Some(oldest) = oldest else {
        let _ = std::fs::remove_file(&state);
        return Pass::Quiet;
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let age = now.saturating_sub(oldest);
    if age < cfg.unread_age_s || read_state(&state).as_deref() == Some(oldest.to_string().as_str())
    {
        return Pass::Quiet;
    }
    let body = format!("## Alert\n{mailbox} is not reading its mail ({count} message(s), oldest {} minutes unread).\n", age / 60);
    if let Err(e) = mailer.send(
        &format!("{mailbox} is not reading its mail"),
        &format!("mail-health:{mailbox}"),
        &body,
    ) {
        eprintln!("mail-health: could not mail the operator about {mailbox}: {e}");
        return Pass::Failed;
    }
    write_state(&state, &oldest.to_string());
    Pass::Mailed
}

fn read_state(path: &Path) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.lines().next().unwrap_or_default().to_string())
}

fn write_state(path: &Path, value: &str) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(path, format!("{value}\n"));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::fs;
    use std::time::Duration;

    #[derive(Default)]
    struct Outbox(RefCell<Vec<(String, String)>>, bool);

    impl Mailer for Outbox {
        fn send(&self, subject: &str, condition: &str, _body: &str) -> Result<(), String> {
            if self.1 {
                return Err("mail refused".into());
            }
            self.0.borrow_mut().push((subject.into(), condition.into()));
            Ok(())
        }
    }

    struct Fx {
        t: testkit::TempDir,
    }

    impl Fx {
        fn new(tag: &str) -> Fx {
            let t = testkit::TempDir::new(tag);
            fs::create_dir_all(t.path().join("home")).unwrap();
            Fx { t }
        }

        fn cfg(&self, readers: &[&str]) -> Config {
            let d = self.t.path();
            Config {
                mail_root: d.join("mail"),
                run_dir: d.join("run"),
                readers: readers.iter().map(|s| s.to_string()).collect(),
                unread_age_s: 60,
            }
        }

        fn deliver(&self, mailbox: &str, name: &str, age_s: u64) {
            self.deliver_in(mailbox, "new", name, age_s);
        }

        fn deliver_cur(&self, mailbox: &str, name: &str, age_s: u64) {
            self.deliver_in(mailbox, "cur", name, age_s);
        }

        fn deliver_in(&self, mailbox: &str, sub: &str, name: &str, age_s: u64) {
            let dir = self.t.path().join("mail").join(mailbox);
            for sub in ["new", "cur"] {
                fs::create_dir_all(dir.join(sub)).unwrap();
            }
            let f = fs::File::create(dir.join(sub).join(name)).unwrap();
            f.set_modified(SystemTime::now() - Duration::from_secs(age_s))
                .unwrap();
        }

        fn drain(&self, mailbox: &str) {
            for e in fs::read_dir(self.t.path().join("mail").join(mailbox).join("new")).unwrap() {
                fs::remove_file(e.unwrap().path()).unwrap();
            }
        }

        fn state(&self, name: &str) -> PathBuf {
            self.t.path().join("run/mail-health").join(name)
        }
    }

    fn run(fx: &Fx, readers: &[&str], out: &Outbox) -> i32 {
        check(&fx.cfg(readers), out)
    }

    struct Door {
        env: mail::env::Env,
    }

    impl Mailer for Door {
        fn send(&self, subject: &str, condition: &str, body: &str) -> Result<(), String> {
            alert(
                &crate::send::tests::NoStore::default(),
                self.env.clone(),
                subject,
                condition,
                body,
            )
        }
    }

    #[test_id(tsv9gk5)]
    #[test]
    fn mail_health_checks_each_registered_mailbox_once_and_no_line_without_a_reader() {
        let v = "# readers\nconcierge=echo wake\nbroken\nops = wake ops\nconcierge=again\nquiet=\n";
        let cfg = |key: &str| {
            Ok(match key {
                "SPIRA_MAIL_READERS" => v,
                "SPIRA_MAIL_UNREAD_AGE" => "60",
                _ => "unused",
            }
            .to_string())
        };
        assert_eq!(
            Config::load_from(&cfg).unwrap().readers,
            ["concierge", "ops", "quiet"]
        );
    }

    // covers: UC-operator-channel-09
    #[test_id(t69sp14)]
    #[test]
    fn the_mail_health_alarm_passes_the_lint_and_reaches_the_operator_as_an_alert() {
        let fx = Fx::new("mh-door");
        std::fs::create_dir_all(fx.t.path().join("run")).unwrap();
        fx.deliver("concierge", "a", 120);
        let env = mail::env::Env {
            kinds_dir: testkit::manifest_dir().join("../spira/mail/kinds"),
            lint_considered: None,
            ..crate::send::tests::env(fx.t.path())
        };
        assert_eq!(check(&fx.cfg(&["concierge"]), &Door { env }), 1);
        let sent: Vec<String> = std::fs::read_dir(fx.t.path().join("mail/operator/new"))
            .unwrap()
            .map(|f| std::fs::read_to_string(f.unwrap().path()).unwrap())
            .collect();
        assert_eq!(sent.len(), 1);
        assert!(
            sent.iter()
                .all(|m| m.contains("\nX-Spira-Kind: alert\n") && m.contains("\n## Alert\n")),
            "{sent:?}"
        );
    }

    // covers: UC-operator-channel-09
    #[test_id(t3n7vqa)]
    #[test]
    fn an_unread_backlog_past_the_threshold_mails_the_operator_once_naming_the_mailbox() {
        let fx = Fx::new("mh-once");
        let out = Outbox::default();
        fx.deliver("concierge", "a", 120);
        assert_eq!(run(&fx, &["concierge"], &out), 1);
        assert_eq!(
            *out.0.borrow(),
            vec![(
                "concierge is not reading its mail".to_string(),
                "mail-health:concierge".to_string()
            )]
        );
        assert_eq!(run(&fx, &["concierge"], &out), 0);
        assert_eq!(out.0.borrow().len(), 1);
    }

    // covers: UC-operator-channel-09
    #[test_id(ttd88ne)]
    #[test]
    fn mail_in_cur_without_the_seen_flag_ages_into_the_alert_and_seen_mail_stays_quiet() {
        let fx = Fx::new("mh-cur");
        let out = Outbox::default();
        fx.deliver_cur("concierge", "f1", 120);
        fx.deliver_cur("ops", "r1:2,S", 120);
        assert_eq!(run(&fx, &["ops"], &out), 0);
        assert!(out.0.borrow().is_empty(), "seen mail never alerts");
        assert_eq!(run(&fx, &["concierge"], &out), 1);
        assert_eq!(
            *out.0.borrow(),
            vec![(
                "concierge is not reading its mail".to_string(),
                "mail-health:concierge".to_string()
            )]
        );
    }

    #[test_id(t5d2hzc)]
    #[test]
    fn a_drained_mailbox_clears_the_alarm_state_and_a_recurring_backlog_alerts_again() {
        let fx = Fx::new("mh-rearm");
        let out = Outbox::default();
        fx.deliver("concierge", "a", 120);
        assert_eq!(run(&fx, &["concierge"], &out), 1);
        assert!(fx.state("concierge").exists());
        fx.drain("concierge");
        assert_eq!(run(&fx, &["concierge"], &out), 0);
        assert!(!fx.state("concierge").exists());
        fx.deliver("concierge", "b", 150);
        assert_eq!(run(&fx, &["concierge"], &out), 1);
        assert_eq!(out.0.borrow().len(), 2);
    }

    #[test_id(t9w4kxe)]
    #[test]
    fn fresh_mail_below_the_threshold_never_alerts() {
        let fx = Fx::new("mh-fresh");
        let out = Outbox::default();
        fx.deliver("concierge", "a", 5);
        assert_eq!(run(&fx, &["concierge"], &out), 0);
        assert!(out.0.borrow().is_empty());
    }

    #[test_id(tpstj2r)]
    #[test]
    fn a_leftover_reply_path_state_is_cleared_so_its_alarm_ends() {
        let fx = Fx::new("mh-legacy-outbound");
        fs::create_dir_all(fx.state("outbound").parent().unwrap()).unwrap();
        fs::write(fx.state("outbound"), "old fault\n").unwrap();
        assert_eq!(run(&fx, &[], &Outbox::default()), 0);
        assert!(!fx.state("outbound").exists());
    }

    #[test_id(t3kaxez)]
    #[test]
    fn the_inputs_move_with_each_unread_set_and_not_with_time() {
        let fx = Fx::new("mh-inputs");
        fx.deliver("concierge", "a", 5);
        let cfg = fx.cfg(&["concierge"]);
        let first = inputs(&cfg);
        assert_eq!(inputs(&cfg).fingerprint, first.fingerprint);
        assert_eq!(
            first.due,
            [mail::maildir::mtime_secs(&fx.t.path().join("mail/concierge/new/a")) + 60]
        );
        fx.drain("concierge");
        let drained = inputs(&cfg);
        assert_ne!(drained.fingerprint, first.fingerprint, "a drained mailbox");
        assert!(drained.due.is_empty());
    }

    #[test_id(te2r5hn)]
    #[test]
    fn a_mailbox_that_cannot_be_read_or_a_mail_that_cannot_be_sent_is_could_not_check() {
        let fx = Fx::new("mh-err");
        let out = Outbox::default();
        assert_eq!(run(&fx, &["nobody"], &out), 3, "no such mailbox");
        fx.deliver("concierge", "a", 120);
        let broken = Outbox(RefCell::default(), true);
        assert_eq!(run(&fx, &["concierge"], &broken), 3);
        assert!(
            !fx.state("concierge").exists(),
            "an unsent alarm leaves no state, so the next pass retries"
        );
        assert_eq!(run(&fx, &["concierge"], &out), 1);
    }
}
