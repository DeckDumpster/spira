//! The duty machine on the control store. `duties/<id>` holds a duty; one empty row per open
//! duty under `duty-open/`, `duty-by-item/`, `duty-by-owner/` and `duty-by-deadline/` lets the
//! open set be read by item, by owner and by deadline without reading every duty ever recorded.
//! A row and its index rows move in one txn. A change an owed duty takes only on the operator's
//! grant is put to him and his reply read through the Margin reader handed in here: no caller
//! supplies his words.

use std::collections::BTreeSet;

use lifecycle::duty::{
    self, Asked, Asking, Comment, Condition, DutyEvent, DutyEventKind, DutyRow, DutyState,
    GrantRequest, MarginThread,
};
use lifecycle::Refusal;
use margin_client::{Anchor, Doc, Margin};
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
    pub done_on_grant: bool,
}

/// What a grant call did with the comment it named.
#[derive(Debug)]
pub enum Grant {
    NoRequest,
    /// The comment does not answer the request; nothing changed.
    Nothing(String),
    Answered(Box<DutyRecord>),
}

/// An open request and the thread his reply arrives on.
#[derive(Debug, Serialize)]
pub struct PendingRequest {
    pub request: String,
    pub duty_id: String,
    pub collection: String,
    pub thread: String,
}

/// What an event on a duty did.
#[derive(Clone, Debug, PartialEq)]
pub enum DutyMove {
    NoDuty,
    Refused(Refusal),
    Moved(Box<DutyRecord>),
    /// The duty stands as it was and now holds a request for the operator.
    Asked(Box<DutyRecord>),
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
    if row.pending().is_some() {
        keys.insert(format!("{}{id}", keys::DUTY_ASKED));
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
                    done_on_grant: false,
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
        row.done_on_grant = new.done_on_grant;
        row.owed_to_operator = new.owed_to_operator || new.done_on_grant;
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
    pub fn duty_event(
        &self,
        id: &str,
        kind: DutyEventKind,
        at: i64,
        req: &Request,
    ) -> Result<DutyMove> {
        self.apply_duty(id, kind, None, at, req)
    }

    /// A change the duty's owner asks for. One an owed duty takes only on the operator's grant
    /// is first posted to him as a thread, and the duty keeps the request instead of the change;
    /// a reader that cannot be reached records nothing.
    pub fn duty_change(
        &self,
        id: &str,
        kind: DutyEventKind,
        why: Option<&str>,
        reader: &dyn Fn() -> Box<dyn Margin>,
        at: i64,
        req: &Request,
    ) -> Result<DutyMove> {
        let Some(rec) = self.duty(id)? else {
            return Ok(DutyMove::NoDuty);
        };
        let why = why.map(str::trim).filter(|w| !w.is_empty());
        // The machine judges the words first, so nothing it would refuse is put to him.
        let ev = DutyEvent {
            expect: rec.row.state,
            version: rec.row.version,
            kind: kind.clone(),
            asking: None,
        };
        let refusal = duty::apply(&rec.row, &ev).refusal;
        let (Some(why), Some(asked)) = (why, duty::needs_grant(&rec.row, &kind)) else {
            return self.apply_duty(id, kind, None, at, req);
        };
        match refusal {
            Some(Refusal::GrantNeeded) => {}
            // A call sent again is answered with the request it already recorded, not a new post.
            Some(Refusal::RequestPending { .. })
                if rec
                    .row
                    .pending()
                    .is_some_and(|p| p.asked == asked && p.why == why) =>
            {
                return Ok(DutyMove::Asked(Box::new(rec)));
            }
            _ => return self.apply_duty(id, kind, None, at, req),
        }
        let margin = reader();
        let thread = post_request(margin.as_ref(), &rec.row, &asked, why)
            .map_err(|e| Error::Backend(format!("the request was not put to the operator: {e}")))?;
        let collection = thread.collection.clone();
        let asking = Asking {
            why: why.to_string(),
            by: rec.row.owner.clone(),
            at,
            thread,
        };
        let out = self.apply_duty(id, kind, Some(asking), at, req)?;
        if !matches!(out, DutyMove::Asked(_)) {
            // Best effort: the refusal is the answer either way.
            let _ = margin.close(&collection);
        }
        Ok(out)
    }

    /// Answers request `request` with the comment `comment_id` as the reader holds it on that
    /// request's own thread; author, words and time are the reader's.
    pub fn grant_duty(
        &self,
        request: &str,
        comment_id: &str,
        reader: &dyn Fn() -> Box<dyn Margin>,
        at: i64,
        req: &Request,
    ) -> Result<Grant> {
        let Some(id) = GrantRequest::duty_of(request) else {
            return Ok(Grant::NoRequest);
        };
        let Some(rec) = self.duty(id)? else {
            return Ok(Grant::NoRequest);
        };
        let Some(asked) = rec.row.requests.iter().find(|r| r.id == request) else {
            return Ok(Grant::NoRequest);
        };
        if asked.answer != duty::Answer::Pending || rec.row.state.is_terminal() {
            return Ok(Grant::Nothing(format!("{request} is no longer pending")));
        }
        let thread = reader()
            .thread(&asked.thread.collection, &asked.thread.thread)
            .map_err(|e| Error::Backend(format!("the reply could not be read: {e}")))?;
        let comments: Vec<Comment> = thread
            .comments
            .into_iter()
            .map(|c| Comment {
                id: c.id,
                author: c.author,
                body: c.body,
                created_at_ms: c.created_at_ms,
            })
            .collect();
        // His first reply decides, whichever of his replies is named: the call that carried the
        // first may have been lost, and a later word does not revise it.
        let first = comments
            .iter()
            .any(|c| c.id == comment_id && asked.answerable_by(c))
            .then(|| {
                comments
                    .iter()
                    .filter(|c| asked.answerable_by(c))
                    .min_by_key(|c| c.created_at_ms)
            })
            .flatten();
        let Some(first) = first else {
            return Ok(Grant::Nothing(format!(
                "the thread of {request} holds no reply of the operator's {comment_id}"
            )));
        };
        let kind = DutyEventKind::Answer {
            request: request.to_string(),
            comment: first.clone(),
        };
        Ok(match self.apply_duty(id, kind, None, at, req)? {
            DutyMove::Moved(d) | DutyMove::Asked(d) => Grant::Answered(d),
            DutyMove::NoDuty => Grant::NoRequest,
            DutyMove::Refused(r) => Grant::Nothing(format!("{request} was not answered: {r:?}")),
        })
    }

    /// Every request waiting for the operator, in duty id order.
    pub fn pending_requests(&self) -> Result<Vec<PendingRequest>> {
        let rev = self.contract().head()?;
        let mut out = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let ids: Vec<String> = self
                .contract()
                .range_at(keys::DUTY_ASKED, cursor.as_deref(), CHUNK, rev)?
                .into_iter()
                .map(|i| i.key)
                .collect();
            let owned: Vec<String> = ids
                .iter()
                .filter_map(|k| k.strip_prefix(keys::DUTY_ASKED))
                .map(keys::duty)
                .collect();
            let refs: Vec<&str> = owned.iter().map(String::as_str).collect();
            for i in self
                .contract()
                .get_many_at(&refs, rev)?
                .into_iter()
                .flatten()
            {
                let r: DutyRecord = decode(&i.key, &i.value)?;
                if let Some(p) = r.row.pending() {
                    out.push(PendingRequest {
                        request: p.id.clone(),
                        duty_id: r.row.duty_id.clone(),
                        collection: p.thread.collection.clone(),
                        thread: p.thread.thread.clone(),
                    });
                }
            }
            if ids.len() < CHUNK {
                return Ok(out);
            }
            cursor = ids.last().cloned();
        }
    }

    fn apply_duty(
        &self,
        id: &str,
        kind: DutyEventKind,
        asking: Option<Asking>,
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
                asking: asking.clone(),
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
            let asked = out.row.requests.len() > rec.row.requests.len();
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
                let rec = Box::new(rec);
                return Ok(if asked {
                    DutyMove::Asked(rec)
                } else {
                    DutyMove::Moved(rec)
                });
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

/// Posts the request where he reads it, and answers the thread his reply is to arrive on.
fn post_request(
    margin: &dyn Margin,
    row: &DutyRow,
    asked: &Asked,
    why: &str,
) -> std::result::Result<MarginThread, String> {
    let id = &row.duty_id;
    let title = format!("Duty {id} owed to you: a change needs your yes");
    let body = format!(
        "The session that owes you this duty asks to change it. Nothing has changed.\n\n\
         Duty: {id}\nOwner: {owner}\nText: {text}\nDeadline: {deadline}\n\n\
         Change asked: {change}\nReason: {why}\n\n\
         Reply on this thread. A reply whose first word is \"yes\" or \"ok\" applies the change; \
         any other reply declines it.",
        owner = row.owner,
        text = row.text,
        deadline = bead::claimdesc::iso_of(row.deadline),
        change = described(asked),
    );
    let path = format!("duty-{id}.md");
    let doc = Doc {
        path: path.clone(),
        kind: "prose".into(),
        text: body.clone(),
    };
    let collection = margin.post_collection(&title, &body, &[doc], None)?;
    let anchor = Anchor {
        path,
        first: 1,
        last: 1,
    };
    let comment = margin
        .post_comment(&collection.id, &anchor, &body, false, None)
        .inspect_err(|_| {
            // Best effort: the post's own failure is what is reported.
            let _ = margin.close(&collection.id);
        })?;
    Ok(MarginThread {
        collection: collection.id,
        thread: comment.thread,
        url: comment.url,
    })
}

/// A request's change in words.
pub fn described(asked: &Asked) -> String {
    match asked {
        Asked::Change {
            deadline,
            condition,
            text,
        } => [
            deadline.map(|d| format!("deadline to {}", bead::claimdesc::iso_of(d))),
            condition
                .as_ref()
                .map(|c| format!("condition to {}", c.spec())),
            text.as_ref().map(|t| format!("text to {t:?}")),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("; "),
        Asked::Done { did } => format!("mark it done: {did}"),
        Asked::Withdraw { reason } => format!("withdraw it: {reason}"),
    }
}

#[cfg(test)]
mod tests;
