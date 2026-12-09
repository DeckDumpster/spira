//! The crate's integration tests, linked as one test binary (sp-qd5io5): each module is one
//! former `tests/<name>.rs` file, which linked as its own executable carrying the whole crate.
//!
//! A file that edits the process environment stays its own target (spira-lint
//! `env-edit-shared-binary`), as do the two that point `SPIRA_TOML` at different stores, which
//! `spira_config::process::config()` resolves once per process.

#[macro_use]
extern crate spira_test_id;

mod task_a_batcher_forge;
mod task_a_batcher_local;
mod task_a_batcher_local_emptied_round;
mod task_a_batcher_local_engine_tick;
mod task_a_batcher_local_gate_red;
mod task_a_batcher_local_landing_row;
mod task_a_batcher_local_leg_lost;
mod task_a_batcher_local_rebuilt_head;
mod task_a_batcher_local_registry_reconcile;
mod task_a_batcher_local_stacked;
mod task_a_batcher_local_stale_certifying;
mod task_a_batcher_local_superseded_leg;
mod task_a_batcher_local_vm_lost;
mod task_a_landing;
mod task_a_publish;
mod task_a_queue_step;
mod task_b_asks_verify;
mod task_b_incident_alarms;
mod task_b_incident_settle;
mod task_b_mail_reconcile;
mod task_b_reconcile_content;
mod task_b_reconcile_heimdall;
mod task_b_reconcile_section;
