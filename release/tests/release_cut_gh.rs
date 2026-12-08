//! `spira/release.sh cut`, run for real under `bash` against a stub `gh` and a real git fixture.
//! Exception to `law-a-unit-test-calls-no-binary`: the defect is in what the script prints from
//! gh's failure, and only running the script shows it.

#[macro_use]
extern crate spira_test_id;

use std::path::PathBuf;
use std::process::{Command, Output};

const NAME: &str = "home-repo";

fn fixture(dir: &testkit::TempDir) -> PathBuf {
    let repo = dir.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| {
        let st = Command::new("git")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(&repo)
            .status()
            .unwrap();
        assert!(st.success(), "git {args:?}");
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["commit", "-q", "--allow-empty", "-m", "first"]);
    git(&["tag", "spira-0.1.1"]);
    git(&["commit", "-q", "--allow-empty", "-m", "second"]);
    repo
}

fn bin_dir(dir: &testkit::TempDir) -> PathBuf {
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let real = testkit::bin_exe("spira-config").display().to_string();
    let body = format!("#!/bin/sh\ncase \"$*\" in\n  'repo home-repo') printf '{NAME}' ;;\n  repo\\ name-at*) printf '{NAME}' ;;\n  repo\\ landref*) printf main ;;\n  *) exec {real} \"$@\" ;;\nesac\n");
    testkit::write_exe(bin.join("spira-config"), &body);
    bin
}

fn cut(dir: &testkit::TempDir, gh_body: &str, gh_timeout: Option<&str>) -> Output {
    let repo = fixture(dir);
    let bin = bin_dir(dir);
    let gh = dir.join("gh");
    testkit::write_exe(&gh, gh_body);
    let script = testkit::manifest_dir()
        .parent()
        .unwrap()
        .join("spira/release.sh");
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let mut c = Command::new("bash");
    c.arg(script)
        .arg("cut")
        .arg(&repo)
        .env("PATH", path)
        .env("SPIRA_GH", &gh)
        .env(
            "SPIRA_TOML",
            spira_config::process::fixture_toml(
                dir.path(),
                &[
                    ("SPIRA_GH", gh.to_str().unwrap()),
                    ("SPIRA_RUN", dir.join("run").to_str().unwrap()),
                ],
            ),
        )
        .env(
            "SPIRA_HOME",
            spira_config::resolve::locate_home_for_process().unwrap(),
        )
        .current_dir(&repo);
    match gh_timeout {
        Some(t) => c.env("GH_TIMEOUT", t),
        None => c.env_remove("GH_TIMEOUT"),
    };
    c.output().unwrap()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[test_id(tyabe0x)]
#[test]
fn a_refused_cut_prints_ghs_own_stderr() {
    let dir = testkit::TempDir::new("cut-gh-err");
    let o = cut(
        &dir,
        "#!/bin/sh\necho 'stub: HTTP 502 Bad Gateway' >&2\nexit 1\n",
        None,
    );
    let e = stderr(&o);
    assert_eq!(o.status.code(), Some(1), "{e}");
    assert!(e.contains("release: cannot list the forge releases"), "{e}");
    assert!(e.contains("stub: HTTP 502 Bad Gateway"), "{e}");
}

#[test_id(t406qc9)]
#[test]
fn a_cut_whose_gh_call_times_out_says_so() {
    let dir = testkit::TempDir::new("cut-gh-timeout");
    let gh = "#!/bin/sh\ncase \"$1\" in\n  release) exit 0 ;;\n  run) sleep 3 ;;\nesac\n";
    let o = cut(&dir, gh, Some("1"));
    let e = stderr(&o);
    assert_eq!(o.status.code(), Some(1), "{e}");
    assert!(
        e.contains("release: cannot list the acceptance runs"),
        "{e}"
    );
    assert!(e.contains("release: gh gave no answer within 1 s"), "{e}");
}

#[test_id(tt5dvw1)]
#[test]
fn a_cut_whose_gh_calls_succeed_tags_the_next_number() {
    let dir = testkit::TempDir::new("cut-gh-ok");
    let gh = "#!/bin/sh\ncase \"$1\" in\n  release) echo spira-0.1.1 ;;\n  run) echo spira-0.1.1 ;;\nesac\n";
    let o = cut(&dir, gh, None);
    let e = stderr(&o);
    assert_eq!(o.status.code(), Some(0), "{e}");
    assert!(
        String::from_utf8_lossy(&o.stdout).contains("spira-0.1.2"),
        "{e}{:?}",
        o.stdout
    );
}
