#[macro_use]
extern crate spira_test_id;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use steward::look::{look, CAPTURE_FAILED};
use steward::rule::REFUSED;
use steward::BRIEF_PATH;
use testenv::runtime::ContainerRuntime;
use testenv::runtime::{ExecOutcome, ExecRequest, RunRequest};

const BRIEF: &str = "# Product\n\n## Purpose\nA deck tool.\n\n## Surfaces\n- deck builder: shown at `/builder`\n- cube: shown at `/cube/1`\n- landing: served by `web/landing.html`\n\n## Conventions\nnone\n\n## How to run it\n`make run`\n\n## Rulings\nnone\n\n## Known departures\nnone\n";
const DECL: &str = "image = \"app:1\"\n\n[shots]\nargv = [\"serve\"]\nimage = \"shots:1\"\nwidths = [320, 1024]\n\n[tier.unit]\nargv = [\"true\"]\n";

#[derive(Default)]
struct Stub {
    rc: i32,
    startup_output: String,
    trees: Mutex<Vec<PathBuf>>,
    marker_seen: Mutex<Vec<String>>,
}

impl ContainerRuntime for Stub {
    fn run_once(&self, req: &RunRequest) -> ExecOutcome {
        self.trees.lock().unwrap().push(req.mount.clone());
        self.marker_seen
            .lock()
            .unwrap()
            .push(std::fs::read_to_string(req.mount.join("marker")).unwrap_or_default());
        std::fs::write(&req.output, &self.startup_output).unwrap();
        if self.rc == 0 {
            let env = |k: &str| {
                req.env
                    .iter()
                    .find(|(n, _)| n == k)
                    .map(|(_, v)| v.clone())
                    .unwrap()
            };
            for pair in env("SHOTS_PAGES").split(' ') {
                for w in env("SHOTS_WIDTHS").split(',') {
                    std::fs::write(
                        req.mounts[0]
                            .0
                            .join(format!("{}-{w}.png", pair.split('=').next().unwrap())),
                        b"png",
                    )
                    .unwrap();
                }
            }
        }
        ExecOutcome {
            rc: self.rc,
            output: String::new(),
        }
    }
    fn exec(&self, _: &ExecRequest) -> ExecOutcome {
        unreachable!()
    }
    fn inspect(&self, _: &str, _: &str) -> Option<String> {
        None
    }
    fn exists(&self, _: &str) -> bool {
        false
    }
    fn names_with_prefix(&self, _: &str) -> Vec<String> {
        Vec::new()
    }
    fn purge(&self, _: &str) {}
    fn rename(&self, _: &str, _: &str) -> bool {
        false
    }
    fn testenv_detached(&self, _: &[String]) {}
    fn testenv(&self, _: &[String], _: Option<std::time::Instant>) -> ExecOutcome {
        unreachable!()
    }
    fn copy_out(
        &self,
        _: &str,
        _: &str,
        _: &Path,
        _: Option<std::time::Instant>,
    ) -> Result<(), String> {
        unreachable!()
    }
}

fn git(repo: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@localhost",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A repository on `main` whose `spira/sp-abc123` is one commit ahead, `main` checked out.
fn fixture(
    brief: Option<&str>,
    decl: Option<&str>,
) -> (testkit::TempDir, testkit::TempDir, String) {
    let (repo, run) = (
        testkit::TempDir::new("look-repo"),
        testkit::TempDir::new("look-run"),
    );
    git(repo.path(), &["init", "-q", "-b", "main"]);
    std::fs::create_dir_all(repo.path().join(".spira")).unwrap();
    std::fs::write(repo.path().join("marker"), "base").unwrap();
    for (path, text) in [(BRIEF_PATH, brief), (".spira/testenv.toml", decl)] {
        if let Some(t) = text {
            std::fs::write(repo.path().join(path), t).unwrap();
        }
    }
    git(repo.path(), &["add", "-A"]);
    git(repo.path(), &["commit", "-q", "-m", "base"]);
    git(repo.path(), &["checkout", "-q", "-b", "spira/sp-abc123"]);
    std::fs::write(repo.path().join("marker"), "branch").unwrap();
    git(repo.path(), &["commit", "-q", "-am", "work"]);
    let tip = git(repo.path(), &["rev-parse", "HEAD"]);
    git(repo.path(), &["checkout", "-q", "main"]);
    (repo, run, tip)
}

fn names(screens: &[&str]) -> Vec<String> {
    screens.iter().map(|s| s.to_string()).collect()
}

fn recorded(run: &Path, tip: &str) -> Vec<String> {
    let mut files: Vec<String> = std::fs::read_dir(testenv::shots::shot_dir(run, "sp-abc123", tip))
        .map(|d| {
            d.map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .filter(|f| f.ends_with(".png"))
                .collect()
        })
        .unwrap_or_default();
    files.sort();
    files
}

#[test_id(tbuildr)]
#[test]
fn two_named_screens_record_four_captures_against_the_item_and_tip_at_the_declared_widths() {
    let (repo, run, tip) = fixture(Some(BRIEF), Some(DECL));
    let stub = Stub::default();
    let got = look(
        repo.path(),
        run.path(),
        "spira/sp-abc123",
        &names(&["Deck Builder", "cube"]),
        &stub,
        Path::new("harness"),
    );
    assert_eq!(got.code, 0, "{}", got.text);
    assert_eq!(
        recorded(run.path(), &tip),
        [
            "builder-1024.png",
            "builder-320.png",
            "cube_1-1024.png",
            "cube_1-320.png"
        ]
    );
    assert!(got.text.contains(&tip), "{}", got.text);
    assert_eq!(
        spira_config::change_pass::captured(run.path(), "sp-abc123", &tip),
        ["deck builder", "cube"],
        "what a verdict on a screen change is held against"
    );
}

#[test_id(tunknwn)]
#[test]
fn a_screen_the_brief_does_not_name_is_refused_listing_the_named_ones() {
    let (repo, run, tip) = fixture(Some(BRIEF), Some(DECL));
    let stub = Stub::default();
    let got = look(
        repo.path(),
        run.path(),
        "spira/sp-abc123",
        &names(&["cube", "checkout"]),
        &stub,
        Path::new("harness"),
    );
    assert_eq!(got.code, REFUSED);
    for named in ["checkout", "deck builder", "cube", "landing"] {
        assert!(got.text.contains(named), "{}", got.text);
    }
    assert!(stub.trees.lock().unwrap().is_empty());
    assert!(recorded(run.path(), &tip).is_empty());
}

#[test_id(tstrtup)]
#[test]
fn a_start_up_that_fails_records_nothing_and_its_output_reaches_the_caller() {
    let (repo, run, tip) = fixture(Some(BRIEF), Some(DECL));
    let stub = Stub {
        rc: 1,
        startup_output: "boot\nerror: port already in use\n".into(),
        ..Stub::default()
    };
    let got = look(
        repo.path(),
        run.path(),
        "spira/sp-abc123",
        &names(&["cube"]),
        &stub,
        Path::new("harness"),
    );
    assert_eq!(got.code, CAPTURE_FAILED);
    assert!(
        got.text.contains("error: port already in use"),
        "{}",
        got.text
    );
    assert!(!testenv::shots::shot_dir(run.path(), "sp-abc123", &tip).exists());
}

#[test_id(ttipnot)]
#[test]
fn the_branch_tip_is_captured_not_the_checked_out_head() {
    let (repo, run, tip) = fixture(Some(BRIEF), Some(DECL));
    let stub = Stub::default();
    let got = look(
        repo.path(),
        run.path(),
        "spira/sp-abc123",
        &names(&["cube"]),
        &stub,
        Path::new("harness"),
    );
    assert_eq!(got.code, 0, "{}", got.text);
    assert_eq!(*stub.marker_seen.lock().unwrap(), ["branch"]);
    assert_eq!(recorded(run.path(), &tip).len(), 2);
}

#[test_id(tqikb1j)]
#[test]
fn a_landed_tip_is_captured_by_its_sha_after_its_branch_is_reaped() {
    let (repo, run, tip) = fixture(Some(BRIEF), Some(DECL));
    git(repo.path(), &["branch", "-q", "-D", "spira/sp-abc123"]);
    let stub = Stub::default();
    let got = look(
        repo.path(),
        run.path(),
        &format!("spira/sp-abc123@{tip}"),
        &names(&["cube"]),
        &stub,
        Path::new("harness"),
    );
    assert_eq!(got.code, 0, "{}", got.text);
    assert_eq!(*stub.marker_seen.lock().unwrap(), ["branch"]);
    assert_eq!(
        spira_config::change_pass::captured(run.path(), "sp-abc123", &tip),
        ["cube"]
    );
}

#[test_id(tnobrfx)]
#[test]
fn a_branch_without_a_brief_or_a_shots_declaration_is_refused() {
    let stub = Stub::default();
    let (repo, run, _) = fixture(None, Some(DECL));
    assert_eq!(
        look(
            repo.path(),
            run.path(),
            "spira/sp-abc123",
            &names(&["cube"]),
            &stub,
            Path::new("h")
        )
        .code,
        REFUSED
    );
    let (repo, run, _) = fixture(
        Some(BRIEF),
        Some("image = \"app:1\"\n\n[tier.unit]\nargv = [\"true\"]\n"),
    );
    let got = look(
        repo.path(),
        run.path(),
        "spira/sp-abc123",
        &names(&["cube"]),
        &stub,
        Path::new("h"),
    );
    assert_eq!(got.code, REFUSED, "{}", got.text);
    assert!(stub.trees.lock().unwrap().is_empty());
}

#[test_id(tnopage)]
#[test]
fn a_screen_whose_entry_gives_no_url_path_is_refused() {
    let (repo, run, _) = fixture(Some(BRIEF), Some(DECL));
    let stub = Stub::default();
    let got = look(
        repo.path(),
        run.path(),
        "spira/sp-abc123",
        &names(&["landing"]),
        &stub,
        Path::new("h"),
    );
    assert_eq!(got.code, REFUSED, "{}", got.text);
    assert!(stub.trees.lock().unwrap().is_empty());
}

#[test_id(tnotitm)]
#[test]
fn a_branch_that_is_not_an_items_is_refused_and_an_unresolvable_tip_cannot_be_told() {
    let (repo, run, _) = fixture(Some(BRIEF), Some(DECL));
    let stub = Stub::default();
    assert_eq!(
        look(
            repo.path(),
            run.path(),
            "main",
            &names(&["cube"]),
            &stub,
            Path::new("h")
        )
        .code,
        REFUSED
    );
    assert_eq!(
        look(
            repo.path(),
            run.path(),
            "spira/sp-nobody",
            &names(&["cube"]),
            &stub,
            Path::new("h")
        )
        .code,
        steward::rule::CANNOT_TELL
    );
    assert!(stub.trees.lock().unwrap().is_empty());
}

#[test_id(tfewarg)]
#[test]
fn the_look_verb_with_too_few_arguments_prints_usage_and_exits_two() {
    let out = std::process::Command::new(testkit::bin_exe("steward"))
        .args(["look", "repo"])
        .env_clear()
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("steward look <repo> <branch> <screen>"));
}
