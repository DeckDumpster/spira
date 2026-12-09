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

use crate::topic_feed::{self, TopicFeedWatch};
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
    fn reconciler_flow(&self) -> &reconciler_flow::ReconcilerFlow;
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
    fn brain_dirty_snapshot(&self) -> Result<String, String>;
    fn writer_grants_snapshot(&self) -> Result<String, String>;
    fn task_reads_undeclared(&self) -> Result<String, String>;
    fn supersede_snapshot(&self, known: &str) -> Result<String, String>;
    fn supersede_act(&self, input: &str) -> Result<String, String>;
    fn skuld_drafts_snapshot(&self, input: &str) -> Result<String, String>;
    fn steward_change_observe(&self, asked: &steward_change::Asked) -> Result<String, String>;
    fn steward_change_act(&self, input: &str) -> Result<String, String>;
    fn claim_count_snapshot(&self) -> Result<String, String>;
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

/// Every directory under `root`, `root` first, outside any `.git`; empty when `root` is not a directory.
fn dirs_under(root: &Path) -> Vec<PathBuf> {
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
fn design_dirs<S: Config>(s: &S) -> Vec<PathBuf> {
    let projects = s.wiki().join("wiki/projects");
    std::iter::once(projects.clone())
        .chain(subdirs(&projects).into_iter().map(|p| p.join("designs")))
        .collect()
}

/// Each mailbox's `new` and `cur`, and the mail root, so a mailbox made later is heard.
fn mail_dirs<S: Config>(s: &S) -> Vec<PathBuf> {
    std::iter::once(s.mail_root().to_path_buf())
        .chain(
            subdirs(s.mail_root())
                .into_iter()
                .flat_map(|b| [b.join("new"), b.join("cur")]),
        )
        .collect()
}

/// The brain checkout: every directory outside `.git`, and the two files a commit or an add moves.
fn brain_files<S: Config>(s: &S) -> Vec<PathBuf> {
    if s.wiki().as_os_str().is_empty() {
        return vec![];
    }
    let mut files = dirs_under(s.wiki());
    files.extend(["HEAD", "index"].map(|f| s.wiki().join(".git").join(f)));
    files
}

/// The files the bead sweep decides from besides the store: each repo's integrations record, the repo map.
fn bead_sweep_files<S: Config>(s: &S) -> Vec<PathBuf> {
    let mut files = vec![s.repo_map().to_path_buf()];
    files.extend(
        subdirs(s.queue_dir())
            .into_iter()
            .map(|d| d.join("integrations")),
    );
    files
}

/// The release's activation lock, closed when an activation ends.
fn writer_grants_files<S: Config>(s: &S) -> Vec<PathBuf> {
    vec![s.run_dir().join("release").join(release::waiting::RECORD)]
}

/// The files an override pass depends on: the declared specs and each config layer.
fn overrides_files<S: Config>(s: &S) -> Vec<PathBuf> {
    std::iter::once(s.overrides_dir().to_path_buf())
        .chain(s.config_layers())
        .collect()
}

/// The repository map, the suspension declarations, and the directory a diagnosing agent's verdict lands in.
fn reconciler_files<S: Config>(s: &S) -> Vec<PathBuf> {
    let verdicts = spira_config::hold_diagnosis::dir(s.run_dir());
    repo_map_files(s)
        .into_iter()
        .chain(s.reconciler().values.get("SPIRA_CTRL").map(PathBuf::from))
        .chain([verdicts])
        .collect()
}

impl<S: Config, E: Host> RuntimeWatchers<S, E> {
    pub const TASKS: &'static [Task<S, E>] = &[
        Task {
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
        },
        Task {
            name: deploy_verdict::NAME,
            reads: Reads::None,
            plane: runtime::Plane::Work,
            signal: &[deploy_verdict::OPERATOR_NOTE],
            boot: deploy_verdict::DeployVerdict::boot,
            cadence_ms: |_| deploy_verdict::CADENCE_MS,
            files: |_| vec![],
            units: |_| vec![],
            forge: &[runtime::ForgeKind::Push, runtime::ForgeKind::Check],
            topics: &[],
            period: None,
            wake: task_kernel::wake::keep,
            effects: &[
                deploy_verdict::OBSERVE,
                deploy_verdict::OPERATOR_NOTE,
                WATCH_PUBLISH,
            ],
            runners: &[
                (deploy_verdict::OBSERVE, |e, _, s| e.pr_snapshot(&s.input)),
                (deploy_verdict::OPERATOR_NOTE, |e, _, s| {
                    e.operator_note(&s.input)
                }),
            ],
            keys: &[&["SPIRA_PR_DEPLOY_GIVEUP"]],
            build: |s| s.deploy_verdict().clone().registration(),
        },
        Task {
            name: cr_cadence::NAME,
            reads: Reads::None,
            plane: runtime::Plane::Work,
            signal: &[],
            boot: cr_cadence::CrCadence::boot,
            cadence_ms: |s| s.cr_cadence().interval_ms,
            files: |s| dirs_to_depth(&s.run_dir().join("cr"), 1),
            units: |_| vec![],
            forge: &[],
            topics: &[],
            period: None,
            wake: task_kernel::wake::keep,
            effects: &[cr_cadence::OBSERVE, cr_cadence::OPEN, WATCH_PUBLISH],
            runners: &[
                (cr_cadence::OBSERVE, |e, _, s| {
                    e.watch_track(&s.input);
                    e.cr_cadence_snapshot(&s.input)
                }),
                (cr_cadence::OPEN, |e, _, _| e.cr_open()),
            ],
            keys: &[&[
                "SPIRA_RUNTIME_CR_CADENCE_SECS",
                "SPIRA_CR_TZ",
                "SPIRA_CR_OPEN_HOUR",
                "SPIRA_CR_STALE_DAYS",
            ]],
            build: |s| s.cr_cadence().clone().registration(),
        },
        Task {
            name: margin_comments::NAME,
            reads: Reads::None,
            plane: runtime::Plane::Work,
            signal: &[],
            boot: margin_comments::MarginComments::boot,
            cadence_ms: |s| s.sweep_secs() * 1000,
            files: |_| vec![],
            units: |_| vec![],
            forge: &[],
            topics: &[],
            period: None,
            wake: task_kernel::wake::keep,
            effects: &[
                margin_comments::DELIVER,
                margin_comments::PUBLISH,
                WATCH_PUBLISH,
            ],
            runners: &[
                (margin_comments::DELIVER, |e, _, s| e.margin_deliver(&s.input)),
                (margin_comments::PUBLISH, |e, _, s| e.margin_publish(&s.input)),
            ],
            keys: &[&["SPIRA_RUNTIME_SWEEP_SECS"]],
            build: |s| {
                margin_comments::MarginComments {
                    sweep_ms: s.sweep_secs() * 1000,
                }
                .registration()
            },
        },
        Task {
            name: forge_hook::NAME,
            reads: Reads::None,
            plane: runtime::Plane::Work,
            signal: &[],
            boot: forge_hook::ForgeHook::boot,
            cadence_ms: |s| s.sweep_secs() * 1000,
            files: |_| vec![],
            units: |_| vec![],
            forge: &[],
            topics: &[],
            period: None,
            wake: task_kernel::wake::keep,
            effects: &[forge_hook::FUNNEL_RETURNED, WATCH_PUBLISH],
            runners: &[(forge_hook::FUNNEL_RETURNED, |e, _, _| e.funnel_returned())],
            keys: &[&["SPIRA_RUNTIME_SWEEP_SECS"]],
            build: |_| forge_hook::ForgeHook.registration(),
        },
        Task {
            name: asks::NAME,
            reads: Reads::Looks {
                wakes: &["planning/", "lifecycle/"],
                looks: &["readiness/"],
            },
            plane: runtime::Plane::Work,
            signal: &[],
            boot: asks::Asks::boot,
            cadence_ms: |s| s.sweep_secs() * 1000,
            files: design_dirs::<S>,
            units: |_| vec![],
            forge: &[],
            topics: &[],
            period: None,
            wake: task_kernel::wake::keep,
            effects: &[asks::OBSERVE, WATCH_PUBLISH],
            runners: &[(asks::OBSERVE, |e, _, s| {
                e.watch_track(&s.input);
                e.asks_snapshot()
            })],
            keys: &[&["SPIRA_RUNTIME_SWEEP_SECS"]],
            build: |s| {
                asks::Asks {
                    interval_ms: s.sweep_secs() * 1000,
                }
                .registration()
            },
        },
        Task {
            name: design_asks::NAME,
            reads: Reads::Only(&["planning/", "lifecycle/"]),
            plane: runtime::Plane::Work,
            signal: &[],
            boot: design_asks::DesignAsks::boot,
            cadence_ms: |s| s.design_asks().interval_ms,
            files: |s| design_dirs(s).into_iter().chain(mail_dirs(s)).collect(),
            units: |_| vec![],
            forge: &[],
            topics: &[],
            period: None,
            wake: task_kernel::wake::keep,
            effects: &[design_asks::OBSERVE, WATCH_PUBLISH],
            runners: &[(design_asks::OBSERVE, |e, _, s| {
                e.watch_track(&s.input);
                e.design_asks_snapshot()
            })],
            keys: &[&["SPIRA_RUNTIME_DESIGN_ASKS_SECS"]],
            build: |s| s.design_asks().clone().registration(),
        },
        Task {
            name: brain_dirty::NAME,
            reads: Reads::None,
            plane: runtime::Plane::Work,
            signal: &[],
            boot: brain_dirty::BrainDirty::boot,
            cadence_ms: |s| s.brain_dirty().interval_ms,
            files: brain_files::<S>,
            units: |_| vec![],
            forge: &[],
            topics: &[],
            period: None,
            wake: task_kernel::wake::keep,
            effects: &[brain_dirty::OBSERVE, WATCH_PUBLISH],
            runners: &[(brain_dirty::OBSERVE, |e, _, s| {
                e.watch_track(&s.input);
                e.brain_dirty_snapshot()
            })],
            keys: &[&["SPIRA_RUNTIME_BRAIN_DIRTY_SECS", "SPIRA_BRAIN_DIRTY_AGE"]],
            build: |s| s.brain_dirty().clone().registration(),
        },
        Task {
            name: writer_grants::NAME,
            reads: Reads::None,
            plane: runtime::Plane::Work,
            signal: &[],
            boot: writer_grants::WriterGrants::boot,
            cadence_ms: |s| s.writer_grants().interval_ms,
            files: writer_grants_files::<S>,
            units: |_| vec![],
            forge: &[],
            topics: &[
                spira_pub::topics::SERVE_LC,
                spira_pub::topics::WRITER_GRANTS,
            ],
            period: None,
            wake: task_kernel::wake::keep,
            effects: &[writer_grants::OBSERVE, WATCH_PUBLISH],
            runners: &[(writer_grants::OBSERVE, |e, _, s| {
                e.watch_track(&s.input);
                e.writer_grants_snapshot()
            })],
            keys: &[&["SPIRA_RUNTIME_WRITER_GRANTS_SECS"]],
            build: |s| s.writer_grants().clone().registration(),
        },
        Task {
            name: wake_audit::NAME,
            reads: Reads::Only(&["task-reads/"]),
            plane: runtime::Plane::Work,
            signal: &[],
            boot: wake_audit::WakeAudit::boot,
            cadence_ms: |s| s.sweep_secs() * 1000,
            files: |_| vec![],
            units: |_| vec![],
            forge: &[],
            topics: &[],
            period: None,
            wake: task_kernel::wake::keep,
            effects: &[wake_audit::READS, WATCH_PUBLISH],
            runners: &[(wake_audit::READS, |e, _, s| {
                e.watch_track(&s.input);
                e.task_reads_undeclared()
            })],
            keys: &[&["SPIRA_RUNTIME_SWEEP_SECS"]],
            build: |s| {
                wake_audit::WakeAudit {
                    interval_ms: s.sweep_secs() * 1000,
                }
                .registration()
            },
        },
        Task {
            name: supersede_duty::NAME,
            reads: Reads::Looks {
                wakes: &["lifecycle/", "readiness/"],
                looks: &["locks/lifecycle/", "planning/"],
            },
            plane: runtime::Plane::Work,
            signal: &[],
            boot: supersede_duty::SupersedeDuty::boot,
            cadence_ms: |s| s.supersede_duty().interval_ms,
            files: |_| vec![],
            units: |_| vec![],
            forge: &[],
            topics: &[],
            period: None,
            wake: task_kernel::wake::keep,
            effects: &[
                supersede_duty::OBSERVE,
                supersede_duty::ACT,
                WATCH_PUBLISH,
            ],
            runners: &[
                (supersede_duty::OBSERVE, |e, _, s| {
                    let asked: supersede_duty::Asked =
                        serde_json::from_str(&s.input).unwrap_or_default();
                    e.watch_track(&asked.watch);
                    e.supersede_snapshot(&serde_json::to_string(&asked.known).unwrap_or_default())
                }),
                (supersede_duty::ACT, |e, _, s| e.supersede_act(&s.input)),
            ],
            keys: &[&["SPIRA_RUNTIME_SUPERSEDE_DUTY_SECS"]],
            build: |s| s.supersede_duty().clone().registration(),
        },
        Task {
            name: skuld_drafts::NAME,
            reads: Reads::Looks {
                wakes: &["lifecycle/", "planning/"],
                looks: &["locks/lifecycle/"],
            },
            plane: runtime::Plane::Work,
            signal: &[],
            boot: skuld_drafts::SkuldDrafts::boot,
            cadence_ms: |_| skuld_drafts::CADENCE_MS,
            files: |_| vec![],
            units: |_| vec![],
            forge: &[],
            topics: &[],
            period: None,
            wake: task_kernel::wake::keep,
            effects: &[skuld_drafts::OBSERVE, WATCH_PUBLISH],
            runners: &[(skuld_drafts::OBSERVE, |e, _, s| {
                let asked: skuld_drafts::Asked = serde_json::from_str(&s.input).unwrap_or_default();
                e.watch_track(if asked.watch.is_empty() {
                    &s.input
                } else {
                    &asked.watch
                });
                e.skuld_drafts_snapshot(&s.input)
            })],
            keys: &[&["SPIRA_SKULD_LABEL", "SPIRA_STEWARD_DEADLINE_SECS"]],
            build: |_| skuld_drafts::SkuldDrafts.registration(),
        },
        Task {
            name: steward_change::NAME,
            reads: Reads::Looks {
                wakes: &["lifecycle/", "planning/", "facts/"],
                looks: &["locks/lifecycle/", "readiness/"],
            },
            plane: runtime::Plane::Work,
            signal: &[],
            boot: steward_change::StewardChange::boot,
            cadence_ms: |_| steward_change::CADENCE_MS,
            files: |_| vec![],
            units: |_| vec![],
            forge: &[],
            topics: &[],
            period: None,
            wake: task_kernel::wake::keep,
            effects: &[
                steward_change::OBSERVE,
                steward_change::ACT,
                WATCH_PUBLISH,
            ],
            runners: &[
                (steward_change::OBSERVE, |e, _, s| {
                    let asked: steward_change::Asked =
                        serde_json::from_str(&s.input).unwrap_or_default();
                    e.watch_track(if asked.watch.is_empty() {
                        &s.input
                    } else {
                        &asked.watch
                    });
                    e.steward_change_observe(&asked)
                }),
                (steward_change::ACT, |e, _, s| e.steward_change_act(&s.input)),
            ],
            keys: &[&["SPIRA_STEWARD_DEADLINE_SECS"]],
            build: |_| steward_change::StewardChange.registration(),
        },
        Task {
            name: claim_count::NAME,
            reads: Reads::Looks {
                wakes: &["lifecycle/", "readiness/"],
                looks: &["locks/lifecycle/"],
            },
            plane: runtime::Plane::Work,
            signal: &[],
            boot: claim_count::ClaimCount::boot,
            cadence_ms: |s| s.claim_count().interval_ms,
            files: |_| vec![],
            units: |_| vec![],
            forge: &[],
            topics: &[],
            period: None,
            wake: task_kernel::wake::keep,
            effects: &[claim_count::OBSERVE, WATCH_PUBLISH],
            runners: &[(claim_count::OBSERVE, |e, _, s| {
                e.watch_track(&s.input);
                e.claim_count_snapshot()
            })],
            keys: &[&["SPIRA_RUNTIME_CLAIM_COUNT_SECS", "SPIRA_CLAIM_PAGE_EVERY"]],
            build: |s| s.claim_count().clone().registration(),
        },
        Task {
            name: bead_sweep::NAME,
            reads: Reads::Looks {
                wakes: &["lifecycle/", "readiness/", "planning/"],
                looks: &["locks/lifecycle/"],
            },
            plane: runtime::Plane::Work,
            signal: &[],
            boot: bead_sweep::BeadSweep::boot,
            cadence_ms: |s| s.bead_sweep().interval_ms,
            files: bead_sweep_files::<S>,
            units: |_| vec![],
            forge: &[],
            topics: HEARS_STOPS,
            period: None,
            wake: task_kernel::wake::keep,
            effects: &[bead_sweep::OBSERVE, bead_sweep::REPAIR, WATCH_PUBLISH],
            runners: &[
                (bead_sweep::OBSERVE, |e, _, s| {
                    e.watch_track(&s.input);
                    e.sweep_snapshot()
                }),
                (bead_sweep::REPAIR, |e, _, s| e.sweep_repair(&s.input)),
            ],
            keys: &[&[
                "SPIRA_RUNTIME_BEAD_SWEEP_SECS",
                "SPIRA_BEAD_SWEEP_HOLD_MIN",
                "SPIRA_BEAD_SWEEP_REWORK_MIN",
                "SPIRA_BEAD_SWEEP_CERT_MIN",
                "SPIRA_BEAD_SWEEP_WAIT_MIN",
                "SPIRA_BEAD_SWEEP_BATCH_MIN",
                "SPIRA_SCOPED_STOP_REVIEW_SECS",
            ]],
            build: |s| s.bead_sweep().clone().registration(),
        },
        Task {
            name: publish_backlog::NAME,
            reads: Reads::None,
            plane: runtime::Plane::Work,
            signal: &[],
            boot: publish_backlog::PublishBacklog::boot,
            cadence_ms: |s| s.publish_backlog().interval_ms,
            files: |s| repo_map_files(s),
            units: |_| vec![],
            forge: &[],
            topics: &[LAND_REF_TOPICS, PUBLISH_REF_TOPICS],
            period: None,
            wake: task_kernel::wake::keep,
            effects: &[publish_backlog::OBSERVE, WATCH_PUBLISH],
            runners: &[(publish_backlog::OBSERVE, |e, _, s| {
                e.watch_track(&s.input);
                e.publish_backlog_snapshot()
            })],
            keys: &[&[
                "SPIRA_RUNTIME_PUBLISH_BACKLOG_SECS",
                "SPIRA_RUNTIME_PUBLISH_BACKLOG_RECHECK_SECS",
                "SPIRA_LOCAL_BACKLOG_COUNT",
                "SPIRA_LOCAL_BACKLOG_AGE",
            ]],
            build: |s| s.publish_backlog().clone().registration(),
        },
        Task {
            name: overrides::NAME,
            reads: Reads::None,
            plane: runtime::Plane::Work,
            signal: &[],
            boot: overrides::Overrides::boot,
            cadence_ms: |s| s.overrides().interval_ms,
            files: overrides_files::<S>,
            units: |_| vec![task_kernel::shape::LANDING_RUN_UNIT.to_string()],
            forge: &[],
            topics: &[],
            period: None,
            wake: |_, w| runtime::Wake {
                units_past_gap: true,
                ..w
            },
            effects: &[overrides::APPLY, WATCH_PUBLISH],
            runners: &[(overrides::APPLY, |e, _, _| e.overrides_apply())],
            keys: &[&["SPIRA_RUNTIME_OVERRIDES_SECS", "SPIRA_OVERRIDES"]],
            build: |s| s.overrides().clone().registration(),
        },
        Task {
            name: readiness_dependents::NAME,
            reads: Reads::Looks {
                wakes: &["lifecycle/"],
                looks: &["planning/", "readiness/"],
            },
            plane: runtime::Plane::Work,
            signal: &[],
            boot: readiness_dependents::ReadinessDependents::boot,
            cadence_ms: |s| s.readiness_dependents().interval_ms,
            files: |_| vec![],
            units: |_| vec![],
            forge: &[],
            topics: &[],
            period: None,
            wake: task_kernel::wake::keep,
            effects: &[readiness_dependents::LOOK, readiness_dependents::RUN],
            runners: &[
                (readiness_dependents::LOOK, |e, _, s| e.readiness_look(&s.input)),
                (readiness_dependents::RUN, |e, _, s| {
                    e.readiness_dependents(&s.input)
                }),
            ],
            keys: &[&["SPIRA_RUNTIME_READINESS_DEPENDENTS_SECS"]],
            build: |s| s.readiness_dependents().clone().registration(),
        },
        Task {
            name: reconciler::NAME,
            reads: Reads::Looks {
                wakes: &[
                    "lifecycle/",
                    "readiness/",
                    "batches/",
                    "planning/",
                    "gates/",
                    "deliveries/",
                ],
                looks: &["locks/lifecycle/", "history/", "facts/"],
            },
            plane: runtime::Plane::Work,
            signal: &[],
            boot: reconciler::Reconciler::boot,
            cadence_ms: |_| 0,
            files: |s| {
                reconciler_files(s)
                    .into_iter()
                    .chain(s.reconciler_row_files())
                    .collect()
            },
            units: |_| vec!["*".to_string()],
            forge: &[runtime::ForgeKind::JobQueued, runtime::ForgeKind::JobLeftQueue],
            topics: &[LAND_REF_TOPICS, SPIRA_BRANCH_TOPICS],
            period: Some(Period::new(
                Duty::Backstop,
                "finds what a lost or unpublished event hid, including free disk and untagged images, which no event reports",
                |s| s.reconciler_backstop_secs() * 1000,
            )),
            wake: |s, w| s.reconciler_wake(w),
            effects: &[reconciler_rows::PASS],
            runners: &[(reconciler_rows::PASS, |e, _, s| {
                e.reconciler_rows_pass(&s.input)
            })],
            keys: &[
                &[
                    "SPIRA_RUNTIME_RECONCILER_BACKSTOP_SECS",
                    "SPIRA_RUNES",
                    "SPIRA_STRANDED_RUNNER_MIN_AGE",
                    "SPIRA_LC_PASSWORD_FILE",
                ],
                ::reconciler::Config::KEYS,
                ::reconciler_engine::table::EngineConfig::KEYS,
            ],
            build: |s| {
                reconciler_rows::hosting(
                    s.reconciler().clone(),
                    !s.observing(reconciler::NAME),
                    &s.reconciler_reads(),
                )
            },
        },
        Task {
            name: standing::hold_sweep::NAME,
            reads: Reads::Looks {
                wakes: &["lifecycle/", "readiness/", "planning/"],
                looks: &["locks/lifecycle/", "history/", "deliveries/", "asks/"],
            },
            plane: runtime::Plane::Work,
            signal: &[],
            boot: standing::hold_sweep::HoldSweep::boot,
            cadence_ms: |_| 0,
            files: |s| vec![spira_config::hold_diagnosis::dir(s.run_dir())],
            units: |_| vec![],
            forge: &[],
            topics: &[SPIRA_BRANCH_TOPICS],
            period: None,
            wake: task_kernel::wake::keep,
            effects: &[standing::hold_sweep::OBSERVE, standing::hold_sweep::RECORD],
            runners: &[
                (standing::hold_sweep::OBSERVE, |e, _, s| {
                    e.hold_sweep_observe(&s.input)
                }),
                (standing::hold_sweep::RECORD, |e, _, s| {
                    e.hold_sweep_record(&s.input)
                }),
            ],
            keys: &[
                &[
                    "SPIRA_RUNES",
                    "SPIRA_STRANDED_RUNNER_MIN_AGE",
                    "SPIRA_LC_PASSWORD_FILE",
                ],
                ::reconciler::Config::KEYS,
            ],
            build: |s| {
                standing::hold_sweep::HoldSweep {
                    values: s.reconciler().values.clone(),
                }
                .registration()
            },
        },
        Task {
            name: standing::suspension_reminders::NAME,
            reads: Reads::Looks {
                wakes: &["lifecycle/"],
                looks: &["deliveries/", "readiness/", "locks/lifecycle/"],
            },
            plane: runtime::Plane::Work,
            signal: &[],
            boot: standing::suspension_reminders::SuspensionReminders::boot,
            cadence_ms: |_| 0,
            files: |s| {
                s.reconciler()
                    .values
                    .get("SPIRA_CTRL")
                    .map(PathBuf::from)
                    .into_iter()
                    .collect()
            },
            units: |_| vec![],
            forge: &[],
            topics: &[],
            period: None,
            wake: task_kernel::wake::keep,
            effects: &[
                standing::suspension_reminders::OBSERVE,
                standing::suspension_reminders::MAIL,
            ],
            runners: &[
                (standing::suspension_reminders::OBSERVE, |e, _, s| {
                    e.suspension_reminders_observe(&s.input)
                }),
                (standing::suspension_reminders::MAIL, |e, k, s| {
                    e.suspension_reminder_mail(k, &s.input)
                }),
            ],
            keys: &[
                &[
                    "SPIRA_RUNES",
                    "SPIRA_STRANDED_RUNNER_MIN_AGE",
                    "SPIRA_LC_PASSWORD_FILE",
                ],
                ::reconciler::Config::KEYS,
            ],
            build: |s| {
                standing::suspension_reminders::SuspensionReminders {
                    values: s.reconciler().values.clone(),
                }
                .registration()
            },
        },
        Task {
            name: reconciler_flow::NAME,
            reads: Reads::Looks {
                wakes: &["lifecycle/", "planning/"],
                looks: &["readiness/", "locks/lifecycle/"],
            },
            plane: runtime::Plane::Work,
            signal: &[],
            boot: reconciler_flow::ReconcilerFlow::boot,
            cadence_ms: |s| s.reconciler_flow().look_gap_ms,
            files: |s| {
                vec![
                    s.run_dir().join("tsd/.bead-stage-checkpoint-lifecycle.json"),
                    tsd::family_path(s.run_dir(), "slots"),
                ]
            },
            units: |_| vec![],
            forge: &[],
            topics: HEARS_WORLD,
            period: None,
            wake: task_kernel::wake::keep,
            effects: &[
                reconciler_flow::OBSERVE,
                reconciler_flow::STATUS,
                reconciler_flow::MAIL,
            ],
            runners: &[
                (reconciler_flow::OBSERVE, |e, _, s| e.flow_snapshot(&s.input)),
                (reconciler_flow::STATUS, |e, _, s| e.flow_status(&s.input)),
                (reconciler_flow::MAIL, |e, _, s| e.concierge_note(&s.input)),
            ],
            keys: &[&[
                "SPIRA_RUNTIME_RECONCILER_BACKSTOP_SECS",
                "SPIRA_FLOW_WINDOW_HOURS",
                "SPIRA_FLOW_BASELINE_HOURS",
                "SPIRA_FLOW_GRACE_SECS",
                "SPIRA_FLOW_UNOBSERVABLE_GRACE_SECS",
                "SPIRA_FLOW_REWORK_WINDOW_HOURS",
                "SPIRA_FLOW_SENTINEL_PERIOD_SECS",
                "SPIRA_RECONCILER_SHADOW_KINDS",
            ]],
            build: |s| s.reconciler_flow().clone().registration(),
        },
        Task {
            name: topic_feed::NAME,
            reads: Reads::None,
            plane: runtime::Plane::Work,
            signal: &[],
            boot: TopicFeedWatch::boot,
            cadence_ms: |_| 0,
            files: |s| topic_feed::watched(s.run_dir()),
            units: |_| vec![],
            forge: &[],
            topics: &[],
            period: None,
            wake: task_kernel::wake::keep,
            effects: &[topic_feed::ACTIVATING, WATCH_PUBLISH],
            runners: &[(topic_feed::ACTIVATING, |e, _, _| {
                topic_feed::activating(e.run_dir())
            })],
            keys: &[],
            build: |_| TopicFeedWatch.registration(),
        },
    ];
}
