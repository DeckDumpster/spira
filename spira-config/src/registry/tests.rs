#[test_id(tswr4nd)]
#[test]
fn a_home_missing_either_directory_is_refused_by_path() {
    let dir = testkit::TempDir::new("spira-config-registry-home");
    let conf_d = dir.join("conf.d");
    std::fs::create_dir_all(&conf_d).unwrap();
    assert_eq!(
        Registry::load(dir.path()).unwrap_err(),
        format!(
            "no config registry at {}",
            dir.join("conf.toml.d").display()
        )
    );
    std::fs::remove_dir(&conf_d).unwrap();
    std::fs::create_dir_all(dir.join("conf.toml.d")).unwrap();
    assert_eq!(
        Registry::load(dir.path()).unwrap_err(),
        format!("no config registry at {}", conf_d.display())
    );
}

#[test_id(t1qamcv)]
#[test]
fn an_unknown_type_is_refused() {
    let dir = testkit::TempDir::new("spira-config-registry-type");
    std::fs::write(
        dir.join("SPIRA_X"),
        "TYPE=float\nDEFAULT<<'SPIRA_CONF_DEFAULT_EOF'\nSPIRA_CONF_DEFAULT_EOF\n",
    )
    .unwrap();
    assert!(load(dir.path()).unwrap_err().contains("TYPE=\"float\""));
}

use super::*;
use std::collections::BTreeMap;

#[test_id(tij4a4h)]
#[test]
fn declares_key_sees_a_source_in_either_directory_and_not_an_absent_one() {
    let dir = testkit::TempDir::new("declares-key");
    for d in SOURCE_DIRS {
        std::fs::create_dir_all(dir.path().join(d)).unwrap();
    }
    std::fs::write(dir.path().join("conf.d/SPIRA_A"), "").unwrap();
    std::fs::write(dir.path().join("conf.toml.d/SPIRA_B"), "").unwrap();
    assert!(declares_key(dir.path(), "SPIRA_A") && declares_key(dir.path(), "SPIRA_B"));
    assert!(!declares_key(dir.path(), "SPIRA_C"));
}

fn key(name: &str, body: &str) -> RegistryKey {
    RegistryKey {
        name: name.to_string(),
        ty: "string".into(),
        group: "test".into(),
        doc: String::new(),
        required: false,
        default_body: body.to_string(),
        field: field_of(name),
        toml_only: false,
        max: None,
        schema_doc: None,
    }
}

/// sp-1cdgq round 3: a missing directory is now a NAMED error, not a silent empty
/// registry — this is the test that used to assert the opposite. Two base reds
/// (sp-8qm8g, sp-1cdgq) came from a test fixture's `--home` lacking `conf.d`, and
/// `resolve()` quietly proceeding on the ~29 hand-written keys alone masked both until
/// something that specifically needed a registry-resolved key went looking.
#[test_id(th52tfh)]
#[test]
fn missing_directory_is_a_named_error_not_an_empty_registry() {
    let dir = testkit::TempDir::new("spira-config-registry-missing");
    let missing = dir.join("does-not-exist");
    let err = load(&missing).unwrap_err();
    assert_eq!(err, format!("no config registry at {}", missing.display()));
}

/// An EXISTING but empty directory is still not an error — a release that genuinely
/// ships zero registry files (or a fixture that only cares about the hand-written keys)
/// keeps working. Only "cannot even read this path" is refused.
#[test_id(tojqbxy)]
#[test]
fn existing_empty_directory_is_still_an_empty_registry() {
    let dir = testkit::TempDir::new("spira-config-registry-empty");
    let empty = dir.join("conf.d");
    std::fs::create_dir_all(&empty).unwrap();
    assert_eq!(load(&empty).unwrap(), BTreeMap::new());
}

#[test_id(tngeplq)]
#[test]
fn parses_type_group_doc_and_default_body() {
    let dir = testkit::TempDir::new("spira-config-registry-parse");
    std::fs::write(
            dir.join("SPIRA_EXAMPLE"),
            "TYPE=u32\nGROUP=test\nDOC=an example\nDEFAULT<<'SPIRA_CONF_DEFAULT_EOF'\n    : \"${SPIRA_EXAMPLE:=7}\"\nSPIRA_CONF_DEFAULT_EOF\n",
        )
        .unwrap();
    let reg = load(dir.path()).unwrap();
    let k = &reg["SPIRA_EXAMPLE"];
    assert_eq!(k.ty, "u32");
    assert_eq!(k.group, "test");
    assert_eq!(k.doc, "an example");
    assert_eq!(k.default_expr(), Some("7"));
}

#[test_id(tb0kewl)]
#[test]
fn a_mac_takes_the_keys_mac_default_and_every_other_machine_the_shared_one() {
    let block = |head: &str, expr: &str| {
        format!("{head}<<'SPIRA_CONF_DEFAULT_EOF'\n    : \"${{SPIRA_A:={expr}}}\"\nSPIRA_CONF_DEFAULT_EOF\n")
    };
    let shared = format!("TYPE=string\n{}", block("DEFAULT", "shared"));
    let both = format!("{shared}{}", block("DEFAULT_MACOS", ""));
    let expr = |text: &str, macos| {
        let key = parse_for("SPIRA_A", text, macos).unwrap();
        key.default_expr().map(str::to_string)
    };
    assert_eq!(expr(&both, false).as_deref(), Some("shared"));
    assert_eq!(expr(&both, true).as_deref(), Some(""));
    assert_eq!(expr(&shared, true).as_deref(), Some("shared"));
    let open = both.trim_end().trim_end_matches("SPIRA_CONF_DEFAULT_EOF");
    assert!(parse_for("SPIRA_A", open, false).is_err());
}

#[test_id(ts22a6q)]
#[test]
fn a_lowercase_or_dotfile_name_is_skipped() {
    let dir = testkit::TempDir::new("spira-config-registry-skip");
    std::fs::write(dir.join(".gitkeep"), "").unwrap();
    std::fs::write(dir.join("readme.md"), "").unwrap();
    let reg = load(dir.path()).unwrap();
    assert!(reg.is_empty());
}

#[test_id(t2tl61h)]
#[test]
fn unterminated_heredoc_is_refused() {
    let dir = testkit::TempDir::new("spira-config-registry-unterminated");
    std::fs::write(
        dir.join("SPIRA_BAD"),
        "DEFAULT<<'SPIRA_CONF_DEFAULT_EOF'\nno close\n",
    )
    .unwrap();
    assert!(load(dir.path()).is_err());
}

#[test_id(ttcdqgb)]
#[test]
fn procedural_and_no_default_stubs_have_no_expr() {
    let k1 = key("SPIRA_X", "    # PROCEDURAL — ...\n");
    let k2 = key("SPIRA_Y", "    # NO DEFAULT.\n");
    assert_eq!(k1.default_expr(), None);
    assert_eq!(k2.default_expr(), None);
}

#[test_id(tq007we)]
#[test]
fn default_expr_is_brace_balanced_for_a_nested_substitution() {
    let k = key(
        "SPIRA_OVERRIDES",
        "    : \"${SPIRA_OVERRIDES:=${XDG_CONFIG_HOME:-$HOME/.config}/spira/overrides}\"\n",
    );
    assert_eq!(
        k.default_expr(),
        Some("${XDG_CONFIG_HOME:-$HOME/.config}/spira/overrides")
    );
}

#[test_id(tslb67e)]
#[test]
fn topo_order_runs_a_dependency_after_what_it_names() {
    let mut reg = BTreeMap::new();
    reg.insert(
        "SPIRA_B".to_string(),
        key("SPIRA_B", "    : \"${SPIRA_B:=$SPIRA_A/x}\"\n"),
    );
    reg.insert(
        "SPIRA_A".to_string(),
        key("SPIRA_A", "    : \"${SPIRA_A:=1}\"\n"),
    );
    let order = topo_order(&reg).unwrap();
    let pos_a = order.iter().position(|k| k == "SPIRA_A").unwrap();
    let pos_b = order.iter().position(|k| k == "SPIRA_B").unwrap();
    assert!(pos_a < pos_b, "{order:?}");
}

#[test_id(tqg460i)]
#[test]
fn topo_order_refuses_a_cycle() {
    let mut reg = BTreeMap::new();
    reg.insert(
        "SPIRA_A".to_string(),
        key("SPIRA_A", "    : \"${SPIRA_A:=$SPIRA_B}\"\n"),
    );
    reg.insert(
        "SPIRA_B".to_string(),
        key("SPIRA_B", "    : \"${SPIRA_B:=$SPIRA_A}\"\n"),
    );
    assert!(topo_order(&reg).is_err());
}

#[test_id(th6ateu)]
#[test]
fn stub_keys_are_excluded_from_topo_order() {
    let mut reg = BTreeMap::new();
    reg.insert(
        "SPIRA_A".to_string(),
        key("SPIRA_A", "    : \"${SPIRA_A:=1}\"\n"),
    );
    reg.insert(
        "SPIRA_STUB".to_string(),
        key("SPIRA_STUB", "    # NO DEFAULT.\n"),
    );
    let order = topo_order(&reg).unwrap();
    assert_eq!(order, vec!["SPIRA_A".to_string()]);
}

#[test_id(ts465i4)]
#[test]
fn an_index_copied_with_its_tree_is_stale_until_removed() {
    let src = testkit::TempDir::new("registry-index-src");
    std::fs::create_dir_all(src.join("conf.d")).unwrap();
    std::fs::create_dir_all(src.join("conf.toml.d")).unwrap();
    std::fs::write(src.join("conf.d/SPIRA_A"), "TYPE=string\nDEFAULT<<'SPIRA_CONF_DEFAULT_EOF'\n    : \"${SPIRA_A:=a}\"\nSPIRA_CONF_DEFAULT_EOF\n").unwrap();
    write_index(src.path()).unwrap();
    let want = Registry::load(src.path()).unwrap();

    let copy = testkit::TempDir::new("registry-index-copy");
    for rel in ["conf.d", "conf.toml.d"] {
        std::fs::create_dir_all(copy.join(rel)).unwrap();
    }
    for rel in ["conf.d/SPIRA_A", INDEX_FILE] {
        std::fs::copy(src.join(rel), copy.join(rel)).unwrap();
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
        std::fs::File::options()
            .write(true)
            .open(copy.join(rel))
            .unwrap()
            .set_modified(later)
            .unwrap();
    }
    assert!(Registry::load(copy.path()).unwrap_err().contains("stale"));
    std::fs::remove_file(copy.join(INDEX_FILE)).unwrap();
    assert_eq!(Registry::load(copy.path()).unwrap(), want);
}

#[test_id(tlcnb8p)]
#[test]
fn a_first_load_waits_out_a_neighbours_swap_of_the_home() {
    let dir = testkit::TempDir::new("registry-first-load-lock");
    let missing = dir.path().join("no-such-home").display().to_string();
    let (held_tx, held_rx) = std::sync::mpsc::channel();
    let (b_done_tx, b_done_rx) = std::sync::mpsc::channel::<()>();
    let a = std::thread::spawn(move || {
        let _g = testkit::env(&[("SPIRA_HOME", Some(missing.as_str()))]);
        held_tx.send(()).unwrap();
        // An unlocked B ends while A holds; a locked B waits, so this times out.
        let _ = b_done_rx.recv_timeout(std::time::Duration::from_millis(300));
    });
    held_rx.recv().unwrap();
    // A fresh cell: B is the first loader whatever ran before it.
    let cell: &'static OnceLock<(PathBuf, Registry)> = Box::leak(Box::default());
    let b = std::thread::spawn(move || {
        let _done = b_done_tx;
        load_first(cell)
    });
    a.join().unwrap();
    let registry = b
        .join()
        .unwrap()
        .expect("load_first waited for the swap to end and read the real home");
    assert!(registry.get("SPIRA_RUN").is_some());
}

#[test_id(tamnp1o)]
#[test]
fn a_first_load_waiting_on_the_environment_lock_holds_no_other_config_lock() {
    const CHILD: &str = "REGISTRY_LOCK_ORDER_CHILD";
    if std::env::var_os(CHILD).is_none() {
        // Only a process that has loaded no registry takes the first-load path.
        let this_test = std::thread::current().name().unwrap().to_string();
        let _env = testkit::env_read();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .arg(&this_test)
            .arg("--exact")
            .env(CHILD, "1")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && text.contains("1 passed"), "{text}");
        return;
    }
    let dir = testkit::TempDir::new("registry-lock-order");
    let path = dir.path().join("spira.toml");
    std::fs::write(&path, "[spira]\n").unwrap();
    let (b_done_tx, b_done_rx) = std::sync::mpsc::channel::<()>();
    let held = testkit::env(&[]);
    let b = std::thread::spawn(move || {
        let _done = b_done_tx;
        let _ = crate::load(&path);
    });
    // B cannot end while the lock is held; the timeout is the time it has to reach it.
    let _ = b_done_rx.recv_timeout(std::time::Duration::from_millis(300));
    let free = crate::LAST_VALIDATED.try_lock().is_ok();
    drop(held);
    b.join().unwrap();
    assert!(
        free,
        "load_layered waits on the environment lock while holding LAST_VALIDATED"
    );
}
