//! The intake and persona task group. Each task is a module declared by its `task.toml`, and
//! holds its own row, its effect classes and what it needs of the host.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

use serde::{Deserialize, Serialize};

pub use task_kernel::flow::{cadence, cadence_ms, commands, pinned, refuse, Cycle, Transition};

include!(concat!(env!("OUT_DIR"), "/task_modules.rs"));

/// What every intake task asks of its host's effects.
pub trait Host: 'static {
    fn run_dir(&self) -> &std::path::Path;
    /// The store's socket.
    fn lc_socket(&self) -> &std::path::Path;
    /// What a watch row's observe was asked with, for the topics it will publish.
    fn watch_track(&self, input: &str);
}

/// A bead a trigger task files: the fields `bead.sh file` / `bdq create` write today.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bead {
    pub title: String,
    pub kind: String,
    pub priority: u8,
    pub labels: Vec<String>,
    pub body: String,
    pub persona: Option<String>,
    pub repo: Option<String>,
}

/// A stateless trigger's decision over one snapshot: skip with a reason (a wide-event field), or file one bead.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Decision {
    Skip(String),
    File(Bead),
}

#[cfg(test)]
mod rows {
    use crate::tests::{Nowhere, Pins};
    include!(concat!(env!("OUT_DIR"), "/task_rows.rs"));
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::Path;

    use super::*;
    use task_kernel::Settings;

    pub(crate) struct Pins(pub(crate) BTreeMap<String, String>);

    impl Settings for Pins {
        fn task_config(&self) -> &BTreeMap<String, String> {
            &self.0
        }
        fn run_dir(&self) -> &Path {
            Path::new("run-here")
        }
        fn queue_dir(&self) -> &Path {
            Path::new("queue-here")
        }
        fn repo_map(&self) -> &Path {
            Path::new("map-here")
        }
        fn wiki(&self) -> &Path {
            Path::new("wiki-here")
        }
        fn observing(&self, _: &str) -> bool {
            false
        }
    }

    pub(crate) struct Nowhere;

    impl Host for Nowhere {
        fn run_dir(&self) -> &Path {
            Path::new("run-here")
        }
        fn lc_socket(&self) -> &Path {
            Path::new("sock-here")
        }
        fn watch_track(&self, _: &str) {}
    }

    pub(crate) fn pins(keys: &[&str], set: &[(&str, &str)]) -> Pins {
        Pins(
            keys.iter()
                .map(|k| {
                    let v = set.iter().find(|(n, _)| n == k).map_or("1", |(_, v)| *v);
                    (k.to_string(), v.to_string())
                })
                .collect(),
        )
    }

    #[test_id(tzdkj5g)]
    #[test]
    fn the_rows_are_named_once_each_with_a_stream_of_their_own_and_a_runner_for_nothing_undeclared()
    {
        let names: BTreeSet<_> = crate::rows::ALL.iter().map(|t| t.name).collect();
        let streams: BTreeSet<_> = crate::rows::ALL.iter().map(|t| t.stream()).collect();
        assert_eq!(names.len(), crate::rows::ALL.len());
        assert_eq!(streams.len(), crate::rows::ALL.len());
        for t in crate::rows::ALL {
            for (effect, _) in t.runners {
                assert!(
                    t.effects.contains(effect),
                    "{} runs {effect}, which it does not declare",
                    t.name
                );
            }
        }
    }
}
