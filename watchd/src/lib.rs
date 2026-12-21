//! `watchd` as a library: the manifest and the log+cursor contract. The `watchd` binary is a face
//! over these modules.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
pub mod commands;
pub mod context;
pub mod cursor;
pub mod filter;
pub mod fs_ops;
pub mod health;
pub mod iso8601;
pub mod lock;
pub mod manifest;
pub mod ops;
pub mod paths;
pub mod rows;
pub mod tail;
