//! The crate's integration tests, linked as one test binary (sp-qd5io5): each module is one
//! former `tests/<name>.rs` file, which linked as its own executable carrying the whole crate.
//!
//! Files stay their own targets beside this one: `tests/world_readiness_dependents.rs` and
//! `tests/world_readiness_dependents_off.rs` each point `SPIRA_TOML` at a fixture with a
//! different `SPIRA_LC_STORE_PATH`, and `spira_config::process::config()` resolves once per
//! process, so whichever ran first would decide the other's store.
//!
//! `tests/persona_ops_brief.rs` is its own target because it swaps `SPIRA_HOME` and `SPIRA_TOML`
//! for a whole `run_brief`, and a test of this binary that reads them unlocked would see the swap
//! (spira-lint `env-edit-shared-binary`).

#[macro_use]
extern crate spira_test_id;

/// The `watch.publish` inputs a rig's row has asked for, in order.
fn published(r: &runtime::taskrig::TaskRig) -> Vec<spira_runtime::watch_topics::Change> {
    r.requested().iter().filter(|q| q.name == spira_runtime::watchers::WATCH_PUBLISH).map(|q| serde_json::from_str(&q.input).unwrap()).collect()
}

/// What a rig's row has said on its topics, in order: each value it set and each report. A
/// republish of what is already held says nothing.
fn said(r: &runtime::taskrig::TaskRig) -> Vec<String> {
    let asked = r.requested().iter().filter(|q| q.name == spira_runtime::watchers::WATCH_PUBLISH && !spira_runtime::watch_topics::carries(&q.input));
    asked
        .map(|q| serde_json::from_str::<spira_runtime::watch_topics::Change>(&q.input).unwrap())
        .flat_map(|c| c.set.into_values().map(|v| v.text).chain(c.event.map(|e| e.text)).collect::<Vec<_>>())
        .collect()
}

mod boot_stagger;
mod check_config;
mod concierge_wake_one_try;
mod cr_cadence_restart;
mod effects_runnable;
mod idle_hour;
mod no_fork_edges_ops;
mod no_pulse_files;
mod no_spawn;
mod pinned_settings_env;
mod pr_notify_parity;
mod publish_notice;
mod repin;
mod restart_wakes;
mod serve_units;
mod state_rows;
mod firings;
mod status;
mod supersede_duty_parity;
mod task_a_batcher_forge;
mod task_a_batcher_local;
mod task_a_batcher_local_engine_tick;
mod task_a_batcher_local_landing_row;
mod task_a_batcher_local_registry_reconcile;
mod task_a_batcher_local_leg_lost;
mod task_a_batcher_local_stacked;
mod task_a_batcher_local_stale_certifying;
mod task_a_batcher_local_emptied_round;
mod task_a_batcher_local_gate_red;
mod task_a_batcher_local_superseded_leg;
mod task_a_batcher_local_rebuilt_head;
mod task_a_batcher_local_runner_difference;
mod task_a_batcher_local_vm_lost;
mod task_a_batcher_local_eject_refused;
mod task_a_gate_worker;
mod task_a_landing;
mod publish_green_wake;
mod task_a_publish;
mod task_a_queue_step;
mod task_a_sentinel_call;
mod task_a_sentinel_pass;
mod task_a_sift;
mod task_a_submission_provision;
mod task_a_sweep_target;
mod task_b_asks_verify;
mod task_b_incident_alarms;
mod task_b_incident_settle;
mod task_b_mail_reconcile;
mod task_b_reconcile_content;
mod task_b_reconcile_goodput;
mod task_b_reconcile_heimdall;
mod task_b_reconcile_section;
mod task_c_asks_moot;
mod task_c_hel_reap_stale;
mod task_c_hel_reap_terminal;
mod task_c_hel_sweep;
mod task_c_mail_tidy;
mod task_c_lc_ship;
mod task_c_sweep_archive;
mod task_c_sweep_archive_growth;
mod task_c_sweep_reclaim;
mod task_c_sweep_tsd;
mod task_d_watch_mend;
mod task_d_watch_perf;
mod task_d_watch_refusals;
mod task_d_watch_runtime;
mod task_d_watch_skew;
mod task_d_watch_sop_lint;
mod task_d_watch_tower;
mod task_e_inbox_notify;
mod task_e_incident_probe;
mod task_e_watch_backup_age;
mod task_e_watch_off_box;
mod task_e_watch_ci_spill;
mod task_e_watch_pass_rate;
mod task_e_watch_store_unit;
mod task_e_watch_throughput;
mod task_f_incident_file;
mod task_f_intake_filings;
mod task_f_intake_gh_closeout;
mod task_f_intake_gh;
mod task_f_intake_kit_bump;
mod task_f_persona_archivist;
mod task_f_persona_ops;
mod task_f_trigger_groom;
mod task_f_trigger_mimir;
mod task_f_trigger_warden;
mod task_g_cockpit_tier_5s;
mod task_g_cockpit_tier_600s;
mod task_g_cockpit_tier_60s;
mod task_g_mail_arrived;
mod task_g_submission;
mod task_g_unit_ran;
mod unit_ran_routing;
mod untallied_starts;
mod view_parity;
mod world_claim_count;
mod world_task_reads;
mod world_supersede;
mod watcher_bead_sweep;
mod watcher_asks;
mod watcher_brain_dirty;
mod watcher_design_asks;
mod watcher_overrides;
mod watcher_writer_grants;
mod watcher_cr_cadence;
mod watcher_pr_notify;
mod watcher_publish_backlog;
mod watcher_readiness_dependents;
mod watcher_reconciler;
mod watcher_reconciler_flow;
mod watcher_claim_count;
mod watcher_margin_comments;
mod watcher_supersede_duty;
mod watcher_view;
mod wiki_read_locks;
mod batcher_cut_blockers;
mod mail_topics;
mod sift_reads;
mod sources_on_the_loop;
mod store_quiet_tick;
mod task_e_watch_dwarf_usage;
mod task_e_watch_throughput_conditions;
mod task_e_watch_transitions;
mod task_e_watch_unit_usage;
mod world_flow_export;
mod world_round_records;
mod world_sweep_repair;
mod world_sweep_snapshot;
