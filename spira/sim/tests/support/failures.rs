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
const FOUND_FORGE: &[u64] = &[1, 3, 4];
const FOUND_LOCAL: &[u64] = &[5, 7];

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
    ("twice", "bead/sp-fg2/state", 2_400_000),
    ("restart", "", 7_000_000),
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

pub fn seeded_runs_meet_every_failure_and_keep_every_promise_but_those_found() -> Result<(), String>
{
    let mut met = BTreeSet::new();
    for (name, text, found) in [("forge", FORGE, FOUND_FORGE), ("local", LOCAL, FOUND_LOCAL)] {
        for seed in SEEDS {
            let (run, s) = played(seed, text);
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
    }
    let missing: Vec<_> = ALL.into_iter().filter(|f| !met.contains(f)).collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!("no seeded run met {missing:?}"))
    }
}

pub fn the_same_seed_played_twice_gives_the_same_run() -> Result<(), String> {
    for (seed, text) in [(3, FORGE), (5, LOCAL)] {
        let (a, _) = played(seed, text);
        let (b, _) = played(seed, text);
        let differs = [
            ("journal", a.trace != b.trace),
            ("effects", a.exec_log != b.exec_log),
            ("failures", a.failures != b.failures),
            ("store history", a.history != b.history),
            ("notices", a.told != b.told),
        ];
        if let Some((what, _)) = differs.iter().find(|(_, d)| *d) {
            return Err(format!(
                "seed {seed} played two different runs: the {what} differ"
            ));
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
