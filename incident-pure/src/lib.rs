//! The parts of `incident` that decide without reading or writing anything, for its deciders.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

pub mod alarms_pass;
pub mod file;
pub mod page;
pub mod settle;
