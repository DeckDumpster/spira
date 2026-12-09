//! The landing task group: `queue.step`, `publish` and `landing`. Each runs on
//! `task_kernel::akit`; a host lists the rows through [`Landing`], naming its own settings and
//! effects.

use std::marker::PhantomData;
use std::path::Path;

use task_kernel::dirs::repo_dirs;
use task_kernel::topics::{ALL_REF_TOPICS, LAND_REF_TOPICS};
use task_kernel::{Reads, Settings, Task};

pub mod landing;
pub mod publish;
pub mod queue_step;
pub mod unpublished;

/// What the landing tasks ask of the host's settings beyond the kernel's.
pub trait Layout {
    fn queue_dir(&self) -> &Path;
}

/// What the landing tasks ask of the host's effects.
pub trait Host: 'static {
    fn run_dir(&self) -> &Path;
    fn queue_dir(&self) -> &Path;
    /// The store's socket.
    fn lc_socket(&self) -> &Path;
    fn batches_on_store(&self) -> bool;
    fn refs(&self) -> &spira_pub::refs::RefBus;
    fn mail(&self) -> Option<&mail::env::Env>;
    /// The environment the Concierge's mail is sent under, when it has its own.
    fn concierge_mail(&self) -> Option<&mail::env::Env>;
    /// Hands the open pull-request topics `task` holds to the publisher.
    fn pr_track(&self, task: &str, open: task_kernel::pr_told::Topics);
    fn pr_publish(&self, task: &str, input: &str) -> Result<String, String>;
    fn publish_kept(&self) -> &publish::edge::Kept;
    /// Starts one unit leg of `task`.
    fn start_unit(
        &self,
        task: &str,
        key: &str,
        argv: Vec<String>,
        vars: Vec<(String, String)>,
        cwd: Option<std::path::PathBuf>,
    ) -> Result<String, String>;
}

fn run_files<S: Settings>(s: &S) -> Vec<std::path::PathBuf> {
    let run = s.run_dir();
    vec![
        run.to_path_buf(),
        run.join(spira_config::stack_conflict::DIR),
    ]
}

fn repo_map_files<S: Settings>(s: &S) -> Vec<std::path::PathBuf> {
    vec![s.repo_map().to_path_buf()]
}

fn queue_files<S: Settings + Layout>(s: &S) -> Vec<std::path::PathBuf> {
    [
        run_files(s),
        repo_map_files(s),
        repo_dirs(|r| s.queue_dir().join(r)),
    ]
    .concat()
}

/// The landing rows for a host whose settings are `S` and whose effects are `E`.
pub struct Landing<S, E>(PhantomData<(S, E)>);

impl<S: Settings + Layout + 'static, E: Host> Landing<S, E> {
    pub const QUEUE_STEP: Task<S, E> = Task {
        name: queue_step::NAME,
        reads: Reads::Only(&["batches/", "lifecycle/"]),
        plane: runtime::Plane::Work,
        signal: &[],
        boot: queue_step::QueueStep::boot,
        cadence_ms: |_| queue_step::CADENCE_MS,
        files: queue_files::<S>,
        units: |_| vec![],
        forge: &[runtime::ForgeKind::Check, runtime::ForgeKind::PullRequest],
        topics: &[
            LAND_REF_TOPICS,
            spira_pub::topics::WORLD_STATE,
            spira_pub::topics::STOPS,
        ],
        period: None,
        effects: queue_step::EFFECTS,
        runners: {
            use queue_step::{edge as x, *};
            &[
                (OBSERVE, x::observe::<E>),
                (PUSH, x::push::<E>),
                (LAND, x::land::<E>),
                (CLOSE_BEAD, x::close_bead::<E>),
                (PR_CLOSE, x::pr_close::<E>),
                (CANCEL_RUNS, x::cancel_runs::<E>),
                (RERUN, x::rerun::<E>),
                (JUDGEMENT, x::judgement::<E>),
                (EJECT, x::eject::<E>),
                (RECONCILE, x::reconcile::<E>),
                (SWEEP, x::sweep::<E>),
                (FILE_BUG, x::file_bug::<E>),
                (NOTIFY, x::notify::<E>),
                (RECORD, x::record::<E>),
                (PR_TOPIC, |e, _, s| e.pr_publish(NAME, &s.input)),
            ]
        },
        keys: &[queue_step::KEYS],
        build: |s| queue_step::QueueStep::from_settings(s).registration(),
    };

    pub const PUBLISH: Task<S, E> = Task {
        name: publish::NAME,
        reads: Reads::Only(&["batches/", "lifecycle/", "planning/", "readiness/"]),
        plane: runtime::Plane::Work,
        signal: &[],
        boot: publish::Publish::boot,
        cadence_ms: |_| publish::MIN_GAP_MS,
        files: queue_files::<S>,
        units: |_| vec![],
        forge: &[runtime::ForgeKind::PullRequest, runtime::ForgeKind::Push],
        topics: &[
            LAND_REF_TOPICS,
            spira_pub::topics::WORLD_STATE,
            spira_pub::topics::STOPS,
        ],
        period: None,
        effects: publish::EFFECTS,
        runners: {
            use publish::{edge as x, *};
            &[
                (OBSERVE, x::observe::<E>),
                (PUSH_BRANCH, x::push_branch::<E>),
                (PUSH_FORGE, x::push_forge::<E>),
                (PR_CREATE, x::pr_create::<E>),
                (PR_CLOSE, x::pr_close::<E>),
                (CANCEL_RUNS, x::cancel_runs::<E>),
                (RETIRE, x::retire::<E>),
                (RERUN, x::rerun::<E>),
                (RECORD, x::record::<E>),
                (NOTIFY, x::notify::<E>),
                (SETTLE, x::settle::<E>),
                (START_CI, x::start_ci::<E>),
                (PR_TOPIC, |e, _, s| e.pr_publish(NAME, &s.input)),
            ]
        },
        keys: &[publish::KEYS],
        build: |s| publish::Publish::from_settings(s).registration(),
    };

    pub const LANDING: Task<S, E> = Task {
        name: landing::NAME,
        reads: Reads::Looks {
            wakes: &["lifecycle/", "planning/"],
            looks: &["deliveries/", "readiness/", "locks/lifecycle/"],
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot: landing::Landing::boot,
        cadence_ms: |_| landing::CADENCE_MS,
        files: repo_map_files::<S>,
        units: |_| vec![],
        forge: &[runtime::ForgeKind::PullRequest],
        topics: &[ALL_REF_TOPICS],
        period: None,
        effects: landing::EFFECTS,
        runners: {
            use landing::*;
            &[
                (OBSERVE, |e, _, _| observe(e)),
                (FETCH, |e, _, s| fetch(e.refs(), &s.input)),
                (DELIVER_PR_MERGED, |_, _, s| deliver_pr_merged(&s.input)),
                (DELIVER_BY_CONTENT, |_, _, s| deliver_by_content(&s.input)),
                (REOPEN, |_, _, s| reopen(&s.input)),
                (EVENT, |e, _, s| event(e, &s.input)),
                (NOTE, |_, _, s| note(&s.input)),
                (BUMP_REQUEUE, |_, _, s| bump_requeue(&s.input)),
                (ASK, |e, _, s| ask(e, &s.input)),
                (REBASE, |e, _, s| rebase_branch(e.refs(), &s.input)),
                (CONFINE, |_, _, s| confine(&s.input)),
                (FORCE_PUSH, |e, _, s| force_push(e.refs(), &s.input)),
                (PR_CREATE, |_, _, s| pr_create(&s.input)),
                (PR_AUTOMERGE, |_, _, s| pr_automerge(&s.input)),
            ]
        },
        keys: &[landing::KEYS],
        build: |s| landing::Landing::from_settings(s).registration(),
    };
}
