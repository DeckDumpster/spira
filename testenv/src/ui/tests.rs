use super::*;

fn dir(n: &str) -> testkit::TempDir {
    testkit::TempDir::new(&format!("ui-{n}"))
}

fn ui(argv: &[&str], image: Option<&str>) -> Ui {
    Ui {
        argv: argv.iter().map(|s| s.to_string()).collect(),
        image: image.map(String::from),
        dir: None,
        timeout: None,
    }
}

#[test_id(ttolyhs)]
#[test]
fn the_playwright_dir_is_the_first_that_holds_a_config() {
    let t = dir("find");
    assert_eq!(playwright_dir(t.path(), None), None);
    std::fs::create_dir_all(t.path().join("tests/visual")).unwrap();
    std::fs::write(t.path().join("tests/visual/playwright.config.ts"), "").unwrap();
    std::fs::write(t.path().join("playwright.config.ts"), "").unwrap();
    assert_eq!(
        playwright_dir(t.path(), None).as_deref(),
        Some("tests/visual")
    );
    assert_eq!(playwright_dir(t.path(), Some(".")).as_deref(), Some("."));
    assert_eq!(playwright_dir(t.path(), Some("nowhere")), None);
}

#[test_id(tsdvt8d)]
#[test]
fn the_version_comes_from_the_lock_before_the_range() {
    let t = dir("ver");
    std::fs::write(
        t.path().join("package.json"),
        r#"{"devDependencies":{"@playwright/test":"^1.56.0"}}"#,
    )
    .unwrap();
    assert_eq!(playwright_version(t.path()).as_deref(), Some("1.56.0"));
    std::fs::write(
        t.path().join("package-lock.json"),
        r#"{"packages":{"node_modules/@playwright/test":{"version":"1.57.2"}}}"#,
    )
    .unwrap();
    assert_eq!(playwright_version(t.path()).as_deref(), Some("1.57.2"));
    std::fs::write(t.path().join("package-lock.json"), "{}").unwrap();
    std::fs::write(
        t.path().join("package.json"),
        r#"{"devDependencies":{"@playwright/test":"latest"}}"#,
    )
    .unwrap();
    assert_eq!(playwright_version(t.path()), None);
}

#[test_id(td40vi9)]
#[test]
fn the_image_is_pinned_to_the_version_unless_declared() {
    assert_eq!(
        image_for(None, Some("1.57.2")).unwrap(),
        "mcr.microsoft.com/playwright:v1.57.2-noble"
    );
    assert_eq!(
        image_for(Some(&ui(&[], Some("x:1"))), Some("1.57.2")).unwrap(),
        "x:1"
    );
    assert!(image_for(None, None).is_err());
}

#[test_id(ta81yrd)]
#[test]
fn a_declared_argv_replaces_the_default() {
    let gone = dir("argv").join("nonexistent");
    let a = argv_for(None, &gone, "tests/visual");
    assert!(
        a[2].starts_with("cd tests/visual && npm ci") && a[2].contains("$UI_SPECS"),
        "{a:?}"
    );
    assert_eq!(
        argv_for(Some(&ui(&["serve"], None)), &gone, "d"),
        vec!["serve".to_string()]
    );
}

#[test_id(t080iz5)]
#[test]
fn a_dir_holding_run_sh_runs_it_not_a_bare_playwright() {
    let d = testkit::TempDir::new("ui-run-sh");
    std::fs::create_dir_all(d.join("tests/ui")).unwrap();
    std::fs::write(d.join("tests/ui/run.sh"), "#!/bin/sh\n").unwrap();
    let a = argv_for(None, &d, "tests/ui");
    assert_eq!(a[2], "cd tests/ui && bash run.sh $UI_SPECS", "{a:?}");
    assert!(argv_for(None, &d, "tests/visual")[2].contains("npx playwright test"));
}

#[test_id(t9zhre9)]
#[test]
fn a_spec_that_could_be_a_flag_or_a_command_is_refused() {
    for bad in ["--update-snapshots", "a; rm -rf /", "$(x)", ""] {
        assert!(!plausible_spec(bad), "{bad}");
    }
    assert!(plausible_spec("collection-window.spec.ts"));
}
