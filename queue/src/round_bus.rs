//! The retained `round/<repo>/<batch>` topic: each open round's current event, kept under
//! `run/rounds/<batch>.event` so any process that connects can republish it. A round's ending
//! is published and then cleared from the broker, so only open rounds stay retained there. The
//! running pass's progress stands beside the event ([`spira_pub::round`]).

use serde_json::{json, Value};
use spira_pub::round::{self, kept, kept_path, Kept};
use spira_pub::{topics, Class, Ended, PubError, Publisher};
use std::cell::OnceCell;
use std::fs;
use std::path::Path;

/// The event kinds after which a round is no longer open.
const ENDING: [&str; 3] = ["land", "abandon", "discard"];

type Make = Box<dyn Fn() -> Result<Publisher, PubError>>;

pub fn payload(kind: &str, by: &str, at: u64, fields: &[(&str, String)]) -> Value {
    let fields: serde_json::Map<String, Value> = fields
        .iter()
        .map(|(k, v)| (k.to_string(), Value::from(v.clone())))
        .collect();
    json!({"kind": kind, "by": by, "at": at, "fields": fields})
}

/// Forgets the kept rounds that ended with no event of their own: those their repo's listing
/// no longer holds, and returns them. A listing that cannot be read forgets nothing.
fn forget_ended(run: &Path, open: &dyn Fn(&str) -> Result<Vec<String>, String>) -> Vec<Kept> {
    let mut listed: std::collections::BTreeMap<String, Option<Vec<String>>> = Default::default();
    let mut forgotten = kept(run);
    forgotten.retain(|k| {
        let ids = listed
            .entry(k.repo.clone())
            .or_insert_with(|| open(&k.repo).ok());
        ids.as_ref().is_some_and(|ids| !ids.contains(&k.batch))
    });
    for k in &forgotten {
        let _ = fs::remove_file(kept_path(run, &k.batch));
        round::forget_progress(run, &k.batch);
    }
    forgotten
}

/// The retained round values, as the broker holds them.
/// What the queue's publisher says of the families it retains.
pub fn declare(publisher: &Publisher) {
    publisher.ended_values(Ended::Clears, &[round::FILTER, topics::WATCH_ROWS]);
}

type Retained = Box<dyn Fn() -> Result<spira_pub::Values, String>>;

/// The process's one publisher, named `queue`, made at its first round event, and its reader of
/// what stands retained.
pub struct RoundBus {
    make: Option<Make>,
    publisher: OnceCell<Option<Publisher>>,
    retained: Retained,
}

impl RoundBus {
    /// On the broker the configuration names.
    pub fn configured() -> RoundBus {
        RoundBus::with(|| Publisher::new("queue"))
            .reading(round::mirror("queue-rounds", spira_config::process::cfg))
    }

    /// On the publisher `make` builds.
    pub fn with(make: impl Fn() -> Result<Publisher, PubError> + 'static) -> RoundBus {
        RoundBus {
            make: Some(Box::new(make)),
            ..RoundBus::off()
        }
    }

    /// Publishes nothing and holds nothing.
    pub fn off() -> RoundBus {
        RoundBus {
            make: None,
            publisher: OnceCell::new(),
            retained: Box::new(|| Ok(Default::default())),
        }
    }

    /// Reading what stands retained from `retained`.
    pub fn reading(
        mut self,
        retained: impl Fn() -> Result<spira_pub::Values, String> + 'static,
    ) -> RoundBus {
        self.retained = Box::new(retained);
        self
    }

    /// Each open round's running pass.
    pub fn passes(&self) -> Result<Vec<round::Pass>, String> {
        (self.retained)().map(|values| round::passes(&values))
    }

    fn publisher(&self, run: &Path) -> Option<&Publisher> {
        let make = self.make.as_ref()?;
        self.publisher
            .get_or_init(|| {
                let publisher = make()
                    .map_err(|e| eprintln!("queue: no round is published: {e}"))
                    .ok()?;
                declare(&publisher);
                let run = run.to_path_buf();
                publisher.on_connect(move |again| {
                    for k in kept(&run) {
                        if let Err(e) = again.publish(
                            Class::State,
                            &k.topic(),
                            &round::value(&run, &k.batch, &k.event),
                        ) {
                            eprintln!("queue: round {} was not republished: {e}", k.batch);
                        }
                    }
                });
                Some(publisher)
            })
            .as_ref()
    }

    /// `repo`'s scoped stop on `stop/<repo>`, as its file now stands. A failed publish is logged
    /// by the publisher and changes nothing here.
    pub fn stop(&self, run: &Path, repo: &str) {
        if let Some(p) = self.publisher(run) {
            let (topic, value) = spira_pub::standing::repo_stop_now(run, repo);
            let _ = match value {
                Some(v) => p.publish(Class::State, &topic, &v),
                None => p.clear(&topic),
            };
        }
    }

    /// `value` retained on `topic`, or with none the topic cleared; `Ok` once the broker has it.
    pub fn retain(
        &self,
        run: &Path,
        topic: &str,
        value: Option<&serde_json::Value>,
    ) -> Result<(), String> {
        let publisher = self.publisher(run).ok_or("no broker to publish on")?;
        spira_pub::report::retain_on(publisher, topic, value).map_err(|e| e.to_string())
    }

    /// Waits until the broker has taken everything announced.
    #[cfg(all(test, feature = "integration"))]
    pub(crate) fn flush(&self, deadline: std::time::Duration) -> Result<(), PubError> {
        self.publisher
            .get()
            .and_then(Option::as_ref)
            .expect("a round was published")
            .flush(deadline)
    }

    /// For a round that ended with no event of its own: publishes its ending, when this host
    /// still keeps an event for it as open.
    pub fn close(
        &self,
        run: &Path,
        repo: &str,
        batch: &str,
        kind: &str,
        event: Value,
        open: &dyn Fn(&str) -> Result<Vec<String>, String>,
    ) {
        if kept_path(run, batch).exists() {
            self.announce(run, repo, batch, kind, event, open);
        }
    }

    /// Publishes `event` as round `batch`'s current one. `open` lists a repo's open rounds. A
    /// failed publish is logged by the publisher and changes nothing here.
    pub fn announce(
        &self,
        run: &Path,
        repo: &str,
        batch: &str,
        kind: &str,
        event: Value,
        open: &dyn Fn(&str) -> Result<Vec<String>, String>,
    ) {
        let _held =
            round::lock(run).map_err(|e| eprintln!("queue: round {batch} is said unlocked: {e}"));
        // Gone before the connect, so the republish never repeats this round's previous event.
        let _ = fs::remove_file(kept_path(run, batch));
        let forgotten = forget_ended(run, open);
        let now = Kept {
            repo: repo.into(),
            batch: batch.into(),
            event,
        };
        let ended = ENDING.contains(&kind);
        if ended {
            round::forget_progress(run, batch);
        }
        if let Some(p) = self.publisher(run) {
            for gone in &forgotten {
                let _ = p.clear(&gone.topic());
            }
            let _ = p.publish(
                Class::State,
                &now.topic(),
                &round::value(run, batch, &now.event),
            );
            if ended {
                let _ = p.clear(&now.topic());
            }
            // Taken by the broker before the lock goes, so the runner's next say lands after it.
            let _ = p.flush(round::FLUSH);
        }
        if !ended {
            if let Err(e) = round::keep(run, &now) {
                eprintln!(
                    "queue: round {}'s event was not kept, so no reconnect republishes it: {e}",
                    now.batch
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tbfuou6)]
    #[test]
    fn a_round_event_is_its_kind_actor_instant_and_fields() {
        let fields = [
            ("red", "test-a.sh,test-b.sh".to_string()),
            ("reason", "it broke here".to_string()),
        ];
        assert_eq!(
            payload("red", "batcher", 1000, &fields),
            json!({"kind": "red", "by": "batcher", "at": 1000, "fields": {"red": "test-a.sh,test-b.sh", "reason": "it broke here"}})
        );
    }

    #[test_id(tvt693k)]
    #[test]
    fn a_kept_round_is_forgotten_only_when_its_repos_listing_answers_without_it() {
        let dir = testkit::TempDir::new("round-bus");
        for (repo, batch) in [("r", "open-1"), ("r", "gone-2"), ("unread", "u-3")] {
            round::keep(
                &dir,
                &Kept {
                    repo: repo.into(),
                    batch: batch.into(),
                    event: json!({}),
                },
            )
            .unwrap();
        }
        let forgotten = forget_ended(&dir, &|repo| match repo {
            "r" => Ok(vec!["open-1".into()]),
            _ => Err("no store".into()),
        });
        assert_eq!(
            forgotten.into_iter().map(|k| k.batch).collect::<Vec<_>>(),
            ["gone-2"]
        );
        let left: Vec<String> = kept(&dir).into_iter().map(|k| k.batch).collect();
        assert_eq!(left, ["open-1", "u-3"]);
    }

    #[test_id(tdr8it3)]
    #[test]
    fn an_ending_event_keeps_nothing_to_republish() {
        let dir = testkit::TempDir::new("round-bus-end");
        let bus = RoundBus::off();
        let none = |_: &str| Err("unread".to_string());
        bus.announce(&dir, "r", "b1", "open", json!({"kind": "open"}), &none);
        assert_eq!(kept(&dir).len(), 1);
        bus.announce(&dir, "r", "b1", "land", json!({"kind": "land"}), &none);
        assert!(kept(&dir).is_empty());
    }
}

#[cfg(test)]
mod declared {
    use super::*;

    #[test_id(t5l4pmr)]
    #[test]
    fn the_queue_declares_rounds_cleared() {
        let publisher = spira_pub::Publisher::offline("queue").unwrap();
        declare(&publisher);
        assert_eq!(
            publisher.up_record()["ended"],
            serde_json::json!({"round/+/+": "clears", "watch/#": "clears"}),
        );
    }
}
