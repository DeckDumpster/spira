//! The writes no machine event carries: a record's `repo`, and the blocking prerequisites
//! `dep-add` and `dep-remove` publish into `readiness/<id>`. Each is a txn that compares what
//! it read, re-planned when it loses, so no write overwrites another it never saw.

use serde_json::json;
use state_store::{Backend, Compare, Error, Object, Request, Result, Txn};

use super::{change_request, object_like, Store, MERGE_ATTEMPTS};
use crate::control::keys;
use crate::control::records::{decode, encode, ClaimInputs, LifecycleRecord, Readiness};

/// What `set-repo` found.
#[derive(Clone, Debug, PartialEq)]
pub enum RepoSet {
    NoRecord,
    /// `--only-if` named a repo the record does not carry.
    NotNamed,
    /// A WORKING record keeps the repo its holder was briefed with.
    Working,
    Set,
}

/// What `set-carrier` found.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Carrier {
    NoRecord,
    /// `--only-if-unset` met a record that already names a carrier.
    Kept,
    Set,
}

/// How a `dep-add` or `dep-remove` changes the prerequisites a record waits on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Edge {
    Blocks,
    /// An edge of a kind that does not block, or no edge at all.
    Unblocks,
}

impl<B: Backend> Store<B> {
    /// Sets or clears the record's `repo`, unless it is WORKING or `only_if` names another.
    pub fn set_repo(
        &self,
        id: &str,
        repo: Option<&str>,
        only_if: Option<&str>,
        req: &Request,
    ) -> Result<RepoSet> {
        let key = keys::lifecycle(id);
        for attempt in 0..MERGE_ATTEMPTS {
            let Some(item) = self.contract().get(&key)? else {
                return Ok(RepoSet::NoRecord);
            };
            let mut rec: LifecycleRecord = decode(&key, &item.value)?;
            if only_if.is_some_and(|want| rec.repo.as_deref() != Some(want)) {
                return Ok(RepoSet::NotNamed);
            }
            if rec.row.state == lifecycle::bead::BeadState::Working {
                return Ok(RepoSet::Working);
            }
            let old = rec.repo.clone();
            rec.repo = repo.map(str::to_string);
            let audits: Vec<_> = self
                .change_audit(
                    id,
                    rec.row.state,
                    "Repo",
                    json!(old),
                    json!(rec.repo),
                    &req.actor,
                )
                .into_iter()
                .collect();
            let t = Txn::new()
                .when(Compare::ModRev(key.clone(), Some(item.mod_rev)))
                .put(&key, object_like(&item, encode(&rec)?));
            let sub = change_request(req, &format!("set-repo/{attempt}"), &audits);
            if self.contract().txn(&t, &sub)?.succeeded {
                return Ok(RepoSet::Set);
            }
        }
        Err(Error::Backend(format!(
            "{key}: set-repo lost {MERGE_ATTEMPTS} races in a row"
        )))
    }

    /// Applies `edit` to `id`'s record under a compare, re-planned when it loses. `false` when
    /// there is no record; a record `edit` leaves unchanged is not rewritten.
    pub fn set_record_inputs(
        &self,
        id: &str,
        edit: impl Fn(&mut LifecycleRecord),
        req: &Request,
    ) -> Result<bool> {
        let key = keys::lifecycle(id);
        for attempt in 0..MERGE_ATTEMPTS {
            let Some(item) = self.contract().get(&key)? else {
                return Ok(false);
            };
            let mut rec: LifecycleRecord = decode(&key, &item.value)?;
            let before = rec.clone();
            edit(&mut rec);
            if rec == before {
                return Ok(true);
            }
            let (was, now) = (
                before.claim.unwrap_or_default(),
                rec.claim.clone().unwrap_or_default(),
            );
            let audits: Vec<_> = [
                (
                    "Labels",
                    json!(was.labels),
                    json!(now.labels),
                    was.labels != now.labels,
                ),
                (
                    "Blockers",
                    json!(was.blocks),
                    json!(now.blocks),
                    was.blocks != now.blocks,
                ),
            ]
            .into_iter()
            .filter(|(.., changed)| *changed)
            .filter_map(|(what, old, new, _)| {
                self.change_audit(id, rec.row.state, what, old, new, &req.actor)
            })
            .collect();
            let t = Txn::new()
                .when(Compare::ModRev(key.clone(), Some(item.mod_rev)))
                .put(&key, object_like(&item, encode(&rec)?));
            let sub = change_request(req, &format!("set-inputs/{id}/{attempt}"), &audits);
            if self.contract().txn(&t, &sub)?.succeeded {
                return Ok(true);
            }
        }
        Err(Error::Backend(format!(
            "{key}: a claim-input write lost {MERGE_ATTEMPTS} races in a row"
        )))
    }

    pub fn set_claim_inputs(&self, id: &str, inputs: ClaimInputs, req: &Request) -> Result<bool> {
        self.set_record_inputs(id, |r| r.claim = Some(inputs.clone()), req)
    }

    /// Writes `inputs` only while `claim` has never been written, decided in the write's own
    /// transaction. `None` when there is no record, `Some(false)` when the claim was kept.
    pub fn set_claim_inputs_if_unset(
        &self,
        id: &str,
        inputs: ClaimInputs,
        req: &Request,
    ) -> Result<Option<bool>> {
        let kept = std::cell::Cell::new(false);
        let found = self.set_record_inputs(
            id,
            |r| {
                kept.set(r.claim.is_some());
                if !kept.get() {
                    r.claim = Some(inputs.clone());
                }
            },
            req,
        )?;
        Ok(found.then(|| !kept.get()))
    }

    /// With `only_if_unset`, a record that already names a carrier is left as it is and reported `Kept`.
    pub fn set_carrier(
        &self,
        id: &str,
        by: Option<&str>,
        only_if_unset: bool,
        req: &Request,
    ) -> Result<Carrier> {
        let kept = std::cell::Cell::new(false);
        let found = self.set_record_inputs(
            id,
            |r| {
                kept.set(only_if_unset && r.carried_by.is_some());
                if !kept.get() {
                    r.carried_by = by.map(str::to_string);
                }
            },
            req,
        )?;
        Ok(match (found, kept.get()) {
            (false, _) => Carrier::NoRecord,
            (true, true) => Carrier::Kept,
            (true, false) => Carrier::Set,
        })
    }

    /// Adds `dep` to, or takes it from, the prerequisites `id`'s readiness names as blocking it.
    /// A record that does not exist gets no readiness, as a dispatcher pass gives it none.
    /// `false` when there is no record.
    pub fn set_edge(&self, id: &str, dep: &str, edge: Edge, req: &Request) -> Result<bool> {
        let owner = keys::lifecycle(id);
        let key = keys::readiness(id);
        for attempt in 0..MERGE_ATTEMPTS {
            let head = self.contract().head()?;
            let Some(owned) = self.contract().get_at(&owner, head)? else {
                return Ok(false);
            };
            let state = decode::<LifecycleRecord>(&owner, &owned.value)?.row.state;
            let prior = self.contract().get_at(&key, head)?;
            let (mut r, meta) = match &prior {
                Some(item) => (decode::<Readiness>(&key, &item.value)?, item.value.clone()),
                None => (
                    Readiness::default(),
                    Object::default().with_owners(&[owner.as_str()]),
                ),
            };
            let before = r.blocked_by.clone();
            r.blocked_by.retain(|b| b != dep);
            if edge == Edge::Blocks {
                r.blocked_by.push(dep.to_string());
                r.blocked_by.sort();
            }
            if r.blocked_by == before && prior.is_some() {
                return Ok(true);
            }
            let t = Txn::new()
                .when(Compare::ModRev(
                    key.clone(),
                    prior.as_ref().map(|p| p.mod_rev),
                ))
                .put(
                    &key,
                    Object {
                        data: encode(&r)?,
                        ..meta
                    },
                );
            let what = if edge == Edge::Blocks {
                "BlockerAdded"
            } else {
                "BlockerRemoved"
            };
            let audits: Vec<_> = self
                .change_audit(
                    id,
                    state,
                    what,
                    json!(before),
                    json!(r.blocked_by),
                    &req.actor,
                )
                .filter(|_| r.blocked_by != before)
                .into_iter()
                .collect();
            let sub = change_request(req, &format!("edge/{attempt}"), &audits);
            if self.contract().txn(&t, &sub)?.succeeded {
                return Ok(true);
            }
        }
        Err(Error::Backend(format!(
            "{key}: an edge write lost {MERGE_ATTEMPTS} races in a row"
        )))
    }
}

#[cfg(test)]
mod tests {
    use runtime::ports::VirtualClock;
    use state_store::{Config, Contract, MemBackend, Ports, Request};

    use serde_json::{json, Value};

    use super::*;

    fn store() -> Store<MemBackend> {
        over(&MemBackend::new()).with_change_values(true)
    }

    fn over(b: &MemBackend) -> Store<MemBackend> {
        let c = Contract::open(
            b.clone(),
            Ports::virtual_clock(&VirtualClock::new(0)),
            Config {
                min_lock_ttl_ms: 1_000,
            },
        )
        .unwrap();
        Store::new(c, 1_000)
    }

    fn changes(s: &Store<MemBackend>) -> Vec<(u64, String, Value, Value)> {
        s.audits_after(0)
            .unwrap()
            .audits
            .into_iter()
            .filter(|l| l.audit.machine == crate::control::store::ITEM_CHANGE)
            .map(|l| {
                let e = &l.audit.evidence[&l.audit.event];
                assert_eq!(l.audit.lc_key, "sp-a");
                assert_eq!(l.audit.from_state, l.audit.to_state);
                (l.rev, l.audit.event, e["old"].clone(), e["new"].clone())
            })
            .collect()
    }

    #[test_id(ti97gfj)]
    #[test]
    fn filing_labels_blockers_and_repo_each_keep_old_and_new_at_their_own_revision() {
        let s = store();
        s.create("sp-a", Some("harness"), None, 100, &req("c"))
            .unwrap();
        let inputs = |blocks: &[&str], labels: &[&str]| ClaimInputs {
            blocks: blocks.iter().map(|b| b.to_string()).collect(),
            parent: None,
            labels: labels.iter().map(|b| b.to_string()).collect(),
        };
        s.set_claim_inputs("sp-a", inputs(&[], &["p1"]), &req("i1"))
            .unwrap();
        s.set_claim_inputs("sp-a", inputs(&[], &["p1", "x"]), &req("i2"))
            .unwrap();
        s.set_edge("sp-a", "sp-b", Edge::Blocks, &req("e1"))
            .unwrap();
        s.set_edge("sp-a", "sp-b", Edge::Blocks, &req("e2"))
            .unwrap();
        s.set_edge("sp-a", "sp-b", Edge::Unblocks, &req("e3"))
            .unwrap();
        s.set_repo("sp-a", Some("other"), None, &req("r1")).unwrap();
        s.set_repo("sp-a", None, None, &req("r2")).unwrap();
        let got = changes(&s);
        let revs: Vec<u64> = got.iter().map(|c| c.0).collect();
        assert!(revs.windows(2).all(|w| w[0] < w[1]), "{revs:?}");
        let rest: Vec<_> = got.into_iter().map(|(_, e, o, n)| (e, o, n)).collect();
        assert_eq!(
            rest,
            [
                (
                    "Filed".into(),
                    json!(null),
                    json!({"repo": "harness", "state": "READY"})
                ),
                ("Labels".into(), json!([]), json!(["p1"])),
                ("Labels".into(), json!(["p1"]), json!(["p1", "x"])),
                ("BlockerAdded".into(), json!([]), json!(["sp-b"])),
                ("BlockerRemoved".into(), json!(["sp-b"]), json!([])),
                ("Repo".into(), json!("harness"), json!("other")),
                ("Repo".into(), json!("other"), json!(null)),
            ]
        );
    }

    #[test_id(tgm40ai)]
    #[test]
    fn with_the_switch_off_these_writes_commit_no_audit_and_a_change_made_while_on_stays_read() {
        let b = MemBackend::new();
        let on = over(&b).with_change_values(true);
        on.create("sp-a", Some("harness"), None, 100, &req("c"))
            .unwrap();
        let before = changes(&on).len();
        assert_eq!(before, 1);
        let off = over(&b);
        off.set_repo("sp-a", Some("x"), None, &req("r1")).unwrap();
        off.set_edge("sp-a", "sp-b", Edge::Blocks, &req("e1"))
            .unwrap();
        assert_eq!(changes(&off).len(), before);
        assert_eq!(
            off.record("sp-a").unwrap().unwrap().value.repo.as_deref(),
            Some("x")
        );
    }

    fn req(id: &str) -> Request {
        Request::new(id, "test", "t")
    }

    #[test_id(tj83bh7)]
    #[test]
    fn an_edge_is_kept_sorted_once_and_a_non_blocking_kind_takes_it_back() {
        let s = store();
        assert!(!s
            .set_edge("sp-a", "sp-b", Edge::Blocks, &req("e0"))
            .unwrap());
        assert!(
            s.readiness("sp-a").unwrap().is_none(),
            "no record, no readiness"
        );
        s.create("sp-a", Some("harness"), None, 100, &req("c"))
            .unwrap();
        for (n, dep) in ["sp-c", "sp-b", "sp-c"].iter().enumerate() {
            assert!(s
                .set_edge("sp-a", dep, Edge::Blocks, &req(&format!("e{n}")))
                .unwrap());
        }
        let r = s.readiness("sp-a").unwrap().unwrap();
        assert_eq!(r.value.blocked_by, ["sp-b", "sp-c"]);
        let item = s.contract().get("readiness/sp-a").unwrap().unwrap();
        assert_eq!(item.value.metadata.owner_references, ["lifecycle/sp-a"]);
        s.set_edge("sp-a", "sp-c", Edge::Unblocks, &req("e9"))
            .unwrap();
        assert_eq!(
            s.readiness("sp-a").unwrap().unwrap().value.blocked_by,
            ["sp-b"]
        );
    }

    #[test_id(tfp9e6j)]
    #[test]
    fn set_repo_changes_only_the_repo_and_leaves_a_working_record_alone() {
        let s = store();
        assert_eq!(
            s.set_repo("sp-a", Some("x"), None, &req("r0")).unwrap(),
            RepoSet::NoRecord
        );
        s.create("sp-a", Some("harness"), None, 100, &req("c"))
            .unwrap();
        let before = s.record("sp-a").unwrap().unwrap();
        assert_eq!(
            s.set_repo("sp-a", Some("x"), Some("other"), &req("r1"))
                .unwrap(),
            RepoSet::NotNamed
        );
        assert_eq!(
            s.set_repo("sp-a", Some("x"), Some("harness"), &req("r2"))
                .unwrap(),
            RepoSet::Set
        );
        let after = s.record("sp-a").unwrap().unwrap();
        assert_eq!(after.value.repo.as_deref(), Some("x"));
        assert_eq!(after.value.row, before.value.row);
        let item = s.contract().get("lifecycle/sp-a").unwrap().unwrap();
        assert_eq!(item.value.metadata.finalizers, [keys::PLANNING_CLOSED]);
        s.set_repo("sp-a", None, None, &req("r3")).unwrap();
        assert_eq!(s.record("sp-a").unwrap().unwrap().value.repo, None);
    }
}
