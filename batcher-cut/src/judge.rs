//! `batcher attribute`'s judgement: which suites and reds are attributed, what the pass
//! followed allows, and how the round's end becomes the outcome line. What touches git, the
//! environment or a process is behind [`Edge`], so a replay judges a saved round with the same code.

use std::collections::BTreeMap;

use batcher::core::Member;
use batcher::drive::{self, RoundOps, RoundRunner};

use crate::attribute::Attribution;
use crate::io::HeldEject;
use crate::opts::Opts;
use crate::vm;

/// What the judgement reaches outside itself for.
pub trait Edge {
    type Runner: RoundRunner;
    type Ops: RoundOps;
    /// Each member's paths changed against the round's base.
    fn changed(&self, members: &[Member]) -> BTreeMap<String, Vec<String>>;
    /// The deny list in force when no pass is followed.
    fn current_deny(&self) -> Result<vm::DenySnapshot, String>;
    /// The runner and the round's effects, for `suites` on the round tree.
    fn open(
        &mut self,
        suites: &[String],
        changed: BTreeMap<String, Vec<String>>,
        deny: &vm::DenySnapshot,
        own_commits: vm::RoundCommits,
    ) -> Result<(Self::Runner, Self::Ops), String>;
    /// What follows the drive: a host or install fault's incident, the runner closed, results kept; the end the round is judged as.
    fn settle(
        &mut self,
        runner: &mut Self::Runner,
        ops: &mut Self::Ops,
        end: Result<drive::RoundEnd, String>,
    ) -> Result<drive::RoundEnd, String>;
    /// A mender held the round's reds.
    fn mended(&self, ops: &Self::Ops) -> bool;
    /// The ids the round's record holds now, for the batch the attribution was started on.
    fn current(&self, batch: &str) -> Result<Vec<String>, String>;
    /// The round tree's head after the drive.
    fn head(&self) -> String;
}

/// `all` narrowed to the CSV `named` when one is given; a name the tree does not hold is dropped.
pub fn named_suites(all: Vec<String>, named: Option<&str>) -> Vec<String> {
    let Some(named) = named else { return all };
    let want: Vec<&str> = named
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    all.into_iter()
        .filter(|s| want.contains(&s.as_str()))
        .collect()
}

/// A member the pool holds no row for, attributed as an unstacked one at the given tip.
pub fn bare_member(id: &str, tip: &str) -> Member {
    Member {
        id: id.into(),
        tip: tip.into(),
        title: String::new(),
        priority: None,
        express: false,
        base_fix: false,
        certified_at: 0,
        stack: BTreeMap::new(),
        blocked_by: vec![],
        provisional: false,
        entangled: vec![],
    }
}

/// What a failed attribution prints: a round abandoned under it was never judged, so its
/// failure is no red.
pub fn failed_attribution(ended: bool, why: String) -> Attribution {
    if ended {
        Attribution::Abandoned
    } else {
        Attribution::Blocked(why)
    }
}

/// The outcome line of attributing `members` of a round whose tree lists `listed` suites.
pub fn attribute<E: Edge>(
    o: &Opts,
    edge: &mut E,
    members: Vec<Member>,
    listed: Result<Vec<String>, String>,
) -> Result<String, String> {
    let suites = match listed {
        Ok(all) => named_suites(all, o.suites.as_deref()),
        Err(why) => {
            return Ok(Attribution::Fault(format!(
                "the round tree's suites could not be listed: {why}"
            ))
            .line())
        }
    };
    let members = match o.batch.as_deref() {
        None => members,
        Some(batch) => match edge.current(batch) {
            Ok(current) => members
                .into_iter()
                .filter(|m| current.contains(&m.id))
                .collect(),
            Err(why) => {
                return Ok(Attribution::Fault(format!(
                    "the round's record could not be read: {why}"
                ))
                .line())
            }
        },
    };
    if members.is_empty() {
        return Ok(Attribution::Emptied(
            "no member the attribution was started with is still in the round".into(),
        )
        .line());
    }
    let changed = edge.changed(&members);
    let deny = match o.after_pass.as_deref() {
        Some(pass) => vm::DenySnapshot::from_pass(pass).ok_or_else(|| {
            format!(
                "{} holds no deny list of the round's pass; refusing to attribute with another",
                pass.display()
            )
        })?,
        None => edge.current_deny()?,
    };
    let own_commits = o
        .after_pass
        .as_deref()
        .map(vm::round_commits_of_pass)
        .unwrap_or_default();
    let (mut runner, mut ops) = edge.open(&suites, changed, &deny, own_commits)?;
    let end = drive::attribute_round(&mut runner, &mut ops, &suites, members);
    let end = edge.settle(&mut runner, &mut ops, end);
    let mended = edge.mended(&ops);
    Ok(outcome(end, mended, || edge.head()).line())
}

fn outcome(
    end: Result<drive::RoundEnd, String>,
    mended: bool,
    head: impl FnOnce() -> String,
) -> Attribution {
    match end {
        Ok(drive::RoundEnd::Land {
            members,
            attribution_secs,
        }) => Attribution::Land {
            members: members.into_iter().map(|m| (m.id, m.tip)).collect(),
            attribution_secs,
            mended,
            head: head(),
        },
        Ok(drive::RoundEnd::Blocked(why)) => Attribution::Blocked(why),
        // A held eject is not a refusal: the scheduler reads it from `Blocked` and issues it again.
        Ok(drive::RoundEnd::EjectRefused(why)) if HeldEject::parse(&why).is_some() => {
            Attribution::Blocked(why)
        }
        Ok(drive::RoundEnd::EjectRefused(why)) => Attribution::EjectRefused(why),
        Ok(drive::RoundEnd::Emptied(why)) => Attribution::Emptied(why),
        Ok(drive::RoundEnd::Faulted(why) | drive::RoundEnd::Stalled(why)) => {
            Attribution::Faulted(why)
        }
        Ok(drive::RoundEnd::Environment(why)) => Attribution::Environment(why),
        Ok(drive::RoundEnd::SetupFault(line)) => Attribution::SetupFault(line),
        Ok(drive::RoundEnd::Abandoned) => Attribution::Abandoned,
        Ok(drive::RoundEnd::FlipLimit { tests }) => Attribution::FlipLimit(tests),
        Err(e) if crate::attribute::is_round_vm_fault(&e) => {
            Attribution::Fault(format!("the attribution did not finish: {e}"))
        }
        Err(e) => Attribution::Blocked(format!("the attribution did not finish: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_test_id::test_id;

    #[test_id(t6wsh40)]
    #[test]
    fn a_refused_eject_is_reported_as_one_and_a_held_eject_as_blocked() {
        let said = |why: &str| {
            outcome(
                Ok(drive::RoundEnd::EjectRefused(why.into())),
                false,
                String::new,
            )
        };
        let refused = "eject of m1 from b refused: no";
        assert_eq!(said(refused), Attribution::EjectRefused(refused.into()));
        let held = format!(
            "{}{}",
            batcher_pure::cut::EJECT_HELD,
            r#"{"id":"m1","reason":"r","csv":"","said":""}"#
        );
        assert_eq!(said(&held), Attribution::Blocked(held.clone()));
    }
}
