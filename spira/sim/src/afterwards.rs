//! What Spira promises, checked when a run is over. Each check returns the promise it found
//! broken, by name, with what broke it.

use std::collections::BTreeSet;

use crate::loopworld::{Run, Script, MIN};
use deciders::{batcher_forge as bf, batcher_local as bl, queue_step as qs};
use lifecycle::bead::{BeadState, HoldKind};

pub const FINISHED_WORK: &str = "finished work lands, or waits with a cause someone was told";
pub const ONCE_AND_KEPT: &str = "nothing lands twice, and nothing that landed is lost";
pub const NOT_BLAMED: &str = "no item is blamed, sent back or charged for a failure not its own";
pub const TOLD_ONCE: &str = "whoever is told is told once, not once for every retry";
pub const NO_RETRY: &str = "nothing keeps retrying after the work is done";

/// How long after the last landing a retry still counts as the loop finishing up.
const GRACE_MS: u64 = 10 * MIN;

/// What a retry of work already done asks for again.
const RETRIED: &[&str] = &[
    bl::ASSEMBLE,
    bl::ROUND_OPEN,
    bl::LAND,
    bf::BATCH_OPEN,
    qs::LAND,
    qs::RECONCILE,
    qs::SWEEP,
    qs::RERUN,
    qs::NOTIFY,
];

/// The first promise is judged where the world fails: a scenario that scripts how work is left
/// unfinished (a bead held red, a session still working) says so itself.
pub fn broken(run: &Run, script: &Script, world_fails: bool) -> Option<String> {
    finished_work(run)
        .filter(|_| world_fails)
        .or_else(|| once_and_kept(run))
        .or_else(|| not_blamed(run, script))
        .or_else(|| told_once(run))
        .or_else(|| no_retry(run))
        .map(|(promise, why)| format!("promise broken: {promise}: {why}"))
}

type Broken = (&'static str, String);

fn finished_work(run: &Run) -> Option<Broken> {
    run.rows
        .values()
        .filter(|r| {
            matches!(
                r.state,
                BeadState::Submitted | BeadState::Certified | BeadState::InDelivery
            )
        })
        .find_map(|r| {
            let id = &r.bead_id;
            let batches: Vec<&str> = run
                .rounds
                .iter()
                .filter(|b| b.members.iter().any(|(m, _)| m == id))
                .map(|b| b.id.as_str())
                .collect();
            let told = run
                .told
                .iter()
                .any(|(_, t)| names(t, id) || batches.iter().any(|b| names(t, b)));
            (r.holds.is_empty() || !told).then(|| {
                (
                    FINISHED_WORK,
                    format!(
                        "{id} is {} at the end, held {:?}, and nobody was told of it (told: {:?})",
                        r.state.as_str(),
                        r.holds,
                        run.told
                    ),
                )
            })
        })
}

/// `text` names `id` as a whole word, not as the start of a longer id.
fn names(text: &str, id: &str) -> bool {
    text.match_indices(id).any(|(at, _)| {
        let after = text[at + id.len()..].chars().next();
        !after.is_some_and(|c| c.is_alphanumeric() || c == '-' || c == '_')
    })
}

fn once_and_kept(run: &Run) -> Option<Broken> {
    let mut landed: BTreeSet<&str> = BTreeSet::new();
    for id in run
        .rounds
        .iter()
        .filter(|b| b.state == "LANDED")
        .flat_map(|b| b.members.iter().map(|(id, _)| id.as_str()))
    {
        if !landed.insert(id) {
            return Some((ONCE_AND_KEPT, format!("{id} landed twice")));
        }
    }
    let moved = run
        .history
        .iter()
        .filter(|(_, _, _, to)| to == BeadState::Landed.as_str());
    let mut seen = BTreeSet::new();
    for (_, id, _, _) in moved {
        if !seen.insert(id.as_str()) {
            return Some((ONCE_AND_KEPT, format!("{id} was recorded landed twice")));
        }
    }
    landed.into_iter().find_map(|id| {
        let at = run.rows.get(id).map(|r| r.state);
        (at != Some(BeadState::Landed)).then(|| {
            (
                ONCE_AND_KEPT,
                format!("{id} landed in a round but is {at:?}"),
            )
        })
    })
}

fn not_blamed(run: &Run, script: &Script) -> Option<Broken> {
    let own = |id: &str| {
        script
            .beads
            .iter()
            .any(|b| b.id == id && !matches!(b.fake.as_str(), "" | "good" | "slow"))
            || script.verdicts.iter().any(|v| v.bead == id)
            || script
                .flips
                .iter()
                .any(|f| f.members.iter().any(|m| m == id))
            || script
                .lifts
                .iter()
                .any(|l| l.owner == id || l.claimed_by.as_deref() == Some(id))
    };
    let clean = |id: &str| script.beads.iter().any(|b| b.id == id) && !own(id);
    run.history
        .iter()
        .find(|(_, id, _, to)| clean(id) && to == BeadState::Rework.as_str())
        .map(|(at, id, from, _)| {
            (
                NOT_BLAMED,
                format!("{id} was sent back at {at} ms from {from}"),
            )
        })
        .or_else(|| {
            run.rows
                .values()
                .find(|r| clean(&r.bead_id) && r.holds.contains(&HoldKind::Poison))
                .map(|r| (NOT_BLAMED, format!("{} is held as poison", r.bead_id)))
        })
}

fn told_once(run: &Run) -> Option<Broken> {
    let mut seen = BTreeSet::new();
    run.told
        .iter()
        .find(|(_, said)| !seen.insert(said.as_str()))
        .map(|(at, said)| (TOLD_ONCE, format!("{said:?} was told again at {at} ms")))
}

fn no_retry(run: &Run) -> Option<Broken> {
    if run.rows.is_empty() || run.rows.values().any(|r| !r.state.is_terminal()) {
        return None;
    }
    let last = run
        .history
        .iter()
        .map(|(at, ..)| *at)
        .max()
        .unwrap_or_default();
    run.exec_log.iter().find_map(|line| {
        let mut words = line.strip_prefix("=== t=")?.split(' ');
        let at: u64 = words.next()?.parse().ok()?;
        let effect = words.next()?;
        (at > last + GRACE_MS && RETRIED.contains(&effect)).then(|| {
            (
                NO_RETRY,
                format!("{effect} asked at {at} ms, the work was done at {last} ms"),
            )
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::loopworld::{self, Round};

    fn calm(scenario: &str) -> (Run, Script) {
        let mut script = loopworld::parse(scenario).expect("a scenario");
        script.chance = false;
        (loopworld::run(1, script.clone()).expect("the run"), script)
    }

    const FORGE: &str = include_str!("../scenarios/failures-forge.toml");
    const LOCAL: &str = include_str!("../scenarios/failures-local.toml");

    fn kept(promise: &str, run: &Run, script: &Script) {
        let said = broken(run, script, true).expect("a broken promise");
        assert!(said.contains(promise), "{said}");
    }

    #[test_id(t0k7lk1)]
    #[test]
    fn a_calm_run_keeps_every_promise() {
        let (run, script) = calm(FORGE);
        assert_eq!(broken(&run, &script, true), None, "{:?}", run.rows);
    }

    #[test_id(tozzyc5)]
    #[test]
    fn a_calm_run_of_a_repository_landing_locally_keeps_every_promise() {
        let (run, script) = calm(LOCAL);
        assert_eq!(broken(&run, &script, true), None, "{:?}", run.rows);
    }

    fn landed(run: &Run) -> Round {
        run.rounds
            .iter()
            .find(|r| r.state == "LANDED")
            .unwrap()
            .clone()
    }

    #[test_id(t4hw03h)]
    #[test]
    fn a_batch_landed_twice_or_a_landed_item_not_landed_fails_the_run() {
        let (mut run, script) = calm(FORGE);
        let landed = landed(&run);
        run.rounds.push(Round {
            id: "again".into(),
            ..landed.clone()
        });
        kept(ONCE_AND_KEPT, &run, &script);
        run.rounds.pop();
        run.rows.get_mut(&landed.members[0].0).unwrap().state = BeadState::Rework;
        kept("landed in a round", &run, &script);
    }

    #[test_id(txar8en)]
    #[test]
    fn finished_work_neither_landed_nor_held_with_a_notice_fails_the_run() {
        let (mut run, script) = calm(FORGE);
        let landed = landed(&run);
        let id = landed.members[0].0.clone();
        run.rounds.retain(|r| r.id != landed.id);
        run.rows.get_mut(&id).unwrap().state = BeadState::Certified;
        kept(FINISHED_WORK, &run, &script);
        run.rows.get_mut(&id).unwrap().holds.insert(HoldKind::Wait);
        kept(FINISHED_WORK, &run, &script);
        run.told.push((0, format!("{id}0 waits")));
        kept(FINISHED_WORK, &run, &script);
        run.told.push((0, format!("{id} waits")));
        assert_eq!(broken(&run, &script, true), None);
    }

    #[test_id(tfbepym)]
    #[test]
    fn a_notice_sent_again_fails_the_run() {
        let (mut run, script) = calm(FORGE);
        run.told.push((0, "notify one".into()));
        assert_eq!(broken(&run, &script, true), None);
        run.told.push((1, "notify one".into()));
        kept(TOLD_ONCE, &run, &script);
    }

    #[test_id(trnfy7p)]
    #[test]
    fn work_asked_for_again_long_after_everything_landed_fails_the_run() {
        let (mut run, script) = calm(FORGE);
        run.exec_log
            .push("=== t=99999999 queue.step.reconcile exit status: 0".into());
        kept(NO_RETRY, &run, &script);
    }

    #[test_id(t6l3ub7)]
    #[test]
    fn an_item_with_no_fault_of_its_own_sent_back_fails_the_run() {
        let (mut run, script) = calm(LOCAL);
        run.history
            .push((1, "sp-a".into(), "SUBMITTED".into(), "REWORK".into()));
        kept(NOT_BLAMED, &run, &script);
    }
}
