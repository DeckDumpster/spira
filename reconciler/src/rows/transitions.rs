//! The transition-topics row: a recorded transition whose retained `bead/<id>/state` value is not
//! its message is published again by the store's own publisher, one transition a step. The store
//! stays the record; the row writes nothing to it.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard};

use reconciler_engine::table::{Awaiting, Judgement, Observation, Parts, Stepped};
use serde_json::{json, Value};
use spira_pub::topics::{bead_of_state, bead_state};
use spira_store::lc_call::LcClient;
use spira_store::lc_state::{self, Row};
use store_view::{Projection, RowQuery};

use super::reads_of;

pub const NAME: &str = "transition-topics";
/// The `spira-lc` verb that has the store's publisher say one record's state again.
pub const REPUBLISH_VERB: &str = "republish-state";
/// A commit wakes the row as its own publish is still on the way: it is not lost until this old.
const IN_FLIGHT_SECS: i64 = 2;
/// How long a republished value has to be heard back before the step is judged.
const HEARD_WITHIN_MS: u64 = 5_000;
const LABEL: &str = "republish ";

/// A retained state value, or what a record says it should be.
#[derive(Clone, Debug, PartialEq)]
struct Said {
    state: String,
    at: Option<i64>,
}

impl Said {
    fn of(payload: &[u8]) -> Option<Said> {
        let v: Value = serde_json::from_slice(payload).ok()?;
        Some(Said {
            state: v["state"].as_str()?.to_string(),
            at: v["at"].as_i64(),
        })
    }
}

/// Whether `held` is not the message of the transition `record` is at. A value newer than the
/// record means the views are behind the topic, not that the topic is behind.
fn stale(record: &Said, held: Option<&Said>) -> bool {
    let Some(held) = held else { return true };
    match (record.at, held.at) {
        (Some(at), Some(said)) if said > at => false,
        (Some(at), Some(said)) => said < at || held.state != record.state,
        _ => held.state != record.state,
    }
}

#[derive(Default)]
struct Looked {
    held: BTreeMap<String, Said>,
    stale: BTreeSet<String>,
    stepped: String,
    /// Records seen live, and ended ones still owed their message.
    followed: BTreeSet<String>,
}

fn lock(m: &Mutex<Looked>) -> MutexGuard<'_, Looked> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

fn parse(rows: Vec<Value>) -> Option<Vec<Row>> {
    lc_state::parse_rows(&Value::Array(rows).to_string()).ok()
}

/// Every record a retained value is owed for: each live one, and each ended one that was
/// `followed` here, or whose topic holds a state it can still leave (a dropped bead can be
/// corrected to done). Any other ended record is not looked for: that set is the whole of history.
fn recorded(
    views: &Projection,
    held: &BTreeMap<String, Said>,
    followed: &BTreeSet<String>,
) -> Option<Vec<Row>> {
    let live = parse(
        views
            .rows(&RowQuery {
                live: true,
                ..RowQuery::default()
            })?
            .ok()?
            .value,
    )?;
    let known: BTreeSet<&str> = live.iter().map(|r| r.bead_id.as_str()).collect();
    let movable = |state: &str| !lc_state::is_terminal(state) || state == "DROPPED";
    let ended: BTreeSet<&String> = held
        .iter()
        .filter(|(_, said)| movable(&said.state))
        .map(|(id, _)| id)
        .chain(followed)
        .filter(|id| !known.contains(id.as_str()))
        .collect();
    let mut rows = live;
    if !ended.is_empty() {
        rows.extend(parse(
            views
                .ids_answer(&ended.into_iter().cloned().collect::<Vec<_>>())
                .ok()?
                .value,
        )?);
    }
    Some(rows)
}

/// The row over the projection's records and `retained`, the broker's retained values by topic.
pub fn transition_row(
    projection: impl Fn() -> Option<Arc<Projection>> + Send + 'static,
    retained: impl Fn() -> Result<BTreeMap<String, Vec<u8>>, String> + Send + 'static,
    store: LcClient,
    now_secs: impl Fn() -> i64 + Send + 'static,
) -> Parts {
    let looked: Arc<Mutex<Looked>> = Arc::default();
    let (wanting, seeing, gapping, stepping, judging) = (
        looked.clone(),
        looked.clone(),
        looked.clone(),
        looked.clone(),
        looked,
    );
    Parts::named(NAME)
        .desired(move || {
            let held: BTreeMap<String, Said> = retained()
                .inspect_err(|e| eprintln!("{NAME}: the retained values cannot be read: {e}"))
                .ok()?
                .iter()
                .filter_map(|(topic, payload)| {
                    Some((bead_of_state(topic)?.to_string(), Said::of(payload)?))
                })
                .collect();
            let youngest = now_secs() - IN_FLIGHT_SECS;
            let mut want = serde_json::Map::new();
            let followed = lock(&wanting).followed.clone();
            let mut follow = BTreeSet::new();
            for row in recorded(&*projection()?, &held, &followed)? {
                let record = Said {
                    state: row.state.clone(),
                    at: row.since,
                };
                if !lc_state::is_terminal(&row.state) || stale(&record, held.get(&row.bead_id)) {
                    follow.insert(row.bead_id.clone());
                }
                // Filing moves nothing and publishes nothing, so a record at its first version owes no message.
                let filed_only =
                    row.version.as_deref() == Some("0") && !held.contains_key(&row.bead_id);
                if !filed_only && row.since.is_none_or(|since| since <= youngest) {
                    want.insert(row.bead_id, json!({ "state": row.state, "at": row.since }));
                }
            }
            let mut l = lock(&wanting);
            (l.held, l.followed) = (held, follow);
            drop(l);
            Some(Value::Object(want))
        })
        .observe(move || {
            let held = &lock(&seeing).held;
            Observation::Known(Value::Object(
                held.iter()
                    .map(|(id, s)| (id.clone(), json!({ "state": s.state, "at": s.at })))
                    .collect(),
            ))
        })
        .gap(move |desired, observed| {
            let said = |v: &Value| {
                Some(Said {
                    state: v["state"].as_str()?.to_string(),
                    at: v["at"].as_i64(),
                })
            };
            let stale: BTreeSet<String> = desired
                .as_object()
                .into_iter()
                .flatten()
                .filter(|(id, want)| {
                    said(want).is_some_and(|want| {
                        stale(&want, observed.get(id.as_str()).and_then(said).as_ref())
                    })
                })
                .map(|(id, _)| id.clone())
                .collect();
            let n = stale.len() as f64;
            lock(&gapping).stale = stale;
            n
        })
        .step(NAME, move |gap| {
            let mut l = lock(&stepping);
            // In turn, so one that will not publish does not hold back the rest.
            let after = (
                std::ops::Bound::Excluded(l.stepped.clone()),
                std::ops::Bound::Unbounded,
            );
            let id = l
                .stale
                .range(after)
                .next()
                .or_else(|| l.stale.first())
                .cloned()
                .unwrap_or_default();
            l.stepped.clone_from(&id);
            drop(l);
            if let Err(e) = store.answer(&[REPUBLISH_VERB, &id]) {
                eprintln!("{NAME}: {} was not republished: {e}", bead_state(&id));
            }
            Stepped {
                label: format!("{LABEL}{id}"),
                expected_gap: gap - 1.0,
                horizon_ms: HEARD_WITHIN_MS,
            }
        })
        .judge(
            move |awaiting: &Awaiting, _| match awaiting.step.strip_prefix(LABEL) {
                Some(id) if !lock(&judging).stale.contains(id) => Judgement::Effective,
                _ => Judgement::Ineffectual,
            },
        )
        .reads(reads_of(NAME))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(state: &str, at: Option<i64>) -> Said {
        Said {
            state: state.into(),
            at,
        }
    }

    #[test_id(tyni6b4)]
    #[test]
    fn a_value_is_stale_when_it_is_absent_older_or_of_another_state_and_never_when_newer() {
        let record = said("SUBMITTED", Some(10));
        assert!(stale(&record, None));
        assert!(stale(&record, Some(&said("WORKING", Some(5)))));
        assert!(
            stale(&record, Some(&said("SUBMITTED", Some(5)))),
            "an earlier entry into the same state"
        );
        assert!(
            stale(&record, Some(&said("WORKING", Some(10)))),
            "two transitions in one second"
        );
        assert!(!stale(&record, Some(&said("SUBMITTED", Some(10)))));
        assert!(
            !stale(&record, Some(&said("CERTIFIED", Some(11)))),
            "the views are behind the topic"
        );
        assert!(
            !stale(&said("SUBMITTED", None), Some(&said("SUBMITTED", Some(5)))),
            "an undated record is matched on its state"
        );
    }
}
