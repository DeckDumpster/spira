//! Steward: a product's brief and the ruling that changes it, and `machinery`, what Spira already has.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

pub mod answer;
pub use spira_config::brief;
pub mod cli;
pub mod departure;
pub mod git;
pub mod live;
pub mod look;
pub mod overrule;
pub mod real;
pub mod rule;
pub mod scan;
pub mod surfaces;
#[cfg(test)]
mod tests;
pub mod upkeep;

pub use answer::{machinery, Answer, Entry, Kind, Running, KINDS};

pub use spira_config::BRIEF_PATH;
/// An item's branch is this and its id.
pub const BRANCH_PREFIX: &str = "spira/";
