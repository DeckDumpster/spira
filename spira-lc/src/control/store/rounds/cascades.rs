//! The round's cascades past the cut: abandon, eject, stage and promote, and the
//! orphan sweep built on abandon. Each is one txn planned on a [`Cascade`], so a member that
//! moved since its read writes nothing anywhere.

use std::collections::{BTreeMap, BTreeSet};

use lifecycle::batch::{BatchEvent, BatchEventKind, BatchRow, BatchState};
use lifecycle::bead::{BeadEventKind, BeadState};
use lifecycle::delivery::{DeliveryEventKind, DeliveryRow, Mode};
use lifecycle::reason::ReturnedReason;
use state_store::{Backend, Request, Result};

use super::{cannot_tell, over_cap, refused, Cascade, Cut, Planned, Ran, Store};
use crate::control::keys;
use crate::control::records::{BatchRecord, LifecycleRecord, Member};

/// The members a cascade carried out of the round as collateral: `(dependent, the member it
/// was stacked on)`.
pub type Withdrawn = Vec<(String, String)>;

/// What the orphan sweep found, and with `apply`, what it did.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Orphans {
    pub orphans: Vec<String>,
    pub phantom_batches: Vec<String>,
    pub abandoned: Vec<String>,
    pub requeued: Vec<String>,
    pub failed: Vec<String>,
    /// Rounds that never began but whose holder's lease is live: theirs, not the sweep's.
    pub leased: Vec<String>,
    /// Rounds that never began on the record but whose leg unit or round-vm process is live.
    pub running: Vec<String>,
    /// The repo of each round in `phantom_batches`, for the caller's process probe: a dry run
    /// (no live set) lists every round the probe must be asked about.
    pub repos: std::collections::BTreeMap<String, String>,
}

const NEVER_BEGAN_CHECKED: &str =
    "no PR, run, pass, phase, ejected member or live leg unit or round-vm process";

const FINISHED: [BatchState; 3] = [
    BatchState::Landed,
    BatchState::Settled,
    BatchState::Abandoned,
];

/// The red the round's last judged pass reported when no member was ejected for it, named by round,
/// pass and failing checks: the cause each member's tip carries out of the round.
fn last_pass_red_cause(rec: &BatchRecord) -> Option<String> {
    let events: Vec<serde_json::Value> = rec
        .batch_events
        .as_ref()
        .and_then(|b| b.get("fetched"))
        .and_then(|f| f.as_array())
        .cloned()
        .unwrap_or_default();
    let (passes, _) = crate::passes::fold(&events);
    let p = passes
        .iter()
        .rev()
        .find(|p| matches!(p["verdict"].as_str(), Some("red" | "green")))
        .filter(|p| p["verdict"] == "red" && p["ejects"] == 0)?;
    let suites: Vec<&str> = p["red_suites"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s.as_str())
        .collect();
    Some(format!(
        "round {} pass {}: {}",
        rec.row.batch_id,
        p["n"],
        suites.join(",")
    ))
}

fn pairs(members: &[Member]) -> Vec<(String, String)> {
    members
        .iter()
        .map(|m| (m.bead_id.clone(), m.tip.clone()))
        .collect()
}

impl<B: Backend> Store<B> {
    /// The round `id` read into `c`, so the cascade compares it; `None` when there is none.
    fn round(&self, c: &mut Cascade, id: &str) -> Result<Option<(String, BatchRecord)>> {
        let Some((key, _)) = self.batch(id)? else {
            return Ok(None);
        };
        Ok(c.get::<B, BatchRecord>(self, &key)?.map(|r| (key, r)))
    }

    /// `ev` on the round, or the audited refusal that ends the verb.
    fn round_step(
        &self,
        c: &mut Cascade,
        key: &str,
        rec: &BatchRecord,
        ev: &BatchEvent,
        at: i64,
        req: &Request,
    ) -> Result<std::result::Result<BatchRecord, Planned>> {
        match self.batch_step(c, key, rec, ev, at)? {
            Ok(next) => Ok(Ok(next)),
            Err((audit, refusal)) => Ok(Err(Planned::Ran(self.refuse_audit(audit, refusal, req)?))),
        }
    }

    /// A member leaving its delivery: the delivery's exit and the record's, each taken only
    /// where its machine takes it, so a member already out moves nothing.
    fn exit(
        &self,
        c: &mut Cascade,
        id: &str,
        kind: DeliveryEventKind,
        red: Option<&str>,
        actor: &str,
        at: i64,
    ) -> Result<()> {
        let bead_kind = match &kind {
            DeliveryEventKind::Returned { reason } => BeadEventKind::Returned { reason: *reason },
            DeliveryEventKind::Requeued { tip } => BeadEventKind::Requeued {
                tip: tip.clone(),
                red: red.is_some(),
                cause: red.map(str::to_string),
            },
            other => {
                return Err(state_store::Error::Backend(format!(
                    "{id}: {other:?} is not an exit a round's cascade takes"
                )))
            }
        };
        if let Some(d) = c.get::<B, DeliveryRow>(self, &keys::delivery(id))? {
            self.delivery_step(c, id, &d, kind, actor, at)?;
        }
        let _ = self.bead_step(c, id, bead_kind, actor, at)?;
        Ok(())
    }

    /// Whether the record's last applied `Returned` follows its last `Deliver`: the queue
    /// ejected it from this delivery, whatever its record and delivery say now.
    fn returned_since_delivery(&self, id: &str) -> Result<bool> {
        let applied: Vec<String> = self
            .history(id, Some("bead"))?
            .into_iter()
            .filter(|c| c.audit.applied)
            .map(|c| c.audit.event)
            .collect();
        let last = |e: &str| applied.iter().rposition(|x| x == e);
        Ok(match (last("Returned"), last("Deliver")) {
            (Some(r), Some(d)) => r > d,
            (Some(_), None) => true,
            (None, _) => false,
        })
    }

    /// A released member's exit: an ejected one keeps its verdict, any other goes back to where
    /// it entered delivery.
    fn release_kind(&self, id: &str, tip: String) -> Result<DeliveryEventKind> {
        Ok(if self.returned_since_delivery(id)? {
            DeliveryEventKind::Returned {
                reason: ReturnedReason::BatchEjectedRed,
            }
        } else {
            DeliveryEventKind::Requeued { tip }
        })
    }

    /// The round's members stacked on any of `roots`, transitively, by declared stack or by
    /// branch containment; the roots themselves are never among them.
    fn stacked_dependents(
        &self,
        c: &mut Cascade,
        rec: &BatchRecord,
        roots: &[String],
    ) -> Result<Withdrawn> {
        let members = pairs(&rec.members);
        let tips: BTreeMap<String, String> = members.iter().cloned().collect();
        let mut stacks = Vec::new();
        for (id, _) in &members {
            if let Some(r) = c.get::<B, LifecycleRecord>(self, &keys::lifecycle(id))? {
                stacks.push((id.clone(), r.row));
            }
        }
        let contained = crate::cutover::branch_containment(self, &rec.row, &members);
        Ok(crate::cutover::stacked_dependents_from(
            &stacks, &tips, &contained, roots,
        ))
    }

    /// Each dependent returned as collateral, its audits naming the member it followed out.
    fn withdraw(&self, c: &mut Cascade, withdrawn: &Withdrawn, actor: &str, at: i64) -> Result<()> {
        for (id, prereq) in withdrawn {
            let kind = DeliveryEventKind::Returned {
                reason: ReturnedReason::BaseWithdrawn,
            };
            self.exit(c, id, kind, None, actor, at)?;
            c.name_prerequisite(id, prereq);
        }
        Ok(())
    }

    /// The SUBMITTED and CERTIFIED rows whose stacks name `prereq` at `tip`, and the rows
    /// stacked on those after them, each sent to REWORK as `BaseWithdrawn`. Nothing to plan is
    /// a `Done` with no steps.
    pub fn plan_base_withdrawn(
        &self,
        prereq: &str,
        tip: &str,
        actor: &str,
        at: i64,
    ) -> Result<Planned> {
        let rev = self.contract().head()?;
        let waiting = self.records_page(
            rev,
            Some(&[BeadState::Submitted, BeadState::Certified]),
            None,
            None,
            None,
            |_| true,
        )?;
        let mut c = Cascade::new();
        let mut gone = vec![(prereq.to_string(), tip.to_string())];
        while let Some((id, tip)) = gone.pop() {
            for dep in waiting.iter().map(|r| &r.value.row) {
                if dep.stack.get(&id) != Some(&tip) {
                    continue;
                }
                let kind = BeadEventKind::BaseWithdrawn {
                    prereq: id.clone(),
                    tip: tip.clone(),
                };
                if self
                    .bead_step(&mut c, &dep.bead_id, kind, actor, at)?
                    .is_ok()
                {
                    gone.extend(dep.tip.iter().map(|t| (dep.bead_id.clone(), t.clone())));
                }
            }
        }
        Ok(if c.steps() == 0 {
            Planned::Ran(Ran::Done {
                rev,
                applied: vec![],
            })
        } else {
            Planned::Cascade(c)
        })
    }

    /// The red the round `id` was delivered in reported at `tip`, if its last pass was red and
    /// unattributed and the round held `id` at that tip.
    fn red_of_round_holding(&self, id: &str, tip: &str) -> Result<Option<String>> {
        let Some(round) = self.delivery(id)?.and_then(|d| d.value.batch_id) else {
            return Ok(None);
        };
        let Some((_, rec)) = self.batch(&round)? else {
            return Ok(None);
        };
        let held = rec
            .value
            .members
            .iter()
            .any(|m| m.bead_id == id && m.tip == tip);
        Ok(held.then(|| last_pass_red_cause(&rec.value)).flatten())
    }

    /// `abandon-batch`: `Abandon` on the round and every member released.
    pub fn plan_abandon(
        &self,
        id: &str,
        ev: &BatchEvent,
        at: i64,
        req: &Request,
    ) -> Result<Planned> {
        let mut c = Cascade::new();
        let Some((key, rec)) = self.round(&mut c, id)? else {
            return Ok(cannot_tell(format!("abandon-batch: no batch row for {id}")));
        };
        if let Err(early) = self.round_step(&mut c, &key, &rec, ev, at, req)? {
            return Ok(early);
        }
        let uncharged = matches!(
            ev.kind,
            BatchEventKind::Abandon {
                uncharged: true,
                ..
            }
        );
        let red = last_pass_red_cause(&rec).filter(|_| !uncharged);
        for m in &rec.members {
            let kind = self.release_kind(&m.bead_id, m.tip.clone())?;
            self.exit(&mut c, &m.bead_id, kind, red.as_deref(), &ev.actor, at)?;
            if let BatchEventKind::Abandon { reason, .. } = &ev.kind {
                c.note_released(&m.bead_id, reason);
            }
        }
        Ok(Planned::Cascade(c))
    }

    /// `eject-member`: `Eject` on the round, the member requeued, and every member stacked on
    /// it returned as collateral.
    pub fn plan_eject(
        &self,
        id: &str,
        bead: &str,
        ev: &BatchEvent,
        at: i64,
        req: &Request,
    ) -> Result<(Planned, Withdrawn)> {
        let mut c = Cascade::new();
        let Some((key, rec)) = self.round(&mut c, id)? else {
            return Ok((
                cannot_tell(format!("eject-member: no batch row for {id}")),
                vec![],
            ));
        };
        let Some(tip) = rec
            .members
            .iter()
            .find(|m| m.bead_id == bead)
            .map(|m| m.tip.clone())
        else {
            return Ok((
                cannot_tell(format!("eject-member: {bead} is not a member of {id}")),
                vec![],
            ));
        };
        if let Err(early) = self.round_step(&mut c, &key, &rec, ev, at, req)? {
            return Ok((early, vec![]));
        }
        let withdrawn = self.stacked_dependents(&mut c, &rec, &[bead.to_string()])?;
        self.exit(
            &mut c,
            bead,
            DeliveryEventKind::Requeued { tip },
            None,
            &ev.actor,
            at,
        )?;
        self.withdraw(&mut c, &withdrawn, &ev.actor, at)?;
        Ok((Planned::Cascade(c), withdrawn))
    }

    /// `stage`: a round born STAGED behind `cut.parent`, its members recorded at their tips
    /// and not yet delivered. One flag: whether the birth committed.
    pub fn stage(&self, cut: &Cut, req: &Request) -> Result<Ran> {
        if let Some(Planned::Ran(over)) = over_cap("stage", cut.members.len()) {
            return Ok(over);
        }
        let mut c = Cascade::new();
        let Some(key) = self.new_round(&mut c, cut.repo, cut.batch_id)? else {
            return Ok(Ran::Turned(super::Turned::CannotTell(format!(
                "stage: a batch row for {} already exists",
                cut.batch_id
            ))));
        };
        if let Err(Planned::Ran(early)) = self.admit_records(&mut c, cut.members)? {
            return Ok(early);
        }
        let parent = cut.parent.unwrap_or_default();
        let rec = BatchRecord {
            row: BatchRow::staged(cut.batch_id, cut.repo, cut.head, cut.base, parent),
            members: cut
                .members
                .iter()
                .map(|(id, tip)| Member {
                    bead_id: id.clone(),
                    tip: tip.clone(),
                })
                .collect(),
            opened_at: cut.at,
            round: Default::default(),
            batch_events: None,
        };
        self.put_round(&mut c, &key, &rec)?;
        let r = self.audited_txn(c.txn(), &[], &[], req, "stage")?;
        Ok(Ran::Done {
            rev: r.rev,
            applied: vec![r.succeeded],
        })
    }

    /// `promote`: STAGED to OPEN at `head` and `base`, and every staged member, still at its
    /// staged tip, delivered into the round as a cut delivers it.
    #[allow(clippy::too_many_arguments)]
    pub fn plan_promote(
        &self,
        id: &str,
        head: &str,
        base: &str,
        actor: &str,
        at: i64,
        req: &Request,
    ) -> Result<Planned> {
        let mut c = Cascade::new();
        let Some((key, rec)) = self.round(&mut c, id)? else {
            return Ok(cannot_tell(format!("promote: no batch row for {id}")));
        };
        if rec.row.state != BatchState::Staged {
            return Ok(refused(format!(
                "refused: {id} is {} not STAGED",
                rec.row.state.as_str()
            )));
        }
        let members = pairs(&rec.members);
        let deliveries = match self.admitted(&mut c, &members)? {
            Ok(d) => d,
            Err(early) => return Ok(early),
        };
        let ev = BatchEvent {
            expect: BatchState::Staged,
            version: rec.row.version,
            kind: BatchEventKind::Promote {
                head: head.into(),
                base: base.into(),
            },
            actor: actor.into(),
        };
        let mut next = match self.round_step(&mut c, &key, &rec, &ev, at, req)? {
            Ok(n) => n,
            Err(early) => return Ok(early),
        };
        if let Err(early) = self.plan_members(
            &mut c,
            &mut next.row,
            &members,
            &deliveries,
            actor,
            at,
            "promote",
        )? {
            return Ok(early);
        }
        c.put(self, &key, &next, &[])?;
        Ok(Planned::Cascade(c))
    }

    /// `requeue-orphans`: records IN_DELIVERY that no unfinished round names, and the members of
    /// a round that opened and never began (OPEN, no run, pass or phase, cut more than
    /// `stale_secs` before `now`); a round with a recorded run, pass, phase or
    /// PR (in its queue fields) is begun, listed `running`. With `apply`, each such round is abandoned and each other
    /// orphan released in its own txn. A delivery live outside a round is no orphan, and a round
    /// whose lease is live is its holder's: it is listed `leased` and left alone. `live` names
    /// the rounds the caller saw a leg unit or round-vm process running for, which the store
    /// cannot see: each is begun, listed `running` and left alone.
    pub fn requeue_orphans(
        &self,
        actor: &str,
        apply: bool,
        stale_secs: i64,
        now: i64,
        live: &BTreeSet<String>,
        req: &Request,
    ) -> Result<Orphans> {
        self.requeue_orphans_only(actor, apply, stale_secs, now, live, None, req)
    }

    /// As [`Self::requeue_orphans`], with `only` limiting what `apply` acts on to that bead and
    /// the never-begun rounds that hold it; the answer still lists every orphan.
    #[allow(clippy::too_many_arguments)]
    pub fn requeue_orphans_only(
        &self,
        actor: &str,
        apply: bool,
        stale_secs: i64,
        now: i64,
        live: &BTreeSet<String>,
        only: Option<&str>,
        req: &Request,
    ) -> Result<Orphans> {
        let records = self.in_state(BeadState::InDelivery)?;
        let rounds = self.open_batches()?;
        let named: BTreeSet<&str> = rounds
            .iter()
            .filter(|(_, r)| !FINISHED.contains(&r.value.row.state))
            .flat_map(|(_, r)| r.value.members.iter().map(|m| m.bead_id.as_str()))
            .collect();
        let mut out = Orphans::default();
        for r in &records {
            let row = &r.value.row;
            if row.state != BeadState::InDelivery || named.contains(row.bead_id.as_str()) {
                continue;
            }
            let live_elsewhere = self
                .delivery(&row.bead_id)?
                .is_some_and(|d| d.value.mode != Mode::Queue && !d.value.state.is_terminal());
            if !live_elsewhere {
                out.orphans.push(row.bead_id.clone());
            }
        }
        let never_began: Vec<(&String, &BatchRecord)> = rounds
            .iter()
            .map(|(k, r)| (k, &r.value))
            .filter(|(_, r)| {
                let row = &r.row;
                row.state == BatchState::Open && r.opened_at < now - stale_secs
            })
            .collect();
        let mut phantoms: Vec<&BatchRecord> = Vec::new();
        for (key, r) in never_began {
            if self.has_ejected_member(r)? {
                continue;
            }
            let row = &r.row;
            let recorded = row.run.is_some()
                || row.pass != 0
                || row.phase.is_some()
                || r.round.get("pr").is_some_and(|pr| !pr.is_empty());
            if live.contains(&row.batch_id) || recorded {
                out.running.push(r.row.batch_id.clone());
            } else if self.round_leased(key)? {
                out.leased.push(r.row.batch_id.clone());
            } else {
                phantoms.push(r);
            }
        }
        out.leased.sort();
        out.running.sort();
        phantoms.sort_by(|a, b| a.row.batch_id.cmp(&b.row.batch_id));
        out.phantom_batches = phantoms.iter().map(|r| r.row.batch_id.clone()).collect();
        out.repos = rounds
            .iter()
            .map(|(_, r)| &r.value)
            .filter(|r| out.phantom_batches.contains(&r.row.batch_id))
            .map(|r| (r.row.batch_id.clone(), r.row.repo.clone()))
            .collect();
        let listed_members: BTreeSet<&str> = phantoms
            .iter()
            .flat_map(|r| r.members.iter().map(|m| m.bead_id.as_str()))
            .collect();
        for m in &listed_members {
            if !out.orphans.iter().any(|o| o == m) {
                out.orphans.push(m.to_string());
            }
        }
        out.orphans.sort();
        if !apply {
            return Ok(out);
        }
        if let Some(only) = only {
            phantoms.retain(|r| r.members.iter().any(|m| m.bead_id == only));
        }
        let phantom_members: BTreeSet<&str> = phantoms
            .iter()
            .flat_map(|r| r.members.iter().map(|m| m.bead_id.as_str()))
            .collect();
        for r in &phantoms {
            let id = &r.row.batch_id;
            let ev = BatchEvent {
                expect: BatchState::Open,
                version: r.row.version,
                kind: BatchEventKind::Abandon {
                    reason: format!(
                        "requeue-orphans: opened and never began ({NEVER_BEGAN_CHECKED} in {stale_secs}s)"
                    ),
                    uncharged: false,
                },
                actor: actor.into(),
            };
            let p = self.plan_abandon(id, &ev, now, req)?;
            match self.run_planned(p, req, &format!("abandon/{id}"))? {
                Ran::Done { applied, .. } if applied.iter().all(|a| *a) => {
                    out.abandoned.push(id.clone())
                }
                _ => out.failed.push(id.clone()),
            }
        }
        let any_failed = !out.failed.is_empty();
        for id in out.orphans.clone() {
            if only.is_some_and(|o| o != id && !phantom_members.contains(id.as_str())) {
                continue;
            }
            if phantom_members.contains(id.as_str()) {
                if !any_failed {
                    out.requeued.push(id);
                }
                continue;
            }
            let Some(rec) = self.record(&id)? else {
                continue;
            };
            let tip = rec.value.row.tip.unwrap_or_default();
            let red = self.red_of_round_holding(&id, &tip)?;
            let kind = self.release_kind(&id, tip)?;
            let mut c = Cascade::new();
            self.exit(&mut c, &id, kind, red.as_deref(), actor, now)?;
            let ran = self.run_planned(Planned::Cascade(c), req, &format!("release/{id}"))?;
            match ran {
                Ran::Done { applied, .. } if !applied.is_empty() && applied.iter().all(|a| *a) => {
                    out.requeued.push(id)
                }
                _ => out.failed.push(id),
            }
        }
        Ok(out)
    }

    /// A member that is no longer IN_DELIVERY left the round by an eject: the round has run.
    fn has_ejected_member(&self, round: &BatchRecord) -> Result<bool> {
        for m in &round.members {
            if let Some(rec) = self.record(&m.bead_id)? {
                if rec.value.row.state != BeadState::InDelivery {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Whether `locks/round/<repo>/<id>` is live for the round at `batches/<repo>/<id>`.
    fn round_leased(&self, batch_key: &str) -> Result<bool> {
        let Some(round) = batch_key.strip_prefix(keys::BATCHES) else {
            return Ok(false);
        };
        let lock = format!("{}round/{round}", state_store::LOCKS_PREFIX);
        Ok(self
            .contract()
            .get(&lock)?
            .is_some_and(|l| l.lock_expires_at_ms.is_some()))
    }
}
