//! spira's desired-state document: typed resource kinds, the producer contract, and the
//! composer that merges a federation of producer fragments into one versioned composite.
//!
//! `spira apply` and the canonical default document (`examples/default.toml`) build on this
//! library; see `src/main.rs` for the CLI. Status — comparing this desired state against
//! observed reality — is a separate bead's concern; nothing here writes status.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
pub mod compose;
pub mod producer;
pub mod resource;
#[cfg(test)]
mod shipped_specs;
pub mod store;
pub mod telemetry;

pub use desired_state_pure::{distance, section, sections};
