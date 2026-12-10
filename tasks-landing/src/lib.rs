//! The landing task group. Each task runs on `task_kernel::akit`, is declared by its
//! `task.toml`, and holds its own row, its effect classes and what it needs of the host.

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

/// What the landing rows' runners in the scheduler ask of its effects.
pub trait Host: 'static {
    /// The store's socket.
    fn lc_socket(&self) -> &Path;
    fn mail(&self) -> Option<&mail::env::Env>;
    fn pr_publish(&self, task: &str, input: &str) -> Result<String, String>;
}

/// What the landing runners the git program runs reach outside themselves through.
pub trait Outside: 'static {
    fn run_dir(&self) -> &Path;
    fn queue_dir(&self) -> &Path;
    /// The store's socket.
    fn lc_socket(&self) -> &Path;
    fn refs(&self) -> &spira_pub::refs::RefBus;
    /// Whether the batch machine is served from the control store.
    fn batches_on_store(&self) -> bool;
    /// Starts one unit leg of `task`.
    fn start_unit(
        &self,
        task: &str,
        key: &str,
        argv: Vec<String>,
        vars: Vec<(String, String)>,
        cwd: Option<std::path::PathBuf>,
    ) -> Result<String, String>;
    /// What publish last read from each repo's forge.
    fn publish_kept(&self) -> &publish::edge::Kept;
    fn registry(&self) -> Result<spira_config::repos::Registry, String> {
        queue_step::edge::registry()
    }
    /// One forge verb in `repo`.
    fn forge(
        &self,
        repo: &Path,
        verb: &str,
        args: &[&str],
        input: Option<&[u8]>,
    ) -> Result<forge::client::Reply, String> {
        queue_step::edge::forge_call(repo, verb, args, input)
    }
    /// One git command in `dir`: its stdout, or why it failed.
    fn git(
        &self,
        dir: &Path,
        args: &[&str],
        deadline: std::time::Duration,
    ) -> Result<String, String> {
        queue_step::edge::git(dir, args, deadline)
    }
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
mod rows {
    use crate::tests::{Nowhere, Pins};
    include!(concat!(env!("OUT_DIR"), "/task_rows.rs"));
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use super::*;

    pub(crate) struct Pins(BTreeMap<String, String>);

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

    pub(crate) struct Nowhere;

    impl Host for Nowhere {
        fn lc_socket(&self) -> &Path {
            Path::new("sock-here")
        }
        fn mail(&self) -> Option<&mail::env::Env> {
            None
        }
        fn pr_publish(&self, _: &str, _: &str) -> Result<String, String> {
            unreachable!("no row is run here")
        }
    }

    type Row = task_kernel::Task<Pins, Nowhere>;

    fn row_named(name: &str) -> Row {
        *crate::rows::ALL
            .iter()
            .find(|t| t.name == name)
            .unwrap_or_else(|| panic!("no row named {name}"))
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
        let rows = crate::rows::ALL;
        let names: BTreeSet<_> = rows.iter().map(|t| t.name).collect();
        let streams: BTreeSet<_> = rows.iter().map(|t| t.stream()).collect();
        assert_eq!((names.len(), streams.len()), (rows.len(), rows.len()));
        for t in rows {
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
        for row in crate::rows::ALL {
            let s = pins(row);
            assert_eq!((row.build)(&s).name, row.name);
            let mut lacking = pins(row);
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
        let row = row_named("publish");
        let s = pins(&row);
        let files = (row.files)(&s);
        assert!(files.contains(&Path::new("run-here").to_path_buf()));
        assert!(files.contains(&Path::new("map-here").to_path_buf()));
    }

    #[test_id(tr9j1ye)]
    #[test]
    fn a_publish_hand_off_wakes_the_publish_stream_and_a_settle_hand_off_wakes_queue_step() {
        use task_kernel::akit::targets;
        assert_eq!(
            targets(task_kernel::shape::PUBLISH_WANTED),
            [row_named("publish").stream()]
        );
        assert_eq!(
            targets("batch.settle_wanted"),
            [row_named("queue.step").stream()]
        );
    }
}
