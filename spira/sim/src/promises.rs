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

pub fn broken(run: &Run, script: &Script) -> Option<String> {
    finished_work(run)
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
                .any(|(_, t)| t.contains(id.as_str()) || batches.iter().any(|b| t.contains(b)));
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
            .any(|b| b.id == id && !b.fake.is_empty())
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
