//! Removes the testenv fixture containers an ordinary pass recorded under its home
//! ([`spira_config::pass_fixtures`]), by ID on the daemon each record names.

use crate::host::Client;
use spira_config::container_backend::Backend;
use spira_config::pass_fixtures as records;
use std::path::{Path, PathBuf};

/// A container that may still be there; its record stays.
#[derive(Debug, PartialEq)]
pub struct Left {
    pub container: String,
    pub id: String,
    pub why: String,
}

impl Left {
    pub fn line(&self) -> String {
        format!(
            "round-vm: fixture {}: container {} could not be removed: {}",
            self.container, self.id, self.why
        )
    }
}

/// The client for a record's daemon, found on the search path the record was made with.
pub fn client(backend: &Backend, path: &str) -> Client {
    let name = backend.name();
    let program = std::env::split_paths(path)
        .map(|d| d.join(name))
        .find(|p| p.is_file())
        .map_or_else(|| name.to_string(), |p| p.display().to_string());
    Client::at(backend, &program)
}

/// The containers on record under `home`, with the ID of each.
pub fn held(home: &Path) -> Vec<(PathBuf, String)> {
    records::all(home)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|r| records::id(&r).ok().flatten().map(|id| (r, id)))
        .collect()
}

/// Removes every recorded container and drops the records the daemon confirms. Only for a pass
/// whose processes have ended: a record with no ID is one no client got as far as creating.
pub fn reap(home: &Path, client: &dyn Fn(&Backend, &str) -> Client) -> Vec<Left> {
    let found = match records::all(home) {
        Ok(found) => found,
        Err(e) => {
            return vec![Left {
                container: "(unread)".into(),
                id: "(unread)".into(),
                why: format!("{}: {e}", records::dir(home).display()),
            }]
        }
    };
    let mut left = Vec::new();
    for record in found {
        let id = records::id(&record);
        let removed = match &id {
            Ok(None) => Ok(()),
            Ok(Some(id)) => records::daemon(&record)
                .and_then(|(backend, path)| client(&backend, &path).remove_container(id)),
            Err(e) => Err(e.to_string()),
        }
        .and_then(|()| records::remove(&record).map_err(|e| e.to_string()));
        if let Err(why) = removed {
            left.push(Left {
                container: records::container(&record),
                id: id.ok().flatten().unwrap_or_else(|| "(unread)".into()),
                why,
            });
        }
    }
    left
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::{reply, Runner};
    use spira_test_id::test_id;
    use std::sync::{Arc, Mutex};

    const ENDPOINT: &str = "unix:///nonexistent/rootless/docker.sock";

    /// A daemon holding one container of ID `ours`, refusing every removal while `refusing`.
    fn daemon(refusing: bool) -> (Runner, Arc<Mutex<Vec<Vec<String>>>>) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let log = calls.clone();
        let gone = Arc::new(Mutex::new(false));
        let runner: Runner = Arc::new(move |argv: &[String]| {
            log.lock().unwrap().push(argv.to_vec());
            let mut gone = gone.lock().unwrap();
            Ok(match argv[3].as_str() {
                "container" if *gone => reply(1, "", "Error: No such container: ours"),
                "container" => reply(0, "ours", ""),
                _ if refusing => reply(1, "", "Error: the daemon says no"),
                _ => {
                    *gone = true;
                    reply(0, "", "")
                }
            })
        });
        (runner, calls)
    }

    fn reap_with(home: &Path, runner: Runner) -> Vec<Left> {
        reap(home, &|backend, _| {
            Client::scripted(backend, runner.clone())
        })
    }

    fn recorded(tag: &str) -> (testkit::TempDir, PathBuf) {
        let home = testkit::TempDir::new(tag);
        let backend = Backend::parse("docker", ENDPOINT).unwrap();
        let record = records::create(home.path(), "spira-batch-aa", 7, &backend, "").unwrap();
        records::set_id(&record, "ours").unwrap();
        (home, record)
    }

    #[test_id(tgjofta)]
    #[test]
    fn a_refused_removal_keeps_the_record_and_a_confirmed_one_drops_it() {
        let (home, record) = recorded("fixture-reap");
        let (refusing, _) = daemon(true);
        let left = reap_with(home.path(), refusing);
        assert_eq!(left.len(), 1, "{left:?}");
        assert!(
            left[0].line().contains("ours") && left[0].why.contains("says no"),
            "{left:?}"
        );
        assert_eq!(records::id(&record).unwrap().as_deref(), Some("ours"));
        assert_eq!(records::daemon(&record).unwrap().0.name(), "docker");
        assert!(std::fs::read_to_string(&record).unwrap().contains(ENDPOINT));

        let (removing, calls) = daemon(false);
        assert_eq!(reap_with(home.path(), removing), []);
        assert_eq!(records::all(home.path()).unwrap(), Vec::<PathBuf>::new());
        assert!(!records::cid_file(&record).exists());
        let calls = calls.lock().unwrap();
        assert!(
            calls.iter().all(|a| a[..3] == ["docker", "-H", ENDPOINT]),
            "{calls:?}"
        );
        assert!(
            calls
                .iter()
                .any(|a| a[3..] == ["rm", "--force", "--volumes", "ours"]),
            "{calls:?}"
        );
    }

    #[test_id(th30y8r)]
    #[test]
    fn a_daemon_that_cannot_answer_for_the_id_keeps_the_record() {
        let (home, record) = recorded("fixture-reap-silent");
        let silent: Runner = Arc::new(|_| Ok(reply(1, "", "Cannot connect to the daemon")));
        assert_eq!(reap_with(home.path(), silent).len(), 1);
        assert!(record.exists());
    }

    #[test_id(twth87x)]
    #[test]
    fn a_record_no_client_wrote_an_id_into_is_dropped_without_a_call() {
        let home = testkit::TempDir::new("fixture-reap-no-id");
        let record = records::create(home.path(), "n", 7, &Backend::Podman, "").unwrap();
        let none: Runner = Arc::new(|argv: &[String]| panic!("called: {argv:?}"));
        assert_eq!(reap_with(home.path(), none), []);
        assert!(!record.exists());
    }
}
