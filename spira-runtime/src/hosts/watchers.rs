use std::path::{Path, PathBuf};

use runtime_watchers::{
    bead_sweep, brain_dirty, claim_count, cr_cadence, deploy_verdict, design_asks, overrides,
    publish_backlog, readiness_dependents, reconciler, reconciler_flow, steward_change,
    supersede_duty, writer_grants,
};

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use runtime::EffectSpec;

use runtime_host::sources::margin_changed::record_done;
use runtime_watchers::world::Watched;

use super::landing::Landed;
use crate::{Effects, Settings};

impl runtime_watchers::Config for Settings {
    fn heartbeat_secs(&self) -> u64 {
        self.heartbeat_secs
    }

    fn ping_deadline_ms(&self) -> u64 {
        Settings::ping_deadline_ms(self)
    }

    fn sweep_secs(&self) -> u64 {
        self.host.sweep_secs
    }

    fn reconciler_backstop_secs(&self) -> u64 {
        self.reconciler_backstop_secs
    }

    fn mail_root(&self) -> &Path {
        &self.world.mail
    }

    fn overrides_dir(&self) -> &Path {
        &self.world.overrides_dir
    }

    fn config_layers(&self) -> Vec<PathBuf> {
        runtime_watchers::wiki_git::layers()
            .unwrap_or_default()
            .into_iter()
            .map(PathBuf::from)
            .collect()
    }

    fn deploy_verdict(&self) -> &deploy_verdict::DeployVerdict {
        &self.watchers.deploy_verdict
    }

    fn cr_cadence(&self) -> &cr_cadence::CrCadence {
        &self.watchers.cr_cadence
    }

    fn design_asks(&self) -> &design_asks::DesignAsks {
        &self.watchers.design_asks
    }

    fn brain_dirty(&self) -> &brain_dirty::BrainDirty {
        &self.watchers.brain_dirty
    }

    fn writer_grants(&self) -> &writer_grants::WriterGrants {
        &self.watchers.writer_grants
    }

    fn supersede_duty(&self) -> &supersede_duty::SupersedeDuty {
        &self.watchers.supersede_duty
    }

    fn claim_count(&self) -> &claim_count::ClaimCount {
        &self.watchers.claim_count
    }

    fn bead_sweep(&self) -> &bead_sweep::BeadSweep {
        &self.watchers.bead_sweep
    }

    fn publish_backlog(&self) -> &publish_backlog::PublishBacklog {
        &self.watchers.publish_backlog
    }

    fn overrides(&self) -> &overrides::Overrides {
        &self.watchers.overrides
    }

    fn readiness_dependents(&self) -> &readiness_dependents::ReadinessDependents {
        &self.watchers.readiness_dependents
    }

    fn reconciler_flow(&self) -> &reconciler_flow::ReconcilerFlow {
        &self.watchers.reconciler_flow
    }

    fn reconciler(&self) -> &reconciler::Reconciler {
        &self.watchers.reconciler
    }

    fn reconciler_reads(&self) -> Vec<reconciler_engine::table::Reads> {
        self.reconciler_rows.reads()
    }

    fn reconciler_row_files(&self) -> Vec<PathBuf> {
        runtime_watchers::row_host::files(&self.reconciler_rows)
    }

    fn reconciler_wake(&self, base: runtime::Wake) -> runtime::Wake {
        runtime_watchers::row_host::wake_of(&self.reconciler_rows, base)
    }
}

impl runtime_watchers::Host for Effects {
    fn run_dir(&self) -> &Path {
        &self.world.run_dir
    }

    fn ping(&self, spec: &runtime::EffectSpec) -> Result<String, String> {
        Effects::ping(self, spec)
    }

    fn watch_track(&self, input: &str) {
        Effects::watch_track(self, input)
    }

    fn pr_snapshot(&self, input: &str) -> Result<String, String> {
        watched(&self.world).pr_snapshot(&self.forge, &Landed, input)
    }

    fn operator_note(&self, input: &str) -> Result<String, String> {
        Effects::operator_note(self, input)
    }

    fn cr_cadence_snapshot(&self, input: &str) -> Result<String, String> {
        watched(&self.world).cr_cadence_snapshot(input)
    }

    fn cr_open(&self) -> Result<String, String> {
        watched(&self.world).cr_open()
    }

    fn margin_deliver(&self, input: &str) -> Result<String, String> {
        watched(&self.world).margin_deliver(&|t, v| self.say_review(t, v), &record_done, input)
    }

    fn margin_publish(&self, input: &str) -> Result<String, String> {
        watched(&self.world).margin_publish(&|t, v| self.say_review(t, v), &record_done, input)
    }

    fn funnel_returned(&self) -> Result<String, String> {
        Effects::funnel_returned(self)
    }

    fn asks_snapshot(&self) -> Result<String, String> {
        watched(&self.world).asks_snapshot()
    }

    fn design_asks_snapshot(&self) -> Result<String, String> {
        watched(&self.world).design_asks_snapshot()
    }

    fn brain_dirty_snapshot(&self) -> Result<String, String> {
        watched(&self.world).brain_dirty_snapshot()
    }

    fn writer_grants_snapshot(&self) -> Result<String, String> {
        watched(&self.world).writer_grants_snapshot()
    }

    fn task_reads_undeclared(&self) -> Result<String, String> {
        watched(&self.world).task_reads_undeclared(crate::groups::all())
    }

    fn supersede_snapshot(&self, known: &str) -> Result<String, String> {
        watched(&self.world).supersede_snapshot(known)
    }

    fn supersede_act(&self, input: &str) -> Result<String, String> {
        watched(&self.world).supersede_act(input)
    }

    fn skuld_drafts_snapshot(&self, input: &str) -> Result<String, String> {
        watched(&self.world).skuld_drafts_snapshot(input)
    }

    fn steward_change_observe(&self, asked: &steward_change::Asked) -> Result<String, String> {
        watched(&self.world).steward_change_observe(asked)
    }

    fn steward_change_act(&self, input: &str) -> Result<String, String> {
        watched(&self.world).steward_change_act(input)
    }

    fn claim_count_snapshot(&self) -> Result<String, String> {
        watched(&self.world).claim_count_snapshot()
    }

    fn sweep_snapshot(&self) -> Result<String, String> {
        watched(&self.world).sweep_snapshot()
    }

    fn sweep_repair(&self, input: &str) -> Result<String, String> {
        watched(&self.world).sweep_repair(input)
    }

    fn publish_backlog_snapshot(&self) -> Result<String, String> {
        watched(&self.world).publish_backlog_snapshot(&Landed, &self.refs)
    }

    fn overrides_apply(&self) -> Result<String, String> {
        watched(&self.world).overrides_apply(&self.overrides_held)
    }

    fn readiness_look(&self, input: &str) -> Result<String, String> {
        watched(&self.world).readiness_look(input)
    }

    fn readiness_dependents(&self, input: &str) -> Result<String, String> {
        watched(&self.world).readiness_dependents(input)
    }

    fn reconciler_rows_pass(&self, input: &str) -> Result<String, String> {
        Effects::reconciler_rows_pass(self, input)
    }

    fn hold_sweep_observe(&self, input: &str) -> Result<String, String> {
        Effects::hold_sweep_observe(self, input)
    }

    fn hold_sweep_record(&self, input: &str) -> Result<String, String> {
        Effects::hold_sweep_record(self, input)
    }

    fn suspension_reminders_observe(&self, input: &str) -> Result<String, String> {
        Effects::suspension_reminders_observe(self, input)
    }

    fn suspension_reminder_mail(&self, key: &str, input: &str) -> Result<String, String> {
        Effects::suspension_reminder_mail(self, key, input)
    }

    fn flow_snapshot(&self, input: &str) -> Result<String, String> {
        watched(&self.world).flow_snapshot(input)
    }

    fn flow_status(&self, input: &str) -> Result<String, String> {
        watched(&self.world).flow_status(input)
    }

    fn concierge_note(&self, input: &str) -> Result<String, String> {
        Effects::concierge_note(self, input)
    }
}

/// Marks a pass running and frees the mark on drop, so two passes never overlap.
struct Passing<'a>(&'a std::sync::atomic::AtomicBool);

impl Drop for Passing<'_> {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

impl Effects {
    fn concierge_note(&self, input: &str) -> Result<String, String> {
        let env = self
            .concierge_mail
            .as_deref()
            .ok_or("no concierge mail environment configured")?;
        let note: runtime_watchers::reconciler_flow::Mail =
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

    /// Gives `forge.changed` its Funnel-returned cause.
    pub(crate) fn funnel_returned(&self) -> Result<String, String> {
        let handles = self
            .forge_catchup
            .as_ref()
            .ok_or("no forge.changed source is running here")?;
        handles.funnel_returned();
        Ok("forge.changed told Funnel returned".into())
    }

    fn operator_note(&self, input: &str) -> Result<String, String> {
        let note: runtime_watchers::deploy_verdict::Note =
            serde_json::from_str(input).map_err(|e| e.to_string())?;
        self.operator_mail(
            "Deploy Verdict <deploy-verdict@spira>",
            &note.subject,
            &note.body,
            true,
        )
        .inspect_err(|_| eprintln!("deploy.verdict: operator mail failed for: {}", note.subject))
    }

    /// One mail to the operator that is not folded into a digest.
    pub fn operator_alert(&self, from: &str, subject: &str, body: &str) -> Result<String, String> {
        self.operator_mail(from, subject, body, false)
    }

    fn operator_mail(
        &self,
        from: &str,
        subject: &str,
        body: &str,
        digest: bool,
    ) -> Result<String, String> {
        let env = self
            .mail
            .as_deref()
            .ok_or("no mail environment configured")?;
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

    /// One pass of the row engine, as a serialised `PassOut`.
    fn reconciler_rows_pass(&self, input: &str) -> Result<String, String> {
        let host = self.row_host.as_ref().ok_or("no row engine configured")?;
        let input: runtime_watchers::row_host::PassIn = serde_json::from_str(input).map_err(|e| e.to_string())?;
        serde_json::to_string(&host.pass(&input)?).map_err(|e| e.to_string())
    }

    /// The reconciler configuration a standing duty reads under, over the host this process is.
    fn standing_config(
        &self,
        input: &runtime_watchers::standing::LookIn,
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
        let mut host = runtime_watchers::reconcile_host::RuntimeHost::new(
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
        cfg.skip_units = runtime_watchers::duty_rows::own_skip_units(&instance);
        Ok(cfg)
    }

    /// One look of a standing duty, serialised as an `Observation`: only the part `read` fills.
    fn standing_observe(
        &self,
        input: &str,
        read: impl FnOnce(&::reconciler::Config, &runtime_watchers::standing::LookIn) -> ::reconciler::Observation,
    ) -> Result<String, String> {
        let input: runtime_watchers::standing::LookIn =
            serde_json::from_str(input).map_err(|e| e.to_string())?;
        let cfg = self.standing_config(&input)?;
        serde_json::to_string(&read(&cfg, &input)).map_err(|e| e.to_string())
    }

    fn hold_sweep_observe(&self, input: &str) -> Result<String, String> {
        // The sweep acts as it reads, so two never run at once.
        if self.reconciling.swap(true, Ordering::SeqCst) {
            return Err("a hold sweep is still running".into());
        }
        let _passing = Passing(&self.reconciling);
        self.standing_observe(input, |cfg, _| ::reconciler::observe_holds(cfg))
    }

    fn suspension_reminders_observe(&self, input: &str) -> Result<String, String> {
        self.standing_observe(input, |cfg, input| {
            ::reconciler::observe_reminders(cfg, &input.reminded)
        })
    }

    /// Runs `act` once per request id: a restart re-issues an effect that has no outcome, and a
    /// remedy or a mail must not go twice for it. The act does not run unless the store says it has not.
    pub(crate) fn once(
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

    fn log_line(&self, line: &str) {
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

    fn hold_sweep_record(&self, input: &str) -> Result<String, String> {
        let r = self.reconciler.as_ref().ok_or("no reconciler configured")?;
        let rec: runtime_watchers::standing::hold_sweep::Record =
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

    fn suspension_reminder_mail(&self, key: &str, input: &str) -> Result<String, String> {
        let job: runtime_watchers::standing::suspension_reminders::MailJob =
            serde_json::from_str(input).map_err(|e| e.to_string())?;
        self.once(key, || {
            runtime_watchers::reconcile_host::send_mail(self.mail.as_deref(), &job.mail)
                .inspect_err(|e| self.log_line(&format!("reconciler: {} failed: {e}", job.what)))?;
            self.log_line(&format!("suspension-reminders: {}", job.what));
            Ok(job.what.clone())
        })
    }

    fn ping(&self, spec: &EffectSpec) -> Result<String, String> {
        if self.heartbeat_url.is_empty() {
            return Ok("no heartbeat url configured".into());
        }
        let r = ureq::AgentBuilder::new()
            .timeout(Duration::from_millis(spec.deadline_ms))
            .build()
            .get(&self.heartbeat_url)
            .call()
            .map_err(|e| e.to_string())?;
        Ok(format!("status {}", r.status()))
    }
}

/// The mail environment operator alerts are sent under: no bd (an alert needs no tracking bead, and an empty db keeps the mailer from launching one), the operator override deploy.verdict's alerts are admitted by, and the repeat guard overridden because consecutive merges normalise to one subject.
pub fn operator_mail(mut env: mail::env::Env) -> mail::env::Env {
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
pub fn concierge_mail(mut env: mail::env::Env) -> mail::env::Env {
    env.db.clear();
    env
}

fn watched(world: &task_kernel::world::World) -> Watched<'_> {
    Watched(world)
}

impl Effects {
    fn say_review(&self, topic: &str, value: &serde_json::Value) -> Result<(), String> {
        runtime_watchers::review_topics::say(&|n| self.dial.publisher(n), topic, value)
    }
}
