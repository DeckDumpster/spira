//! A tree a reaper is refused is asked for once, until what refuses it changes. Driven through
//! both reapers' runners over real git worktrees and a served lifecycle store.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use deciders::hel_reap_stale as stale;
use deciders::hel_reap_terminal as terminal;
use testkit::lc_store::LcStore;
use testkit::TempDir;
use worker_housekeeping::hel_reap;

const HAND: &str = "hand-cut";
const HELD: &str = "sp-a";

fn git(dir: &Path, args: &[&str]) {
    let o = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .args(["--quiet"])
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@t")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@t")
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
}

struct Rig {
    dir: TempDir,
    real: hel::real::Real,
}

impl Rig {
    fn new(store: &LcStore) -> Rig {
        let dir = TempDir::new("reap-refused");
        let (repo, run) = (dir.path().join("repo"), dir.path().join("run"));
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(run.join("worktree")).unwrap();
        git(&repo, &["init", "-b", "main"]);
        git(&repo, &["commit", "--allow-empty", "-m", "first"]);
        for name in [HAND, HELD] {
            let tree = run.join("worktree").join(name);
            git(
                &repo,
                &["worktree", "add", "--detach", tree.to_str().unwrap()],
            );
        }
        let map = format!("widgets | {} | pr | main | |\n", repo.display());
        let env = BTreeMap::from([("SPIRA_HOME_REPO".to_string(), "widgets".to_string())]);
        let real = hel::real::Real::minimal(dir.path().to_path_buf(), run.clone(), None)
            .with_registry(spira_config::repos::Registry::new(
                Some(&map),
                &env,
                dir.path(),
            ))
            .with_reaplog(run.join("reap.log"))
            .with_lc(spira_store::lc_call::LcClient::socket(store.socket()));
        Rig { dir, real }
    }

    fn run(&self) -> PathBuf {
        self.dir.path().join("run")
    }

    /// One stale pass: every listed tree nothing holds is asked for. The names asked.
    fn stale_pass(&self) -> Vec<String> {
        let input = serde_json::to_string(&stale::ObserveIn {
            ids: vec![],
            rows: Some(BTreeMap::new()),
        })
        .unwrap();
        let said = hel_reap::stale_observe(&self.real, &input).unwrap();
        let snap: stale::Snapshot = serde_json::from_str(&said).unwrap();
        let mut asked = vec![];
        for repo in &snap.repos {
            for t in repo.worktrees.iter().filter(|t| t.holder.is_none()) {
                let destroy = stale::Destroy {
                    id: t.id.clone(),
                    path: t.path.clone(),
                    root: repo.root.clone(),
                    why: "test".into(),
                };
                let said = hel_reap::destroy(
                    &self.real,
                    stale::DESTROY_WORKTREE,
                    &serde_json::to_string(&destroy).unwrap(),
                )
                .expect("a refusal is an answer, not a failed effect");
                assert!(said.contains(stale::REFUSED), "{said}");
                asked.push(t.id.clone());
            }
        }
        asked.sort();
        asked
    }

    /// The entries the terminal reaper's scan leaves open to removal.
    fn terminal_open(&self) -> Vec<String> {
        let input = serde_json::to_string(&terminal::ObserveIn {
            rows: Some(BTreeMap::new()),
        })
        .unwrap();
        let said = hel_reap::terminal_observe(&self.real, &input).unwrap();
        let snap: terminal::Snapshot = serde_json::from_str(&said).unwrap();
        snap.entries
            .into_iter()
            .filter(|e| e.held.is_none())
            .map(|e| e.name)
            .collect()
    }

    fn refusals_logged(&self) -> usize {
        std::fs::read_to_string(self.run().join("reap.log"))
            .unwrap_or_default()
            .lines()
            .filter(|l| l.contains("REFUSED"))
            .count()
    }

    fn rows(&self) -> Vec<String> {
        hel::refused::unrecorded(&self.run())
            .into_iter()
            .map(|t| t.name)
            .collect()
    }
}

#[test_id(tr5fz2k)]
#[test]
fn two_passes_over_a_refused_tree_make_one_request_until_its_reason_changes() {
    let store = LcStore::serving("reap-refused");
    store.ok(&["create-bead", HELD, "--repo", "widgets", "--ready"]);
    store.ok(&[
        "hold",
        HELD,
        "manual",
        "a steward has it",
        "concierge",
        "--purpose",
        "sequence",
    ]);
    let rig = Rig::new(&store);

    assert_eq!(rig.stale_pass(), [HAND, HELD]);
    assert_eq!(rig.stale_pass(), Vec::<String>::new());
    assert_eq!(rig.terminal_open(), Vec::<String>::new());
    assert_eq!(rig.refusals_logged(), 2);
    assert_eq!(rig.rows(), [HAND], "a manual hold gets no row");

    store.ok(&["unhold", HELD, "manual", "concierge"]);
    std::fs::write(rig.run().join(format!("hold-{HAND}.pid")), "1").unwrap();
    assert_eq!(
        rig.rows(),
        Vec::<String>::new(),
        "a holder record settles it"
    );
    assert_eq!(rig.terminal_open(), [HELD], "a lifted hold is a change");
    assert_eq!(rig.refusals_logged(), 2);
}
