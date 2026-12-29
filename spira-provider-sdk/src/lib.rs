//! The Rust starting point for an executor registered with Spira. Linux only; the contract and
//! the versioning rule are in README.md.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

pub mod adapter;
#[cfg(target_os = "macos")]
pub mod answerable;
pub mod bounded;
pub mod compile_clock;
pub mod env_names;
pub mod exit_fd;
pub mod host;
pub mod ids;
pub mod paths;
pub mod process;
pub mod tally;
pub mod test_id;
pub mod thread;
pub mod toolkit;
