use crate::process::{
    fixture_toml, fixture_toml_without, home_repo_ships_release, with_fresh,
    HOME_REPO_SHIPS_RELEASE_KEY as KEY,
};

fn answer(toml: &std::path::Path) -> Result<bool, String> {
    let _env = testkit::env(&[("SPIRA_TOML", toml.to_str())]);
    with_fresh(home_repo_ships_release).and_then(|r| r)
}

#[test_id(tjrw9r1)]
#[test]
fn the_home_repository_ships_the_runtime_only_when_the_key_says_so_and_a_missing_key_is_refused_by_name(
) {
    let dir = testkit::TempDir::new("ships-release");
    let no = fixture_toml(dir.path(), &[(KEY, "false")]);
    assert_eq!(answer(&no), Ok(false));
    let yes = fixture_toml(dir.path(), &[(KEY, "true")]);
    assert_eq!(answer(&yes), Ok(true));
    let missing = fixture_toml_without(dir.path(), &[], KEY);
    let err = answer(&missing).expect_err("an absent key refuses");
    assert!(err.contains(KEY), "{err}");
}
