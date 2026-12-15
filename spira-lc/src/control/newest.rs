//! The newest applied bead audit into each state, so a read of it never walks the log back.
//! Every audited txn writes its own; `fold_newest_audits` writes those already in the log.

use std::collections::BTreeMap;
use std::sync::atomic::Ordering;

use serde_json::json;
use state_store::limits::MAX_TXN_OPS;
use state_store::{events_key, Backend, Compare, Object, Request, Result, Txn, EVENTS_PREFIX};

use super::audits::move_of;
use super::dwell::branch;
use super::keys;
use super::records::Audit;
use super::store::Store;

/// Older entries of a state one write removes: more than racing writers can leave behind.
const SUPERSEDED: usize = 8;

/// The request and events keys the contract adds to a txn, which count toward its op limit.
const BOOKKEEPING: usize = 2;

/// The largest `(at, lc_key)` seen per state.
type Newest = BTreeMap<String, (i64, String)>;

fn keep(newest: &mut Newest, state: &str, at: i64, id: &str) {
    let held = newest
        .entry(state.to_string())
        .or_insert((i64::MIN, String::new()));
    if (at, id) > (held.0, held.1.as_str()) {
        *held = (at, id.to_string());
    }
}

fn entry(at: i64, id: &str) -> Object {
    Object::new(json!({ "at": at, "bead": id }))
}

/// The cursor's value: revisions at or below `below` are not yet in the index.
fn built(below: u64) -> Object {
    Object::new(json!({ "below": below }))
}

impl<B: Backend> Store<B> {
    /// Adds to `t` the index entry of each state `then` moves a bead into; `t` already holds its
    /// other ops. A store whose log is empty at `planned_at` is also marked complete.
    pub(super) fn index_newest(&self, mut t: Txn, then: &[Audit], planned_at: u64) -> Result<Txn> {
        if planned_at == 0 {
            t = t.put(keys::NEWEST_AUDIT_BUILT, built(0));
        }
        let mut newest = Newest::new();
        for a in then.iter().filter(|a| a.applied && a.machine == "bead") {
            keep(&mut newest, &a.to_state, a.at, &a.lc_key);
        }
        let added: Vec<(String, String)> = newest
            .into_iter()
            .map(|(state, (at, id))| {
                let key = keys::newest_audit(&state, at, &id);
                t = std::mem::take(&mut t).put(&key, entry(at, &id));
                (state, key)
            })
            .collect();
        // Superseded entries go only while the txn has room: a full round's cascade must still
        // commit, and a later write removes what this one leaves.
        for (state, key) in added {
            let room = MAX_TXN_OPS.saturating_sub(t.ops.len() + BOOKKEEPING);
            if room == 0 {
                break;
            }
            let older = self.contract().range_at(
                &keys::newest_audits(&state),
                Some(&key),
                SUPERSEDED.min(room),
                planned_at,
            )?;
            t = older.iter().fold(t, |t, i| t.delete(&i.key));
        }
        Ok(t)
    }

    fn indexed_newest(&self, state: &str, at: u64) -> Result<Option<(i64, String)>> {
        Ok(self
            .contract()
            .range_at(&keys::newest_audits(state), None, 1, at)?
            .first()
            .and_then(|i| {
                let d = &i.value.data;
                Some((d["at"].as_i64()?, d["bead"].as_str()?.to_string()))
            }))
    }

    /// The newest applied bead audit into `state` at or after `floor`. An indexed state answers
    /// in one key; the log is walked only while the index does not yet cover it.
    pub fn newest_audit_into(&self, floor: i64, state: &str) -> Result<Option<(i64, String)>> {
        let head = self.contract().head()?;
        if let Some(found) = self.indexed_newest(state, head)? {
            return Ok(Some(found).filter(|(at, _)| *at >= floor));
        }
        let complete = self
            .contract()
            .get_at(keys::NEWEST_AUDIT_BUILT, head)?
            .is_some_and(|i| i.value.data["below"].as_u64() == Some(0));
        if complete {
            return Ok(None);
        }
        self.newest_audit(floor, |m| {
            m.machine == "bead" && m.applied && m.to_state == state
        })
    }

    /// Indexes the audits of at most `max_revs` revisions, walking from the head towards the
    /// start of the log, in one txn guarded by the cursor. The revisions walked.
    pub fn fold_newest_audits(&self, max_revs: usize) -> Result<u64> {
        if self.idle.newest_built.load(Ordering::Relaxed) {
            return Ok(0);
        }
        let head = self.contract().head()?;
        let held = self.contract().get_at(keys::NEWEST_AUDIT_BUILT, head)?;
        let below = match &held {
            Some(i) => i.value.data["below"].as_u64().unwrap_or(head),
            None => head,
        };
        if held.is_some() && below == 0 {
            self.idle.newest_built.store(true, Ordering::Relaxed);
            return Ok(0);
        }
        let lo = below.saturating_sub(max_revs as u64);
        let after = (lo > 0).then(|| events_key(lo));
        let end = events_key(below);
        let page =
            self.contract()
                .range_at(EVENTS_PREFIX, after.as_deref(), max_revs.max(1), head)?;
        let mut newest = Newest::new();
        for item in page.iter().take_while(|i| i.key <= end) {
            for a in branch(item) {
                if let Some(m) =
                    move_of(item.mod_rev.main, a).filter(|m| m.applied && m.machine == "bead")
                {
                    keep(&mut newest, m.to_state, m.at, m.lc_key);
                }
            }
        }
        let mut t = Txn::new().when(Compare::Value(
            keys::NEWEST_AUDIT_BUILT.into(),
            held.map(|i| i.value),
        ));
        for (state, (at, id)) in newest {
            if self
                .indexed_newest(&state, head)?
                .is_none_or(|held| (at, id.as_str()) > (held.0, held.1.as_str()))
            {
                t = t.put(&keys::newest_audit(&state, at, &id), entry(at, &id));
            }
        }
        let t = t.put(keys::NEWEST_AUDIT_BUILT, built(lo));
        let req = Request::new(
            &format!("newest-audit-{below}-{lo}"),
            "spira-lc.newest-audit",
            "fold-newest-audits",
        );
        let done = self.contract().txn(&t, &req)?;
        if done.succeeded {
            self.idle.committed(done.rev);
        }
        Ok(below - lo)
    }
}

#[cfg(test)]
mod tests {
    use runtime::ports::VirtualClock;
    use state_store::{Config, Contract, MemBackend, Ports};

    use super::*;

    fn audit(id: &str, to: &str, at: i64) -> Audit {
        Audit {
            machine: "bead".into(),
            lc_key: id.into(),
            event: "Deliver".into(),
            expect: "CERTIFIED".into(),
            from_state: "CERTIFIED".into(),
            to_state: to.into(),
            applied: true,
            refusal: None,
            evidence: json!({}),
            actor: "t".into(),
            at,
        }
    }

    #[test_id(tqxpms1)]
    #[test]
    fn a_txn_near_the_op_limit_is_indexed_without_passing_it() {
        let c = Contract::open(
            MemBackend::new(),
            Ports::virtual_clock(&VirtualClock::new(0)),
            Config {
                min_lock_ttl_ms: 1_000,
            },
        )
        .unwrap();
        let s = Store::new(c, 1_000);
        let older = [audit("sp-a", "REWORK", 1), audit("sp-b", "LANDED", 1)];
        let t = s.index_newest(Txn::new(), &older, 0).unwrap();
        assert!(
            s.contract()
                .txn(&t, &Request::new("old", "t", "t"))
                .unwrap()
                .succeeded
        );

        let full = (0..MAX_TXN_OPS - BOOKKEEPING - 3).fold(Txn::new(), |t, n| {
            t.put(&format!("pad/{n}"), Object::new(json!(n)))
        });
        let newer = [audit("sp-c", "REWORK", 2), audit("sp-d", "LANDED", 2)];
        let t = s
            .index_newest(full, &newer, s.contract().head().unwrap())
            .unwrap();
        assert_eq!(
            t.ops.len() + BOOKKEEPING,
            MAX_TXN_OPS,
            "two puts and the one delete that fits"
        );
    }
}
