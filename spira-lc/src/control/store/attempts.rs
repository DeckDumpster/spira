//! The attempt machine on the control store. `attempts/<id>` holds an attempt, `allocations/<slot>`
//! the one attempt that holds a slot, and `attempt-open/<id>` is an empty row for each attempt not
//! yet terminal. An attempt's move, its audit and, when it ends, its slot's release commit in one
//! txn; the release happens only if the allocation still names that attempt.

use lifecycle::attempt::{
    self, AttemptEvent, AttemptRefusal, AttemptRow, AttemptState, FenceToken,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use state_store::{Backend, Compare, Error, Item, Object, Request, Result, Txn};

use super::Store;
use crate::control::keys;
use crate::control::records::{decode, encode};

const ATTEMPTS: usize = 16;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AttemptRecord {
    #[serde(flatten)]
    pub row: AttemptRow,
    pub reserved_at: i64,
    #[serde(default)]
    pub settled_at: Option<i64>,
    /// Audit entries written so far: the next one's number.
    #[serde(default)]
    pub audits: u32,
    #[serde(default)]
    pub outputs: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Allocation {
    pub slot: String,
    pub attempt: Option<String>,
    pub releases: u64,
}

/// One line of an attempt's audit: what was asked, what it did, and whether it released the slot.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AttemptAudit {
    pub n: u32,
    pub at: i64,
    pub event: String,
    pub from: String,
    pub to: String,
    pub applied: bool,
    pub refusal: Option<AttemptRefusal>,
    pub fence: Option<FenceToken>,
    pub release: bool,
    /// Who asked: the caller's actor, or the operator a release names.
    #[serde(default)]
    pub actor: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AttemptOutput {
    pub n: u32,
    pub at: i64,
    pub fence: Option<FenceToken>,
    pub text: String,
    /// The output carried a fence older than its slot's current attempt: kept, never delivered.
    pub stale: bool,
}

pub struct NewAttempt<'a> {
    pub rune: &'a str,
    pub worker: &'a str,
    pub slot: &'a str,
    /// The attempt that held the slot and is taken over.
    pub succeeds: Option<&'a str>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Reserved {
    Reserved(Box<AttemptRecord>),
    /// A live attempt holds the slot and was not named as the one being succeeded. One awaiting
    /// its executor's confirmation is freed only by `release-attempt`, never by a successor.
    Occupied {
        by: String,
        awaiting: bool,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum AttemptMove {
    NoAttempt,
    Refused(AttemptRefusal),
    /// `repeat` is set when the attempt was already where the event leaves it: nothing was written.
    Moved {
        record: Box<AttemptRecord>,
        repeat: bool,
    },
}

/// Stale events refused by this process, counted for the metrics thread.
pub static STALE_REFUSED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn request(req: &Request, part: &str, attempt: usize) -> Request {
    Request {
        id: format!("{}/attempt-{part}/{attempt}", req.id),
        ..req.clone()
    }
}

fn put(key: &str, item: Option<&Item>, data: Value) -> (String, Object) {
    let meta = item.map(|i| i.value.metadata.clone()).unwrap_or_default();
    (
        key.to_string(),
        Object {
            metadata: meta,
            data,
        },
    )
}

impl<B: Backend> Store<B> {
    pub fn attempt(&self, id: &str) -> Result<Option<AttemptRecord>> {
        let key = keys::attempt(id);
        self.contract()
            .get(&key)?
            .map(|i| decode(&key, &i.value))
            .transpose()
    }

    pub fn allocation(&self, slot: &str) -> Result<Allocation> {
        let key = keys::allocation(slot);
        Ok(match self.contract().get(&key)? {
            Some(i) => decode(&key, &i.value)?,
            None => Allocation {
                slot: slot.into(),
                ..Allocation::default()
            },
        })
    }

    /// Every audit line of attempt `id`, in order.
    pub fn attempt_audit(&self, id: &str) -> Result<Vec<AttemptAudit>> {
        self.lines(&keys::attempt_audit(id))
    }

    /// Every output kept under attempt `id`, in order.
    pub fn attempt_outputs(&self, id: &str) -> Result<Vec<AttemptOutput>> {
        self.lines(&keys::attempt_output(id))
    }

    fn lines<T: for<'de> Deserialize<'de>>(&self, prefix: &str) -> Result<Vec<T>> {
        let rev = self.contract().head()?;
        let mut out = Vec::new();
        let mut after: Option<String> = None;
        loop {
            let page = self
                .contract()
                .range_at(prefix, after.as_deref(), 200, rev)?;
            let full = page.len() == 200;
            after = page.last().map(|i| i.key.clone());
            for i in &page {
                out.push(decode(&i.key, &i.value)?);
            }
            if !full {
                return Ok(out);
            }
        }
    }

    /// Every attempt not yet terminal, in id order.
    pub fn open_attempts(&self) -> Result<Vec<AttemptRecord>> {
        let rev = self.contract().head()?;
        let mut out = Vec::new();
        let mut after: Option<String> = None;
        loop {
            let page = self
                .contract()
                .range_at(keys::ATTEMPT_OPEN, after.as_deref(), 200, rev)?;
            let full = page.len() == 200;
            after = page.last().map(|i| i.key.clone());
            let owned: Vec<String> = page
                .iter()
                .filter_map(|i| i.key.strip_prefix(keys::ATTEMPT_OPEN))
                .map(keys::attempt)
                .collect();
            let refs: Vec<&str> = owned.iter().map(String::as_str).collect();
            for i in self
                .contract()
                .get_many_at(&refs, rev)?
                .into_iter()
                .flatten()
            {
                out.push(decode(&i.key, &i.value)?);
            }
            if !full {
                return Ok(out);
            }
        }
    }

    /// Reserves an attempt on `new.slot` before its start is sent, with the id the store allocated.
    /// A live holder of the slot refuses unless `new.succeeds` names it, which ends it as
    /// superseded and hands the allocation to the new attempt without releasing it.
    pub fn reserve_attempt(&self, new: &NewAttempt, at: i64, req: &Request) -> Result<Reserved> {
        let (akey, slot_key) = (keys::ATTEMPT_SEQ, keys::allocation(new.slot));
        for attempt in 0..ATTEMPTS {
            let seq = self.contract().get(akey)?;
            let n = seq
                .as_ref()
                .and_then(|i| i.value.data["n"].as_u64())
                .unwrap_or(0)
                + 1;
            let id = format!("at-{n:08}");
            let slot_item = self.contract().get(&slot_key)?;
            let mut alloc: Allocation = match &slot_item {
                Some(i) => decode(&slot_key, &i.value)?,
                None => Allocation {
                    slot: new.slot.into(),
                    ..Allocation::default()
                },
            };
            let mut t = Txn::new()
                .when(Compare::ModRev(akey.into(), seq.map(|i| i.mod_rev)))
                .when(Compare::ModRev(
                    slot_key.clone(),
                    slot_item.as_ref().map(|i| i.mod_rev),
                ))
                .put(akey, Object::new(serde_json::json!({ "n": n })));
            if let Some(held) = alloc.attempt.clone() {
                let hkey = keys::attempt(&held);
                let Some(hitem) = self.contract().get(&hkey)? else {
                    return Err(Error::Backend(format!(
                        "{slot_key} names {held}, which is gone"
                    )));
                };
                let mut old: AttemptRecord = decode(&hkey, &hitem.value)?;
                if old.row.awaiting_since.is_some() {
                    return Ok(Reserved::Occupied {
                        by: held,
                        awaiting: true,
                    });
                }
                if new.succeeds != Some(held.as_str()) {
                    return Ok(Reserved::Occupied {
                        by: held,
                        awaiting: false,
                    });
                }
                let from = old.row.state;
                old.row.state = AttemptState::Superseded;
                old.row.outcome = Some(format!("{id} holds the slot"));
                old.settled_at = Some(at);
                let line = AttemptAudit {
                    n: old.audits,
                    at,
                    event: "Supersede".into(),
                    from: from.as_str().into(),
                    to: old.row.state.as_str().into(),
                    applied: true,
                    refusal: None,
                    fence: old.row.fence,
                    release: false,
                    actor: Some(req.actor.clone()),
                };
                let akey = format!("{}{:08}", keys::attempt_audit(&held), line.n);
                old.audits += 1;
                t = t
                    .when(Compare::ModRev(hkey.clone(), Some(hitem.mod_rev)))
                    .put(&hkey, Object::new(encode(&old)?))
                    .put(&akey, Object::new(encode(&line)?))
                    .delete(&format!("{}{held}", keys::ATTEMPT_OPEN));
            } else if new.succeeds.is_some() {
                return Ok(Reserved::Occupied {
                    by: String::new(),
                    awaiting: false,
                });
            }
            alloc.attempt = Some(id.clone());
            let rec = AttemptRecord {
                row: AttemptRow::reserve(&id, new.rune, new.worker, new.slot),
                reserved_at: at,
                settled_at: None,
                audits: 0,
                outputs: 0,
            };
            let (k, o) = put(&slot_key, slot_item.as_ref(), encode(&alloc)?);
            let t = t
                .put(&k, o)
                .put(&keys::attempt(&id), Object::new(encode(&rec)?))
                .put(
                    &format!("{}{id}", keys::ATTEMPT_OPEN),
                    Object::new(Value::Null),
                );
            if self
                .contract()
                .txn(&t, &request(req, "reserve", attempt))?
                .succeeded
            {
                return Ok(Reserved::Reserved(Box::new(rec)));
            }
        }
        Err(Error::Backend(format!(
            "{akey}: lost {ATTEMPTS} races in a row"
        )))
    }

    /// Applies `ev` to attempt `id` through the machine. `fence` is the claim fence the event
    /// carries: one older than the attempt's slot's current attempt is refused and audited under
    /// this attempt, never the successor's.
    pub fn attempt_event(
        &self,
        id: &str,
        ev: &AttemptEvent,
        fence: Option<FenceToken>,
        at: i64,
        req: &Request,
    ) -> Result<AttemptMove> {
        let key = keys::attempt(id);
        for attempt in 0..ATTEMPTS {
            let Some(item) = self.contract().get(&key)? else {
                return Ok(AttemptMove::NoAttempt);
            };
            let mut rec: AttemptRecord = decode(&key, &item.value)?;
            let slot_key = keys::allocation(&rec.row.slot);
            let slot_item = self.contract().get(&slot_key)?;
            let mut alloc: Allocation = match &slot_item {
                Some(i) => decode(&slot_key, &i.value)?,
                None => Allocation {
                    slot: rec.row.slot.clone(),
                    ..Allocation::default()
                },
            };
            let refusal = match judge(&rec.row, &alloc, ev, fence) {
                Judged::Repeat => {
                    return Ok(AttemptMove::Moved {
                        record: Box::new(rec),
                        repeat: true,
                    })
                }
                Judged::Refuse(r) => Some(r),
                Judged::Apply => None,
            };
            let from = rec.row.state;
            let mut release = false;
            if refusal.is_none() {
                rec.row = attempt::apply(&rec.row, ev).map_err(|r| {
                    Error::Backend(format!("{key}: {ev:?} refused after it was judged: {r:?}"))
                })?;
                if rec.row.state.is_terminal() {
                    rec.settled_at = Some(at);
                    release = alloc.attempt.as_deref() == Some(id);
                }
            }
            let line = AttemptAudit {
                n: rec.audits,
                at,
                event: ev.name().into(),
                from: from.as_str().into(),
                to: rec.row.state.as_str().into(),
                applied: refusal.is_none(),
                refusal: refusal.clone(),
                fence,
                release,
                actor: Some(req.actor.clone()),
            };
            let audit_key = format!("{}{:08}", keys::attempt_audit(id), line.n);
            rec.audits += 1;
            let mut t = Txn::new()
                .when(Compare::ModRev(key.clone(), Some(item.mod_rev)))
                .when(Compare::ModRev(
                    slot_key.clone(),
                    slot_item.as_ref().map(|i| i.mod_rev),
                ))
                .put(
                    &key,
                    Object {
                        metadata: item.value.metadata.clone(),
                        data: encode(&rec)?,
                    },
                )
                .put(&audit_key, Object::new(encode(&line)?));
            if refusal.is_none() && rec.row.state.is_terminal() {
                t = t.delete(&format!("{}{id}", keys::ATTEMPT_OPEN));
            }
            if release {
                alloc.attempt = None;
                alloc.releases += 1;
                let (k, o) = put(&slot_key, slot_item.as_ref(), encode(&alloc)?);
                t = t.put(&k, o);
            }
            if self
                .contract()
                .txn(&t, &request(req, "event", attempt))?
                .succeeded
            {
                if matches!(refusal, Some(AttemptRefusal::StaleFence { .. })) {
                    STALE_REFUSED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                return Ok(match refusal {
                    Some(r) => AttemptMove::Refused(r),
                    None => AttemptMove::Moved {
                        record: Box::new(rec),
                        repeat: false,
                    },
                });
            }
        }
        Err(Error::Backend(format!(
            "{key}: lost {ATTEMPTS} races in a row"
        )))
    }

    /// Keeps `text` under attempt `id`. An output carrying a fence older than the slot's current
    /// attempt is kept under `id` and marked stale; it reaches nothing else.
    pub fn record_attempt_output(
        &self,
        id: &str,
        fence: Option<FenceToken>,
        text: &str,
        at: i64,
        req: &Request,
    ) -> Result<Option<AttemptOutput>> {
        let key = keys::attempt(id);
        for attempt in 0..ATTEMPTS {
            let Some(item) = self.contract().get(&key)? else {
                return Ok(None);
            };
            let mut rec: AttemptRecord = decode(&key, &item.value)?;
            let slot = self.allocation(&rec.row.slot)?;
            let out = AttemptOutput {
                n: rec.outputs,
                at,
                fence,
                text: text.into(),
                stale: output_is_stale(&rec.row, &slot, fence),
            };
            rec.outputs += 1;
            let t = Txn::new()
                .when(Compare::ModRev(key.clone(), Some(item.mod_rev)))
                .put(
                    &key,
                    Object {
                        metadata: item.value.metadata.clone(),
                        data: encode(&rec)?,
                    },
                )
                .put(
                    &format!("{}{:08}", keys::attempt_output(id), out.n),
                    Object::new(encode(&out)?),
                );
            if self
                .contract()
                .txn(&t, &request(req, "output", attempt))?
                .succeeded
            {
                return Ok(Some(out));
            }
        }
        Err(Error::Backend(format!(
            "{key}: lost {ATTEMPTS} races in a row"
        )))
    }
}

fn output_is_stale(row: &AttemptRow, slot: &Allocation, fence: Option<FenceToken>) -> bool {
    superseded_slot(row, slot) || matches!((fence, row.fence), (Some(f), Some(b)) if f != b)
}

/// The slot names another attempt, so this one's events are older than the allocation's.
fn superseded_slot(row: &AttemptRow, slot: &Allocation) -> bool {
    slot.attempt
        .as_deref()
        .is_some_and(|held| held != row.attempt_id)
}

enum Judged {
    Repeat,
    Refuse(AttemptRefusal),
    Apply,
}

fn judge(
    row: &AttemptRow,
    slot: &Allocation,
    ev: &AttemptEvent,
    fence: Option<FenceToken>,
) -> Judged {
    if let Some(r) = stale(row, slot, ev, fence) {
        return Judged::Refuse(r);
    }
    if attempt::repeats(row, ev) {
        return Judged::Repeat;
    }
    match attempt::apply(row, ev) {
        Ok(_) => Judged::Apply,
        Err(r) => Judged::Refuse(r),
    }
}

fn stale(
    row: &AttemptRow,
    slot: &Allocation,
    ev: &AttemptEvent,
    fence: Option<FenceToken>,
) -> Option<AttemptRefusal> {
    let fenced = fence.is_some() || matches!(ev, AttemptEvent::Claimed { .. });
    let wrong_bound = !matches!(ev, AttemptEvent::Claimed { .. })
        && matches!((fence, row.fence), (Some(f), Some(b)) if f != b);
    (fenced && (superseded_slot(row, slot) || wrong_bound)).then(|| AttemptRefusal::StaleFence {
        given: fence,
        held_by: slot.attempt.clone(),
    })
}

#[cfg(test)]
mod tests;
