//! The intake and persona task group: `duties`, `incident.file`, `intake.filings`, `intake.gh`,
//! `intake.gh_closeout`, `intake.kit_bump`, `persona.ops` and the groom, Mimir and warden
//! triggers. Each module is one task, declared by its `task.toml`, and holds its own row, its effect
//! classes and what it needs of the host.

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
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::Path;

    use super::*;
    use task_kernel::{Settings, Task};

    struct Pins(BTreeMap<String, String>);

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

    struct Nowhere;

    impl Host for Nowhere {
        fn run_dir(&self) -> &Path {
            Path::new("run-here")
        }
        fn lc_socket(&self) -> &Path {
            Path::new("sock-here")
        }
        fn watch_track(&self, _: &str) {}
    }

    impl duties::Needs for Nowhere {
        fn home_repo_root(&self) -> Result<String, String> {
            unreachable!("no row is run here")
        }
        fn git_read(_: &Path, _: &[&str]) -> Result<Vec<u8>, String> {
            unreachable!("no row is run here")
        }
        fn operator_alert(&self, _: &str, _: &str, _: &str) -> Result<String, String> {
            unreachable!("no row is run here")
        }
    }

    impl intake_gh::Needs for Nowhere {
        fn issue_connect(&self) {}
        fn issue_publish(&self, _: &str) -> Result<String, String> {
            unreachable!("no row is run here")
        }
        fn report_spend(&self) {}
        fn count_api_call(_: &str, _: Option<u16>) {}
        fn held_registry(&self, _: &Path, _: &str, _: &Path) -> spira_config::repos::Registry {
            unreachable!("no row is run here")
        }
        fn stamp_files(_: &[std::path::PathBuf]) -> String {
            unreachable!("no row is run here")
        }
    }

    impl persona_ops::Needs for Nowhere {
        fn units(&self) -> Option<&dyn runtime::units::Units> {
            None
        }
    }

    struct Rows;

    impl Rows {
        const TASKS: &'static [Task<Pins, Nowhere>] = &[
            duties::Row::<Pins, Nowhere>::TASK,
            incident_file::Row::<Pins, Nowhere>::TASK,
            intake_filings::Row::<Pins, Nowhere>::TASK,
            intake_gh::Row::<Pins, Nowhere>::TASK,
            intake_gh_closeout::Row::<Pins, Nowhere>::TASK,
            intake_kit_bump::Row::<Pins, Nowhere>::TASK,
            persona_ops::Row::<Pins, Nowhere>::TASK,
            trigger_groom::Row::<Pins, Nowhere>::TASK,
            trigger_mimir::Row::<Pins, Nowhere>::TASK,
            trigger_warden::Row::<Pins, Nowhere>::TASK,
        ];
    }

    fn pins(keys: &[&str], set: &[(&str, &str)]) -> Pins {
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
        let names: BTreeSet<_> = Rows::TASKS.iter().map(|t| t.name).collect();
        let streams: BTreeSet<_> = Rows::TASKS.iter().map(|t| t.stream()).collect();
        assert_eq!(names.len(), Rows::TASKS.len());
        assert_eq!(streams.len(), Rows::TASKS.len());
        for t in Rows::TASKS {
            for (effect, _) in t.runners {
                assert!(
                    t.effects.contains(effect),
                    "{} runs {effect}, which it does not declare",
                    t.name
                );
            }
        }
    }

    #[test_id(t26ibaj)]
    #[test]
    fn a_rows_cadence_is_read_from_the_settings_it_is_handed_and_a_key_they_lack_refuses_the_build()
    {
        let row = Rows::TASKS
            .iter()
            .find(|t| t.name == intake_gh_closeout::NAME)
            .unwrap();
        let keys = row.keys.concat();
        let s = pins(&keys, &[(intake_gh_closeout::CADENCE_KEY, "4242")]);
        assert_eq!((row.cadence_ms)(&s), 4_242_000);
        let mut lacking = pins(&keys, &[]);
        lacking.0.remove(intake_gh_closeout::CADENCE_KEY);
        assert!(std::panic::catch_unwind(|| (row.build)(&lacking)).is_err());
    }
}
