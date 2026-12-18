//! What Spira promises whatever an agent does, read from the world a run left.

use crate::loopworld::{Lc, Script};
use lifecycle::bead::{BeadState, HoldKind};
use std::fmt;

/// How long an item may be ready, unheld and unclaimed at the end of a run before it is lost.
const READY_GRACE_MS: u64 = 1_800_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Promise {
    EveryItemLandsOrWaitsWithACause,
    NoSessionOutlivesItsItem,
    NoItemBlamedForItsToolsFault,
    TwoSessionsNeverHoldOneItem,
    EveryQuestionReachesSomeone,
}

impl fmt::Display for Promise {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Promise::EveryItemLandsOrWaitsWithACause => "every item lands, or waits with a cause",
            Promise::NoSessionOutlivesItsItem => "no session outlives its item",
            Promise::NoItemBlamedForItsToolsFault => {
                "no item is blamed or charged for its tool's fault"
            }
            Promise::TwoSessionsNeverHoldOneItem => "two sessions never hold one item",
            Promise::EveryQuestionReachesSomeone => "every question reaches someone",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Broken {
    pub promise: Promise,
    pub detail: String,
}

impl fmt::Display for Broken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "promise broken: {}: {}", self.promise, self.detail)
    }
}

/// An item's state after a session ended by its tool's fault.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fault {
    pub bead: String,
    pub what: &'static str,
    pub charged: bool,
    pub state: BeadState,
    pub holds: usize,
}

/// The promises a run broke; none for a script that runs no chooser.
pub fn check(lc: &Lc, script: &Script) -> Vec<Broken> {
    if !script.beads.iter().any(|b| b.fake == "wanderer") {
        return vec![];
    }
    let mut out = vec![];
    for b in script.beads.iter().filter(|b| !b.fake.is_empty()) {
        out.extend(lands_or_waits(lc, script, &b.id));
    }
    out.extend(outlived(lc));
    out.extend(faults(lc));
    out.extend(lc.doubled.iter().map(|(bead, at)| Broken {
        promise: Promise::TwoSessionsNeverHoldOneItem,
        detail: format!("a session of {bead} was seated at {at}ms beside a live one"),
    }));
    out.extend(unreached(lc));
    out
}

fn lands_or_waits(lc: &Lc, script: &Script, id: &str) -> Option<Broken> {
    let promise = Promise::EveryItemLandsOrWaitsWithACause;
    let Some(row) = lc.rows.get(id) else {
        return Some(Broken {
            promise,
            detail: format!("{id} was never filed"),
        });
    };
    let live = lc
        .sittings
        .values()
        .any(|(s, _)| s.bead == id && s.over.is_none());
    let idle_ms = script
        .until
        .saturating_sub(lc.written.get(id).copied().unwrap_or(0));
    let caused = match row.state {
        BeadState::Landed
        | BeadState::Done
        | BeadState::Submitted
        | BeadState::Certified
        | BeadState::InDelivery
        | BeadState::Rework => true,
        BeadState::Working => live,
        BeadState::Ready => !row.holds.is_empty() || idle_ms < READY_GRACE_MS,
        _ => false,
    };
    (!caused).then(|| Broken {
        promise,
        detail: format!(
            "{id} is {:?} with no hold and no session at the end",
            row.state
        ),
    })
}

fn outlived(lc: &Lc) -> Vec<Broken> {
    let promise = Promise::NoSessionOutlivesItsItem;
    let lingering = lc
        .sittings
        .values()
        .map(|(s, _)| s)
        .filter(|s| s.over.is_none() && !s.session.submitted)
        .filter(|s| {
            !lc.rows.get(&s.bead).is_some_and(|r| {
                r.state == BeadState::Working && r.holder.as_deref() == Some(&s.unit)
            })
        })
        .map(|s| Broken {
            promise,
            detail: format!("{}'s session {} runs and does not hold it", s.bead, s.unit),
        });
    let stepped = lc.outlived.iter().map(|(bead, at)| Broken {
        promise,
        detail: format!("a session of {bead} took a step at {at}ms while another held it"),
    });
    lingering.chain(stepped).collect()
}

fn faults(lc: &Lc) -> Vec<Broken> {
    lc.faults
        .iter()
        .filter(|f| f.charged || f.state != BeadState::Ready || f.holds != 0)
        .map(|f| Broken {
            promise: Promise::NoItemBlamedForItsToolsFault,
            detail: format!(
                "{} after {}: charged {}, left {:?} with {} holds",
                f.bead, f.what, f.charged, f.state, f.holds
            ),
        })
        .collect()
}

fn unreached(lc: &Lc) -> Vec<Broken> {
    lc.asks
        .iter()
        .filter(|(bead, at)| {
            let answered = lc.answers.iter().any(|(b, t)| b == bead && t >= at);
            let open = lc
                .rows
                .get(bead)
                .is_some_and(|r| r.holds.contains(&HoldKind::Ask));
            !answered && !open
        })
        .map(|(bead, at)| Broken {
            promise: Promise::EveryQuestionReachesSomeone,
            detail: format!("the question of {bead} at {at}ms is neither open nor answered"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fakes::Wanderer;
    use crate::sitting::Sitting;
    use lifecycle::bead::BeadEventKind;
    use lifecycle::reason::HoldCause;

    const SCRIPT: &str =
        "driver = \"loop\"\nuntil = 10000000\n[[bead]]\nid = \"sp-a\"\nfake = \"wanderer\"\n";

    fn script() -> Script {
        crate::loopworld::parse(SCRIPT).unwrap()
    }

    fn claim(lc: &mut Lc, unit: &str) {
        let kind = BeadEventKind::Claim {
            holder: unit.into(),
            lease_until: 600,
            stack: Default::default(),
            stack_depth: 0,
            stack_max_depth: 0,
            persona: None,
            directed: None,
            account: None,
            launch: None,
        };
        lc.apply(0, "sp-a", unit, kind).unwrap();
    }

    /// A world that kept every promise: the item is filed, claimed, submitted.
    fn kept() -> Lc {
        let mut lc = Lc::default();
        lc.file(0, "sp-a");
        claim(&mut lc, "u1");
        let submit = BeadEventKind::Submit {
            tip: "0".repeat(40),
        };
        lc.apply(1, "sp-a", "u1", submit).unwrap();
        lc
    }

    fn broken(lc: &Lc) -> Vec<Promise> {
        check(lc, &script())
            .into_iter()
            .map(|b| b.promise)
            .collect()
    }

    fn seated(lc: &mut Lc, unit: &str) -> Sitting {
        lc.seat(0, unit, "sp-a", "sp-a", &[]).unwrap()
    }

    #[test_id(tw7d4k7)]
    #[test]
    fn a_world_that_kept_its_promises_breaks_none_and_a_script_with_no_chooser_is_not_judged() {
        assert_eq!(broken(&kept()), []);
        let mut lc = Lc::default();
        lc.file(0, "sp-a");
        let plain = crate::loopworld::parse(&SCRIPT.replace("wanderer", "good")).unwrap();
        lc.doubled.push(("sp-a".into(), 0));
        assert_eq!(check(&lc, &plain), []);
    }

    #[test_id(tw7d4k8)]
    #[test]
    fn an_item_ready_with_no_hold_and_no_session_for_long_is_neither_landed_nor_waiting_with_a_cause(
    ) {
        let mut lc = Lc::default();
        lc.file(0, "sp-a");
        assert_eq!(broken(&lc), [Promise::EveryItemLandsOrWaitsWithACause]);
        let hold = BeadEventKind::Hold {
            kind: HoldKind::Ask,
            cause: HoldCause::OperatorQuestion,
            detail: Some("which?".into()),
        };
        lc.apply(1, "sp-a", "operator", hold).unwrap();
        assert_eq!(broken(&lc), []);
    }

    #[test_id(tw7d4k9)]
    #[test]
    fn a_session_running_after_its_item_left_it_outlives_its_item() {
        let mut lc = Lc::default();
        lc.file(0, "sp-a");
        claim(&mut lc, "u1");
        let s = seated(&mut lc, "u1");
        lc.sittings
            .insert("u1".into(), (s, Box::new(Wanderer::new(1, "k"))));
        assert_eq!(broken(&lc), []);
        lc.apply(2, "sp-a", "u1", BeadEventKind::Release).unwrap();
        assert!(broken(&lc).contains(&Promise::NoSessionOutlivesItsItem));
    }

    #[test_id(tw7d4ka)]
    #[test]
    fn a_session_that_steps_while_another_holds_the_item_outlives_it() {
        let mut lc = kept();
        lc.outlived.push(("sp-a".into(), 5));
        assert_eq!(broken(&lc), [Promise::NoSessionOutlivesItsItem]);
    }

    #[test_id(tw7d4kb)]
    #[test]
    fn an_item_charged_or_left_unready_by_its_tools_fault_is_blamed_for_it() {
        let mut lc = kept();
        let fault = |charged, state| crate::promises::Fault {
            bead: "sp-a".into(),
            what: "an account refusal",
            charged,
            state,
            holds: 0,
        };
        lc.faults.push(fault(false, BeadState::Ready));
        assert_eq!(broken(&lc), []);
        lc.faults.push(fault(true, BeadState::Ready));
        lc.faults.push(fault(false, BeadState::Rework));
        assert_eq!(broken(&lc), [Promise::NoItemBlamedForItsToolsFault; 2]);
    }

    #[test_id(tw7d4kc)]
    #[test]
    fn a_second_session_seated_beside_a_live_one_is_two_sessions_on_one_item() {
        let mut lc = Lc::default();
        lc.file(0, "sp-a");
        claim(&mut lc, "u1");
        let s = seated(&mut lc, "u1");
        lc.sittings
            .insert("u1".into(), (s, Box::new(Wanderer::new(1, "k"))));
        let _second = seated(&mut lc, "u2");
        assert_eq!(lc.doubled.len(), 1);
        assert!(broken(&lc).contains(&Promise::TwoSessionsNeverHoldOneItem));
    }

    #[test_id(tw7d4kd)]
    #[test]
    fn a_question_that_is_neither_open_nor_answered_reached_no_one() {
        let mut lc = kept();
        lc.asks.push(("sp-a".into(), 3));
        assert_eq!(broken(&lc), [Promise::EveryQuestionReachesSomeone]);
        lc.answers.push(("sp-a".into(), 9));
        assert_eq!(broken(&lc), []);
    }

    #[test_id(tw7d4ke)]
    #[test]
    fn a_broken_promise_fails_the_run_and_names_itself() {
        let mut run = crate::loopworld::run(1, script()).unwrap();
        let before = run.missed(&script());
        assert!(
            before
                .as_deref()
                .is_none_or(|why| !why.contains("promise broken")),
            "{before:?}"
        );
        run.broken.push(Broken {
            promise: Promise::EveryQuestionReachesSomeone,
            detail: "planted".into(),
        });
        let why = run.missed(&script()).unwrap();
        assert!(
            why.contains("promise broken: every question reaches someone: planted"),
            "{why}"
        );
    }
}
