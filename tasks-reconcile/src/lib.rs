//! The reconcile task group: `asks.verify`, `incident.alarms`, `incident.settle`,
//! `mail.reconcile` and the content and section reconcilers. Each module runs on
//! `task_kernel::kit` and holds its own row, classes and host needs.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

include!(concat!(env!("OUT_DIR"), "/task_modules.rs"));

/// What the reconcile tasks ask of the host's effects.
pub trait Host: 'static {
    fn run_dir(&self) -> &std::path::Path;
    /// The store's socket.
    fn lc_socket(&self) -> &std::path::Path;
    /// Hands the publisher what an observe was asked with.
    fn watch_track(&self, input: &str);
}

/// The store client every reconcile runner reaches lc-serve through: the host's socket, with the
/// socket client's 5 s deadline.
pub fn lc(e: &impl Host) -> spira_store::lc_call::LcClient {
    spira_store::lc_call::LcClient::socket(e.lc_socket().to_path_buf())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};

    use task_kernel::Settings;

    use super::*;

    pub(crate) struct Pins(BTreeMap<String, String>);

    impl Settings for Pins {
        fn task_config(&self) -> &BTreeMap<String, String> {
            &self.0
        }
        fn run_dir(&self) -> &Path {
            Path::new("run-pin")
        }
        fn repo_map(&self) -> &Path {
            Path::new("map-pin")
        }
        fn wiki(&self) -> &Path {
            Path::new("wiki-pin")
        }
        fn queue_dir(&self) -> &Path {
            Path::new("queue-pin")
        }
        fn observing(&self, _: &str) -> bool {
            false
        }
    }

    pub(crate) struct Nowhere;

    impl Host for Nowhere {
        fn run_dir(&self) -> &Path {
            unreachable!()
        }
        fn lc_socket(&self) -> &Path {
            unreachable!()
        }
        fn watch_track(&self, _: &str) {}
    }

    fn files_of(task: &str, pins: &Pins) -> Vec<PathBuf> {
        let t = crate::rows::ALL
            .iter()
            .find(|t| t.name == task)
            .expect("a task of the crate");
        (t.files)(pins)
    }

    #[test_id(tzd31vx)]
    #[test]
    fn the_files_a_row_watches_come_from_the_pinned_settings() {
        let dir = PathBuf::from("mail-pin");
        let pins = Pins(BTreeMap::from([
            ("SPIRA_MAIL".to_string(), dir.display().to_string()),
            ("SPIRA_RELEASES".to_string(), "releases-pin".to_string()),
        ]));
        assert_eq!(
            files_of("incident.settle", &pins),
            [PathBuf::from("releases-pin")]
        );
        assert_eq!(files_of("mail.answers", &pins), [dir]);
        assert!(files_of("incident.alarms", &pins)[0].starts_with("run-pin"));
        assert!(files_of("lifecycle.section", &pins)
            .iter()
            .all(|f| f.starts_with("run-pin")));
        assert!(files_of("incident.settle", &Pins(BTreeMap::new())).is_empty());
    }

    #[test_id(tnjfm7q)]
    #[test]
    fn the_section_row_is_woken_by_the_lifecycle_the_two_families_and_the_world_state() {
        let row = crate::rows::ALL
            .iter()
            .find(|t| t.name == "lifecycle.section")
            .expect("a task of the crate");
        assert!(matches!(
            row.reads,
            task_kernel::Reads::Looks {
                wakes: ["lifecycle/"],
                ..
            }
        ));
        assert_eq!(row.topics, task_kernel::topics::HEARS_WORLD);
        let files = (row.files)(&Pins(BTreeMap::new()));
        let names: Vec<_> = files
            .iter()
            .filter_map(|f| f.file_name()?.to_str())
            .collect();
        assert_eq!(names, ["cert-pass.jsonl", "round-attribution.jsonl"]);
    }
}

#[cfg(test)]
mod rows {
    use crate::tests::{Nowhere, Pins};
    include!(concat!(env!("OUT_DIR"), "/task_rows.rs"));
}
