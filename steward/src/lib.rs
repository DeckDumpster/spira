//! Steward: a product's brief and the ruling that changes it, and `machinery`, what Spira already has.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

pub mod answer;
pub mod brief;
pub mod cli;
pub mod git;
pub mod live;
pub mod look;
pub mod real;
pub mod rule;
pub mod scan;
#[cfg(test)]
mod tests;

pub use answer::{machinery, Answer, Entry, Kind, Running, KINDS};

pub const BRIEF_PATH: &str = ".spira/product.md";
pub const BRANCH_PREFIX: &str = "spira/steward-";
