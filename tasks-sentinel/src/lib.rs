//! The sentinel task group: `sentinel.call`, `sentinel.pass`, `sift`, `sweep.target`,
//! `gate.worker` and `submission.provision`. Each module runs on `task_kernel::shape`; a host
//! lists the rows through [`Sentinel::TASKS`], naming its own settings and effects.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

use std::marker::PhantomData;
use std::path::{Path, PathBuf};

use task_kernel::dirs::{dirs_to_depth, release_dirs, repo_map_files, run_files};
use task_kernel::topics::{ALL_REF_TOPICS, LAND_REF_TOPICS, SPIRA_BRANCH_TOPICS};
use task_kernel::{Reads, Settings, Task};

pub mod gate_worker;
pub mod held_inputs;
pub use bead::hold_review;
pub mod sentinel_call;
pub mod sentinel_pass;
pub mod sift;
pub mod status_verbs;
pub mod submission_provision;
pub mod sweep_target;
pub mod view_reads;

/// The scheduler source `submission.provision` asks to reload.
pub const SUBMISSION_SOURCE: &str = "submission";

/// What the group asks of the host's effects.
pub trait Host: 'static {
    fn run_dir(&self) -> &Path;
    /// The store's socket.
    fn lc_socket(&self) -> &Path;
    fn metrics_endpoint(&self) -> Option<&str>;
    fn units(&self) -> Option<&dyn runtime::units::Units>;
    fn refs(&self) -> &spira_pub::refs::RefBus;
    /// A stop a task lifted, said on its `stop/` topic.
    fn say_stop(&self, said: (String, Option<serde_json::Value>));
    /// The state directory of the VM pool, when the host has one.
    fn vm_state_dir(&self) -> Option<&Path>;
    fn gate_say(&self) -> landing_pass::gateq::Say;
    fn tower(&self) -> &sentinel::tower::Carry;
    /// The registry of repositories under `home`, built again only when what it reads moved.
    fn held_registry(&self, run: &Path, home: &Path) -> spira_config::repos::Registry;
    /// Tracks the watch rows' subjects named in a probe's input.
    /// One `unit.*` effect (`spec.name`) on the host's unit manager.
    fn unit(&self, spec: &runtime::event::EffectSpec) -> Result<String, String>;
    fn watch_track(&self, input: &str);
    /// Asks the running source to reload.
    fn reload_source(&self, source: &str) -> Result<String, String>;
}

/// The class each of this group's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = {
    use runtime::pools::EffectClass::*;
    &[
        ("gate.worker.claim", Store),
        ("gate.worker.complete", Store),
        ("gate.worker.discard", Store),
        ("gate.worker.observe", Store),
        ("gate.worker.recover", Store),
        ("gate.worker.retain_output", Host),
        ("gate.worker.tip", Git),
        ("sentinel-call.hold_lift", Host),
        ("sentinel-call.metric", Host),
        ("sentinel-call.observe", Store),
        ("sentinel-call.preempt_log", Host),
        ("sentinel-call.preempt", Unit),
        ("sentinel-call.unit_start", Unit),
        ("sentinel-pass.ask", Store),
        ("sentinel-pass.content_label", Store),
        ("sentinel-pass.content_note", Store),
        ("sentinel-pass.incident_event", Store),
        ("sentinel-pass.landing_start", Unit),
        ("sentinel-pass.lc_close", Store),
        ("sentinel-pass.lc_event", Store),
        ("sentinel-pass.lc_fact", Store),
        ("sentinel-pass.lc_hold", Store),
        ("sentinel-pass.lc_unhold", Store),
        ("sentinel-pass.observe", Store),
        ("sentinel-pass.phase_metric", Host),
        ("sentinel-pass.pilgrimage_close", Store),
        ("sentinel-pass.recompute_blocked", Store),
        ("sentinel-pass.reflect", Unit),
        ("sentinel-pass.stop_holder", Unit),
        ("sentinel-pass.stop_doomed", Store),
        ("sentinel-pass.strand", Store),
        ("sentinel-pass.watchtower", Host),
        ("sift.fetch_base", Git),
        ("sift.note", Store),
        ("sift.observe", Git),
        ("sift.record_pass", Store),
        ("sift.send_back", Store),
        ("sift.supersede", Store),
        ("submission-provision.cert_renew", Host),
        ("submission-provision.config_set", Host),
        ("submission-provision.firewall_open", Host),
        ("submission-provision.observe", Store),
        ("submission-provision.password_write", Host),
        ("submission-provision.unit_restart", Host),
        ("sweep.target.observe", Store),
        ("sweep.target.remove_foreign_run", Host),
        ("sweep.target.remove_hand_target", Host),
        ("sweep.target.remove_target", Host),
    ]
};

/// The group's rows for a host whose settings are `S` and whose effects are `E`.
pub struct Sentinel<S, E>(PhantomData<(S, E)>);

impl<S: Settings + 'static, E: Host> Sentinel<S, E> {
    pub const TASKS: &'static [Task<S, E>] = &[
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
            wake: task_kernel::wake::keep,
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
                looks: &["events/", "locks/lifecycle/", "facts/", "history/"],
            },
            plane: runtime::Plane::Work,
            signal: &[],
            boot: sentinel_pass::SentinelPass::boot,
            cadence_ms: |_| sentinel_pass::CADENCE_MS,
            files: |s| {
                [
                    run_files(s),
                    repo_map_files(s),
                    release_dirs(s),
                    vec![spira_config::hold_diagnosis::dir(s.run_dir())],
                ]
                .concat()
            },
            units: |_| vec![],
            forge: &[],
            topics: &[
                ALL_REF_TOPICS,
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
            wake: task_kernel::wake::keep,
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
                    repo_map_files(s),
                    vec![s.wiki().to_path_buf()],
                    identity_files(s),
                ]
                .concat()
            },
            units: |_| vec![],
            forge: &[],
            topics: &[LAND_REF_TOPICS, SPIRA_BRANCH_TOPICS],
            period: None,
            effects: sift::EFFECTS,
            runners: &[
                (sift::OBSERVE, |e, _, s| sift::observe(e, &s.input)),
                (sift::FETCH_BASE, |e, _, s| {
                    sift::fetch_base(e.refs(), &s.input)
                }),
                (sift::NOTE, |e, _, s| sift::note(e, s)),
                (sift::SEND_BACK, |e, _, s| sift::send_back(e, s)),
                (sift::RECORD_PASS, |e, _, s| sift::record_pass(e, s)),
                (sift::SUPERSEDE, |e, _, s| sift::supersede(e, s)),
            ],
            keys: &[sift::KEYS],
            wake: task_kernel::wake::keep,
            build: |s| sift::Sift::from_settings(s).registration(),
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
                    sweep_target::observe(e.run_dir())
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
            wake: task_kernel::wake::keep,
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
            topics: &[spira_pub::topics::GATE_JOBS, ALL_REF_TOPICS],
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
            wake: task_kernel::wake::keep,
            build: |s| gate_worker::GateWorker::from_settings(s).registration(),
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
            wake: task_kernel::wake::keep,
            build: |s| submission_provision::SubmissionProvision::from_settings(s).registration(),
        },
    ];
}

fn sweep_target_files<S: Settings>(s: &S) -> Vec<PathBuf> {
    let roots = s
        .task_config()
        .get("SPIRA_HAND_TARGET_ROOTS")
        .map(|v| v.split_whitespace().map(PathBuf::from).collect::<Vec<_>>())
        .unwrap_or_default();
    [
        roots,
        vec![s.run_dir().join("worktree")],
        dirs_to_depth(&s.run_dir().join("foreign-cache"), 2),
    ]
    .concat()
}

fn gate_worker_files<S: Settings>(s: &S) -> Vec<PathBuf> {
    let gate = s.run_dir().join("gate-worker");
    let slots: usize = s
        .task_config()
        .get("SPIRA_CERTIFY_PAR")
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(1);
    let mut files = vec![
        gate.join("legs"),
        spira_config::admission::Pool::Gate.dir(s.run_dir()),
    ];
    files.push(s.run_dir().join("rounds"));
    files.push(s.repo_map().to_path_buf());
    for n in 0..slots {
        files.push(gate.join("legs").join(n.to_string()));
    }
    files
}

fn sentinel_call_files<S: Settings>(s: &S) -> Vec<PathBuf> {
    let run = &s.run_dir();
    let mut files = run_files(s);
    files.extend(release_dirs(s));
    files.extend(
        spira_config::resolve::locate_home_for_process()
            .ok()
            .map(|home| spira_config::runes::runes_dir(&home)),
    );
    files.push(run.join("worktree"));
    files.extend(dirs_to_depth(&run.join("worktree"), 1));
    for base in spira_config::build_dir::configured_bases() {
        files.extend(dirs_to_depth(&base, 2));
    }
    files.sort();
    files.dedup();
    files
}

fn identity_files<S: Settings>(s: &S) -> Vec<PathBuf> {
    let Some(rel) = s
        .task_config()
        .get("SPIRA_IDENTITY_PROJECTS")
        .filter(|r| !r.is_empty())
    else {
        return vec![];
    };
    dirs_to_depth(&s.wiki().join(rel), 1)
}

fn submission_files<S: Settings>(_: &S) -> Vec<PathBuf> {
    let ufw = PathBuf::from(format!("{}/ufw/ufw.conf", system_paths::ETC));
    match submission_provision::submission_dir() {
        Some(dir) => vec![dir, ufw],
        None => vec![ufw],
    }
}
