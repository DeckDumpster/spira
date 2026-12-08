//! Family A, loop core, of the scheduler consolidation design
//! (`wiki/projects/spira/designs/scheduler-consolidation-2026-11-03.md`). Its rows join the
//! service through `tasks::FAMILIES`.
//!
//! Each task's contract (`wiki/projects/spira/designs/tasks/<task>.md`) is its module under
//! `a/`: the handler, its snapshot and carry, its act table and, for a P2 machine, its
//! `state × event → state` table as data.

use super::{Reads, Task};
use crate::Settings;
use std::path::PathBuf;

/// What a task under `$SPIRA_RUN` reads that no store key reports: the run directory (each marker and pid file directly in it) and the two subdirectories that hold more.
fn run_files(s: &Settings) -> Vec<PathBuf> {
    let run = &s.world.run_dir;
    vec![run.clone(), run.join(spira_config::stack_conflict::DIR)]
}

/// The run directory files the watchdog, the reconciler and the cockpit tiers rewrite on their own cadence, none of which a row declaring the run directory decides from.
pub fn idle_writes(s: &Settings) -> Vec<PathBuf> {
    let run = &s.world.run_dir;
    vec![run.join(watchdog::RESTARTS_FILE), run.join(COCKPIT_ENV)]
}

/// The cockpit snapshot every tier publishes into.
pub const COCKPIT_ENV: &str = "cockpit.env";

fn sweep_target_files(s: &Settings) -> Vec<PathBuf> {
    let roots = s
        .task_config
        .get("SPIRA_HAND_TARGET_ROOTS")
        .map(|v| v.split_whitespace().map(PathBuf::from).collect::<Vec<_>>())
        .unwrap_or_default();
    [
        roots,
        vec![s.world.run_dir.join("worktree")],
        super::dirs_to_depth(&s.world.run_dir.join("foreign-cache"), 2),
    ]
    .concat()
}

fn gate_worker_files(s: &Settings) -> Vec<PathBuf> {
    let gate = s.world.run_dir.join("gate-worker");
    let slots: usize = s
        .task_config
        .get("SPIRA_CERTIFY_PAR")
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(1);
    let mut files = vec![
        gate.join("legs"),
        spira_config::admission::Pool::Gate.dir(&s.world.run_dir),
    ];
    files.push(s.world.run_dir.join("rounds"));
    files.push(s.world.repo_map.clone());
    for n in 0..slots {
        files.push(gate.join("legs").join(n.to_string()));
    }
    files
}

fn sentinel_call_files(s: &Settings) -> Vec<PathBuf> {
    let run = &s.world.run_dir;
    let mut files = run_files(s);
    files.extend(super::release_dirs(s));
    files.extend(
        spira_config::resolve::locate_home_for_process()
            .ok()
            .map(|home| spira_config::runes::runes_dir(&home)),
    );
    files.push(run.join("worktree"));
    files.extend(super::dirs_to_depth(&run.join("worktree"), 1));
    for base in spira_config::build_dir::configured_bases() {
        files.extend(super::dirs_to_depth(&base, 2));
    }
    files.sort();
    files.dedup();
    files
}

fn identity_files(s: &Settings) -> Vec<PathBuf> {
    let Some(rel) = s
        .task_config
        .get("SPIRA_IDENTITY_PROJECTS")
        .filter(|r| !r.is_empty())
    else {
        return vec![];
    };
    super::dirs_to_depth(&s.world.wiki.join(rel), 1)
}

fn submission_files(_: &Settings) -> Vec<PathBuf> {
    let ufw = PathBuf::from(format!("{}/ufw/ufw.conf", system_paths::ETC));
    match submission_provision::submission_dir() {
        Some(dir) => vec![dir, ufw],
        None => vec![ufw],
    }
}

pub mod kit;

pub mod batcher_forge;
pub mod batcher_local;
pub mod gate_worker;
pub mod landing;
pub mod publish;
pub mod queue_step;
pub mod sentinel_call;
pub mod sentinel_pass;
pub mod sift;
pub mod submission_provision;
pub mod sweep_target;
pub mod view_reads;

pub static TASKS: &[Task] = &[
    Task {
        name: sentinel_call::NAME,
        reads: Reads::Looks {
            wakes: &["lifecycle/", "readiness/", "planning/"],
            looks: &["locks/lifecycle/"],
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot: sentinel_call::SentinelCall::boot,
        cadence_ms: |_| sentinel_call::CADENCE_MS,
        files: sentinel_call_files,
        units: |_| vec![],
        forge: &[],
        topics: &[
            spira_pub::topics::WORLD_STATE,
            spira_pub::topics::STOPS,
            spira_pub::topics::QUEUE_THROTTLE,
        ],
        period: None,
        effects: sentinel_call::EFFECTS,
        runners: &[
            (sentinel_call::OBSERVE, |e, _, s| {
                sentinel_call::observe(e, &s.input)
            }),
            (sentinel_call::UNIT_START, |e, _, s| {
                sentinel_call::unit_start(e, s)
            }),
            (sentinel_call::PREEMPT, |e, _, s| {
                sentinel_call::preempt(e, &s.input)
            }),
            (sentinel_call::PREEMPT_LOG, |e, _, s| {
                sentinel_call::preempt_log(e, &s.input)
            }),
            (sentinel_call::METRIC, |e, _, s| {
                sentinel_call::metric(e, &s.input)
            }),
            (sentinel_call::HOLD_LIFT, |e, _, s| {
                sentinel_call::hold_lift(e, &s.input)
            }),
        ],
        keys: &[sentinel_call::KEYS],
        build: |s| sentinel_call::SentinelCall::from_settings(s).registration(),
    },
    Task {
        name: sentinel_pass::NAME,
        reads: Reads::Looks {
            wakes: &[
                "lifecycle/",
                "readiness/",
                "planning/",
                "deliveries/",
                "asks/",
                "telemetry/sections/",
            ],
            looks: &["events/", "locks/lifecycle/", "facts/"],
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot: sentinel_pass::SentinelPass::boot,
        cadence_ms: |_| sentinel_pass::CADENCE_MS,
        files: |s| {
            [
                run_files(s),
                super::repo_map_files(s),
                super::release_dirs(s),
                vec![spira_config::hold_diagnosis::dir(&s.world.run_dir)],
            ]
            .concat()
        },
        units: |_| vec![],
        forge: &[],
        topics: &[
            super::ALL_REF_TOPICS,
            spira_pub::topics::DENY_LIST,
            spira_pub::topics::WORLD_STATE,
            spira_pub::topics::STOPS,
        ],
        period: None,
        effects: sentinel_pass::EFFECTS,
        runners: &[
            (sentinel_pass::OBSERVE, |e, _, s| {
                sentinel_pass::observe(e, &s.input)
            }),
            (sentinel_pass::LC_EVENT, |e, _, s| {
                sentinel_pass::lc_event(e, s)
            }),
            (sentinel_pass::LC_HOLD, |e, _, s| {
                sentinel_pass::lc_hold(e, s)
            }),
            (sentinel_pass::LC_UNHOLD, |e, _, s| {
                sentinel_pass::lc_unhold(e, s)
            }),
            (sentinel_pass::LC_FACT, |e, _, s| {
                sentinel_pass::lc_fact(e, s)
            }),
            (sentinel_pass::LC_CLOSE, |e, _, s| {
                sentinel_pass::lc_close(e, s)
            }),
            (sentinel_pass::CONTENT_LABEL, |e, _, s| {
                sentinel_pass::content_label(e, s)
            }),
            (sentinel_pass::CONTENT_NOTE, |e, _, s| {
                sentinel_pass::content_note(e, s)
            }),
            (sentinel_pass::RECOMPUTE_BLOCKED, |_, _, s| {
                sentinel_pass::recompute_blocked(s)
            }),
            (sentinel_pass::STOP_HOLDER, |e, _, s| {
                sentinel_pass::stop_holder(e, s)
            }),
            (sentinel_pass::STOP_DOOMED, |e, _, s| {
                sentinel_pass::stop_doomed(e, s)
            }),
            (sentinel_pass::LANDING_START, |e, _, s| {
                sentinel_pass::landing_start(e, s)
            }),
            (sentinel_pass::WATCHTOWER, |e, _, s| {
                sentinel_pass::watchtower(e, &s.input)
            }),
            (sentinel_pass::STRAND, |_, _, s| sentinel_pass::strand(s)),
            (sentinel_pass::PILGRIMAGE_CLOSE, |e, _, s| {
                sentinel_pass::pilgrimage_close(e, s)
            }),
            (sentinel_pass::ASK, |_, _, s| sentinel_pass::ask(s)),
            (sentinel_pass::INCIDENT_EVENT, |_, _, s| {
                sentinel_pass::incident_event(s)
            }),
            (sentinel_pass::REFLECT, |e, _, s| {
                sentinel_pass::reflect(e, s)
            }),
            (sentinel_pass::PHASE_METRIC, |e, _, s| {
                sentinel_pass::phase_metric(e, &s.input)
            }),
        ],
        keys: &[sentinel_pass::KEYS],
        build: |s| sentinel_pass::SentinelPass::from_settings(s).registration(),
    },
    Task {
        name: sift::NAME,
        reads: Reads::Looks {
            wakes: &[
                "lifecycle/",
                "planning/",
                "batches/",
                "readiness/",
                "deliveries/",
            ],
            looks: &["locks/lifecycle/"],
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot: sift::Sift::boot,
        cadence_ms: |_| sift::CADENCE_MS,
        files: |s| {
            [
                super::repo_map_files(s),
                vec![s.world.wiki.clone()],
                identity_files(s),
            ]
            .concat()
        },
        units: |_| vec![],
        forge: &[],
        topics: &[super::LAND_REF_TOPICS, super::SPIRA_BRANCH_TOPICS],
        period: None,
        effects: sift::EFFECTS,
        runners: &[
            (sift::OBSERVE, |e, _, s| sift::observe(e, &s.input)),
            (sift::FETCH_BASE, |e, _, s| {
                sift::fetch_base(&e.refs, &s.input)
            }),
            (sift::NOTE, |e, _, s| sift::note(e, s)),
            (sift::SEND_BACK, |e, _, s| sift::send_back(e, s)),
            (sift::RECORD_PASS, |e, _, s| sift::record_pass(e, s)),
            (sift::SUPERSEDE, |e, _, s| sift::supersede(e, s)),
        ],
        keys: &[sift::KEYS],
        build: |s| sift::Sift::from_settings(s).registration(),
    },
    Task {
        name: batcher_local::NAME,
        reads: Reads::Looks {
            wakes: &[
                "lifecycle/",
                "planning/",
                "batches/",
                "readiness/",
                "deliveries/",
            ],
            looks: &["batch-ids/", "locks/lifecycle/"],
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot: batcher_local::BatcherLocal::boot,
        cadence_ms: |_| batcher_local::CADENCE_MS,
        files: |s| {
            [
                super::repo_map_files(s),
                run_files(s),
                super::repo_dirs(|r| s.world.run_dir.join("rounds-pace").join(r)),
                super::repo_dirs(|r| s.world.queue_dir.join(r)),
                vec![
                    s.world.run_dir.join("rounds"),
                    s.world.run_dir.join("worktree"),
                ],
            ]
            .concat()
        },
        units: |_| vec![],
        forge: &[],
        topics: &[
            spira_pub::topics::GATE_JOBS,
            super::LAND_REF_TOPICS,
            super::SPIRA_BRANCH_TOPICS,
            spira_pub::topics::WORLD_STATE,
            spira_pub::topics::STOPS,
        ],
        period: None,
        effects: batcher_local::EFFECTS,
        runners: {
            use batcher_local::{edge as x, *};
            &[
                (OBSERVE, x::observe),
                (FETCH, x::fetch),
                (ASSEMBLE, x::assemble),
                (ROUND_OPEN, x::round_open),
                (CORPUS, x::corpus),
                (STAGE, x::stage),
                (STAGE_TEST, x::stage_test),
                (NOTE_LEFT_OUT, x::note_left_out),
                (EJECT, x::eject),
                (EJECT_GATE_RED, x::eject_gate_red),
                (WITHDRAW, x::withdraw),
                (REBASE_STALE, x::rebase_stale),
                (CERTIFY, x::certify),
                (LC_CERTIFY, x::lc_certify),
                (LAND, x::land),
                (ABANDON, x::abandon),
                (PROMOTE, x::promote),
                (REDRIVE, x::redrive),
                (FILE, x::file),
                (SUPERSEDE_REDS, x::supersede_reds),
                (CLEAR_LANDED, x::clear_landed),
                (PAUSE, x::pause),
                (PAUSE_ASK, x::pause_ask),
                (PAUSE_ALARM, x::pause_alarm),
                (PAUSE_CLEAR, x::pause_clear),
                (KEEP_CERTIFY_OUTPUT, x::keep_certify_output),
                (STOP_SCOPES, x::stop_scopes),
                (IMAGE_BUILD, x::image_build),
                (IMAGE_CLEAN, x::image_clean),
                (IMAGE_REWORK, x::image_rework),
            ]
        },
        keys: &[batcher_local::KEYS],
        build: |s| batcher_local::BatcherLocal::from_settings(s).registration(),
    },
    Task {
        name: batcher_forge::NAME,
        reads: Reads::Looks {
            wakes: &[
                "lifecycle/",
                "planning/",
                "batches/",
                "readiness/",
                "deliveries/",
            ],
            looks: &["locks/lifecycle/"],
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot: batcher_forge::BatcherForge::boot,
        cadence_ms: |_| batcher_forge::CADENCE_MS,
        files: super::repo_map_files,
        units: |_| vec![],
        forge: &[runtime::ForgeKind::PullRequest],
        topics: &[super::ALL_REF_TOPICS],
        period: None,
        effects: batcher_forge::EFFECTS,
        runners: {
            use batcher_forge::{edge as x, *};
            &[
                (OBSERVE, x::observe),
                (ARM, x::arm),
                (FETCH, x::fetch),
                (ASSEMBLE, x::assemble),
                (WITHDRAW, x::withdraw),
                (SHOTS, x::shots),
                (BATCH_OPEN, x::batch_open),
                (FILE, x::file),
                (VERDICT_WRITE, x::verdict_write),
                (NOTE_LEFT_OUT, x::note_left_out),
            ]
        },
        keys: &[batcher_forge::KEYS],
        build: |s| batcher_forge::BatcherForge::from_settings(s).registration(),
    },
    Task {
        name: queue_step::NAME,
        reads: Reads::Only(&["batches/", "lifecycle/"]),
        plane: runtime::Plane::Work,
        signal: &[],
        boot: queue_step::QueueStep::boot,
        cadence_ms: |_| queue_step::CADENCE_MS,
        files: |s| {
            [
                run_files(s),
                super::repo_map_files(s),
                super::repo_dirs(|r| s.world.queue_dir.join(r)),
            ]
            .concat()
        },
        units: |_| vec![],
        forge: &[runtime::ForgeKind::Check, runtime::ForgeKind::PullRequest],
        topics: &[
            super::LAND_REF_TOPICS,
            spira_pub::topics::WORLD_STATE,
            spira_pub::topics::STOPS,
        ],
        period: None,
        effects: queue_step::EFFECTS,
        runners: {
            use queue_step::{edge as x, *};
            &[
                (OBSERVE, x::observe),
                (PUSH, x::push),
                (LAND, x::land),
                (CLOSE_BEAD, x::close_bead),
                (PR_CLOSE, x::pr_close),
                (CANCEL_RUNS, x::cancel_runs),
                (RERUN, x::rerun),
                (JUDGEMENT, x::judgement),
                (EJECT, x::eject),
                (RECONCILE, x::reconcile),
                (SWEEP, x::sweep),
                (FILE_BUG, x::file_bug),
                (NOTIFY, x::notify),
                (RECORD, x::record),
                (PR_TOPIC, |e, _, s| e.pr_publish(NAME, &s.input)),
            ]
        },
        keys: &[queue_step::KEYS],
        build: |s| queue_step::QueueStep::from_settings(s).registration(),
    },
    Task {
        name: publish::NAME,
        reads: Reads::Only(&["batches/", "lifecycle/", "planning/", "readiness/"]),
        plane: runtime::Plane::Work,
        signal: &[],
        boot: publish::Publish::boot,
        cadence_ms: |_| publish::MIN_GAP_MS,
        files: |s| {
            [
                run_files(s),
                super::repo_map_files(s),
                super::repo_dirs(|r| s.world.queue_dir.join(r)),
            ]
            .concat()
        },
        units: |_| vec![],
        forge: &[runtime::ForgeKind::PullRequest, runtime::ForgeKind::Push],
        topics: &[
            super::LAND_REF_TOPICS,
            spira_pub::topics::WORLD_STATE,
            spira_pub::topics::STOPS,
        ],
        period: None,
        effects: publish::EFFECTS,
        runners: {
            use publish::{edge as x, *};
            &[
                (OBSERVE, x::observe),
                (PUSH_BRANCH, x::push_branch),
                (PUSH_FORGE, x::push_forge),
                (PR_CREATE, x::pr_create),
                (PR_CLOSE, x::pr_close),
                (CANCEL_RUNS, x::cancel_runs),
                (RETIRE, x::retire),
                (RERUN, x::rerun),
                (RECORD, x::record),
                (NOTIFY, x::notify),
                (SETTLE, x::settle),
                (START_CI, x::start_ci),
                (PR_TOPIC, |e, _, s| e.pr_publish(NAME, &s.input)),
            ]
        },
        keys: &[publish::KEYS],
        build: |s| publish::Publish::from_settings(s).registration(),
    },
    Task {
        name: sweep_target::NAME,
        reads: Reads::None,
        plane: runtime::Plane::Work,
        signal: &[],
        boot: sweep_target::SweepTarget::boot,
        cadence_ms: |_| sweep_target::CADENCE_MS,
        files: sweep_target_files,
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: None,
        effects: sweep_target::EFFECTS,
        runners: &[
            (sweep_target::OBSERVE, |e, _, _| {
                sweep_target::observe(&e.world.run_dir)
            }),
            (sweep_target::REMOVE_TARGET, |_, _, s| {
                sweep_target::remove_target(&s.input)
            }),
            (sweep_target::REMOVE_FOREIGN_RUN, |_, _, s| {
                sweep_target::remove_foreign_run(&s.input)
            }),
            (sweep_target::REMOVE_HAND_TARGET, |_, _, s| {
                sweep_target::remove_hand_target(&s.input)
            }),
        ],
        keys: &[sweep_target::KEYS],
        build: |s| sweep_target::SweepTarget::from_settings(s).registration(),
    },
    Task {
        name: gate_worker::NAME,
        reads: Reads::None,
        plane: runtime::Plane::Work,
        signal: &[],
        boot: gate_worker::GateWorker::boot,
        cadence_ms: |_| gate_worker::CADENCE_MS,
        files: gate_worker_files,
        units: |_| vec![],
        forge: &[],
        topics: &[spira_pub::topics::GATE_JOBS, super::ALL_REF_TOPICS],
        period: None,
        effects: gate_worker::EFFECTS,
        runners: {
            use gate_worker::*;
            &[
                (OBSERVE, |e, _, s| observe(e, &s.input)),
                (TIP, |_, _, s| tip(&s.input)),
                (CLAIM, |e, _, s| claim(e, &s.input)),
                (DISCARD, |e, _, s| discard(e, &s.input)),
                (RETAIN_OUTPUT, |e, _, s| retain_output(e, &s.input)),
                (COMPLETE, |e, _, s| complete(e, &s.input)),
                (RECOVER, |e, _, s| recover(e, &s.input)),
            ]
        },
        keys: &[gate_worker::KEYS],
        build: |s| gate_worker::GateWorker::from_settings(s).registration(),
    },
    Task {
        name: landing::NAME,
        reads: Reads::Looks {
            wakes: &["lifecycle/", "planning/"],
            looks: &["deliveries/", "readiness/", "locks/lifecycle/"],
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot: landing::Landing::boot,
        cadence_ms: |_| landing::CADENCE_MS,
        files: super::repo_map_files,
        units: |_| vec![],
        forge: &[runtime::ForgeKind::PullRequest],
        topics: &[super::ALL_REF_TOPICS],
        period: None,
        effects: landing::EFFECTS,
        runners: {
            use landing::*;
            &[
                (OBSERVE, |e, _, _| observe(e)),
                (FETCH, |e, _, s| fetch(&e.refs, &s.input)),
                (DELIVER_PR_MERGED, |_, _, s| deliver_pr_merged(&s.input)),
                (DELIVER_BY_CONTENT, |_, _, s| deliver_by_content(&s.input)),
                (REOPEN, |_, _, s| reopen(&s.input)),
                (EVENT, |e, _, s| event(e, &s.input)),
                (NOTE, |_, _, s| note(&s.input)),
                (BUMP_REQUEUE, |_, _, s| bump_requeue(&s.input)),
                (ASK, |e, _, s| ask(e, &s.input)),
                (REBASE, |e, _, s| rebase_branch(&e.refs, &s.input)),
                (CONFINE, |_, _, s| confine(&s.input)),
                (FORCE_PUSH, |e, _, s| force_push(&e.refs, &s.input)),
                (PR_CREATE, |_, _, s| pr_create(&s.input)),
                (PR_AUTOMERGE, |_, _, s| pr_automerge(&s.input)),
            ]
        },
        keys: &[landing::KEYS],
        build: |s| landing::Landing::from_settings(s).registration(),
    },
    Task {
        name: submission_provision::NAME,
        reads: Reads::None,
        plane: runtime::Plane::Work,
        signal: &[],
        boot: submission_provision::SubmissionProvision::boot,
        cadence_ms: |_| submission_provision::MIN_GAP_MS,
        files: |s| submission_files(s),
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: None,
        effects: submission_provision::EFFECTS,
        runners: {
            use submission_provision::*;
            &[
                (OBSERVE, |e, _, s| {
                    e.watch_track(&s.input);
                    observe()
                }),
                (CERT_RENEW, |_, _, s| cert_renew(&s.input)),
                (CONFIG_SET, |_, _, s| config_set(&s.input)),
                (PASSWORD_WRITE, |_, _, s| password_write(&s.input)),
                (FIREWALL_OPEN, |_, _, s| firewall_open(&s.input)),
                (UNIT_RESTART, |e, _, s| unit_restart(e, &s.input)),
            ]
        },
        keys: &[submission_provision::KEYS],
        build: |s| submission_provision::SubmissionProvision::from_settings(s).registration(),
    },
];

#[cfg(test)]
mod tests {
    use super::*;
    use runtime::event::{FileChanged, StoreChanged, FILE_STREAM, STORE_STREAM};
    use runtime::ports::{Clock, VirtualClock};
    use runtime::{Engine, EventKind, Executor, Outcome};
    use std::sync::Arc;

    fn idle<S: Default + serde::Serialize>() -> String {
        serde_json::to_string(&S::default()).unwrap()
    }

    /// A configured submission source holding a certificate far from renewal: the one answer that leaves the row nothing to look at again.
    fn submission_held() -> String {
        use submission_provision::*;
        let set = || "set".to_string();
        let plan = Plan {
            cert: set(),
            key: set(),
            password_file: set(),
            from: set(),
            addr: set(),
            ..Default::default()
        };
        serde_json::to_string(&Snapshot {
            plan,
            tailnet_ip: Some("100.0.0.1".into()),
            dns_name: Some("box".into()),
            cert_days: Some(RENEW_DAYS + 30),
            ..Default::default()
        })
        .unwrap()
    }

    /// The observe effect of each row with the answer its own tests call idle.
    fn observes() -> Vec<(&'static str, &'static str, String)> {
        vec![
            (
                sentinel_call::NAME,
                sentinel_call::OBSERVE,
                idle::<sentinel_call::Snapshot>(),
            ),
            (
                sentinel_pass::NAME,
                sentinel_pass::OBSERVE,
                idle::<sentinel_pass::Snapshot>(),
            ),
            (sift::NAME, sift::OBSERVE, idle::<sift::Snapshot>()),
            (
                batcher_local::NAME,
                batcher_local::OBSERVE,
                idle::<batcher_local::Snapshot>(),
            ),
            (
                batcher_forge::NAME,
                batcher_forge::OBSERVE,
                idle::<batcher_forge::Snapshot>(),
            ),
            (
                queue_step::NAME,
                queue_step::OBSERVE,
                idle::<queue_step::Snapshot>(),
            ),
            (publish::NAME, publish::OBSERVE, idle::<publish::Snapshot>()),
            (
                sweep_target::NAME,
                sweep_target::OBSERVE,
                idle::<sweep_target::Snapshot>(),
            ),
            (
                gate_worker::NAME,
                gate_worker::OBSERVE,
                idle::<gate_worker::Snapshot>(),
            ),
            (landing::NAME, landing::OBSERVE, idle::<landing::Snapshot>()),
            (
                submission_provision::NAME,
                submission_provision::OBSERVE,
                submission_held(),
            ),
        ]
    }

    struct Rig {
        engine: Engine,
        clock: VirtualClock,
        changes: Arc<runtime::changes::ScriptedChanges>,
        idle: Vec<(&'static str, String)>,
        /// Observes answered per row, by observe effect name.
        observed: std::collections::BTreeMap<&'static str, u64>,
        /// The answer to the next observe of one row, in place of the idle one.
        first: Option<(&'static str, String)>,
    }

    impl Rig {
        fn new(names: &[&str]) -> Rig {
            Rig::first_answer(names, None)
        }

        fn first_answer(names: &[&str], first: Option<(&'static str, String)>) -> Rig {
            let s = crate::settings::fixture();
            let regs: Vec<_> = crate::registrations(&s)
                .into_iter()
                .filter(|r| names.contains(&r.name.as_str()))
                .collect();
            assert_eq!(regs.len(), names.len());
            let clock = VirtualClock::new(0);
            let changes = Arc::new(runtime::changes::ScriptedChanges::default());
            let mut engine =
                Engine::open(runtime::MemJournal::new(), Arc::new(clock.clone()), regs, 1)
                    .unwrap()
                    .with_sweep(60_000, changes.clone());
            changes.set(1);
            let idle = observes()
                .into_iter()
                .filter(|(n, _, _)| names.contains(n))
                .map(|(_, o, a)| (o, a))
                .collect();
            for name in names {
                let (_, stream, kind) = (TASKS.iter().find(|t| t.name == *name).unwrap().boot)();
                engine.start(stream, kind);
            }
            let mut rig = Rig {
                engine,
                clock,
                changes,
                idle,
                observed: Default::default(),
                first,
            };
            rig.settle();
            rig
        }

        /// Answers every pending effect: an observe idle, any other failed.
        fn settle(&mut self) {
            self.engine.run_until_idle().unwrap();
            loop {
                let pending = self.engine.pending_effects();
                if pending.is_empty() {
                    return;
                }
                for p in pending {
                    let out = match self.idle.iter().find(|(o, _)| *o == p.spec.name) {
                        Some((o, answer)) => {
                            *self.observed.entry(o).or_default() += 1;
                            let custom = self.first.take_if(|(f, _)| f == o);
                            Outcome::Succeeded(custom.map_or_else(|| answer.clone(), |(_, a)| a))
                        }
                        None => Outcome::Failed("scripted".into()),
                    };
                    self.engine.complete(&p.key, out).unwrap();
                }
                self.engine.run_until_idle().unwrap();
            }
        }

        fn advance(&mut self, ms: u64) {
            let target = self.clock.now_ms() + ms;
            while let Some(at) = self.engine.next_timer_at().filter(|t| *t <= target) {
                self.clock.advance_to(at);
                self.settle();
            }
            self.clock.advance_to(target);
            self.settle();
        }
    }

    #[test_id(t7d1h3q)]
    #[test]
    fn an_idle_hour_of_family_a_runs_none_of_its_observes() {
        let names: Vec<&str> = TASKS.iter().map(|t| t.name).collect();
        let mut rig = Rig::new(&names);
        rig.advance(submission_provision::MIN_GAP_MS);
        let silent: Vec<_> = observes()
            .into_iter()
            .filter(|(_, o, _)| !rig.observed.contains_key(o))
            .map(|(n, _, _)| n)
            .collect();
        assert!(silent.is_empty(), "the boot ticks of {silent:?} asked for nothing, so the quiet below proves nothing for them");
        let booted = rig.observed.clone();
        for _ in 0..61 {
            rig.advance(60_000);
        }
        let s = crate::settings::fixture();
        let polls_in_the_hour = |o: &str| {
            TASKS
                .iter()
                .find(|t| t.effects[0] == o)
                .and_then(|t| t.period)
                .map(|p| 61 * 60_000 / (p.every)(&s))
        };
        let ran: Vec<_> = rig
            .observed
            .iter()
            .filter(|(o, n)| {
                *n - booted.get(*o).copied().unwrap_or(0) > polls_in_the_hour(o).unwrap_or(0)
            })
            .collect();
        assert!(ran.is_empty(), "an observe ran in an idle hour: {ran:?}");
    }

    impl Rig {
        fn cause(&mut self, id: &str, stream: &str, kind: EventKind) {
            self.engine.submit(id, stream, kind).unwrap();
            self.settle();
        }

        fn observes_of(&self, observe: &str) -> u64 {
            self.observed.get(observe).copied().unwrap_or(0)
        }
    }

    /// Each cause a row declares, delivered alone after an idle stretch: the row observes once, and
    /// the same cause is no observe for the other rows.
    #[test_id(t5k2m8e)]
    #[test]
    fn every_declared_cause_of_a_family_a_row_wakes_it_once() {
        let s = crate::settings::fixture();
        let names: Vec<&str> = TASKS.iter().map(|t| t.name).collect();
        let mut rig = Rig::new(&names);
        rig.advance(submission_provision::MIN_GAP_MS);
        let mut causes = 0;
        for row in TASKS {
            let observe = observes()
                .into_iter()
                .find(|(n, _, _)| *n == row.name)
                .unwrap()
                .1;
            let gap = (row.cadence_ms)(&s).max(60_000);
            let mut expect_one = |rig: &mut Rig, what: String, cause: &dyn Fn(&mut Rig)| {
                rig.advance(gap);
                let before = rig.observes_of(observe);
                cause(rig);
                rig.advance(gap);
                assert_eq!(
                    rig.observes_of(observe) - before,
                    1,
                    "{}: {what} wakes it once",
                    row.name
                );
                causes += 1;
            };
            for (n, prefix) in row.reads.prefixes().iter().enumerate() {
                let key = format!("{prefix}probe");
                expect_one(&mut rig, format!("a change under {prefix}"), &|rig| {
                    let c = StoreChanged {
                        rev: 10 + n as u64,
                        keys: vec![key.clone()],
                        reload: false,
                        ..Default::default()
                    };
                    rig.changes.set(c.rev);
                    rig.cause(&format!("c/{}/{n}", row.name), STORE_STREAM, c.kind());
                });
            }
            for (n, file) in (row.files)(&s).iter().enumerate() {
                let path = file.to_string_lossy().into_owned();
                expect_one(&mut rig, format!("a change to {path}"), &|rig| {
                    let c = FileChanged {
                        seq: 1000 + n as u64,
                        paths: vec![path.clone()],
                        overflow: false,
                        ..Default::default()
                    };
                    rig.cause(&format!("f/{}/{n}", row.name), FILE_STREAM, c.kind());
                });
            }
            for (n, kind) in row.forge.iter().enumerate() {
                expect_one(
                    &mut rig,
                    format!("a {kind:?} delivery for its repository"),
                    &|rig| {
                        let delivery = runtime::ForgeChanged {
                            repository: "acme/widgets".into(),
                            kind: *kind,
                            number: Some(7),
                        };
                        rig.cause(
                            &runtime::ForgeChanged::submit_id(&format!("{}/{n}", row.name)),
                            runtime::FORGE_STREAM,
                            delivery.kind(),
                        );
                    },
                );
            }
        }
        assert!(
            causes > 20,
            "the rows declared too little for this to prove anything: {causes}"
        );
    }

    /// A row's first observe answers `answer`; the observe it arms a `Due` for runs at `due_ms` from the boot and not a millisecond before.
    fn assert_due(row: &str, answer: String, due_ms: u64) {
        let observe = observes()
            .into_iter()
            .find(|(n, _, _)| *n == row)
            .unwrap()
            .1;
        let mut rig = Rig::first_answer(&[row], Some((observe, answer)));
        assert_eq!(
            rig.observes_of(observe),
            1,
            "{row}: the boot asks for its first observe"
        );
        rig.advance(due_ms - 1);
        assert_eq!(
            rig.observes_of(observe),
            1,
            "{row}: it observes before its due time {due_ms}"
        );
        rig.advance(1);
        assert_eq!(
            rig.observes_of(observe),
            2,
            "{row}: it does not observe at its due time {due_ms}"
        );
    }

    #[test_id(tn3x6dc)]
    #[test]
    fn sweep_target_observes_when_the_first_not_yet_stale_thing_becomes_stale() {
        assert_due(
            sweep_target::NAME,
            serde_json::to_string(&sweep_target::Snapshot {
                next_stale_in_secs: Some(90),
                ..Default::default()
            })
            .unwrap(),
            90_000,
        );
    }

    #[test_id(ty4g7hk)]
    #[test]
    fn sentinel_call_observes_when_a_snooze_a_pause_or_a_marker_ends() {
        assert_due(
            sentinel_call::NAME,
            serde_json::to_string(&sentinel_call::Snapshot {
                next_due_in_ms: Some(90_000),
                ..Default::default()
            })
            .unwrap(),
            90_000,
        );
    }

    #[test_id(trsbo1x)]
    #[test]
    fn sentinel_pass_observes_when_a_land_that_is_not_yet_stale_goes_stale() {
        let snap = sentinel_pass::Snapshot {
            rows: Some(vec![sentinel_pass::Row {
                state: "SUBMITTED".into(),
                ..Default::default()
            }]),
            land_age_secs: Some(40),
            land_stale_secs: 100,
            ..Default::default()
        };
        assert_due(
            sentinel_pass::NAME,
            serde_json::to_string(&snap).unwrap(),
            61_000,
        );
    }

    #[test_id(t8lwoj1)]
    #[test]
    fn sift_observes_when_a_timed_wait_hold_runs_out() {
        let repo = sift::Repo {
            wait_ends_s: Some(90),
            ..Default::default()
        };
        let snap = sift::Snapshot {
            repos: [("spira".to_string(), repo)].into(),
        };
        assert_due(sift::NAME, serde_json::to_string(&snap).unwrap(), 90_000);
    }

    fn pass_due(snap: sentinel_pass::Snapshot, due_ms: u64) {
        assert_due(
            sentinel_pass::NAME,
            serde_json::to_string(&snap).unwrap(),
            due_ms,
        );
    }

    #[test_id(t1r4wi2)]
    #[test]
    fn sentinel_pass_observes_when_a_working_beads_lease_lapses() {
        let row = sentinel_pass::Row {
            state: "WORKING".into(),
            lease_until_ms: Some(100_000),
            ..Default::default()
        };
        pass_due(
            sentinel_pass::Snapshot {
                rows: Some(vec![row]),
                reclaim_grace_secs: 10_800,
                ..Default::default()
            },
            101_000,
        );
    }

    #[test_id(tdkky9b)]
    #[test]
    fn sentinel_pass_observes_when_an_ask_hold_has_stood_the_reclaim_grace() {
        let row = sentinel_pass::Row {
            state: "READY".into(),
            holds: vec!["ask".into()],
            updated_at_ms: Some(50_000),
            ..Default::default()
        };
        pass_due(
            sentinel_pass::Snapshot {
                rows: Some(vec![row]),
                reclaim_grace_secs: 100,
                ..Default::default()
            },
            150_000,
        );
    }

    #[test_id(tgyohpx)]
    #[test]
    fn sentinel_pass_observes_when_a_stack_conflict_marker_comes_to_report_age() {
        let age = spira_config::stack_conflict::REPORT_AGE.as_secs();
        let markers = [("sp-b".to_string(), ("tip".to_string(), age - 100))].into();
        pass_due(
            sentinel_pass::Snapshot {
                conflict_markers: markers,
                ..Default::default()
            },
            100_000,
        );
    }
}
