//! A missing commit and a missing declaration differ only against a real repository: `testenv lint`
//! records a pass for the second alone.

#[macro_use]
extern crate spira_test_id;
use std::fs;
use std::process::Command;
use testenv::foreign;

#[test_id(teunofg)]
#[test]
fn lint_records_a_pass_only_for_a_commit_it_can_read() {
    let tmp = testkit::TempDir::new("lint-unreadable");
    let dir = tmp.path().to_path_buf();
    let home = spira_config::process::fixture_registry_home(&dir);
    let run = dir.join("run");
    let harness = dir.join("harness");
    fs::create_dir_all(harness.join("spira/testenv")).unwrap();
    fs::write(harness.join("spira/testenv/Containerfile"), "").unwrap();
    let toml = spira_config::process::fixture_toml(
        &dir,
        &[
            ("SPIRA_RUN", run.to_str().unwrap()),
            ("SPIRA_TESTENV_LOAD_WAIT", "0"),
        ],
    );
    let repo = dir.join("repo");
    let plain = dir.join("plain");
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(&plain).unwrap();
    testkit::git(&repo, &["init", "-q", "-b", "main"]);
    testkit::git(&repo, &["commit", "-q", "--allow-empty", "-m", "empty"]);
    let head = testkit::git(&repo, &["rev-parse", "HEAD"])
        .trim()
        .to_string();
    let testenv_bin = |args: &[&str]| {
        let out = Command::new(testkit::bin_exe("testenv"))
            .args(args)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("GIT_CEILING_DIRECTORIES", &dir)
            .env("GIT_DIR", repo.join(".git"))
            .env("SPIRA_HOME", &home)
            .env("SPIRA_TOML", &toml)
            .env("SPIRA_TESTENV_HARNESS", &harness)
            .output()
            .expect("testenv starts");
        (
            out.status.code(),
            format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ),
        )
    };
    let lint = |args: &[&str]| testenv_bin(&[&["lint"], args].concat());
    let receipt = |tip: &str| fs::read_to_string(run.join("lint-pass").join(tip)).ok();
    let missing = "1".repeat(40);
    for (tip, at) in [(&missing, &repo), (&head, &plain)] {
        let at = at.to_str().unwrap();
        let (rc, text) = lint(&[tip, at]);
        assert_eq!(rc, Some(2), "{text}");
        assert!(
            text.contains(tip.as_str()) && text.contains(at) && text.contains("fatal:"),
            "{text}"
        );
        assert_eq!(receipt(tip), None);
        let (rc, text) = lint(&["--verify", tip]);
        assert_eq!(rc, Some(1), "{text}");
    }
    let (rc, text) = lint(&[&head, repo.to_str().unwrap()]);
    assert_eq!(rc, Some(0), "{text}");
    assert!(text.contains("declares no lint tier"), "{text}");
    assert_eq!(receipt(&head).as_deref(), Some("none\n"));

    assert!(matches!(testenv::shots::decl_at(&repo, &head), Ok(None)));
    fs::create_dir_all(repo.join(".spira")).unwrap();
    fs::write(repo.join(foreign::DECL), "image = \"i\"\n").unwrap();
    testkit::git(&repo, &["add", foreign::DECL]);
    testkit::git(&repo, &["commit", "-q", "-m", "declare"]);
    let declaring = testkit::git(&repo, &["rev-parse", "HEAD"])
        .trim()
        .to_string();
    let blob = testkit::git(&repo, &["rev-parse", &format!("HEAD:{}", foreign::DECL)]);
    fs::remove_file(repo.join(".git/objects").join(&blob[..2]).join(&blob[2..])).unwrap();
    let (rc, text) = lint(&[&declaring, repo.to_str().unwrap()]);
    assert_eq!(rc, Some(2), "{text}");
    assert_eq!(receipt(&declaring), None);
    let (rc, text) = testenv_bin(&["--suites", "gate", &declaring, repo.to_str().unwrap()]);
    assert_eq!(rc, Some(2), "{text}");
    assert!(
        text.contains("reason=declaration") && text.contains("Git could not read"),
        "{text}"
    );

    let resolve = |_: &str| Some((repo.clone(), "main".to_string()));
    for tip in [&missing, &declaring] {
        let args = [tip.clone(), "r".to_string()];
        assert_eq!(testenv::owed::main(&args, &resolve), 2, "owed {tip}");
        let args = ["--batch", "r", "main", tip].map(String::from);
        let rc = testenv::shots::main(&args, &run, &resolve, None, None);
        assert_eq!(rc, 2, "shots {tip}");
        assert!(testenv::shots::decl_at(&repo, tip).is_err(), "{tip}");
    }
}
