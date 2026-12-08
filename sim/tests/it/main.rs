//! The crate's integration tests, linked as one test binary (sp-qd5io5): each module is one
//! former `tests/<name>.rs` file, which linked as its own executable carrying the whole crate.

#[macro_use]
extern crate spira_test_id;
mod common;

mod fixture_schema;
mod profile_tasks;
mod reconciler_backstop;
mod reconciler_duties;
mod reconciler_moved;
mod reconciler_rows;
mod reconciler_table;
mod reconciler_transitions;
mod replay;
mod runtime_tasks;
mod store_redrive;
mod whole_loop;
