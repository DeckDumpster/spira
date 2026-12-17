//! The duty machine on the control store. `duties/<id>` holds a duty; one empty row per open
//! duty under `duty-open/`, `duty-by-item/`, `duty-by-owner/` and `duty-by-deadline/` lets the
//! open set be read by item, by owner and by deadline without reading every duty ever recorded.
//! A row and its index rows move in one txn.

use std::collections::BTreeSet;

use lifecycle::duty::{self, ChatAnswer, Condition, DutyEvent, DutyEventKind, DutyRow, DutyState};
use lifecycle::Refusal;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use state_store::{Backend, Compare, Error, Item, Object, Request, Result, Txn};

use super::Store;
use crate::control::keys;
use crate::control::records::{decode, encode};

const ATTEMPTS: usize = 16;
const CHUNK: usize = 200;
/// The persona that owes an answered ask's follow-through.
const FOLLOW_THROUGH_OWNER: &str = "concierge";

fn lost_races(key: &str) -> Error {
    Error::Backend(format!("{key}: lost {ATTEMPTS} races in a row"))
}

/// A duty's state as its machine keeps it, and when it opened and closed (display only).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DutyRecord {
    #[serde(flatten)]
    pub row: DutyRow,
    pub opened_at: i64,
    #[serde(default)]
    pub closed_at: Option<i64>,
}

pub struct NewDuty<'a> {
    pub owner: &'a str,
    pub item: Option<&'a str>,
    pub condition: Option<Condition>,
    pub deadline: i64,
    pub text: &'a str,
    pub owed_to_operator: bool,
}

/// What an event on a duty did.
#[derive(Clone, Debug, PartialEq)]
pub enum DutyMove {
    NoDuty,
    Refused(Refusal),
    Moved(Box<DutyRecord>),
}

/// Which duties `duties_page` answers; every field given narrows it.
#[derive(Default)]
pub struct DutyFilter<'a> {
    pub owner: Option<&'a str>,
    pub item: Option<&'a str>,
    /// `None` is the open duties: WAITING and DUE.
    pub state: Option<DutyState>,
    pub overdue: bool,
    pub owed: bool,
    /// A condition name, any argument, or a whole `name=arg` spec.
    pub condition: Option<&'a str>,
}

impl DutyFilter<'_> {
    fn keeps(&self, r: &DutyRecord) -> bool {
        let row = &r.row;
        self.owner.is_none_or(|o| o == row.owner)
            && self.item.is_none_or(|i| row.item.as_deref() == Some(i))
            && self.state.is_none_or(|s| s == row.state)
            && (!self.overdue || row.overdue)
            && (!self.owed || row.owed_to_operator)
            && self.condition.is_none_or(|c| {
                row.condition
                    .as_ref()
                    .is_some_and(|k| k.spec() == c || k.name == c)
            })
    }
}

fn index_keys(row: &DutyRow) -> BTreeSet<String> {
    if row.state.is_terminal() {
        return BTreeSet::new();
    }
    let id = &row.duty_id;
    let mut keys = BTreeSet::from([
        format!("{}{id}", keys::DUTY_OPEN),
        format!("{}{id}", keys::duty_owner(&row.owner)),
    ]);
    if !row.overdue {
        keys.insert(keys::duty_deadline(row.deadline, id));
    }
    if let Some(item) = &row.item {
        keys.insert(format!("{}{id}", keys::duty_item(item)));
    }
    keys
}

fn with_index(mut t: Txn, before: &BTreeSet<String>, after: &BTreeSet<String>) -> Txn {
    for gone in before.difference(after) {
        t = t.delete(gone);
    }
    for new in after.difference(before) {
        t = t.put(new, Object::new(Value::Null));
    }
    t
}

fn request(req: &Request, part: &str, attempt: usize) -> Request {
    Request {
        id: format!("{}/duty-{part}/{attempt}", req.id),
        ..req.clone()
    }
}

impl<B: Backend> Store<B> {
    /// Opens a WAITING duty and returns it with the id the store allocated.
    pub fn create_duty(&self, new: &NewDuty, at: i64, req: &Request) -> Result<DutyRecord> {
        for attempt in 0..ATTEMPTS {
            let (t, rec) = self.plan_duty(new, at)?;
            if self
                .contract()
                .txn(&t, &request(req, "create", attempt))?
                .succeeded
            {
                return Ok(rec);
            }
        }
        Err(lost_races(keys::DUTY_SEQ))
    }

    /// Opens the follow-through duty answered ask `ask` is owed, due `within` seconds of the
    /// answer. The txn that records it deletes the owed row, so an ask gets one; `None` when
    /// none is owed.
    pub fn open_ask_duty(
        &self,
        ask: &str,
        within: i64,
        at: i64,
        req: &Request,
    ) -> Result<Option<DutyRecord>> {
        let owed = keys::ask_duty_owed(ask);
        for attempt in 0..ATTEMPTS {
            let Some(row) = self.contract().get(&owed)? else {
                return Ok(None);
            };
            let record = self.ask(ask)?;
            let Some((record, answered_at)) = record.and_then(|a| a.closed_at.map(|t| (a, t)))
            else {
                return Err(Error::Backend(format!("{owed}: no closed ask {ask}")));
            };
            // Built, not parsed: `parse` speaks for `duty add`, which files this condition with no item.
            let condition = Condition {
                name: "ask-answered".into(),
                arg: Some(ask.into()),
            };
            let subject = record
                .subject
                .map(|s| format!(" ({s})"))
                .unwrap_or_default();
            let (t, rec) = self.plan_duty(
                &NewDuty {
                    owner: FOLLOW_THROUGH_OWNER,
                    item: record.row.work_bead.as_deref(),
                    condition: Some(condition),
                    deadline: answered_at.saturating_add(within),
                    text: &format!(
                        "Ask {ask}{subject} was answered: check that the filing, redraft or \
                         overrule its answer calls for exists."
                    ),
                    owed_to_operator: true,
                },
                at,
            )?;
            let t = t
                .when(Compare::ModRev(owed.clone(), Some(row.mod_rev)))
                .delete(&owed);
            if self
                .contract()
                .txn(&t, &request(req, "ask", attempt))?
                .succeeded
            {
                return Ok(Some(rec));
            }
        }
        Err(lost_races(&owed))
    }

    /// The txn that records `new` under the next id, and the record it writes.
    fn plan_duty(&self, new: &NewDuty, at: i64) -> Result<(Txn, DutyRecord)> {
        let seq = self.contract().get(keys::DUTY_SEQ)?;
        let n = seq
            .as_ref()
            .and_then(|i| i.value.data["n"].as_u64())
            .unwrap_or(0)
            + 1;
        let id = format!("du-{n:08}");
        let mut row = DutyRow::open(
            &id,
            new.owner,
            new.item.map(str::to_string),
            new.condition.clone(),
            new.deadline,
            new.text,
        );
        row.owed_to_operator = new.owed_to_operator;
        let rec = DutyRecord {
            row,
            opened_at: at,
            closed_at: None,
        };
        let t = Txn::new()
            .when(Compare::ModRev(
                keys::DUTY_SEQ.into(),
                seq.map(|i| i.mod_rev),
            ))
            .put(keys::DUTY_SEQ, Object::new(serde_json::json!({ "n": n })))
            .put(&keys::duty(&id), Object::new(encode(&rec)?));
        let t = with_index(t, &BTreeSet::new(), &index_keys(&rec.row));
        Ok((t, rec))
    }

    pub fn duty(&self, id: &str) -> Result<Option<DutyRecord>> {
        let key = keys::duty(id);
        self.contract()
            .get(&key)?
            .map(|i| decode(&key, &i.value))
            .transpose()
    }

    /// Applies `kind` to duty `id` through the machine; a refusal leaves the row as it was.
    /// `answer` is what the operator said in chat, which an owed duty's change or close takes.
    pub fn duty_event(
        &self,
        id: &str,
        kind: DutyEventKind,
        answer: Option<ChatAnswer>,
        at: i64,
        req: &Request,
    ) -> Result<DutyMove> {
        self.apply_duty(id, kind, answer, at, req)
    }

    fn apply_duty(
        &self,
        id: &str,
        kind: DutyEventKind,
        answer: Option<ChatAnswer>,
        at: i64,
        req: &Request,
    ) -> Result<DutyMove> {
        let key = keys::duty(id);
        for attempt in 0..ATTEMPTS {
            let Some(item) = self.contract().get(&key)? else {
                return Ok(DutyMove::NoDuty);
            };
            let mut rec: DutyRecord = decode(&key, &item.value)?;
            let ev = DutyEvent {
                expect: rec.row.state,
                version: rec.row.version,
                kind: kind.clone(),
                answer: answer.clone(),
            };
            let out = duty::apply(&rec.row, &ev);
            if !out.applied {
                return Ok(DutyMove::Refused(out.refusal.unwrap_or(
                    Refusal::Terminal {
                        state: rec.row.state.as_str().into(),
                    },
                )));
            }
            let before = index_keys(&rec.row);
            rec.row = out.row;
            if rec.row.state.is_terminal() {
                rec.closed_at = Some(at);
            }
            let t = Txn::new()
                .when(Compare::ModRev(key.clone(), Some(item.mod_rev)))
                .put(
                    &key,
                    Object {
                        metadata: item.value.metadata.clone(),
                        data: encode(&rec)?,
                    },
                );
            let t = with_index(t, &before, &index_keys(&rec.row));
            if self
                .contract()
                .txn(&t, &request(req, "event", attempt))?
                .succeeded
            {
                return Ok(DutyMove::Moved(Box::new(rec)));
            }
        }
        Err(lost_races(&key))
    }

    /// The open duties owed to the operator whose deadline is at or before `now`.
    pub fn owed_overdue(&self, now: i64) -> Result<Vec<DutyRecord>> {
        let filter = DutyFilter {
            owed: true,
            ..DutyFilter::default()
        };
        let owed = self.duties_page(&filter, None, usize::MAX)?;
        Ok(owed.into_iter().filter(|r| r.row.deadline <= now).collect())
    }

    /// The open duties not yet marked overdue, soonest deadline first, up to `through` when given.
    pub fn duties_by_deadline(
        &self,
        through: Option<i64>,
        limit: usize,
    ) -> Result<Vec<DutyRecord>> {
        let rev = self.contract().head()?;
        let ahead = self
            .contract()
            .range_at(keys::DUTY_BY_DEADLINE, None, limit, rev)?;
        let mut ids = Vec::new();
        for i in ahead {
            let Some((at, id)) = i
                .key
                .strip_prefix(keys::DUTY_BY_DEADLINE)
                .and_then(|k| k.split_once('/'))
            else {
                continue;
            };
            if through.is_some_and(|t| at.parse::<i64>().is_ok_and(|a| a > t)) {
                break;
            }
            ids.push(keys::duty(id));
        }
        let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
        self.contract()
            .get_many_at(&refs, rev)?
            .into_iter()
            .flatten()
            .map(|i| decode(&i.key, &i.value))
            .collect()
    }

    /// At most `limit` duties passing `filter`, in id order after `after`, from one snapshot. The
    /// open duties are read through the narrowest index the filter names; a closed state through
    /// the state index.
    pub fn duties_page(
        &self,
        filter: &DutyFilter,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<DutyRecord>> {
        let rev = self.contract().head()?;
        let mut out = Vec::new();
        let mut cursor = after.map(str::to_string);
        let closed = filter.state.filter(|s| s.is_terminal());
        let index = match (filter.item, filter.owner) {
            (Some(item), _) => keys::duty_item(item),
            (None, Some(owner)) => keys::duty_owner(owner),
            (None, None) => keys::DUTY_OPEN.to_string(),
        };
        while out.len() < limit {
            let page: Vec<Item> = match closed {
                Some(state) => {
                    let name = serde_json::to_value(state)
                        .ok()
                        .and_then(|v| v.as_str().map(String::from))
                        .ok_or_else(|| Error::Backend("a duty state with no name".into()))?;
                    let from = cursor.as_deref().map(keys::duty);
                    self.contract().range_in_state(
                        keys::DUTIES,
                        &name,
                        from.as_deref(),
                        CHUNK,
                        rev,
                    )?
                }
                None => {
                    let from = cursor.as_deref().map(|c| format!("{index}{c}"));
                    let ids: Vec<String> = self
                        .contract()
                        .range_at(&index, from.as_deref(), CHUNK, rev)?
                        .into_iter()
                        .filter_map(|i| i.key.strip_prefix(&index).map(str::to_string))
                        .collect();
                    let owned: Vec<String> = ids.iter().map(|i| keys::duty(i)).collect();
                    let refs: Vec<&str> = owned.iter().map(String::as_str).collect();
                    let items: Vec<Item> = self
                        .contract()
                        .get_many_at(&refs, rev)?
                        .into_iter()
                        .flatten()
                        .collect();
                    cursor = ids.last().cloned();
                    let full = ids.len() == CHUNK;
                    for i in &items {
                        let r: DutyRecord = decode(&i.key, &i.value)?;
                        if filter.keeps(&r) && out.len() < limit {
                            out.push(r);
                        }
                    }
                    if !full {
                        break;
                    }
                    continue;
                }
            };
            let full = page.len() == CHUNK;
            cursor = page
                .last()
                .and_then(|i| keys::id_of(keys::DUTIES, &i.key).map(str::to_string));
            for i in &page {
                let r: DutyRecord = decode(&i.key, &i.value)?;
                if filter.keeps(&r) && out.len() < limit {
                    out.push(r);
                }
            }
            if !full {
                break;
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests;
