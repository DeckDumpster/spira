//! release — the release producer. Contract: DESIGN.md.
//!
//! Builds, verifies, activates, rolls back and prunes `spira-releases/<sha>/`: the one thing
//! the running system executes.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
pub mod activate;
pub mod bind;
pub mod broker;
pub mod build;
pub mod compat;
pub mod config;
pub mod config_delta;
pub mod deploy;
pub mod deps_check;
pub mod downtime;
pub mod fsutil;
pub mod git;
pub mod host;
pub mod import;
pub mod install;
pub mod intake;
pub mod local_units;
pub mod machine;
pub mod manifest;
pub mod programs;
pub mod prune;
pub mod repo;
pub mod round_recert;
pub mod session_hook;
pub mod sessions;
pub mod smoke;
pub mod spira_env;
pub mod symbols;
pub mod systemctl;
pub mod telemetry;
pub mod units;
pub mod verify;
pub mod waiting;
pub mod workspace;

/// `release verify`'s exit when only late programs failed it, and it and `release build`'s when a
/// REQUIRED setting is unfilled (EX_TEMPFAIL): the cause is the host's, not the release's.
pub const HOST_FAULT_EXIT: u8 = 75;

/// What `release build` and `release verify` say, exiting [`HOST_FAULT_EXIT`], of `unfilled`
/// ([`config_delta::unfilled_required`]).
pub fn unfilled_refusal(unfilled: &[String]) -> String {
    format!(
        "release: REQUIRED settings are empty or unset on this host; set each in the config, and the same commit passes:\n  {}",
        unfilled.join("\n  ")
    )
}

/// `release build`'s and `release verify`'s exit when every name clash is with an executable this
/// worker has and a clean worker of its executor would not: the same release is worth building
/// again once the worker is cleaned.
pub const HOST_CONFLICT_EXIT: u8 = 83;

/// The directories every launcher's PATH ends with (DESIGN.md "Name clashes"). A release
/// executable with the same name as a command in one of these would shadow it.
pub const SYSTEM_DIRS: &[&str] = &[
    system_paths::USR_LOCAL_BIN,
    system_paths::USR_BIN,
    system_paths::BIN,
];

/// A full commit sha: 40 lowercase hex digits. Release directories are named by exactly this.
pub fn is_sha(s: &str) -> bool {
    s.len() == 40
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[cfg(test)]
mod tests;
