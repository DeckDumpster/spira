//! The rows of the service's own tasks: the heartbeat and every watcher of this crate. A host
//! lists them through [`RuntimeWatchers::TASKS`], naming its own settings and effects.

use std::marker::PhantomData;
use std::path::{Path, PathBuf};

use runtime::heartbeat::{self, Heartbeat};
use task_kernel::dirs::{dirs_to_depth, repo_map_files, subdirs};
use task_kernel::topics::{
    HEARS_STOPS, HEARS_WORLD, LAND_REF_TOPICS, PUBLISH_REF_TOPICS, SPIRA_BRANCH_TOPICS,
};
use task_kernel::{Duty, Period, Reads, Settings, Task};


use crate::*;

/// What a row reads of the settings beyond [`Settings`]: each watcher's own pinned config.
pub trait Config: Settings + 'static {
    fn heartbeat_secs(&self) -> u64;
    fn ping_deadline_ms(&self) -> u64;
    fn sweep_secs(&self) -> u64;
    fn reconciler_backstop_secs(&self) -> u64;
    fn mail_root(&self) -> &Path;
    fn overrides_dir(&self) -> &Path;
    /// The config layers an override pass depends on.
    fn config_layers(&self) -> Vec<PathBuf>;
    fn deploy_verdict(&self) -> &deploy_verdict::DeployVerdict;
    fn cr_cadence(&self) -> &cr_cadence::CrCadence;
    fn design_asks(&self) -> &design_asks::DesignAsks;
    fn brain_dirty(&self) -> &brain_dirty::BrainDirty;
    fn writer_grants(&self) -> &writer_grants::WriterGrants;
    fn supersede_duty(&self) -> &supersede_duty::SupersedeDuty;
    fn claim_count(&self) -> &claim_count::ClaimCount;
    fn bead_sweep(&self) -> &bead_sweep::BeadSweep;
    fn publish_backlog(&self) -> &publish_backlog::PublishBacklog;
    fn overrides(&self) -> &overrides::Overrides;
    fn readiness_dependents(&self) -> &readiness_dependents::ReadinessDependents;
    fn reconciler_flow(&self) -> &flow_watch::ReconcilerFlow;
    fn reconciler(&self) -> &reconciler::Reconciler;
    /// What the engine's rows read, which the reconciler row hosts.
    fn reconciler_reads(&self) -> Vec<reconciler_engine::table::Reads>;
    /// The files the engine's rows read.
    fn reconciler_row_files(&self) -> Vec<PathBuf>;
    /// The wake the engine's rows add to the reconciler row's.
    fn reconciler_wake(&self, base: runtime::Wake) -> runtime::Wake;
}

/// What the rows ask of the host's effects.
pub trait Host: 'static {
    fn run_dir(&self) -> &Path;
    fn ping(&self, spec: &runtime::EffectSpec) -> Result<String, String>;
    /// Hands the publisher what an observe was asked with.
    fn watch_track(&self, input: &str);
    fn pr_snapshot(&self, input: &str) -> Result<String, String>;
    fn operator_note(&self, input: &str) -> Result<String, String>;
    fn cr_cadence_snapshot(&self, input: &str) -> Result<String, String>;
    fn cr_open(&self) -> Result<String, String>;
    fn margin_deliver(&self, input: &str) -> Result<String, String>;
    fn margin_publish(&self, input: &str) -> Result<String, String>;
    fn funnel_returned(&self) -> Result<String, String>;
    fn asks_snapshot(&self) -> Result<String, String>;
    fn design_asks_snapshot(&self) -> Result<String, String>;
    /// The wiki's dirty paths, asked of the source program that reads them.
    fn wiki_dirty(&self, spec: &runtime::EffectSpec) -> Result<String, String>;
    fn writer_grants_snapshot(&self) -> Result<String, String>;
    fn task_reads_undeclared(&self) -> Result<String, String>;
    fn supersede_snapshot(&self, known: &str) -> Result<String, String>;
    fn supersede_act(&self, input: &str) -> Result<String, String>;
    fn skuld_drafts_snapshot(&self, input: &str) -> Result<String, String>;
    fn steward_change_observe(&self, asked: &steward_change::Asked) -> Result<String, String>;
    fn steward_change_act(&self, input: &str) -> Result<String, String>;
    fn sweep_snapshot(&self) -> Result<String, String>;
    fn sweep_repair(&self, input: &str) -> Result<String, String>;
    fn publish_backlog_snapshot(&self) -> Result<String, String>;
    fn overrides_apply(&self) -> Result<String, String>;
    fn readiness_look(&self, input: &str) -> Result<String, String>;
    fn readiness_dependents(&self, input: &str) -> Result<String, String>;
    fn reconciler_rows_pass(&self, input: &str) -> Result<String, String>;
    fn hold_sweep_observe(&self, input: &str) -> Result<String, String>;
    fn hold_sweep_record(&self, input: &str) -> Result<String, String>;
    fn suspension_reminders_observe(&self, input: &str) -> Result<String, String>;
    fn suspension_reminder_mail(&self, key: &str, input: &str) -> Result<String, String>;
    fn flow_snapshot(&self, input: &str) -> Result<String, String>;
    fn flow_status(&self, input: &str) -> Result<String, String>;
    fn concierge_note(&self, input: &str) -> Result<String, String>;
}

/// The service's own rows for a host whose settings are `S` and whose effects are `E`.
pub struct RuntimeWatchers<S, E>(PhantomData<(S, E)>);


/// The design pages' directories: the projects directory and each project's `designs`.
pub(crate) fn design_dirs<S: Config>(s: &S) -> Vec<PathBuf> {
    let projects = s.wiki().join("wiki/projects");
    std::iter::once(projects.clone())
        .chain(subdirs(&projects).into_iter().map(|p| p.join("designs")))
        .collect()
}







/// The heartbeat's row: the service's off-box liveness ping, which every host runs.
pub struct HeartbeatRow<S, E>(PhantomData<(S, E)>);

impl<S: Config, E: Host> HeartbeatRow<S, E> {
    pub const TASK: Task<S, E> = Task {
            name: heartbeat::NAME,
            reads: Reads::None,
            plane: runtime::Plane::Work,
            signal: &[],
            boot: Heartbeat::boot,
            cadence_ms: |s| s.heartbeat_secs() * 1000,
            files: |_| vec![],
            units: |_| vec![],
            forge: &[],
            topics: &[],
            period: Some(Period::new(
                Duty::Heartbeat,
                "an off-box liveness ping that only the clock says is due",
                |s| s.heartbeat_secs() * 1000,
            )),
            wake: task_kernel::wake::keep,
            effects: &[heartbeat::PING],
            runners: &[(heartbeat::PING, |e, _, s| e.ping(s))],
            keys: &[&["SPIRA_RUNTIME_HEARTBEAT_URL", "SPIRA_RUNTIME_HEARTBEAT_SECS"]],
            build: |s| {
                Heartbeat {
                    interval_ms: s.heartbeat_secs() * 1000,
                    ping_deadline_ms: s.ping_deadline_ms(),
                }
                .registration()
            },
        };
}
