//! The deciders: one subdirectory each. A decider's directory holds its declaration (`task.toml`),
//! its code (`src/lib.rs`, which exports the `Decide` type), its tests and a description of what it
//! decides. The build finds the directories; adding one edits nothing outside it.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

include!(concat!(env!("OUT_DIR"), "/modules.rs"));
declared_modules!();
