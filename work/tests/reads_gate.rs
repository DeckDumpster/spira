//! `work submit`'s reads gate (`work::reads::reads_gate`) with the registry, landing ref,
//! release and the home repository's setting all read from the environment.

#[macro_use]
extern crate spira_test_id;

use spira_config::process::{
    fixture_repo_map, fixture_toml, spira_home, with_fresh, HOME_REPO_SHIPS_RELEASE_KEY as KEY,
};

const ABSENT: &str = "1111111111111111111111111111111111111111";

/// The gate as `work submit` runs it, from the Home repository's checkout, with the setting
/// declared `ships` and a release in force whose commit the repository never held.
fn submit_from_home(ships: bool) -> Result<(), String> {
    let dir = testkit::TempDir::new("reads-gate-env");
    let repo = dir.path().join("spira");
    std::fs::create_dir_all(&repo).unwrap();
    testkit::git(&repo, &["init", "-q", "-b", "work"]);
    testkit::git(&repo, &["commit", "-q", "--allow-empty", "-m", "base"]);
    testkit::git(&repo, &["branch", "local/main"]);
    let release = dir.path().join("releases").join("pub");
    std::fs::create_dir_all(&release).unwrap();
    std::fs::write(
        release.join("MANIFEST"),
        format!("repo spira\ncommit {ABSENT}\n"),
    )
    .unwrap();
    let map = fixture_repo_map(dir.path(), &["spira"]);
    let toml = fixture_toml(
        dir.path(),
        &[
            (KEY, if ships { "true" } else { "false" }),
            ("SPIRA_REPO_MAP", map.to_str().unwrap()),
            ("SPIRA_HOME_REPO", "spira"),
        ],
    );
    let home = spira_home();
    let _env = testkit::env(&[
        ("SPIRA_HOME", home.to_str()),
        ("SPIRA_TOML", toml.to_str()),
        ("SPIRA_REPO_MAP", None),
        ("SPIRA_HOME_REPO", None),
        ("SPIRA_RELEASE", release.to_str()),
    ]);
    with_fresh(|| work::reads::reads_gate(&repo, &std::env::vars().collect())).and_then(|r| r)
}

#[test_id(tjrwq05)]
#[test]
fn a_submit_from_the_home_repository_passes_a_release_it_never_held_when_the_setting_is_false() {
    assert_eq!(submit_from_home(false), Ok(()));
}

#[test_id(tjrwq06)]
#[test]
fn a_submit_from_the_home_repository_is_refused_a_release_it_never_held_when_the_setting_is_true() {
    let err = submit_from_home(true).expect_err("refused");
    assert!(
        err.contains("not named for a commit of this repository"),
        "{err}"
    );
}
