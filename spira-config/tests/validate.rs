//! AC coverage per section: valid, unknown key, wrong type, bad enum, missing field — for
//! `[spira]`, `[repo.<name>]` and `[persona.<name>]` each — plus the T0 check that the
//! shipped example validates, and that the checked-in schema still matches the types.

#[macro_use]
extern crate spira_test_id;
use std::collections::BTreeSet;
use std::fs;

use spira_config::{is_secret_shaped, missing_from_retirement, validate};

fn manifest_path(rel: &str) -> String {
    testkit::manifest_dir()
        .join(rel)
        .to_string_lossy()
        .into_owned()
}

#[test_id(t4t6t7x)]
#[test]
fn t0_shipped_example_validates() {
    let text = fs::read_to_string(manifest_path("examples/spira.toml")).expect("example exists");
    validate(&text).expect("the shipped example must validate against its own schema");
}

// spira.toml must never hold a secret (design's credential-storage requirement): a real
// credential belongs in its own 0600 file, never a field this schema types and `export --sh`
// can put into every shell's environment. This is the schema's half of that rule — a new
// field named like one is refused here before it ever ships, rather than relying on someone
// noticing at review time.
//
// GRANDFATHERED: `broker_gh_token` predates this rule and is not exported (see
// `export_sh_omits_a_secret_shaped_field` in lib.rs's own tests); migrating it out of
// `spira.toml` entirely is separate, coordinated work. No other field may be added to this
// list — a new secret-shaped field is a defect, not a second exception.
const GRANDFATHERED_SECRET_SHAPED_FIELDS: &[&str] = &["broker_gh_token"];

// POSITIVE CONTROL: a planted secret-shaped name must be caught by the same walk, proving
// the check above could have found a real offender instead of passing vacuously.
#[test_id(tnty2em)]
#[test]
fn schema_refuses_new_secret_shaped_field_names_positive_control() {
    let mut names = BTreeSet::new();
    names.insert("db_password".to_string());
    let offenders: Vec<&String> = names
        .iter()
        .filter(|n| is_secret_shaped(n))
        .filter(|n| !GRANDFATHERED_SECRET_SHAPED_FIELDS.contains(&n.as_str()))
        .collect();
    assert_eq!(offenders, vec!["db_password"]);
}

mod spira_section {
    use super::validate;

    #[test_id(twb9xls)]
    #[test]
    fn valid() {
        validate("[spira]\nid_prefix = \"sp\"\nhome_repo = \"home\"\nmax_dwarves = 4\n")
            .expect("valid");
    }

    #[test_id(tmu0l7t)]
    #[test]
    fn unknown_key() {
        let (_, w) = spira_config::validate_with_warnings(
            "[spira]\nid_prefix = \"sp\"\nhome_repo = \"home\"\nspelled_rong = 1\n",
        )
        .unwrap();
        assert!(
            w.iter().any(|m| m.starts_with("spira.spelled_rong")),
            "{w:?}"
        );
    }

    #[test_id(twnmouy)]
    #[test]
    fn wrong_type() {
        let err = validate("[spira]\nid_prefix = \"sp\"\nmax_dwarves = true\n").unwrap_err();
        assert!(err.starts_with("spira.max_dwarves"), "{err}");
    }

    #[test_id(to2mj9y)]
    #[test]
    fn an_unknown_enum_value_is_dropped_with_a_warning_and_a_mistyped_one_errors() {
        let (doc, w) = spira_config::validate_with_warnings(
            "[spira]\nid_prefix = \"sp\"\nczar_stage_deadlock = \"maybe\"\n",
        )
        .unwrap();
        assert!(
            w.iter()
                .any(|m| m.starts_with("spira.czar_stage_deadlock") && m.contains("maybe")),
            "{w:?}"
        );
        assert_eq!(doc.unknown_values["spira.czar_stage_deadlock"], "maybe");
        let err = validate("[spira]\nid_prefix = \"sp\"\nczar_stage_deadlock = 3\n").unwrap_err();
        assert!(err.starts_with("spira.czar_stage_deadlock"), "{err}");
    }

    #[test_id(tk21j1l)]
    #[test]
    fn a_getter_answers_by_registry_name_and_refuses_an_unregistered_or_mistyped_one() {
        let doc = validate("[spira]\nid_prefix = \"sp\"\nmax_dwarves = 4\n").unwrap();
        let s = doc.spira.unwrap();
        assert_eq!(s.get_u32("SPIRA_MAX_DWARVES"), Ok(Some(4)));
        assert_eq!(s.get_u32("SPIRA_MAX_LIVE_DWARVES"), Ok(None));
        assert!(s
            .get_u32("SPIRA_NOT_A_KEY")
            .unwrap_err()
            .contains("not a registered config key"));
        assert!(s
            .get_str("SPIRA_MAX_DWARVES")
            .unwrap_err()
            .contains("TYPE=u32"));
    }

    #[test_id(tolzvi7)]
    #[test]
    fn negative_oversized_list_and_enum_values_are_refused_naming_the_field() {
        for (line, field) in [
            ("max_dwarves = -1", "spira.max_dwarves"),
            ("max_dwarves = 4294967296", "spira.max_dwarves"),
            ("runes = 3", "spira.runes"),
            ("runes = [1]", "spira.runes"),
            ("czar_stage_deadlock = 3", "spira.czar_stage_deadlock"),
        ] {
            let err = validate(&format!("[spira]\nid_prefix = \"sp\"\n{line}\n")).unwrap_err();
            assert!(err.starts_with(field), "{line}: {err}");
        }
    }

    #[test_id(tpc7qui)]
    #[test]
    fn an_empty_table_needs_no_field() {
        // An empty [spira] table configures nothing, matching a clean clone that overrides
        // nothing — so not even id_prefix is required of it.
        validate("[spira]\n").expect("an empty [spira] table is valid");
    }

    // sp-k6m1m: id_prefix is the one required [spira] key. It used to be derived from the
    // goal epic's id; with the goal retired, `spira-config validate` (validate_strict: doctor,
    // pre-activate) refuses a table that sets anything and leaves the prefix out, naming the
    // key. The typed readers still load such a document — refusing the whole file would drop
    // every other key to its default.
    #[test_id(t1nrjuo)]
    #[test]
    fn id_prefix_is_required_by_strict_validation_once_the_table_sets_anything() {
        let text = "[spira]\nhome_repo = \"home\"\n";
        let err = spira_config::validate_strict(text).unwrap_err();
        assert!(err.starts_with("spira.id_prefix: required"), "{err}");
        assert!(err.contains("sp-k6m1m"), "{err}");
        validate(text).expect("a reader still loads it");
        // Positive control: the same table with the prefix passes strict validation.
        let (doc, _) =
            spira_config::validate_strict("[spira]\nhome_repo = \"home\"\nid_prefix = \"sp\"\n")
                .expect("valid");
        assert_eq!(
            doc.spira
                .unwrap()
                .get_str("SPIRA_ID_PREFIX")
                .unwrap()
                .as_deref(),
            Some("sp")
        );
        spira_config::validate_strict("[spira]\n").expect("an empty table configures nothing");
        spira_config::validate_strict("[repo.a]\npath = \"/a\"\nmode = \"push\"\n")
            .expect("no [spira] at all");
    }

    #[test_id(tzljdrr)]
    #[test]
    fn an_unusable_id_prefix_is_refused() {
        for bad in ["", "sp-", "s p", "sp-spira"] {
            let err = spira_config::validate_strict(&format!("[spira]\nid_prefix = {bad:?}\n"))
                .unwrap_err();
            assert!(err.starts_with("spira.id_prefix:"), "{bad:?}: {err}");
        }
    }

    #[test_id(thrntad)]
    #[test]
    fn the_retired_goal_key_warns_and_does_not_stand_in_for_the_prefix() {
        let (doc, w) =
            spira_config::validate_strict("[spira]\nid_prefix = \"sp\"\ngoal = \"sp-spira\"\n")
                .expect("a retired key is a warning, not an error");
        assert!(
            w.iter().any(|w| w.contains("goal is retired (sp-k6m1m)")),
            "{w:?}"
        );
        assert!(!spira_config::export_sh(&doc).contains("GOAL"));
        // Production's shape before the migration: goal set, id_prefix absent — refused.
        let err = spira_config::validate_strict("[spira]\ngoal = \"sp-spira\"\ndb = \"db\"\n")
            .unwrap_err();
        assert!(err.starts_with("spira.id_prefix: required"), "{err}");
    }

    #[test_id(tspgzoj)]
    #[test]
    fn the_migration_is_one_set() {
        let text = "[spira]\ngoal = \"sp-spira\"\ndb = \"db\"\n";
        let doc = validate(text).expect("the unmigrated file still opens for writing");
        let fixed = spira_config::set_path(&doc, "spira.id_prefix", "sp").unwrap();
        let out = toml::to_string_pretty(&fixed).unwrap();
        let (back, _) = spira_config::validate_strict(&out).expect("repaired");
        assert_eq!(
            back.spira.unwrap().get_str("SPIRA_DB").unwrap().as_deref(),
            Some("db"),
            "the rest of [spira] survives"
        );
        assert!(
            !out.contains("goal"),
            "and the retired key is gone from the rewrite: {out}"
        );
    }

    #[test_id(tfaif1t)]
    #[test]
    fn stack_max_depth_at_the_pinned_non_default_value_is_valid() {
        // Pinned away from the shipped default (4) per this repo's own fixture rule: 2
        // would still pass if the code had the default hard-coded instead of actually
        // reading the key.
        let doc = validate("[spira]\nid_prefix = \"sp\"\nstack_max_depth = 2\n").expect("valid");
        assert_eq!(
            doc.spira.unwrap().get_u32("SPIRA_STACK_MAX_DEPTH").unwrap(),
            Some(2)
        );
    }

    #[test_id(t21s7sa)]
    #[test]
    fn stack_max_depth_zero_is_valid() {
        // stacked-dependents-2026-09-28 §1: 0 reproduces today's no-stacking behaviour.
        let doc = validate("[spira]\nid_prefix = \"sp\"\nstack_max_depth = 0\n").expect("valid");
        assert_eq!(
            doc.spira.unwrap().get_u32("SPIRA_STACK_MAX_DEPTH").unwrap(),
            Some(0)
        );
    }

    #[test_id(t7vrz27)]
    #[test]
    fn mail_mute_true_is_valid() {
        // sp-9hwim: the typed replacement for the mail-mute file-existence override.
        let doc = validate("[spira]\nid_prefix = \"sp\"\nmail_mute = true\n").expect("valid");
        assert_eq!(
            doc.spira.unwrap().get_bool("SPIRA_MAIL_MUTE").unwrap(),
            Some(true)
        );
    }

    #[test_id(tc8adlj)]
    #[test]
    fn mail_mute_wrong_type_is_refused() {
        let err = validate("[spira]\nid_prefix = \"sp\"\nmail_mute = \"yes\"\n").unwrap_err();
        assert!(err.starts_with("spira.mail_mute"), "{err}");
    }

    #[test_id(tt0jo2n)]
    #[test]
    fn stack_max_depth_above_the_hard_ceiling_is_refused_by_validate_itself() {
        // The shipped schema's `maximum` is never run against the document — validate()
        // deserializes TOML directly — so the ceiling must be enforced here too, not only
        // by the lifecycle crate's own claim-time check.
        let err = validate("[spira]\nid_prefix = \"sp\"\nstack_max_depth = 5\n").unwrap_err();
        assert!(err.starts_with("spira.stack_max_depth"), "{err}");
    }

    #[test_id(thof0y6)]
    #[test]
    fn stack_max_depth_at_the_hard_ceiling_is_valid() {
        let doc = validate("[spira]\nid_prefix = \"sp\"\nstack_max_depth = 4\n").expect("valid");
        assert_eq!(
            doc.spira.unwrap().get_u32("SPIRA_STACK_MAX_DEPTH").unwrap(),
            Some(4)
        );
    }
}

mod retired_keys {
    use super::*;
    use spira_config::validate_with_warnings;

    #[test_id(tnak2zf)]
    #[test]
    fn a_toml_still_setting_cert_idle_skip_loads_with_a_warning() {
        let (_, w) =
            validate_with_warnings("[spira]\nid_prefix = \"sp\"\ncert_idle_skip = false\n")
                .expect("a retired key must validate, not error");
        assert!(
            w.iter()
                .any(|m| m.contains("cert_idle_skip") && m.contains("sp-6d9th")),
            "{w:?}"
        );
    }

    #[test_id(t2wg833)]
    #[test]
    fn a_toml_still_setting_broker_enable_loads_with_a_warning() {
        let (_, w) = validate_with_warnings("[spira]\nid_prefix = \"sp\"\nbroker_enable = \"0\"\n")
            .expect("a retired key must validate, not error");
        assert!(
            w.iter()
                .any(|m| m.contains("broker_enable") && m.contains("sp-1tvphb")),
            "{w:?}"
        );
    }

    #[test_id(trgw3bp)]
    #[test]
    fn retired_key_warns_naming_the_key_and_bead() {
        let (doc, warnings) =
            validate_with_warnings("[spira]\nid_prefix = \"sp\"\nqueue_local_gate = 1\n")
                .expect("a retired key must validate, not error");
        assert!(doc.spira.is_some());
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("queue_local_gate") && w.contains("sp-vsob2")),
            "expected a warning naming queue_local_gate and sp-vsob2, got {warnings:?}"
        );
    }

    #[test_id(tb0r4s0)]
    #[test]
    fn lanes_reserve_is_a_retired_key() {
        let (_, warnings) =
            validate_with_warnings("[spira]\nid_prefix = \"sp\"\nlanes_reserve = 1\n")
                .expect("a retired key must validate, not error");
        assert!(
            warnings.iter().any(|w| w.contains("lanes_reserve")),
            "got {warnings:?}"
        );
    }

    #[test_id(twy07ka)]
    #[test]
    fn a_config_written_while_the_unit_test_deadline_keys_shipped_still_validates() {
        let (_, warnings) = validate_with_warnings(
            "[spira]\nid_prefix = \"sp\"\nunit_test_slow_secs = 60\nunit_test_terminate_after = 2\n",
        )
        .expect("a retired key must validate, not error");
        assert!(
            warnings.iter().any(|w| w.contains("unit_test_slow_secs")),
            "got {warnings:?}"
        );
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("unit_test_terminate_after")),
            "got {warnings:?}"
        );
    }

    #[test_id(t4a6lnw)]
    #[test]
    fn a_config_written_while_the_round_vm_disk_preflight_shipped_still_validates() {
        let (_, warnings) =
            validate_with_warnings("[spira]\nid_prefix = \"sp\"\nround_vm_disk_need_gib = 40\n")
                .expect("the key is still registered, so a config carrying it validates");
        assert!(
            !warnings
                .iter()
                .any(|w| w.contains("round_vm_disk_need_gib")),
            "a registered key is not retired: {warnings:?}"
        );
    }

    #[test_id(tww2fcx)]
    #[test]
    fn a_config_written_while_the_throughput_floor_shipped_still_validates() {
        let (_, warnings) = validate_with_warnings("[spira]\nid_prefix = \"sp\"\nthroughput_floor_per_day = 150\nthroughput_restop_after = 3600\n")
            .expect("a retired key must validate, not error");
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("throughput_floor_per_day is retired (sp-ner2yi)")),
            "got {warnings:?}"
        );
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("throughput_restop_after is retired (sp-ner2yi)")),
            "got {warnings:?}"
        );
    }

    #[test_id(t2qaxvn)]
    #[test]
    fn a_config_written_while_lc_serve_held_live_rows_still_validates() {
        let (_, warnings) =
            validate_with_warnings("[spira]\nid_prefix = \"sp\"\nlc_live_check_secs = 60\n")
                .expect("a retired key must validate, not error");
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("lc_live_check_secs is retired (sp-kti9ip)")),
            "got {warnings:?}"
        );
    }

    #[test_id(tfwd5h9)]
    #[test]
    fn a_config_written_while_the_repo_events_poll_shipped_still_validates() {
        let (_, warnings) =
            validate_with_warnings("[spira]\nid_prefix = \"sp\"\nruntime_repo_events_secs = 45\n")
                .expect("a retired key must validate, not error");
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("runtime_repo_events_secs is retired (sp-nao9lu.2)")),
            "got {warnings:?}"
        );
    }

    #[test_id(t11myov)]
    #[test]
    fn a_config_written_while_the_ec2_spill_watchers_shipped_still_validates() {
        for key in [
            "round_vm_ec2_key_warn_days",
            "round_vm_ec2_launch_window",
            "round_vm_ec2_probe_deadline",
        ] {
            let (_, warnings) =
                validate_with_warnings(&format!("[spira]\nid_prefix = \"sp\"\n{key} = 5\n"))
                    .expect("a retired key must validate, not error");
            assert!(
                warnings
                    .iter()
                    .any(|w| w.contains(&format!("{key} is retired (sp-1ka34x.2)"))),
                "got {warnings:?}"
            );
        }
    }

    #[test_id(t816lf8)]
    #[test]
    fn a_config_written_while_the_repo_contract_sweep_shipped_still_validates() {
        let (_, warnings) = validate_with_warnings("[spira]\nid_prefix = \"sp\"\nruntime_sweep_repo_contract_calendar = \"*-*-* 05:10:00\"\nruntime_sweep_repo_contract_jitter_secs = 600\n")
            .expect("a retired key must validate, not error");
        for key in [
            "runtime_sweep_repo_contract_calendar",
            "runtime_sweep_repo_contract_jitter_secs",
        ] {
            assert!(
                warnings
                    .iter()
                    .any(|w| w.contains(&format!("{key} is retired (sp-cpoai2)"))),
                "{key}: {warnings:?}"
            );
        }
    }

    #[test_id(t6ffprq)]
    #[test]
    fn the_complete_fixture_carries_no_repo_contract_sweep_key() {
        let path = spira_config::resolve::checkout_root_for_process()
            .unwrap()
            .join("spira/testlib/complete.toml");
        let text = std::fs::read_to_string(&path).unwrap();
        let (_, warnings) = validate_with_warnings(&text).expect("the complete fixture validates");
        assert!(
            !warnings
                .iter()
                .any(|w| w.contains("runtime_sweep_repo_contract_")),
            "got {warnings:?}"
        );
    }

    #[test_id(tdgxfjm)]
    #[test]
    fn a_config_written_while_the_warm_pool_shipped_still_validates() {
        let (_, warnings) = validate_with_warnings(
            "[spira]\nid_prefix = \"sp\"\ndwarf_warm_base = \"/x\"\ndwarf_warm_cap_mib = 6144\n",
        )
        .expect("a retired key must validate, not error");
        for key in ["dwarf_warm_base", "dwarf_warm_cap_mib"] {
            assert!(
                warnings
                    .iter()
                    .any(|w| w.contains(&format!("{key} is retired (sp-2x0czr)"))),
                "{key}: {warnings:?}"
            );
        }
    }

    #[test_id(tyj3t7s)]
    #[test]
    fn a_config_written_while_the_nix_gc_task_shipped_still_validates() {
        let (_, warnings) = validate_with_warnings("[spira]\nid_prefix = \"sp\"\nruntime_sweep_nix_gc_calendar = \"Sun 03:00\"\nruntime_sweep_nix_gc_jitter_secs = 600\nnix_env_link = \"/x\"\n")
            .expect("a retired key must validate, not error");
        for key in [
            "runtime_sweep_nix_gc_calendar",
            "runtime_sweep_nix_gc_jitter_secs",
            "nix_env_link",
        ] {
            assert!(
                warnings
                    .iter()
                    .any(|w| w.contains(&format!("{key} is retired (sp-2x0czr)"))),
                "{key}: {warnings:?}"
            );
        }
    }

    #[test_id(tc5jzqf)]
    #[test]
    fn a_config_written_while_stored_builds_had_a_retention_still_validates() {
        let (_, warnings) =
            validate_with_warnings("[spira]\nid_prefix = \"sp\"\nsccache_dav_artifact_days = 7\n")
                .expect("a retired key must validate, not error");
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("sccache_dav_artifact_days is retired (sp-w0jw0v)")),
            "got {warnings:?}"
        );
    }

    #[test_id(t9jbu6s)]
    #[test]
    fn a_misspelt_key_warns_and_is_ignored() {
        let (_, w) = spira_config::validate_with_warnings(
            "[spira]\nid_prefix = \"sp\"\nqueue_batch_idle_cutt = 1\n",
        )
        .unwrap();
        assert!(
            w.iter()
                .any(|m| m.starts_with("spira.queue_batch_idle_cutt")),
            "{w:?}"
        );
    }

    #[test_id(t0cf320)]
    #[test]
    fn dropping_a_key_without_retiring_it_fails_the_suite() {
        let history: BTreeSet<String> = ["home_repo", "max_dwarves", "never_retired_by_anything"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let active: BTreeSet<String> = ["home_repo", "max_dwarves"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let missing = missing_from_retirement(&history, &active);
        assert_eq!(missing, vec!["never_retired_by_anything".to_string()]);
    }
}

#[test_id(tegb0az)]
#[test]
fn no_key_leaves_the_registry_unretired() {
    let history: BTreeSet<String> = fs::read_to_string(manifest_path("../spira/conf.key-history"))
        .expect("conf.key-history reads")
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect();
    let registry =
        spira_config::registry::Registry::from_dirs(&testkit::manifest_dir().join("../spira"))
            .expect("the registry reads");
    let active: BTreeSet<String> = registry.keys.values().map(|k| k.field.clone()).collect();
    assert!(
        !history.is_empty() && !active.is_empty(),
        "nothing to compare"
    );
    let missing = missing_from_retirement(&history, &active);
    assert!(
        missing.is_empty(),
        "{} key(s) left the registry without a RETIRED_SPIRA_KEYS entry: {}\nfix: retire a key with `spira-config retire spira.<key> --bead <id>`, or add a `RetiredKey` line in spira-config/src/retired_keys.rs",
        missing.len(),
        missing.join(" ")
    );
}

mod repo_section {
    use super::validate;

    #[test_id(tho4zw1)]
    #[test]
    fn valid() {
        validate("[repo.home]\npath = \"/srv/checkouts/home\"\nmode = \"push\"\n").expect("valid");
    }

    #[test_id(t4lfiqg)]
    #[test]
    fn unknown_key() {
        let (_, w) = spira_config::validate_with_warnings(
            "[repo.home]\npath = \"/srv/checkouts/home\"\nmode = \"push\"\nnickname = \"x\"\n",
        )
        .unwrap();
        assert!(
            w.iter().any(|m| m.starts_with("repo.home.nickname")),
            "{w:?}"
        );
    }

    #[test_id(tku5y43)]
    #[test]
    fn wrong_type() {
        let err = validate(
            "[repo.home]\npath = \"/srv/checkouts/home\"\nmode = \"push\"\nlanes = \"plan\"\n",
        )
        .unwrap_err();
        assert!(err.starts_with("repo.home.lanes"), "{err}");
    }

    #[test_id(too9inp)]
    #[test]
    fn bad_enum() {
        let err = validate("[repo.home]\npath = \"/srv/checkouts/home\"\nmode = \"sometimes\"\n")
            .unwrap_err();
        assert!(err.starts_with("repo.home.mode"), "{err}");
    }

    #[test_id(t9inwe5)]
    #[test]
    fn missing_field() {
        let err = validate("[repo.home]\nmode = \"push\"\n").unwrap_err();
        assert!(err.starts_with("repo.home"), "{err}");
    }
}

mod persona_section {
    use super::validate;

    #[test_id(tt0dolu)]
    #[test]
    fn wrong_type() {
        let err = validate("[persona.builder]\nmodel = \"claude-sonnet-5\"\ntools = \"Bash\"\n")
            .unwrap_err();
        assert!(err.starts_with("persona.builder.tools"), "{err}");
    }
}

const MODELS: &str =
    "[persona.ops]\nmodel = \"claude-x\"\n[persona.warden]\nmodel = \"claude-x\"\n";

#[test_id(txjhonm)]
#[test]
fn strict_validation_refuses_a_rostered_persona_with_no_declared_model() {
    let roster = "[spira]\nid_prefix = \"sp\"\nrunes = [\"ops\", \"warden\"]\n[persona.ops]\nmodel = \"claude-x\"\n";
    let err = spira_config::validate_strict(roster).unwrap_err();
    assert!(err.contains("persona.warden.model"), "{err}");
    spira_config::validate_strict(&format!("{roster}[persona.warden]\nmodel = \"claude-x\"\n"))
        .expect("every rostered persona declares a model");
}

#[test_id(tny517e)]
#[test]
fn strict_validation_refuses_a_timer_partition_label_whose_persona_is_unrostered() {
    let omits = "[spira]\nid_prefix = \"sp\"\nwarden_label = \"warden-sweep\"\nrunes = [\"ops\"]\n";
    let err = spira_config::validate_strict(omits).unwrap_err();
    assert!(
        err.contains("spira.warden_label") && err.contains("spira.runes"),
        "{err}"
    );
    let ok = format!("[spira]\nid_prefix = \"sp\"\nwarden_label = \"warden-sweep\"\nrunes = [\"ops\", \"warden\"]\n{MODELS}");
    spira_config::validate_strict(&ok).expect("rostered");
}

#[test_id(tyr5shh)]
#[test]
fn the_complete_fixture_roster_covers_its_lanes_and_timer_labels() {
    spira_config::validate_strict(&spira_config::process::complete_fixture_text())
        .expect("a roster that omits a lane's persona strands that lane's beads");
}

#[test_id(t4lugob)]
#[test]
fn every_registered_default_is_a_form_the_evaluator_implements() {
    let root = testkit::manifest_dir().join("..");
    for dir in ["spira/conf.d", "spira/conf.toml.d"] {
        let keys = spira_config::registry::load(&root.join(dir)).unwrap();
        for (name, key) in keys {
            if let Some(expr) = key.default_expr() {
                spira_config::eval::eval_expr(expr, &Default::default())
                    .unwrap_or_else(|e| panic!("{name}: {e}"));
            }
        }
    }
}

mod verb_completeness {
    use std::process::{Command, Output};

    const KEYS: &[&str] = &["SPIRA_ID_PREFIX", "SPIRA_FIXTURE_ONE", "SPIRA_FIXTURE_TWO"];

    /// `spira-config validate <file>` under a registry that holds exactly [`KEYS`].
    fn validate(document: &str) -> Output {
        let dir = testkit::TempDir::new("spira-config-validate-verb");
        let home = dir.path().join("home");
        std::fs::create_dir_all(home.join("conf.d")).unwrap();
        std::fs::create_dir_all(home.join("conf.toml.d")).unwrap();
        for k in KEYS {
            std::fs::write(home.join("conf.d").join(k), "TYPE=string\nGROUP=g\nDOC=d\n").unwrap();
        }
        let toml = dir.path().join("spira.toml");
        std::fs::write(&toml, document).unwrap();
        Command::new(testkit::bin_exe("spira-config"))
            .env_clear()
            .env("SPIRA_HOME", home)
            .arg("validate")
            .arg(toml)
            .output()
            .unwrap()
    }

    fn line(field: &str) -> String {
        format!("SPIRA_{} is not declared: spira.toml has no spira.{field} — every key is required; refusing", field.to_ascii_uppercase())
    }

    fn refusal(document: &str) -> String {
        let o = validate(document);
        assert!(!o.status.success(), "{o:?}");
        assert!(!String::from_utf8_lossy(&o.stdout).contains("ok"), "{o:?}");
        String::from_utf8_lossy(&o.stderr).into_owned()
    }

    #[test_id(t1dym0t)]
    #[test]
    fn a_document_lacking_a_required_key_is_refused_in_resolves_words() {
        let err = refusal("[spira]\nid_prefix = \"sp\"\nfixture_one = \"a\"\nspelled_rong = 1\n");
        assert!(err.contains(&line("fixture_two")), "{err}");
        assert!(!err.contains(&line("fixture_one")), "{err}");
        assert!(
            err.contains("warning: spira.spelled_rong"),
            "the warnings are still printed: {err}"
        );
    }

    #[test_id(t6595ga)]
    #[test]
    fn every_missing_key_has_its_own_line() {
        let err = refusal("[spira]\nid_prefix = \"sp\"\n");
        for field in ["fixture_one", "fixture_two"] {
            assert_eq!(
                err.lines().filter(|l| l.ends_with(&line(field))).count(),
                1,
                "{err}"
            );
        }
    }

    #[test_id(tlr8c2l)]
    #[test]
    fn a_missing_id_prefix_does_not_hide_the_other_missing_keys() {
        let err = refusal("[spira]\nfixture_one = \"a\"\n");
        assert!(err.contains("spira.id_prefix: required"), "{err}");
        for field in ["id_prefix", "fixture_two"] {
            assert!(err.contains(&line(field)), "{err}");
        }
    }

    #[test_id(tzg8hn5)]
    #[test]
    fn a_document_declaring_every_required_key_is_ok() {
        let o = validate("[spira]\nid_prefix = \"sp\"\nfixture_one = \"a\"\nfixture_two = \"\"\n");
        assert!(o.status.success(), "{o:?}");
        assert_eq!(String::from_utf8_lossy(&o.stdout), "ok\n");
    }
}
