//! A prepared submit: the checks ran against what preparation observed, and this applies the
//! submit only while every observation still holds. One txn compares the claim's fence, the
//! record's revision and each kept prerequisite's record, then writes the stack change, the
//! Submit, the claim lock's release and `submit-attempts/<attempt>`, the receipt; a compare that
//! fails writes only a refusal under the same key. The attempt id keys the answer, so a replay
//! is the first answer again and a new try takes a new id.
//!
//! The receipt is the record a caller converges on: `work submit`, when its apply was
//! interrupted before the answer arrived, reads [`Store::settled`] by attempt id and carries
//! on from what it finds; it never runs the checks again. The same key answers a rejection.
//! An unreachable store is an `Err`, never one of the answers below.

use std::collections::BTreeMap;

use lifecycle::bead::{self, BeadEvent, BeadEventKind, BeadState, Rejection, Stack};
use serde::{Deserialize, Serialize};
use state_store::{Backend, Compare, Error, Fence, Request, Result, Rev, Txn};

use super::{audit, object_like, sub_request, Outcome, Read, Store, MERGE_ATTEMPTS};
use crate::control::keys;
use crate::control::records::{decode, encode, LifecycleRecord};
use lifecycle::Version;

/// A kept prerequisite as preparation saw it: its tip, and its record's revision.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Kept {
    pub tip: String,
    pub rev: Rev,
}

/// What preparation saw: the claim's fence token, the record's revision, and the narrowed
/// stack, each kept prerequisite at its tip and record revision.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Observed {
    pub fence: Rev,
    pub record_rev: Rev,
    pub stack_depth: u32,
    pub kept: BTreeMap<String, Kept>,
}

impl Observed {
    pub fn stack(&self) -> Stack {
        self.kept
            .iter()
            .map(|(id, k)| (id.clone(), k.tip.clone()))
            .collect()
    }
}

/// What a caller reads to prepare a submit: the row, the claim's fence and the record's
/// revision, from one read, and each recorded prerequisite's tip and revision.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Observation {
    pub row: bead::LifecycleRow,
    pub fence: Option<Rev>,
    pub record_rev: Rev,
    pub prereqs: BTreeMap<String, Kept>,
}

/// What was recorded when the attempt applied. `rev` is the store revision of the txn.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Receipt {
    pub attempt: String,
    pub tip: String,
    pub stack: Stack,
    #[serde(default)]
    pub rev: u64,
    pub observed: Observed,
}

/// Which observation no longer held, or the machine's own refusal of the events.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "moved", rename_all = "snake_case")]
pub enum Reason {
    Holder,
    Record {
        #[serde(default)]
        fields: Vec<String>,
    },
    Prerequisite {
        id: String,
    },
    Machine {
        refusal: String,
    },
}

/// What the store holds of an attempt.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "answer", rename_all = "snake_case")]
pub enum Settled {
    Applied { receipt: Receipt },
    Refused { reason: Reason },
    Rejected { rev: u64, rejection: Rejection },
}

/// The caller's side of a prepared submit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prepared {
    pub attempt: String,
    pub tip: String,
    pub observed: Observed,
}

fn at_rev(mut s: Settled, rev: u64) -> Settled {
    match &mut s {
        Settled::Applied { receipt } => receipt.rev = rev,
        Settled::Rejected { rev: r, .. } => *r = rev,
        Settled::Refused { .. } => {}
    }
    s
}

impl<B: Backend> Store<B> {
    /// The answer recorded for `attempt`, or `None` when nothing was applied, rejected or refused
    /// under it.
    pub fn settled(&self, attempt: &str) -> Result<Option<Settled>> {
        let key = keys::submit_attempt(attempt);
        let Some(item) = self.contract.get(&key)? else {
            return Ok(None);
        };
        let s: Settled = decode(&key, &item.value)?;
        Ok(Some(at_rev(s, item.mod_rev.main)))
    }

    fn settle_attempt(&self, attempt: &str, s: &Settled, t: Txn) -> Result<Txn> {
        Ok(t.when(Compare::ModRev(keys::submit_attempt(attempt), None))
            .put(
                &keys::submit_attempt(attempt),
                state_store::Object::new(encode(s)?),
            ))
    }

    /// The row of `id` with the revisions a prepared submit is bound to; `None` with no record.
    pub fn observe(&self, id: &str) -> Result<Option<Observation>> {
        let Some((cur, _)) = self.read::<LifecycleRecord>(&keys::lifecycle(id), None)? else {
            return Ok(None);
        };
        let mut prereqs = BTreeMap::new();
        for prereq in cur.value.row.stack.keys() {
            if let Some((r, _)) = self.read::<LifecycleRecord>(&keys::lifecycle(prereq), None)? {
                if let Some(tip) = r.value.row.tip.clone() {
                    prereqs.insert(
                        prereq.clone(),
                        Kept {
                            tip,
                            rev: r.mod_rev,
                        },
                    );
                }
            }
        }
        Ok(Some(Observation {
            row: cur.value.row,
            fence: self.holder_fence(id)?.map(|f| f.token),
            record_rev: cur.mod_rev,
            prereqs,
        }))
    }

    /// Applies `p` to `id` as one fenced txn, or records the refusal; a replay answers as the
    /// first call did.
    pub fn submit_prepared(
        &self,
        id: &str,
        p: &Prepared,
        actor: &str,
        at: i64,
        req: &Request,
    ) -> Result<Settled> {
        let key = keys::lifecycle(id);
        for n in 0..MERGE_ATTEMPTS {
            if let Some(done) = self.settled(&p.attempt)? {
                return Ok(done);
            }
            let Some(cur) = self.read::<LifecycleRecord>(&key, None)? else {
                return Err(Error::NotFound { key });
            };
            let (cur, item) = cur;
            let sub = sub_request(req, &format!("submit/{n}"), serde_json::Value::Null);
            let refuse = |reason: Reason| -> Result<Option<Settled>> {
                let mut t = Txn::new();
                if matches!(reason, Reason::Machine { .. }) {
                    t = t.when(Compare::ModRev(key.clone(), Some(cur.mod_rev)));
                }
                let s = Settled::Refused { reason };
                let t = self.settle_attempt(&p.attempt, &s, t)?;
                Ok(self.contract.txn(&t, &sub)?.succeeded.then_some(s))
            };
            if let Some(reason) = self.moved(id, &cur, p)? {
                if let Some(s) = refuse(reason)? {
                    return Ok(s);
                }
                continue;
            }
            let (events, row) = match self.submit_events(&cur.value.row, p, actor, at) {
                Ok(planned) => planned,
                Err(refusal) => {
                    let reason = Reason::Machine {
                        refusal: crate::refusal_name(&refusal),
                    };
                    if let Some(s) = refuse(reason)? {
                        return Ok(s);
                    }
                    continue;
                }
            };
            let next = self.next_record(events.last().expect("a submit"), &cur, row);
            let mut applied = Vec::new();
            let mut from = cur.value.row.state;
            let mut rows = events.iter();
            let mut walk = cur.value.row.clone();
            for ev in rows.by_ref() {
                let out = bead::apply(&walk, ev);
                applied.push(audit(id, ev, from, out.row.state, None));
                from = out.row.state;
                walk = out.row;
            }
            let mut lost = audit(
                id,
                events.last().expect("a submit"),
                from,
                cur.value.row.state,
                None,
            );
            lost.applied = false;
            lost.refusal = Some("StaleVersion".into());
            let fence = Fence {
                resource: keys::claim_resource(id),
                token: p.observed.fence,
            };
            let receipt = Settled::Applied {
                receipt: Receipt {
                    attempt: p.attempt.clone(),
                    tip: p.tip.clone(),
                    stack: p.observed.stack(),
                    rev: 0,
                    observed: p.observed.clone(),
                },
            };
            let mut t = Txn::new()
                .when(Compare::ModRev(key.clone(), Some(cur.mod_rev)))
                .lock_check(&fence);
            for (prereq, k) in &p.observed.kept {
                t = t.when(Compare::ModRev(keys::lifecycle(prereq), Some(k.rev)));
            }
            let t = t.put(&key, object_like(&item, encode(&next)?));
            let t = self.gated(t, id, Some(&cur.value), &next)?;
            let t = self
                .settle_attempt(&p.attempt, &receipt, t)?
                .lock_release(&fence);
            let r = self.audited_txn(t, &applied, &[lost], req, &format!("apply/{n}"))?;
            if r.succeeded {
                return Ok(at_rev(receipt, r.rev));
            }
        }
        Err(Error::Backend(format!(
            "{}: the submit of attempt {} lost {MERGE_ATTEMPTS} races in a row",
            keys::lifecycle(id),
            p.attempt
        )))
    }

    /// The first observation of `p` that no longer holds.
    fn moved(&self, id: &str, cur: &Read<LifecycleRecord>, p: &Prepared) -> Result<Option<Reason>> {
        if self.holder_fence(id)?.map(|f| f.token) != Some(p.observed.fence) {
            return Ok(Some(Reason::Holder));
        }
        if cur.mod_rev != p.observed.record_rev {
            let fields = self.moved_fields(id, &cur.value, p.observed.record_rev)?;
            if !fields.is_empty() {
                return Ok(Some(Reason::Record { fields }));
            }
        }
        for (prereq, k) in &p.observed.kept {
            let held = self.read::<LifecycleRecord>(&keys::lifecycle(prereq), None)?;
            let same = held.is_some_and(|(r, _)| {
                r.mod_rev == k.rev && r.value.row.tip.as_deref() == Some(k.tip.as_str())
            });
            if !same {
                return Ok(Some(Reason::Prerequisite { id: prereq.clone() }));
            }
        }
        Ok(None)
    }

    /// The fields of the record that differ from its value at `rev`, the lease's own aside; a
    /// record no longer readable at `rev` reports every field as moved.
    fn moved_fields(&self, id: &str, cur: &LifecycleRecord, rev: Rev) -> Result<Vec<String>> {
        const LEASE: [&str; 3] = ["lease_until", "version", "updated_at"];
        let fields = |r: &LifecycleRecord| match serde_json::to_value(r) {
            Ok(serde_json::Value::Object(m)) => m,
            _ => Default::default(),
        };
        let now = fields(cur);
        let Some((then, _)) = self.read::<LifecycleRecord>(&keys::lifecycle(id), Some(rev.main))?
        else {
            return Ok(vec!["record".into()]);
        };
        let then = fields(&then.value);
        let mut names: Vec<String> = now
            .keys()
            .chain(then.keys())
            .filter(|k| !LEASE.contains(&k.as_str()) && now.get(*k) != then.get(*k))
            .cloned()
            .collect();
        names.sort();
        names.dedup();
        Ok(names)
    }

    /// The events a prepared submit is, in order, and the row they leave; the machine's refusal
    /// of one is the answer.
    fn submit_events(
        &self,
        row: &bead::LifecycleRow,
        p: &Prepared,
        actor: &str,
        at: i64,
    ) -> std::result::Result<(Vec<BeadEvent>, bead::LifecycleRow), lifecycle::Refusal> {
        let mut kinds = Vec::new();
        if p.observed.stack() != row.stack {
            kinds.push(BeadEventKind::Unstack {
                stack: p.observed.stack(),
                stack_depth: p.observed.stack_depth,
            });
        }
        kinds.push(BeadEventKind::Submit { tip: p.tip.clone() });
        let (mut events, mut walk, mut version): (Vec<BeadEvent>, _, Version) =
            (Vec::new(), row.clone(), row.version);
        for kind in kinds {
            let ev = BeadEvent {
                expect: BeadState::Working,
                version,
                kind,
                actor: actor.into(),
                at: Some(at),
            };
            let out = bead::apply(&walk, &ev);
            if !out.applied {
                return Err(out
                    .refusal
                    .unwrap_or(lifecycle::Refusal::IllegalTransition {
                        state: walk.state.as_str().into(),
                        event: format!("{:?}", ev.kind),
                    }));
            }
            version = out.row.version;
            walk = out.row;
            events.push(ev);
        }
        Ok((events, walk))
    }

    /// Ends a rejected attempt: the WORKING row goes back to REWORK with the rejected tip and
    /// its diagnostics, fenced on the claim, and the claim's lock is released in the same txn.
    pub fn reject_attempt(
        &self,
        id: &str,
        attempt: &str,
        fence: &Fence,
        rejection: &Rejection,
        at: i64,
        req: &Request,
    ) -> Result<Outcome> {
        let key = keys::lifecycle(id);
        for n in 0..MERGE_ATTEMPTS {
            match self.settled(attempt)? {
                Some(Settled::Rejected { rev, .. }) => {
                    let record = self
                        .record_at(id, rev)?
                        .ok_or(Error::NotFound { key: key.clone() })?;
                    return Ok(Outcome::Applied {
                        rev,
                        record: Box::new(record.value),
                    });
                }
                Some(_) => {
                    return Ok(Outcome::Refused {
                        rev: self.contract.head()?,
                        refusal: lifecycle::Refusal::IllegalTransition {
                            state: "attempt settled".into(),
                            event: "Rejected".into(),
                        },
                    });
                }
                None => {}
            }
            let Some((cur, item)) = self.read::<LifecycleRecord>(&key, None)? else {
                return Err(Error::NotFound { key });
            };
            if self.holder_fence(id)?.as_ref() != Some(fence) {
                return Ok(Outcome::LockLost {
                    rev: self.contract.head()?,
                });
            }
            let ev = BeadEvent {
                expect: BeadState::Working,
                version: cur.value.row.version,
                kind: BeadEventKind::Rejected {
                    tip: rejection.tip.clone(),
                    check: rejection.check.clone(),
                    message: rejection.message.clone(),
                    output_ref: rejection.output_ref.clone(),
                },
                actor: req.actor.clone(),
                at: Some(at),
            };
            let out = bead::apply(&cur.value.row, &ev);
            if !out.applied {
                return self.refuse(id, &ev, &cur.value, out.refusal, req);
            }
            let next = self.next_record(&ev, &cur, out.row);
            let (applied, lost) = self.audits(id, &ev, &cur.value, &next);
            let settled = Settled::Rejected {
                rev: 0,
                rejection: rejection.clone(),
            };
            let t = Txn::new()
                .when(Compare::ModRev(key.clone(), Some(cur.mod_rev)))
                .lock_check(fence)
                .put(&key, object_like(&item, encode(&next)?));
            let t = self.gated(t, id, Some(&cur.value), &next)?;
            let t = self
                .settle_attempt(attempt, &settled, t)?
                .lock_release(fence);
            let r = self.audited_txn(t, &applied, &[lost], req, &format!("reject/{n}"))?;
            if r.succeeded {
                let record = self.record_at(id, r.rev)?.map_or(next, |r| r.value);
                return Ok(Outcome::Applied {
                    rev: r.rev,
                    record: Box::new(record),
                });
            }
        }
        Err(Error::Backend(format!(
            "{key}: the rejection of attempt {attempt} lost {MERGE_ATTEMPTS} races in a row"
        )))
    }
}
