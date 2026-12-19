//! The simulated world's failures: each can be asked for by a script at an exact moment, all
//! happen in seeded runs, and a seed plays the same run twice. A run that breaks a promise is
//! pinned to the seed that broke it, so a mistake fixed later asks for its seed to be dropped.

use std::collections::BTreeSet;

use sim::weather::{Failure, ALL};
use spira_sim::loopworld::{self, Run, Script};

const FORGE: &str = include_str!("../../scenarios/failures-forge.toml");
const LOCAL: &str = include_str!("../../scenarios/failures-local.toml");

/// The seeds each scenario is played under.
const SEEDS: std::ops::RangeInclusive<u64> = 1..=12;

/// Seeds whose run breaks a promise on today's code, each with the failure it met. Each is a
/// mistake found by the simulation and filed on its own.
const FOUND_FORGE: &[u64] = &[];
const FOUND_LOCAL: &[u64] = &[];

fn script(text: &str, chance: bool) -> Script {
    let mut script = loopworld::parse(text).expect("a scenario");
    script.chance = chance;
    script
}

fn played(seed: u64, text: &str) -> (Run, Script) {
    let s = script(text, true);
    (loopworld::run(seed, s.clone()).expect("the run"), s)
}

fn happened(run: &Run) -> BTreeSet<Failure> {
    run.failures.iter().map(|(_, f, _)| *f).collect()
}

/// A failure asked for at a moment of the forge scenario: what it befalls, and when.
const SCRIPTED: &[(&str, &str, u64)] = &[
    ("step-ends-badly", "queue.step", 0),
    ("no-answer", "batcher.forge.observe", 600_000),
    ("refused", "batcher.forge.batch_open", 600_000),
    ("answer-lost", "batcher.forge.batch_open", 600_000),
    ("late-answer", "queue.step.forge_read", 700_000),
    ("twice", "bead/sp-fg2/state", 720_000),
    ("restart", "", 2_900_000),
];

pub fn every_failure_can_be_asked_for_at_an_exact_moment() -> Result<(), String> {
    let kinds: BTreeSet<Failure> = SCRIPTED
        .iter()
        .map(|(f, ..)| Failure::parse(f).expect("a failure"))
        .collect();
    if kinds != ALL.into_iter().collect() {
        return Err(format!("the table asks for {kinds:?}, not every failure"));
    }
    for (failure, on, at) in SCRIPTED {
        let text = format!("{FORGE}\n[[fail]]\non = {on:?}\nat = {at}\nfailure = {failure:?}\n");
        let s = script(&text, false);
        let run = loopworld::run(1, s.clone())?;
        let saw: Vec<_> = run
            .failures
            .iter()
            .filter(|(when, f, what)| f.name() == *failure && *what == *on && when >= at)
            .collect();
        if saw.len() != 1 {
            return Err(format!(
                "{failure} on {on:?} at {at}: it happened {} times: {:?}",
                saw.len(),
                run.failures
            ));
        }
        if let Some(why) = run.missed(&s) {
            return Err(format!("{failure} on {on:?} at {at}: {why}"));
        }
    }
    Ok(())
}

/// Failures at the exact moment a seeded run once broke a promise, each with the scenario it was met in.
const BROKE_A_PROMISE: &[(&str, &str, &str, u64, &str)] = &[
    (
        LOCAL,
        "step-ends-badly",
        "batcher.local",
        120_000,
        "a round abandoned with work still waiting",
    ),
    (
        FORGE,
        "restart",
        "",
        2_595_977,
        "a batch opened with nothing else to wake its settlement",
    ),
];

pub fn a_failure_at_a_moment_that_once_broke_a_promise_keeps_it() -> Result<(), String> {
    for (scenario, failure, on, at, what) in BROKE_A_PROMISE {
        let text = format!("{scenario}\n[[fail]]\non = {on:?}\nat = {at}\nfailure = {failure:?}\n");
        let s = script(&text, false);
        let run = loopworld::run(1, s.clone())?;
        if !run
            .failures
            .iter()
            .any(|(_, f, w)| f.name() == *failure && w == on)
        {
            return Err(format!(
                "{what}: {failure} did not happen: {:?}",
                run.failures
            ));
        }
        if let Some(why) = run.missed(&s) {
            return Err(format!("{what}: {why}"));
        }
    }
    Ok(())
}

pub fn seeded_runs_meet_every_failure_and_keep_every_promise_but_those_found() -> Result<(), String>
{
    let plays: Vec<_> = [("forge", FORGE, FOUND_FORGE), ("local", LOCAL, FOUND_LOCAL)]
        .into_iter()
        .flat_map(|(name, text, found)| SEEDS.map(move |seed| (name, text, found, seed)))
        .collect();
    let runs: Vec<_> = std::thread::scope(|scope| {
        let handles: Vec<_> = plays
            .iter()
            .map(|&(_, text, _, seed)| scope.spawn(move || played(seed, text)))
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("a played run"))
            .collect()
    });
    let mut met = BTreeSet::new();
    for ((name, _, found, seed), (run, s)) in plays.into_iter().zip(runs) {
        met.extend(happened(&run));
        match (run.missed(&s), found.contains(&seed)) {
            (Some(why), false) => return Err(format!("{name} seed {seed}: {why}")),
            (None, true) => {
                return Err(format!(
                    "{name} seed {seed} keeps every promise now: drop it from the seeds found"
                ))
            }
            _ => {}
        }
    }
    let missing: Vec<_> = ALL.into_iter().filter(|f| !met.contains(f)).collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!("no seeded run met {missing:?}"))
    }
}

/// Every field of a run but the wall clock it took.
fn determined(r: &Run) -> Vec<(&'static str, String)> {
    vec![
        ("journal", format!("{:?}", r.trace)),
        ("effects", format!("{:?}", r.exec_log)),
        ("failures", format!("{:?}", r.failures)),
        ("store history", format!("{:?}", r.history)),
        ("store rows", format!("{:?}", r.rows)),
        ("refusals", format!("{:?}", r.refused)),
        ("rounds", format!("{:?}", r.rounds)),
        ("landings", format!("{:?} {:?}", r.forge_landed, r.lands)),
        ("notices", format!("{:?}", r.told)),
        ("claims", format!("{:?} {:?}", r.claims, r.claimed_at)),
        ("unread", format!("{:?}", r.unread)),
        ("asked", format!("{:?}", r.asked)),
        ("spawned", format!("{}", r.spawned)),
    ]
}

pub fn the_same_seed_played_twice_gives_the_same_run() -> Result<(), String> {
    for (seed, text) in [(1, FORGE), (5, FORGE), (2, LOCAL), (8, LOCAL)] {
        let (a, _) = played(seed, text);
        let (b, _) = played(seed, text);
        for ((what, x), (_, y)) in determined(&a).into_iter().zip(determined(&b)) {
            if x != y {
                return Err(format!(
                    "seed {seed} played two different runs: the {what} differ"
                ));
            }
        }
        let (other, _) = played(seed + 1, text);
        if other.failures == a.failures {
            return Err(format!(
                "seeds {seed} and {} met the same weather",
                seed + 1
            ));
        }
    }
    Ok(())
}
