//! Each waiting item as a fact the alert rules judge: when its wait on an edge began, whether an
//! unlanded prerequisite of it is moving, and how many items and open rounds each repository has. A round
//! closing and another item landing move a wait, so their times are recorded as they commit. An
//! item whose gate gave way to a host round carries that round until the gate starts again.

use std::collections::{BTreeMap, BTreeSet};
use std::time::SystemTime;

use lifecycle::ask::AskState;
use lifecycle::bead::BeadState;
use serde::{Deserialize, Serialize};
use spira_otel::metrics::Series;
use state_store::{Backend, Object, Request, Result, Txn};

use super::records::LifecycleRecord;
use super::store::{batch_key, sub_request, Store};
use crate::keys;

pub const SINCE: &str = "spira_lifecycle_wait_since";
pub const PREREQUISITE: &str = "spira_lifecycle_prerequisite_live";
pub const WAITS: &str = "spira_lifecycle_waits";
pub const ROUNDS_OPEN: &str = "spira_lifecycle_rounds_open";
pub const GAVE_WAY: &str = "spira_lifecycle_gave_way";

const TO_CERTIFIED: &str = "SUBMITTED→CERTIFIED";
const TO_DELIVERY: &str = "CERTIFIED→IN_DELIVERY";
const TO_LANDED: &str = "SUBMITTED→LANDED";
const ANSWERED: &str = "ASK→ANSWERED";

/// When a repository last landed an item and last closed a round.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Moved {
    pub landed: i64,
    pub round_closed: i64,
}

/// The wait labels told on the last pass: (repo, edge, item, round).
pub type Told = BTreeSet<(String, &'static str, String, String)>;

/// An item whose gate has not started since it gave way.
#[derive(Debug, PartialEq, Eq)]
pub struct Gave {
    pub round: String,
    /// The times it gave way while a round still holds the host, 0 once none does.
    pub excusing: u32,
}

#[derive(Debug, Default, PartialEq)]
pub struct Waits {
    /// (repo, edge, item) to when the wait began, epoch seconds.
    pub since: BTreeMap<(String, &'static str, String), i64>,
    /// (repo, item, prerequisite) to whether the prerequisite is being worked.
    pub prerequisites: BTreeMap<(String, String, String), bool>,
    /// Each repository's rounds not yet ended.
    pub rounds: BTreeMap<String, usize>,
    /// (repo, item) to the gate it gave up.
    pub gave_way: BTreeMap<(String, String), Gave>,
}

fn live(r: &LifecycleRecord) -> bool {
    matches!(
        r.row.state,
        BeadState::Working | BeadState::Submitted | BeadState::Certified | BeadState::InDelivery
    ) && r.row.holds.is_empty()
}

impl<B: Backend> Store<B> {
    pub fn wait_moves(&self, repo: &str) -> Result<Moved> {
        let Some(item) = self.contract().get(&keys::wait_moved(repo))? else {
            return Ok(Moved::default());
        };
        Ok(serde_json::from_value(item.value.data).unwrap_or_default())
    }

    /// Records that `repo`'s waits moved at `at`.
    pub(super) fn record_move(
        &self,
        repo: &str,
        at: i64,
        landed: bool,
        req: &Request,
    ) -> Result<()> {
        let mut moved = self.wait_moves(repo)?;
        if landed {
            moved.landed = at;
        } else {
            moved.round_closed = at;
        }
        let value = serde_json::to_value(moved).unwrap_or_default();
        let t = Txn::new().put(&keys::wait_moved(repo), Object::new(value));
        let part = if landed { "landed" } else { "round-closed" };
        self.contract().txn(
            &t,
            &sub_request(req, &format!("{part}-{repo}"), serde_json::Value::Null),
        )?;
        Ok(())
    }

    /// Every wait standing now; `pr` names the repositories that land by pull request, and
    /// `host_held` says whether a host round holds back a repository's gates.
    pub fn waits(&self, pr: &BTreeSet<String>, host_held: &dyn Fn(&str) -> bool) -> Result<Waits> {
        let rev = self.contract().head()?;
        let states = [BeadState::Submitted, BeadState::Certified];
        let rows = self.records_page(rev, Some(&states), None, None, None, |r| {
            r.row.holds.is_empty()
        })?;
        let mut out = Waits::default();
        let mut moves: BTreeMap<String, Moved> = BTreeMap::new();
        for read in rows {
            let r = read.value;
            let (id, Some(repo)) = (r.row.bead_id.clone(), r.repo.clone()) else {
                continue;
            };
            let moved = match moves.get(&repo) {
                Some(m) => *m,
                None => *moves.entry(repo.clone()).or_insert(self.wait_moves(&repo)?),
            };
            let entered = r.row.since.max(r.row.unheld_at).unwrap_or(0);
            let (edge, start) = if pr.contains(&repo) {
                let submitted = r.row.waiting_since.or(r.row.since).max(r.row.unheld_at);
                (TO_LANDED, submitted.unwrap_or(0).max(moved.landed))
            } else if r.row.state == BeadState::Submitted {
                (TO_CERTIFIED, entered)
            } else {
                (TO_DELIVERY, entered.max(moved.round_closed))
            };
            if r.row.state == BeadState::Submitted {
                let gave = self
                    .gave_way(&id)?
                    .filter(|g| g.waiting && r.row.tip.as_deref() == Some(g.tip.as_str()));
                if let Some(g) = gave {
                    let excusing = if host_held(&repo) { g.times } else { 0 };
                    let gave = Gave {
                        round: g.round,
                        excusing,
                    };
                    out.gave_way.insert((repo.clone(), id.clone()), gave);
                }
            }
            // A row with no time of entry can only page sooner.
            out.since
                .insert((repo.clone(), edge, id.clone()), start.max(1));
            let mut prerequisites: BTreeSet<String> = self
                .readiness(&id)?
                .map(|read| read.value.blocked_by.into_iter().collect())
                .unwrap_or_default();
            prerequisites.extend(r.claim.iter().flat_map(|c| c.blocks.iter().cloned()));
            for dep in prerequisites {
                let Some(found) = self.record(&dep)? else {
                    continue;
                };
                if !found.value.row.state.is_terminal() {
                    out.prerequisites
                        .insert((repo.clone(), id.clone(), dep), live(&found.value));
                }
            }
        }
        for ask in self.asks_in(AskState::Open)? {
            let Some(id) = ask.row.work_bead else {
                continue;
            };
            if let Some(repo) = self.record(&id)?.and_then(|r| r.value.repo) {
                let start = out
                    .since
                    .entry((repo, ANSWERED, id))
                    .or_insert(ask.opened_at);
                *start = (*start).min(ask.opened_at).max(1);
            }
        }
        for (key, _) in self.open_batches()? {
            if let Some((repo, _)) = batch_key(&key) {
                *out.rounds.entry(repo.to_string()).or_default() += 1;
            }
        }
        Ok(out)
    }
}

/// The series of one pass: each wait, 0 once for each told last pass and gone now, each gate
/// given up, each prerequisite, and every repository's counts of waiting items and open rounds.
pub fn series(waits: &Waits, repos: &[String], told: &mut Told, at: SystemTime) -> Vec<Series> {
    let labels = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    };
    let one = |name: &str, value: f64, pairs: &[(&str, &str)]| Series {
        name: name.into(),
        value,
        labels: labels(pairs),
        at,
    };
    let wait = |key: &(String, &'static str, String, String), value: i64| {
        let (repo, edge, item, round) = key;
        let mut pairs = vec![("repo", repo.as_str()), ("edge", edge), ("item", item)];
        if !round.is_empty() {
            pairs.push(("round", round));
        }
        one(SINCE, value as f64, &pairs)
    };
    let now: BTreeMap<_, i64> = waits
        .since
        .iter()
        .map(|((repo, edge, item), since)| {
            let round = waits
                .gave_way
                .get(&(repo.clone(), item.clone()))
                .filter(|_| *edge != ANSWERED)
                .map_or_else(String::new, |g| g.round.clone());
            ((repo.clone(), *edge, item.clone(), round), *since)
        })
        .collect();
    let mut out: Vec<Series> = now.iter().map(|(k, v)| wait(k, *v)).collect();
    out.extend(
        told.iter()
            .filter(|k| !now.contains_key(*k))
            .map(|k| wait(k, 0)),
    );
    *told = now.into_keys().collect();
    for ((repo, item), gave) in &waits.gave_way {
        out.push(one(
            GAVE_WAY,
            f64::from(gave.excusing),
            &[("repo", repo), ("item", item)],
        ));
    }
    for ((repo, item, prerequisite), moving) in &waits.prerequisites {
        out.push(one(
            PREREQUISITE,
            f64::from(u8::from(*moving)),
            &[
                ("repo", repo),
                ("item", item),
                ("prerequisite", prerequisite),
            ],
        ));
    }
    let items: BTreeSet<(&String, &String)> = waits
        .since
        .keys()
        .map(|(repo, _, item)| (repo, item))
        .collect();
    let every: BTreeSet<&String> = repos.iter().chain(items.iter().map(|(r, _)| *r)).collect();
    for repo in every {
        let count = items.iter().filter(|(r, _)| *r == repo).count();
        out.push(one(WAITS, count as f64, &[("repo", repo)]));
        let open = waits.rounds.get(repo).copied().unwrap_or(0);
        out.push(one(ROUNDS_OPEN, open as f64, &[("repo", repo)]));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tb5q9we)]
    #[test]
    fn a_wait_that_ended_is_told_zero_once_and_each_repository_its_count() {
        let key = |item: &str| ("alpha".to_string(), TO_CERTIFIED, item.to_string());
        let mut waits = Waits::default();
        waits.since.insert(key("sp-a"), 500);
        waits.rounds.insert("beta".to_string(), 2);
        let repos = ["alpha".to_string(), "beta".to_string()];
        let mut told = Told::new();
        let said = |waits: &Waits, told: &mut Told| -> Vec<(String, String, f64)> {
            series(waits, &repos, told, SystemTime::UNIX_EPOCH)
                .into_iter()
                .map(|s| {
                    let who = s.labels.iter().map(|l| l.1.as_str()).collect::<Vec<_>>();
                    (s.name, who.join(" "), s.value)
                })
                .collect()
        };
        let row = |name: &str, who: &str, v: f64| (name.to_string(), who.to_string(), v);
        let wait = "alpha SUBMITTED→CERTIFIED sp-a";
        assert_eq!(
            said(&waits, &mut told),
            [
                row(SINCE, wait, 500.0),
                row(WAITS, "alpha", 1.0),
                row(ROUNDS_OPEN, "alpha", 0.0),
                row(WAITS, "beta", 0.0),
                row(ROUNDS_OPEN, "beta", 2.0)
            ]
        );
        waits.since.clear();
        let zero = [
            row(SINCE, wait, 0.0),
            row(WAITS, "alpha", 0.0),
            row(ROUNDS_OPEN, "alpha", 0.0),
            row(WAITS, "beta", 0.0),
            row(ROUNDS_OPEN, "beta", 2.0),
        ];
        assert_eq!(said(&waits, &mut told), zero);
        assert_eq!(said(&waits, &mut told), zero[1..]);

        // A gate given up puts its round on the wait, and the unlabelled series is ended.
        waits.since.insert(key("sp-a"), 500);
        said(&waits, &mut told);
        let gave = Gave {
            round: "b-1".to_string(),
            excusing: 1,
        };
        let item = ("alpha".to_string(), "sp-a".to_string());
        waits.gave_way.insert(item, gave);
        assert_eq!(
            said(&waits, &mut told)[..3],
            [
                row(SINCE, &format!("{wait} b-1"), 500.0),
                row(SINCE, wait, 0.0),
                row(GAVE_WAY, "alpha sp-a", 1.0)
            ]
        );
    }
}
