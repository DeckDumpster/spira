//! What the sentinel's host checks read: units, cgroup counters, pressure and disk, the checkout
//! and its unit files, podman, the release store, the deploy markers and the control store's
//! lifecycle coverage. Each fact is the answer to one message, read for the decider named beside
//! it; the deciding is the decider's.

mod batch_waits;
mod build_cpu;
mod cold_overlap;
mod content_drift;
mod deploy_faults;
mod disk;
mod drift;
mod failed_units;
pub mod landing;
mod landing_waiting;
mod leftovers;
mod liveness;
mod oom;
mod pressure;
mod release_currency;
mod release_store;
pub mod rounds;
mod rowless;
mod units_releases;

use crate::sentinel::Env;

/// The facts this module answers, by the name the program publishes them under.
#[cfg(test)]
pub const FACTS: &[&str] = &[
    release_store::FACT,
    units_releases::FACT,
    build_cpu::FACT,
    deploy_faults::FACT,
    drift::FACT,
    leftovers::FACT,
    liveness::FACT,
    release_currency::FACT,
    failed_units::FACT,
    oom::FACT,
    pressure::FACT,
    disk::FACT,
    cold_overlap::FACT,
    rowless::FACT,
    content_drift::FACT,
];

/// The answer to `fact`, when it is one of the host checks'.
pub fn answer(env: &Env, fact: &str, input: &str) -> Option<Result<String, String>> {
    Some(match fact {
        release_store::FACT => release_store::read(env),
        units_releases::FACT => units_releases::read(env),
        build_cpu::FACT => build_cpu::read(env),
        deploy_faults::FACT => deploy_faults::read(env),
        drift::FACT => drift::read(env),
        leftovers::FACT => leftovers::read(env),
        liveness::FACT => liveness::read(env),
        release_currency::FACT => release_currency::read(env),
        failed_units::FACT => failed_units::read(env, input),
        oom::FACT => oom::read(env),
        pressure::FACT => pressure::read(env, input),
        disk::FACT => disk::read(env),
        cold_overlap::FACT => cold_overlap::read(env),
        rowless::FACT => rowless::read(env, input),
        content_drift::FACT => content_drift::read(env, input),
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
        liveness::FACT => as_::<deciders::sentinel_wire::Liveness>(body),
        release_currency::FACT => as_::<deciders::release_currency_check::Seen>(body),
        failed_units::FACT => as_::<deciders::failing_units_check::Seen>(body),
        oom::FACT => as_::<deciders::oom_restarts_check::Seen>(body),
        pressure::FACT => as_::<deciders::pressure_check::Seen>(body),
        disk::FACT => as_::<deciders::disk_room_check::Seen>(body),
        cold_overlap::FACT => as_::<deciders::cold_overlap_check::Seen>(body),
        rowless::FACT => as_::<deciders::rowless_beads_check::Seen>(body),
        content_drift::FACT => as_::<deciders::content_drift_check::Seen>(body),
        other => Err(format!("{other} is not a host fact")),
    }
}

/// The unit manager the host checks read.
fn units(env: &Env) -> std::sync::Arc<dyn runtime::units::Units> {
    runtime::units::host((env.getenv)("SPIRA_SYSTEMCTL").as_deref())
}

fn said(fact: &str, seen: &impl serde::Serialize) -> Result<String, String> {
    serde_json::to_string(seen).map_err(|e| format!("{fact}: {e}"))
}
