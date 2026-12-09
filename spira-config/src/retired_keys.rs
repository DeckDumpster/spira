//! The retired `[spira]` keys. One entry per line and marked `merge=union`, so two branches that
//! each retire a key merge clean: keep this list the only thing in the file, `];` last.

use crate::RetiredKey;

/// A key that leaves the registry must be listed here: `no_key_leaves_the_registry_unretired`
/// (tests/validate.rs) diffs the registry against `spira/conf.key-history`.
/// `spira-config retire` writes the entry.
pub const RETIRED_SPIRA_KEYS: &[RetiredKey] = &[
    RetiredKey {
        key: "bd",
        bead: "sp-ftpshc",
    },
    RetiredKey {
        key: "bd_tag",
        bead: "sp-ftpshc",
    },
    // Spira works the whole backlog continuously; there is no single goal bead (per Ryan,
    // 2026-09-30, sp-2f9sa). The id prefix it used to imply is its own key now: id_prefix.
    RetiredKey {
        key: "goal",
        bead: "sp-k6m1m",
    },
    RetiredKey {
        key: "runtime_reconcile_continuity_secs",
        bead: "sp-1ljag4",
    },
    RetiredKey {
        key: "maechen_label",
        bead: "sp-vt8lbr",
    }, // ffx-ok
    RetiredKey {
        key: "maechen_landing_interval",
        bead: "sp-vt8lbr",
    }, // ffx-ok
    RetiredKey {
        key: "maechen_max_beads",
        bead: "sp-vt8lbr",
    }, // ffx-ok
    RetiredKey {
        key: "maechen_max_gap_seconds",
        bead: "sp-vt8lbr",
    }, // ffx-ok
    RetiredKey {
        key: "maechen_remedy_label",
        bead: "sp-vt8lbr",
    }, // ffx-ok
    RetiredKey {
        key: "auron_restarts",
        bead: "sp-acp3lx",
    }, // ffx-ok
    RetiredKey {
        key: "auron_restart_window",
        bead: "sp-acp3lx",
    }, // ffx-ok
    RetiredKey {
        key: "chamber",
        bead: "sp-yyuunv",
    }, // ffx-ok
    RetiredKey {
        key: "chamber_overlay",
        bead: "sp-yyuunv",
    }, // ffx-ok
    RetiredKey {
        key: "lanes_reserve",
        bead: "sp-6evjfc",
    }, // ffx-ok
    RetiredKey {
        key: "lanes",
        bead: "sp-vyt8y2",
    }, // ffx-ok
    RetiredKey {
        key: "lanes_max_live",
        bead: "sp-vyt8y2",
    }, // ffx-ok
    RetiredKey {
        key: "fayths",
        bead: "sp-yyuunv",
    }, // ffx-ok
    RetiredKey {
        key: "unit_test_slow_secs",
        bead: "sp-1qi6zt",
    },
    RetiredKey {
        key: "unit_test_terminate_after",
        bead: "sp-1qi6zt",
    },
    RetiredKey {
        key: "throughput_floor_per_day",
        bead: "sp-ner2yi",
    },
    RetiredKey {
        key: "throughput_restop_after",
        bead: "sp-ner2yi",
    },
    RetiredKey {
        key: "queue_local_gate",
        bead: "sp-vsob2",
    },
    RetiredKey {
        key: "queue_batch_idle_cut",
        bead: "sp-vsob2",
    },
    RetiredKey {
        key: "cert_idle_skip",
        bead: "sp-6d9th",
    },
    RetiredKey {
        key: "hook_lines",
        bead: "sp-o9nkc",
    },
    RetiredKey {
        key: "lc_snapshot",
        bead: "sp-hpv48b.2",
    },
    RetiredKey {
        key: "lc_snapshot_secs",
        bead: "sp-hpv48b.2",
    },
    RetiredKey {
        key: "round_vm_host_io_full_avg60",
        bead: "sp-dpz6g6.3",
    },
    RetiredKey {
        key: "round_vm_spill_io_full_avg60",
        bead: "sp-dpz6g6.3",
    },
    RetiredKey {
        key: "round_vm_host_cpu_some_avg60",
        bead: "sp-dpz6g6.3",
    },
    RetiredKey {
        key: "answer_state",
        bead: "sp-xsl8i",
    },
    RetiredKey {
        key: "answer_mark",
        bead: "sp-xsl8i",
    },
    RetiredKey {
        key: "answer_comment_mark",
        bead: "sp-xsl8i",
    },
    RetiredKey {
        key: "self_closed",
        bead: "sp-xsl8i",
    },
    RetiredKey {
        key: "wake_watchers",
        bead: "sp-xsl8i",
    },
    RetiredKey {
        key: "reclaim_skip_label",
        bead: "sp-i2m7y",
    },
    // No explicit CPU quotas anywhere (law-isolate-greedy-work-in-vms): the dwarf launch and the
    // sentinel's landing dispatch no longer pass CPUQuota, so these keys have no consumer.
    RetiredKey {
        key: "aeon_cpu_quota",
        bead: "sp-b4oct",
    }, // ffx-ok
    RetiredKey {
        key: "max_aeons",
        bead: "sp-vti1l1",
    }, // ffx-ok
    RetiredKey {
        key: "max_live_aeons",
        bead: "sp-vti1l1",
    }, // ffx-ok
    RetiredKey {
        key: "aeon_warm_base",
        bead: "sp-vti1l1",
    }, // ffx-ok
    RetiredKey {
        key: "aeon_warm_cap_mib",
        bead: "sp-vti1l1",
    }, // ffx-ok
    RetiredKey {
        key: "summon_jitter",
        bead: "sp-vti1l1",
    }, // ffx-ok
    RetiredKey {
        key: "summon_lock_wait",
        bead: "sp-vti1l1",
    }, // ffx-ok
    RetiredKey {
        key: "land_cpu_quota",
        bead: "sp-b4oct",
    },
    // Every Spira tool is invoked by bare name on the launcher's PATH (sp-gypjk, design
    // runtime-is-a-release): a key naming a tool's path has no consumer. `batcher_bin` is
    // retired too, but a value that is not the batcher (prod's "/bin/true") is honoured as
    // `batcher_enable = "0"` by [`validate_with_warnings`], so the batcher stays off.
    RetiredKey {
        key: "lc_bin",
        bead: "sp-gypjk",
    },
    RetiredKey {
        key: "panel",
        bead: "sp-gypjk",
    },
    RetiredKey {
        key: "broker_bin",
        bead: "sp-gypjk",
    },
    // The broker intent queue is gone; only `broker token` and `broker read` remain.
    RetiredKey {
        key: "broker_enable",
        bead: "sp-1tvphb",
    },
    RetiredKey {
        key: "czar_pass_bin",
        bead: "sp-gypjk",
    },
    RetiredKey {
        key: "queue_watch_bin",
        bead: "sp-gypjk",
    },
    RetiredKey {
        key: "supervise_bin",
        bead: "sp-gypjk",
    },
    RetiredKey {
        key: "landing_pass_bin",
        bead: "sp-gypjk",
    },
    RetiredKey {
        key: "tsd_bin",
        bead: "sp-gypjk",
    },
    RetiredKey {
        key: "tsd_lifecycle_export_bin",
        bead: "sp-gypjk",
    },
    RetiredKey {
        key: "reconciler_bin",
        bead: "sp-gypjk",
    },
    RetiredKey {
        key: "test_plan_bin",
        bead: "sp-gypjk",
    },
    RetiredKey {
        key: "reconciler_flow_bin",
        bead: "sp-gypjk",
    },
    RetiredKey {
        key: "loom_bin",
        bead: "sp-gypjk",
    },
    RetiredKey {
        key: "batcher_bin",
        bead: "sp-gypjk",
    },
    // Flaky suites are deleted, not quarantined, so nothing reactivates on clean runs.
    RetiredKey {
        key: "quarantine_clean_runs",
        bead: "sp-op2c2",
    },
    // The lifecycle machine is the only mode (sp-v62vn): `true` is accepted with this warning;
    // any other value is refused by [`validate_with_warnings`] before the strip.
    RetiredKey {
        key: "lifecycle_enforce",
        bead: "sp-v62vn",
    },
    // Express is lifecycle state (`spira-lc list --express`); no consumer reads a bd label.
    RetiredKey {
        key: "express_label",
        bead: "sp-38yq9j",
    },
    // Rework is never deferred behind another bead's branch: rounds merge and rebase, Sift screens.
    RetiredKey {
        key: "overlap_defer_label",
        bead: "sp-dzwj7w",
    },
    // Registered but read by no code under any spelling.
    RetiredKey {
        key: "round_marker_max_age",
        bead: "sp-dm7mjb",
    },
    RetiredKey {
        key: "liveness_model",
        bead: "sp-dm7mjb",
    },
    RetiredKey {
        key: "tier_budget_window",
        bead: "sp-dm7mjb",
    },
    RetiredKey {
        key: "attribute_maxpar",
        bead: "sp-dm7mjb",
    },
    RetiredKey {
        key: "batch_bins_ttl",
        bead: "sp-dm7mjb",
    },
    RetiredKey {
        key: "gate_select_cap",
        bead: "sp-dm7mjb",
    },
    RetiredKey {
        key: "preflight_suite_max_secs",
        bead: "sp-dm7mjb",
    },
    RetiredKey {
        key: "queue_repro_ci_maxsec",
        bead: "sp-dm7mjb",
    },
    RetiredKey {
        key: "queue_repro_ci_pollsec",
        bead: "sp-dm7mjb",
    },
    RetiredKey {
        key: "queue_stuck_age",
        bead: "sp-dm7mjb",
    },
    RetiredKey {
        key: "reconciler_label",
        bead: "sp-dm7mjb",
    },
    RetiredKey {
        key: "round_vm_provider",
        bead: "sp-dm7mjb",
    },
    RetiredKey {
        key: "suites_budget",
        bead: "sp-dm7mjb",
    },
    RetiredKey {
        key: "suite_times_log",
        bead: "sp-dm7mjb",
    },
    RetiredKey {
        key: "tier_allowlist",
        bead: "sp-dm7mjb",
    },
    RetiredKey {
        key: "tier_area_allowlist",
        bead: "sp-dm7mjb",
    },
    // The promote/review flow is gone; review.sh was its only consumer.
    RetiredKey {
        key: "reviewer_model",
        bead: "sp-fm92p0",
    },
    RetiredKey {
        key: "reviewer_timeout",
        bead: "sp-fm92p0",
    },
    RetiredKey {
        key: "reviewer_verdicts",
        bead: "sp-fm92p0",
    },
    RetiredKey {
        key: "reviewer_diff_limit",
        bead: "sp-fm92p0",
    },
    RetiredKey {
        key: "queue_batcher",
        bead: "sp-qu3k0s",
    },
    RetiredKey {
        key: "mirror",
        bead: "sp-qu3k0s",
    },
    RetiredKey {
        key: "qa_depth",
        bead: "sp-qu3k0s",
    },
    RetiredKey {
        key: "self_test",
        bead: "sp-qu3k0s",
    },
    RetiredKey {
        key: "prefix_map",
        bead: "sp-qu3k0s",
    },
    RetiredKey {
        key: "check5_max_resolve",
        bead: "sp-qu3k0s",
    },
    RetiredKey {
        key: "delivers_check_timeout",
        bead: "sp-qu3k0s",
    },
    RetiredKey {
        key: "cert_prices",
        bead: "sp-qu3k0s",
    },
    RetiredKey {
        key: "dolt_maintenance_units",
        bead: "sp-qu3k0s",
    },
    // Every fixture runs a private server of its own; no shared test server has a data directory or a port.
    RetiredKey {
        key: "testdb_data",
        bead: "sp-iulew8",
    },
    RetiredKey {
        key: "testdb_port",
        bead: "sp-iulew8",
    },
    RetiredKey {
        key: "lc_testdb_data",
        bead: "sp-iulew8",
    },
    RetiredKey {
        key: "lc_testdb_port",
        bead: "sp-iulew8",
    },
    // rust-toolchain.toml is the one pin; every consumer reads it.
    RetiredKey {
        key: "release_rust_toolchain",
        bead: "sp-nx83lb",
    },
    RetiredKey {
        key: "sift_mend_hold_secs",
        bead: "sp-luwtqz",
    },
    RetiredKey {
        key: "lc_live_check_secs",
        bead: "sp-kti9ip",
    },
    RetiredKey {
        key: "runtime_repo_events_secs",
        bead: "sp-nao9lu.2",
    },
    RetiredKey {
        key: "runtime_sweep_repo_contract_calendar",
        bead: "sp-cpoai2",
    },
    RetiredKey {
        key: "runtime_sweep_repo_contract_jitter_secs",
        bead: "sp-cpoai2",
    },
    RetiredKey {
        key: "round_vm_ec2_key_warn_days",
        bead: "sp-1ka34x.2",
    },
    RetiredKey {
        key: "round_vm_ec2_launch_window",
        bead: "sp-1ka34x.2",
    },
    RetiredKey {
        key: "round_vm_ec2_probe_deadline",
        bead: "sp-1ka34x.2",
    },
    RetiredKey {
        key: "dwarf_warm_base",
        bead: "sp-2x0czr",
    },
    RetiredKey {
        key: "dwarf_warm_cap_mib",
        bead: "sp-2x0czr",
    },
    RetiredKey {
        key: "runtime_sweep_nix_gc_calendar",
        bead: "sp-2x0czr",
    },
    RetiredKey {
        key: "runtime_sweep_nix_gc_jitter_secs",
        bead: "sp-2x0czr",
    },
    RetiredKey {
        key: "nix_env_link",
        bead: "sp-2x0czr",
    },
    RetiredKey {
        key: "flake_quarantine_at",
        bead: "sp-2x0czr",
    },
    RetiredKey {
        key: "flake_window",
        bead: "sp-2x0czr",
    },
    RetiredKey {
        key: "reclaim_globs",
        bead: "sp-2x0czr",
    },
    RetiredKey {
        key: "reclaim_require",
        bead: "sp-2x0czr",
    },
    RetiredKey {
        key: "reclaim_lease_dir",
        bead: "sp-2x0czr",
    },
    RetiredKey {
        key: "reclaim_idle_days",
        bead: "sp-2x0czr",
    },
    RetiredKey {
        key: "reclaim_min_free_gib",
        bead: "sp-2x0czr",
    },
    RetiredKey {
        key: "reclaim_target_free_gib",
        bead: "sp-2x0czr",
    },
    RetiredKey {
        key: "reclaim_podman",
        bead: "sp-2x0czr",
    },
    RetiredKey {
        key: "reclaim_podman_dir",
        bead: "sp-2x0czr",
    },
    RetiredKey {
        key: "reclaim_podman_cap_gib",
        bead: "sp-2x0czr",
    },
    RetiredKey {
        key: "runtime_asks_ideas_secs",
        bead: "sp-w0qece",
    },
    RetiredKey {
        key: "ideas_idle_secs",
        bead: "sp-w0qece",
    },
    RetiredKey {
        key: "ideas_wake_from",
        bead: "sp-w0qece",
    },
    RetiredKey {
        key: "ideas_wake_until",
        bead: "sp-w0qece",
    },
    RetiredKey {
        key: "ideas_tz",
        bead: "sp-w0qece",
    },
    RetiredKey {
        key: "ideas_min_gap_secs",
        bead: "sp-w0qece",
    },
    RetiredKey {
        key: "sccache_dav_artifact_days",
        bead: "sp-w0jw0v",
    },
    // Backfilled: each bead is the one that deleted the key's registry file.
    RetiredKey {
        key: "bd_pin",
        bead: "sp-db9r8f",
    },
    RetiredKey {
        key: "bdi_capped",
        bead: "sp-danefi",
    },
    RetiredKey {
        key: "bdi_max_ratio",
        bead: "sp-danefi",
    },
    RetiredKey {
        key: "bdi_sysfs",
        bead: "sp-danefi",
    },
    RetiredKey {
        key: "certify_always_covers",
        bead: "sp-v0i903.1",
    },
    RetiredKey {
        key: "certify_suites",
        bead: "sp-v0i903.1",
    },
    RetiredKey {
        key: "compile_par",
        bead: "sp-1mves5",
    },
    RetiredKey {
        key: "compile_stall_mins",
        bead: "sp-1mves5",
    },
    RetiredKey {
        key: "concierge_inbox",
        bead: "sp-k1zoxm",
    },
    RetiredKey {
        key: "concierge_inbox_backoff",
        bead: "sp-dg1so9",
    },
    RetiredKey {
        key: "concierge_inbox_dedup",
        bead: "sp-k1zoxm",
    },
    RetiredKey {
        key: "concierge_inbox_stall",
        bead: "sp-dg1so9",
    },
    RetiredKey {
        key: "concierge_push_idle",
        bead: "sp-al7va6",
    },
    RetiredKey {
        key: "concierge_push_pattern",
        bead: "sp-al7va6",
    },
    RetiredKey {
        key: "concierge_push_wake",
        bead: "sp-al7va6",
    },
    RetiredKey {
        key: "concierge_push_window",
        bead: "sp-al7va6",
    },
    RetiredKey {
        key: "concierge_wake_tries",
        bead: "sp-dg1so9",
    },
    RetiredKey {
        key: "cr_oversize_pages",
        bead: "sp-7wxk1e",
    },
    RetiredKey {
        key: "cr_page_lines",
        bead: "sp-0yadyz",
    },
    RetiredKey {
        key: "cr_repo_name",
        bead: "sp-09f4if",
    },
    RetiredKey {
        key: "cr_repo_owner",
        bead: "sp-09f4if",
    },
    RetiredKey {
        key: "design_asks_repeat",
        bead: "sp-depqab",
    },
    RetiredKey {
        key: "gate_build_lease_wait_secs",
        bead: "sp-uipexv",
    },
    RetiredKey {
        key: "gate_suites",
        bead: "sp-v0i903.1",
    },
    RetiredKey {
        key: "gh_ask_grace_secs",
        bead: "sp-dd8aa4",
    },
    RetiredKey {
        key: "halt_page_after",
        bead: "sp-depqab",
    },
    RetiredKey {
        key: "heimdall_bd_timeout",
        bead: "sp-yyalgy.1.2",
    },
    RetiredKey {
        key: "heimdall_fallback",
        bead: "sp-yyalgy.1.2",
    },
    RetiredKey {
        key: "heimdall_mirror",
        bead: "sp-yyalgy.1.2",
    },
    RetiredKey {
        key: "heimdall_starve_passes",
        bead: "sp-yyalgy.1.2",
    },
    RetiredKey {
        key: "heimdall_strands",
        bead: "sp-yyalgy.1.2",
    },
    RetiredKey {
        key: "lc_slow_verb_deadlines",
        bead: "sp-b0w0ox",
    },
    RetiredKey {
        key: "mender_max",
        bead: "sp-qzny8l",
    },
    RetiredKey {
        key: "otel_day_max_mb",
        bead: "sp-74dwit.1",
    },
    RetiredKey {
        key: "quarantine_max_age",
        bead: "sp-8sj5m1",
    },
    RetiredKey {
        key: "round_due_remind",
        bead: "sp-depqab",
    },
    RetiredKey {
        key: "round_fault_backoff_secs",
        bead: "sp-uup3nt",
    },
    RetiredKey {
        key: "round_fault_retries",
        bead: "sp-uup3nt",
    },
    RetiredKey {
        key: "round_idle_cut",
        bead: "sp-depqab",
    },
    RetiredKey {
        key: "round_min",
        bead: "sp-depqab",
    },
    RetiredKey {
        key: "round_runner_slots_ec2",
        bead: "sp-uup3nt",
    },
    RetiredKey {
        key: "runtime_asks_secs",
        bead: "sp-depqab",
    },
    RetiredKey {
        key: "runtime_cr_comments_cold_secs",
        bead: "sp-09f4if",
    },
    RetiredKey {
        key: "runtime_cr_comments_hot_secs",
        bead: "sp-09f4if",
    },
    RetiredKey {
        key: "runtime_cr_comments_window_secs",
        bead: "sp-09f4if",
    },
    RetiredKey {
        key: "runtime_inbox_keeper_secs",
        bead: "sp-dg1so9",
    },
    RetiredKey {
        key: "runtime_incident_drain_secs",
        bead: "sp-bniquu.1",
    },
    RetiredKey {
        key: "runtime_round_duty_secs",
        bead: "sp-depqab",
    },
    RetiredKey {
        key: "self_window",
        bead: "sp-lh5cs5",
    },
    RetiredKey {
        key: "solo_max_skips",
        bead: "sp-1kp22o",
    },
    RetiredKey {
        key: "suite_state_file",
        bead: "sp-8sj5m1",
    },
    RetiredKey {
        key: "suites_priority",
        bead: "sp-v0i903.1",
    },
    RetiredKey {
        key: "suites_stale",
        bead: "sp-v0i903.1",
    },
    RetiredKey {
        key: "suites_state",
        bead: "sp-v0i903.1",
    },
    RetiredKey {
        key: "runtime_roundvm_ami_prune_calendar",
        bead: "sp-em4e1g",
    },
    RetiredKey {
        key: "runtime_roundvm_ami_prune_jitter_secs",
        bead: "sp-em4e1g",
    },
    RetiredKey {
        key: "round_vm_spill",
        bead: "sp-kiz86a",
    },
    RetiredKey {
        key: "round_vm_spill_wait_secs",
        bead: "sp-kiz86a",
    },
    RetiredKey {
        key: "round_vm_spill_io_full_5m_tm90",
        bead: "sp-kiz86a",
    },
    RetiredKey {
        key: "round_vm_ec2_ami",
        bead: "sp-kiz86a",
    },
    RetiredKey {
        key: "round_vm_ec2_boot_tries",
        bead: "sp-kiz86a",
    },
    RetiredKey {
        key: "round_vm_ec2_host_addr",
        bead: "sp-kiz86a",
    },
    RetiredKey {
        key: "round_vm_ec2_instance_profile",
        bead: "sp-kiz86a",
    },
    RetiredKey {
        key: "round_vm_ec2_instance_type",
        bead: "sp-kiz86a",
    },
    RetiredKey {
        key: "round_vm_ec2_instance_types",
        bead: "sp-kiz86a",
    },
    RetiredKey {
        key: "round_vm_ec2_market",
        bead: "sp-kiz86a",
    },
    RetiredKey {
        key: "round_vm_ec2_max_lifetime_secs",
        bead: "sp-kiz86a",
    },
    RetiredKey {
        key: "round_vm_ec2_profile",
        bead: "sp-kiz86a",
    },
    RetiredKey {
        key: "round_vm_ec2_region",
        bead: "sp-kiz86a",
    },
    RetiredKey {
        key: "round_vm_ec2_run_deadline",
        bead: "sp-kiz86a",
    },
    RetiredKey {
        key: "round_vm_ec2_security_group",
        bead: "sp-kiz86a",
    },
    RetiredKey {
        key: "round_vm_ec2_subnet",
        bead: "sp-kiz86a",
    },
    RetiredKey {
        key: "round_vm_ec2_tailscale_key_file",
        bead: "sp-kiz86a",
    },
    RetiredKey {
        key: "round_ami_wait_secs",
        bead: "sp-kiz86a",
    },
    RetiredKey {
        key: "round_vm_host_io_full_5m_tm90",
        bead: "sp-kiz86a",
    },
    RetiredKey {
        key: "round_vm_host_cpu_some_5m_tm90",
        bead: "sp-kiz86a",
    },
    RetiredKey {
        key: "loop_stall_secs",
        bead: "sp-pav7uu",
    },
    RetiredKey {
        key: "ci_queued_max_secs",
        bead: "sp-pav7uu",
    },
    RetiredKey {
        key: "ci_red_max_secs",
        bead: "sp-pav7uu",
    },
    RetiredKey {
        key: "base_ci_unreadable_grace_secs",
        bead: "sp-pav7uu",
    },
    RetiredKey {
        key: "queue_round_min_n",
        bead: "sp-pav7uu",
    },
    RetiredKey {
        key: "queue_round_stall_secs",
        bead: "sp-pav7uu",
    },
    RetiredKey {
        key: "czar_stage_starved",
        bead: "sp-pav7uu",
    },
    RetiredKey {
        key: "gate_poll",
        bead: "sp-90tzey",
    },
    RetiredKey {
        key: "gate_tick",
        bead: "sp-90tzey",
    },
    RetiredKey {
        key: "kit_repo",
        bead: "sp-rmvjf3",
    },
    RetiredKey {
        key: "open_promote_grace_secs",
        bead: "sp-o5xkq9",
    },
    RetiredKey {
        key: "local_backlog_ref_max_age",
        bead: "sp-p72hr6",
    },
    RetiredKey {
        key: "flaky_gh_repo",
        bead: "sp-k3ejre",
    },
    RetiredKey {
        key: "runtime_sweep_escape_census_calendar",
        bead: "sp-k3ejre",
    },
    RetiredKey {
        key: "heimdall_restarts",
        bead: "sp-k3ejre",
    },
    RetiredKey {
        key: "heimdall_restart_window",
        bead: "sp-k3ejre",
    },
    RetiredKey {
        key: "heimdall_ghost_stale",
        bead: "sp-k3ejre",
    },
    RetiredKey {
        key: "cockpit_heal_cooldown",
        bead: "sp-0yks4k",
    },
    RetiredKey {
        key: "round_vm_warm_idle_secs",
        bead: "sp-m2w5vc.1",
    },
    RetiredKey {
        key: "runtime_roundvm_drain_secs",
        bead: "sp-m2w5vc.1",
    },
    RetiredKey {
        key: "tier_budget_t0_ms",
        bead: "sp-syjznd",
    },
    RetiredKey {
        key: "tier_budget_t1_ms",
        bead: "sp-syjznd",
    },
    RetiredKey {
        key: "tier_budget_t2_ms",
        bead: "sp-syjznd",
    },
    RetiredKey {
        key: "tier_budget_t3_ms",
        bead: "sp-syjznd",
    },
    RetiredKey {
        key: "stack_shared_files",
        bead: "sp-kkpdv9",
    },
    RetiredKey {
        key: "runtime_sweep_export_beads_secs",
        bead: "sp-kc3nid",
    },
    RetiredKey {
        key: "export_git_retry_wait",
        bead: "sp-kc3nid",
    },
    RetiredKey {
        key: "heimdall_mirror_stale",
        bead: "sp-kc3nid",
    },
    RetiredKey {
        key: "runtime_intake_gh_secs",
        bead: "sp-pbl1dx",
    },
    RetiredKey {
        key: "runtime_hel_sweep_calendar",
        bead: "sp-1a8c0k",
    },
    RetiredKey {
        key: "runtime_hel_sweep_jitter_secs",
        bead: "sp-1a8c0k",
    },
    RetiredKey {
        key: "archivist_every",
        bead: "sp-w926tj",
    },
    RetiredKey {
        key: "archivist_model",
        bead: "sp-w926tj",
    },
    RetiredKey {
        key: "archivist_per_pass",
        bead: "sp-w926tj",
    },
    RetiredKey {
        key: "archivist_timeout",
        bead: "sp-w926tj",
    },
    RetiredKey {
        key: "archivist_timeout_retries",
        bead: "sp-w926tj",
    },
    RetiredKey {
        key: "archivist_fail_retries",
        bead: "sp-w926tj",
    },
    RetiredKey {
        key: "archivist_fail_backoff",
        bead: "sp-w926tj",
    },
    RetiredKey {
        key: "archivist_idle",
        bead: "sp-w926tj",
    },
    RetiredKey {
        key: "runtime_persona_archivist_secs",
        bead: "sp-w926tj",
    },
    RetiredKey {
        key: "runtime_pr_notify_secs",
        bead: "sp-9ro3hm",
    },
    RetiredKey {
        key: "desired_dir",
        bead: "sp-io8tl3",
    },
    RetiredKey {
        key: "cockpit_bottom_pct",
        bead: "sp-yn8lxr",
    },
    RetiredKey {
        key: "runtime_reconciler_secs",
        bead: "sp-n8cvdq",
    },
    RetiredKey {
        key: "reconciler_effect_passes",
        bead: "sp-n8cvdq",
    },
    RetiredKey {
        key: "reconciler_deadman_secs",
        bead: "sp-n8cvdq",
    },
    RetiredKey {
        key: "reconciler_heartbeat_url",
        bead: "sp-n8cvdq",
    },
    RetiredKey {
        key: "reconciler_pass_timeout_secs",
        bead: "sp-n8cvdq",
    },
    RetiredKey {
        key: "runtime_reconcile_goodput_secs",
        bead: "sp-n8cvdq",
    },
    RetiredKey {
        key: "runtime_reconcile_section_secs",
        bead: "sp-n8cvdq.2",
    },
    RetiredKey {
        key: "runtime_reconcile_content_secs",
        bead: "sp-n8cvdq.2",
    },
    RetiredKey {
        key: "runtime_reconcile_content_full_secs",
        bead: "sp-n8cvdq.2",
    },
    RetiredKey {
        key: "runtime_reconcile_heimdall_secs",
        bead: "sp-n8cvdq.2",
    },
    RetiredKey {
        key: "runtime_mail_reconcile_secs",
        bead: "sp-n8cvdq.2",
    },
    RetiredKey {
        key: "runtime_reconciler_flow_secs",
        bead: "sp-n8cvdq.1",
    },
    RetiredKey {
        key: "runtime_content_close_full_secs",
        bead: "sp-iqggab",
    },
    RetiredKey {
        key: "ctx_warn",
        bead: "sp-ud7p43",
    },
    RetiredKey {
        key: "ctx_high",
        bead: "sp-ud7p43",
    },
    RetiredKey {
        key: "ctx_limit",
        bead: "sp-ud7p43",
    },
    RetiredKey {
        key: "ctx_idle",
        bead: "sp-ud7p43",
    },
    RetiredKey {
        key: "view",
        bead: "sp-8ofaek",
    },
    RetiredKey {
        key: "view_session",
        bead: "sp-8ofaek",
    },
    RetiredKey {
        key: "runtime_view_secs",
        bead: "sp-8ofaek",
    },
    RetiredKey {
        key: "cockpit_host",
        bead: "sp-8ofaek",
    },
    RetiredKey {
        key: "reconciler_hold_sweep_secs",
        bead: "sp-8zfpmk",
    },
    RetiredKey {
        key: "runtime_asks_moot_secs",
        bead: "sp-560liu",
    },
    RetiredKey {
        key: "moot_timeout",
        bead: "sp-560liu",
    },
];
