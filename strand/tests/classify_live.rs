// covers: strand/src/check.rs
//! When a live classification counts unrostered beads as looked for. Its own target: it edits the
//! process environment.
#[macro_use]
extern crate spira_test_id;

use strand::check::Classified;
use strand::config::Config;

/// `classify_live` over a scripted lifecycle door whose `list --live` answers `live`, narrowed
/// to `labels` when given.
fn classified_with_lifecycle(live: &str, labels: Option<&str>) -> Classified {
    let t = testkit::TempDir::new("strand-classify-live");
    let (lc, systemctl, runes) = (t.join("spira-lc"), t.join("systemctl"), t.join("runes"));
    testkit::write_exe(
        &lc,
        &format!("#!/bin/sh\ncase \"$*\" in\n'list --live') {live};;\n*) echo '[]';;\nesac\n"),
    );
    testkit::write_exe(&systemctl, "#!/bin/sh\n");
    std::fs::create_dir(&runes).unwrap();
    std::fs::write(runes.join("builder.rune"), "RUNE_LABELS=\"spira,plan\"\n").unwrap();
    std::fs::write(
        t.join("sentinel.log"),
        "t: state: open=1\nCHECK7 builder: not evaluated (pass budget exhausted)\n",
    )
    .unwrap();
    let toml = spira_config::process::fixture_toml(
        t.path(),
        &[("SPIRA_RUNES_DIR", &runes.display().to_string())],
    );
    let _env = testkit::env(&[
        ("SPIRA_TOML", toml.to_str()),
        ("SPIRA_RUNES_DIR", None),
        ("SPIRA_LC_BIN", lc.to_str()),
        ("SPIRA_LC_SOCKET", None),
    ]);
    let cfg = Config {
        run: Some(t.path().to_path_buf()),
        home: Some(t.path().to_path_buf()),
        systemctl: systemctl.display().to_string(),
        labels: labels.map(str::to_string),
        ..Config::test_fixture()
    };
    let ready_of = |part: &str, _: &[String]| {
        Ok((part == "spira,plan")
            .then(|| "sp-x1".to_string())
            .into_iter()
            .collect())
    };
    strand::check::classify_live(&cfg, &ready_of).unwrap()
}

#[test_id(tu7pw45)]
#[test]
fn unrostered_beads_count_as_looked_for_only_when_the_lifecycle_rows_were_read() {
    assert!(
        classified_with_lifecycle("echo '[]'", None).unrostered_judged,
        "positive control"
    );
    assert!(!classified_with_lifecycle("echo refused >&2; exit 1", None).unrostered_judged);
}

#[test_id(tfw7ek8)]
#[test]
fn a_run_narrowed_to_one_partition_did_not_look_for_unrostered_beads() {
    let narrowed = classified_with_lifecycle("echo '[]'", Some("spira,plan"));
    assert_eq!(
        narrowed.watching,
        ["spira,plan"],
        "positive control: the narrowed partition was classified"
    );
    assert!(!narrowed.unrostered_judged);
}

#[test_id(t3edvqo)]
#[test]
fn a_pass_budget_line_left_in_the_retired_log_does_not_hide_starved_work() {
    let c = classified_with_lifecycle("echo '[]'", None);
    let kinds: Vec<&str> = c.rows.iter().map(|r| r.row.kind.as_str()).collect();
    assert!(
        !kinds.contains(&"pass-truncated"),
        "the retired log was read: {kinds:?}"
    );
    assert!(
        c.rows
            .iter()
            .any(|r| r.row.kind == "starved" && r.row.detail.contains("sp-x1")),
        "positive control: the partition was judged: {kinds:?}"
    );
}
