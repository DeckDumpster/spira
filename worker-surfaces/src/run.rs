//! One effect, run whole: the runner each task ran in the scheduler, with the store calls, mail
//! and in-runner refusals it made there.

use runtime_watchers::margin_comments::reads as margin;
use runtime_watchers::world::Watched;
use tasks_alert::{alert, inbox_notify, incident_probe, watch_backup_age, watch_store_unit};
use tasks_cockpit::{cockpit_ensure, concierge_ensure, mail_wake};
use tasks_reconcile::{incident_alarms, mail_reconcile};
use tasks_sentinel::submission_provision as provision;

use crate::env::Env;
use crate::mail;

/// One effect's runner: the environment and the request's input in, the reply out.
pub type Runner = fn(&Env, &str) -> Result<String, String>;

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

/// Every effect the program runs, by name.
pub const TABLE: &[(&str, Runner)] = &[
    (provision::OBSERVE, |env, _| provision::observe(&ports(env))),
    (provision::CERT_RENEW, |env, input| {
        provision::cert_renew(&ports(env), input)
    }),
    (provision::CONFIG_SET, |env, input| {
        provision::config_set(&ports(env), input)
    }),
    (provision::PASSWORD_WRITE, |env, input| {
        provision::password_write(&ports(env), input)
    }),
    (provision::FIREWALL_OPEN, |env, input| {
        provision::firewall_open(&ports(env), input)
    }),
    (margin::COMMENT, |env, input| {
        Watched(&env.world).margin_comment(input)
    }),
    (margin::UNSEAL, |env, input| {
        Watched(&env.world).margin_unseal(input)
    }),
    (margin::DONE, |env, input| {
        margin::done(
            &|seq, batch, through| {
                runtime_host::sources::margin_changed::record_done(
                    &env.run_dir,
                    seq,
                    batch,
                    through,
                )
            },
            input,
        )
    }),
    (runtime_watchers::cr_cadence::OBSERVE, |env, input| {
        Watched(&env.world).cr_cadence_snapshot(input)
    }),
    (runtime_watchers::cr_cadence::OPEN, |env, _| {
        Watched(&env.world).cr_open()
    }),
    (mail_wake::OBSERVE, |env, input| {
        mail_wake::observe(input, now(env))
    }),
    (mail_wake::WAKE, |env, input| {
        mail_wake::wake(&*env.proc, input)
    }),
    (cockpit_ensure::OBSERVE, |_, _| cockpit_ensure::observe()),
    (concierge_ensure::OBSERVE, |env, input| {
        concierge_ensure::observe(env.units.as_deref(), input)
    }),
    (concierge_ensure::ALERT, |env, input| {
        alert::send(env.mails.concierge.as_ref(), input)
    }),
    (watch_backup_age::MAIL, |env, input| {
        alert::send(env.mails.concierge.as_ref(), input)
    }),
    (watch_store_unit::MAIL, |env, input| {
        alert::send(env.mails.concierge.as_ref(), input)
    }),
    (
        runtime_watchers::deploy_verdict::OPERATOR_NOTE,
        mail::deploy_note,
    ),
    (tasks_intake::duties::MAIL, |env, input| {
        tasks_intake::duties::mail(input, &|subject, body| {
            mail::operator(
                env,
                tasks_intake::duties::OPERATOR_FROM,
                subject,
                body,
                false,
            )
        })
    }),
    (runtime_watchers::flow_watch::MAIL, mail::flow_note),
    (inbox_notify::ASK, |_, input| inbox_notify::ask(input)),
    (inbox_notify::CONCIERGE_NOTE, |_, input| {
        inbox_notify::concierge_note(input)
    }),
    (incident_probe::SEND, |env, input| {
        incident_probe::send(env.mails.base.as_ref(), &*env.clock, &env.run_dir, input)
    }),
    (incident_alarms::PAGE, mail::alarm),
    (incident_alarms::FLOOR_ASK, mail::alarm),
    (deciders::batcher_local::PAUSE_ASK, mail::alarm),
    (mail_reconcile::INBOX, mail::inbox),
    (mail_reconcile::MARK, mail::mark),
    (runtime_watchers::reconcile_host::MAIL, mail::reconciler),
];

/// The effect `name` on `input`; an effect the program does not run is refused by name.
pub fn run(env: &Env, name: &str, input: &str) -> Result<String, String> {
    match TABLE.iter().find(|(n, _)| *n == name) {
        Some((_, runner)) => runner(env, input),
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
            units: None,
            mails: Mails::default(),
            world: task_kernel::world::World {
                run_dir: root.join("run"),
                ..Default::default()
            },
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
        let wake = mail_wake::Wake {
            mailbox: "operator".into(),
            attempt: 0,
            argv: vec!["wake-me".into(), "2 unread messages in operator".into()],
        };
        let reply = run(
            &env(root.path(), &said, &[]),
            mail_wake::WAKE,
            &serde_json::to_string(&wake).unwrap(),
        );
        assert_eq!(reply, Ok("operator: wake sent (attempt 1)".into()));
        assert_eq!(
            *said.lock().unwrap(),
            ["wake-me 2 unread messages in operator"]
        );
    }

    #[test_id(t5t3vqs)]
    #[test]
    fn a_margin_done_marks_the_batch_under_the_run_directory() {
        let root = testkit::TempDir::new("surfaces-margin-done");
        let input = r#"{"collection":"c","seq":7,"batch":[7],"through":7}"#;
        let reply = run(&env(root.path(), &Arc::default(), &[]), margin::DONE, input);
        assert_eq!(reply, Ok("done 7".into()));
        assert_eq!(
            runtime_host::sources::margin_changed::resume_point(&root.path().join("run")),
            7
        );
    }

    #[test_id(tqqxmzy)]
    #[test]
    fn a_mail_with_no_mail_environment_is_refused_naming_it() {
        let root = testkit::TempDir::new("surfaces-no-mail");
        let note = r#"{"subject":"s","body":"b"}"#;
        let env = env(root.path(), &Arc::default(), &[]);
        for effect in [
            runtime_watchers::deploy_verdict::OPERATOR_NOTE,
            runtime_watchers::flow_watch::MAIL,
        ] {
            assert_eq!(
                run(&env, effect, note),
                Err("no mail environment configured".into()),
                "{effect}"
            );
        }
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
            "margin.deliver",
            "",
        )
        .unwrap_err();
        assert!(other.contains("runs no effect"), "{other}");
    }
}
