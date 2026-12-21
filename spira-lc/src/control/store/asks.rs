//! The ask machine on the control store. `asks/<id>` holds an ask's state; its question is a
//! decision bead on the planning plane. Closing an ask lifts the ask hold on the work bead it
//! names in the same txn, so the two never disagree.

use lifecycle::ask::{self, AskEvent, AskEventKind, AskRow, AskState};
use lifecycle::bead::BeadEventKind;
use lifecycle::Refusal;
use serde::{Deserialize, Serialize};
use state_store::{Backend, Error, Object, Request, Result, Selector};

use super::rounds::{machine_audit, Cascade, Ran};
use super::{sub_request, Store};
use crate::control::keys;
use crate::control::records::{decode, encode};

/// An ask's state, as its machine keeps it, and when it opened and closed (display only).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AskRecord {
    #[serde(flatten)]
    pub row: AskRow,
    #[serde(default)]
    pub subject: Option<String>,
    pub opened_at: i64,
    #[serde(default)]
    pub closed_at: Option<i64>,
    /// How his answer was classed. An answer with none is a one-off with no reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class: Option<AskClass>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AskClass {
    /// The ruling his answer became.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub law: Option<String>,
    /// Why his answer does not generalise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub one_off: Option<String>,
    /// The ruling that had already answered the question.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub missed: Option<Miss>,
}

/// The closing agent's judgement: the ruling's text is kept to be read beside his words.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Miss {
    pub slug: String,
    pub ruling: String,
    /// The ruling already had a case.
    pub repeat: bool,
    /// The finder returned the ruling for this question.
    pub found: bool,
}

/// What [`Store::class_ask`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Classed {
    NoAsk,
    /// Only an answered ask is classed.
    NotAnswered(AskState),
    Done,
    LostRace,
}

/// What a close did.
#[derive(Clone, Debug, PartialEq)]
pub enum AskClose {
    NoAsk,
    /// The machine refused the exit; the refusal is audited.
    Refused(Refusal),
    Closed,
    /// The ask or its work bead moved between the read and the write.
    LostRace,
}

impl<B: Backend> Store<B> {
    /// Opens ask `id`. An ask that already exists is left as it is.
    pub fn create_ask(
        &self,
        id: &str,
        work_bead: Option<&str>,
        subject: Option<&str>,
        at: i64,
        req: &Request,
    ) -> Result<()> {
        let rec = AskRecord {
            row: AskRow::open(id, work_bead.map(str::to_string)),
            subject: subject.map(str::to_string),
            opened_at: at,
            closed_at: None,
            class: None,
        };
        let sub = sub_request(req, "create-ask", serde_json::Value::Null);
        match self
            .contract()
            .create(&keys::ask(id), Object::new(encode(&rec)?), &sub)
        {
            Ok(c) => {
                if let (false, Some(bridge)) = (c.existed, self.bridge.get()) {
                    // A replayed request also answers `existed: false`, and its ask may have closed.
                    // The create has committed, so a failed read must not refuse it.
                    match self.ask(id) {
                        Ok(a) if a.as_ref().is_some_and(|a| a.row.state == AskState::Open) => {
                            bridge.ask_opened(c.mod_rev.main, &rec)
                        }
                        Ok(_) => {}
                        Err(e) => eprintln!("spira-lc serve: ask {id} is not published: {e}"),
                    }
                }
                Ok(())
            }
            Err(Error::Conflict { .. }) => Ok(()),
            Err(e) => Err(e),
        }
    }

    pub fn ask(&self, id: &str) -> Result<Option<AskRecord>> {
        Ok(self.read(&keys::ask(id), None)?.map(|(r, _)| r.value))
    }

    /// Replaces how ask `id`'s answer is classed. His words, state and close time stay, and law
    /// keeps a miss already counted; only a one-off says there was none.
    pub fn class_ask(&self, id: &str, class: AskClass, req: &Request) -> Result<Classed> {
        let key = keys::ask(id);
        let mut c = Cascade::new();
        let Some(mut rec) = c.get::<B, AskRecord>(self, &key)? else {
            return Ok(Classed::NoAsk);
        };
        if rec.row.state != AskState::Answered {
            return Ok(Classed::NotAnswered(rec.row.state));
        }
        let mut class = class;
        if class.law.is_some() {
            class.missed = rec.class.and_then(|c| c.missed);
        }
        rec.class = Some(class);
        c.put(self, &key, &rec, &[])?;
        let sub = sub_request(req, "class-ask", encode(&rec)?);
        Ok(match self.contract().txn(&c.txn(), &sub)?.succeeded {
            true => Classed::Done,
            false => Classed::LostRace,
        })
    }

    /// Every ask, from one snapshot, in id order.
    pub fn asks(&self) -> Result<Vec<AskRecord>> {
        let (items, _) = self.contract().list(&[keys::ASKS], &Selector::Everything)?;
        items
            .iter()
            .filter(|i| keys::id_of(keys::ASKS, &i.key).is_some())
            .map(|i| decode(&i.key, &i.value))
            .collect()
    }

    /// The asks among `ids` the store holds, from one snapshot: a read by key.
    pub fn asks_named(&self, ids: &[String]) -> Result<Vec<AskRecord>> {
        let rev = self.contract().head()?;
        let mut out = Vec::new();
        for chunk in ids.chunks(200) {
            let owned: Vec<String> = chunk.iter().map(|i| keys::ask(i)).collect();
            let refs: Vec<&str> = owned.iter().map(String::as_str).collect();
            for i in self
                .contract()
                .get_many_at(&refs, rev)?
                .into_iter()
                .flatten()
            {
                out.push(decode(&i.key, &i.value)?);
            }
        }
        Ok(out)
    }

    /// Every ask in `state`, from one snapshot, in id order: a read of the state index.
    pub fn asks_in(&self, state: AskState) -> Result<Vec<AskRecord>> {
        self.records_in_state(keys::ASKS, &state)
    }

    /// The answered asks still owed their follow-through duty, in id order.
    pub fn ask_duties_owed(&self) -> Result<Vec<String>> {
        self.owed_under(keys::ASK_DUTY_OWED)
    }

    /// The answered asks whose item does not yet hold the answer note, in id order.
    pub fn ask_notes_owed(&self) -> Result<Vec<String>> {
        self.owed_under(keys::ASK_NOTE_OWED)
    }

    /// Ask `id`'s item holds its note: nothing more is owed.
    pub fn settle_ask_note(&self, id: &str, req: &Request) -> Result<()> {
        self.contract()
            .delete(&keys::ask_note_owed(id), None, req)?;
        Ok(())
    }

    fn owed_under(&self, prefix: &str) -> Result<Vec<String>> {
        let (items, _) = self.contract().list(&[prefix], &Selector::Everything)?;
        Ok(items
            .iter()
            .filter_map(|i| keys::id_of(prefix, &i.key).map(str::to_string))
            .collect())
    }

    /// Closes ask `id` by `kind`, and lifts the ask hold on its work bead: a `Reply` carrying
    /// `message_id` for an answer, `AskWithdrawn` for any other exit. A work bead with no
    /// record, or whose machine will not take the lift, is nothing to lift.
    pub fn close_ask(
        &self,
        id: &str,
        kind: AskEventKind,
        actor: &str,
        message_id: &str,
        at: i64,
        req: &Request,
    ) -> Result<AskClose> {
        match self.plan_close_ask(id, kind, actor, message_id, at, req)? {
            Ok(planned) => self.commit_close(planned, req),
            Err(done) => Ok(done),
        }
    }

    /// Commits a planned close: `LostRace` when the ask or its work bead moved since its read.
    fn commit_close(&self, (c, closed): (Cascade, AskRecord), req: &Request) -> Result<AskClose> {
        Ok(match self.commit(c, req, "close-ask")? {
            Ran::Done { rev, applied } if applied.iter().all(|a| *a) => {
                if let Some(bridge) = self.bridge.get() {
                    bridge.ask_closed(rev, &closed);
                }
                AskClose::Closed
            }
            _ => AskClose::LostRace,
        })
    }

    /// The close as one cascade and the record it writes, or what ended it before anything was
    /// planned.
    fn plan_close_ask(
        &self,
        id: &str,
        kind: AskEventKind,
        actor: &str,
        message_id: &str,
        at: i64,
        req: &Request,
    ) -> Result<std::result::Result<(Cascade, AskRecord), AskClose>> {
        let key = keys::ask(id);
        let mut c = Cascade::new();
        let Some(mut rec) = c.get::<B, AskRecord>(self, &key)? else {
            return Ok(Err(AskClose::NoAsk));
        };
        let ev = AskEvent {
            expect: rec.row.state,
            version: rec.row.version,
            kind: kind.clone(),
            actor: actor.into(),
        };
        let out = ask::apply(&rec.row, &ev);
        let evidence = serde_json::to_value(&kind).unwrap_or_default();
        let from = rec.row.state.as_str();
        let audit = |to: &str, r: Option<&Refusal>| {
            machine_audit("ask", id, from, from, to, r, evidence.clone(), actor, at)
        };
        if !out.applied {
            let refusal = out
                .refusal
                .unwrap_or(Refusal::Terminal { state: from.into() });
            self.refuse_audit(audit(from, Some(&refusal)), refusal.clone(), req)?;
            return Ok(Err(AskClose::Refused(refusal)));
        }
        c.step(audit(out.row.state.as_str(), None));
        let lift = match out.row.state {
            AskState::Answered => BeadEventKind::Reply {
                message_id: message_id.into(),
            },
            _ => BeadEventKind::AskWithdrawn,
        };
        let work = rec.row.work_bead.clone();
        rec.row = out.row;
        rec.closed_at = Some(at);
        c.put(self, &key, &rec, &[])?;
        if rec.row.state == AskState::Answered {
            c.put(
                self,
                &keys::ask_duty_owed(id),
                &serde_json::Value::Null,
                &[],
            )?;
        }
        if let Some(w) = work {
            if rec.row.state == AskState::Answered {
                c.put(
                    self,
                    &keys::ask_note_owed(id),
                    &serde_json::Value::Null,
                    &[],
                )?;
            }
            let _ = self.bead_step(&mut c, &w, lift, actor, at)?;
        }
        Ok(Ok((c, rec)))
    }
}

#[cfg(test)]
mod tests;
