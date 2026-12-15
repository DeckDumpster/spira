use work::reads::submit_gate;

const ABSENT: &str = "1111111111111111111111111111111111111111";

fn world(manifest: &str) -> (testkit::TempDir, std::path::PathBuf, String) {
    let dir = testkit::TempDir::new("reads-gate");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    testkit::git(&repo, &["init", "-q", "-b", "work"]);
    testkit::git(&repo, &["commit", "-q", "--allow-empty", "-m", "base"]);
    testkit::git(&repo, &["branch", "local/main"]);
    let release = dir.path().join("releases").join("pub");
    std::fs::create_dir_all(&release).unwrap();
    std::fs::write(release.join("MANIFEST"), manifest).unwrap();
    let release = release.to_string_lossy().into_owned();
    (dir, repo, release)
}

fn gate(repo: &std::path::Path, release: &str, ships: bool) -> Result<(), String> {
    submit_gate(repo, "local/main", Some(release), "spira", ships)
}

#[test_id(tjrw9r2)]
#[test]
fn a_submit_passes_a_release_the_home_repository_never_held_when_it_ships_no_release() {
    for manifest in [
        format!("repo spira\ncommit {ABSENT}\n"),
        format!("commit {ABSENT}\n"),
    ] {
        let (_dir, repo, release) = world(&manifest);
        assert_eq!(gate(&repo, &release, false), Ok(()), "{manifest}");
    }
}

/// Guards `release_commit`, not the setting: a release whose commit git does not find in the
/// repository is refused as not named for a commit of this repository.
#[test_id(tjrw9r3)]
#[test]
fn a_submit_is_refused_a_release_the_home_repository_never_held_when_it_ships_the_release() {
    let (_dir, repo, release) = world(&format!("repo spira\ncommit {ABSENT}\n"));
    let err = gate(&repo, &release, true).expect_err("refused");
    assert!(
        err.contains("not named for a commit of this repository"),
        "{err}"
    );
}
