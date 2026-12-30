#[macro_use]
extern crate spira_test_id;

#[cfg(target_os = "linux")]
mod blind_machine;
mod boxed;
mod capacity_topics;
mod command_bounds;
mod container_fences;
mod container_outlive;
mod drill_checks;
mod executor;
mod fence_calls;
mod fences;
mod from_spira;
mod lake_classes;
mod lake_jobs;
mod lake_query;
mod parity;
mod rune_seam;
mod scaling;
mod session_clock;
mod session_descendants;
mod session_tmp_ignored;
mod ship_files;
mod ship_pass;
mod shipped_core;
mod tidy_run;
mod transcript;
mod verbs;
