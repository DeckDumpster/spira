//! The product brief (`.spira/product.md`): its checked shape and the ruling that changes it.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

pub mod brief;
pub mod git;
pub mod real;
pub mod rule;

pub const BRIEF_PATH: &str = ".spira/product.md";
pub const BRANCH_PREFIX: &str = "spira/steward-";
