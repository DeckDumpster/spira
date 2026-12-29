//! The mending machine on the control store. A failure's row is `mendings/<batch#pass#suite>`,
//! born WAITING in the txn of its round's `Failed`; each member branch a mend moved is a
//! `mends/<bead>/` entry, written in the txn of the row's `Mended`.

use lifecycle::batch::BatchState;
use lifecycle::bead::BeadEventKind;
use lifecycle::mending::{
    self, HandFix, MendReport, MendingEvent, MendingEventKind, MendingRow, MendingState,
};
use lifecycle::Refusal;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use state_store::{Backend, Request, Result, Selector};

use super::rounds::{machine_audit, Cascade, Ran};
use super::Store;
use crate::control::keys;
use crate::control::records::{decode, Audit};

/// The round states no failure's row outlives.
pub(crate) const ENDED: [BatchState; 4] = [
    BatchState::Landed,
    BatchState::Settled,
    BatchState::Abandoned,
    BatchState::Discarded,
];

/// A failure's row, as its machine keeps it, and when the round failed (display only).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MendingRecord {
    #[serde(flatten)]
    pub row: MendingRow,
    pub failed_at: i64,
    /// The item filed to mend this failure; it ends in the step that ends the failure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mender: Option<String>,
}

impl MendingRecord {
    pub fn failed(batch_id: &str, pass: u32, suite: &str, at: i64) -> Self {
        MendingRecord {
            row: MendingRow::failed(batch_id, pass, suite),
            failed_at: at,
            mender: None,
        }
    }
}

/// One member branch a mend moved, from the tip it was built on to the tip it left.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MendRecord {
    pub batch_id: String,
    pub pass: u32,
    pub suite: String,
    pub bead_id: String,
    pub from_tip: String,
    pub tip: String,
    pub checked: Vec<String>,
    pub diagnosis: Option<String>,
    pub at: i64,
    /// Equal to `at`: the key the `opened_at` index reads.
    #[serde(default)]
    pub opened_at: i64,
}

/// A member a mend moves: `(bead, from tip, to tip)`.
pub type Move = (String, String, String);

/// What one step on a failure's row did.
#[derive(Clone, Debug, PartialEq)]
pub enum Stepped {
    NoRow,
    /// Applied, leaving the row in this state.
    Applied(MendingState),
    /// The machine refused the event; the refusal is audited.
    Refused(Refusal),
    LostRace,
}

impl<B: Backend> Store<B> {
    pub fn mending(&self, batch: &str, pass: u32, suite: &str) -> Result<Option<MendingRecord>> {
        let key = keys::mending(&mending::key(batch, pass, suite));
        Ok(self.read(&key, None)?.map(|(r, _)| r.value))
    }

    /// Every failure's row, from one snapshot.
    pub fn mendings(&self) -> Result<Vec<MendingRecord>> {
        let (items, _) = self
            .contract()
            .list(&[keys::MENDINGS], &Selector::Everything)?;
        items.iter().map(|i| decode(&i.key, &i.value)).collect()
    }

    /// Whether a sweep at `now` has a row to expire or a compile to look at. Until the rows could differ or the earliest
    /// deadline among them comes, this asks the store nothing.
    pub fn mending_overdue(&self, now: i64) -> Result<bool> {
        let head = self.contract().head()?;
        if self.idle.mending_waits(head, now) {
            return Ok(false);
        }
        let rows = self.live_mendings()?;
        let next = rows.iter().filter_map(|m| m.row.live_deadline(now)).min();
        let overdue = rows
            .iter()
            .any(|m| m.row.overdue(now) || m.row.compile.is_some());
        // Not remembered: a failed expiry is tried again next turn, and a compile's reporter can
        // die with no write.
        if !overdue {
            self.idle.mending_read(head, next);
        }
        Ok(overdue)
    }

    /// Every mend of `bead`'s branch, in the order they landed.
    pub fn mends_of(&self, bead: &str) -> Result<Vec<MendRecord>> {
        let (items, _) = self
            .contract()
            .list(&[keys::mends(bead).as_str()], &Selector::Everything)?;
        items.iter().map(|i| decode(&i.key, &i.value)).collect()
    }

    /// The rows still WAITING or MENDING, from the state index: bounded by the live rows.
    pub fn live_mendings(&self) -> Result<Vec<MendingRecord>> {
        const CHUNK: usize = 500;
        let rev = self.contract().head()?;
        let mut out = Vec::new();
        for state in [MendingState::Waiting, MendingState::Mending] {
            let name = serde_json::to_value(state)
                .ok()
                .and_then(|v| v.as_str().map(String::from))
                .ok_or_else(|| state_store::Error::Backend(format!("{state:?}: no state name")))?;
            let mut cursor: Option<String> = None;
            loop {
                let page = self.contract().range_in_state(
                    keys::MENDINGS,
                    &name,
                    cursor.as_deref(),
                    CHUNK,
                    rev,
                )?;
                for i in &page {
                    out.push(decode(&i.key, &i.value)?);
                }
                if page.len() < CHUNK {
                    break;
                }
                cursor = page.last().map(|i| i.key.clone());
            }
        }
        Ok(out)
    }

    /// Every mend recorded at or after `since`, from one snapshot, read through the `opened_at`
    /// index: bounded by the mends since, not by every mend ever.
    pub fn mends_since(&self, since: i64) -> Result<Vec<MendRecord>> {
        let rev = self.contract().head()?;
        let mut limit = 256;
        loop {
            let items = self
                .contract()
                .range_newest_opened(keys::MENDS, since, limit, rev)?;
            if items.len() < limit {
                return items.iter().map(|i| decode(&i.key, &i.value)).collect();
            }
            limit *= 4;
        }
    }

    /// Plans `kind` on the row read into `c`: the step and the row's next value, or the
    /// machine's refusal with its audit.
    fn plan_mending(
        &self,
        c: &mut Cascade,
        row: &MendingRecord,
        kind: &MendingEventKind,
        evidence: Value,
        actor: &str,
        at: i64,
    ) -> Result<std::result::Result<MendingRecord, (Audit, Refusal)>> {
        let ev = MendingEvent {
            expect: row.row.state,
            version: row.row.version,
            kind: kind.clone(),
            actor: actor.into(),
        };
        let out = mending::apply(&row.row, &ev);
        let from = row.row.state.as_str();
        let audit = |to: &str, r: Option<&Refusal>| Audit {
            event: kind_name(kind),
            ..machine_audit(
                "mending",
                &row.row.key(),
                from,
                from,
                to,
                r,
                evidence.clone(),
                actor,
                at,
            )
        };
        if !out.applied {
            let refusal = out.refusal.unwrap_or(Refusal::IllegalTransition {
                state: from.into(),
                event: kind_name(kind),
            });
            return Ok(Err((audit(from, Some(&refusal)), refusal)));
        }
        c.step(audit(out.row.state.as_str(), None));
        let next = MendingRecord {
            row: out.row,
            ..row.clone()
        };
        c.put(self, &keys::mending(&row.row.key()), &next, &[])?;
        self.retire_mender(c, &next, at)?;
        Ok(Ok(next))
    }

    /// Ends the item bound to a failure that has just been RETURNED, in the same step.
    fn retire_mender(&self, c: &mut Cascade, row: &MendingRecord, at: i64) -> Result<()> {
        let (Some(bead), Some(why)) = (row.mender.as_deref(), row.row.end_account()) else {
            return Ok(());
        };
        let _ = self.bead_step(c, bead, BeadEventKind::Retire { why }, "mending", at)?;
        Ok(())
    }

    /// `bead` left WORKING: however its session ended, a failure it was filed for and left open
    /// has no mender now. An ended batch's rows are `close-ended`'s.
    pub(crate) fn mender_gone(
        &self,
        bead: &str,
        replaceable: bool,
        at: i64,
        req: &Request,
    ) -> Result<()> {
        for rec in self.live_mendings()? {
            if rec.mender.as_deref() != Some(bead) {
                continue;
            }
            let batch = self.batch(&rec.row.batch_id)?;
            if batch.is_some_and(|(_, r)| ENDED.contains(&r.value.row.state)) {
                continue;
            }
            let kind = MendingEventKind::MenderLost { at, replaceable };
            self.mending_event(&rec.row, kind, "mending", at, req)?;
        }
        Ok(())
    }

    /// Binds the item filed for a failure to its row. A failure already RETURNED ends the item
    /// in the same step.
    pub fn bind_mender(
        &self,
        row: &MendingRow,
        bead: &str,
        at: i64,
        req: &Request,
    ) -> Result<Stepped> {
        let mut c = Cascade::new();
        let key = keys::mending(&row.key());
        let Some(mut cur) = c.get::<B, MendingRecord>(self, &key)? else {
            return Ok(Stepped::NoRow);
        };
        cur.mender = Some(bead.to_string());
        c.put(self, &key, &cur, &[])?;
        self.retire_mender(&mut c, &cur, at)?;
        self.commit_step(c, cur.row.state, &row.key(), "Bind", req)
    }

    /// Commits one step on the row at `key` under a part naming the row and the event, so two
    /// steps one call takes (close-ended's TriageEnded then Return, a sweep over many rows) are
    /// two requests, never a replay of the first.
    fn commit_step(
        &self,
        c: Cascade,
        state: MendingState,
        key: &str,
        event: &str,
        req: &Request,
    ) -> Result<Stepped> {
        let part = format!("mending/{key}/{event}");
        Ok(match self.commit(c, req, &part)? {
            Ran::Done { applied, .. } if applied.iter().all(|a| *a) => Stepped::Applied(state),
            _ => Stepped::LostRace,
        })
    }

    /// One event on the failure's row, CAS'd on it.
    pub fn mending_event(
        &self,
        row: &MendingRow,
        kind: MendingEventKind,
        actor: &str,
        at: i64,
        req: &Request,
    ) -> Result<Stepped> {
        let mut c = Cascade::new();
        let key = keys::mending(&row.key());
        let Some(cur) = c.get::<B, MendingRecord>(self, &key)? else {
            return Ok(Stepped::NoRow);
        };
        let evidence = serde_json::to_value(&kind).unwrap_or(Value::Null);
        match self.plan_mending(&mut c, &cur, &kind, evidence, actor, at)? {
            Ok(next) => self.commit_step(c, next.row.state, &row.key(), &kind_name(&kind), req),
            Err((audit, refusal)) => {
                self.refuse_audit(audit, refusal.clone(), req)?;
                Ok(Stepped::Refused(refusal))
            }
        }
    }

    /// A mend or carry refused before its machine saw it, audited on the row's log; the row stays.
    pub fn refuse_mend(
        &self,
        row: &MendingRow,
        event: &str,
        refusal: Refusal,
        actor: &str,
        at: i64,
        req: &Request,
    ) -> Result<()> {
        let from = row.state.as_str();
        let audit = Audit {
            event: event.into(),
            ..machine_audit(
                "mending",
                &row.key(),
                from,
                from,
                from,
                Some(&refusal),
                Value::String(format!("{refusal:?}")),
                actor,
                at,
            )
        };
        self.refuse_audit(audit, refusal, req).map(|_| ())
    }

    /// Opens pass 0's `merge:<bead>` row, WAITING, for a conflict the cut left to a mender. False
    /// when the row already stands.
    pub fn hold_merge(&self, batch: &str, bead: &str, at: i64, req: &Request) -> Result<bool> {
        let suite = mending::merge_suite(bead);
        if self.mending(batch, 0, &suite)?.is_some() {
            return Ok(false);
        }
        let row = MendingRecord::failed(batch, 0, &suite, at);
        let mut c = Cascade::new();
        c.put(self, &keys::mending(&row.row.key()), &row, &[])?;
        self.commit(c, req, &format!("mending/{batch}/hold/{bead}"))?;
        Ok(true)
    }

    /// A conflict resolution moved `bead`'s branch from `from` to `to` for `batch`: the move is
    /// a mend of pass 0 under suite `merge:<bead>`, and no failure row stands behind it. False
    /// when the same move is already recorded.
    pub fn record_resolution(
        &self,
        batch: &str,
        bead: &str,
        from: &str,
        to: &str,
        at: i64,
        req: &Request,
    ) -> Result<bool> {
        let already = self
            .mends_of(bead)?
            .iter()
            .any(|m| m.batch_id == batch && m.pass == 0 && m.from_tip == from && m.tip == to);
        if already {
            return Ok(false);
        }
        let mut c = Cascade::new();
        let planned_at = self.contract().head()?;
        let m = MendRecord {
            batch_id: batch.into(),
            pass: 0,
            suite: mending::merge_suite(bead),
            bead_id: bead.into(),
            from_tip: from.into(),
            tip: to.into(),
            checked: vec![],
            diagnosis: None,
            at,
            opened_at: at,
        };
        c.put(self, &keys::mend(bead, planned_at, 0), &m, &[])?;
        self.commit(c, req, &format!("mending/{batch}/resolved/{bead}"))?;
        Ok(true)
    }

    /// Each member's move recorded against the expired `row`, whose own record does not change.
    pub fn record_carry(
        &self,
        row: &MendingRow,
        moves: &[Move],
        actor: &str,
        at: i64,
        req: &Request,
    ) -> Result<Stepped> {
        let mut c = Cascade::new();
        let Some(cur) = c.get::<B, MendingRecord>(self, &keys::mending(&row.key()))? else {
            return Ok(Stepped::NoRow);
        };
        let state = cur.row.state;
        let members: Vec<String> = moves
            .iter()
            .map(|(b, f, t)| format!("{b}:{f}:{t}"))
            .collect();
        c.step(Audit {
            event: "Carried".into(),
            ..machine_audit(
                "mending",
                &row.key(),
                state.as_str(),
                state.as_str(),
                state.as_str(),
                None,
                serde_json::json!({ "Carried": { "at": at, "members": members } }),
                actor,
                at,
            )
        });
        let planned_at = self.contract().head()?;
        for (n, (bead, from, to)) in moves.iter().enumerate() {
            let why = format!(
                "expired mend: {to} taken from {bead}'s branch for {} pass {} {}",
                cur.row.batch_id, cur.row.pass, cur.row.suite
            );
            let m = MendRecord {
                batch_id: cur.row.batch_id.clone(),
                pass: cur.row.pass,
                suite: cur.row.suite.clone(),
                bead_id: bead.clone(),
                from_tip: from.clone(),
                tip: to.clone(),
                checked: vec![],
                diagnosis: Some(match &cur.row.diagnosis {
                    Some(d) => format!("{why}\n{d}"),
                    None => why,
                }),
                at,
                opened_at: at,
            };
            c.put(self, &keys::mend(bead, planned_at, n), &m, &[])?;
        }
        let event = format!("Carried/{}", members.join(","));
        self.commit_step(c, state, &row.key(), &event, req)
    }

    /// `Mended` on the row (`Return` when the answer also sends `returns` back), and each mended
    /// member's move recorded on its branch, in one txn.
    #[allow(clippy::too_many_arguments)]
    pub fn record_mend(
        &self,
        row: &MendingRow,
        moves: &[Move],
        checked: &[String],
        hand: Option<&HandFix>,
        report: Option<&MendReport>,
        returns: Option<(Vec<String>, String)>,
        actor: &str,
        at: i64,
        req: &Request,
    ) -> Result<Stepped> {
        let mut c = Cascade::new();
        let key = keys::mending(&row.key());
        let Some(mut cur) = c.get::<B, MendingRecord>(self, &key)? else {
            return Ok(Stepped::NoRow);
        };
        let mut evidence = serde_json::json!({ "Mended": {
            "hand": hand,
            "at": at,
            "members": moves.iter().map(|(b, f, t)| format!("{b}:{f}:{t}")).collect::<Vec<_>>(),
            "checked": checked,
        }});
        cur.row.report = report.cloned();
        let kind = match returns {
            Some((members, diagnosis)) => {
                evidence["Mended"]["returned"] = serde_json::json!(members);
                MendingEventKind::Return {
                    at,
                    diagnosis,
                    members,
                }
            }
            None => MendingEventKind::Mended { at },
        };
        let event = kind_name(&kind);
        let next = match self.plan_mending(&mut c, &cur, &kind, evidence, actor, at)? {
            Ok(next) => next,
            Err((audit, refusal)) => {
                self.refuse_audit(audit, refusal.clone(), req)?;
                return Ok(Stepped::Refused(refusal));
            }
        };
        let planned_at = self.contract().head()?;
        for (n, (bead, from, to)) in moves.iter().enumerate() {
            let m = MendRecord {
                batch_id: cur.row.batch_id.clone(),
                pass: cur.row.pass,
                suite: cur.row.suite.clone(),
                bead_id: bead.clone(),
                from_tip: from.clone(),
                tip: to.clone(),
                checked: checked.to_vec(),
                diagnosis: next.row.diagnosis.clone(),
                at,
                opened_at: at,
            };
            c.put(self, &keys::mend(bead, planned_at, n), &m, &[])?;
        }
        self.commit_step(c, next.row.state, &row.key(), &event, req)
    }
}

fn kind_name(kind: &MendingEventKind) -> String {
    crate::kind_name(&serde_json::to_value(kind).unwrap_or(Value::Null))
}

#[cfg(test)]
mod tests;
