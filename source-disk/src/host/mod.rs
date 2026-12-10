//! What the sentinel's host checks read: units, cgroup counters, pressure and disk, the checkout
//! and its unit files, podman, the release store and the deploy markers. Each fact is the answer
//! to one message, read for the decider named beside it; the deciding is the decider's.

mod release_store;

use crate::sentinel::Env;

/// The facts this module answers, by the name the program publishes them under.
#[cfg(test)]
pub const FACTS: &[&str] = &[release_store::FACT];

/// The answer to `fact`, when it is one of the host checks'.
pub fn answer(env: &Env, fact: &str, input: &str) -> Option<Result<String, String>> {
    let _ = input;
    Some(match fact {
        release_store::FACT => release_store::read(env),
        _ => return None,
    })
}

/// Whether `body` reads as the answer `fact` gives.
#[cfg(test)]
pub fn parses(fact: &str, body: &str) -> Result<(), String> {
    fn as_<T: serde::de::DeserializeOwned>(body: &str) -> Result<(), String> {
        serde_json::from_str::<T>(body).map(|_| ()).map_err(|e| e.to_string())
    }
    match fact {
        release_store::FACT => as_::<deciders::release_store_check::Seen>(body),
        other => Err(format!("{other} is not a host fact")),
    }
}

fn said(fact: &str, seen: &impl serde::Serialize) -> Result<String, String> {
    serde_json::to_string(seen).map_err(|e| format!("{fact}: {e}"))
}
