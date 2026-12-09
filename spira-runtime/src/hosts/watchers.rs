use std::path::{Path, PathBuf};

use runtime_watchers::steward_change;

use runtime_host::sources::margin_changed::record_done;
use runtime_watchers::effects::{self, Standing};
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

    fn watchers(&self) -> &runtime_watchers::config::WatcherConfigs {
        &self.watchers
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
        effects::ping(&self.heartbeat_url, spec)
    }

    fn watch_track(&self, input: &str) {
        Effects::watch_track(self, input)
    }

    fn pr_snapshot(&self, input: &str) -> Result<String, String> {
        watched(&self.world).pr_snapshot(&self.forge, &Landed, input)
    }

    fn operator_note(&self, input: &str) -> Result<String, String> {
        effects::operator_note(self.mail.as_deref(), input)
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

    fn wiki_dirty(&self, spec: &runtime::EffectSpec) -> Result<String, String> {
        let input = serde_json::json!({ "wiki": self.world.wiki }).to_string();
        let spec = runtime::EffectSpec {
            input,
            ..spec.clone()
        };
        runtime_host::programs::ask(self.programs.as_deref(), &spec)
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
        self.standing().reconciler_rows_pass(input)
    }

    fn hold_sweep_observe(&self, input: &str) -> Result<String, String> {
        self.standing().hold_sweep_observe(input)
    }

    fn hold_sweep_record(&self, input: &str) -> Result<String, String> {
        self.standing().hold_sweep_record(input)
    }

    fn suspension_reminders_observe(&self, input: &str) -> Result<String, String> {
        self.standing().suspension_reminders_observe(input)
    }

    fn suspension_reminder_mail(&self, key: &str, input: &str) -> Result<String, String> {
        self.standing().suspension_reminder_mail(key, input)
    }

    fn flow_snapshot(&self, input: &str) -> Result<String, String> {
        watched(&self.world).flow_snapshot(input)
    }

    fn flow_status(&self, input: &str) -> Result<String, String> {
        watched(&self.world).flow_status(input)
    }

    fn concierge_note(&self, input: &str) -> Result<String, String> {
        effects::concierge_note(self.concierge_mail.as_deref(), input)
    }
}

impl Effects {
    fn standing(&self) -> Standing<'_> {
        Standing {
            reconciler: &self.reconciler,
            row_host: &self.row_host,
            world: &self.world,
            forge: &self.forge,
            mail: &self.mail,
            landrefs: &self.landrefs,
            memo: &self.memo,
            seams: &self.seams,
            bus: &self.bus,
            enabled: &self.enabled,
            reconciling: &self.reconciling,
        }
    }

    pub(crate) fn once(
        &self,
        key: &str,
        act: impl FnOnce() -> Result<String, String>,
    ) -> Result<String, String> {
        self.standing().once(key, act)
    }

    pub(crate) fn funnel_returned(&self) -> Result<String, String> {
        let handles = self
            .forge_catchup
            .as_ref()
            .ok_or("no forge.changed source is running here")?;
        handles.funnel_returned();
        Ok("forge.changed told Funnel returned".into())
    }

    fn say_review(&self, topic: &str, value: &serde_json::Value) -> Result<(), String> {
        runtime_watchers::review_topics::say(&|n| self.dial.publisher(n), topic, value)
    }
}

fn watched(world: &task_kernel::world::World) -> Watched<'_> {
    Watched(world)
}
