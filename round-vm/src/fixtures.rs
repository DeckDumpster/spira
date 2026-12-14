//! Removes the testenv fixture containers an ordinary pass recorded under its home
//! ([`spira_config::pass_fixtures`]), by ID on the daemon each record names.

use crate::host::{confirm_gone, remove_confirmed, Client};
use spira_config::container_backend::Backend;
use spira_config::pass_fixtures as records;
use std::path::{Path, PathBuf};

/// Stands for the ID of a record no client wrote one into.
pub const NO_ID: &str = "(none written)";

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

/// Which rerun records a reap covers, by the pid of the testenv that made each. A live one
/// still owns its container and removes it itself.
pub type Ended = fn(u32) -> bool;

/// The records a reap of the pass under `home` covers: all of the pass's own, and its
/// reruns' whose testenv `ended`.
fn found(home: &Path, ended: Ended) -> std::io::Result<Vec<PathBuf>> {
    let mut found = records::all(home)?;
    let reruns = records::all(&home.join(records::RERUN_HOME))?;
    found.extend(
        reruns
            .into_iter()
            .filter(|r| records::owner(r).is_none_or(ended)),
    );
    Ok(found)
}

/// The containers a [`reap`] would act on, with the ID of each.
pub fn held(home: &Path, ended: Ended) -> Vec<(PathBuf, Option<String>)> {
    found(home, ended)
        .unwrap_or_default()
        .into_iter()
        .map(|r| {
            let id = records::id(&r).ok().flatten();
            (r, id)
        })
        .collect()
}

/// Removes every covered container and drops the records the daemon confirms. A record with no
/// ID names nothing to remove: it is dropped only once no container of its name is held.
pub fn reap(home: &Path, ended: Ended, client: &dyn Fn(&Backend) -> Client) -> Vec<Left> {
    let found = match found(home, ended) {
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
            Ok(id) => records::daemon(&record).and_then(|backend| {
                let client = client(&backend);
                match id {
                    Some(id) => remove_confirmed(&client, id),
                    None => confirm_gone(&client, &records::container(&record))
                        .map_err(|why| format!("no client wrote its ID: {why}")),
                }
                .map_err(|why| client.fault(&why))
            }),
            Err(e) => Err(e.to_string()),
        }
        .and_then(|()| records::remove(&record).map_err(|e| e.to_string()));
        if let Err(why) = removed {
            left.push(Left {
                container: records::container(&record),
                id: id.ok().flatten().unwrap_or_else(|| NO_ID.into()),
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
        reap(home, |_| true, &|backend| {
            Client::scripted(backend, runner.clone())
        })
    }

    fn recorded(tag: &str) -> (testkit::TempDir, PathBuf) {
        let home = testkit::TempDir::new(tag);
        let backend = Backend::parse("docker", ENDPOINT).unwrap();
        let record = records::create(home.path(), "spira-batch-aa", 7, &backend).unwrap();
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
        assert_eq!(records::daemon(&record).unwrap().name(), "docker");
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

    #[test_id(t7cwz2e)]
    #[test]
    fn a_record_with_no_id_is_dropped_only_once_the_daemon_holds_nothing_of_its_name() {
        let home = testkit::TempDir::new("fixture-reap-no-id");
        let record = records::create(home.path(), "n", 7, &Backend::Podman).unwrap();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let log = calls.clone();
        let holding: Runner = Arc::new(move |argv: &[String]| {
            log.lock().unwrap().push(argv.to_vec());
            Ok(reply(0, "someid", ""))
        });
        let left = reap_with(home.path(), holding);
        assert_eq!((left.len(), left[0].id.as_str()), (1, NO_ID), "{left:?}");
        assert!(record.exists());
        let calls = calls.lock().unwrap().clone();
        assert!(
            calls.iter().all(|a| a.contains(&"inspect".to_string())),
            "nothing is removed by name: {calls:?}"
        );

        let none: Runner = Arc::new(|_| Ok(reply(1, "", "Error: no such container n")));
        assert_eq!(reap_with(home.path(), none), []);
        assert!(!record.exists());
    }
}
