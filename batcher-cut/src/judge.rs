//! `batcher attribute`'s judgement: which suites and reds are attributed, what the pass
//! followed allows, and how the round's end becomes the outcome line. What touches git, the
//! environment or a process is behind [`Edge`], so a replay judges a saved round with the same code.

use std::collections::BTreeMap;

use batcher::core::Member;
use batcher::drive::{self, RoundOps, RoundRunner};

use crate::attribute::Attribution;
use crate::io::HeldEject;
use crate::opts::Opts;
use crate::seeds::SeedRed;
use crate::vm;

/// What the judgement reaches outside itself for.
pub trait Edge {
    type Runner: RoundRunner;
    type Ops: RoundOps;
    /// Each member's paths changed against the round's base.
    fn changed(&self, members: &[Member]) -> BTreeMap<String, Vec<String>>;
    /// The seeded-run red standing against the round tree: no pass ran it.
    fn seed_red(&self) -> Option<SeedRed> {
        None
    }
    /// The member whose merge turns `red` red on the round tree; `None` when the run passes there.
    fn culprit(&self, _red: &SeedRed, _members: &[Member]) -> Result<Option<String>, String> {
        Err("no seeded run can be played again".into())
    }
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
    if let Some(red) = edge.seed_red() {
        return Ok(attribute_seeds(edge, &suites, changed, members, &red).line());
    }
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

/// Whatever stops a seeded-run red from being attributed ends the round unjudged, so the same
/// tips are not cut again.
fn attribute_seeds<E: Edge>(
    edge: &mut E,
    suites: &[String],
    changed: BTreeMap<String, Vec<String>>,
    members: Vec<Member>,
    red: &SeedRed,
) -> Attribution {
    let judged = edge.current_deny().and_then(|deny| {
        let (mut runner, mut ops) = edge.open(suites, changed, &deny, Default::default())?;
        let end =
            drive::return_for_seeds(&mut ops, members, &red.said, |left| edge.culprit(red, left));
        edge.settle(&mut runner, &mut ops, end)
    });
    match judged {
        Ok(end) => outcome(Ok(end), false, || edge.head()),
        Err(why) => {
            Attribution::Faulted(format!("{}; it could not be attributed: {why}", red.said))
        }
    }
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

    struct Seeded<'a> {
        saved: crate::replay_run::ReplayEdge<'a>,
        /// The answers to each replay of the run, in order.
        culprits: std::cell::RefCell<Vec<Result<Option<String>, String>>>,
    }

    impl<'a> Edge for Seeded<'a> {
        type Runner = crate::replay_run::ReplayRunner;
        type Ops = crate::replay_run::ReplayOps;

        fn seed_red(&self) -> Option<SeedRed> {
            Some(SeedRed {
                scenario: "world-a".into(),
                seed: 41,
                said: "world-a seed 41: run failed\nbatcher asked w hel.new".into(),
            })
        }
        fn culprit(&self, _: &SeedRed, _: &[Member]) -> Result<Option<String>, String> {
            self.culprits.borrow_mut().remove(0)
        }
        fn changed(&self, m: &[Member]) -> BTreeMap<String, Vec<String>> {
            self.saved.changed(m)
        }
        fn current_deny(&self) -> Result<vm::DenySnapshot, String> {
            Ok(vm::DenySnapshot {
                text: String::new(),
                at: 0,
                lifted: vec![],
                claimed: vec![],
            })
        }
        fn open(
            &mut self,
            suites: &[String],
            changed: BTreeMap<String, Vec<String>>,
            deny: &vm::DenySnapshot,
            own: vm::RoundCommits,
        ) -> Result<(Self::Runner, Self::Ops), String> {
            self.saved.open(suites, changed, deny, own)
        }
        fn settle(
            &mut self,
            r: &mut Self::Runner,
            o: &mut Self::Ops,
            end: Result<drive::RoundEnd, String>,
        ) -> Result<drive::RoundEnd, String> {
            self.saved.settle(r, o, end)
        }
        fn mended(&self, _: &Self::Ops) -> bool {
            false
        }
        fn current(&self, b: &str) -> Result<Vec<String>, String> {
            self.saved.current(b)
        }
        fn head(&self) -> String {
            self.saved.head()
        }
    }

    /// The attribution of a seed red after a pass that left no deny list, and what was ejected.
    fn seeded(culprits: &[Result<Option<&str>, &str>]) -> (Attribution, crate::replay_run::Done) {
        let dir = testkit::TempDir::new("judge-seeded");
        let at = dir.path();
        std::fs::create_dir_all(at.join("results")).unwrap();
        std::fs::write(
            at.join("round.json"),
            r#"{"batch":"b","base":"s","cut_head":"h","head":"h","members":[],"red_suites":[],"place":null,"round_commit_paths":[]}"#,
        )
        .unwrap();
        std::fs::write(at.join("expect.json"), r#"{"ejected":[],"survivors":[]}"#).unwrap();
        let fixture = crate::replay_run::Fixture::load(at, &at.join("scratch")).unwrap();
        let mut edge = Seeded {
            saved: crate::replay_run::ReplayEdge::new(&fixture),
            culprits: std::cell::RefCell::new(
                culprits
                    .iter()
                    .map(|c| c.map(|id| id.map(str::to_string)).map_err(str::to_string))
                    .collect(),
            ),
        };
        let o = Opts {
            after_pass: Some(at.join("results")),
            ..Opts::default()
        };
        let members = ["m1", "m2", "m3"].map(|id| bare_member(id, "tip")).to_vec();
        let line = attribute(&o, &mut edge, members, Ok(vec![])).unwrap();
        let done = std::mem::take(&mut *edge.saved.done.borrow_mut());
        (Attribution::parse(&line).unwrap(), done)
    }

    #[test_id(tdc615s)]
    #[test]
    fn a_seed_red_returns_the_member_tied_to_it_alone_with_the_whole_message() {
        let (end, done) = seeded(&[Ok(Some("m2")), Ok(None)]);
        let Attribution::Land { members, .. } = end else {
            panic!("{end:?}");
        };
        let left: Vec<&str> = members.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(left, ["m1", "m3"]);
        assert_eq!(done.ejected, ["m2"]);
        let (_, why) = &done.evidence[0];
        assert!(
            why.contains("world-a seed 41") && why.contains("batcher asked w hel.new"),
            "{why}"
        );
    }

    #[test_id(tu7i8ac)]
    #[test]
    fn a_seed_red_tied_to_no_member_ends_the_round_unjudged_and_ejects_nobody() {
        let (end, done) = seeded(&[Err("the simulator did not build")]);
        assert!(matches!(end, Attribution::Faulted(_)), "{end:?}");
        assert!(done.ejected.is_empty());
    }

    #[test_id(tyj39cu)]
    #[test]
    fn a_run_still_red_after_one_member_left_returns_the_next_before_the_rest_land() {
        let (end, done) = seeded(&[Ok(Some("m1")), Ok(Some("m3")), Ok(None)]);
        let Attribution::Land { members, .. } = end else {
            panic!("{end:?}");
        };
        assert_eq!(members, [("m2".to_string(), "tip".to_string())]);
        assert_eq!(done.ejected, ["m1", "m3"]);
    }
}
