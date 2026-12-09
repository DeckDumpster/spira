use std::path::{Path, PathBuf};

use runtime_watchers::{
    bead_sweep, brain_dirty, claim_count, cr_cadence, deploy_verdict, design_asks, overrides,
    publish_backlog, readiness_dependents, reconciler, reconciler_flow, steward_change,
    supersede_duty, writer_grants,
};

use crate::{review_topics, Effects, Settings};

impl runtime_watchers::Config for Settings {
    fn heartbeat_secs(&self) -> u64 {
        self.heartbeat_secs
    }

    fn ping_deadline_ms(&self) -> u64 {
        Settings::ping_deadline_ms(self)
    }

    fn sweep_secs(&self) -> u64 {
        self.sweep_secs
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
        crate::wiki_git::layers()
            .unwrap_or_default()
            .into_iter()
            .map(PathBuf::from)
            .collect()
    }

    fn deploy_verdict(&self) -> &deploy_verdict::DeployVerdict {
        &self.deploy_verdict
    }

    fn cr_cadence(&self) -> &cr_cadence::CrCadence {
        &self.cr_cadence
    }

    fn design_asks(&self) -> &design_asks::DesignAsks {
        &self.design_asks
    }

    fn brain_dirty(&self) -> &brain_dirty::BrainDirty {
        &self.brain_dirty
    }

    fn writer_grants(&self) -> &writer_grants::WriterGrants {
        &self.writer_grants
    }

    fn supersede_duty(&self) -> &supersede_duty::SupersedeDuty {
        &self.supersede_duty
    }

    fn claim_count(&self) -> &claim_count::ClaimCount {
        &self.claim_count
    }

    fn bead_sweep(&self) -> &bead_sweep::BeadSweep {
        &self.bead_sweep
    }

    fn publish_backlog(&self) -> &publish_backlog::PublishBacklog {
        &self.publish_backlog
    }

    fn overrides(&self) -> &overrides::Overrides {
        &self.overrides
    }

    fn readiness_dependents(&self) -> &readiness_dependents::ReadinessDependents {
        &self.readiness_dependents
    }

    fn reconciler_flow(&self) -> &reconciler_flow::ReconcilerFlow {
        &self.reconciler_flow
    }

    fn reconciler(&self) -> &reconciler::Reconciler {
        &self.reconciler
    }

    fn reconciler_reads(&self) -> Vec<reconciler_engine::table::Reads> {
        self.reconciler_rows.reads()
    }

    fn reconciler_row_files(&self) -> Vec<PathBuf> {
        crate::row_host::files(self)
    }

    fn reconciler_wake(&self, base: runtime::Wake) -> runtime::Wake {
        crate::row_host::wake_of(self, base)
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
        self.world.pr_snapshot(&self.forge, input)
    }

    fn operator_note(&self, input: &str) -> Result<String, String> {
        Effects::operator_note(self, input)
    }

    fn cr_cadence_snapshot(&self, input: &str) -> Result<String, String> {
        self.world.cr_cadence_snapshot(input)
    }

    fn cr_open(&self) -> Result<String, String> {
        self.world.cr_open()
    }

    fn margin_deliver(&self, input: &str) -> Result<String, String> {
        self.world
            .margin_deliver(&|t, v| review_topics::say(&self.dial, t, v), input)
    }

    fn margin_publish(&self, input: &str) -> Result<String, String> {
        self.world
            .margin_publish(&|t, v| review_topics::say(&self.dial, t, v), input)
    }

    fn funnel_returned(&self) -> Result<String, String> {
        Effects::funnel_returned(self)
    }

    fn asks_snapshot(&self) -> Result<String, String> {
        self.world.asks_snapshot()
    }

    fn design_asks_snapshot(&self) -> Result<String, String> {
        self.world.design_asks_snapshot()
    }

    fn brain_dirty_snapshot(&self) -> Result<String, String> {
        self.world.brain_dirty_snapshot()
    }

    fn writer_grants_snapshot(&self) -> Result<String, String> {
        self.world.writer_grants_snapshot()
    }

    fn task_reads_undeclared(&self) -> Result<String, String> {
        self.world.task_reads_undeclared()
    }

    fn supersede_snapshot(&self, known: &str) -> Result<String, String> {
        self.world.supersede_snapshot(known)
    }

    fn supersede_act(&self, input: &str) -> Result<String, String> {
        self.world.supersede_act(input)
    }

    fn skuld_drafts_snapshot(&self, input: &str) -> Result<String, String> {
        self.world.skuld_drafts_snapshot(input)
    }

    fn steward_change_observe(&self, asked: &steward_change::Asked) -> Result<String, String> {
        self.world.steward_change_observe(asked)
    }

    fn steward_change_act(&self, input: &str) -> Result<String, String> {
        self.world.steward_change_act(input)
    }

    fn claim_count_snapshot(&self) -> Result<String, String> {
        self.world.claim_count_snapshot()
    }

    fn sweep_snapshot(&self) -> Result<String, String> {
        self.world.sweep_snapshot()
    }

    fn sweep_repair(&self, input: &str) -> Result<String, String> {
        self.world.sweep_repair(input)
    }

    fn publish_backlog_snapshot(&self) -> Result<String, String> {
        self.world.publish_backlog_snapshot(&self.refs)
    }

    fn overrides_apply(&self) -> Result<String, String> {
        self.world.overrides_apply(&self.overrides_held)
    }

    fn readiness_look(&self, input: &str) -> Result<String, String> {
        self.world.readiness_look(input)
    }

    fn readiness_dependents(&self, input: &str) -> Result<String, String> {
        self.world.readiness_dependents(input)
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
        self.world.flow_snapshot(input)
    }

    fn flow_status(&self, input: &str) -> Result<String, String> {
        self.world.flow_status(input)
    }

    fn concierge_note(&self, input: &str) -> Result<String, String> {
        Effects::concierge_note(self, input)
    }
}
