//! The retained `ref/<repo>/<refname>` topic: where a ref of a registered repository stands, said
//! by the component that moved it and cleared by the one that deletes it. `<refname>` is the full one (`refs/heads/local/main`), so a
//! branch and a remote-tracking ref of one name are two topics.

use std::sync::{Arc, OnceLock};

use serde_json::{json, Value};

use crate::{segment, Class, PubError, Publisher};

/// The topic of `refname` in `repo`. A level a broker would read as a wildcard has it replaced.
pub fn topic(repo: &str, refname: &str) -> String {
    format!("ref/{}/{}", segment(repo), refname.replace(['+', '#'], "-"))
}

/// `old` is null for a ref that did not exist, or whose commit the mover could not read.
pub fn payload(repo: &str, refname: &str, old: Option<&str>, new: &str) -> Value {
    json!({"repo": repo, "ref": refname, "old": old, "new": new})
}

type Make = Arc<dyn Fn() -> Result<Publisher, PubError> + Send + Sync>;

/// One process's ref publisher, made at its first move or delete. A publish or clear that fails is
/// logged by the publisher and changes nothing about the act.
#[derive(Default)]
pub struct RefBus {
    make: Option<Make>,
    publisher: OnceLock<Option<Publisher>>,
}

impl RefBus {
    /// On the broker the configuration names, as the publisher `name`.
    pub fn configured(name: &'static str) -> RefBus {
        RefBus::with(move || Publisher::new(name))
    }

    /// On the publisher `make` builds.
    pub fn with(make: impl Fn() -> Result<Publisher, PubError> + Send + Sync + 'static) -> RefBus {
        RefBus {
            make: Some(Arc::new(make)),
            publisher: OnceLock::new(),
        }
    }

    /// On the throwaway broker at `socket`, its connect waited for, not timed: a test's.
    #[cfg(feature = "integration")]
    pub fn on_socket(socket: &std::path::Path, name: &'static str) -> RefBus {
        let socket = socket.to_path_buf();
        RefBus::with(move || {
            let mut options = crate::Options::new(
                &socket,
                Arc::new(ports::VirtualClock::new(0)),
                Box::new(ports::SeededRng::new(1)),
            );
            options.connect_deadline = std::time::Duration::from_secs(3600); // clock-safe: caps the wait for the broker's connack
            Publisher::with(name, options)
        })
    }

    /// Publishes nothing.
    pub fn off() -> RefBus {
        RefBus::default()
    }

    /// `act`, which may move `refname` (a fetch, a push, a rebase): `tip` reads it either side and a
    /// moved one is said, whatever `act` answered.
    pub fn around<T>(
        &self,
        repo: &str,
        refname: &str,
        tip: impl Fn() -> Option<String>,
        act: impl FnOnce() -> T,
    ) -> T {
        if self.make.is_none() {
            return act();
        }
        let old = tip();
        let out = act();
        if let Some(new) = tip() {
            self.moved(repo, refname, old.as_deref(), &new);
        }
        out
    }

    /// `act`, a fetch or push that may move the remote-tracking ref of `tracking` (`<remote>/<branch>`) of `repo`, whose git directory is `dir`.
    pub fn fetching<T>(
        &self,
        repo: &str,
        dir: &std::path::Path,
        tracking: &str,
        act: impl FnOnce() -> T,
    ) -> T {
        let refname = format!("refs/remotes/{tracking}");
        self.around(
            repo,
            &refname,
            || spira_config::git_refs::sha_of(dir, &refname),
            act,
        )
    }

    /// Says `refname` of `repo` stands at `new`. A move to where it already stood says nothing.
    pub fn moved(&self, repo: &str, refname: &str, old: Option<&str>, new: &str) {
        if old == Some(new) || new.is_empty() {
            return;
        }
        if let Some(p) = self.publisher() {
            let _ = p.publish(
                Class::State,
                &topic(repo, refname),
                &payload(repo, refname, old, new),
            );
        }
    }

    /// `delete`, which answers whether it removed `refname` of `repo`: a removed ref's retained
    /// value is cleared.
    pub fn deleting(&self, repo: &str, refname: &str, delete: impl FnOnce() -> bool) -> bool {
        let gone = delete();
        if gone {
            if let Some(p) = self.publisher() {
                let _ = p.clear(&topic(repo, refname));
            }
        }
        gone
    }

    fn publisher(&self) -> Option<&Publisher> {
        let make = self.make.as_ref()?;
        self.publisher
            .get_or_init(|| {
                make()
                    .map_err(|e| eprintln!("no ref topic is published or cleared: {e}"))
                    .ok()
            })
            .as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tcazsmf)]
    #[test]
    fn a_ref_topic_keeps_the_refnames_levels_and_never_reads_as_a_filter() {
        assert_eq!(
            topic("a/b", "refs/heads/local/main"),
            "ref/a-b/refs/heads/local/main"
        );
        assert_eq!(topic("r", "refs/heads/x+y#z"), "ref/r/refs/heads/x-y-z");
    }
}
