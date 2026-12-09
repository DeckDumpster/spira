//! The reconcile task group: `asks.verify`, `incident.alarms`, `incident.settle`,
//! `mail.reconcile` and the content, heimdall and section reconcilers. Each module runs on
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

    struct Pins(BTreeMap<String, String>);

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

    #[test_id(tzd31vx)]
    #[test]
    fn the_files_a_row_watches_come_from_the_pinned_settings() {
        let dir = PathBuf::from("mail-pin");
        let pins = Pins(BTreeMap::from([
            ("SPIRA_MAIL".to_string(), dir.display().to_string()),
            ("SPIRA_RELEASES".to_string(), "releases-pin".to_string()),
        ]));
        assert_eq!(
            reconcile_heimdall::files(&pins),
            [PathBuf::from("run-pin/dwarf")]
        );
        assert_eq!(
            incident_settle::files(&pins),
            [PathBuf::from("releases-pin")]
        );
        assert_eq!(mail_reconcile::files(&pins), [dir]);
        assert!(incident_alarms::files(&pins)[0].starts_with("run-pin"));
        assert!(reconcile_section::files(&pins)
            .iter()
            .all(|f| f.starts_with("run-pin")));
        assert!(incident_settle::files(&Pins(BTreeMap::new())).is_empty());
    }
}
