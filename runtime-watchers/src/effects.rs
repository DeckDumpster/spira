//! The effects the watcher rows run, over what the host hands them: the reconciler's standing
//! duties, the operator's and the Concierge's mail, and the heartbeat's ping.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use crate::forge::Forge;
use crate::reconcile_host::Landrefs;
use crate::reconciler::Reconciler;
use crate::row_host::RowHost;
use task_kernel::world::World;

/// What a standing duty reads of its host: the pieces of the host's effects it runs over.
pub struct Standing<'a> {
    pub reconciler: &'a Option<Reconciler>,
    pub row_host: &'a Option<Arc<RowHost>>,
    pub world: &'a World,
    pub forge: &'a Forge,
    pub mail: &'a Option<Arc<mail::env::Env>>,
    pub landrefs: &'a Arc<Landrefs>,
    pub memo: &'a Arc<Mutex<::reconciler::Memo>>,
    pub seams: &'a Option<::reconciler::Seams>,
    pub bus: &'a Option<String>,
    pub enabled: &'a OnceLock<String>,
    pub reconciling: &'a AtomicBool,
}

/// Marks a pass running and frees the mark on drop, so two passes never overlap.
struct Passing<'a>(&'a std::sync::atomic::AtomicBool);

impl Drop for Passing<'_> {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

impl Standing<'_> {
    /// One pass of the row engine, as a serialised `PassOut`.
    pub fn reconciler_rows_pass(&self, input: &str) -> Result<String, String> {
        let host = self.row_host.as_ref().ok_or("no row engine configured")?;
        let input: crate::row_host::PassIn =
            serde_json::from_str(input).map_err(|e| e.to_string())?;
        serde_json::to_string(&host.pass(&input)?).map_err(|e| e.to_string())
    }

    /// The reconciler configuration a standing duty reads under, over the host this process is.
    pub fn standing_config(
        &self,
        input: &crate::standing::LookIn,
    ) -> Result<::reconciler::Config, String> {
        let r = self.reconciler.as_ref().ok_or("no reconciler configured")?;
        let at = input.at / 1000;
        let run = self.world.run_dir.clone();
        let pinned = |k: &str| {
            input
                .values
                .get(k)
                .cloned()
                .ok_or_else(|| format!("{k} unknown"))
        };
        let instance = pinned("SPIRA_INSTANCE")?;
        let enabled = self
            .enabled
            .get_or_init(|| {
                install::bootstrap::manifest_from_env(&instance)
                    .map(|m| m.enable(&instance).join("\n"))
                    .unwrap_or_default()
            })
            .clone();
        let min_age = pinned("SPIRA_STRANDED_RUNNER_MIN_AGE")?
            .trim()
            .parse()
            .unwrap_or(0);
        let mut host = crate::reconcile_host::RuntimeHost::new(
            self.world.clone(),
            self.forge.clone(),
            self.mail.clone(),
            r.home.clone().into(),
            pinned("SPIRA_RUNES")?,
            min_age,
            at,
            enabled,
            self.landrefs.clone(),
        );
        host.bus = self.bus.clone();
        let cfg = ::reconciler::Config::from_lookup(
            &pinned,
            match self.seams.clone() {
                Some(s) => s,
                None => ::reconciler::Seams::production()?,
            },
            run,
            r.home.clone(),
            at,
            reconciler_engine::clock::iso_of(at),
        )?
        .with_host(Arc::new(host));
        let mut cfg = cfg.with_memo(self.memo.clone());
        cfg.skip_units = crate::duty_rows::own_skip_units(&instance);
        Ok(cfg)
    }

    /// One look of a standing duty, serialised as an `Observation`: only the part `read` fills.
    pub fn standing_observe(
        &self,
        input: &str,
        read: impl FnOnce(&::reconciler::Config, &crate::standing::LookIn) -> ::reconciler::Observation,
    ) -> Result<String, String> {
        let input: crate::standing::LookIn =
            serde_json::from_str(input).map_err(|e| e.to_string())?;
        let cfg = self.standing_config(&input)?;
        serde_json::to_string(&read(&cfg, &input)).map_err(|e| e.to_string())
    }

    pub fn hold_sweep_observe(&self, input: &str) -> Result<String, String> {
        // The sweep acts as it reads, so two never run at once.
        if self.reconciling.swap(true, Ordering::SeqCst) {
            return Err("a hold sweep is still running".into());
        }
        let _passing = Passing(&self.reconciling);
        self.standing_observe(input, |cfg, _| ::reconciler::observe_holds(cfg))
    }

    pub fn suspension_reminders_observe(&self, input: &str) -> Result<String, String> {
        self.standing_observe(input, |cfg, input| {
            ::reconciler::observe_reminders(cfg, &input.reminded)
        })
    }

    /// Runs `act` once per request id: a restart re-issues an effect that has no outcome, and a
    /// remedy or a mail must not go twice for it. The act does not run unless the store says it has not.
    pub fn once(
        &self,
        key: &str,
        act: impl FnOnce() -> Result<String, String>,
    ) -> Result<String, String> {
        let lc = spira_store::lc_call::LcClient::socket(&self.world.lc_socket);
        match lc
            .answer(&["journal", "has-done", key])
            .map_err(|e| format!("effect {key}: cannot tell whether it already ran: {e}"))?
            .trim()
        {
            "true" => return Ok(format!("effect {key} already ran")),
            "false" => {}
            other => {
                return Err(format!(
                "effect {key}: cannot tell whether it already ran: the store answered {other:?}"
            ))
            }
        }
        let out = act()?;
        if let Err(e) = lc.answer(&["journal", "done", key]) {
            eprintln!("spira-runtime: effect {key} ran, but the store did not record it: {e}");
        }
        Ok(out)
    }

    pub fn log_line(&self, line: &str) {
        use std::io::Write;
        let stamp = reconciler_engine::clock::iso_of(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
        );
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.world.run_dir.join("reconciler.log"))
        {
            let _ = writeln!(f, "{stamp} spira: {line}");
        }
    }

    pub fn hold_sweep_record(&self, input: &str) -> Result<String, String> {
        let r = self.reconciler.as_ref().ok_or("no reconciler configured")?;
        let rec: crate::standing::hold_sweep::Record =
            serde_json::from_str(input).map_err(|e| e.to_string())?;
        let endpoint = r
            .values
            .get("SPIRA_METRICS_ENDPOINT")
            .cloned()
            .filter(|e| !e.trim().is_empty());
        let store = tsd::store::Pusher::new(endpoint);
        let now_iso = reconciler_engine::clock::iso_of(rec.at / 1000);
        let release = ::reconciler::release_of(&r.home);
        for e in &rec.events {
            reconciler_engine::effect::append_event(
                &store,
                &reconciler_engine::effect::RemedyEvent {
                    ts: &now_iso,
                    event: &e.event,
                    kind: reconciler_engine::effect::kind_of(&e.key),
                    key: &e.key,
                    action: &e.action,
                    metric: "gap",
                    before: 1.0,
                    after: None,
                    release: &release,
                },
            );
        }
        rec.log.iter().for_each(|l| self.log_line(l));
        Ok(format!("{} events", rec.events.len()))
    }

    pub fn suspension_reminder_mail(&self, key: &str, input: &str) -> Result<String, String> {
        let job: crate::standing::suspension_reminders::MailJob =
            serde_json::from_str(input).map_err(|e| e.to_string())?;
        self.once(key, || {
            crate::reconcile_host::send_mail(self.mail.as_deref(), &job.mail)
                .inspect_err(|e| self.log_line(&format!("reconciler: {} failed: {e}", job.what)))?;
            self.log_line(&format!("suspension-reminders: {}", job.what));
            Ok(job.what.clone())
        })
    }
}

/// Sends the note `input` holds to the Concierge, under `env`.
pub fn concierge_note(env: Option<&mail::env::Env>, input: &str) -> Result<String, String> {
    let env = env.ok_or("no concierge mail environment configured")?;
    let note: crate::reconciler_flow::Mail =
        serde_json::from_str(input).map_err(|e| e.to_string())?;
    let args = mail::cmds::SendArgs {
        mailbox: "concierge",
        from: Some(reconciler_engine::mail::FROM),
        subject: &note.subject,
        kind: "note",
        default: "",
        class: "",
        bead: "",
        urgent: false,
        digest: false,
        dry_run: false,
        requested_by: "",
    };
    let bd = mail::bead::BdCli { conn_retries: 1 };
    mail::cmds::send(&bd, env, &args, format!("## Note\n{}\n", note.body))
        .map(|o| o.delivered_path.display().to_string())
        .inspect_err(|_| eprintln!("flow.watch: concierge alert failed for: {}", note.subject))
}

/// Mails the operator the deploy verdict `input` holds, folded into a digest.
pub fn operator_note(env: Option<&mail::env::Env>, input: &str) -> Result<String, String> {
    let note: crate::deploy_verdict::Note =
        serde_json::from_str(input).map_err(|e| e.to_string())?;
    operator_mail(
        env,
        "Deploy Verdict <deploy-verdict@spira>",
        &note.subject,
        &note.body,
        true,
    )
    .inspect_err(|_| eprintln!("deploy.verdict: operator mail failed for: {}", note.subject))
}

/// One mail to the operator that is not folded into a digest.
pub fn operator_alert(
    env: Option<&mail::env::Env>,
    from: &str,
    subject: &str,
    body: &str,
) -> Result<String, String> {
    operator_mail(env, from, subject, body, false)
}

fn operator_mail(
    env: Option<&mail::env::Env>,
    from: &str,
    subject: &str,
    body: &str,
    digest: bool,
) -> Result<String, String> {
    let env = env.ok_or("no mail environment configured")?;
    let args = mail::cmds::SendArgs {
        mailbox: "operator",
        from: Some(from),
        subject,
        kind: "alert",
        default: "",
        class: "",
        bead: "",
        urgent: false,
        digest,
        dry_run: false,
        requested_by: "",
    };
    let bd = mail::bead::BdCli { conn_retries: 1 };
    mail::cmds::send(&bd, env, &args, format!("## Alert\n{body}\n"))
        .map(|o| o.delivered_path.display().to_string())
}

/// The mail environment operator alerts are sent under: no bd (an alert needs no tracking bead, and an empty db keeps the mailer from launching one), the operator override deploy.verdict's alerts are admitted by, and the repeat guard overridden because consecutive merges normalise to one subject.
pub fn operator_env(mut env: mail::env::Env) -> mail::env::Env {
    env.db.clear();
    env.repeat_considered = Some(
        "deploy.verdict deduplicates by merge sha; subjects differ only in PR number and sha"
            .into(),
    );
    env.operator_considered =
        Some("deploy.verdict reports a deploy that failed or never went live".into());
    env
}

/// The mail environment the Concierge's alerts are sent under: no bd, as for a note.
pub fn concierge_env(mut env: mail::env::Env) -> mail::env::Env {
    env.db.clear();
    env
}

/// One GET to the heartbeat URL, bounded by the effect's deadline.
pub fn ping(url: &str, spec: &runtime::EffectSpec) -> Result<String, String> {
    if url.is_empty() {
        return Ok("no heartbeat url configured".into());
    }
    let r = ureq::AgentBuilder::new()
        .timeout(Duration::from_millis(spec.deadline_ms))
        .build()
        .get(url)
        .call()
        .map_err(|e| e.to_string())?;
    Ok(format!("status {}", r.status()))
}
