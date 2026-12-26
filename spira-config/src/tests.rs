// ---- layered config (one source, base:override) ----
fn layer(dir: &std::path::Path, name: &str, text: &str) -> String {
    let p = dir.join(name);
    std::fs::write(&p, text).unwrap();
    p.display().to_string()
}

#[test_id(td69mcn)]
#[test]
fn an_override_changes_only_its_own_keys() {
    let d = testkit::TempDir::new("spira-config-layer-keys");
    let base = layer(
        d.path(),
        "base.toml",
        "[spira]\nid_prefix = \"sp\"\nmax_live_dwarves = 2\n",
    );
    let over = layer(
        d.path(),
        "t.override.toml",
        "[spira]\nmax_live_dwarves = 5\n",
    );
    let doc = load(std::path::Path::new(&format!("{base}:{over}"))).unwrap();
    let m = spira_string_map(&doc);
    assert_eq!(
        m.get("MAX_LIVE_DWARVES").map(String::as_str),
        Some("5"),
        "the override wins"
    );
    assert_eq!(
        m.get("ID_PREFIX").map(String::as_str),
        Some("sp"),
        "the base fills the rest"
    );
}

#[test_id(tl2x66d)]
#[test]
fn nested_tables_merge_key_by_key() {
    let d = testkit::TempDir::new("spira-config-layer-nested");
    let base = layer(
        d.path(),
        "base.toml",
        "[repo.alpha]\npath = \"a\"\nmode = \"queue.local\"\nbase = \"local/main\"\n",
    );
    let over = layer(d.path(), "o.toml", "[repo.alpha]\npath = \"b\"\n");
    let doc = load(std::path::Path::new(&format!("{base}:{over}"))).unwrap();
    let rows = repos::rows_from_toml(&doc);
    assert_eq!(
        rows.iter()
            .find(|r| r.name == "alpha")
            .map(|r| r.path.as_str()),
        Some("b")
    );
    assert_eq!(
        rows.iter()
            .find(|r| r.name == "alpha")
            .map(|r| r.base.as_str()),
        Some("local/main"),
        "unset keys keep the base's value"
    );
}

#[test_id(tldxns4)]
#[test]
fn a_missing_layer_is_refused_naming_it() {
    let d = testkit::TempDir::new("spira-config-layer-missing");
    let base = layer(d.path(), "base.toml", "[spira]\n");
    let gone = d.path().join("gone.toml").display().to_string();
    let err = load(std::path::Path::new(&format!("{base}:{gone}"))).unwrap_err();
    assert!(err.contains("gone.toml"), "{err}");
}
use super::*;

#[test_id(triwtev)]
#[test]
fn the_launcher_path_is_the_release_then_the_system_dirs_and_unset_is_refused() {
    assert_eq!(
        release_path("r/spira-releases/abc"),
        "r/spira-releases/abc/bin:r/spira-releases/abc/spira:/usr/local/bin:/usr/bin:/bin"
    );
    assert_eq!(
        release_path_from_env(Some("h/")).unwrap(),
        "h/bin:h/spira:/usr/local/bin:/usr/bin:/bin"
    );
    for v in [None, Some(""), Some("  ")] {
        assert!(release_path_from_env(v)
            .unwrap_err()
            .contains("SPIRA_RELEASE is not set"));
    }
}

#[test_id(tnmxsyr)]
#[test]
fn release_path_with_tail_appends_after_the_system_dirs() {
    assert_eq!(
            release_path_with_tail("r/spira-releases/abc", "h/.local/bin:h/.cargo/bin").unwrap(),
            "r/spira-releases/abc/bin:r/spira-releases/abc/spira:/usr/local/bin:/usr/bin:/bin:h/.local/bin:h/.cargo/bin"
        );
    // An empty (or all-whitespace) tail changes nothing — same as before this bead.
    for empty in ["", "   "] {
        assert_eq!(
            release_path_with_tail("r/spira-releases/abc", empty).unwrap(),
            release_path("r/spira-releases/abc")
        );
    }
}

#[test_id(t123cqb)]
#[test]
fn release_path_with_env_and_tail_puts_the_env_bin_between_the_release_and_the_system_dirs() {
    assert_eq!(
            release_path_with_env_and_tail("r/spira-releases/abc", "h/env/bin", "h/.local/bin:h/.cargo/bin").unwrap(),
            "r/spira-releases/abc/bin:r/spira-releases/abc/spira:h/env/bin:/usr/local/bin:/usr/bin:/bin:h/.local/bin:h/.cargo/bin"
        );
    assert_eq!(
            release_path_with_env_and_tail("r/spira-releases/abc", "h/env/bin", "  ").unwrap(),
            "r/spira-releases/abc/bin:r/spira-releases/abc/spira:h/env/bin:/usr/local/bin:/usr/bin:/bin"
        );
    assert_eq!(
        release_path_with_env_and_tail("r/spira-releases/abc", "", "").unwrap(),
        release_path("r/spira-releases/abc")
    );
    let e = release_path_with_env_and_tail(
        "r/spira-releases/abc",
        "h/env/bin",
        "r/spira-releases/def/bin",
    )
    .unwrap_err();
    assert!(e.contains("r/spira-releases/def/bin"), "{e}");
}

#[test_id(t36d98r)]
#[test]
fn release_path_with_tail_refuses_a_tail_entry_inside_a_release() {
    let e = release_path_with_tail("r/spira-releases/abc", "r/spira-releases/def/bin").unwrap_err();
    assert!(e.contains("spira-releases"), "{e}");
    assert!(e.contains("r/spira-releases/def/bin"), "{e}");
}

#[test_id(t5ta4a0)]
#[test]
fn release_path_with_tail_refuses_a_tail_entry_inside_a_checkout() {
    let dir = testkit::TempDir::new("spira-config-tail-checkout");
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(dir.join(".git")).unwrap();
    let e = release_path_with_tail("r/spira-releases/abc", bin.to_str().unwrap()).unwrap_err();
    assert!(e.contains("checkout"), "{e}");
    assert!(e.contains(".git"), "{e}");
}

#[test_id(tgs3rwo)]
#[test]
fn a_retired_key_the_registry_in_force_declares_is_kept() {
    let tmp = testkit::TempDir::new("retired-kept");
    let dir = tmp.path().to_path_buf();
    let conf_d = dir.join("conf.d");
    std::fs::create_dir_all(dir.join("conf.toml.d")).unwrap();
    std::fs::create_dir_all(&conf_d).unwrap();
    std::fs::write(conf_d.join("SPIRA_UNIT_TEST_SLOW_SECS"), "TYPE=u32\nDOC=d\nDEFAULT<<'SPIRA_CONF_DEFAULT_EOF'\n    : \"${SPIRA_UNIT_TEST_SLOW_SECS:=600}\"\nSPIRA_CONF_DEFAULT_EOF\n").unwrap();
    let declaring = registry::Registry::from_dirs(&dir).unwrap();
    let text = "[spira]\nunit_test_slow_secs = 9\n";
    let (doc, w) = validate_with(text, &declaring).unwrap();
    assert!(
        doc.spira.unwrap().0.contains_key("unit_test_slow_secs") && w.is_empty(),
        "{w:?}"
    );
    std::fs::remove_dir_all(&conf_d).unwrap();
    std::fs::create_dir_all(&conf_d).unwrap();
    let (doc, w) = validate_with(text, &registry::Registry::from_dirs(&dir).unwrap()).unwrap();
    assert!(
        doc.spira
            .is_none_or(|s| !s.0.contains_key("unit_test_slow_secs")),
        "control: no registry declares it, so it is dropped"
    );
    assert!(
        w.iter()
            .any(|w| w.contains("unit_test_slow_secs is retired")),
        "{w:?}"
    );
}

#[test_id(tlhqai5)]
#[test]
fn the_retired_lifecycle_switch_refuses_off_and_warns_on() {
    assert_eq!(check_lifecycle_switch_env(None), Ok(None));
    assert_eq!(check_lifecycle_switch_env(Some("")), Ok(None));
    assert!(check_lifecycle_switch_env(Some("1"))
        .unwrap()
        .unwrap()
        .contains("retired"));
    assert!(check_lifecycle_switch_env(Some("true")).unwrap().is_some());
    for off in ["0", "false", "yes", "TRUE"] {
        let e = check_lifecycle_switch_env(Some(off)).unwrap_err();
        assert!(
            e.contains("sp-v62vn") && e.contains("Exit: remove it"),
            "{e}"
        );
    }
    let (_, w) =
        validate_with_warnings("[spira]\nid_prefix = \"sp\"\nlifecycle_enforce = true\n").unwrap();
    assert!(
        w.iter()
            .any(|w| w.contains("lifecycle_enforce is retired (sp-v62vn)")),
        "{w:?}"
    );
    let e = validate("[spira]\nid_prefix = \"sp\"\nlifecycle_enforce = false\n").unwrap_err();
    assert!(
        e.contains("spira.lifecycle_enforce") && e.contains("no off") && e.contains("Exit:"),
        "{e}"
    );
    assert!(validate("[spira]\nlifecycle_enforce = \"off\"\n").is_err());
}

#[test_id(tw4msg8)]
#[test]
fn valid_minimal_document() {
    let doc = validate("[spira]\nid_prefix = \"sp\"\nmax_dwarves = 4\n").expect("valid");
    assert_eq!(
        doc.spira.unwrap().get_u32("SPIRA_MAX_DWARVES").unwrap(),
        Some(4)
    );
}

#[test_id(t19hdy2)]
#[test]
fn unknown_key_names_its_path() {
    let (_, w) = validate_with_warnings("[spira]\nid_prefix = \"sp\"\nbogus = 1\n").unwrap();
    assert!(
        w.iter()
            .any(|m| m.starts_with("spira.bogus") && m.contains("newer release")),
        "{w:?}"
    );
    let err =
        validate("[spira]\nid_prefix = \"sp\"\nmax_dwarves = \"four\"\nbogus = 1\n").unwrap_err();
    assert!(err.starts_with("spira.max_dwarves"), "{err}");
}

#[test_id(t02bxla)]
#[test]
fn wrong_type_names_its_path() {
    let err = validate("[spira]\nid_prefix = \"sp\"\nmax_dwarves = \"four\"\n").unwrap_err();
    assert!(err.starts_with("spira.max_dwarves"), "{err}");
}

#[test_id(tdzo6ss)]
#[test]
fn validate_refuses_a_network_profile_other_than_default_or_offline() {
    for good in ["default", "offline"] {
        validate(&format!(
            "[spira]\nid_prefix = \"sp\"\ntestenv_network = \"{good}\"\n"
        ))
        .unwrap();
    }
    let err = validate("[spira]\nid_prefix = \"sp\"\ntestenv_network = \"bogus\"\n").unwrap_err();
    assert!(err.contains(testenv_network::NETWORK_KEY), "{err}");
}

#[test_id(tm04g1h)]
#[test]
fn validate_refuses_a_fixture_security_value_testenv_cannot_use() {
    let doc =
        |words: &str| format!("[spira]\nid_prefix = \"sp\"\ntestenv_fixture_security = {words}\n");
    for good in [r#"["builtin"]"#, r#"["--cap-add", "SYS_ADMIN"]"#] {
        validate(&doc(good)).unwrap();
    }
    for bad in ["[]", r#"["--network", "host"]"#] {
        let err = validate(&doc(bad)).unwrap_err();
        assert!(err.contains(testenv_security::SECURITY_KEY), "{bad}: {err}");
    }
}

#[test_id(t4ufhih)]
#[test]
fn a_wrongly_typed_value_names_its_path() {
    let err = validate("[spira]\nid_prefix = \"sp\"\nmax_dwarves = \"many\"\n").unwrap_err();
    assert!(err.starts_with("spira.max_dwarves"), "{err}");
}

#[test_id(tosql4s)]
#[test]
fn missing_required_repo_field() {
    let err = validate("[repo.home]\nmode = \"push\"\n").unwrap_err();
    assert!(err.starts_with("repo.home"), "{err}");
}

#[test_id(t1ubpch)]
#[test]
fn the_inline_comment_scar_is_refused_unquoted() {
    // sp-upkae's own scar: an inline `#` comment after a bare, unquoted value used to
    // be silently absorbed into that value by conf.sh's KEY=value reader. TOML has no
    // such ambiguity to inherit: a bare word is not a legal value at all, so the same
    // line is a hard parse error here rather than a value nobody refused.
    let err =
        validate("[spira]\nid_prefix = \"sp\"\ndb = /home/x # a trailing comment\n").unwrap_err();
    assert!(!err.is_empty());
}

#[test_id(t2u88fa)]
#[test]
fn the_inline_comment_scar_is_harmless_quoted() {
    let doc = validate("[spira]\nid_prefix = \"sp\"\ndb = \"home/x\" # a trailing comment\n")
        .expect("valid");
    assert_eq!(
        doc.spira.unwrap().get_str("SPIRA_DB").unwrap(),
        Some("home/x".to_string())
    );
}

#[test_id(tm0cv5z)]
#[test]
fn get_path_reads_nested_tables() {
    let doc = validate("[repo.home]\npath = \"/srv/checkouts/home\"\nmode = \"push\"\n").unwrap();
    assert_eq!(get_path(&doc, "repo.home.mode"), Some("push".to_string()));
    assert_eq!(get_path(&doc, "repo.home.base"), None);
}

#[test_id(tobgn1z)]
#[test]
fn export_sh_quotes_and_uppercases() {
    let doc =
        validate("[spira]\nid_prefix = \"sp\"\nhome_repo = \"a b\"\nmax_dwarves = 4\n").unwrap();
    let out = export_sh(&doc);
    assert!(out.contains("HOME_REPO='a b'\n"), "{out}");
    assert!(out.contains("MAX_DWARVES='4'\n"), "{out}");
}

#[test_id(tg0rhrh)]
#[test]
fn export_sh_renders_a_toml_bool_as_the_word_true_not_1() {
    // sp-9hwim: a caller reading a bool key off export --sh (mail.sh's SPIRA_MAIL_MUTE)
    // must match on "1|true", the same spelling every other [spira] bool key already
    // uses — never a bare `= "1"`, which a TOML `true` would silently fail.
    let doc = validate("[spira]\nid_prefix = \"sp\"\nmail_mute = true\n").unwrap();
    let out = export_sh(&doc);
    assert!(out.contains("MAIL_MUTE='true'\n"), "{out}");
}

#[test_id(t54tst5)]
#[test]
fn set_path_on_empty_document_creates_the_table() {
    let doc = set_path(&SpiraToml::default(), "spira.prod", "srv/x").unwrap();
    assert_eq!(
        doc.spira.unwrap().get_str("SPIRA_PROD").unwrap(),
        Some("srv/x".to_string())
    );
}

#[test_id(tkc6wwl)]
#[test]
fn set_path_replaces_without_disturbing_siblings() {
    let doc = validate("[spira]\nid_prefix = \"sp\"\nprod = \"/old\"\nmax_dwarves = 4\n").unwrap();
    let doc = set_path(&doc, "spira.prod", "new").unwrap();
    let spira = doc.spira.unwrap();
    assert_eq!(
        spira.get_str("SPIRA_PROD").unwrap(),
        Some("new".to_string())
    );
    assert_eq!(spira.get_u32("SPIRA_MAX_DWARVES").unwrap(), Some(4));
}

#[test_id(t9m5smy)]
#[test]
fn set_path_refuses_an_unknown_field() {
    let err = set_path(&SpiraToml::default(), "spira.bogus", "x").unwrap_err();
    assert!(err.starts_with("spira.bogus"), "{err}");
}

#[test_id(tditfyn)]
#[test]
fn a_retired_key_warns_instead_of_erroring() {
    let (doc, warnings) =
        validate_with_warnings("[spira]\nid_prefix = \"sp\"\nqueue_local_gate = 1\n")
            .expect("a retired key must not be a hard error");
    assert!(doc.spira.is_some());
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("queue_local_gate") && w.contains("sp-vsob2")),
        "{warnings:?}"
    );
}

#[test_id(t0v4ob4)]
#[test]
fn the_retired_repo_gate_key_warns_and_is_ignored() {
    let (doc, warnings) = validate_with_warnings(
        "[repo.spira]\npath = \"/p\"\nmode = \"push\"\ngate = \"bash spira/x.sh\"\n",
    )
    .expect("a retired repo key must not be a hard error");
    assert!(doc.repo.contains_key("spira"));
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("repo.spira.gate") && w.contains("sp-quu2w")),
        "{warnings:?}"
    );
    let (_, w) =
        validate_with_warnings("[repo.spira]\npath = \"/p\"\nmode = \"push\"\ngatee = 1\n")
            .unwrap();
    assert!(
        w.iter()
            .any(|m| m.starts_with("repo.spira.gatee") && !m.contains("retired")),
        "{w:?}"
    );
}

#[test_id(thypnig)]
#[test]
fn unsetting_a_retired_key_removes_it_instead_of_refusing() {
    let text = "[repo.spira]\npath = \"/p\"\nmode = \"push\"\ngate = \"bash spira/x.sh\"\n";
    let doc = validate(text).unwrap();
    let out = toml::to_string_pretty(&unset_path(&doc, "repo.spira.gate").unwrap()).unwrap();
    assert!(!out.contains("gate"), "{out}");
    assert!(out.contains("path = \"/p\""), "{out}");
    assert!(unset_path(&doc, "spira.aeon_cpu_quota").is_ok()); // ffx-ok
                                                               // Positive control: an unknown, never-retired key is still refused.
    assert!(unset_path(&doc, "repo.spira.gatee").is_err());
}

#[test_id(ttprqtw)]
#[test]
fn retired_cpu_quota_keys_warn_and_are_ignored() {
    // sp-b4oct: a live spira.toml still carrying the dwarf/landing CPU quota validates,
    // with one warning per key naming the retiring bead, and nothing exports them.
    let (doc, warnings) = validate_with_warnings(
        "[spira]\nid_prefix = \"sp\"\naeon_cpu_quota = \"400\"\nland_cpu_quota = \"70\"\n",
    )
    .expect("a retired CPU quota key must not be a hard error");
    for key in ["aeon_cpu_quota", "land_cpu_quota"] {
        // ffx-ok
        assert!(
            warnings
                .iter()
                .any(|w| w.contains(key) && w.contains("sp-b4oct")),
            "no warning for {key}: {warnings:?}"
        );
    }
    let sh = export_sh(&doc);
    assert!(
        !sh.contains("CPU_QUOTA"),
        "a retired key leaked into export --sh: {sh}"
    );
}

#[test_id(t0w506v)]
#[test]
fn a_retired_spill_key_warns_and_its_value_is_not_served() {
    let (doc, warnings) =
        validate_with_warnings("[spira]\nid_prefix = \"sp\"\nround_vm_spill = \"ec2-always\"\n")
            .expect("a retired spill key must not be a hard error");
    let sh = export_sh(&doc);
    assert!(
        !sh.contains("ROUND_VM_SPILL") && !sh.contains("ec2-always"),
        "a retired key leaked into export --sh: {sh}"
    );
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("round_vm_spill is retired (sp-kiz86a)")),
        "{warnings:?}"
    );
}

#[test_id(t3p40y3)]
#[test]
fn an_unknown_enum_value_loads_with_a_warning_and_refuses_only_its_reader() {
    let doc_text = "[spira]\nid_prefix = \"sp\"\n[repo.r]\npath = \"/p\"\nmode = \"push\"\nlanes = [\"plan\", \"future-lane\"]\ngate_mode = \"some-future-mode\"\n";
    let (doc, w) = validate_with_warnings(doc_text).unwrap();
    for k in ["repo.r.gate_mode", "repo.r.lanes[1]"] {
        assert!(w.iter().any(|m| m.starts_with(k)), "{k}: {w:?}");
    }
    assert_eq!(doc.repo["r"].lanes, vec![Lane::Plan]);
    let err = repo_gate_mode(&doc, "r").unwrap_err();
    assert!(
        err.contains("repo.r.gate_mode") && err.contains("some-future-mode"),
        "{err}"
    );
    assert_eq!(repo_gate_mode(&doc, "other").unwrap(), GateMode::Suites);
    let err = validate("[repo.r]\npath = \"/p\"\nmode = \"teleport\"\n").unwrap_err();
    assert!(
        err.contains("repo.r.mode") && err.contains("teleport"),
        "{err}"
    );
}

#[test_id(t02ojxl)]
#[test]
fn a_rewrite_never_drops_a_value_this_release_does_not_know() {
    let text = format!("{REPO_R}gate_mode = \"some-future-mode\"\n");
    let doc = validate(&text).unwrap();
    let edited = edit_text(&text, &doc, &set_path(&doc, "repo.r.format", "x").unwrap()).unwrap();
    assert!(
        edited.contains("some-future-mode") && edited.contains("format"),
        "{edited}"
    );
    let dir = testkit::TempDir::new("unknown-value");
    let p = dir.path().join("spira.toml");
    let err = serialize_and_write(&p, &doc).unwrap_err();
    assert!(err.contains("repo.r.gate_mode") && !p.exists(), "{err}");
}

#[test_id(tppl8dw)]
#[test]
fn a_misspelt_key_warns_as_unknown_but_a_bad_known_value_errors() {
    let (_, w) =
        validate_with_warnings("[spira]\nid_prefix = \"sp\"\nqueue_local_gatee = 1\n").unwrap();
    assert!(
        w.iter()
            .any(|m| m.starts_with("spira.queue_local_gatee") && !m.contains("retired")),
        "{w:?}"
    );
    let err = validate("[spira]\nid_prefix = \"sp\"\nqueue_local_gatee = 1\nmax_dwarves = true\n")
        .unwrap_err();
    assert!(err.starts_with("spira.max_dwarves"), "{err}");
}

#[test_id(t5da9bw)]
#[test]
fn a_config_setting_a_backfilled_key_is_told_it_is_retired() {
    let (_, warnings) =
        validate_with_warnings("[spira]\nid_prefix = \"sp\"\nconcierge_push_idle = 1\n")
            .expect("a retired key must validate, not error");
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("concierge_push_idle is retired (sp-al7va6)")),
        "got {warnings:?}"
    );
    assert!(crate::is_retired_path("spira.concierge_push_idle"));
}

#[test_id(tsfnz5o)]
#[test]
fn missing_from_retirement_catches_a_dropped_key() {
    use std::collections::BTreeSet;
    let active: BTreeSet<String> = ["a", "b"].iter().map(|s| s.to_string()).collect();
    let mut history = active.clone();
    history.insert("queue_local_gate".to_string());
    // Dropped, but listed in RETIRED_SPIRA_KEYS — not an offender.
    assert!(missing_from_retirement(&history, &active).is_empty());

    // Planted offender: dropped from `active` and never retired.
    history.insert("never_retired".to_string());
    assert_eq!(
        missing_from_retirement(&history, &active),
        vec!["never_retired".to_string()]
    );
}

#[test_id(tjzr9a7)]
#[test]
fn no_key_leaves_the_registry_unretired() {
    use std::collections::BTreeSet;
    let spira = testkit::manifest_dir().join("../spira");
    let history: BTreeSet<String> = std::fs::read_to_string(spira.join("conf.key-history"))
        .unwrap()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect();
    let registry = crate::registry::Registry::from_dirs(&spira).unwrap();
    let active: BTreeSet<String> = registry.keys.values().map(|k| k.field.clone()).collect();
    assert!(!history.is_empty() && !active.is_empty());
    let missing = missing_from_retirement(&history, &active);
    assert!(
        missing.is_empty(),
        "retire a dropped key with `spira-config retire spira.<key> --bead <id>`: {}",
        missing.join(" ")
    );
}

#[test_id(t48sb9y)]
#[test]
fn set_path_coerces_a_numeric_field() {
    let doc = set_path(&SpiraToml::default(), "spira.max_live_dwarves", "3").unwrap();
    assert_eq!(
        doc.spira
            .unwrap()
            .get_u32("SPIRA_MAX_LIVE_DWARVES")
            .unwrap(),
        Some(3)
    );
}

#[test_id(tutnf4s)]
#[test]
fn set_path_coerces_a_bool_field() {
    let doc = set_path(&SpiraToml::default(), "spira.mail_mute", "true").unwrap();
    assert_eq!(
        doc.spira.unwrap().get_bool("SPIRA_MAIL_MUTE").unwrap(),
        Some(true)
    );
}

#[test_id(t29diep)]
#[test]
fn set_path_keeps_a_numeric_looking_string_field_a_string() {
    // `instance` is a string field; a value that happens to parse as JSON must not be
    // coerced away from the string the schema actually wants.
    let doc = set_path(&SpiraToml::default(), "spira.instance", "123").unwrap();
    assert_eq!(
        doc.spira.unwrap().get_str("SPIRA_INSTANCE").unwrap(),
        Some("123".to_string())
    );
}

#[test_id(tj6z1xr)]
#[test]
fn a_sentinel_table_naming_only_a_sign_in_validates() {
    validate("[persona.sentinel]\nsign_ins = \"claude:/abs/dir\"\n").unwrap();
}

#[test_id(teye1nc)]
#[test]
fn a_claude_sign_in_sets_and_unsets_on_a_rune_dwarf_starts() {
    let doc = validate("[persona.builder]\nmodel = \"m\"\n").unwrap();
    let dir = testkit::TempDir::new("claude-config-dir");
    let abs = dir.path().to_str().unwrap();
    let doc = set_path(&doc, "persona.builder.sign_ins", &format!("claude:{abs}")).unwrap();
    assert_eq!(
        doc.persona["builder"].claude_config_dirs(),
        [std::path::PathBuf::from(abs)]
    );
    let out = toml::to_string_pretty(&doc).unwrap();
    assert!(
        out.contains(&format!("sign_ins = \"claude:{abs}\"")),
        "{out}"
    );
    let doc = unset_path(&doc, "persona.builder.sign_ins").unwrap();
    assert!(!toml::to_string_pretty(&doc).unwrap().contains("sign_ins"));
}

#[test_id(t70bq6y)]
#[test]
fn a_claude_sign_in_takes_a_list_and_writes_a_toml_array() {
    let doc = validate("[persona.builder]\nmodel = \"m\"\n").unwrap();
    let root = testkit::TempDir::new("claude-config-dirs");
    let (one, two) = (root.path().join("one"), root.path().join("two"));
    let entry = |d: &std::path::Path| format!("claude:{}", d.display());
    let list = serde_json::json!([entry(&one), entry(&two)]).to_string();
    let doc = set_path(&doc, "persona.builder.sign_ins", &list).unwrap();
    assert_eq!(
        doc.persona["builder"].claude_config_dirs(),
        [one.clone(), two.clone()]
    );
    let out = toml::to_string_pretty(&doc).unwrap();
    assert!(
        out.contains("sign_ins = [") && out.contains(two.to_str().unwrap()),
        "{out}"
    );
    assert!(validate(&out).is_ok(), "{out}");
    let single = set_path(&doc, "persona.builder.sign_ins", &entry(&one)).unwrap();
    assert!(toml::to_string_pretty(&single)
        .unwrap()
        .contains(&format!("sign_ins = \"claude:{}\"", one.display())));
}

#[test_id(t2jp6uk)]
#[test]
fn a_claude_sign_in_refuses_an_empty_repeated_relative_or_undispatched_list() {
    for (text, why) in [
        ("[persona.builder]\nmodel = \"m\"\nsign_ins = []\n", "empty"),
        (
            "[persona.builder]\nmodel = \"m\"\nsign_ins = [\"claude:/a\", \"claude:/a\"]\n",
            "more than once",
        ),
        (
            "[persona.builder]\nmodel = \"m\"\nsign_ins = [\"claude:/a\", \"claude:b\"]\n",
            "absolute",
        ),
    ] {
        let err = validate(text).unwrap_err();
        assert!(
            err.contains("persona.builder.sign_ins") && err.contains(why),
            "{err}"
        );
    }
}

#[test_id(t0tw73v)]
#[test]
fn a_claude_sign_in_refuses_a_relative_path() {
    let err =
        validate("[persona.builder]\nmodel = \"m\"\nsign_ins = \"claude:rel/dir\"\n").unwrap_err();
    assert!(
        err.contains("persona.builder.sign_ins") && err.contains("absolute"),
        "{err}"
    );
    let dir = testkit::TempDir::new("claude-config-dir-rel");
    let file = dir.path().join("spira.toml");
    let text = "[persona.builder]\nmodel = \"m\"\n";
    std::fs::write(&file, text).unwrap();
    let e = set_paths_in_file(
        &file,
        &[("persona.builder.sign_ins", "claude:rel/dir")],
        crate::writers::Writer::Program,
    )
    .unwrap_err();
    assert!(e.contains("persona.builder.sign_ins"), "{e}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
}

#[test_id(tr5fv2z)]
#[test]
fn a_claude_sign_in_is_refused_on_a_rune_dwarf_does_not_start() {
    let rune = "concierge";
    let text = format!("[persona.{rune}]\nmodel = \"m\"\nsign_ins = \"claude:/abs/dir\"\n");
    let err = validate(&text).unwrap_err();
    assert!(
        err.contains(&format!("persona.{rune}.sign_ins")) && err.contains("not started by dwarf"),
        "{err}"
    );
}

#[test_id(tv5x79d)]
#[test]
fn agent_sets_and_unsets_on_a_rune_dwarf_starts() {
    let doc = validate("[persona.builder]\nmodel = \"m\"\n").unwrap();
    let doc = set_path(&doc, "persona.builder.agent", "codex-stream").unwrap();
    assert_eq!(
        doc.persona["builder"].agent.as_deref(),
        Some("codex-stream")
    );
    let out = toml::to_string_pretty(&doc).unwrap();
    assert!(out.contains("agent = \"codex-stream\""), "{out}");
    let doc = unset_path(&doc, "persona.builder.agent").unwrap();
    assert_eq!(doc.persona["builder"].agent, None);
}

#[test_id(t35z0le)]
#[test]
fn an_empty_agent_is_refused_naming_the_key() {
    let err = validate("[persona.builder]\nmodel = \"m\"\nagent = \"\"\n").unwrap_err();
    assert!(
        err.contains("persona.builder.agent") && err.contains("empty"),
        "{err}"
    );
}

#[test_id(trhj6a0)]
#[test]
fn agent_is_refused_on_a_rune_dwarf_does_not_start() {
    let err = validate("[persona.concierge]\nmodel = \"m\"\nagent = \"x\"\n").unwrap_err();
    assert!(
        err.contains("persona.concierge.agent") && err.contains("not started by dwarf"),
        "{err}"
    );
}

#[test_id(tfcgsrn)]
#[test]
fn a_claude_sign_in_is_admitted_on_the_pilgrim() {
    validate("[persona.pilgrim]\nmodel = \"m\"\nsign_ins = \"claude:/abs/dir\"\n").unwrap();
}

#[test_id(todaobp)]
#[test]
fn archivist_claude_sign_in_is_admitted_with_no_model_and_set_writes_it() {
    validate("[persona.archivist]\nsign_ins = \"claude:/abs/dir\"\n").unwrap();
    let dir = testkit::TempDir::new("archivist-signin");
    let file = dir.join("spira.toml");
    std::fs::write(&file, "[spira]\nid_prefix = \"sp\"\n").unwrap();
    let acct = dir.join("acct").display().to_string();
    set_paths_in_file(
        &file,
        &[("persona.archivist.sign_ins", &format!("claude:{acct}"))],
        crate::writers::Writer::Program,
    )
    .unwrap();
    assert!(std::fs::read_to_string(&file)
        .unwrap()
        .contains(&format!("sign_ins = \"claude:{acct}\"")));
}

#[test_id(t8tynog)]
#[test]
fn unset_path_removes_the_key_and_keeps_siblings() {
    let doc =
        validate("[spira]\nid_prefix = \"sp\"\nmax_live_dwarves = 3\nmax_dwarves = 4\n").unwrap();
    let doc = unset_path(&doc, "spira.max_live_dwarves").unwrap();
    // omitted entirely from the serialized document, not written as an empty value.
    let out = toml::to_string_pretty(&doc).unwrap();
    assert!(!out.contains("max_live_dwarves"), "{out}");
    let spira = doc.spira.unwrap();
    assert_eq!(spira.get_u32("SPIRA_MAX_LIVE_DWARVES").unwrap(), None);
    assert_eq!(spira.get_u32("SPIRA_MAX_DWARVES").unwrap(), Some(4));
}

// Env edits go through `testkit::env`, which serializes every test in this binary.
static SCRATCH_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn scratch_dir(tag: &str) -> testkit::TempDir {
    let n = SCRATCH_COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    testkit::TempDir::new(&format!("spira-config-lib-test-{tag}-{n}"))
}

#[test_id(tkvmilj)]
#[test]
fn find_under_locates_the_file() {
    let dir = scratch_dir("find-under-present");
    std::fs::write(dir.join(FILE_NAME), "[spira]\n").unwrap();
    assert_eq!(find_under(&dir), Some(dir.join(FILE_NAME)));
}

#[test_id(t6r28sp)]
#[test]
fn find_under_is_none_when_absent() {
    // POSITIVE CONTROL for find_under_locates_the_file: an empty scratch dir must not
    // report a file that was never written.
    let dir = scratch_dir("find-under-absent");
    assert_eq!(find_under(&dir), None);
}

#[test_id(tqcbg1u)]
#[test]
fn discover_prefers_the_explicit_path_over_the_environment() {
    let _env = testkit::env(&[("SPIRA_TOML", Some("should-not-be-used/spira.toml"))]);
    let explicit = PathBuf::from("explicit/spira.toml");
    assert_eq!(discover(Some(explicit.clone())), Some(explicit));
}

#[test_id(tccoccs)]
#[test]
fn discover_never_falls_back_through_spira_repo() {
    // REGRESSION (sp-hconl): discover() used to offer $SPIRA_REPO/spira.toml as a
    // candidate (sp-cx0mj); sp-9hwim's bash rewrite deliberately dropped that tier from
    // conf.sh a day later ("the running system must not read [from beside the checkout]
    // at all") and this function was never updated to match. A spira.toml sitting right
    // there, with nothing at the XDG/etc tiers, must resolve to None, not that file. The
    // tier logic itself is exercised in full in `locate`'s own tests; this is the
    // public-wrapper regression guard.
    if Path::new(&format!("{}/spira/spira.toml", system_paths::ETC)).is_file() {
        eprintln!("skipping: this machine has a real /etc/spira/spira.toml");
        return;
    }
    let dir = scratch_dir("discover-repo");
    let repo_dir = dir.join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    std::fs::write(repo_dir.join(FILE_NAME), "[spira]\n").unwrap();
    let empty_home = dir.join("home-empty");
    std::fs::create_dir_all(&empty_home).unwrap();
    let _env = testkit::env(&[
        ("SPIRA_TOML", None),
        ("XDG_CONFIG_HOME", None),
        ("SPIRA_REPO", repo_dir.to_str()),
        ("HOME", empty_home.to_str()),
    ]);
    assert_eq!(discover(None), None);
}

#[test_id(tdnwb26)]
#[test]
fn load_reads_and_validates() {
    let dir = scratch_dir("load-ok");
    let path = dir.join(FILE_NAME);
    std::fs::write(&path, "[spira]\nid_prefix = \"sp\"\nmax_dwarves = 4\n").unwrap();
    let doc = load(&path).expect("valid document");
    assert_eq!(
        doc.spira.unwrap().get_u32("SPIRA_MAX_DWARVES").unwrap(),
        Some(4)
    );
}

#[test_id(tpu6gar)]
#[test]
fn load_names_the_path_on_a_parse_error() {
    let dir = scratch_dir("load-bad");
    let path = dir.join(FILE_NAME);
    std::fs::write(&path, "[spira]\nid_prefix = \"sp\"\nmax_dwarves = true\n").unwrap();
    let err = load(&path).unwrap_err();
    assert!(err.contains(&path.display().to_string()), "{err}");
}

#[test_id(t3o7xnb)]
#[test]
fn setting_lanes_drops_a_value_the_release_does_not_know() {
    let dir = testkit::TempDir::new("spira-config-unknown-lane");
    let path = dir.join("spira.toml");
    std::fs::write(
        &path,
        "[repo.r]\npath = \"/x\"\nmode = \"queue.local\"\nlanes = [\"plan\", \"groom\", \"spike\"]\n",
    )
    .unwrap();
    set_paths_in_file(
        &path,
        &[("repo.r.lanes", "[\"plan\",\"spike\"]")],
        crate::writers::Writer::Operator,
    )
    .unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(!text.contains("groom"), "{text}");
    assert!(validate_with_warnings(&text).unwrap().1.is_empty());
}

#[test_id(tbfh9yl)]
#[test]
fn set_paths_in_file_writes_both_or_neither() {
    let dir = testkit::TempDir::new("spira-config-setpaths");
    let path = dir.join("spira.toml");
    std::fs::write(
        &path,
        "[repo.r]\npath = \"/x\"\nmode = \"queue.local\"\nbase = \"local/main\"\n",
    )
    .unwrap();
    set_paths_in_file(
        &path,
        &[
            ("repo.r.mode", "queue.forge"),
            ("repo.r.base", "origin/main"),
        ],
        crate::writers::Writer::Program,
    )
    .unwrap();
    let doc = load(&path).unwrap();
    assert_eq!(
        get_path(&doc, "repo.r.mode").as_deref(),
        Some("queue.forge")
    );
    assert_eq!(
        get_path(&doc, "repo.r.base").as_deref(),
        Some("origin/main")
    );
    let before = std::fs::read_to_string(&path).unwrap();
    assert!(set_paths_in_file(
        &path,
        &[("repo.r.base", "local/main"), ("repo.r.mode", "bogus")],
        crate::writers::Writer::Program
    )
    .is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    let _ = std::fs::remove_dir_all(&dir);
}

// ------------------------------------------------------------ gate_mode (sp-2ghui)

const REPO_R: &str = "[repo.r]\npath = \"/x\"\nmode = \"queue.local\"\n";

#[test_id(tyn10w8)]
#[test]
fn gate_mode_defaults_to_suites_when_absent() {
    let doc = validate(REPO_R).unwrap();
    assert_eq!(repo_gate_mode(&doc, "r").unwrap(), GateMode::Suites);
    assert_eq!(
        repo_gate_mode(&doc, "no-such-repo").unwrap(),
        GateMode::Suites
    );
    assert_eq!(get_path(&doc, "repo.r.gate_mode"), None);
}

#[test_id(tt1ifv9)]
#[test]
fn gate_mode_reads_every_value() {
    for (v, want) in [
        ("unit", GateMode::Unit),
        ("suites", GateMode::Suites),
        ("fences", GateMode::Fences),
    ] {
        let doc = validate(&format!("{REPO_R}gate_mode = \"{v}\"\n")).unwrap();
        assert_eq!(repo_gate_mode(&doc, "r").unwrap(), want);
        assert_eq!(want.as_str(), v);
        assert_eq!(get_path(&doc, "repo.r.gate_mode").as_deref(), Some(v));
    }
}

#[test_id(t9ir01x)]
#[test]
fn gate_mode_refuses_anything_else() {
    for bad in ["\"Unit\"", "\"fast\"", "\"Fences\"", "\"fence\"", "\"\""] {
        let doc = validate(&format!("{REPO_R}gate_mode = {bad}\n")).unwrap();
        let err = repo_gate_mode(&doc, "r").unwrap_err();
        assert!(err.contains("repo.r.gate_mode"), "{bad}: {err}");
    }
    for bad in ["true", "1"] {
        let err = validate(&format!("{REPO_R}gate_mode = {bad}\n")).unwrap_err();
        assert!(err.contains("repo.r.gate_mode"), "{bad}: {err}");
    }
}

#[test_id(t0s9u4c)]
#[test]
fn gate_mode_is_set_and_reverted_through_set_path() {
    let doc = validate(REPO_R).unwrap();
    let on = set_path(&doc, "repo.r.gate_mode", "unit").unwrap();
    assert_eq!(repo_gate_mode(&on, "r").unwrap(), GateMode::Unit);
    let text = toml::to_string_pretty(&on).unwrap();
    assert!(text.contains("gate_mode = \"unit\""), "{text}");
    assert!(set_path(&doc, "repo.r.gate_mode", "fast").is_err());
    let off = set_path(&on, "repo.r.gate_mode", "suites").unwrap();
    assert_eq!(repo_gate_mode(&off, "r").unwrap(), GateMode::Suites);
    let gone = unset_path(&on, "repo.r.gate_mode").unwrap();
    assert_eq!(repo_gate_mode(&gone, "r").unwrap(), GateMode::Suites);
    let fences = set_path(&doc, "repo.r.gate_mode", "fences").unwrap();
    assert_eq!(repo_gate_mode(&fences, "r").unwrap(), GateMode::Fences);
    assert!(toml::to_string_pretty(&fences)
        .unwrap()
        .contains("gate_mode = \"fences\""));
}

#[test_id(tvd0vi4)]
#[test]
fn set_path_repo_land_writes_the_mode_field() {
    let doc = validate("[repo.home]\npath = \"/srv/home\"\nmode = \"push\"\n").unwrap();
    let doc = set_path(&doc, "repo.home.land", "queue.local").unwrap();
    assert_eq!(doc.repo["home"].mode, LandMode::QueueLocal);
    assert_eq!(
        get_path(&doc, "repo.home.land"),
        Some("queue.local".to_string())
    );
    assert_eq!(
        get_path(&doc, "repo.home.mode"),
        Some("queue.local".to_string())
    );
}

#[test_id(tx19oln)]
#[test]
fn gate_string_with_quotes_dollar_and_newlines_round_trips_through_toml() {
    let gate = "echo \"hi\" && $(rm -rf /) # not really\nnext line\n\t'quoted'";
    let doc = set_path(
        &validate("[repo.home]\npath = \"/srv/home\"\nmode = \"push\"\n").unwrap(),
        "repo.home.base",
        gate,
    )
    .unwrap();
    let out = toml::to_string_pretty(&doc).expect("serializes");
    let reparsed = validate(&out).expect("the serialized document must still validate");
    assert_eq!(reparsed.repo["home"].base.as_deref(), Some(gate));
}

#[test_id(tb4hcon)]
#[test]
fn is_secret_shaped_matches_credential_shaped_names_case_insensitively() {
    for name in [
        "token",
        "BROKER_GH_TOKEN",
        "db_password",
        "Credential",
        "some_dsn",
    ] {
        assert!(is_secret_shaped(name), "{name} should be secret-shaped");
    }
    for name in ["home_repo", "max_dwarves", "gate", "path"] {
        assert!(
            !is_secret_shaped(name),
            "{name} should not be secret-shaped"
        );
    }
}

#[test_id(tkti7ro)]
#[test]
fn export_sh_omits_a_secret_shaped_field() {
    let doc = validate("[spira]\nhome_repo = \"a\"\nbroker_gh_token = \"ghp_x\"\n").unwrap();
    let out = export_sh(&doc);
    assert!(out.contains("HOME_REPO="), "{out}");
    assert!(!out.contains("ghp_x"), "{out}");
    assert!(!out.to_uppercase().contains("TOKEN"), "{out}");
}

#[test_id(tlqybrs)]
#[test]
fn atomic_write_start_leaves_the_destination_untouched_until_commit() {
    let tmp = testkit::TempDir::new("spira-config-test");
    let dir = tmp.path().to_path_buf();
    let dest = dir.join("spira.toml");
    std::fs::write(&dest, "original").unwrap();

    let pending = atomic_write_start(&dest, "replacement").expect("temp write succeeds");
    assert_eq!(std::fs::read_to_string(&dest).unwrap(), "original");

    atomic_write_commit(pending).expect("commit succeeds");
    assert_eq!(std::fs::read_to_string(&dest).unwrap(), "replacement");
    std::fs::remove_dir_all(&dir).ok();
}

#[test_id(tc8vkto)]
#[test]
fn atomic_write_dropped_without_commit_leaves_no_temp_file_and_the_original_intact() {
    let tmp = testkit::TempDir::new("spira-config-test-drop");
    let dir = tmp.path().to_path_buf();
    let dest = dir.join("spira.toml");
    std::fs::write(&dest, "original").unwrap();

    {
        let _pending = atomic_write_start(&dest, "never committed").expect("temp write succeeds");
        // simulates a crash between the temp write and the rename: dropped, never committed
    }
    assert_eq!(std::fs::read_to_string(&dest).unwrap(), "original");
    let leftover: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
        .collect();
    assert!(leftover.is_empty(), "{leftover:?}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test_id(tlrul09)]
#[test]
fn two_pending_writes_to_one_path_never_share_a_temp_file() {
    let tmp = testkit::TempDir::new("spira-config-test-twice");
    let dest = tmp.path().join("spira.toml");
    std::fs::write(&dest, "original").unwrap();

    let long = atomic_write_start(&dest, "a much longer replacement\n").expect("first temp write");
    let short = atomic_write_start(&dest, "short\n").expect("second temp write");
    atomic_write_commit(long).expect("first commit succeeds");
    atomic_write_commit(short).expect("second commit succeeds");

    assert_eq!(std::fs::read_to_string(&dest).unwrap(), "short\n");
}

/// Runs `edit` on another thread while this one holds the lock on a config of `before`,
/// requires the file to stay as written, writes `held` as the holder, then lets `edit` go.
fn edit_behind_the_lock(before: &str, held: &str, edit: fn(&std::path::Path)) -> String {
    let tmp = testkit::TempDir::new("spira-config-test-lock");
    let path = tmp.path().join("spira.toml");
    std::fs::write(&path, before).unwrap();
    let lock = lock_config(&path).unwrap();

    let writer = std::thread::spawn({
        let path = path.clone();
        move || edit(&path)
    });
    while !writer.is_finished()
        && !testkit::flock_has_waiter(&path.with_file_name(".spira.toml.lock"))
    {
        std::thread::yield_now();
    }
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        before,
        "written while the lock was held"
    );
    write_atomic(&path, held).unwrap();
    drop(lock);
    writer.join().unwrap();
    std::fs::read_to_string(&path).unwrap()
}

#[test_id(t2imup5)]
#[cfg_attr(
    not(target_os = "linux"),
    ignore = "only Linux lists who waits for a lock"
)]
#[test]
fn a_config_edit_waits_for_the_lock_and_keeps_what_its_holder_wrote() {
    let held = format!("{REPO_R}format = \"held\"\n");
    let after = edit_behind_the_lock(REPO_R, &held, |p| {
        set_paths_in_file(
            p,
            &[("repo.r.base", "local/main")],
            crate::writers::Writer::Program,
        )
        .unwrap()
    });
    let doc = validate(&after).unwrap();
    assert_eq!(get_path(&doc, "repo.r.base").as_deref(), Some("local/main"));
    assert_eq!(get_path(&doc, "repo.r.format").as_deref(), Some("held"));
}

#[test_id(tdtebdi)]
#[cfg_attr(
    not(target_os = "linux"),
    ignore = "only Linux lists who waits for a lock"
)]
#[test]
fn a_table_removal_waits_for_the_lock_and_keeps_what_its_holder_wrote() {
    let before = format!("{REPO_R}[publish.r]\nremote = \"origin\"\n");
    let held = before.replace("[publish.r]", "format = \"held\"\n[publish.r]");
    let after = edit_behind_the_lock(&before, &held, |p| {
        assert!(remove_named_tables_in_file(p, &["publish"], "r").unwrap())
    });
    let doc = validate(&after).unwrap();
    assert!(doc.publish.is_empty(), "{after}");
    assert_eq!(get_path(&doc, "repo.r.format").as_deref(), Some("held"));
}

#[test_id(thw9r5b)]
#[test]
fn backup_existing_copies_the_old_file_and_is_a_noop_when_absent() {
    let tmp = testkit::TempDir::new("spira-config-test-backup");
    let dir = tmp.path().to_path_buf();
    let dest = dir.join("spira.toml");

    assert_eq!(backup_existing(&dest).unwrap(), None);

    std::fs::write(&dest, "before").unwrap();
    let backup = backup_existing(&dest).unwrap().expect("a backup path");
    assert_eq!(std::fs::read_to_string(&backup).unwrap(), "before");
    std::fs::remove_dir_all(&dir).ok();
}

#[test_id(tifyofg)]
#[test]
fn backups_stay_bounded_keep_the_newest_and_trim_a_backlog() {
    let tmp = testkit::TempDir::new("spira-config-test-backup-bound");
    let dest = tmp.path().join("spira.toml");
    std::fs::write(&dest, "v0").unwrap();
    for i in 0..(BACKUPS_KEPT + 30) {
        std::fs::write(
            tmp.path().join(format!("spira.toml.bak.{}.1", 1000 + i)),
            "old",
        )
        .unwrap();
    }
    std::fs::write(tmp.path().join("spira.toml.bak.notes"), "x").unwrap();
    let count = || {
        std::fs::read_dir(tmp.path())
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .strip_prefix("spira.toml.bak.")
                    .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
            })
            .count()
    };
    let mut last = None;
    for i in 0..(BACKUPS_KEPT * 2) {
        std::fs::write(&dest, format!("v{i}")).unwrap();
        last = backup_existing(&dest).unwrap();
        assert!(count() <= BACKUPS_KEPT);
    }
    assert_eq!(count(), BACKUPS_KEPT);
    assert_eq!(
        std::fs::read_to_string(last.unwrap()).unwrap(),
        format!("v{}", BACKUPS_KEPT * 2 - 1)
    );
    assert!(tmp.path().join("spira.toml.bak.notes").exists());
}

#[test_id(tf88szu)]
#[test]
fn the_complete_fixture_reads_under_the_testkit_loaded_host_allowance() {
    let doc = fixture_doc(&Default::default());
    let read = doc
        .spira
        .as_ref()
        .expect("the fixture has a spira section")
        .get_u64("SPIRA_LC_MAX_READ_MS")
        .unwrap();
    assert_eq!(read, Some(testkit::LOADED_HOST_MAX_READ_MS));
}

#[test_id(t5v7sro)]
#[test]
fn every_export_key_is_registered() {
    // `resolve` computes these itself; no registry file declares them.
    const COMPUTED: &[&str] = &["SPIRA_GATE_NOVERDICT", "SPIRA_GATE_BASEFAIL"];
    let home = testkit::manifest_dir().join("../spira");
    let registry = registry::Registry::from_dirs(&home).unwrap();
    assert!(
        registry.get("SPIRA_OTEL_KEEP_DAYS").is_some(),
        "control: the tree's registry was read"
    );
    let unregistered: Vec<&str> = resolve::EXPORT_KEYS
        .iter()
        .copied()
        .filter(|k| !COMPUTED.contains(k) && registry.get(k).is_none())
        .collect();
    assert!(
        unregistered.is_empty(),
        "EXPORT_KEYS names keys the registry does not declare: {unregistered:?}"
    );
}

#[test_id(tt1jqob)]
#[test]
fn a_persona_naming_an_unregistered_executor_is_refused_naming_both() {
    let e = validate("[persona.builder]\nmodel = \"m\"\nexecutor = \"far\"\n").unwrap_err();
    assert!(
        e.contains("persona.builder.executor") && e.contains("\"far\""),
        "{e}"
    );
}

#[test_id(t2vcesh)]
#[test]
fn a_persona_naming_local_or_a_registered_executor_validates() {
    validate("[persona.builder]\nmodel = \"m\"\nexecutor = \"local\"\n").unwrap();
    let dir = testkit::TempDir::new("executor-adapter");
    let adapter = dir.join("adapter").display().to_string();
    let doc = validate(&format!(
        "[executor.far]\ncommand = [\"{adapter}\", \"--zone\", \"a\"]\n\n[persona.builder]\nmodel = \"m\"\nexecutor = \"far\"\n"
    ))
    .unwrap();
    assert_eq!(doc.persona["builder"].executor.as_deref(), Some("far"));
    assert_eq!(doc.executor["far"].command[0], adapter);
}

#[test_id(txy1wgz)]
#[test]
fn local_cannot_be_registered_and_an_adapter_is_an_absolute_program() {
    let e = validate("[executor.local]\ncommand = [\"/x\"]\n").unwrap_err();
    assert!(e.contains("executor.local"), "{e}");
    let e = validate("[executor.far]\ncommand = [\"adapter\"]\n").unwrap_err();
    assert!(e.contains("executor.far.command"), "{e}");
    let e = validate("[executor.far]\n").unwrap_err();
    assert!(e.contains("executor.far.command"), "{e}");
}

#[test_id(tcn4r8v)]
#[test]
fn a_concierge_profile_names_an_absolute_provider_and_never_the_built_in_name() {
    let dir = testkit::TempDir::new("concierge-provider");
    let provider = dir.join("provider").display().to_string();
    let doc = validate(&format!(
        "[concierge.site]\nprovider = [\"{provider}\", \"--flag\"]\n"
    ))
    .unwrap();
    assert_eq!(doc.concierge["site"].provider[0], provider);
    for bad in [
        "[concierge.concierge]\nprovider = [\"x\"]\n",
        "[concierge.site]\nprovider = [\"provider\"]\n",
        "[concierge.site]\n",
        "[concierge.\"a b\"]\nprovider = [\"x\"]\n",
    ] {
        let e = validate(bad).unwrap_err();
        assert!(e.contains("concierge."), "{bad}: {e}");
    }
}

// ---- the roster rules on a file ----
fn strict_file(dir: &std::path::Path, name: &str, text: &str) -> Result<(), String> {
    let p = layer(dir, name, text);
    load_strict(std::path::Path::new(&p)).map(drop)
}

#[test_id(tacpc01)]
#[test]
fn a_persona_runs_only_on_a_declared_tool_that_can_be_boxed() {
    let tool = "[tool.a]\ncommand = [\"a\", \"acp\"]\naddresses = [\"h.example:443\"]\n";
    let dir = system_paths::TMP;
    let doc = validate(&format!(
        "{tool}[persona.builder]\nsign_ins = [\"claude:{dir}\", \"a:a-home\"]\n"
    ))
    .unwrap();
    let builder = &doc.persona["builder"];
    assert_eq!(
        builder.claude_config_dirs(),
        [std::path::PathBuf::from(dir)]
    );
    assert_eq!(builder.sign_in_entries()[1].to_string(), "a:a-home");
    for (text, why) in [
        (
            "[persona.builder]\nsign_ins = \"b:home\"\n".to_string(),
            "not declared",
        ),
        (
            "[persona.builder]\nsign_ins = \"/a\"\n".to_string(),
            "not <tool>:<sign-in>",
        ),
        (
            format!("{tool}[persona.builder]\nsign_ins = \"a:some/dir\"\n"),
            "podman volume or an absolute directory",
        ),
        ("[tool.a]\ncommand = []\n".to_string(), "tool.a.command"),
        ("[tool.claude]\ncommand = [\"a\"]\n".to_string(), "built in"),
        (tool.replace(":443", ""), "host:port"),
        (format!("{tool}hook = \"b\"\n"), "tool.a.hook knows only"),
        (
            "[tool.a]\ncommand = [\"~/bin/agy\"]\n".to_string(),
            "tool.a.hook must be",
        ),
        (
            format!("{tool}[persona.concierge]\nsign_ins = \"a:h\"\n"),
            "not started by dwarf",
        ),
    ] {
        let e = validate(&text).unwrap_err();
        assert!(e.contains(why), "{text}: {e}");
    }
}

// The operator leaves a repository out of a tool by naming it.
#[test_id(tsi0001)]
#[test]
fn a_repository_is_left_out_of_a_tool_by_its_name_or_a_list() {
    let doc = validate("[tool.a]\ncommand = [\"a\"]\n").unwrap();
    for (value, want) in [
        ("one", vec!["one"]),
        ("[\"one\",\"two\"]", vec!["one", "two"]),
    ] {
        let set = set_path(&doc, "tool.a.left_out_repos", value).unwrap();
        assert_eq!(set.tool["a"].left_out_repos.as_ref().unwrap().items(), want);
    }
}

#[test_id(t9dk5t2)]
#[test]
fn a_file_with_a_rostered_persona_and_no_model_is_refused_by_the_strict_load() {
    let d = testkit::TempDir::new("spira-config-roster-model");
    let head = "[spira]\nid_prefix = \"sp\"\nrunes = [\"ops\", \"mender\"]\n[persona.ops]\nmodel = \"m\"\n";
    let e = strict_file(d.path(), "a.toml", head).unwrap_err();
    assert!(e.contains("persona.mender.model"), "{e}");
    let fixed = format!("{head}[persona.mender]\nmodel = \"m\"\n");
    strict_file(d.path(), "b.toml", &fixed).unwrap();
}

#[test_id(t4ox3z4)]
#[test]
fn a_file_with_a_partition_label_for_an_unrostered_persona_is_refused_by_the_strict_load() {
    let d = testkit::TempDir::new("spira-config-roster-label");
    let text = "[spira]\nid_prefix = \"sp\"\nrunes = [\"ops\"]\nmender_label = \"w\"\n[persona.ops]\nmodel = \"m\"\n";
    let e = strict_file(d.path(), "a.toml", text).unwrap_err();
    assert!(
        e.contains("spira.mender_label") && e.contains("spira.runes"),
        "{e}"
    );
}

#[test_id(tr0fxva)]
#[test]
fn a_model_in_the_override_layer_satisfies_a_roster_in_the_base() {
    let d = testkit::TempDir::new("spira-config-roster-layers");
    let base = layer(
        d.path(),
        "base.toml",
        "[spira]\nid_prefix = \"sp\"\nrunes = [\"mender\"]\n",
    );
    let over = layer(d.path(), "o.toml", "[persona.mender]\nmodel = \"m\"\n");
    load_strict(std::path::Path::new(&format!("{base}:{over}"))).unwrap();
    let e = load_strict(std::path::Path::new(&base)).unwrap_err();
    assert!(e.contains("persona.mender.model"), "{e}");
}

#[test_id(tc6v1ha)]
#[test]
fn the_file_refusals_name_a_missing_id_prefix_and_a_missing_model_together() {
    let d = testkit::TempDir::new("spira-config-roster-both");
    let p = layer(d.path(), "a.toml", "[spira]\nrunes = [\"mender\"]\n");
    let path = std::path::Path::new(&p);
    let (doc, _) = load_with_warnings(path).unwrap();
    let lines = file_strict_refusals(path, &doc);
    assert!(lines.iter().any(|l| l.contains("id_prefix")), "{lines:?}");
    assert!(
        lines.iter().any(|l| l.contains("persona.mender.model")),
        "{lines:?}"
    );
}

const PROFILED: &str = "[executor.far]\ncommand = [\"/opt/far/adapter\"]\n\n[launch_profile.A]\nagent = \"agent-a\"\nmodel = \"model-a\"\n\n[launch_profile.B]\nexecutor = \"far\"\nagent = \"agent-b\"\nmodel = \"model-b\"\n\n[persona.builder]\nmodel = \"m\"\n";

#[test_id(tlp0001)]
#[test]
fn a_launch_policy_naming_an_undeclared_profile_is_refused_naming_the_key() {
    let doc = format!("{PROFILED}launch_policy = {{ A = 1, C = 1 }}\n");
    let e = validate(&doc).unwrap_err();
    assert!(
        e.contains("persona.builder.launch_policy") && e.contains("\"C\""),
        "{e}"
    );
}

#[test_id(tlp0002)]
#[test]
fn a_launch_policy_whose_weights_sum_to_zero_is_refused_naming_the_key() {
    let doc = format!("{PROFILED}launch_policy = {{ A = 0, B = 0 }}\n");
    let e = validate(&doc).unwrap_err();
    assert!(
        e.contains("persona.builder.launch_policy") && e.contains("sum to 0"),
        "{e}"
    );
}

#[test_id(tlp0003)]
#[test]
fn a_launch_profile_naming_an_unregistered_executor_is_refused_naming_the_profile() {
    let doc = PROFILED.replace("executor = \"far\"", "executor = \"gone\"");
    let e = validate(&doc).unwrap_err();
    assert!(
        e.contains("launch_profile.B.executor") && e.contains("\"gone\""),
        "{e}"
    );
}

#[test_id(tlp0004)]
#[test]
fn a_launch_policy_set_through_the_cli_path_is_refused_and_left_unwritten_when_it_cannot_resolve() {
    let d = testkit::TempDir::new("spira-config-launch-set");
    let file = d.path().join("spira.toml");
    std::fs::write(&file, PROFILED).unwrap();
    let e = set_paths_in_file(
        &file,
        &[("persona.builder.launch_policy", "{\"A\":1,\"C\":2}")],
        crate::writers::Writer::Program,
    )
    .unwrap_err();
    assert!(e.contains("persona.builder.launch_policy"), "{e}");
    let e = set_paths_in_file(
        &file,
        &[("persona.builder.launch_policy", "{\"A\":0}")],
        crate::writers::Writer::Program,
    )
    .unwrap_err();
    assert!(e.contains("persona.builder.launch_policy"), "{e}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), PROFILED);
    set_paths_in_file(
        &file,
        &[("persona.builder.launch_policy", "{\"A\":2,\"B\":1}")],
        crate::writers::Writer::Program,
    )
    .unwrap();
    let doc = load(&file).unwrap();
    assert_eq!(doc.persona["builder"].launch_policy["A"], 2);
}

#[test_id(tlp0005)]
#[test]
fn a_policy_picks_the_same_profile_for_a_bead_never_a_weightless_one_and_follows_the_weights() {
    use crate::launch::{pick, policy_of};
    let doc = validate(&format!("{PROFILED}launch_policy = {{ A = 2, B = 1 }}\n")).unwrap();
    let policy = policy_of(&doc, "builder").unwrap().unwrap();
    let ids: Vec<String> = (0..300).map(|i| format!("sp-b{i:03}")).collect();
    let picked: Vec<&str> = ids
        .iter()
        .map(|i| pick(i, &policy.weights).unwrap())
        .collect();
    assert_eq!(
        picked,
        ids.iter()
            .map(|i| pick(i, &policy.weights).unwrap())
            .collect::<Vec<_>>()
    );
    let a = picked.iter().filter(|p| **p == "A").count();
    assert!((160..240).contains(&a), "A got {a} of 300 under 2:1");
    let only_b = [("A".to_string(), 0u32), ("B".to_string(), 3)]
        .into_iter()
        .collect();
    assert!(ids.iter().all(|i| pick(i, &only_b) == Some("B")));
    let assigned = policy.assign("sp-b000");
    assert_eq!(assigned.profile, picked[0]);
    assert_eq!(assigned.policy_version, policy.version);
    let changed = policy_of(
        &validate(&format!("{PROFILED}launch_policy = {{ A = 1, B = 1 }}\n")).unwrap(),
        "builder",
    )
    .unwrap()
    .unwrap();
    assert_ne!(
        changed.version, policy.version,
        "the version is the policy's content"
    );
}

#[test_id(tl7u5ag)]
#[test]
fn a_tool_on_a_sign_ins_list_with_no_usage_command_is_refused_by_the_strict_load() {
    let d = testkit::TempDir::new("spira-config-usage-listed");
    let head = "[spira]\nid_prefix = \"sp\"\n[persona.builder]\nmodel = \"m\"\nsign_ins = [\"claude:/a\", \"stand:stand-home\"]\n[tool.stand]\ncommand = [\"stand\", \"acp\"]\n";
    let e = strict_file(d.path(), "a.toml", head).unwrap_err();
    assert!(
        e.contains("tool.stand.usage_command") && e.contains("persona.builder"),
        "{e}"
    );
    let fixed = format!("{head}usage_command = [\"stand\", \"usage\", \"--json\"]\n");
    strict_file(d.path(), "b.toml", &fixed).unwrap();
}
