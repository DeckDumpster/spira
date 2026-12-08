#[macro_use]
extern crate spira_test_id;
use std::cell::RefCell;
use std::path::Path;
use std::process::Command;
use steward::git::GitRepo;
use steward::rule::{self, AskRecord, Failure, ItemRecord, Ports, Prepared, Refused};

fn git(dir: &Path, args: &[&str]) -> String {
    let o = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

const BRIEF: &str = "## Purpose\nA tool.\n## Surfaces\n- a: `src/a.rs`\n## Conventions\n- r: example: `src/a.rs`; code: `src/a.rs`\n## How to run it\nrun\n## Rulings\n- 2026-12-05: \"approved\"\n## Known departures\nnone\n";

struct World {
    git: GitRepo,
    ask: AskRecord,
    landed: RefCell<Vec<String>>,
    _dir: testkit::TempDir,
}

fn world(state: &str, by: &str) -> World {
    let dir = testkit::TempDir::new("steward");
    git(dir.path(), &["init", "-q", "-b", "main"]);
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(dir.path().join("src/a.rs"), "").unwrap();
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-q", "-m", "base"]);
    let git = GitRepo {
        dir: dir.path().to_path_buf(),
        land_ref: "main".into(),
    };
    World {
        git,
        ask: AskRecord {
            state: state.into(),
            closed_by: by.into(),
            quote: "take your defaults. approved.".into(),
            channel: "pane".into(),
        },
        landed: RefCell::default(),
        _dir: dir,
    }
}

impl Ports for World {
    fn ask(&self, _: &str) -> Result<Option<AskRecord>, String> {
        Ok(Some(self.ask.clone()))
    }
    fn operator(&self) -> Result<String, String> {
        Ok("pat".into())
    }
    fn exists_at_landing_ref(&self, path: &str) -> bool {
        self.git.exists_at_land_ref(path)
    }
    fn item(&self, _: &str) -> Result<Option<ItemRecord>, String> {
        Ok(Some(ItemRecord {
            repo: "demo".into(),
            state: "READY".into(),
            held_by: None,
            holds: Vec::new(),
        }))
    }
    fn foreign_commits(&self, item: &str) -> Result<usize, String> {
        self.git.foreign_commits(item)
    }
    fn checked_out(&self, item: &str) -> Result<Option<String>, String> {
        self.git.checked_out(item)
    }
    fn prepare(&self, item: &str, brief: &str, message: &str) -> Result<Prepared, String> {
        self.git.prepare(item, brief, message)
    }
    fn discard(&self, prepared: &Prepared) {
        self.git.discard(prepared)
    }
    fn land(&self, branch: &str) -> Result<(), String> {
        self.landed.borrow_mut().push(branch.into());
        Ok(())
    }
}

fn rule_on(w: &World, brief: &str) -> Result<String, Failure> {
    rule::run(w, "demo", "sp-ask1", "sp-item1", brief)
}

fn commit_on(dir: &Path, branch: &str) -> String {
    git(dir, &["checkout", "-q", "-b", branch]);
    git(dir, &["commit", "-q", "--allow-empty", "-m", "theirs"]);
    git(dir, &["checkout", "-q", "main"]);
    git(dir, &["rev-parse", branch])
}

#[test_id(tw0vxz0)]
#[test]
fn an_answered_ask_makes_one_commit_of_the_brief_alone_quoting_the_answer() {
    let w = world("ANSWERED", "pat");
    let branch = rule_on(&w, BRIEF).ok().unwrap();
    assert_eq!(branch, "spira/sp-item1");
    let dir = w.git.dir.as_path();
    assert_eq!(
        git(dir, &["rev-list", "--count", &format!("main..{branch}")]),
        "1"
    );
    assert_eq!(
        git(dir, &["diff", "--name-only", &format!("main..{branch}")]),
        ".spira/product.md"
    );
    let msg = git(dir, &["log", "-1", "--format=%B", &branch]);
    assert!(
        msg.contains("sp-ask1") && msg.contains("take your defaults. approved."),
        "{msg}"
    );
    assert_eq!(
        git(dir, &["show", &format!("{branch}:.spira/product.md")]),
        BRIEF.trim()
    );
    assert_eq!(w.landed.borrow().as_slice(), [branch.as_str()]);
    assert_eq!(
        git(dir, &["rev-list", "--count", "main"]),
        "1",
        "the landing ref is the queue's to move"
    );
    assert_eq!(
        git(dir, &["status", "--porcelain"]),
        "",
        "the checkout is untouched"
    );
}

#[test_id(t1tn7oa)]
#[test]
fn a_pointer_absent_from_the_landing_ref_refuses_and_makes_no_branch() {
    let w = world("ANSWERED", "pat");
    let bad = BRIEF.replace("`src/a.rs`; code", "`src/gone.rs`; code");
    match rule_on(&w, &bad) {
        Err(Failure::Refused(Refused::BriefFails(f))) => {
            assert!(f.iter().any(|l| l.contains("src/gone.rs")), "{f:?}")
        }
        _ => panic!("expected the brief check to refuse"),
    }
    assert_eq!(
        git(w.git.dir.as_path(), &["branch", "--list", "spira/*"]),
        ""
    );
    assert!(w.landed.borrow().is_empty());
}

#[test_id(tz109ch)]
#[test]
fn an_unanswered_ask_refuses_before_any_branch_exists() {
    let w = world("OPEN", "");
    assert!(matches!(
        rule_on(&w, BRIEF),
        Err(Failure::Refused(Refused::Unanswered { .. }))
    ));
    assert_eq!(
        git(w.git.dir.as_path(), &["branch", "--list", "spira/*"]),
        ""
    );
}

#[test_id(td6mxhu)]
#[test]
fn an_item_branch_with_a_commit_off_the_landing_ref_is_refused_and_left_unchanged() {
    let w = world("ANSWERED", "pat");
    let dir = w.git.dir.as_path();
    let theirs = commit_on(dir, "spira/sp-item1");
    assert!(matches!(
        rule_on(&w, BRIEF),
        Err(Failure::Refused(Refused::BranchHasWork { commits: 1, .. }))
    ));
    assert_eq!(git(dir, &["rev-parse", "spira/sp-item1"]), theirs);
    assert!(w.landed.borrow().is_empty());
}

#[test_id(toh3dfy)]
#[test]
fn an_item_branch_behind_the_landing_ref_takes_the_ruling_and_discard_puts_it_back() {
    let w = world("ANSWERED", "pat");
    let dir = w.git.dir.as_path();
    git(dir, &["branch", "spira/sp-item1"]);
    let old = git(dir, &["rev-parse", "main"]);
    git(dir, &["commit", "-q", "--allow-empty", "-m", "moved on"]);
    let prepared = w.git.prepare("sp-item1", BRIEF, "m").unwrap();
    assert_eq!(
        git(dir, &["rev-parse", "spira/sp-item1^"]),
        git(dir, &["rev-parse", "main"])
    );
    w.git.discard(&prepared);
    assert_eq!(git(dir, &["rev-parse", "spira/sp-item1"]), old);
}

#[test_id(txsyuk9)]
#[test]
fn rule_without_an_item_prints_the_usage_line_and_exits_2() {
    let out = Command::new(testkit::bin_exe("steward"))
        .env_clear()
        .args(["rule", "demo", "--ask", "sp-ask1", "--brief-file", "b.md"])
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{said}");
    assert!(
        said.starts_with("usage:") && said.contains("--item <item-id>"),
        "{said}"
    );
}

#[test_id(tr8mues)]
#[test]
fn an_item_branch_checked_out_in_a_worktree_is_refused_naming_it() {
    let w = world("ANSWERED", "pat");
    let dir = w.git.dir.as_path();
    let tree = testkit::TempDir::new("steward-tree");
    let at = tree.path().join("wt");
    let at_text = at.to_str().unwrap();
    git(
        dir,
        &["worktree", "add", "-q", "-b", "spira/sp-item1", at_text],
    );
    let before = git(dir, &["rev-parse", "spira/sp-item1"]);
    git(dir, &["commit", "-q", "--allow-empty", "-m", "moved on"]);
    match rule_on(&w, BRIEF) {
        Err(Failure::Refused(r @ Refused::BranchCheckedOut { .. })) => {
            let said = r.to_string();
            assert!(said.contains(at_text) && said.contains("Exit:"), "{said}")
        }
        _ => panic!("expected the checked-out branch to be refused"),
    }
    assert_eq!(git(dir, &["rev-parse", "spira/sp-item1"]), before);
    assert!(w.landed.borrow().is_empty());
}

#[test_id(t56oiix)]
#[test]
fn the_binary_reads_the_item_from_the_store_and_refuses_one_a_live_process_holds() {
    let w = world("ANSWERED", "pat");
    let repo = w.git.dir.as_path();
    let dir = testkit::TempDir::new("steward-real");
    let run = dir.join("run");
    std::fs::create_dir_all(&run).unwrap();
    std::fs::create_dir_all(dir.join("release/bin")).unwrap();
    let map = dir.join("repos");
    std::fs::write(
        &map,
        format!("demo|{}|queue.local|main||\n", repo.display()),
    )
    .unwrap();
    let toml = spira_config::process::fixture_toml(
        &dir,
        &[
            ("SPIRA_WORKSPACES", &dir.display().to_string()),
            ("SPIRA_RUN", &run.display().to_string()),
            (
                "SPIRA_LC_STORE_PATH",
                &dir.join("control.db").display().to_string(),
            ),
            ("SPIRA_REPO_MAP", &map.display().to_string()),
            ("SPIRA_OPERATOR_ACTOR", "pat"),
            ("SPIRA_VICTORIALOGS_URL", "http://127.0.0.1:9"),
        ],
    );
    let home = spira_config::resolve::locate_home_for_process().unwrap();
    let run_bin = |name: &str, args: &[&str]| {
        let out = Command::new(testkit::bin_exe(name))
            .args(args)
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("SPIRA_TOML", &toml)
            .env("SPIRA_HOME", &home)
            .env("SPIRA_RELEASE", dir.join("release"))
            .env("SPIRA_REPO_MAP", &map)
            .env("SPIRA_LC_BIN", testkit::bin_exe("spira-lc"))
            .env("HOME", dir.join("home"))
            .output()
            .unwrap();
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        (out.status.code(), said)
    };
    for args in [
        &["admin-create-store"][..],
        &["create-bead", "sp-item1", "--ready", "--repo", "demo"],
        &["create-ask", "sp-ask1"],
        &[
            "close-ask",
            "sp-ask1",
            "--exit",
            "answered",
            "--quote",
            "yes",
            "--actor",
            "pat",
            "--channel",
            "pane",
        ],
    ] {
        let (code, said) = run_bin("spira-lc", args);
        assert_eq!(code, Some(0), "{args:?}: {said}");
    }
    let brief = dir.join("brief.md");
    std::fs::write(&brief, "not a brief").unwrap();
    let rule = || {
        run_bin(
            "steward",
            &[
                "rule",
                "demo",
                "--ask",
                "sp-ask1",
                "--item",
                "sp-item1",
                "--brief-file",
                brief.to_str().unwrap(),
            ],
        )
    };

    let hold = run.join("hold-sp-item1.pid");
    std::fs::write(&hold, std::process::id().to_string()).unwrap();
    let (code, said) = rule();
    assert_eq!(code, Some(3), "{said}");
    assert!(said.contains("held by a live session"), "{said}");

    // Unheld, the same item passes every item check and the brief is judged next.
    std::fs::remove_file(&hold).unwrap();
    let (code, said) = rule();
    assert_eq!(code, Some(3), "{said}");
    assert!(said.contains("brief-check"), "{said}");

    let event = |kind: &str| {
        let (code, shown) = run_bin("spira-lc", &["show", "sp-item1"]);
        assert_eq!(code, Some(0), "{shown}");
        let row = serde_json::Deserializer::from_str(&shown)
            .into_iter::<serde_json::Value>()
            .next()
            .unwrap()
            .unwrap();
        let version = row["bead"]["version"].to_string();
        let (code, said) = run_bin(
            "spira-lc",
            &[
                "event",
                "bead",
                "sp-item1",
                "--expect",
                "READY",
                "--version",
                version.trim_matches('"'),
                "--actor",
                "pat",
                "--kind",
                kind,
            ],
        );
        assert_eq!(code, Some(0), "{kind}: {said}");
    };
    event(r#"{"Takeover":{"by":"concierge","owner":"s1"}}"#);
    let (code, said) = rule();
    assert_eq!(code, Some(3), "{said}");
    assert!(said.contains("live session (concierge)"), "{said}");
    event(r#"{"TakeoverEnd":{"owner":"s1"}}"#);

    let (code, said) = run_bin(
        "spira-lc",
        &[
            "hold",
            "sp-item1",
            "manual",
            "why",
            "pat",
            "--purpose",
            "sequence",
        ],
    );
    assert_eq!(code, Some(0), "{said}");
    let (code, said) = rule();
    assert_eq!(code, Some(3), "{said}");
    assert!(said.contains("carries a hold (manual)"), "{said}");
    assert_eq!(git(repo, &["branch", "--list", "spira/*"]), "");
}
