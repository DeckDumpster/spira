#[macro_use]
extern crate spira_test_id;
use std::cell::RefCell;
use std::path::Path;
use std::process::Command;
use steward::git::GitRepo;
use steward::rule::{self, AskRecord, Failure, Ports, Prepared, Refused};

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
    fn prepare(&self, ask: &str, brief: &str, message: &str) -> Result<Prepared, String> {
        self.git.prepare(ask, brief, message)
    }
    fn discard(&self, branch: &str) {
        self.git.discard(branch)
    }
    fn land(&self, branch: &str) -> Result<(), String> {
        self.landed.borrow_mut().push(branch.into());
        Ok(())
    }
}

#[test_id(tw0vxz0)]
#[test]
fn an_answered_ask_makes_one_commit_of_the_brief_alone_quoting_the_answer() {
    let w = world("ANSWERED", "pat");
    let branch = rule::run(&w, "sp-ask1", BRIEF).ok().unwrap();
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
    match rule::run(&w, "sp-ask1", &bad) {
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
        rule::run(&w, "sp-ask1", BRIEF),
        Err(Failure::Refused(Refused::Unanswered { .. }))
    ));
    assert_eq!(
        git(w.git.dir.as_path(), &["branch", "--list", "spira/*"]),
        ""
    );
}
