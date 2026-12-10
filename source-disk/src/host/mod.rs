//! What the sentinel's host checks read: units, cgroup counters, pressure and disk, the checkout
//! and its unit files, podman, the release store and the deploy markers. Each fact is the answer
//! to one message, read for the decider named beside it; the deciding is the decider's.

mod build_cpu;
mod deploy_faults;
mod drift;
mod leftovers;
mod release_store;
mod units_releases;

use crate::sentinel::Env;

/// The facts this module answers, by the name the program publishes them under.
#[cfg(test)]
pub const FACTS: &[&str] = &[[
    release_store::FACT, units_releases::FACT, build_cpu::FACT, deploy_faults::FACT, [release_store::FACT, drift::FACT, leftovers::FACT];

/// The answer to `fact`, when it is one of the host checks'.
pub fn answer(env: &Env, fact: &str, input: &str) -> Option<Result<String, String>> {
    let _ = input;
    Some(match fact {
        release_store::FACT => release_store::read(env),
        units_releases::FACT => units_releases::read(env),
        build_cpu::FACT => build_cpu::read(env),
        deploy_faults::FACT => deploy_faults::read(env),
        drift::FACT => drift::read(env),
        leftovers::FACT => leftovers::read(env),
        _ => return None,
    })
}

/// Whether `body` reads as the answer `fact` gives.
#[cfg(test)]
pub fn parses(fact: &str, body: &str) -> Result<(), String> {
    fn as_<T: serde::de::DeserializeOwned>(body: &str) -> Result<(), String> {
        serde_json::from_str::<T>(body)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    match fact {
        release_store::FACT => as_::<deciders::release_store_check::Seen>(body),
        units_releases::FACT => as_::<deciders::release_skew_check::Seen>(body),
        build_cpu::FACT => as_::<deciders::sccache_wedge_check::Seen>(body),
        deploy_faults::FACT => as_::<deciders::deploy_fault_check::Seen>(body),
        drift::FACT => as_::<deciders::drift_check::Seen>(body),
        leftovers::FACT => as_::<deciders::session_leftover_check::Seen>(body),
        other => Err(format!("{other} is not a host fact")),
    }
}

fn said(fact: &str, seen: &impl serde::Serialize) -> Result<String, String> {
    serde_json::to_string(seen).map_err(|e| format!("{fact}: {e}"))
}
