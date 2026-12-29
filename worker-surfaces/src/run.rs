//! One effect, run whole: the runner each task ran in the scheduler, with the store calls, mail
//! and in-runner refusals it made there.

use crate::answers;
use crate::margin_comments as margin;
use crate::submission_provision as provision;
use deciders::mail_answers as mail_reconcile;

use crate::alert;
use crate::env::Env;
use crate::{cockpit_ensure, concierge_ensure, mail, mail_wake};

/// One effect's runner: the environment, the request's input and the scheduler's now (`now_ms`)
/// in, the reply out.
pub type Runner = fn(&Env, &str, u64) -> Result<String, String>;

fn ports(env: &Env) -> provision::Ports<'_> {
    provision::Ports {
        proc: &*env.proc,
        cfg: &env.pins,
        home: env.home.clone(),
        now: (env.clock.now_ms() / 1000) as i64,
        etc: std::path::Path::new(system_paths::ETC),
    }
}

fn now(env: &Env) -> std::time::SystemTime {
    std::time::UNIX_EPOCH + std::time::Duration::from_millis(env.clock.now_ms())
}

/// A deliver or publish: `read`, the review event said on the broker, then the batch marked done.
fn margin(env: &Env, read: &str, input: &str) -> Result<String, String> {
    let ask = |effect: &str, input: &str| match effect {
        margin::COMMENT => margin::comment(&env.run_dir, input),
        margin::UNSEAL => margin::unseal(&env.run_dir, input),
        margin::DONE => margin::done(
            &|seq, batch, through| {
                runtime_host::sources::margin_changed::record_done(
                    &env.run_dir,
                    seq,
                    batch,
                    through,
                )
            },
            input,
        ),
        other => Err(format!("{other} is not a margin read")),
    };
    let say = |topic: &str, value: &serde_json::Value| {
        crate::review_topics::say(&|name| env.dial.publisher(name), topic, value)
    };
    margin::run(&ask, &say, read, input)
}

/// Every effect the program runs, by name.
pub const TABLE: &[(&str, Runner)] = &[
    (provision::OBSERVE, |env, _, _| {
        provision::observe(&ports(env))
    }),
    (provision::CERT_RENEW, |env, input, _| {
        provision::cert_renew(&ports(env), input)
    }),
    (provision::CONFIG_SET, |env, input, _| {
        provision::config_set(&ports(env), input)
    }),
    (provision::PASSWORD_WRITE, |env, input, _| {
        provision::password_write(&ports(env), input)
    }),
    (provision::FIREWALL_OPEN, |env, input, _| {
        provision::firewall_open(&ports(env), input)
    }),
    (deciders::margin_comments::DELIVER, |env, input, _| {
        margin(env, margin::COMMENT, input)
    }),
    (deciders::margin_comments::PUBLISH, |env, input, _| {
        margin(env, margin::UNSEAL, input)
    }),
    (deciders::cr_cadence::OBSERVE, |env, input, now_ms| {
        crate::cr_cadence::snapshot(&env.world, input, now_ms)
    }),
    (deciders::cr_cadence::OPEN, |_, _, _| {
        crate::cr_cadence::open()
    }),
    (deciders::cr_cadence::REPUBLISH, |_, _, _| {
        crate::cr_cadence::republish()
    }),
    (deciders::mail_wake::OBSERVE, |env, input, _| {
        mail_wake::observe(input, now(env))
    }),
    (deciders::mail_wake::WAKE, |env, input, _| {
        mail_wake::wake(&*env.proc, input)
    }),
    (deciders::cockpit_ensure::OBSERVE, |_, _, _| {
        cockpit_ensure::observe()
    }),
    (deciders::concierge_ensure::OBSERVE, |env, input, _| {
        let units = env
            .units
            .as_deref()
            .map_err(|e| format!("{}: {e}", deciders::concierge_ensure::OBSERVE))?;
        concierge_ensure::observe(Some(units), input)
    }),
    (deciders::concierge_ensure::ALERT, |env, input, _| {
        alert::send(env.mails.concierge.as_ref(), input)
    }),
    (deciders::watch_backup_age::MAIL, |env, input, _| {
        alert::send(env.mails.concierge.as_ref(), input)
    }),
    (deciders::watch_store_unit::MAIL, |env, input, _| {
        alert::send(env.mails.concierge.as_ref(), input)
    }),
    (deciders::deploy_verdict::OPERATOR_NOTE, |env, input, _| {
        mail::deploy_note(env, input)
    }),
    (deciders::duties::MAIL, |env, input, _| {
        mail::duty_overdue(env, input)
    }),
    (deciders::queue_step::NOTIFY, |env, input, _| {
        mail::queue_note(env, input)
    }),
    (deciders::publish::NOTIFY, |env, input, _| {
        mail::queue_note(env, input)
    }),
    (deciders::publish::ARCHIVE_NOTES, |env, input, _| {
        mail::archive_notes(env, input)
    }),
    (deciders::watch_throughput::FILE, |_, input, _| {
        crate::throughput::file(input)
    }),
    (deciders::watch_throughput::CLOSE, |_, input, _| {
        crate::throughput::close(input)
    }),
    (mail_reconcile::OBSERVE, |env, input, _| {
        answers::observe(env, input)
    }),
    (mail_reconcile::NOTE, |env, input, _| {
        answers::note(env, input)
    }),
    (mail_reconcile::CLOSE, |env, input, _| {
        answers::close(env, input)
    }),
    (mail_reconcile::LIFT, |env, input, _| {
        answers::lift(env, input)
    }),
    (mail_reconcile::ANSWER, |env, input, _| {
        answers::answer(env, input)
    }),
    (mail_reconcile::INBOX, |env, input, _| {
        answers::inbox(env, input)
    }),
    (mail_reconcile::MARK, |env, input, _| {
        answers::mark(env, input)
    }),
    (deciders::hold_sweep::MAIL, |env, input, _| {
        mail::reconciler(env, input)
    }),
];

/// The effect `name` on `input`; an effect the program does not run is refused by name.
pub fn run(env: &Env, name: &str, input: &str, now_ms: u64) -> Result<String, String> {
    match TABLE.iter().find(|(n, _)| *n == name) {
        Some((_, runner)) => runner(env, input, now_ms),
        None => Err(format!("{} runs no effect {name:?}", crate::NAME)),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::BTreeMap;
    use std::path::Path;
    use std::sync::{Arc, Mutex};

    use runtime::ports::{Clock, Proc, ProcOutput, ProcSpec};

    use super::*;
    use crate::env::Mails;

    pub(crate) type Said = Arc<Mutex<Vec<String>>>;

    /// [`super::run`] for the effects here, none of which reads the request's now.
    fn run(env: &Env, name: &str, input: &str) -> Result<String, String> {
        super::run(env, name, input, 0)
    }

    const NOW_SECS: u64 = 1_796_774_400;

    struct At;

    impl Clock for At {
        fn now_ms(&self) -> u64 {
            NOW_SECS * 1000
        }
    }

    /// The host with the tailnet down: `tailscale` answers it is stopped, any other program
    /// succeeds silently. Every command run is told.
    struct TailnetDown(Said);

    impl Proc for TailnetDown {
        fn run(&self, spec: &ProcSpec) -> Result<ProcOutput, String> {
            let line = std::iter::once(spec.prog.clone())
                .chain(spec.args.iter().cloned())
                .collect::<Vec<_>>()
                .join(" ");
            self.0.lock().unwrap().push(line);
            let down = spec.prog == "tailscale";
            Ok(ProcOutput {
                code: Some(if down { 1 } else { 0 }),
                stdout: vec![],
                stderr: if down {
                    b"Tailscale is stopped.".to_vec()
                } else {
                    vec![]
                },
            })
        }
    }

    pub(crate) fn env(root: &Path, said: &Said, pins: &[(&str, &str)]) -> Env {
        let pins: BTreeMap<String, String> = pins
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        Env {
            run_dir: root.join("run"),
            mail_root: root.join("mail"),
            lc: spira_store::lc_call::LcClient::socket(root.join("no-store.sock")),
            pins: Box::new(move |k| {
                pins.get(k)
                    .cloned()
                    .ok_or_else(|| format!("{k} is not pinned"))
            }),
            home: Some(root.join("home")),
            clock: Arc::new(At),
            proc: Arc::new(TailnetDown(said.clone())),
            units: Err("no unit manager in this test".into()),
            mails: Mails::default(),
            world: task_kernel::world::World {
                run_dir: root.join("run"),
                ..Default::default()
            },
            dial: runtime_host::dial::Dial::default(),
        }
    }

    const SUBMISSION: &[(&str, &str)] = &[
        ("SPIRA_SUBMISSION_PORT", "1587"),
        ("SPIRA_SUBMISSION_ADDR", ""),
        ("SPIRA_SUBMISSION_CERT", ""),
        ("SPIRA_SUBMISSION_KEY", ""),
        ("SPIRA_SUBMISSION_PASSWORD_FILE", ""),
        ("SPIRA_SUBMISSION_FROM", "submission-fixture"),
        ("SPIRA_SUBMISSION_USER", "fixture"),
        ("SPIRA_SUBMISSION_RCPT_DOMAIN", "example.test"),
        ("SPIRA_SUBMISSION_USERS_FILE", ""),
    ];

    #[test_id(tolalg7)]
    #[test]
    fn a_submission_observe_with_the_tailnet_down_reads_no_address_name_certificate_or_firewall() {
        let root = testkit::TempDir::new("surfaces-submission");
        let said: Said = Arc::default();
        let reply = run(
            &env(root.path(), &said, SUBMISSION),
            provision::OBSERVE,
            "{}",
        )
        .unwrap();
        let snap: provision::Snapshot = serde_json::from_str(&reply).unwrap();
        let pinned = |k: &str| SUBMISSION.iter().find(|(n, _)| *n == k).unwrap().1;
        assert_eq!(
            snap,
            provision::Snapshot {
                plan: provision::Plan {
                    port: pinned("SPIRA_SUBMISSION_PORT").into(),
                    from: pinned("SPIRA_SUBMISSION_FROM").into(),
                    user: pinned("SPIRA_SUBMISSION_USER").into(),
                    rcpt_domain: pinned("SPIRA_SUBMISSION_RCPT_DOMAIN").into(),
                    unit: provision::SUBMISSION_SOURCE.into(),
                    ..Default::default()
                },
                tailnet_ip: None,
                dns_name: None,
                cert_days: None,
                password: provision::Password::NoSource,
                iface: None,
                firewall: provision::Firewall::Absent,
                day: "2026-12-09".into(),
            }
        );
        assert_eq!(
            *said.lock().unwrap(),
            ["tailscale ip -4", "tailscale status --json"],
            "with no tailnet address neither the interface nor ufw is asked"
        );
    }

    #[test_id(t07zm1s)]
    #[test]
    fn a_wake_runs_the_readers_command_with_the_unread_count_in_its_last_word() {
        let root = testkit::TempDir::new("surfaces-wake");
        let said: Said = Arc::default();
        let wake = deciders::mail_wake::Wake {
            mailbox: "operator".into(),
            attempt: 0,
            argv: vec!["wake-me".into(), "2 unread messages in operator".into()],
        };
        let reply = run(
            &env(root.path(), &said, &[]),
            deciders::mail_wake::WAKE,
            &serde_json::to_string(&wake).unwrap(),
        );
        assert_eq!(reply, Ok("operator: wake sent (attempt 1)".into()));
        assert_eq!(
            *said.lock().unwrap(),
            ["wake-me 2 unread messages in operator"]
        );
    }

    #[test_id(tqqxmzy)]
    #[test]
    fn a_mail_with_no_mail_environment_is_refused_naming_it() {
        let root = testkit::TempDir::new("surfaces-no-mail");
        let note = r#"{"subject":"s","body":"b"}"#;
        let env = env(root.path(), &Arc::default(), &[]);
        assert_eq!(
            run(&env, deciders::deploy_verdict::OPERATOR_NOTE, note),
            Err("no mail environment configured".into())
        );
    }

    /// A mail environment over a scratch maildir under `root`, with the note and alert kinds.
    fn mails(root: &Path) -> Mails {
        let kinds = root.join("kinds");
        std::fs::create_dir_all(&kinds).unwrap();
        for kind in ["note", "alert"] {
            let heading = if kind == "note" { "Note" } else { "Alert" };
            std::fs::write(
                kinds.join(format!("{kind}.md")),
                format!("---\n---\n\n## {heading}\n\nsay it\n"),
            )
            .unwrap();
        }
        Mails::over(::mail::env::Env {
            mail_root: root.join("mail"),
            kinds_dir: kinds,
            index_file: root.join("index"),
            mute: false,
            loom_budget_ms: 1000,
            repeat_window_s: 3600,
            tidy_fresh_s: 0,
            id_prefix: "sp".into(),
            ask_label: String::new(),
            db: String::new(),
            bd_conn_retries: 0,
            operator_actor: "op".into(),
            run_dir: root.join("run"),
            home: root.to_path_buf(),
            mail_from: None,
            lint_considered: None,
            repeat_considered: None,
            operator_considered: None,
            statute_guards: String::new(),
            statute_dir: Default::default(),
            statute_considered: None,
            allow_blocking: false,
            bead_id: None,
            lock_timeout_ms: 1000,
            condition: None,
        })
    }

    fn delivered(root: &Path, mailbox: &str) -> Vec<String> {
        ::mail::maildir::unread_entries(&root.join("mail").join(mailbox))
            .iter()
            .map(|f| std::fs::read_to_string(f).unwrap())
            .collect()
    }

    #[test_id(te4vtmq)]
    #[test]
    fn a_deploy_note_reaches_the_operator_and_a_reconciler_mail_the_mailbox_it_names() {
        let root = testkit::TempDir::new("surfaces-mail");
        let mut env = env(root.path(), &Arc::default(), &[]);
        env.mails = mails(root.path());
        let note = r#"{"subject":"deploy failed","body":"pr 7 never went live"}"#;
        run(&env, deciders::deploy_verdict::OPERATOR_NOTE, note).unwrap();
        let operator = delivered(root.path(), "operator");
        assert_eq!(operator.len(), 1, "{operator:?}");
        assert!(
            operator[0].contains("deploy failed") && operator[0].contains("pr 7 never went live"),
            "{}",
            operator[0]
        );
        let m = reconciler::Mail {
            mailbox: "concierge".into(),
            subject: "row stuck".into(),
            kind: "note".into(),
            default: None,
            class: None,
            bead: None,
            body: "## Note\nlook\n".into(),
        };
        run(
            &env,
            deciders::hold_sweep::MAIL,
            &serde_json::to_string(&m).unwrap(),
        )
        .unwrap();
        let concierge = delivered(root.path(), "concierge");
        assert_eq!(concierge.len(), 1, "{concierge:?}");
        assert!(concierge[0].contains("row stuck"), "{}", concierge[0]);
    }

    #[test_id(tnfu8s2)]
    #[test]
    fn a_note_about_a_verdict_pass_names_what_the_pass_refused() {
        let root = testkit::TempDir::new("surfaces-refused");
        let queue = root.path().join("queue");
        std::fs::create_dir_all(queue.join("spira")).unwrap();
        std::fs::write(queue.join("spira/refused-name"), "pr '1 2' contains ' '\n").unwrap();
        let dir = queue.display().to_string();
        let mut env = env(
            root.path(),
            &Arc::default(),
            &[
                ("SPIRA_QUEUE_DIR", &dir),
                ("SPIRA_MAIL_SESSION_MAILBOX", "session"),
            ],
        );
        env.mails = mails(root.path());
        let note = r#"{"repo":"spira","subject":"judgement for b failed","body":"the pass failed","about_verdict":true}"#;
        run(&env, deciders::queue_step::NOTIFY, note).unwrap();
        let sent = delivered(root.path(), "session");
        assert!(
            sent[0].contains("The pass refused a name: pr '1 2' contains ' '"),
            "{sent:?}"
        );
    }

    #[test_id(tk6e3ub)]
    #[test]
    fn an_overdue_duty_is_mailed_to_the_operator_naming_its_owner_item_and_deadline() {
        let root = testkit::TempDir::new("surfaces-duty");
        let mut env = env(root.path(), &Arc::default(), &[]);
        env.mails = mails(root.path());
        let duty = deciders::duties::Duty {
            duty_id: "du-1".into(),
            owner: "builder-7".into(),
            item: Some("sp-abc".into()),
            deadline: 86_400,
            text: "land the fix".into(),
            state: "WAITING".into(),
            ..Default::default()
        };
        run(
            &env,
            deciders::duties::MAIL,
            &serde_json::to_string(&duty).unwrap(),
        )
        .unwrap();
        let operator = delivered(root.path(), "operator");
        assert_eq!(operator.len(), 1, "{operator:?}");
        for part in [
            "Duty overdue: du-1 on sp-abc",
            "builder-7 owes: land the fix",
            "1970-01-02",
        ] {
            assert!(operator[0].contains(part), "{part}: {}", operator[0]);
        }
    }

    #[test_id(t4il2cz)]
    #[test]
    fn a_reply_is_filed_in_the_concierges_inbox_and_its_step_marked_in_the_ledger() {
        let root = testkit::TempDir::new("surfaces-answers");
        let env = env(root.path(), &Arc::default(), &[]);
        let job = |step: &str| {
            serde_json::to_string(&mail_reconcile::Job {
                key: "m1".into(),
                step: step.into(),
                subject: "an answer".into(),
                text: "yes".into(),
                ..Default::default()
            })
            .unwrap()
        };
        assert_eq!(
            run(&env, mail_reconcile::INBOX, &job("inbox")),
            Ok("m1/inbox".into())
        );
        let inbox = delivered(root.path(), "concierge");
        assert!(
            inbox.len() == 1 && inbox[0].contains("an answer"),
            "{inbox:?}"
        );
        assert_eq!(
            run(&env, mail_reconcile::MARK, &job("close")),
            Ok("m1/close".into())
        );
        let ledger = ::mail::reconcile::ledger_under(&root.path().join("run"));
        assert!(std::fs::read_dir(&ledger).unwrap().next().is_some());
    }

    #[test_id(td7qaml)]
    #[test]
    fn a_concierge_observe_with_no_unit_manager_is_refused_rather_than_read_as_no_holder() {
        let root = testkit::TempDir::new("surfaces-no-units");
        let env = env(root.path(), &Arc::default(), &[]);
        let why = run(&env, deciders::concierge_ensure::OBSERVE, "{}").unwrap_err();
        assert!(why.contains("no unit manager in this test"), "{why}");
    }

    #[test_id(tw3uvmo)]
    #[test]
    fn the_effects_the_declaration_names_are_the_table_and_any_other_is_refused_by_name() {
        let root = testkit::TempDir::new("surfaces-declared");
        let declared = runtime::programs::declared(&testkit::manifest_dir().join("..")).unwrap();
        let ours = declared.iter().find(|d| d.program == crate::NAME).unwrap();
        let mut named: Vec<&str> = ours.effects.iter().map(String::as_str).collect();
        let mut table: Vec<&str> = TABLE.iter().map(|(n, _)| *n).collect();
        named.sort_unstable();
        table.sort_unstable();
        assert_eq!(named, table);
        let other = run(
            &env(root.path(), &Arc::default(), &[]),
            "margin.comment",
            "",
        )
        .unwrap_err();
        assert!(other.contains("runs no effect"), "{other}");
    }
}
