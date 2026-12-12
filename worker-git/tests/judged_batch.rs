// A forge batch whose judgement ended, settled with no hand step: `queue.step`'s own decisions, the
// program's observe and forge read, and the verdict leg as the built `queue`, on a served store and
// a real checkout. Only the forge is a stand-in.

#[macro_use]
extern crate spira_test_id;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use decider::{Arg, Ask, Asked, Decider, Effect, Event, Facts, Input, Outcome, Request};
use deciders::queue_step as qs;
use testkit::lc_store::LcStore;
use testkit::TempDir;

use runtime::ports::VirtualClock;

const NOW_MS: u64 = 1_000_000_000;

fn git(dir: &Path, args: &[&str]) -> String {
    #[allow(clippy::disallowed_methods, reason = "test scaffolding")]
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(args)
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

struct World {
    dir: TempDir,
    store: LcStore,
    checkout: PathBuf,
    /// The tip the batch recorded.
    tip: String,
}

impl World {
    /// The batcher's one-member forge batch of sp-a, its judgement ended, red on CI.
    fn new() -> World {
        let dir = TempDir::new("judged-batch");
        let checkout = dir.join("checkout");
        std::fs::create_dir_all(&checkout).unwrap();
        git(&checkout, &["init", "-q", "-b", "main"]);
        git(&checkout, &["commit", "-q", "--allow-empty", "-m", "base"]);
        let base = git(&checkout, &["rev-parse", "HEAD"]);
        git(
            &checkout,
            &["update-ref", "refs/remotes/origin/main", &base],
        );
        git(&checkout, &["checkout", "-q", "-b", "spira/sp-a"]);
        git(&checkout, &["commit", "-q", "--allow-empty", "-m", "work"]);
        let tip = git(&checkout, &["rev-parse", "HEAD"]);
        git(&checkout, &["checkout", "-q", "main"]);

        let forge = dir.join("forge");
        testkit::write_exe(
            &forge,
            &format!(
                "#!/bin/sh\ncase $1 in\n  pr-state) if [ -e {closed} ]; then echo closed; else echo open; fi ;;\n  check-status) printf 'red\\nred-suite: test-a.sh\\n' ;;\n  pr-close) : > {closed} ;;\nesac\n",
                closed = dir.join("pr-closed").display()
            ),
        );
        // a release is its `bin/`; the built programs are one
        std::fs::create_dir_all(dir.join("release")).unwrap();
        let built = testkit::bin_exe("queue");
        std::os::unix::fs::symlink(built.parent().unwrap(), dir.join("release/bin")).unwrap();
        let map = dir.join("repos");
        std::fs::write(
            &map,
            format!("spira|{}|queue|origin/main\n", checkout.display()),
        )
        .unwrap();
        let path = |name: &str| dir.join(name).display().to_string();
        let store = LcStore::serving_with(
            "judged-batch-store",
            &[
                ("SPIRA_QUEUE_DIR", &path("queue")),
                ("SPIRA_REPO_MAP", &path("repos")),
                ("SPIRA_FORGE", &path("forge")),
                ("SPIRA_HOME_REPO", "spira"),
                ("SPIRA_LC_LIFECYCLE_ON_STORE", "1"),
                ("SPIRA_ROUND_LEASE_TTL_SECS", "300"),
            ],
        );
        let w = World {
            dir,
            store,
            checkout,
            tip,
        };
        w.cut(&base);
        w
    }

    fn event(&self, machine: &str, id: &str, expect: &str, version: &str, kind: &str) {
        self.store.ok(&[
            "event",
            machine,
            id,
            "--expect",
            expect,
            "--version",
            version,
            "--actor",
            "test",
            "--kind",
            kind,
        ]);
    }

    fn cut(&self, base: &str) {
        let tip = &self.tip;
        self.store.ok(&[
            "create-bead",
            "sp-a",
            "--repo",
            "spira",
            "--submitted-tip",
            tip,
        ]);
        self.store
            .ok(&["create-bead", "sp-j1", "--repo", "spira", "--ready"]);
        let claim = r#"{"Claim":{"holder":"batcher-1","lease_until":4102444800}}"#;
        self.event("bead", "sp-j1", "READY", "0", claim);
        let done = r#"{"Done":{"delivers":"fixed it on the branch"}}"#;
        self.event("bead", "sp-j1", "WORKING", "1", done);
        let members = format!("sp-a:{tip}");
        let round = serde_json::json!({
            "forge.phase": "armed", "owner": "batcher", "branch": "spira/queue/x", "head": tip,
            "base": base, "members": members, "pr": "12", "opened": "100", "judgement": "sp-j1",
        })
        .to_string();
        self.store.ok(&[
            "cut",
            "b-1",
            "--repo",
            "spira",
            "--head",
            tip,
            "--base",
            base,
            "--members",
            &members,
            "--actor",
            "test",
            "--round",
            &round,
        ]);
        self.event("batch", "b-1", "OPEN", "1", r#"{"CiStarted":{"run":"77"}}"#);
    }

    /// The judgement's fix, committed on the member's branch and nowhere else.
    fn move_branch(&self) -> String {
        git(&self.checkout, &["checkout", "-q", "spira/sp-a"]);
        git(
            &self.checkout,
            &["commit", "-q", "--allow-empty", "-m", "fix"],
        );
        let head = git(&self.checkout, &["rev-parse", "HEAD"]);
        git(&self.checkout, &["checkout", "-q", "main"]);
        head
    }

    fn row(&self) -> serde_json::Value {
        let shown: serde_json::Value =
            serde_json::from_str(&self.store.ok(&["show", "sp-a"])).unwrap();
        shown["bead"].clone()
    }

    fn batch_state(&self) -> String {
        let shown: serde_json::Value =
            serde_json::from_str(&self.store.ok(&["show-batch", "b-1"])).unwrap();
        shown["state"].as_str().unwrap_or_default().to_string()
    }

    fn facts(&self, decide: &qs::Decide) -> Facts {
        let reads = decide
            .declares()
            .iter()
            .map(|ask| {
                let Ask::Read { fact, argv } = ask else {
                    panic!("queue.step declares only reads: {ask:?}");
                };
                let argv: Vec<&str> = argv
                    .iter()
                    .map(|a| match a {
                        Arg::Text(t) => t.as_str(),
                        a => panic!("queue.step declares only text arguments: {a:?}"),
                    })
                    .collect();
                (fact.clone(), self.store.ok(&argv))
            })
            .collect();
        Facts {
            reads,
            ..Facts::default()
        }
    }

    /// One pass to the judgement leg it asks for, the leg then run as the built `queue`.
    fn pass(&self) -> std::process::Output {
        let release = self.dir.join("release");
        let _env = testkit::env(&[
            ("SPIRA_TOML", self.store.toml().to_str()),
            ("SPIRA_RELEASE", release.to_str()),
        ]);
        let env = worker_git::Env::pinned(Arc::new(VirtualClock::new(NOW_MS)), None)
            .expect("the worker's environment");
        let decide = qs::Decide::default();
        let config = qs::Config::default();
        let mut carried = qs::Carry::default();
        let mut event = Event::Woke;
        let leg = loop {
            let facts = self.facts(&decide);
            let d = decide.decide(&Input {
                event: &event,
                now_ms: NOW_MS,
                facts: Ok(&facts),
                delivered: &[],
                carried: &carried,
                config: &config,
            });
            carried = d.carry;
            let asked: Vec<Request> = d
                .effects
                .into_iter()
                .filter_map(|e| match e {
                    Effect::Request(r) | Effect::Probe(r) => Some(r),
                    _ => None,
                })
                .collect();
            if let Some(leg) = asked.iter().find(|r| r.name == qs::JUDGEMENT) {
                break leg.clone();
            }
            let read = asked
                .into_iter()
                .find(|r| r.name == qs::OBSERVE || r.name == qs::FORGE_READ)
                .unwrap_or_else(|| panic!("the pass asked for no judgement leg: {carried:?}"));
            let said = worker_git::run::run(&env, &read.name, &read.input)
                .unwrap_or_else(|why| panic!("{}: {why}", read.name));
            if read.name == qs::OBSERVE {
                let snap: qs::Snapshot = serde_json::from_str(&said).unwrap();
                let repo = &snap.repos["spira"];
                assert_eq!(repo.judgement_ended, "sp-j1", "{said}");
                let head = git(&self.checkout, &["rev-parse", "spira/sp-a"]);
                assert!(
                    repo.judged_inputs.contains(&format!("sp-a={head}")),
                    "{said}"
                );
            }
            event = Event::Answered {
                asked: Asked {
                    name: read.name,
                    input: read.input,
                },
                outcome: Outcome::Succeeded(said),
            };
        };
        let step: qs::Step = serde_json::from_str(&leg.input).unwrap();
        let argv =
            qs::verdict_leg_argv(release.join("bin/queue").display().to_string(), &step.repo);
        #[allow(clippy::disallowed_methods, reason = "test scaffolding")]
        let out = Command::new(&argv[0])
            .args(&argv[1..])
            .env("SPIRA_TOML", self.store.toml())
            .output()
            .expect("queue runs");
        out
    }

    fn settled_by_a_pass(&self) -> String {
        let out = self.pass();
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.status.success(), "{said}");
        assert!(self.dir.join("pr-closed").exists(), "{said}");
        assert_eq!(self.batch_state(), "ABANDONED", "{said}");
        said
    }
}

#[test_id(t5hkjma)]
#[test]
fn a_member_the_ended_judgement_moved_is_submitted_at_its_new_tip_with_no_hand_step() {
    let w = World::new();
    let head = w.move_branch();
    let said = w.settled_by_a_pass();
    let row = w.row();
    assert_eq!(
        (row["state"].as_str(), row["tip"].as_str()),
        (Some("SUBMITTED"), Some(head.as_str())),
        "{row} / {said}"
    );
}

#[test_id(teqky3m)]
#[test]
fn a_member_the_ended_judgement_left_unmoved_goes_to_rework_naming_it() {
    let w = World::new();
    let said = w.settled_by_a_pass();
    let row = w.row();
    assert_eq!(
        (row["state"].as_str(), row["reason"].as_str()),
        (Some("REWORK"), Some("batch-ejected-red")),
        "{row} / {said}"
    );
    assert!(
        said.contains("sp-a REWORK") && said.contains("sp-j1"),
        "{said}"
    );
}
