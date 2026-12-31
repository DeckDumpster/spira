//! dwarf — the runner called to claim one bead, build its worktree, render its brief, run
//! the model session and account for the outcome. See DESIGN.md.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
pub mod account_pick;
#[cfg(test)]
mod account_sim;
pub mod account_turns;
pub mod acp;
pub mod bash_stdin;
pub mod bd;
pub mod bound;
pub mod box_review;
pub mod boxed;
pub mod boxed_init;
pub mod brief;
pub mod builder_load;
pub mod capacity;
pub mod capacity_cli;
pub mod checkpoint;
pub mod claim;
pub mod conf;
pub mod convert_logs;
pub mod decide;
pub mod direct;
pub mod drill;
pub mod escape;
pub mod executor;
pub mod fast_tier;
pub mod fence;
pub mod lake_classes;
pub mod lake_jobs;
pub mod ledger;
pub mod mailbox;
pub mod naming;
pub mod overlap;
pub mod pilgrim_site;
pub mod ports;
pub mod restrict;
pub mod run;
pub mod rune_keys;
pub mod script_holders;
pub mod seam;
pub mod search_fence;
pub mod session;
pub mod session_feed;
pub mod ship_files;
pub mod ship_pass;
pub mod ship_remove;
pub mod signed_out;
pub mod silent;
pub mod stack;
pub mod stop;
pub mod teardown;
pub mod tidy_run;
pub mod tools_fence;
pub mod trace;
pub mod transcript;
pub mod usage_reader;
pub mod util;
pub mod verdict;
pub mod worktree;

#[cfg(test)]
mod persona_tools_tests;

#[cfg(test)]
mod tests;
