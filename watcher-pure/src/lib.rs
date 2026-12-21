//! What the watcher rows' deciders share: the age and stamp helpers they read the same way.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

pub mod activation;
pub mod age;
pub mod alert;
pub mod dependency;
pub mod iso8601;
pub mod off_box;
