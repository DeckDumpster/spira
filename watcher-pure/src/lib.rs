//! What the watcher rows' deciders and the source program that reads the rows share: the facts
//! the program publishes, the messages a decider sends it, the words of an ask and the age and
//! stamp helpers both sides read the same way.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

pub mod activation;
pub mod age;
pub mod alert;
pub mod ask;
pub mod dependency;
pub mod facts;
pub mod iso8601;
pub mod off_box;
pub mod text;
