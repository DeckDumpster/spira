//! The landing task group: `queue.step`, `publish` and `landing`. Each runs on
//! `task_kernel::akit`, is declared by its `task.toml`, and holds its own row, its effect classes
//! and what it needs of the host.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

use std::path::Path;

use task_kernel::dirs::{repo_dirs, repo_map_files};
use task_kernel::Settings;

include!(concat!(env!("OUT_DIR"), "/task_modules.rs"));
pub mod unpublished;

/// What `task` waits on outside the scheduler, decoded from its carried body: `None` for a task
/// with no waits reader.
pub fn waits_of(task: &str, body: &str) -> Option<Vec<runtime::engine::Wait>> {
    match task {
        queue_step::NAME => Some(queue_step::waits(body)),
        _ => None,
    }
}

/// What every landing task asks of the host's effects.
pub trait Host: 'static {
    fn run_dir(&self) -> &Path;
    fn queue_dir(&self) -> &Path;
    /// The store's socket.
    fn lc_socket(&self) -> &Path;
    fn refs(&self) -> &spira_pub::refs::RefBus;
    fn mail(&self) -> Option<&mail::env::Env>;
    /// Hands the open pull-request topics `task` holds to the publisher.
    fn pr_track(&self, task: &str, open: task_kernel::pr_told::Topics);
    fn pr_publish(&self, task: &str, input: &str) -> Result<String, String>;
}

fn run_files<S: Settings>(s: &S) -> Vec<std::path::PathBuf> {
    let run = s.run_dir();
    vec![
        run.to_path_buf(),
        run.join(spira_config::stack_conflict::DIR),
    ]
}

fn queue_files<S: Settings>(s: &S) -> Vec<std::path::PathBuf> {
    [
        run_files(s),
        repo_map_files(s),
        repo_dirs(|r| s.queue_dir().join(r)),
    ]
    .concat()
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
        fn refs(&self) -> &spira_pub::refs::RefBus {
            unreachable!("no row is run here")
        }
        fn mail(&self) -> Option<&mail::env::Env> {
            None
        }
        fn pr_track(&self, _: &str, _: task_kernel::pr_told::Topics) {}
        fn pr_publish(&self, _: &str, _: &str) -> Result<String, String> {
            unreachable!("no row is run here")
        }
    }

    impl queue_step::Needs for Nowhere {
        fn batches_on_store(&self) -> bool {
            false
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

    impl publish::Needs for Nowhere {
        fn publish_kept(&self) -> &publish::edge::Kept {
            unreachable!("no row is run here")
        }
    }

    impl landing::Needs for Nowhere {
        fn concierge_mail(&self) -> Option<&mail::env::Env> {
            None
        }
    }

    type Row = task_kernel::Task<Pins, Nowhere>;

    fn rows() -> [Row; 3] {
        [
            queue_step::Row::<Pins, Nowhere>::TASK,
            publish::Row::<Pins, Nowhere>::TASK,
            landing::Row::<Pins, Nowhere>::TASK,
        ]
    }

    fn pins(row: &Row) -> Pins {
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
        let publish = publish::Row::<Pins, Nowhere>::TASK;
        let s = pins(&publish);
        let files = (publish.files)(&s);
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
