//! `skew` — is the ACTIVATED release the latest published one? Replaces `spira/skew.sh`
//! (DESIGN.md is the contract; this was written from the script's intent and its callers,
//! not ported line by line, though the decision logic below tracks the original closely
//! because that logic — not its bash expression — was already correct and load-bearing).
//!
//! Subcommands: `check [--escalate]`, `refresh [repo]`, `foreign <repo> <base> <ref>`. See DESIGN.md §3 for the exact contract each one keeps
//! (exit codes, what goes to stdout vs stderr — callers such as `deploy.sh` capture only
//! stdout from `check`, so that split is load-bearing, not cosmetic).

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
pub mod real;
pub mod telemetry;
#[cfg(test)]
mod tests;

pub use deciders::watch_skew::skew_core::*;
pub use deciders::watch_skew::{ports, release_tag};
