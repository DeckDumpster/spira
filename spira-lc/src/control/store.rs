//! Lifecycle records on the state-store contract. Each applied transition is one txn that
//! compares the record's `mod_rev`; its audit rides into `events/<rev>` as the request's
//! evidence, refusals included. A claim is the `locks/lifecycle/<id>` lock, taken in the same txn
//! that writes the record: the holder named on the record is the one whose claim created the
//! lock, its fencing token is the lock's `create_rev`, and every write by the holder is fenced
//! on it. The record keeps no lease of its own; reads project `lease_until` from the lock.
//! Every txn that carries an audit also writes, on the same branch, a `history/<id>/` entry
//! for each id its audit names, so a bead's history is read without scanning `events/`.
//! A transition that moves a record's gate (`edges::gate`) puts `lifecycle/<id>/gate` in the same
//! txn, and no other transition writes it.

use lifecycle::bead::{self, BeadEvent, BeadEventKind, BeadState};
use serde_json::Value;
use state_store::{
    Backend, Compare, Contract, Deleted, Error, Fence, Item, Object, Request, Result, Rev, Txn,
};

use super::bridge;
use super::keys;
use super::records::{decode, encode, Audit, LifecycleRecord, Readiness};
use spira_config::edges::Gate;

/// A value read with the revisions it was read at.
#[derive(Clone, Debug, PartialEq)]
pub struct Read<T> {
    pub value: T,
    pub mod_rev: Rev,
    pub create_rev: Rev,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Applied {
        rev: u64,
        record: Box<LifecycleRecord>,
    },
    /// The machine refused the event; the refusal is audited at `rev`.
    Refused {
        rev: u64,
        refusal: lifecycle::Refusal,
    },
    /// The record moved between the read and the write.
    LostRace { rev: u64 },
    /// The holder's lock expired or is held under another token.
    LockLost { rev: u64 },
    /// Another claim's lock is still live.
    Locked { token: Rev },
    /// A blocker's gate is no longer what the claim was judged against.
    BlockerMoved { rev: u64, blocker: String },
    /// The last readiness pass judged the record not claimable; nothing is written.
    JudgedUnclaimable {
        blocked_by: Vec<String>,
        verdict: Option<String>,
    },
}

/// One state's run through the state index in [`Store::records_page`]'s merge.
struct StateRun {
    name: String,
    cursor: Option<String>,
    buf: std::collections::VecDeque<Item>,
    done: bool,
}

pub struct Store<B: Backend> {
    contract: Contract<B>,
    /// The shortest claim lock taken, whatever lease the claimant asked for.
    claim_floor_ms: u64,
    /// What [`Store::dwell`] has read of the audit log so far, kept for the store's life.
    pub(super) dwell_index: std::sync::Mutex<super::dwell::LastIndex>,
    /// The most revisions one dwell request folds forward.
    pub(super) dwell_forward_revs: u64,
    /// Revisions per chunk of [`Store::warm_dwell`]'s backward scan.
    pub(super) dwell_chunk_revs: u64,
    pub(super) idle: super::idle::Idle,
    /// The `observedAt` of each section publish that committed nothing.
    pub(crate) heard: super::sections::Heard,
    /// Where every applied transition is shipped once its txn commits.
    shipper: Option<spira_otel::vlogs::Shipper>,
    /// Where the time of each landing is pushed once its txn commits.
    metrics: Option<spira_otel::metrics::MetricsSink>,
    /// A bead's external reference, read when it reaches a terminal state; `None` reads none.
    refs: Option<ExternalRefs>,
    /// Where every applied transition and claim goes to be published to the broker.
    bridge: std::sync::OnceLock<bridge::Outbox>,
    /// Whether filing and the direct writes keep their old and new values in the change they commit.
    change_values: bool,
}

/// `Ok(None)` when the bead has no reference; `Err` when the content store could not answer.
pub type ExternalRefs =
    std::sync::Arc<dyn Fn(&str) -> std::result::Result<Option<String>, String> + Send + Sync>;

/// Ops a pass puts in one txn, leaving room under etcd's limit for the request and events keys.
const PASS_CHUNK: usize = state_store::limits::MAX_TXN_OPS - 2;
/// How often a read-merge-write is re-planned after losing its compare before it gives up.
const MERGE_ATTEMPTS: usize = 5;
/// Records a page read holds at once.
pub(crate) const RECORD_CHUNK: usize = 200;

/// The request part of a transition's `attempt`th write.
fn apply_part(attempt: usize) -> String {
    match attempt {
        0 => "apply".to_string(),
        n => format!("apply/{n}"),
    }
}

pub(super) fn sub_request(req: &Request, part: &str, evidence: Value) -> Request {
    Request {
        id: format!("{}/{part}", req.id),
        evidence,
        ..req.clone()
    }
}

fn audit(
    id: &str,
    ev: &BeadEvent,
    from: BeadState,
    to: BeadState,
    refusal: Option<&lifecycle::Refusal>,
) -> Audit {
    let evidence = serde_json::to_value(&ev.kind).unwrap_or(Value::Null);
    Audit {
        machine: "bead".into(),
        lc_key: id.into(),
        event: crate::kind_name(&evidence),
        expect: if refusal.is_none() {
            from.as_str().into()
        } else {
            ev.expect.as_str().into()
        },
        from_state: from.as_str().into(),
        to_state: to.as_str().into(),
        applied: refusal.is_none(),
        refusal: refusal.map(crate::refusal_name),
        evidence,
        actor: ev.actor.clone(),
        at: ev.at.unwrap_or(0),
    }
}

/// A txn's audit for each branch: `then` when it applied, `else` when its compares failed, as
/// `events/<rev>`'s `refused` says.
fn evidence(then: &[Audit], els: &[Audit]) -> Value {
    serde_json::json!({ "then": then, "else": els })
}

/// The `machine` of an audit that records a change and is no transition.
pub(crate) const ITEM_CHANGE: &str = "item";

/// `req` for a txn that carries `audits` as its evidence, or as it was when there are none.
pub(super) fn change_request(req: &Request, part: &str, audits: &[Audit]) -> Request {
    let evidence = if audits.is_empty() {
        Value::Null
    } else {
        evidence(audits, &[])
    };
    sub_request(req, part, evidence)
}

fn object_like(prev: &Item, data: Value) -> Object {
    Object {
        metadata: prev.value.metadata.clone(),
        data,
    }
}

pub(crate) fn gate_object(id: &str, gate: &Gate) -> Result<Object> {
    Ok(Object::new(encode(gate)?).with_owners(&[keys::lifecycle(id).as_str()]))
}

/// The compare that holds when `id`'s gate still reads `gate`.
fn gate_compare(id: &str, gate: Option<&Gate>) -> Result<Compare> {
    Ok(Compare::Value(
        keys::gate(id),
        gate.map(|g| gate_object(id, g)).transpose()?,
    ))
}

/// The blockers a claim compares, each with the gate it must still read: every one its
/// readiness was judged against, and each prerequisite its stack builds on, at the tip stacked.
fn claim_edges(judged: Option<&Readiness>, stack: &bead::Stack) -> Vec<(String, Option<Gate>)> {
    let mut edges: Vec<(String, Option<Gate>)> = judged
        .map(|r| r.gates.clone().into_iter().collect())
        .unwrap_or_default();
    for (prereq, tip) in stack {
        let gate = spira_config::edges::gate(BeadState::Certified, Some(tip), false);
        if !edges
            .iter()
            .any(|(b, g)| b == prereq && g.as_ref() == Some(&gate))
        {
            edges.push((prereq.clone(), Some(gate)));
        }
    }
    edges
}

/// What a claim was judged against, for its event's evidence.
fn judged_evidence(r: &Readiness) -> Result<Value> {
    Ok(serde_json::json!({
        "edges": encode(&r.gates)?,
        "planning_watermark": r.judged_at_planning_watermark,
        "judged_at_rev": r.judged_at_rev,
    }))
}

/// Every applied audit on a `(machine, key)` continues from the previous one's `to_state`.
fn refuse_discontinuity(then: &[Audit]) -> Result<()> {
    let mut last: std::collections::BTreeMap<(&str, &str), &str> = Default::default();
    for a in then.iter().filter(|a| a.applied) {
        let key = (a.machine.as_str(), a.lc_key.as_str());
        if let Some(prev) = last.insert(key, a.to_state.as_str()) {
            if prev != a.from_state {
                return Err(Error::Backend(format!(
                    "discontinuous event: {} {} {} from {} but the previous applied event left it {prev}",
                    a.machine, a.lc_key, a.event, a.from_state
                )));
            }
        }
    }
    Ok(())
}

/// An applied renewal's audit stays in the txn's events; its history entry would cost a row per heartbeat.
fn is_applied_renew(a: &Audit) -> bool {
    a.machine == "bead" && a.event == "Renew" && a.applied
}

/// A history entry's value: the audits of one branch that name `id`, so a read of the history
/// needs no `events/` key. `rev` is kept when the entry is rewritten after its own revision.
pub(super) fn history_value(id: &str, audits: &[Audit], rev: Option<u64>) -> Result<Object> {
    let own = audits
        .iter()
        .filter(|a| a.lc_key == id)
        .map(encode)
        .collect::<Result<Vec<_>>>()?;
    Ok(Object::new(match rev {
        Some(rev) => serde_json::json!({ "rev": rev, "audits": own }),
        None => serde_json::json!({ "audits": own }),
    }))
}

fn audited_ids(audits: &[Audit]) -> std::collections::BTreeSet<&str> {
    audits.iter().map(|a| a.lc_key.as_str()).collect()
}

/// A WORKING record's `lease_until` is its claim lock's expiry while the lock is live, in epoch
/// seconds rounded up, so a reader never sees a live lease as lapsed. With no live lock it stays
/// the lease the Claim event asked for: the lock's TTL is that lease raised to the floor, so the
/// value is already past and reads as lapsed, as a reaper needs it to.
fn project_lease(rec: &mut LifecycleRecord, lock: Option<&Item>) {
    if rec.row.state != BeadState::Working {
        return;
    }
    if let Some(ms) = lock.and_then(|l| l.lock_expires_at_ms) {
        rec.row.lease_until = Some(ms.div_ceil(1_000) as i64);
    }
}

impl<B: Backend> Store<B> {
    /// Every record under `prefix` whose `data.state` is `state`, from one snapshot, in key
    /// order: pages of the state index, so no terminal record is read.
    pub(crate) fn records_in_state<T: serde::de::DeserializeOwned>(
        &self,
        prefix: &str,
        state: &impl serde::Serialize,
    ) -> Result<Vec<T>> {
        const CHUNK: usize = 500;
        let name = serde_json::to_value(state)
            .ok()
            .and_then(|v| v.as_str().map(String::from))
            .ok_or_else(|| Error::Backend("a record state with no name".into()))?;
        let rev = self.contract.head()?;
        let mut out = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let page =
                self.contract
                    .range_in_state(prefix, &name, cursor.as_deref(), CHUNK, rev)?;
            for i in &page {
                out.push(crate::control::records::decode(&i.key, &i.value)?);
            }
            if page.len() < CHUNK {
                return Ok(out);
            }
            cursor = page.last().map(|i| i.key.clone());
        }
    }

    pub fn new(contract: Contract<B>, claim_floor_ms: u64) -> Self {
        Store {
            contract,
            claim_floor_ms,
            dwell_index: Default::default(),
            dwell_forward_revs: super::dwell::FORWARD_REVS,
            dwell_chunk_revs: super::dwell::CHUNK_REVS,
            idle: Default::default(),
            heard: Default::default(),
            shipper: None,
            metrics: None,
            refs: None,
            bridge: Default::default(),
            change_values: false,
        }
    }

    pub fn with_change_values(mut self, on: bool) -> Self {
        self.change_values = on;
        self
    }

    /// The audit of a change to `id` that no machine event carries; `None` while the switch is off.
    pub(super) fn change_audit(
        &self,
        id: &str,
        state: BeadState,
        what: &str,
        old: Value,
        new: Value,
        actor: &str,
    ) -> Option<Audit> {
        self.change_values.then(|| Audit {
            machine: ITEM_CHANGE.into(),
            lc_key: id.into(),
            event: what.into(),
            expect: state.as_str().into(),
            from_state: state.as_str().into(),
            to_state: state.as_str().into(),
            applied: true,
            refusal: None,
            evidence: serde_json::json!({ what: { "old": old, "new": new } }),
            actor: actor.into(),
            at: (self.contract.wall_ms() / 1000) as i64,
        })
    }

    /// This store enqueues a GitHub closeout for every bead whose reference `refs` reads.
    pub fn with_refs(mut self, refs: ExternalRefs) -> Self {
        self.refs = Some(refs);
        self
    }

    /// This store ships each transition it commits to VictoriaLogs, best effort.
    pub fn with_shipper(mut self, shipper: spira_otel::vlogs::Shipper) -> Self {
        self.shipper = Some(shipper);
        self
    }

    /// This store pushes `spira_landing_last_at` for each item a committed transition lands.
    pub fn with_metrics(mut self, sink: spira_otel::metrics::MetricsSink) -> Self {
        self.metrics = Some(sink);
        self
    }

    /// This store hands each transition and claim it commits to `outbox`; the first one set stays.
    pub(crate) fn set_bridge(&self, outbox: bridge::Outbox) {
        let _ = self.bridge.set(outbox);
    }

    /// Hands the bridge a message read at `rev` to be said again; refused with no bridge.
    pub(super) fn bridge_again(
        &self,
        rev: u64,
        m: bridge::Message,
    ) -> std::result::Result<(), String> {
        self.bridge
            .get()
            .ok_or("this process publishes no transitions")?
            .again(rev, m);
        Ok(())
    }

    /// Hands the bridge the incident row at `key` as `rev` left it; `None` once deleted.
    pub(super) fn bridge_incident(
        &self,
        rev: u64,
        key: &str,
        row: Option<&spira_store::incident::Row>,
    ) {
        if let Some(bridge) = self.bridge.get() {
            bridge.incident(rev, key, row);
        }
    }

    fn ship_transitions(&self, applied: &[Audit]) {
        let Some(shipper) = &self.shipper else { return };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        for a in applied
            .iter()
            .filter(|a| a.applied && a.from_state != a.to_state)
        {
            let at = u64::try_from(a.at).ok().filter(|&t| t > 0).unwrap_or(now);
            let bead = spira_otel::vlogs::bead_id(&a.lc_key).unwrap_or_default();
            shipper.ship(&spira_otel::vlogs::transition_record(
                &a.machine,
                &a.event,
                &a.from_state,
                &a.to_state,
                &bead,
                at,
                &a.actor,
            ));
        }
    }

    fn push_landings(&self, applied: &[Audit], rev: u64) {
        let Some(sink) = &self.metrics else { return };
        let landed = lifecycle::bead::BeadState::Landed.as_str();
        let at = (self.contract.wall_ms() / 1000) as f64;
        for a in applied.iter().filter(|a| {
            a.applied && a.machine == "bead" && a.to_state == landed && a.from_state != landed
        }) {
            let Some(id) = spira_otel::vlogs::bead_id(&a.lc_key) else {
                continue;
            };
            let Ok(Some(read)) = self.record_at(&id, rev) else {
                continue;
            };
            let Some(repo) = read.value.repo.as_deref().filter(|r| !r.is_empty()) else {
                continue;
            };
            sink.push(
                &[spira_otel::metrics::Point::Gauge {
                    name: "spira_landing_last_at",
                    value: at,
                }],
                &[("repo", repo)],
            );
        }
    }

    /// Records each repository whose waits these audits moved: an item landed, or a round closed.
    /// The transition has committed, so a failure is said and refuses nothing.
    fn record_moves(&self, applied: &[Audit], rev: u64, req: &Request) {
        let landed = lifecycle::bead::BeadState::Landed.as_str();
        let now = (self.contract.wall_ms() / 1000) as i64;
        for a in applied
            .iter()
            .filter(|a| a.applied && a.from_state != a.to_state)
        {
            let closed = a.machine == "batch" && {
                use lifecycle::batch::BatchState::*;
                [Landed, Settled, Abandoned, Discarded]
                    .iter()
                    .any(|s| s.as_str() == a.to_state)
            };
            let (repo, landing) = match spira_otel::vlogs::bead_id(&a.lc_key) {
                Some(id) if a.machine == "bead" && a.to_state == landed => {
                    let repo = self
                        .record_at(&id, rev)
                        .map(|r| r.and_then(|r| r.value.repo));
                    (repo, true)
                }
                _ if closed => {
                    let repo = self
                        .batch(&a.lc_key)
                        .map(|b| b.map(|(_, b)| b.value.row.repo));
                    (repo, false)
                }
                _ => continue,
            };
            let recorded = repo.and_then(|repo| match repo.filter(|r| !r.is_empty()) {
                Some(repo) => self.record_move(&repo, now, landing, req),
                None => Ok(()),
            });
            if let Err(e) = recorded {
                eprintln!("spira-lc serve: {} moved no wait: {e}", a.lc_key);
            }
        }
    }

    pub fn contract(&self) -> &Contract<B> {
        &self.contract
    }

    /// `t` with `id`'s gate put when the transition from `prev` to `next` moves it, or when the
    /// record has none yet; no other transition writes it.
    fn gated(
        &self,
        t: Txn,
        id: &str,
        prev: Option<&LifecycleRecord>,
        next: &LifecycleRecord,
    ) -> Result<Txn> {
        let gate = next.gate();
        let unmoved = prev.map(LifecycleRecord::gate).as_ref() == Some(&gate);
        if unmoved && self.contract.get(&keys::gate(id))?.is_some() {
            return Ok(t);
        }
        Ok(t.put(&keys::gate(id), gate_object(id, &gate)?))
    }

    fn read<T: for<'de> serde::Deserialize<'de>>(
        &self,
        key: &str,
        at: Option<u64>,
    ) -> Result<Option<(Read<T>, Item)>> {
        let item = match at {
            Some(rev) => self.contract.get_at(key, rev)?,
            None => self.contract.get(key)?,
        };
        item.map(|i| {
            let value = decode(key, &i.value)?;
            Ok((
                Read {
                    value,
                    mod_rev: i.mod_rev,
                    create_rev: i.create_rev,
                },
                i,
            ))
        })
        .transpose()
    }

    pub fn record(&self, id: &str) -> Result<Option<Read<LifecycleRecord>>> {
        let rev = self.contract.head()?;
        self.record_at(id, rev)
    }

    /// The record at `rev`, its `lease_until` projected from its claim's lock at that rev. A
    /// lock's expiry is only known for the lock now held, so a record read at a rev whose lock
    /// has since gone or been retaken keeps its claim's own lease.
    pub fn record_at(&self, id: &str, rev: u64) -> Result<Option<Read<LifecycleRecord>>> {
        let Some((mut r, _)) = self.read::<LifecycleRecord>(&keys::lifecycle(id), Some(rev))?
        else {
            return Ok(None);
        };
        let lock_key = keys::claim_lock(id);
        let then = self.contract.get_at(&lock_key, rev)?;
        let now = self.contract.get(&lock_key)?.map(|l| l.create_rev);
        let lock = then.filter(|l| Some(l.create_rev) == now);
        project_lease(&mut r.value, lock.as_ref());
        Ok(Some(r))
    }

    /// Every lifecycle record in `state`, from one snapshot.
    pub fn in_state(&self, state: BeadState) -> Result<Vec<Read<LifecycleRecord>>> {
        let rev = self.contract.head()?;
        self.records_page(rev, Some(&[state]), None, None, None, |_| true)
    }

    /// One `list` page of lifecycle records at `rev`, in id order after `after`, of at most
    /// `limit` records that pass `keep`. Every read is bounded by the page: `ids` are read by
    /// key, `states` through the store's state index (one key-ordered range per state, merged),
    /// and otherwise the prefix by key range, so no call materialises the prefix (sp-zjkgeh).
    /// `keep` filters what the reads cannot, and a page short of `limit` reads on.
    pub fn records_page(
        &self,
        rev: u64,
        states: Option<&[BeadState]>,
        ids: Option<&[String]>,
        after: Option<&str>,
        limit: Option<usize>,
        keep: impl Fn(&LifecycleRecord) -> bool,
    ) -> Result<Vec<Read<LifecycleRecord>>> {
        let want = limit.unwrap_or(usize::MAX);
        let chunk = limit.map_or(RECORD_CHUNK, |l| l.clamp(1, RECORD_CHUNK));
        let mut out = Vec::new();
        self.walk_records(rev, states, ids, after, chunk, |r| {
            if keep(&r.value) {
                out.push(r);
            }
            out.len() >= want
        })?;
        Ok(out)
    }

    fn walk_records(
        &self,
        rev: u64,
        states: Option<&[BeadState]>,
        ids: Option<&[String]>,
        after: Option<&str>,
        chunk: usize,
        mut visit: impl FnMut(Read<LifecycleRecord>) -> bool,
    ) -> Result<()> {
        let mut flush = |items: &[Item]| -> Result<bool> {
            for read in self.projected_page(items, rev)? {
                if visit(read) {
                    return Ok(true);
                }
            }
            Ok(false)
        };
        let start = after.map(keys::lifecycle);
        if let Some(ids) = ids {
            let mut ids: Vec<&String> = ids
                .iter()
                .filter(|i| after.is_none_or(|a| i.as_str() > a))
                .collect();
            ids.sort_unstable();
            ids.dedup();
            for group in ids.chunks(chunk) {
                let keys: Vec<String> = group.iter().map(|id| keys::lifecycle(id)).collect();
                let key_refs: Vec<&str> = keys.iter().map(String::as_str).collect();
                let items: Vec<Item> = self
                    .contract
                    .get_many_at(&key_refs, rev)?
                    .into_iter()
                    .flatten()
                    .collect();
                if flush(&items)? {
                    break;
                }
            }
        } else if let Some(states) = states {
            let mut runs = Vec::new();
            for s in states {
                let name = serde_json::to_value(s)
                    .ok()
                    .and_then(|v| v.as_str().map(String::from))
                    .ok_or_else(|| Error::Backend(format!("{s:?}: no state name")))?;
                runs.push(StateRun {
                    name,
                    cursor: start.clone(),
                    buf: std::collections::VecDeque::new(),
                    done: false,
                });
            }
            let mut batch: Vec<Item> = Vec::new();
            loop {
                for r in runs.iter_mut().filter(|r| r.buf.is_empty() && !r.done) {
                    let page = self.contract.range_in_state(
                        keys::LIFECYCLE,
                        &r.name,
                        r.cursor.as_deref(),
                        chunk,
                        rev,
                    )?;
                    r.done = page.len() < chunk;
                    r.cursor = page.last().map(|i| i.key.clone()).or(r.cursor.take());
                    r.buf.extend(page);
                }
                let Some(next) = runs
                    .iter_mut()
                    .filter(|r| !r.buf.is_empty())
                    .min_by(|a, b| a.buf[0].key.cmp(&b.buf[0].key))
                else {
                    break;
                };
                batch.push(next.buf.pop_front().expect("a non-empty run"));
                if batch.len() >= chunk && flush(&std::mem::take(&mut batch))? {
                    return Ok(());
                }
            }
            flush(&batch)?;
        } else {
            let mut cursor = start;
            loop {
                let page =
                    self.contract
                        .range_at(keys::LIFECYCLE, cursor.as_deref(), chunk, rev)?;
                if flush(&page)? {
                    return Ok(());
                }
                if page.len() < chunk {
                    break;
                }
                cursor = page.last().map(|i| i.key.clone());
            }
        }
        Ok(())
    }

    /// Each of `items`, its lease projected from its claim's lock at `rev`; the locks of the
    /// WORKING records are read in one `get_many_at`.
    fn projected_page(&self, items: &[Item], rev: u64) -> Result<Vec<Read<LifecycleRecord>>> {
        let mut values = Vec::with_capacity(items.len());
        let mut lock_keys = Vec::new();
        for item in items {
            let Some(id) = keys::id_of(keys::LIFECYCLE, &item.key) else {
                continue;
            };
            let value: LifecycleRecord = decode(&item.key, &item.value)?;
            if value.row.state == BeadState::Working {
                lock_keys.push((values.len(), keys::claim_lock(id)));
            }
            values.push((value, item));
        }
        if !lock_keys.is_empty() {
            let refs: Vec<&str> = lock_keys.iter().map(|(_, k)| k.as_str()).collect();
            let locks = self.contract.get_many_at(&refs, rev)?;
            for ((at, _), lock) in lock_keys.iter().zip(locks) {
                project_lease(&mut values[*at].0, lock.as_ref());
            }
        }
        Ok(values
            .into_iter()
            .map(|(value, item)| Read {
                value,
                mod_rev: item.mod_rev,
                create_rev: item.create_rev,
            })
            .collect())
    }

    /// The state of each of `ids` that has a record, at `rev`, a chunk to a read transaction.
    pub fn states_at(
        &self,
        ids: &[&str],
        rev: u64,
    ) -> Result<std::collections::BTreeMap<String, BeadState>> {
        let mut out = std::collections::BTreeMap::new();
        for group in ids.chunks(RECORD_CHUNK) {
            let keys: Vec<String> = group.iter().map(|id| keys::lifecycle(id)).collect();
            let refs: Vec<&str> = keys.iter().map(String::as_str).collect();
            let items = self.contract.get_many_at(&refs, rev)?;
            for ((id, key), item) in group.iter().zip(&keys).zip(items) {
                if let Some(item) = item {
                    let rec: LifecycleRecord = decode(key, &item.value)?;
                    out.insert(id.to_string(), rec.row.state);
                }
            }
        }
        Ok(out)
    }

    /// `id`'s readiness at `rev`.
    #[cfg(test)]
    pub fn readiness_at(&self, id: &str, rev: u64) -> Result<Option<Readiness>> {
        Ok(self
            .read::<Readiness>(&keys::readiness(id), Some(rev))?
            .map(|(r, _)| r.value))
    }

    /// The readiness of each of `ids` that has one, at `rev`: read by key, a chunk to a read
    /// transaction, so the cost follows the ids asked for and not the readiness table.
    pub fn readiness_of(
        &self,
        ids: &[&str],
        rev: u64,
    ) -> Result<std::collections::BTreeMap<String, Readiness>> {
        let mut out = std::collections::BTreeMap::new();
        let wanted: std::collections::BTreeSet<&str> = ids.iter().copied().collect();
        let wanted: Vec<&str> = wanted.into_iter().collect();
        for chunk in wanted.chunks(RECORD_CHUNK) {
            let keys: Vec<String> = chunk.iter().map(|id| keys::readiness(id)).collect();
            let key_refs: Vec<&str> = keys.iter().map(String::as_str).collect();
            let items = self.contract.get_many_at(&key_refs, rev)?;
            for ((id, key), item) in chunk.iter().zip(&keys).zip(items) {
                if let Some(item) = item {
                    out.insert(id.to_string(), decode(key, &item.value)?);
                }
            }
        }
        Ok(out)
    }

    /// The fence of the claim now holding `id`: its lock, while it is live.
    pub fn holder_fence(&self, id: &str) -> Result<Option<Fence>> {
        Ok(self
            .contract
            .get(&keys::claim_lock(id))?
            .filter(|l| l.lock_expires_at_ms.is_some())
            .map(|l| Fence {
                resource: keys::claim_resource(id),
                token: l.create_rev,
            }))
    }

    /// The revision of the newest applied claim of `id`; a claim whose history is not kept is
    /// the lock's. A lock taken again by [`Self::relock_claim`] is not a claim.
    pub fn claim_rev(&self, id: &str) -> Result<Option<u64>> {
        let claimed = self
            .history(id, Some("bead"))?
            .into_iter()
            .filter(|c| c.audit.applied && c.audit.event == "Claim")
            .map(|c| c.rev)
            .max();
        if claimed.is_some() {
            return Ok(claimed);
        }
        Ok(self
            .contract
            .get(&keys::claim_lock(id))?
            .map(|l| l.create_rev.main))
    }

    /// Takes the claim lock of a WORKING `id` again when its lease lapsed and no later claim
    /// holds it, for as long as the lapsed lease ran. A live lock is left as it is.
    pub fn relock_claim(&self, id: &str, req: &Request) -> Result<Relocked> {
        let key = keys::lifecycle(id);
        let Some((cur, _)) = self.read::<LifecycleRecord>(&key, None)? else {
            return Err(Error::NotFound { key });
        };
        let state = cur.value.row.state;
        if state != BeadState::Working {
            return Ok(Relocked::NotWorking(state));
        }
        if self.holder_fence(id)?.is_some() {
            return Ok(Relocked::Live);
        }
        let Some(ttl_ms) = self.claimed_ttl_ms(id)? else {
            return Ok(Relocked::NoClaim);
        };
        let t = Txn::new()
            .when(Compare::ModRev(key, Some(cur.mod_rev)))
            .lock_acquire(&keys::claim_resource(id), ttl_ms);
        let r = self
            .contract
            .txn(&t, &sub_request(req, "relock", Value::Null))?;
        match (r.succeeded, r.fences.into_iter().next()) {
            (true, Some(fence)) => Ok(Relocked::Taken(fence)),
            _ => Ok(Relocked::Lost),
        }
    }

    /// Gives every WORKING claim its lease's whole length again, so that sessions which could
    /// not renew while nothing might change have time to. Answers how many were restored.
    pub fn restore_claims(&self, request: &str) -> Result<usize> {
        let mut restored = 0;
        for record in self.in_state(BeadState::Working)? {
            let id = record.value.row.bead_id;
            let req = Request::new(
                &format!("{request}/{id}"),
                "spira-lc.lease",
                "lease.restore",
            );
            restored += match self.holder_fence(&id)? {
                None => matches!(self.relock_claim(&id, &req)?, Relocked::Taken(_)) as usize,
                Some(fence) => match self.claimed_ttl_ms(&id)? {
                    Some(ttl) => {
                        self.contract.renew_for(&fence, ttl, &req)?;
                        1
                    }
                    None => 0,
                },
            };
        }
        Ok(restored)
    }

    /// The lock's TTL under the newest claim of `id`; none when its history holds no claim.
    fn claimed_ttl_ms(&self, id: &str) -> Result<Option<u64>> {
        let claims = self.history(id, Some("bead"))?;
        Ok(claims
            .iter()
            .filter(|c| c.audit.applied && c.audit.event == "Claim")
            .max_by_key(|c| c.rev)
            .map(|last| {
                let at = last.audit.at;
                let until = last.audit.evidence["Claim"]["lease_until"]
                    .as_i64()
                    .unwrap_or(at);
                self.lease_ttl_ms(until, at)
            }))
    }

    pub fn readiness(&self, id: &str) -> Result<Option<Read<Readiness>>> {
        Ok(self.read(&keys::readiness(id), None)?.map(|(r, _)| r))
    }

    /// `true` when an equal record already existed; `Conflict` when a different one does. A
    /// tip promotes an untouched READY birth to SUBMITTED, as `create-bead --submitted-tip` does.
    pub fn create(
        &self,
        id: &str,
        repo: Option<&str>,
        submitted_tip: Option<&str>,
        at: i64,
        req: &Request,
    ) -> Result<bool> {
        let born = LifecycleRecord::born(id, repo, submitted_tip, at);
        self.birth(id, born, submitted_tip, req)
    }

    /// A record for a bead whose filing is still under way: born OPEN, so no claim takes it
    /// before [`Self::promote`]. Answers as [`Self::create`] does.
    pub fn create_open(
        &self,
        id: &str,
        repo: Option<&str>,
        at: i64,
        req: &Request,
    ) -> Result<bool> {
        self.birth(id, LifecycleRecord::born_open(id, repo, at), None, req)
    }

    /// Filing has finished: the OPEN record becomes READY. An already-promoted record is left.
    pub fn promote(&self, id: &str, actor: &str, at: i64, req: &Request) -> Result<Outcome> {
        let Some(cur) = self.record(id)? else {
            return Err(Error::NotFound {
                key: keys::lifecycle(id),
            });
        };
        if cur.value.row.state != BeadState::Open {
            return Ok(Outcome::Applied {
                rev: self.contract.head()?,
                record: Box::new(cur.value),
            });
        }
        let ev = BeadEvent {
            expect: BeadState::Open,
            version: cur.value.row.version,
            kind: BeadEventKind::Promote,
            actor: actor.into(),
            at: Some(at),
        };
        self.apply(id, &ev, req)
    }

    fn birth(
        &self,
        id: &str,
        born: LifecycleRecord,
        submitted_tip: Option<&str>,
        req: &Request,
    ) -> Result<bool> {
        let key = keys::lifecycle(id);
        for attempt in 0..MERGE_ATTEMPTS {
            // Another create may have won since the last attempt, stamped at another second.
            if let Some(existed) = self.compare_birth(&key, &born, submitted_tip, req)? {
                return Ok(existed);
            }
            let mut audits = Vec::new();
            if let Some(tip) = submitted_tip {
                audits.push(born_submit_audit(id, tip, born.updated_at, &req.actor));
            }
            audits.extend(self.change_audit(
                id,
                born.row.state,
                "Filed",
                Value::Null,
                serde_json::json!({ "repo": born.repo, "state": born.row.state.as_str() }),
                &req.actor,
            ));
            // A birth with no audit has no history entry, and `create` writes nothing on a lost race.
            let mut t = Txn::new().when(Compare::ModRev(key.clone(), None));
            let mut record = born.clone();
            if record.row.state != BeadState::Open {
                let switch = self.incoming_switch()?;
                t = t.when(incoming::unmoved(switch.as_ref()));
                if let Some(switch) = &switch {
                    let held = incoming::hold(&record.row, switch, born.updated_at)?;
                    t = held.mark(t, id)?;
                    record.row = held.row;
                    audits.push(held.audit);
                }
            }
            let value = Object::new(encode(&record)?).with_finalizers(&[keys::PLANNING_CLOSED]);
            let t = self.gated(t.put(&key, value), id, None, &record)?;
            let part = format!("create/{attempt}");
            if self.audited_txn(t, &audits, &[], req, &part)?.succeeded {
                return Ok(false);
            }
        }
        Err(Error::Backend(format!(
            "{key}: its create lost {MERGE_ATTEMPTS} races in a row"
        )))
    }

    /// Commits `t` with each branch's audit as its evidence and, on that branch, a history
    /// entry for every id the audit names, except an id whose audits here are all applied renewals.
    fn audited_txn(
        &self,
        mut t: Txn,
        then: &[Audit],
        els: &[Audit],
        req: &Request,
        part: &str,
    ) -> Result<state_store::TxnResult> {
        state_store::phases::step("txn");
        refuse_discontinuity(then)?;
        let sub = sub_request(req, part, evidence(then, els));
        t = self.enqueue_closeouts(t, then)?;
        let planned_at = self.contract.head()?;
        let entry = |id: &str| keys::history_entry(id, planned_at, &sub.id);
        for id in audited_ids(then) {
            let own = then.iter().filter(|a| a.lc_key == id);
            if own
                .into_iter()
                .all(|a| is_applied_renew(a) || a.machine == ITEM_CHANGE)
            {
                continue;
            }
            t = t.put(&entry(id), history_value(id, then, None)?);
        }
        for id in audited_ids(els) {
            t = t.or_put(&entry(id), history_value(id, els, None)?);
        }
        t = self.index_newest(t, then, planned_at)?;
        let r = self.contract.txn(&t, &sub)?;
        state_store::phases::step("publish");
        if r.succeeded && !r.already_applied {
            self.ship_transitions(then);
            self.push_landings(then, r.rev);
            self.record_moves(then, r.rev, req);
            if let Some(bridge) = self.bridge.get() {
                bridge.transitions(r.rev, then);
                bridge.reworks(r.rev, then, |id| {
                    self.record_at(id, r.rev)
                        .map(|read| read.map(|r| r.value))
                        .map_err(|e| e.to_string())
                });
            }
        }
        Ok(r)
    }

    /// `None` when there is no record; otherwise the answer `create` gives against it.
    fn compare_birth(
        &self,
        key: &str,
        born: &LifecycleRecord,
        submitted_tip: Option<&str>,
        req: &Request,
    ) -> Result<Option<bool>> {
        let Some((cur, item)) = self.read::<LifecycleRecord>(key, None)? else {
            return Ok(None);
        };
        let conflict = || Error::Conflict {
            key: key.into(),
            existing: Box::new(item.clone()),
        };
        if item.value.metadata.deletion_timestamp.is_some() {
            return Err(conflict());
        }
        let unheld = self.without_incoming_hold(&cur.value)?;
        if unheld.same_birth(born) {
            return Ok(Some(true));
        }
        let (id, repo, at) = (&born.row.bead_id, born.repo.as_deref(), born.updated_at);
        let untouched = [
            LifecycleRecord::born(id, repo, None, at),
            LifecycleRecord::born_open(id, repo, at),
        ];
        if submitted_tip.is_some() && untouched.iter().any(|u| unheld.same_birth(u)) {
            self.promote_born(key, &item, &cur, born.clone(), req)?;
            return Ok(Some(false));
        }
        Err(conflict())
    }

    fn promote_born(
        &self,
        key: &str,
        item: &Item,
        cur: &Read<LifecycleRecord>,
        born: LifecycleRecord,
        req: &Request,
    ) -> Result<()> {
        let id = born.row.bead_id.clone();
        let tip = born.row.tip.clone().unwrap_or_default();
        let held_already = self.without_incoming_hold(&cur.value)? != cur.value;
        for attempt in 0..MERGE_ATTEMPTS {
            let mut audits = vec![born_submit_audit(&id, &tip, born.updated_at, &req.actor)];
            let mut next = born.clone();
            let mut t = Txn::new().when(Compare::ModRev(key.into(), Some(cur.mod_rev)));
            if held_already {
                next.row.holds = cur.value.row.holds.clone();
                next.row.manual_hold = cur.value.row.manual_hold.clone();
                next.row.reason = cur.value.row.reason.clone();
                next.row.version += 1;
            } else {
                let switch = self.incoming_switch()?;
                t = t.when(incoming::unmoved(switch.as_ref()));
                if let Some(switch) = &switch {
                    let held = incoming::hold(&next.row, switch, born.updated_at)?;
                    t = held.mark(t, &id)?;
                    next.row = held.row;
                    audits.push(held.audit);
                }
            }
            let t = t.put(key, object_like(item, encode(&next)?));
            let t = self.gated(t, &id, Some(&cur.value), &next)?;
            let part = format!("promote/{attempt}");
            if self.audited_txn(t, &audits, &[], req, &part)?.succeeded {
                return Ok(());
            }
            if self.contract.get(key)?.map(|i| i.mod_rev) != Some(cur.mod_rev) {
                break;
            }
        }
        Err(Error::Conflict {
            key: key.into(),
            existing: Box::new(item.clone()),
        })
    }

    /// An event no lock guards: the operator's, a reaper's, a cascade's. A claim goes through
    /// [`Self::claim`], so no record reaches WORKING without its lock.
    pub fn apply(&self, id: &str, ev: &BeadEvent, req: &Request) -> Result<Outcome> {
        if matches!(ev.kind, BeadEventKind::Claim { .. }) {
            return Err(Error::Backend(format!("a claim of {id} takes its lock")));
        }
        self.transition(id, ev, None, req)
    }

    /// The outcome of a request already applied, read at its own revision.
    fn replayed(&self, id: &str, req: &Request) -> Result<Option<Outcome>> {
        for attempt in 0..MERGE_ATTEMPTS {
            let applied = state_store::request_key(&format!("{}/{}", req.id, apply_part(attempt)));
            let Some(r) = self.contract.get(&applied)? else {
                break;
            };
            if r.value.data["succeeded"].as_bool() != Some(true) {
                continue;
            }
            let rev = r.value.data["main"].as_u64().unwrap_or(0);
            let record = self.record_at(id, rev)?.ok_or_else(|| Error::NotFound {
                key: keys::lifecycle(id),
            })?;
            return Ok(Some(Outcome::Applied {
                rev,
                record: Box::new(record.value),
            }));
        }
        Ok(None)
    }

    /// A claim is one txn: it compares the record's `mod_rev`, takes `locks/lifecycle/<id>`, and
    /// writes the record. The holder's fencing token is that lock's `create_rev`, returned as
    /// the txn's first fence. It also compares every blocker's gate as its readiness judged it
    /// and each stacked prerequisite at its stacked tip, so a blocker that moved since conflicts
    /// the claim. A directed claim reads no readiness and compares no blocker. A lost compare
    /// or a live lock writes nothing, so no lock is left behind to give back.
    pub fn claim(
        &self,
        id: &str,
        ev: &BeadEvent,
        req: &Request,
    ) -> Result<(Outcome, Option<Fence>)> {
        let BeadEventKind::Claim {
            lease_until,
            directed,
            ..
        } = &ev.kind
        else {
            return Err(Error::Backend(format!(
                "claim of {id} with a {:?} event",
                ev.kind
            )));
        };
        let Some(at) = ev.at else {
            return Err(Error::Backend(format!(
                "a claim of {id} carries no at to time its lease from"
            )));
        };
        let ttl_ms = self.lease_ttl_ms(*lease_until, at);
        let resource = keys::claim_resource(id);
        let apply_req = |evidence| sub_request(req, "apply", evidence);
        if let Some(done) = self.replayed(id, req)? {
            // The contract answers the retry from requests/<id>, rebuilding the fence from the
            // original commit's events key; the txn's body is not run again. A fence whose lock
            // has since lapsed or gone is not handed back as if it still held.
            let r = self.contract.txn(
                &Txn::new().lock_acquire(&resource, ttl_ms),
                &apply_req(Value::Null),
            )?;
            let live = self.holder_fence(id)?;
            let fence = r
                .fences
                .into_iter()
                .next()
                .filter(|f| live.as_ref() == Some(f));
            return Ok((done, fence));
        }
        let key = keys::lifecycle(id);
        let Some((cur, item)) = self.read::<LifecycleRecord>(&key, None)? else {
            return Err(Error::NotFound { key });
        };
        let out = bead::apply(&cur.value.row, ev);
        if !out.applied {
            return self
                .refuse(id, ev, &cur.value, out.refusal, req)
                .map(|o| (o, None));
        }
        let next = self.next_record(ev, &cur, out.row);
        let (mut applied, lost) = self.audits(id, ev, &cur.value, &next);
        let judged_read = match directed {
            Some(_) => None,
            None => self.readiness(id)?,
        };
        let judged_rev = judged_read.as_ref().map(|r| r.mod_rev);
        let judged = judged_read.map(|r| r.value);
        if let Some(j) = judged
            .as_ref()
            .filter(|j| j.refuses_claim(&cur.value.row, at))
        {
            let (blocked_by, verdict) = (j.blocked_by.clone(), j.verdict.clone());
            return Ok((
                Outcome::JudgedUnclaimable {
                    blocked_by,
                    verdict,
                },
                None,
            ));
        }
        let edges = match directed {
            Some(_) => Vec::new(),
            None => claim_edges(judged.as_ref(), &next.row.stack),
        };
        if let Some(j) = &judged {
            if let Some(Value::Object(claim)) = applied[0].evidence.get_mut("Claim") {
                claim.insert("judged".into(), judged_evidence(j)?);
            }
        }
        let mut t = Txn::new().when(Compare::ModRev(key.clone(), Some(cur.mod_rev)));
        if directed.is_none() {
            t = t.when(Compare::ModRev(keys::readiness(id), judged_rev));
        }
        for (blocker, gate) in &edges {
            t = t.when(gate_compare(blocker, gate.as_ref())?);
        }
        let t = t
            .lock_acquire(&resource, ttl_ms)
            .put(&key, object_like(&item, encode(&next)?));
        let t = self.gated(t, id, Some(&cur.value), &next)?;
        let r = self.audited_txn(t, &applied, &[lost], req, "apply")?;
        if r.succeeded {
            let fence = r.fences.into_iter().next();
            state_store::phases::step("reread");
            let record = self.record_at(id, r.rev)?.map_or(next, |r| r.value);
            if let (false, Some(bridge)) = (r.already_applied, self.bridge.get()) {
                state_store::phases::step("publish");
                bridge.claim(r.rev, &record.row, ev.at);
            }
            return Ok((
                Outcome::Applied {
                    rev: r.rev,
                    record: Box::new(record),
                },
                fence,
            ));
        }
        state_store::phases::step("reread");
        // A request that already lost is spent: its answer is final whatever has moved since,
        // and the claimant tries again under a new request id.
        if r.already_applied || self.contract.get(&key)?.map(|i| i.mod_rev) != Some(cur.mod_rev) {
            return Ok((Outcome::LostRace { rev: r.rev }, None));
        }
        for (blocker, gate) in &edges {
            let now = self.contract.get(&keys::gate(blocker))?.map(|i| i.value);
            if now != gate.as_ref().map(|g| gate_object(blocker, g)).transpose()? {
                let blocker = blocker.clone();
                return Ok((
                    Outcome::BlockerMoved {
                        rev: r.rev,
                        blocker,
                    },
                    None,
                ));
            }
        }
        Ok(match self.holder_fence(id)? {
            Some(live) => (Outcome::Locked { token: live.token }, None),
            // The lock lapsed or went between the txn and this read: retry as on a race.
            None => (Outcome::LostRace { rev: r.rev }, None),
        })
    }

    /// The claim lock's TTL for a lease running to `lease_until` from `at`, raised to the floor.
    fn lease_ttl_ms(&self, lease_until: i64, at: i64) -> u64 {
        (lease_until.saturating_sub(at).max(0) as u64)
            .saturating_mul(1_000)
            .max(self.claim_floor_ms)
    }

    /// The holder's renewal: when the machine takes the Renew, one commit restarts the lock
    /// under the new lease's TTL and writes the record, fenced on that lock, so a lapsed or
    /// superseded holder extends nothing. A refusal is written as the machine's, the lock
    /// untouched.
    pub fn renew_lease(
        &self,
        id: &str,
        fence: &Fence,
        ev: &BeadEvent,
        req: &Request,
    ) -> Result<Outcome> {
        let (BeadEventKind::Renew { lease_until }, Some(at)) = (&ev.kind, ev.at) else {
            return Err(Error::Backend(format!(
                "a renewal of {id} takes a Renew event with an at"
            )));
        };
        if let Some(done) = self.replayed(id, req)? {
            return Ok(done);
        }
        let ttl_ms = self.lease_ttl_ms(*lease_until, at);
        self.settle(id, ev, Some(fence), Some(ttl_ms), req)
    }

    /// The machine's refusal of `ev` for a reason only the caller can judge, audited as one.
    pub fn refuse_event(
        &self,
        id: &str,
        ev: &BeadEvent,
        refusal: lifecycle::Refusal,
        req: &Request,
    ) -> Result<Outcome> {
        let Some((cur, _)) = self.read::<LifecycleRecord>(&keys::lifecycle(id), None)? else {
            return Err(Error::NotFound {
                key: keys::lifecycle(id),
            });
        };
        self.refuse(id, ev, &cur.value, Some(refusal), req)
    }

    /// An event from the holder, fenced on its lock.
    pub fn holder_apply(
        &self,
        id: &str,
        fence: &Fence,
        ev: &BeadEvent,
        req: &Request,
    ) -> Result<Outcome> {
        self.transition(id, ev, Some(fence), req)
    }

    /// The holder's lease, extended on the lock alone: the record is not written.
    pub fn renew(&self, fence: &Fence, req: &Request) -> Result<()> {
        self.contract
            .renew(fence, &sub_request(req, "renew", Value::Null))
    }

    fn transition(
        &self,
        id: &str,
        ev: &BeadEvent,
        fence: Option<&Fence>,
        req: &Request,
    ) -> Result<Outcome> {
        if let Some(done) = self.replayed(id, req)? {
            return Ok(done);
        }
        self.settle(id, ev, fence, None, req)
    }

    fn settle(
        &self,
        id: &str,
        ev: &BeadEvent,
        fence: Option<&Fence>,
        renew_ttl_ms: Option<u64>,
        req: &Request,
    ) -> Result<Outcome> {
        let Some((cur, item)) = self.read::<LifecycleRecord>(&keys::lifecycle(id), None)? else {
            return Err(Error::NotFound {
                key: keys::lifecycle(id),
            });
        };
        // The claim's lock as this read saw it, so a release below never takes a later claim's.
        let held = self.contract.get(&keys::claim_lock(id))?.map(|l| Fence {
            resource: keys::claim_resource(id),
            token: l.create_rev,
        });
        if let Some(f) = fence {
            let live = self.holder_fence(id)?;
            if live.as_ref() != Some(f) {
                return Ok(Outcome::LockLost {
                    rev: self.contract.head()?,
                });
            }
        }
        let out = bead::apply(&cur.value.row, ev);
        if !out.applied {
            return self.refuse(id, ev, &cur.value, out.refusal, req);
        }
        if ev.kind == BeadEventKind::Promote {
            return self.write_promoted(id, ev, &cur, &item, out.row, req);
        }
        let leaves = out.row.state != BeadState::Working;
        let to = out.row.state;
        let outcome = self.write(id, ev, &cur, &item, out.row, fence, renew_ttl_ms, req)?;
        let gone = matches!(
            to,
            BeadState::Ready | BeadState::Rework | BeadState::Dropped
        );
        if matches!(outcome, Outcome::Applied { .. })
            && cur.value.row.state == BeadState::Working
            && gone
        {
            let at = ev.at.unwrap_or(cur.value.updated_at);
            // The bead's event stands either way; the pickup bound still ends the wait.
            if let Err(e) = self.mender_gone(id, to != BeadState::Dropped, at, req) {
                eprintln!("spira-lc: {id}: its failure was not told the mender is gone: {e}");
            }
        }
        // Whoever moved the record out of WORKING, the claim's lock goes with it. A lock
        // already gone needs no release, and one left behind expires on its TTL.
        if let (Outcome::Applied { .. }, true, Some(held)) = (&outcome, leaves, held) {
            state_store::phases::step("release_lock");
            let _ = self
                .contract
                .release(&held, &sub_request(req, "release", Value::Null));
        }
        Ok(outcome)
    }

    fn next_record(
        &self,
        ev: &BeadEvent,
        cur: &Read<LifecycleRecord>,
        row: lifecycle::bead::LifecycleRow,
    ) -> LifecycleRecord {
        LifecycleRecord {
            row,
            updated_at: ev.at.unwrap_or(cur.value.updated_at),
            ..cur.value.clone()
        }
    }

    /// The audit of each branch: the transition applied, or its compare lost as a stale read.
    fn audits(
        &self,
        id: &str,
        ev: &BeadEvent,
        cur: &LifecycleRecord,
        next: &LifecycleRecord,
    ) -> ([Audit; 1], Audit) {
        let from = cur.row.state;
        let applied = [audit(id, ev, from, next.row.state, None)];
        let mut lost = audit(id, ev, from, from, None);
        lost.applied = false;
        lost.expect = ev.expect.as_str().into();
        lost.refusal = Some("StaleVersion".into());
        (applied, lost)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn write(
        &self,
        id: &str,
        ev: &BeadEvent,
        cur: &Read<LifecycleRecord>,
        item: &Item,
        row: lifecycle::bead::LifecycleRow,
        fence: Option<&Fence>,
        renew_ttl_ms: Option<u64>,
        req: &Request,
    ) -> Result<Outcome> {
        let key = keys::lifecycle(id);
        let next = self.next_record(ev, cur, row);
        let (applied, lost) = self.audits(id, ev, &cur.value, &next);
        let t = Txn::new()
            .when(Compare::ModRev(key.clone(), Some(cur.mod_rev)))
            .put(&key, object_like(item, encode(&next)?));
        let mut t = self.gated(t, id, Some(&cur.value), &next)?;
        if let Some(f) = fence {
            t = match renew_ttl_ms {
                Some(ttl_ms) => t.lock_renew(f, ttl_ms),
                None => t.lock_check(f),
            };
        }
        let r = self.audited_txn(t, &applied, &[lost], req, "apply")?;
        if r.succeeded {
            state_store::phases::step("reread");
            let record = self.record_at(id, r.rev)?.map_or(next, |r| r.value);
            return Ok(Outcome::Applied {
                rev: r.rev,
                record: Box::new(record),
            });
        }
        state_store::phases::step("reread");
        let moved = self.contract.get(&key)?.map(|i| i.mod_rev) != Some(cur.mod_rev);
        Ok(if fence.is_some() && !moved {
            Outcome::LockLost { rev: r.rev }
        } else {
            Outcome::LostRace { rev: r.rev }
        })
    }

    fn refuse(
        &self,
        id: &str,
        ev: &BeadEvent,
        cur: &LifecycleRecord,
        refusal: Option<lifecycle::Refusal>,
        req: &Request,
    ) -> Result<Outcome> {
        let refusal = refusal.unwrap_or(lifecycle::Refusal::IllegalTransition {
            state: cur.row.state.as_str().into(),
            event: format!("{:?}", ev.kind),
        });
        let audits = [audit(id, ev, cur.row.state, cur.row.state, Some(&refusal))];
        let r = self.audited_txn(Txn::new(), &audits, &[], req, "refuse")?;
        Ok(Outcome::Refused {
            rev: r.rev,
            refusal,
        })
    }

    /// The running pass's counts, under the batch's own progress key, which goes with the batch.
    pub fn set_progress(
        &self,
        repo: &str,
        batch_id: &str,
        progress: Value,
        req: &Request,
    ) -> Result<u64> {
        if !progress.is_object() {
            return Err(Error::Backend(format!(
                "progress of {batch_id} must be one JSON object"
            )));
        }
        let batch = keys::batch(repo, batch_id);
        let Some(b) = self.contract.get(&batch)? else {
            return Err(Error::NotFound { key: batch });
        };
        let key = keys::batch_progress(repo, batch_id);
        let value = match self.contract.get(&key)? {
            Some(prior) => object_like(&prior, progress),
            None => Object::new(progress).with_owners(&[batch.as_str()]),
        };
        let t = Txn::new()
            .when(Compare::CreateRev(batch.clone(), Some(b.create_rev)))
            .put(&key, value);
        let r = self
            .contract
            .txn(&t, &sub_request(req, "progress", Value::Null))?;
        if !r.succeeded {
            return Err(Error::NotFound { key: batch });
        }
        Ok(r.rev)
    }

    /// Removes the record, or, while the planning plane still has its bead open, only marks it:
    /// the GC controller removes it once [`Self::planning_closed`] clears the finalizer. A
    /// record already gone is removed, as today's `DELETE` of no row is.
    pub fn delete(&self, id: &str, bead_open: bool, req: &Request) -> Result<Deleted> {
        let key = keys::lifecycle(id);
        if self.contract.get(&key)?.is_none() {
            return Ok(Deleted::Removed {
                rev: self.contract.head()?,
            });
        }
        if !bead_open {
            self.planning_closed(id, req)?;
        }
        match self
            .contract
            .delete(&key, None, &sub_request(req, "delete", Value::Null))
        {
            Err(Error::NotFound { .. }) => Ok(Deleted::Removed {
                rev: self.contract.head()?,
            }),
            other => other,
        }
    }

    /// The planning plane has closed the bead: its record no longer waits on it. `false` when
    /// the record carries no such finalizer.
    pub fn planning_closed(&self, id: &str, req: &Request) -> Result<bool> {
        let key = keys::lifecycle(id);
        for attempt in 0..MERGE_ATTEMPTS {
            let Some(item) = self.contract.get(&key)? else {
                return Err(Error::NotFound { key });
            };
            let mut value = item.value.clone();
            value
                .metadata
                .finalizers
                .retain(|f| f != keys::PLANNING_CLOSED);
            if value.metadata.finalizers.len() == item.value.metadata.finalizers.len() {
                return Ok(false);
            }
            let t = Txn::new()
                .when(Compare::ModRev(key.clone(), Some(item.mod_rev)))
                .put(&key, value);
            let sub = sub_request(req, &format!("planning-closed/{attempt}"), Value::Null);
            if self.contract.txn(&t, &sub)?.succeeded {
                return Ok(true);
            }
        }
        Err(Error::Backend(format!(
            "{key}: clearing {} lost {MERGE_ATTEMPTS} races in a row",
            keys::PLANNING_CLOSED
        )))
    }
}

fn born_submit_audit(id: &str, tip: &str, at: i64, actor: &str) -> Audit {
    Audit {
        machine: "bead".into(),
        lc_key: id.into(),
        event: "Submit".into(),
        expect: "READY".into(),
        from_state: "READY".into(),
        to_state: "SUBMITTED".into(),
        applied: true,
        refusal: None,
        evidence: serde_json::json!({ "tip": tip }),
        actor: actor.into(),
        at,
    }
}

mod asks;
mod attempts;
mod bias;
#[cfg(test)]
pub(crate) mod counting;
mod direct;
mod duties;
mod gh_closeout;
mod incoming;
mod mending;
mod readiness;
mod rounds;
pub(super) use rounds::batch_key;
mod submits;

pub use asks::{AskClass, AskClose, AskRecord, Classed};
pub use attempts::STALE_REFUSED;
pub use attempts::{AttemptMove, AttemptRecord, NewAttempt, Reserved};
pub use direct::{Carrier, Edge, RepoSet};
pub use duties::{DutyFilter, DutyMove, DutyRecord, NewDuty};
#[cfg(test)]
pub(crate) use incoming::MARKED_PAGE;
#[cfg(test)]
pub use mending::MendRecord;
pub(crate) use mending::ENDED;
pub use mending::{MendingRecord, Move, Stepped};
pub use readiness::{Judged, Pass};
pub use rounds::{Cut, Ran, Turned, Withdrawn};
pub use submits::{Kept, Observation, Observed, Prepared, Reason, Receipt, Settled};

#[cfg(test)]
mod tests;

/// What [`Store::relock_claim`] found or did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Relocked {
    Taken(Fence),
    Live,
    NotWorking(BeadState),
    NoClaim,
    Lost,
}
