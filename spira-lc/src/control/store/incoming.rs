//! The incoming hold: while the switch is on, the txn that makes a row READY or SUBMITTED also
//! holds it. That txn compares the switch as it read it, so none that commits after the switch
//! was set can miss it. `incoming-held/<id>` keeps the exact hold the switch raised: a release
//! lifts a row only while its standing manual hold is still that one.

use lifecycle::bead::{self, BeadEvent, BeadEventKind, HoldKind, LifecycleRow, ManualHold};
use lifecycle::reason::HoldCause;
use serde::{Deserialize, Serialize};
use spira_store::incoming_hold::{Lift, Switch};
use state_store::{Backend, Compare, Error, Item, Object, Request, Result, Txn};

use super::{audit, object_like, sub_request, Outcome, Read, Store, MERGE_ATTEMPTS};
use crate::control::keys;
use crate::control::records::{decode, encode, Audit, LifecycleRecord};

/// Marked ids one `show` reads.
pub(crate) const MARKED_PAGE: usize = super::RECORD_CHUNK;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Marker {
    /// The `create_rev` of the switch that placed the hold.
    switch: u64,
    hold: ManualHold,
}

impl Marker {
    fn stands_on(&self, row: &LifecycleRow) -> bool {
        !row.state.is_terminal() && row.manual_hold.as_ref() == Some(&self.hold)
    }
}

/// Ids each with whether its hold still stands, and the id the next page follows.
type MarkedPage = (Vec<(String, bool)>, Option<String>);

/// A row as the switch holds it, with what the same txn must also record.
pub(super) struct Held {
    pub row: LifecycleRow,
    pub audit: Audit,
    marker: Marker,
}

impl Held {
    pub fn mark(&self, t: Txn, id: &str) -> Result<Txn> {
        let marker =
            Object::new(encode(&self.marker)?).with_owners(&[keys::lifecycle(id).as_str()]);
        Ok(t.put(&keys::incoming_held(id), marker))
    }
}

/// `row` held by `switch`, through the machine, with the switch's owner as the actor.
pub(super) fn hold(row: &LifecycleRow, switch: &Read<Switch>, at: i64) -> Result<Held> {
    let s = &switch.value;
    let detail = format!(
        "{}{} incoming hold ({}); lift with: world release-incoming",
        crate::callers::REVIEW_BY_PREFIX,
        s.review_by,
        s.why
    );
    let ev = BeadEvent {
        expect: row.state,
        version: row.version,
        kind: BeadEventKind::Hold {
            kind: HoldKind::Manual,
            cause: HoldCause::Sequencing,
            detail: Some(detail),
        },
        actor: s.owner.clone(),
        at: Some(at),
    };
    let out = bead::apply(row, &ev);
    let (true, Some(raised)) = (out.applied, out.row.manual_hold.clone()) else {
        return Err(Error::Backend(format!(
            "{}: the incoming hold was refused: {:?}",
            row.bead_id, out.refusal
        )));
    };
    Ok(Held {
        audit: audit(&row.bead_id, &ev, row.state, out.row.state, None),
        marker: Marker {
            switch: switch.create_rev.main,
            hold: raised,
        },
        row: out.row,
    })
}

/// The compare that holds while the switch is still as `read` found it, off included.
pub(super) fn unmoved(read: Option<&Read<Switch>>) -> Compare {
    Compare::ModRev(keys::INCOMING_SWITCH.into(), read.map(|s| s.mod_rev))
}

impl<B: Backend> Store<B> {
    pub fn incoming_switch(&self) -> Result<Option<Read<Switch>>> {
        Ok(self
            .read::<Switch>(keys::INCOMING_SWITCH, None)?
            .map(|(r, _)| r))
    }

    /// Turns the switch on. `Some` is the switch already on, left as it is.
    pub fn set_incoming(&self, switch: &Switch, req: &Request) -> Result<Option<Switch>> {
        let t = Txn::new()
            .when(unmoved(None))
            .put(keys::INCOMING_SWITCH, Object::new(encode(switch)?));
        if self
            .contract
            .txn(&t, &sub_request(req, "set", Default::default()))?
            .succeeded
        {
            return Ok(None);
        }
        match self.incoming_switch()? {
            Some(on) => Ok(Some(on.value)),
            None => Err(Error::Backend("the switch moved while being set".into())),
        }
    }

    /// Turns the switch off, answering what it was; the holds it placed stay for [`Self::lift_incoming`].
    pub fn clear_incoming(&self, req: &Request) -> Result<Option<Switch>> {
        let Some(on) = self.incoming_switch()? else {
            return Ok(None);
        };
        let t = Txn::new()
            .when(unmoved(Some(&on)))
            .delete(keys::INCOMING_SWITCH);
        if !self
            .contract
            .txn(&t, &sub_request(req, "off", Default::default()))?
            .succeeded
        {
            return Err(Error::Backend(
                "the switch moved while being turned off".into(),
            ));
        }
        Ok(Some(on.value))
    }

    /// One page of the unsettled holds the switch placed, by id after `after`.
    pub fn incoming_marked(&self, after: Option<&str>) -> Result<MarkedPage> {
        let rev = self.contract.head()?;
        let after = after.map(keys::incoming_held);
        let page =
            self.contract
                .range_at(keys::INCOMING_HELD, after.as_deref(), MARKED_PAGE, rev)?;
        let mut marked = Vec::new();
        for item in &page {
            if let Some(id) = keys::id_of(keys::INCOMING_HELD, &item.key) {
                marked.push((id.to_string(), decode::<Marker>(&item.key, &item.value)?));
            }
        }
        let rows: Vec<String> = marked.iter().map(|(id, _)| keys::lifecycle(id)).collect();
        let rows: Vec<&str> = rows.iter().map(String::as_str).collect();
        let items = self.contract.get_many_at(&rows, rev)?;
        let next = (page.len() == MARKED_PAGE)
            .then(|| marked.last().map(|(id, _)| id.clone()))
            .flatten();
        let mut out = Vec::with_capacity(marked.len());
        for ((id, marker), item) in marked.into_iter().zip(items) {
            let stands = match item {
                Some(i) => marker.stands_on(&decode::<LifecycleRecord>(&i.key, &i.value)?.row),
                None => false,
            };
            out.push((id, stands));
        }
        Ok((out, next))
    }

    /// Settles the hold the switch placed on `id`: unheld when it still stands as placed, left
    /// otherwise. Its marker goes either way.
    pub fn lift_incoming(&self, id: &str, actor: &str, at: i64, req: &Request) -> Result<Lift> {
        let marker_key = keys::incoming_held(id);
        let left = |why: &str| Lift::Left { why: why.into() };
        for attempt in 0..MERGE_ATTEMPTS {
            let Some((marker, _)) = self.read::<Marker>(&marker_key, None)? else {
                return Ok(left("the incoming hold has no hold of its own on it"));
            };
            if self
                .incoming_switch()?
                .is_some_and(|s| s.create_rev.main == marker.value.switch)
            {
                return Ok(left("the incoming hold that placed it is still on"));
            }
            let sub = format!("lift/{attempt}");
            let forget = Txn::new()
                .when(Compare::ModRev(marker_key.clone(), Some(marker.mod_rev)))
                .delete(&marker_key);
            let key = keys::lifecycle(id);
            let Some((cur, item)) = self.read::<LifecycleRecord>(&key, None)? else {
                self.contract
                    .txn(&forget, &sub_request(req, &sub, Default::default()))?;
                return Ok(left("it has no lifecycle row"));
            };
            let row = &cur.value.row;
            if !marker.value.stands_on(row) {
                let why = if row.state.is_terminal() {
                    format!("gone {}", row.state.as_str())
                } else if row.manual_hold.is_none() {
                    "unheld by hand".into()
                } else {
                    "re-held by hand; that hold stays".into()
                };
                self.contract
                    .txn(&forget, &sub_request(req, &sub, Default::default()))?;
                return Ok(left(&why));
            }
            let ev = BeadEvent {
                expect: row.state,
                version: row.version,
                kind: BeadEventKind::Unhold {
                    kind: HoldKind::Manual,
                    break_glass: Default::default(),
                },
                actor: actor.into(),
                at: Some(at),
            };
            let out = bead::apply(row, &ev);
            if !out.applied {
                return Err(Error::Backend(format!(
                    "the unhold was refused: {:?}",
                    out.refusal
                )));
            }
            let next = self.next_record(&ev, &cur, out.row);
            let (applied, lost) = self.audits(id, &ev, &cur.value, &next);
            let t = forget
                .when(Compare::ModRev(key.clone(), Some(cur.mod_rev)))
                .put(&key, object_like(&item, encode(&next)?));
            let t = self.gated(t, id, Some(&cur.value), &next)?;
            if self.audited_txn(t, &applied, &[lost], req, &sub)?.succeeded {
                return Ok(Lift::Lifted);
            }
        }
        Err(Error::Backend(format!(
            "lost {MERGE_ATTEMPTS} races in a row"
        )))
    }

    /// The Promote transition's write, holding the row in the same txn while the switch is on.
    pub(super) fn write_promoted(
        &self,
        id: &str,
        ev: &BeadEvent,
        cur: &Read<LifecycleRecord>,
        item: &Item,
        promoted: LifecycleRow,
        req: &Request,
    ) -> Result<Outcome> {
        let key = keys::lifecycle(id);
        for attempt in 0..MERGE_ATTEMPTS {
            let switch = self.incoming_switch()?;
            let held = switch
                .as_ref()
                .map(|s| hold(&promoted, s, ev.at.unwrap_or_default()))
                .transpose()?;
            let row = held
                .as_ref()
                .map_or_else(|| promoted.clone(), |h| h.row.clone());
            let next = self.next_record(ev, cur, row);
            let ([promote], lost) = self.audits(id, ev, &cur.value, &next);
            let mut applied = vec![promote];
            let mut t = Txn::new()
                .when(Compare::ModRev(key.clone(), Some(cur.mod_rev)))
                .when(unmoved(switch.as_ref()))
                .put(&key, object_like(item, encode(&next)?));
            if let Some(held) = held {
                t = held.mark(t, id)?;
                applied.push(held.audit);
            }
            let t = self.gated(t, id, Some(&cur.value), &next)?;
            // No refusal rides on the compare: only a moved record is a lost race.
            let r = self.audited_txn(t, &applied, &[], req, &super::apply_part(attempt))?;
            if r.succeeded {
                let record = self.record_at(id, r.rev)?.map_or(next, |r| r.value);
                return Ok(Outcome::Applied {
                    rev: r.rev,
                    record: Box::new(record),
                });
            }
            if self.contract.get(&key)?.map(|i| i.mod_rev) != Some(cur.mod_rev) {
                let r = self.audited_txn(Txn::new(), &[lost], &[], req, "lost")?;
                return Ok(Outcome::LostRace { rev: r.rev });
            }
        }
        Ok(Outcome::LostRace {
            rev: self.contract.head()?,
        })
    }

    /// `rec` as it would read had the switch never held it.
    pub(super) fn without_incoming_hold(&self, rec: &LifecycleRecord) -> Result<LifecycleRecord> {
        let mut out = rec.clone();
        let marker = self.read::<Marker>(&keys::incoming_held(&rec.row.bead_id), None)?;
        if marker.is_some_and(|(m, _)| m.value.stands_on(&rec.row)) {
            out.row.holds.remove(&HoldKind::Manual);
            out.row.manual_hold = None;
            out.row.reason = None;
            out.row.version = out.row.version.saturating_sub(1);
        }
        Ok(out)
    }
}
