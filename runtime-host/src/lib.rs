//! The scheduler service's host machinery that reads no task: what runs it under systemd, the
//! sources that submit events to it from outside, and the resident topic publisher.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

pub mod broker_host;
pub mod notify;
pub mod resident_topics;
pub mod sources;
