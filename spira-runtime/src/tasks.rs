//! The table of tasks the service hosts, split into one slice per family so each family's
//! rows live in their own file under `tasks/`. `all()` walks every family in `FAMILIES` order;
//! `registrations()` and `declare_tasks()` are both read from it.
//!
//! Every family file holds one slice, `TASKS`: each row there is declared, read by
//! `Settings::from_lookup` and named in `SPIRA_TASK_MODES`.
//!
//! A task's contract page under the brain's `wiki/projects/spira/designs/tasks/` is named by
//! [`contract_page`]: `.` and `_` become `-` (`hel.reap_terminal` is `hel-reap-terminal.md`,
//! `sentinel-call` is `sentinel-call.md`).

use runtime::heartbeat::{self, Heartbeat};
use runtime::units;

use crate::review_topics;
use crate::watchers::*;
use crate::{Runner, Settings};

pub mod a;
pub mod b;
pub mod c;
pub mod d;
pub mod e;
pub mod f;
pub mod g;
pub mod h;

/// The run-directory entries whose change is said on a topic: a row that watches the directory
/// is not woken by them.
pub fn published_files(s: &Settings) -> Vec<std::path::PathBuf> {
    let run = &s.world.run_dir;
    let mut files = vec![spira_world::halt_stamp_in(run)];
    files.extend(
        spira_world::sysctl::PLANES
            .iter()
            .map(|p| run.join(format!("world.halted.{}", p.name()))),
    );
    files.extend(
        [
            "world.draining",
            "world.reboot-drain",
            "capacity-pause",
            "capacity-pause.d",
            "holds",
            "scoped-stops",
            "gate-yield",
            "noverdict",
            "queue-throttled",
            "lapsed",
        ]
        .map(|f| run.join(f)),
    );
    files
}

pub use task_kernel::dirs::*;
pub use task_kernel::topics::*;
pub use task_kernel::{Duty, Reads};

/// A row's period and the duty that earns it.
pub type Period = task_kernel::Period<Settings>;
/// One row of the service's task table.
pub type Task = task_kernel::Task<Settings, crate::Effects>;

/// The plane a halt reads for `t`'s effect `name`.
pub fn plane_of(t: &Task, name: &str) -> runtime::Plane {
    t.plane_of(name, SIGNAL_EFFECTS)
}

/// The repository map, the suspension declarations, and the directory a diagnosing agent's verdict lands in.
fn reconciler_files(s: &Settings) -> Vec<std::path::PathBuf> {
    let verdicts = spira_config::hold_diagnosis::dir(&s.world.run_dir);
    repo_map_files(s)
        .into_iter()
        .chain(
            s.reconciler
                .values
                .get("SPIRA_CTRL")
                .map(std::path::PathBuf::from),
        )
        .chain([verdicts])
        .collect()
}

/// Every directory under `root`, `root` first, outside any `.git`; empty when `root` is not a directory.
fn dirs_under(root: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = vec![];
    let mut todo = vec![root.to_path_buf()];
    while let Some(dir) = todo.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        todo.extend(
            entries
                .flatten()
                .filter(|e| e.file_name() != ".git" && e.file_type().is_ok_and(|t| t.is_dir()))
                .map(|e| e.path()),
        );
        out.push(dir);
    }
    out.sort();
    out
}

/// The design pages' directories: the projects directory and each project's `designs`.
fn design_dirs(s: &Settings) -> Vec<std::path::PathBuf> {
    let projects = s.world.wiki.join("wiki/projects");
    std::iter::once(projects.clone())
        .chain(subdirs(&projects).into_iter().map(|p| p.join("designs")))
        .collect()
}

/// Each mailbox's `new` and `cur`, and the mail root, so a mailbox made later is heard.
fn mail_dirs(s: &Settings) -> Vec<std::path::PathBuf> {
    std::iter::once(s.world.mail.clone())
        .chain(
            subdirs(&s.world.mail)
                .into_iter()
                .flat_map(|b| [b.join("new"), b.join("cur")]),
        )
        .collect()
}

/// The brain checkout: every directory outside `.git`, and the two files a commit or an add moves.
fn brain_files(s: &Settings) -> Vec<std::path::PathBuf> {
    if s.world.wiki.as_os_str().is_empty() {
        return vec![];
    }
    let mut files = dirs_under(&s.world.wiki);
    files.extend(["HEAD", "index"].map(|f| s.world.wiki.join(".git").join(f)));
    files
}

/// The files the bead sweep decides from besides the store: each repo's integrations record, the repo map.
fn bead_sweep_files(s: &Settings) -> Vec<std::path::PathBuf> {
    let mut files = vec![s.world.repo_map.clone()];
    files.extend(
        subdirs(&s.world.queue_dir)
            .into_iter()
            .map(|d| d.join("integrations")),
    );
    files
}

/// The release's activation lock, closed when an activation ends.
fn writer_grants_files(s: &Settings) -> Vec<std::path::PathBuf> {
    vec![s
        .world
        .run_dir
        .join("release")
        .join(release::waiting::RECORD)]
}

/// The files an override pass depends on: the declared specs and each config layer.
fn overrides_files(s: &Settings) -> Vec<std::path::PathBuf> {
    std::iter::once(s.world.overrides_dir.clone())
        .chain(
            crate::wiki_git::layers()
                .unwrap_or_default()
                .into_iter()
                .map(std::path::PathBuf::from),
        )
        .collect()
}

/// The service's own tasks: the heartbeat and the watchers of `runtime-watchers`.
pub static CORE: &[Task] = &[
    // Period: an off-box liveness ping, which only the clock can say is due.
    Task { name: heartbeat::NAME, reads: Reads::None, plane: runtime::Plane::Work, signal: &[], boot: Heartbeat::boot, cadence_ms: |s| s.heartbeat_secs * 1000, files: |_| vec![], units: |_| vec![], forge: &[], topics: &[], period: Some(Period::new(Duty::Heartbeat, "an off-box liveness ping that only the clock says is due", |s| s.heartbeat_secs * 1000)), effects: &[heartbeat::PING], runners: &[(heartbeat::PING, |e, _, s| e.ping(s))], keys: &[&["SPIRA_RUNTIME_HEARTBEAT_URL", "SPIRA_RUNTIME_HEARTBEAT_SECS"]], build: |s| Heartbeat { interval_ms: s.heartbeat_secs * 1000, ping_deadline_ms: s.ping_deadline_ms() }.registration() },
    Task { name: deploy_verdict::NAME, reads: Reads::None, plane: runtime::Plane::Work, signal: &[deploy_verdict::OPERATOR_NOTE], boot: deploy_verdict::DeployVerdict::boot, cadence_ms: |_| deploy_verdict::CADENCE_MS, files: |_| vec![], units: |_| vec![], forge: &[runtime::ForgeKind::Push, runtime::ForgeKind::Check], topics: &[], period: None, effects: &[deploy_verdict::OBSERVE, deploy_verdict::OPERATOR_NOTE, WATCH_PUBLISH], runners: &[(deploy_verdict::OBSERVE, |e, _, s| e.world.pr_snapshot(&e.forge, &s.input)), (deploy_verdict::OPERATOR_NOTE, |e, _, s| e.operator_note(&s.input))], keys: &[&["SPIRA_PR_DEPLOY_GIVEUP"]], build: |s| s.deploy_verdict.clone().registration() },
    Task { name: cr_cadence::NAME, reads: Reads::None, plane: runtime::Plane::Work, signal: &[], boot: cr_cadence::CrCadence::boot, cadence_ms: |s| s.cr_cadence.interval_ms, files: |s| dirs_to_depth(&s.world.run_dir.join("cr"), 1), units: |_| vec![], forge: &[], topics: &[], period: None, effects: &[cr_cadence::OBSERVE, cr_cadence::OPEN, WATCH_PUBLISH], runners: &[(cr_cadence::OBSERVE, |e, _, s| {
        e.watch_track(&s.input);
        e.world.cr_cadence_snapshot(&s.input)
    }), (cr_cadence::OPEN, |e, _, _| e.world.cr_open())], keys: &[&["SPIRA_RUNTIME_CR_CADENCE_SECS", "SPIRA_CR_TZ", "SPIRA_CR_OPEN_HOUR", "SPIRA_CR_STALE_DAYS"]], build: |s| s.cr_cadence.clone().registration() },
    Task { name: margin_comments::NAME, reads: Reads::None, plane: runtime::Plane::Work, signal: &[], boot: margin_comments::MarginComments::boot, cadence_ms: |s| s.sweep_secs * 1000, files: |_| vec![], units: |_| vec![], forge: &[], topics: &[], period: None, effects: &[margin_comments::DELIVER, margin_comments::PUBLISH, WATCH_PUBLISH], runners: &[(margin_comments::DELIVER, |e, _, s| e.world.margin_deliver(&|t, v| review_topics::say(&e.dial, t, v), &s.input)), (margin_comments::PUBLISH, |e, _, s| e.world.margin_publish(&|t, v| review_topics::say(&e.dial, t, v), &s.input))], keys: &[&["SPIRA_RUNTIME_SWEEP_SECS"]], build: |s| margin_comments::MarginComments { sweep_ms: s.sweep_secs * 1000 }.registration() },
    Task { name: forge_hook::NAME, reads: Reads::None, plane: runtime::Plane::Work, signal: &[], boot: forge_hook::ForgeHook::boot, cadence_ms: |s| s.sweep_secs * 1000, files: |_| vec![], units: |_| vec![], forge: &[], topics: &[], period: None, effects: &[forge_hook::FUNNEL_RETURNED, WATCH_PUBLISH], runners: &[(forge_hook::FUNNEL_RETURNED, |e, _, _| e.funnel_returned())], keys: &[&["SPIRA_RUNTIME_SWEEP_SECS"]], build: |_| forge_hook::ForgeHook.registration() },
    Task { name: asks::NAME, reads: Reads::Looks { wakes: &["planning/", "lifecycle/"], looks: &["readiness/"] }, plane: runtime::Plane::Work, signal: &[], boot: asks::Asks::boot, cadence_ms: |s| s.sweep_secs * 1000, files: design_dirs, units: |_| vec![], forge: &[], topics: &[], period: None, effects: &[asks::OBSERVE, WATCH_PUBLISH], runners: &[(asks::OBSERVE, |e, _, s| {
        e.watch_track(&s.input);
        e.world.asks_snapshot()
    })], keys: &[&["SPIRA_RUNTIME_SWEEP_SECS"]], build: |s| asks::Asks { interval_ms: s.sweep_secs * 1000 }.registration() },
    Task { name: design_asks::NAME, reads: Reads::Only(&["planning/", "lifecycle/"]), plane: runtime::Plane::Work, signal: &[], boot: design_asks::DesignAsks::boot, cadence_ms: |s| s.design_asks.interval_ms, files: |s| design_dirs(s).into_iter().chain(mail_dirs(s)).collect(), units: |_| vec![], forge: &[], topics: &[], period: None, effects: &[design_asks::OBSERVE, WATCH_PUBLISH], runners: &[(design_asks::OBSERVE, |e, _, s| {
        e.watch_track(&s.input);
        e.world.design_asks_snapshot()
    })], keys: &[&["SPIRA_RUNTIME_DESIGN_ASKS_SECS"]], build: |s| s.design_asks.clone().registration() },
    Task { name: brain_dirty::NAME, reads: Reads::None, plane: runtime::Plane::Work, signal: &[], boot: brain_dirty::BrainDirty::boot, cadence_ms: |s| s.brain_dirty.interval_ms, files: brain_files, units: |_| vec![], forge: &[], topics: &[], period: None, effects: &[brain_dirty::OBSERVE, WATCH_PUBLISH], runners: &[(brain_dirty::OBSERVE, |e, _, s| {
        e.watch_track(&s.input);
        e.world.brain_dirty_snapshot()
    })], keys: &[&["SPIRA_RUNTIME_BRAIN_DIRTY_SECS", "SPIRA_BRAIN_DIRTY_AGE"]], build: |s| s.brain_dirty.clone().registration() },
    Task { name: writer_grants::NAME, reads: Reads::None, plane: runtime::Plane::Work, signal: &[], boot: writer_grants::WriterGrants::boot, cadence_ms: |s| s.writer_grants.interval_ms, files: writer_grants_files, units: |_| vec![], forge: &[], topics: &[spira_pub::topics::SERVE_LC, spira_pub::topics::WRITER_GRANTS], period: None, effects: &[writer_grants::OBSERVE, WATCH_PUBLISH], runners: &[(writer_grants::OBSERVE, |e, _, s| {
        e.watch_track(&s.input);
        e.world.writer_grants_snapshot()
    })], keys: &[&["SPIRA_RUNTIME_WRITER_GRANTS_SECS"]], build: |s| s.writer_grants.clone().registration() },
    Task { name: wake_audit::NAME, reads: Reads::Only(&["task-reads/"]), plane: runtime::Plane::Work, signal: &[], boot: wake_audit::WakeAudit::boot, cadence_ms: |s| s.sweep_secs * 1000, files: |_| vec![], units: |_| vec![], forge: &[], topics: &[], period: None, effects: &[wake_audit::READS, WATCH_PUBLISH], runners: &[(wake_audit::READS, |e, _, s| {
        e.watch_track(&s.input);
        e.world.task_reads_undeclared()
    })], keys: &[&["SPIRA_RUNTIME_SWEEP_SECS"]], build: |s| wake_audit::WakeAudit { interval_ms: s.sweep_secs * 1000 }.registration() },
    Task { name: supersede_duty::NAME, reads: Reads::Looks { wakes: &["lifecycle/", "readiness/"], looks: &["locks/lifecycle/", "planning/"] }, plane: runtime::Plane::Work, signal: &[], boot: supersede_duty::SupersedeDuty::boot, cadence_ms: |s| s.supersede_duty.interval_ms, files: |_| vec![], units: |_| vec![], forge: &[], topics: &[], period: None, effects: &[supersede_duty::OBSERVE, supersede_duty::ACT, WATCH_PUBLISH], runners: &[(supersede_duty::OBSERVE, |e, _, s| {
        let asked: supersede_duty::Asked = serde_json::from_str(&s.input).unwrap_or_default();
        e.watch_track(&asked.watch);
        e.world.supersede_snapshot(&serde_json::to_string(&asked.known).unwrap_or_default())
    }), (supersede_duty::ACT, |e, _, s| e.world.supersede_act(&s.input))], keys: &[&["SPIRA_RUNTIME_SUPERSEDE_DUTY_SECS"]], build: |s| s.supersede_duty.clone().registration() },
    Task { name: skuld_drafts::NAME, reads: Reads::Looks { wakes: &["lifecycle/", "planning/"], looks: &["locks/lifecycle/"] }, plane: runtime::Plane::Work, signal: &[], boot: skuld_drafts::SkuldDrafts::boot, cadence_ms: |_| skuld_drafts::CADENCE_MS, files: |_| vec![], units: |_| vec![], forge: &[], topics: &[], period: None, effects: &[skuld_drafts::OBSERVE, WATCH_PUBLISH], runners: &[(skuld_drafts::OBSERVE, |e, _, s| {
        let asked: skuld_drafts::Asked = serde_json::from_str(&s.input).unwrap_or_default();
        e.watch_track(if asked.watch.is_empty() { &s.input } else { &asked.watch });
        e.world.skuld_drafts_snapshot(&s.input)
    })], keys: &[&["SPIRA_SKULD_LABEL", "SPIRA_STEWARD_DEADLINE_SECS"]], build: |_| skuld_drafts::SkuldDrafts.registration() },
    Task { name: steward_change::NAME, reads: Reads::Looks { wakes: &["lifecycle/", "planning/", "facts/"], looks: &["locks/lifecycle/", "readiness/"] }, plane: runtime::Plane::Work, signal: &[], boot: steward_change::StewardChange::boot, cadence_ms: |_| steward_change::CADENCE_MS, files: |_| vec![], units: |_| vec![], forge: &[], topics: &[], period: None, effects: &[steward_change::OBSERVE, steward_change::ACT, WATCH_PUBLISH], runners: &[(steward_change::OBSERVE, |e, _, s| {
        let asked: steward_change::Asked = serde_json::from_str(&s.input).unwrap_or_default();
        e.watch_track(if asked.watch.is_empty() { &s.input } else { &asked.watch });
        e.world.steward_change_observe(&asked)
    }), (steward_change::ACT, |e, _, s| e.world.steward_change_act(&s.input))], keys: &[&["SPIRA_STEWARD_DEADLINE_SECS"]], build: |_| steward_change::StewardChange.registration() },
    Task { name: claim_count::NAME, reads: Reads::Looks { wakes: &["lifecycle/", "readiness/"], looks: &["locks/lifecycle/"] }, plane: runtime::Plane::Work, signal: &[], boot: claim_count::ClaimCount::boot, cadence_ms: |s| s.claim_count.interval_ms, files: |_| vec![], units: |_| vec![], forge: &[], topics: &[], period: None, effects: &[claim_count::OBSERVE, WATCH_PUBLISH], runners: &[(claim_count::OBSERVE, |e, _, s| {
        e.watch_track(&s.input);
        e.world.claim_count_snapshot()
    })], keys: &[&["SPIRA_RUNTIME_CLAIM_COUNT_SECS", "SPIRA_CLAIM_PAGE_EVERY"]], build: |s| s.claim_count.clone().registration() },
    Task { name: bead_sweep::NAME, reads: Reads::Looks { wakes: &["lifecycle/", "readiness/", "planning/"], looks: &["locks/lifecycle/"] }, plane: runtime::Plane::Work, signal: &[], boot: bead_sweep::BeadSweep::boot, cadence_ms: |s| s.bead_sweep.interval_ms, files: bead_sweep_files, units: |_| vec![], forge: &[], topics: HEARS_STOPS, period: None, effects: &[bead_sweep::OBSERVE, bead_sweep::REPAIR, WATCH_PUBLISH], runners: &[(bead_sweep::OBSERVE, |e, _, s| {
        e.watch_track(&s.input);
        e.world.sweep_snapshot()
    }), (bead_sweep::REPAIR, |e, _, s| e.world.sweep_repair(&s.input))], keys: &[&["SPIRA_RUNTIME_BEAD_SWEEP_SECS", "SPIRA_BEAD_SWEEP_HOLD_MIN", "SPIRA_BEAD_SWEEP_REWORK_MIN", "SPIRA_BEAD_SWEEP_CERT_MIN", "SPIRA_BEAD_SWEEP_WAIT_MIN", "SPIRA_BEAD_SWEEP_BATCH_MIN", "SPIRA_SCOPED_STOP_REVIEW_SECS"]], build: |s| s.bead_sweep.clone().registration() },
    Task { name: publish_backlog::NAME, reads: Reads::None, plane: runtime::Plane::Work, signal: &[], boot: publish_backlog::PublishBacklog::boot, cadence_ms: |s| s.publish_backlog.interval_ms, files: repo_map_files, units: |_| vec![], forge: &[], topics: &[LAND_REF_TOPICS, PUBLISH_REF_TOPICS], period: None, effects: &[publish_backlog::OBSERVE, WATCH_PUBLISH], runners: &[(publish_backlog::OBSERVE, |e, _, s| {
        e.watch_track(&s.input);
        e.world.publish_backlog_snapshot(&e.refs)
    })], keys: &[&["SPIRA_RUNTIME_PUBLISH_BACKLOG_SECS", "SPIRA_RUNTIME_PUBLISH_BACKLOG_RECHECK_SECS", "SPIRA_LOCAL_BACKLOG_COUNT", "SPIRA_LOCAL_BACKLOG_AGE"]], build: |s| s.publish_backlog.clone().registration() },
    Task { name: overrides::NAME, reads: Reads::None, plane: runtime::Plane::Work, signal: &[], boot: overrides::Overrides::boot, cadence_ms: |s| s.overrides.interval_ms, files: overrides_files, units: |_| vec![a::sentinel_pass::LANDING_RUN_UNIT.to_string()], forge: &[], topics: &[], period: None, effects: &[overrides::APPLY, WATCH_PUBLISH], runners: &[(overrides::APPLY, |e, _, _| e.world.overrides_apply(&e.overrides_held))], keys: &[&["SPIRA_RUNTIME_OVERRIDES_SECS", "SPIRA_OVERRIDES"]], build: |s| s.overrides.clone().registration() },
    Task { name: readiness_dependents::NAME, reads: Reads::Looks { wakes: &["lifecycle/"], looks: &["planning/", "readiness/"] }, plane: runtime::Plane::Work, signal: &[], boot: readiness_dependents::ReadinessDependents::boot, cadence_ms: |s| s.readiness_dependents.interval_ms, files: |_| vec![], units: |_| vec![], forge: &[], topics: &[], period: None, effects: &[readiness_dependents::LOOK, readiness_dependents::RUN], runners: &[(readiness_dependents::LOOK, |e, _, s| e.world.readiness_look(&s.input)), (readiness_dependents::RUN, |e, _, s| e.world.readiness_dependents(&s.input))], keys: &[&["SPIRA_RUNTIME_READINESS_DEPENDENTS_SECS"]], build: |s| s.readiness_dependents.clone().registration() },
    Task { name: reconciler::NAME, reads: Reads::Looks { wakes: &["lifecycle/", "readiness/", "batches/", "planning/", "gates/", "deliveries/"], looks: &["locks/lifecycle/", "history/", "facts/"] }, plane: runtime::Plane::Work, signal: &[], boot: reconciler::Reconciler::boot, cadence_ms: |_| 0, files: |s| reconciler_files(s).into_iter().chain(crate::row_host::files(s)).collect(), units: |_| vec!["*".to_string()], forge: &[runtime::ForgeKind::JobQueued, runtime::ForgeKind::JobLeftQueue], topics: &[LAND_REF_TOPICS, SPIRA_BRANCH_TOPICS], period: Some(Period::new(Duty::Backstop, "finds what a lost or unpublished event hid, including free disk and untagged images, which no event reports", |s| s.reconciler_backstop_secs * 1000)), effects: &[reconciler_rows::PASS], runners: &[(reconciler_rows::PASS, |e, _, s| e.reconciler_rows_pass(&s.input))], keys: &[&["SPIRA_RUNTIME_RECONCILER_BACKSTOP_SECS", "SPIRA_RUNES", "SPIRA_STRANDED_RUNNER_MIN_AGE", "SPIRA_LC_PASSWORD_FILE"], ::reconciler::Config::KEYS, ::reconciler_engine::table::EngineConfig::KEYS], build: |s| reconciler_rows::hosting(s.reconciler.clone(), s.task_modes.get(reconciler::NAME) == Some(&runtime::Mode::Act), &s.reconciler_rows.reads()) },
    Task { name: standing::hold_sweep::NAME, reads: Reads::Looks { wakes: &["lifecycle/", "readiness/", "planning/"], looks: &["locks/lifecycle/", "history/", "deliveries/", "asks/"] }, plane: runtime::Plane::Work, signal: &[], boot: standing::hold_sweep::HoldSweep::boot, cadence_ms: |_| 0, files: |s| vec![spira_config::hold_diagnosis::dir(&s.world.run_dir)], units: |_| vec![], forge: &[], topics: &[SPIRA_BRANCH_TOPICS], period: None, effects: &[standing::hold_sweep::OBSERVE, standing::hold_sweep::RECORD], runners: &[(standing::hold_sweep::OBSERVE, |e, _, s| e.hold_sweep_observe(&s.input)), (standing::hold_sweep::RECORD, |e, _, s| e.hold_sweep_record(&s.input))], keys: &[&["SPIRA_RUNES", "SPIRA_STRANDED_RUNNER_MIN_AGE", "SPIRA_LC_PASSWORD_FILE"], ::reconciler::Config::KEYS], build: |s| standing::hold_sweep::HoldSweep { values: s.reconciler.values.clone() }.registration() },
    Task { name: standing::suspension_reminders::NAME, reads: Reads::Looks { wakes: &["lifecycle/"], looks: &["deliveries/", "readiness/", "locks/lifecycle/"] }, plane: runtime::Plane::Work, signal: &[], boot: standing::suspension_reminders::SuspensionReminders::boot, cadence_ms: |_| 0, files: |s| s.reconciler.values.get("SPIRA_CTRL").map(std::path::PathBuf::from).into_iter().collect(), units: |_| vec![], forge: &[], topics: &[], period: None, effects: &[standing::suspension_reminders::OBSERVE, standing::suspension_reminders::MAIL], runners: &[(standing::suspension_reminders::OBSERVE, |e, _, s| e.suspension_reminders_observe(&s.input)), (standing::suspension_reminders::MAIL, |e, k, s| e.suspension_reminder_mail(k, &s.input))], keys: &[&["SPIRA_RUNES", "SPIRA_STRANDED_RUNNER_MIN_AGE", "SPIRA_LC_PASSWORD_FILE"], ::reconciler::Config::KEYS], build: |s| standing::suspension_reminders::SuspensionReminders { values: s.reconciler.values.clone() }.registration() },
    // Wakes on its store prefixes and file, and on the deadlines each look arms; each look appends one backlog sample to the baseline.
    Task { name: reconciler_flow::NAME, reads: Reads::Looks { wakes: &["lifecycle/", "planning/"], looks: &["readiness/", "locks/lifecycle/"] }, plane: runtime::Plane::Work, signal: &[], boot: reconciler_flow::ReconcilerFlow::boot, cadence_ms: |s| s.reconciler_flow.look_gap_ms, files: |s| vec![s.world.run_dir.join("tsd/.bead-stage-checkpoint-lifecycle.json"), tsd::family_path(&s.world.run_dir, "slots")], units: |_| vec![], forge: &[], topics: HEARS_WORLD, period: None, effects: &[reconciler_flow::OBSERVE, reconciler_flow::STATUS, reconciler_flow::MAIL], runners: &[(reconciler_flow::OBSERVE, |e, _, s| e.world.flow_snapshot(&s.input)), (reconciler_flow::STATUS, |e, _, s| e.world.flow_status(&s.input)), (reconciler_flow::MAIL, |e, _, s| e.concierge_note(&s.input))], keys: &[&["SPIRA_RUNTIME_RECONCILER_BACKSTOP_SECS", "SPIRA_FLOW_WINDOW_HOURS", "SPIRA_FLOW_BASELINE_HOURS", "SPIRA_FLOW_GRACE_SECS", "SPIRA_FLOW_UNOBSERVABLE_GRACE_SECS", "SPIRA_FLOW_REWORK_WINDOW_HOURS", "SPIRA_FLOW_SENTINEL_PERIOD_SECS", "SPIRA_RECONCILER_SHADOW_KINDS"]], build: |s| s.reconciler_flow.clone().registration() },
];

/// Every family's slice, in boot order. A new family file under `tasks/` joins here.
pub static FAMILIES: &[&[Task]] = &[
    CORE,
    a::TASKS,
    b::TASKS,
    c::TASKS,
    d::TASKS,
    e::TASKS,
    f::TASKS,
    g::TASKS,
    h::TASKS,
];

/// The prefixes every `Only` row declares, each once: what the store's projection must keep current.
pub fn watched_prefixes() -> Vec<&'static str> {
    prefixes_of(self::all())
}

fn prefixes_of<'a>(rows: impl Iterator<Item = &'a Task>) -> Vec<&'static str> {
    let mut all: Vec<&'static str> = rows
        .flat_map(|t| t.reads.prefixes().iter().copied())
        .collect();
    all.sort_unstable();
    all.dedup();
    all
}

/// Every file and directory any row declares under `s`, each once: what the files source must watch.
pub fn watched_files(s: &Settings) -> Vec<std::path::PathBuf> {
    files_of(self::all(), s)
}

/// Every forge kind any row declares: what the forge source admits.
pub fn forge_kinds(s: &Settings) -> std::collections::BTreeSet<runtime::ForgeKind> {
    self::all()
        .flat_map(|t| t.forge.iter().copied())
        .chain(crate::row_host::forge_kinds(s))
        .collect()
}

/// Every topic filter any row declares, each once: what the `topic.changed` source subscribes to.
pub fn declared_topics(s: &Settings) -> Vec<String> {
    let mut all: Vec<String> = self::all().flat_map(|t| topics_for(t, s)).collect();
    all.sort_unstable();
    all.dedup();
    all
}

pub fn topics_of<'a>(rows: impl Iterator<Item = &'a Task>) -> Vec<String> {
    let mut all: Vec<String> = rows.flat_map(topic_filters).collect();
    all.sort_unstable();
    all.dedup();
    all
}

fn files_of<'a>(rows: impl Iterator<Item = &'a Task>, s: &Settings) -> Vec<std::path::PathBuf> {
    let mut all: Vec<std::path::PathBuf> = rows.flat_map(|t| (t.files)(s)).collect();
    all.sort_unstable();
    all.dedup();
    all
}

/// Every task in every family, in `FAMILIES` order.
pub fn all() -> impl Iterator<Item = &'static Task> {
    FAMILIES.iter().flat_map(|f| f.iter())
}

/// The page for task `name` among [`CONTRACT_PAGES`]: `.` and `_` become `-`, so
/// `intake.kit_bump` is `intake-kit-bump` (the file `intake-kit-bump.md`). Task names are
/// otherwise already page names.
pub fn contract_page(name: &str) -> String {
    name.replace(['.', '_'], "-")
}

/// Every task contract page, by basename without `.md`: the listing of the brain's
/// `wiki/projects/spira/designs/tasks/` at brain commit f0573d98, less its hub
/// (`task-contracts`) and `retired`. Copied here because tests run in the test sandbox, which
/// hides the home the brain lives in. A contract added there is added here in the commit that
/// adds its task. The three `source-*` pages are the sources in `tasks::g`, not rows.
pub const CONTRACT_PAGES: &[&str] = &[
    "asks-verify",
    "batcher-forge",
    "batcher-local",
    "cockpit-tier-5s",
    "cockpit-tier-600s",
    "cockpit-tier-60s",
    "gate-worker",
    "hel-reap-stale",
    "hel-reap-terminal",
    "hel-sweep",
    "inbox-notify",
    "incident-alarms",
    "incident-probe",
    "incident-settle",
    "intake-filings",
    "intake-gh",
    "intake-kit-bump",
    "landing",
    "lc-ship",
    "mail-answers",
    "mail-tidy",
    "persona-ops",
    "publish",
    "queue-step",
    "content-close",
    "heimdall-watch",
    "lifecycle-section",
    "reconciler",
    "sentinel-call",
    "sentinel-pass",
    "sift",
    "source-mail-arrived",
    "source-submission",
    "source-unit-ran",
    "submission-provision",
    "sweep-archive",
    "sweep-reclaim",
    "sweep-target",
    "sweep-tsd",
    "trigger-groom",
    "trigger-mimir",
    "trigger-warden",
    "watch-backup-age",
    "watch-ci-spill",
    "watch-mend",
    "watch-off-box",
    "watch-pass-rate",
    "watch-perf",
    "watch-refusals",
    "watch-runtime",
    "watch-skew",
    "watch-sop-lint",
    "watch-tower",
];

/// Each task name and each stream claimed by more than one row across `families`.
pub fn clashes(families: &[&[Task]]) -> Vec<String> {
    let mut names = std::collections::BTreeMap::<&str, usize>::new();
    let mut streams = std::collections::BTreeMap::<&str, usize>::new();
    for t in families.iter().flat_map(|f| f.iter()) {
        *names.entry(t.name).or_default() += 1;
        *streams.entry(t.stream()).or_default() += 1;
    }
    let twice = |kind: &str, m: std::collections::BTreeMap<&str, usize>| {
        m.into_iter()
            .filter(|(_, n)| *n > 1)
            .map(|(k, n)| format!("{kind} {k} x{n}"))
            .collect::<Vec<_>>()
    };
    let mut out = twice("name", names);
    out.extend(twice("stream", streams));
    out
}

/// Effects more than one task emits: the watch publish, and the unit manager's verbs
/// (`runtime::units::EFFECTS`), each run on `Effects::units`.
pub static SHARED: &[(&str, Runner)] = &[
    (WATCH_PUBLISH, |e, _, s| e.watch_publish(&s.input)),
    (units::UNIT_START, |e, _, s| e.unit(s)),
    (units::UNIT_STOP, |e, _, s| e.unit(s)),
    (units::UNIT_RESTART, |e, _, s| e.unit(s)),
    (units::UNIT_FACTS, |e, _, s| e.unit(s)),
    (units::UNIT_START_INSTALLED, |e, _, s| e.unit(s)),
];

/// Effects that run through a halt whichever task asks for them: a watch topic is how a stopped
/// world still reaches the Concierge.
pub const SIGNAL_EFFECTS: &[&str] = &[WATCH_PUBLISH];

/// Every effect on the signal plane, with what its runner touches. Reviewed by hand against
/// the runner: each pages, sends mail, wakes a reader or publishes (or, for a
/// `Signal` task, reads), and none writes the lifecycle store, starts a unit or touches git.
/// A signal effect missing here is one [`signal_violations`] reports.
pub const SIGNAL_SAFE: &[(&str, &str)] = &[
    (
        WATCH_PUBLISH,
        "publishes a watch row's conditions to watch/<row>/<subject> on the broker",
    ),
    (
        g::mail_wake::OBSERVE,
        "reads each mailbox's unread age and count",
    ),
    (
        g::mail_wake::WAKE,
        "runs the mailbox reader's own wake command through the process port",
    ),
    (
        e::incident_probe::OBSERVE,
        "reads the newest probe attempt under the run dir",
    ),
    (
        e::incident_probe::SEND,
        "mails the probe through the mail store (bdq); refuses any other mailbox",
    ),
    (
        b::incident_alarms::PAGE,
        "pages: mail send of an operator ask, the maildir fallback when it fails",
    ),
    (
        b::incident_alarms::FLOOR_ASK,
        "pages the floor ask through the same delivery",
    ),
    (
        e::inbox_notify::ASK,
        "mails the operator a question (watchd send)",
    ),
    (
        e::inbox_notify::CONCIERGE_NOTE,
        "mails the Concierge a note (watchd send)",
    ),
    (
        deploy_verdict::OPERATOR_NOTE,
        "mails the operator a note (mail send)",
    ),
    (
        g::concierge_ensure::ALERT,
        "mails the operator an alert (alert::send)",
    ),
    (e::watch_backup_age::MAIL, "mails an alert (alert::send)"),
    (e::watch_pass_rate::MAIL, "mails an alert (alert::send)"),
    (e::watch_store_unit::MAIL, "mails an alert (alert::send)"),
];

/// Every signal-plane effect of `rows` that is a unit verb or is not reviewed in
/// [`SIGNAL_SAFE`]: a halt would let it do the world's work.
pub fn signal_violations<'a>(rows: impl Iterator<Item = &'a Task>) -> Vec<String> {
    let safe: Vec<&str> = SIGNAL_SAFE.iter().map(|(n, _)| *n).collect();
    let mut out = vec![];
    for t in rows {
        for e in t
            .effects
            .iter()
            .chain(t.signal)
            .filter(|e| plane_of(t, e) == runtime::Plane::Signal)
        {
            if units::EFFECTS.contains(e) {
                out.push(format!(
                    "{}: {e} is a unit verb on the signal plane",
                    t.name
                ));
            } else if !safe.contains(e) {
                out.push(format!(
                    "{}: {e} is on the signal plane but SIGNAL_SAFE does not clear it",
                    t.name
                ));
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Every runner by effect name. A name owned twice keeps the first; `owners` shows the clash.
pub fn routes() -> std::collections::BTreeMap<&'static str, Runner> {
    let mut out = std::collections::BTreeMap::new();
    for (name, r) in all().flat_map(|t| t.runners.iter()).chain(SHARED) {
        out.entry(*name).or_insert(*r);
    }
    out
}

/// Each effect name with how many places supply its runner.
pub fn owners() -> std::collections::BTreeMap<&'static str, usize> {
    let mut out = std::collections::BTreeMap::new();
    for (name, _) in all().flat_map(|t| t.runners.iter()).chain(SHARED) {
        *out.entry(*name).or_default() += 1;
    }
    out
}

