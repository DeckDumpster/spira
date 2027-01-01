//! `spira-move`: an installation's move to another machine. `ship` puts what only this machine
//! holds in the off-box backup; `arrive` brings a fresh machine to ready-but-halted from it.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

pub mod arrive;
pub mod bucket;
pub mod carry;
pub mod config;
pub mod fetch;
pub mod handover;
pub mod host;
pub mod merge;
pub mod place;
pub mod projects;
pub mod ship;
