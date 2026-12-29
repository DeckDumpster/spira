//! BACKUP AGE: a mail to the operator each time a store's last good backup, or its weekly
//! restore drill, newly falls outside its bound, and one when every store is fresh again. The stamps arrive as
//! the answer of `watch.backup_age.observe`, which `worker-host` runs.

use decider::{Ask, Asked, Decider, Decision, Effect, Event, Input, Outcome, Request, Root, Values, Watch};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
pub use watcher_pure::alert::Alert;

pub const NAME: &str = "watch.backup_age";
pub const OBSERVE: &str = "watch.backup_age.observe";
pub const MAIL: &str = "watch.backup_age.mail";
const MAX_AGE_KEY: &str = "SPIRA_LC_BACKUP_MAX_AGE";
const DB_KEY: &str = "SPIRA_LC_BACKUP_DB";
const STORE_KEY: &str = "SPIRA_LC_STORE_PATH";
pub const CADENCE_MS: u64 = 900_000;
const OBSERVE_DEADLINE_MS: u64 = 5_000;
const MAIL_DEADLINE_MS: u64 = 10_000;
pub const MAILBOX: &str = "operator";
pub const FROM: &str = "LC Backup <lc-backup@spira>";
/// The weekly drill is stale past eight days: one weekly slot plus a day.
pub const DRILL_STALE_S: u64 = 8 * 24 * 3600;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub max_age_s: u64,
}

/// One store's last good upload, from its `lc-backup.<db>.ok` stamp.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Db {
    Ok { age: u64 },
    Stale { age: u64 },
    Never,
    Unreadable,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Snapshot {
    Dbs(Vec<(String, Db)>),
    NoDestination,
    NoDatabase,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Carry {
    #[default]
    Ok,
    /// Journaled by an earlier release, which named no store.
    Red,
    /// The stores already mailed about.
    Late(BTreeSet<String>),
}

/// Every store not measured and `Ok`; an unconfigured box counts as one.
fn late(snap: &Snapshot) -> BTreeSet<String> {
    match snap {
        Snapshot::Dbs(dbs) => dbs
            .iter()
            .filter(|(_, d)| !matches!(d, Db::Ok { .. }))
            .map(|(name, _)| name.clone())
            .collect(),
        Snapshot::NoDestination | Snapshot::NoDatabase => [measured(snap)].into(),
    }
}

/// The stores' measures joined by `;`; one unreadable stamp makes the whole measure `unreadable`.
pub fn measured(snap: &Snapshot) -> String {
    match snap {
        Snapshot::NoDestination => "no-destination".into(),
        Snapshot::NoDatabase => "no-database".into(),
        Snapshot::Dbs(dbs) if dbs.iter().any(|(_, d)| *d == Db::Unreadable) => "unreadable".into(),
        Snapshot::Dbs(dbs) => dbs
            .iter()
            .map(|(name, d)| match d {
                Db::Ok { age } => format!("{name}: ok {age}"),
                Db::Stale { age } => format!("{name}: stale {age}"),
                Db::Never => format!("{name}: never"),
                Db::Unreadable => format!("{name}: unreadable"),
            })
            .collect::<Vec<_>>()
            .join(";"),
    }
}

/// The first moment a fresh stamp turns stale: a second past its limit, the bound a stamp is
/// judged strictly past.
pub fn due(snap: &Snapshot, now_ms: u64, max_age_s: u64) -> Option<u64> {
    let Snapshot::Dbs(dbs) = snap else {
        return None;
    };
    dbs.iter()
        .filter_map(|(name, d)| match d {
            Db::Ok { age } => {
                let limit = if name.starts_with("drill:") {
                    DRILL_STALE_S
                } else {
                    max_age_s
                };
                Some(now_ms + limit.saturating_sub(*age) * 1000 + 1000)
            }
            _ => None,
        })
        .min()
}

/// The carry after `snap`, and a mail when a store newly falls outside its bound or all return.
pub fn judge(carry: &Carry, snap: &Snapshot, now_ms: u64, max_age_s: u64) -> (Carry, Option<Request>) {
    let late = late(snap);
    let newly = match carry {
        Carry::Ok => !late.is_empty(),
        Carry::Red => false,
        Carry::Late(told) => !late.is_subset(told),
    };
    let drills_only = late.iter().all(|n| n.starts_with("drill:"));
    let state = if late.is_empty() { Carry::Ok } else { Carry::Late(late) };
    let out = measured(snap);
    let line = if state == Carry::Ok && *carry != Carry::Ok {
        format!("CLEAR: every store has a fresh backup again ({out})")
    } else if !newly {
        return (state, None);
    } else if drills_only {
        format!("RED: a store's restore drill has not passed within {DRILL_STALE_S}s ({out}) — its backups are unproven to restore")
    } else {
        format!("RED: a store has no good backup within {max_age_s}s ({out}) — losing its disk now loses its data and history")
    };
    let alert = Alert::of(MAILBOX, FROM, "lc-backup", "alert", &line);
    let mail = Request {
        name: MAIL.into(),
        key: format!("{NAME}:{now_ms}"),
        input: serde_json::to_string(&alert).unwrap_or_default(),
        deadline_ms: MAIL_DEADLINE_MS,
    };
    (state, Some(mail))
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Decide;

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    const WATCHES: &'static [Watch] = &[
        Watch::TreeTo(Root::Run, 0),
        Watch::EachWord {
            key: DB_KEY,
            root: Root::Run,
            under: "lc-backup",
        },
        Watch::IfSet {
            key: STORE_KEY,
            root: Root::Run,
            path: "lc-backup/control",
        },
    ];

    fn min_gap_ms(_: &Config) -> u64 {
        CADENCE_MS
    }

    fn configure(values: &Values) -> Result<Config, String> {
        let raw = values.get(MAX_AGE_KEY)?;
        let max_age_s = raw
            .trim()
            .parse()
            .map_err(|_| format!("{MAX_AGE_KEY} must be a number of seconds, got {raw:?}"))?;
        Ok(Config { max_age_s })
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let carried = input.carried.clone();
        let (carry, effects, next_wake_ms) = match input.event {
            Event::Woke => (
                carried,
                vec![Effect::Probe(Request {
                    name: OBSERVE.into(),
                    key: OBSERVE.into(),
                    input: String::new(),
                    deadline_ms: OBSERVE_DEADLINE_MS,
                })],
                None,
            ),
            Event::Answered {
                asked: Asked { name, .. },
                outcome,
            } if name == OBSERVE => {
                let snap = match outcome {
                    Outcome::Succeeded(body) => serde_json::from_str::<Snapshot>(body).ok(),
                    _ => None,
                };
                match snap {
                    Some(snap) => {
                        let (carry, mail) = judge(&carried, &snap, input.now_ms, input.config.max_age_s);
                        let wake = due(&snap, input.now_ms, input.config.max_age_s);
                        (carry, mail.map(Effect::Request).into_iter().collect(), wake)
                    }
                    None => (carried, vec![], None),
                }
            }
            Event::Answered { .. } | Event::Heard { .. } => (carried, vec![], None),
        };
        Decision {
            effects,
            carry,
            next_wake_ms,
        }
    }
}

#[cfg(test)]
mod tests;
