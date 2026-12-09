//! The sweeps task group: the tasks whose `task.toml` names a module of this crate as its row.
//! Each module runs on `task_kernel::kit`, is declared by its `task.toml`, and holds its own row,
//! its effect classes and what it needs of the host.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

include!(concat!(env!("OUT_DIR"), "/task_modules.rs"));

/// What every sweep that reads the run directory, the store or the held registry asks of the host's effects.
pub trait Host: 'static {
    fn run_dir(&self) -> &std::path::Path;
    /// The store's socket.
    fn lc_socket(&self) -> &std::path::Path;
    /// The registry of repositories under `home`, built again only when what it reads moved.
    fn held_registry(
        &self,
        run: &std::path::Path,
        home: &std::path::Path,
    ) -> spira_config::repos::Registry;
}

/// The store client the runners reach lc-serve through: the host's socket, with the socket client's 5 s deadline.
pub fn lc(e: &impl Host) -> spira_store::lc_call::LcClient {
    spira_store::lc_call::LcClient::socket(e.lc_socket().to_path_buf())
}

/// A key's value from the process's pinned config, for a runner whose task reads it at the act.
pub fn pinned(key: &str) -> Result<String, String> {
    spira_config::process::cfg(key)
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

    use task_kernel::Settings;

    use super::*;

    pub(crate) struct Pins(pub(crate) BTreeMap<String, String>);

    impl Settings for Pins {
        fn task_config(&self) -> &BTreeMap<String, String> {
            &self.0
        }
        fn run_dir(&self) -> &Path {
            Path::new("run-here")
        }
        fn queue_dir(&self) -> &Path {
            Path::new("queue")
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
        fn held_registry(&self, _: &Path, _: &Path) -> spira_config::repos::Registry {
            unreachable!("no row is run here")
        }
    }

    pub(crate) fn pins(keys: &[&str], set: &[(&str, &str)]) -> Pins {
        Pins(
            keys.iter()
                .map(|k| {
                    let v = set.iter().find(|(n, _)| n == k).map_or("x", |(_, v)| *v);
                    (k.to_string(), v.to_string())
                })
                .collect(),
        )
    }

    #[test_id(t00pm3n)]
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
