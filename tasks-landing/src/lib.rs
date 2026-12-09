//! The landing task group: `queue.step`, `publish` and `landing`. Each runs on
//! `task_kernel::akit`; a host lists the rows through [`Landing`], naming its own settings and
//! effects.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

use std::marker::PhantomData;
use std::path::Path;

use task_kernel::dirs::repo_dirs;
use task_kernel::topics::{ALL_REF_TOPICS, LAND_REF_TOPICS};
use task_kernel::{Reads, Settings, Task};

pub mod landing;
pub mod publish;
pub mod queue_step;
pub mod unpublished;

/// What `task` waits on outside the scheduler, decoded from its carried body: `None` for a task
/// with no waits reader.
pub fn waits_of(task: &str, body: &str) -> Option<Vec<runtime::engine::Wait>> {
    match task {
        queue_step::NAME => Some(queue_step::waits(body)),
        _ => None,
    }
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

fn queue_files<S: Settings>(s: &S) -> Vec<std::path::PathBuf> {
    [
        run_files(s),
        repo_map_files(s),
        repo_dirs(|r| s.queue_dir().join(r)),
    ]
    .concat()
}

/// The class each of this group's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = {
    use runtime::pools::EffectClass::*;
    &[
        ("landing.ask", Store),
        ("landing.bump_requeue", Store),
        ("landing.confine", Git),
        ("landing.deliver_by_content", Store),
        ("landing.deliver_pr_merged", Store),
        ("landing.event", Store),
        ("landing.fetch", Git),
        ("landing.force_push", Git),
        ("landing.note", Store),
        ("landing.observe", Store),
        ("landing.pr_automerge", Forge),
        ("landing.pr_create", Forge),
        ("landing.rebase", Git),
        ("landing.reopen", Store),
        ("publish.cancel_runs", Forge),
        ("publish.pr_topic", Host),
        ("publish.retire", Git),
        ("publish.notify", Store),
        ("publish.observe", Store),
        ("publish.pr_close", Forge),
        ("publish.pr_create", Forge),
        ("publish.push_branch", Git),
        ("publish.push_forge", Git),
        ("publish.record", Host),
        ("publish.rerun", Forge),
        ("publish.settle", Git),
        ("publish.start_ci", Forge),
        ("queue.step.cancel_runs", Forge),
        ("queue.step.close_bead", Store),
        ("queue.step.eject", Store),
        ("queue.step.file_bug", Store),
        ("queue.step.judgement", Unit),
        ("queue.step.land", Store),
        ("queue.step.notify", Store),
        ("queue.step.observe", Store),
        ("queue.step.pr_close", Forge),
        ("queue.step.push", Git),
        ("queue.step.reconcile", Store),
        ("queue.step.pr_topic", Host),
        ("queue.step.record", Host),
        ("queue.step.rerun", Forge),
        ("queue.step.sweep", Store),
    ]
};

/// The landing rows for a host whose settings are `S` and whose effects are `E`.
pub struct Landing<S, E>(PhantomData<(S, E)>);

impl<S: Settings + 'static, E: Host> Landing<S, E> {
    pub const TASKS: &'static [Task<S, E>] = &[Self::QUEUE_STEP, Self::PUBLISH, Self::LANDING];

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
        wake: task_kernel::wake::keep,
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
        wake: |_, w| runtime::Wake { keys: true, ..w },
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
        wake: task_kernel::wake::keep,
        build: |s| landing::Landing::from_settings(s).registration(),
    };
}

#[cfg(test)]
mod handler_tests;

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use super::*;

    struct Pins(BTreeMap<String, String>);

    impl Settings for Pins {
        fn task_config(&self) -> &BTreeMap<String, String> {
            &self.0
        }
        fn run_dir(&self) -> &Path {
            Path::new("run-here")
        }
        fn repo_map(&self) -> &Path {
            Path::new("map-here")
        }
        fn wiki(&self) -> &Path {
            Path::new("wiki-here")
        }
        fn queue_dir(&self) -> &Path {
            Path::new("queue-here")
        }
        fn observing(&self, _: &str) -> bool {
            false
        }
    }

    struct Nowhere;

    impl Host for Nowhere {
        fn run_dir(&self) -> &Path {
            Path::new("run-here")
        }
        fn queue_dir(&self) -> &Path {
            Path::new("queue-here")
        }
        fn lc_socket(&self) -> &Path {
            Path::new("sock-here")
        }
        fn batches_on_store(&self) -> bool {
            false
        }
        fn refs(&self) -> &spira_pub::refs::RefBus {
            unreachable!("no row is run here")
        }
        fn mail(&self) -> Option<&mail::env::Env> {
            None
        }
        fn concierge_mail(&self) -> Option<&mail::env::Env> {
            None
        }
        fn pr_track(&self, _: &str, _: task_kernel::pr_told::Topics) {}
        fn pr_publish(&self, _: &str, _: &str) -> Result<String, String> {
            unreachable!("no row is run here")
        }
        fn publish_kept(&self) -> &publish::edge::Kept {
            unreachable!("no row is run here")
        }
        fn start_unit(
            &self,
            _: &str,
            _: &str,
            _: Vec<String>,
            _: Vec<(String, String)>,
            _: Option<std::path::PathBuf>,
        ) -> Result<String, String> {
            unreachable!("no row is run here")
        }
    }

    type Rows = Landing<Pins, Nowhere>;

    fn rows() -> [Task<Pins, Nowhere>; 3] {
        [Rows::QUEUE_STEP, Rows::PUBLISH, Rows::LANDING]
    }

    fn pins(row: &Task<Pins, Nowhere>) -> Pins {
        Pins(
            row.keys
                .concat()
                .iter()
                .map(|k| (k.to_string(), "x".to_string()))
                .collect(),
        )
    }

    #[test_id(tf2n6qa)]
    #[test]
    fn the_rows_are_named_once_each_with_a_stream_of_their_own_and_a_runner_for_nothing_undeclared()
    {
        let rows = rows();
        let names: BTreeSet<_> = rows.iter().map(|t| t.name).collect();
        let streams: BTreeSet<_> = rows.iter().map(|t| t.stream()).collect();
        assert_eq!((names.len(), streams.len()), (3, 3));
        for t in &rows {
            for (effect, _) in t.runners {
                assert!(
                    t.effects.contains(effect),
                    "{} runs {effect}, which it does not declare",
                    t.name
                );
            }
        }
    }

    #[test_id(tp7v3kc)]
    #[test]
    fn a_row_builds_from_the_settings_it_is_handed_and_a_key_they_lack_refuses_the_build() {
        for row in rows() {
            let s = pins(&row);
            assert_eq!((row.build)(&s).name, row.name);
            let mut lacking = pins(&row);
            let key = lacking.0.keys().next().cloned().unwrap();
            lacking.0.remove(&key);
            assert!(
                std::panic::catch_unwind(|| (row.build)(&lacking)).is_err(),
                "{} built without {key}",
                row.name
            );
        }
    }

    #[test_id(tq4m8zd)]
    #[test]
    fn the_files_the_queue_rows_watch_follow_the_settings_run_directory_and_repository_map() {
        let s = pins(&Rows::PUBLISH);
        let files = (Rows::PUBLISH.files)(&s);
        assert!(files.contains(&Path::new("run-here").to_path_buf()));
        assert!(files.contains(&Path::new("map-here").to_path_buf()));
    }

    #[test_id(tr9j1ye)]
    #[test]
    fn a_publish_hand_off_wakes_the_publish_stream_and_a_settle_hand_off_wakes_queue_step() {
        use task_kernel::akit::targets;
        assert_eq!(targets(queue_step::PUBLISH_WANTED), [publish::STREAM]);
        assert_eq!(targets("batch.settle_wanted"), [queue_step::STREAM]);
        assert!(queue_step::WAKES.contains(&"batch.settle_wanted"));
    }

    #[test_id(tu5c2hb)]
    #[test]
    fn a_snapshot_with_nothing_in_it_asks_each_task_for_nothing() {
        assert!(queue_step::decide(&Default::default(), &Default::default())
            .1
            .is_empty());
        assert!(publish::decide(&Default::default(), &Default::default())
            .1
            .is_empty());
        assert!(landing::decide(&Default::default(), &Default::default())
            .1
            .is_empty());
    }
}
