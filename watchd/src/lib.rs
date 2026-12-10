//! `watchd` as a library: the manifest, the log+cursor contract, and `notify`'s pure parts
//! (the actionable filter, the fingerprint, the age format, the ask texts) that the scheduler's
//! `source-watchers` program and `inbox-*` deciders reuse. The `watchd` binary is a face over these modules.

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
pub mod mail_health;
pub mod manifest;
pub mod notify;
pub mod ops;
pub mod paths;
pub mod rows;
pub mod send;
pub mod sop_run;
pub mod tail;
