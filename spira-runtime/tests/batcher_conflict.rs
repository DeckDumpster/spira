//! A member withdrawn because its branch does not merge says so on the item: a `send-back` fact
//! and a note at its tip naming git's conflicting files, the base, who it conflicts with and the
//! round being cut, and a `Returned` reason of its own.

#[macro_use]
extern crate spira_test_id;
use spira_runtime::tasks::a::batcher_local::*;
use spira_runtime::tasks::a::kit::Act;
use std::path::{Path, PathBuf};

const NOW: u64 = 1_794_294_300_000;
const FILE: &str = "shared.md";

struct Fixture {
    dir: testkit::TempDir,
    env: batcher_cut::io::Env,
    repo: batcher_cut::io::Repo,
    _vars: testkit::EnvGuard,
}

impl Fixture {
    fn new() -> Fixture {
        let dir = testkit::TempDir::new("batcher-conflict");
        let d = dir.path();
        let tree = d.join("repo");
        std::fs::create_dir_all(&tree).unwrap();
        testkit::git(&tree, &["init", "-q", "-b", "main"]);
        commit(&tree, FILE, "base\n");
        let toml = spira_config::process::fixture_toml(d, &[])
            .display()
            .to_string();
        let lc = d.join("spira-lc");
        let vars = testkit::env(&[
            ("SPIRA_TOML", Some(&toml)),
            ("SPIRA_LC_BIN", Some(&lc.display().to_string())),
        ]);
        let mut env = batcher_cut::io::lifecycle_tests_env(d);
        env.run = d.join("run");
        env.lc_bin = Some(lc);
        testkit::write_exe(
            d.join("bead.sh"),
            &format!(
                "#!/bin/bash\nprintf '%s\\n' --- \"$@\" >> '{}'\n",
                d.join("notes").display()
            ),
        );
        let repo = batcher_cut::io::Repo {
            name: "alpha".into(),
            path: tree,
            base: "main".into(),
            forge: d.join("forge.sh"),
            land: batcher_cut::io::Land::Local,
        };
        Fixture {
            dir,
            env,
            repo,
            _vars: vars,
        }
    }

    fn branch(&self, id: &str, file: &str, text: &str) -> (String, String) {
        let tree = &self.repo.path;
        testkit::git(
            tree,
            &["checkout", "-q", "-b", &format!("spira/{id}"), "main"],
        );
        let tip = commit(tree, file, text);
        testkit::git(tree, &["checkout", "-q", "main"]);
        (id.to_string(), tip)
    }

    fn base_sha(&self) -> String {
        testkit::git(&self.repo.path, &["rev-parse", "main"])
            .trim()
            .to_string()
    }

    /// Answers `show` with a CERTIFIED row at `tip` and records every call.
    fn lifecycle(&self, tip: &str) {
        self.lifecycle_in("CERTIFIED", tip)
    }

    fn lifecycle_in(&self, state: &str, tip: &str) {
        let d = self.dir.path();
        testkit::write_exe(
            d.join("spira-lc"),
            &format!(
                "#!/bin/sh\nprintf '%s\\n' --- \"$@\" >> '{}'\n[ \"$1\" != show ] || echo '{{\"bead\":{{\"state\":\"{state}\",\"version\":3,\"tip\":\"{tip}\"}}}}'\n",
                d.join("calls").display()
            ),
        );
    }

    fn written(&self, file: &str) -> Vec<Vec<String>> {
        std::fs::read_to_string(self.dir.path().join(file))
            .unwrap_or_default()
            .split("---\n")
            .filter(|c| !c.is_empty())
            .map(|c| c.lines().map(str::to_string).collect())
            .collect()
    }

    /// One cut of `pool`, assembled by the real edge: the next carry, the cut's leg and what it asked.
    fn cut(&self, carry: &Carry, pool: &[&(String, String)]) -> (Carry, Leg, Vec<Act>) {
        let members = pool
            .iter()
            .enumerate()
            .map(|(n, (id, tip))| Member {
                id: id.clone(),
                state: "CERTIFIED".into(),
                version: 3,
                tip: tip.clone(),
                sifted_tip: Some(tip.clone()),
                title: id.clone(),
                priority: n as u8,
                ..Member::default()
            })
            .collect();
        let snap = Snapshot {
            repos: [(
                "alpha".to_string(),
                Repo {
                    pool: members,
                    branch_tips: pool.iter().map(|(a, b)| (a.clone(), b.clone())).collect(),
                    base_sha: self.base_sha(),
                    ..Repo::default()
                },
            )]
            .into(),
            now_ms: NOW,
            ..Default::default()
        };
        let (carry, acts) = decide(carry, &snap);
        let act = acts.iter().find(|a| a.effect == ASSEMBLE);
        let leg: Leg = serde_json::from_str(&act.expect("a cut").input).unwrap();
        let assembled = edge::assemble_on(&self.env, &self.repo, &leg).unwrap();
        let body = serde_json::to_string(&assembled).unwrap();
        let (next, acts) = on_outcome(&carry, ASSEMBLE, true, &body, &leg, NOW);
        (next, leg, acts)
    }
}

fn commit(tree: &Path, file: &str, text: &str) -> String {
    std::fs::write(PathBuf::from(tree).join(file), text).unwrap();
    testkit::git(tree, &["add", file]);
    testkit::git(tree, &["commit", "-q", "-m", file]);
    testkit::git(tree, &["rev-parse", "HEAD"])
        .trim()
        .to_string()
}

fn withdrawal(acts: &[Act]) -> Option<Leg> {
    acts.iter()
        .find(|a| a.effect == WITHDRAW)
        .map(|a| serde_json::from_str(&a.input).expect("a leg"))
}

fn kinds(calls: &[Vec<String>]) -> Vec<&str> {
    calls
        .iter()
        .filter(|c| c.first().is_some_and(|v| v == "event"))
        .filter_map(|c| c.last().map(String::as_str))
        .collect()
}

/// The text of the one `send-back` fact written for `id`, which stands at `tip`.
fn send_back(calls: &[Vec<String>], id: &str, tip: &str) -> String {
    let facts: Vec<_> = calls
        .iter()
        .filter(|c| c.first().is_some_and(|v| v == "fact"))
        .collect();
    assert_eq!(facts.len(), 1, "one send-back fact: {calls:?}");
    let f = facts[0];
    assert_eq!(f[1..5], ["add", id, "--kind", "send-back"], "{f:?}");
    let cause = f[f.iter().position(|a| a == "--cause").unwrap() + 1..].join("\n");
    let (at, text) = spira_config::send_back::parse(&cause);
    assert_eq!(at, tip);
    text
}

#[test_id(tgpfjpn)]
#[test]
fn a_member_that_conflicts_with_the_base_two_cuts_running_is_returned_with_the_conflict_on_its_tip()
{
    let f = Fixture::new();
    let a = f.branch("sp-a", FILE, "from a\n");
    let c = f.branch("sp-c", "other.md", "from c\n");
    commit(&f.repo.path, FILE, "moved\n");
    f.lifecycle(&a.1);

    let (carry, _, acts) = f.cut(&Carry::default(), &[&a]);
    assert_eq!(
        withdrawal(&acts),
        None,
        "one conflicting cut withdraws nothing"
    );
    let (_, cut, acts) = f.cut(&carry, &[&a, &c]);
    let leg = withdrawal(&acts).unwrap_or_else(|| panic!("no withdrawal: {acts:?}"));
    edge::withdraw_on(&f.env, &leg);

    let calls = f.written("calls");
    assert_eq!(
        kinds(&calls),
        [
            r#""Deliver""#,
            r#"{"Returned":{"reason":"batch-conflict"}}"#
        ],
        "{calls:?}"
    );
    let text = send_back(&calls, "sp-a", &a.1);
    for part in [
        FILE,
        &f.base_sha(),
        &cut.key,
        &a.1,
        "with the base",
        "Rebase onto main",
        "`work checks`",
        "`work submit`",
    ] {
        assert!(text.contains(part), "{part:?} not in: {text}");
    }
    let notes = f.written("notes");
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert_eq!(notes[0][..3], ["amend", "sp-a", "--note"]);
    assert_eq!(notes[0][3..].join("\n"), text, "the note says the same");
}

#[test_id(temzuww)]
#[test]
fn a_member_that_conflicts_only_with_a_member_merged_ahead_of_it_is_told_which() {
    let f = Fixture::new();
    let b = f.branch("sp-b", FILE, "from b\n");
    let u = f.branch("sp-u", "unrelated.md", "from u\n");
    let a = f.branch("sp-a", FILE, "from a\n");
    let c = f.branch("sp-c", "other.md", "from c\n");
    f.lifecycle(&a.1);

    let (carry, _, _) = f.cut(&Carry::default(), &[&b, &u, &a]);
    let (_, _, acts) = f.cut(&without_a_round(carry), &[&b, &u, &a, &c]);
    let leg = withdrawal(&acts).unwrap_or_else(|| panic!("no withdrawal: {acts:?}"));
    edge::withdraw_on(&f.env, &leg);

    let text = send_back(&f.written("calls"), "sp-a", &a.1);
    assert!(
        text.contains("with members merged ahead of it in the round (sp-b)"),
        "{text}"
    );
    assert!(!text.contains("with the base"), "{text}");
    assert!(text.contains(FILE), "{text}");
    assert!(text.contains("submit anyway"), "{text}");
}

/// The first cut's round is gone by the next one; the conflict streak is what is carried over.
fn without_a_round(mut carry: Carry) -> Carry {
    let rc = carry.repos.get_mut("alpha").expect("a carried repo");
    *rc = RepoCarry {
        conflict_streaks: rc.conflict_streaks.clone(),
        ..RepoCarry::default()
    };
    carry
}

#[test_id(tcspnti)]
#[test]
fn a_member_resubmitted_since_the_conflicting_cut_is_neither_returned_nor_told() {
    let f = Fixture::new();
    let a = f.branch("sp-a", FILE, "from a\n");
    let c = f.branch("sp-c", "other.md", "from c\n");
    commit(&f.repo.path, FILE, "moved\n");
    f.lifecycle("a-later-tip");

    let (carry, _, _) = f.cut(&Carry::default(), &[&a]);
    let (_, _, acts) = f.cut(&carry, &[&a, &c]);
    edge::withdraw_on(&f.env, &withdrawal(&acts).expect("a withdrawal"));

    let calls = f.written("calls");
    assert_eq!(calls.len(), 1, "read, then left alone: {calls:?}");
    assert!(f.written("notes").is_empty());
}

#[test_id(ta7ue2x)]
#[test]
fn a_submitted_member_that_conflicts_is_sent_back_as_not_rebasing_with_the_same_record() {
    let f = Fixture::new();
    let a = f.branch("sp-a", FILE, "from a\n");
    let c = f.branch("sp-c", "other.md", "from c\n");
    commit(&f.repo.path, FILE, "moved\n");
    f.lifecycle_in("SUBMITTED", &a.1);

    let (carry, _, _) = f.cut(&Carry::default(), &[&a]);
    let (_, _, acts) = f.cut(&carry, &[&a, &c]);
    edge::withdraw_on(&f.env, &withdrawal(&acts).expect("a withdrawal"));

    let calls = f.written("calls");
    let sent = kinds(&calls);
    assert_eq!(sent.len(), 1, "{calls:?}");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(sent[0]).unwrap(),
        serde_json::json!({"GateRed": {"tip": a.1, "reason": "no-rebase"}})
    );
    assert!(send_back(&calls, "sp-a", &a.1).contains(FILE));
}

#[test_id(tnd4d1d)]
#[test]
fn a_local_red_eject_is_still_returned_as_batch_ejected_with_no_send_back() {
    let f = Fixture::new();
    f.lifecycle("t1");

    batcher_cut::io::eject_member_noted(&f.env, "alpha", "sp-a", &[], "red", true);

    let calls = f.written("calls");
    assert_eq!(
        kinds(&calls),
        [r#""Deliver""#, r#"{"Returned":{"reason":"batch-ejected"}}"#],
        "{calls:?}"
    );
    assert!(calls.iter().all(|c| c[0] != "fact"), "{calls:?}");
}
