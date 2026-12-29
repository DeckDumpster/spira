//! A submit as three steps through the built `spira-lc`, over a real git repository and a real
//! control store.

use crate::{text, Server, World};
use serde_json::{json, Value};
use std::io::Write;
use std::process::Stdio;
use testkit::TempDir;

const ACTOR: &str = "dwarf-1";
const BEAD: &str = "sp-a";
const ATTEMPT: &str = "attempt-1";

const REPO: &str = "proj";

struct Fixture {
    w: World,
    repo: TempDir,
    _map: TempDir,
}

impl Fixture {
    /// Direct mode: no service.
    fn new() -> Fixture {
        Fixture::declaring(&[("SPIRA_LC_SOCKET", "")], |w| {
            let created = w.run(&["admin-create-store"]);
            assert!(created.status.success(), "{}", text(&created.stderr));
        })
        .0
    }

    /// Socket mode: the store is reached through a running `spira-lc serve`.
    fn served() -> (Fixture, Server) {
        Fixture::declaring(&[], Server::start)
    }

    fn declaring<T>(declare: &[(&str, &str)], start: impl FnOnce(&World) -> T) -> (Fixture, T) {
        let repo = TempDir::new("submit-repo");
        let map = TempDir::new("submit-map");
        let map_file = map.join("repos");
        std::fs::write(
            &map_file,
            format!("{REPO}|{}|local|main||\n", repo.display()),
        )
        .unwrap();
        let map_path = map_file.display().to_string();
        let mut declared = vec![("SPIRA_REPO_MAP", map_path.as_str())];
        declared.extend_from_slice(declare);
        let w = World::new(&declared);
        let started = start(&w);
        let f = Fixture { w, repo, _map: map };
        testkit::git(&f.repo, &["init", "-q", "-b", "main"]);
        f.commit("seed: base", "base.txt", "base\n");
        testkit::git(&f.repo, &["checkout", "-q", "-b", "work"]);
        f.commit("sp-a: the change", "change.txt", "change\n");
        f.bead(BEAD, "dwarf-1");
        (f, started)
    }

    fn commit(&self, subject: &str, file: &str, body: &str) -> String {
        std::fs::write(self.repo.join(file), body).unwrap();
        testkit::git(&self.repo, &["add", file]);
        testkit::git(&self.repo, &["commit", "-q", "-m", subject]);
        testkit::git(&self.repo, &["rev-parse", "HEAD"])
    }

    fn tip(&self) -> String {
        testkit::git(&self.repo, &["rev-parse", "work"])
    }

    fn tree(&self, rev: &str) -> String {
        testkit::git(&self.repo, &["rev-parse", &format!("{rev}^{{tree}}")])
    }

    /// `spira-lc <args>` against this repository; the answer's exit code and JSON.
    fn lc(&self, args: &[&str], stdin: Option<&str>) -> (i32, Value) {
        let mut cmd = self.w.command(args);
        let bin = self.w.dir.join("release/bin");
        cmd.env(
            "PATH",
            format!("{}:{}", bin.display(), testkit::script_path()),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        let mut child = cmd.spawn().expect("spira-lc runs");
        let mut input = child.stdin.take().unwrap();
        input.write_all(stdin.unwrap_or("").as_bytes()).unwrap();
        drop(input);
        let out = child.wait_with_output().unwrap();
        let said = text(&out.stdout);
        let value = serde_json::from_str(&said)
            .unwrap_or_else(|_| Value::String(format!("{said}{}", text(&out.stderr))));
        (out.status.code().unwrap(), value)
    }

    fn event(&self, id: &str, expect: &str, version: u64, holder: &str, kind: Value) {
        let (version, kind) = (version.to_string(), kind.to_string());
        let (code, out) = self.lc(
            &[
                "event",
                "bead",
                id,
                "--expect",
                expect,
                "--version",
                &version,
                "--actor",
                holder,
                "--kind",
                &kind,
            ],
            None,
        );
        assert_eq!(code, 0, "{id} {expect}: {out}");
    }

    fn version(&self, id: &str) -> u64 {
        let (_, shown) = self.lc(&["show", id], None);
        shown["bead"]["version"].as_str().unwrap().parse().unwrap()
    }

    fn state(&self, id: &str) -> String {
        let (_, shown) = self.lc(&["show", id], None);
        shown["bead"]["state"].as_str().unwrap().to_string()
    }

    /// A READY bead of the repository, claimed by `holder`.
    fn bead(&self, id: &str, holder: &str) {
        let (code, out) = self.lc(&["create-bead", id, "--repo", REPO, "--ready"], None);
        assert_eq!(code, 0, "{out}");
        self.claim(id, holder);
    }

    fn claim(&self, id: &str, holder: &str) {
        let v = self.version(id);
        let state = self.state(id);
        self.event(
            id,
            &state,
            v,
            holder,
            json!({"Claim": {"holder": holder, "lease_until": 4_102_444_800i64, "persona": "builder"}}),
        );
    }

    fn prepare(&self) -> Value {
        let (code, out) = self.lc(
            &[
                "submit-prepare",
                BEAD,
                "--tip",
                &self.tip(),
                "--actor",
                ACTOR,
            ],
            None,
        );
        assert_eq!((code, out["outcome"].as_str()), (0, Some("ready")), "{out}");
        out["preparation"].clone()
    }

    fn evidence(&self, check: &str, tree: &str, exit: i32) -> Value {
        json!({"check": check, "tree": tree, "exit": exit, "summary": format!("{check} says {exit}")})
    }

    fn apply(&self, prep: &Value, evidence: &[Value], attempt: &str, end: bool) -> (i32, Value) {
        let body = json!({"preparation": prep, "evidence": evidence}).to_string();
        let mut args = vec!["submit-apply", BEAD, "--attempt", attempt, "--actor", ACTOR];
        if end {
            args.push("--end-on-reject");
        }
        self.lc(&args, Some(&body))
    }

    fn submits_in_history(&self) -> usize {
        let (_, h) = self.lc(&["history", BEAD, "--machine", "bead"], None);
        h.as_array()
            .unwrap()
            .iter()
            .filter(|row| row["event"] == "Submit" && row["applied"] == true)
            .count()
    }
}

#[test_id(txqikwv)]
#[test]
fn applying_a_prepared_submit_twice_records_one_submit_and_answers_the_same_receipt() {
    let f = Fixture::new();
    let prep = f.prepare();
    let evidence = [f.evidence("lint", &f.tree("work"), 0)];
    let (code, first) = f.apply(&prep, &evidence, ATTEMPT, false);
    assert_eq!(
        (code, first["outcome"].as_str()),
        (0, Some("applied")),
        "{first}"
    );
    assert_eq!(first["receipt"]["tip"], f.tip());
    let (code, again) = f.apply(&prep, &evidence, ATTEMPT, false);
    assert_eq!((code, &again), (0, &first));
    assert_eq!(f.state(BEAD), "SUBMITTED");
    assert_eq!(f.submits_in_history(), 1);
}

#[test_id(t6ru0xc)]
#[test]
fn a_retaken_claim_an_advanced_landing_ref_or_a_moved_prerequisite_invalidates_and_records_nothing()
{
    let moved = |what: &str| -> (Fixture, Value, Value) {
        let f = Fixture::new();
        if what == "prerequisite" {
            f.bead("sp-b", ACTOR);
            let v = f.version("sp-b");
            f.event(
                "sp-b",
                "WORKING",
                v,
                ACTOR,
                json!({"Submit": {"tip": f.tip()}}),
            );
            let v = f.version(BEAD);
            f.event(
                BEAD,
                "WORKING",
                v,
                ACTOR,
                json!({"StackOn": {"stack": {"sp-b": f.tip()}, "stack_depth": 1, "stack_max_depth": 4}}),
            );
        }
        let prep = f.prepare();
        assert_eq!(
            what == "prerequisite",
            prep["observed"]["kept"]["sp-b"].is_object(),
            "{prep}"
        );
        let evidence = f.evidence("lint", &f.tree("work"), 0);
        match what {
            "holder" => {
                let (code, out) = f.lc(&["unclaim", BEAD, ACTOR], None);
                assert_eq!(code, 0, "{out}");
                f.claim(BEAD, "dwarf-2");
            }
            "prerequisite" => {
                let v = f.version("sp-b");
                let red = json!({"GateRed": {"tip": f.tip(), "reason": "suites-failed", "step": null, "message": null, "deny": null}});
                f.event("sp-b", "SUBMITTED", v, ACTOR, red);
            }
            _ => {
                testkit::git(&f.repo, &["checkout", "-q", "main"]);
                f.commit("seed: base moves", "more.txt", "more\n");
                testkit::git(&f.repo, &["checkout", "-q", "work"]);
            }
        }
        (f, prep, evidence)
    };
    for (what, named) in [
        ("holder", "holder"),
        ("base", "base"),
        ("prerequisite", "prerequisite sp-b"),
    ] {
        let (f, prep, evidence) = moved(what);
        let (code, out) = f.apply(&prep, &[evidence], ATTEMPT, false);
        assert_eq!(
            (code, out["outcome"].as_str(), out["moved"].as_str()),
            (4, Some("invalidated"), Some(named)),
            "{what}: {out}"
        );
        assert_eq!(f.submits_in_history(), 0, "{what}");
        if what == "prerequisite" {
            let (_, shown) = f.lc(&["show", BEAD], None);
            assert!(
                shown["bead"]["stack"].as_str().unwrap().contains("sp-b"),
                "{shown}"
            );
        }
    }
}

#[test_id(tl7mism)]
#[test]
fn evidence_for_another_tree_is_invalidated_naming_the_check_and_both_trees() {
    let f = Fixture::new();
    let prep = f.prepare();
    let other = {
        testkit::git(&f.repo, &["checkout", "-q", "-b", "elsewhere", "main"]);
        f.commit("sp-a: other bytes", "change.txt", "different\n");
        let tree = f.tree("HEAD");
        testkit::git(&f.repo, &["checkout", "-q", "work"]);
        tree
    };
    let (code, out) = f.apply(&prep, &[f.evidence("lint", &other, 0)], ATTEMPT, false);
    assert_eq!(
        (code, out["outcome"].as_str()),
        (4, Some("invalidated")),
        "{out}"
    );
    let message = out["message"].as_str().unwrap();
    assert!(
        message.contains("lint") && message.contains(&other) && message.contains(&f.tree("work")),
        "{message}"
    );
    assert_eq!(f.submits_in_history(), 0);
}

#[test_id(tyyh1kc)]
#[test]
fn a_failing_check_is_rejected_with_its_diagnostics_and_an_ending_apply_sends_the_item_to_rework() {
    let f = Fixture::new();
    let prep = f.prepare();
    let failing = f.evidence("unit-tests", &f.tree("work"), 1);
    let (code, out) = f.apply(&prep, std::slice::from_ref(&failing), ATTEMPT, false);
    assert_eq!(
        (code, out["outcome"].as_str()),
        (3, Some("rejected")),
        "{out}"
    );
    assert_eq!(out["diagnostics"][0]["check"], "unit-tests");
    assert_eq!(out["diagnostics"][0]["summary"], "unit-tests says 1");
    assert_eq!(f.state(BEAD), "WORKING", "the local mode keeps the claim");
    let (code, out) = f.apply(&prep, &[failing], "attempt-2", true);
    assert_eq!(
        (code, out["outcome"].as_str()),
        (3, Some("rejected")),
        "{out}"
    );
    assert_eq!(f.state(BEAD), "REWORK");
    let (_, history) = f.lc(&["history", BEAD, "--machine", "bead"], None);
    assert!(
        history.to_string().contains("unit-tests says 1"),
        "{history}"
    );
    let (code, again) = f.lc(&["submit-attempt", BEAD, "attempt-2"], None);
    assert_eq!(
        (code, again["outcome"].as_str()),
        (3, Some("rejected")),
        "{again}"
    );
}

#[test_id(tfi9qkj)]
#[test]
fn an_apply_whose_answer_was_dropped_is_answered_applied_by_its_attempt() {
    let f = Fixture::new();
    let prep = f.prepare();
    let (_, kept) = f.apply(
        &prep,
        &[f.evidence("lint", &f.tree("work"), 0)],
        ATTEMPT,
        false,
    );
    let (code, asked) = f.lc(&["submit-attempt", BEAD, ATTEMPT], None);
    assert_eq!(
        (code, asked["outcome"].as_str()),
        (0, Some("applied")),
        "{asked}"
    );
    assert_eq!(asked["receipt"], kept["receipt"]);
}

#[test_id(teqsrml)]
#[test]
fn a_store_that_cannot_be_opened_is_answered_unavailable() {
    let f = Fixture::new();
    let prep = f.prepare();
    std::fs::write(&f.w.store, b"not a store").unwrap();
    let (code, said) = f.apply(&prep, &[], ATTEMPT, false);
    assert_eq!(
        (code, said["outcome"].as_str()),
        (2, Some("unavailable")),
        "{said}"
    );
}

#[test_id(t4x7qfs)]
#[test]
fn a_branch_rule_or_a_state_refusal_is_a_rejected_preparation_and_an_unrecorded_attempt_is_unavailable(
) {
    let f = Fixture::new();
    f.commit("unrelated: names no bead", "other.txt", "other\n");
    let (code, out) = f.lc(
        &["submit-prepare", BEAD, "--tip", &f.tip(), "--actor", ACTOR],
        None,
    );
    assert_eq!(
        (code, out["outcome"].as_str()),
        (3, Some("rejected")),
        "{out}"
    );
    assert!(
        out["message"].as_str().unwrap().contains("name neither"),
        "{out}"
    );

    let (code, made) = f.lc(&["create-bead", "sp-c", "--repo", REPO, "--ready"], None);
    assert_eq!(code, 0, "{made}");
    let (code, out) = f.lc(
        &[
            "submit-prepare",
            "sp-c",
            "--tip",
            &f.tip(),
            "--actor",
            ACTOR,
        ],
        None,
    );
    assert_eq!(
        (code, out["outcome"].as_str()),
        (3, Some("rejected")),
        "{out}"
    );

    let (code, out) = f.lc(&["submit-attempt", BEAD, "never-applied"], None);
    assert_eq!(
        (code, out["outcome"].as_str()),
        (2, Some("unavailable")),
        "{out}"
    );
    assert!(
        out["message"].as_str().unwrap().contains("never-applied"),
        "{out}"
    );
}

#[test_id(t23m5qf)]
#[test]
fn through_a_service_a_submit_prepares_applies_replays_and_invalidates_as_direct_mode_does() {
    let (f, _server) = Fixture::served();
    let evidence = [f.evidence("lint", &f.tree("work"), 0)];
    let kept = f.prepare();
    assert_eq!(kept["tip"], f.tip());
    assert_eq!(kept["tree"], f.tree("work"));
    assert_eq!(kept["base"], testkit::git(&f.repo, &["rev-parse", "main"]));
    assert!(kept["observed"]["fence"].is_object(), "{kept}");

    let (code, out) = f.lc(&["unclaim", BEAD, ACTOR], None);
    assert_eq!(code, 0, "{out}");
    f.claim(BEAD, ACTOR);
    let (code, out) = f.apply(&kept, &evidence, "attempt-stale", false);
    assert_eq!(
        (code, out["outcome"].as_str()),
        (4, Some("invalidated")),
        "{out}"
    );
    assert_eq!(f.submits_in_history(), 0);

    let prep = f.prepare();
    let (code, first) = f.apply(&prep, &evidence, ATTEMPT, false);
    assert_eq!(
        (code, first["outcome"].as_str()),
        (0, Some("applied")),
        "{first}"
    );
    assert_eq!(f.state(BEAD), "SUBMITTED");
    let (code, again) = f.apply(&prep, &evidence, ATTEMPT, false);
    assert_eq!((code, &again), (0, &first));
    assert_eq!(f.submits_in_history(), 1);
}

#[test_id(tnjh57s)]
#[test]
fn a_service_that_does_not_answer_fails_the_prepare_naming_it_and_is_not_read_around() {
    let (f, server) = Fixture::served();
    drop(server);
    let (code, out) = f.lc(
        &["submit-prepare", BEAD, "--tip", &f.tip(), "--actor", ACTOR],
        None,
    );
    assert_eq!(code, 2, "{out}");
    let socket = f.w.socket.display().to_string();
    assert!(out.to_string().contains(&socket), "{out}");
}

#[test_id(tnlmqgo)]
#[test]
fn a_git_read_that_fails_is_answered_unavailable_with_gits_error_not_as_a_branch_refusal() {
    let f = Fixture::new();
    let base = testkit::git(&f.repo, &["rev-parse", "main"]);
    std::fs::remove_file(
        f.repo
            .join(format!(".git/objects/{}/{}", &base[..2], &base[2..])),
    )
    .unwrap();
    let (code, out) = f.lc(
        &["submit-prepare", BEAD, "--tip", &f.tip(), "--actor", ACTOR],
        None,
    );
    assert_eq!(
        (code, out["outcome"].as_str()),
        (2, Some("unavailable")),
        "{out}"
    );
    let message = out["message"].as_str().unwrap();
    assert!(
        message.contains("git merge-base main") && message.contains("fatal: "),
        "{message}"
    );
}

#[test_id(tt1v18b)]
#[test]
fn through_a_service_a_failing_check_that_ends_the_claim_is_recorded_and_sends_the_item_to_rework()
{
    let (f, _server) = Fixture::served();
    let prep = f.prepare();
    let failing = f.evidence("unit-tests", &f.tree("work"), 1);
    let (code, out) = f.apply(&prep, &[failing], ATTEMPT, true);
    assert_eq!(
        (code, out["outcome"].as_str()),
        (3, Some("rejected")),
        "{out}"
    );
    assert_eq!(out["diagnostics"][0]["summary"], "unit-tests says 1");
    assert_eq!(f.state(BEAD), "REWORK");
    let (code, again) = f.lc(&["submit-attempt", BEAD, ATTEMPT], None);
    assert_eq!(
        (code, again["outcome"].as_str()),
        (3, Some("rejected")),
        "{again}"
    );
}

impl Fixture {
    /// A landing on main that replaces `base.txt`, then the work branch soft-reset onto it.
    fn land_over_base(&self, subject: &str, body: &str) -> String {
        testkit::git(&self.repo, &["checkout", "-q", "main"]);
        let sha = self.commit(subject, "base.txt", body);
        testkit::git(&self.repo, &["checkout", "-q", "work"]);
        sha
    }

    /// The work branch holds `base.txt` as it was before any landing, on top of main.
    fn put_back_base(&self) {
        let start = testkit::git(&self.repo, &["rev-list", "--max-parents=0", "main"]);
        testkit::git(&self.repo, &["checkout", "-q", "-B", "work", "main"]);
        testkit::git(&self.repo, &["checkout", "-q", &start, "--", "base.txt"]);
        testkit::git(&self.repo, &["commit", "-q", "-m", "sp-a: undo"]);
    }

    fn refused(&self, extra: &[&str]) -> String {
        let (code, out) = self.prepared(extra);
        assert_eq!(
            (code, out["outcome"].as_str()),
            (3, Some("rejected")),
            "{out}"
        );
        out["message"].as_str().unwrap().to_string()
    }

    fn squash_onto_main(&self, subject: &str) {
        testkit::git(&self.repo, &["reset", "-q", "--soft", "main"]);
        testkit::git(&self.repo, &["commit", "-q", "-m", subject]);
    }

    fn prepared(&self, extra: &[&str]) -> (i32, Value) {
        let tip = self.tip();
        let mut args = vec!["submit-prepare", BEAD, "--tip", &tip, "--actor", ACTOR];
        args.extend_from_slice(extra);
        self.lc(&args, None)
    }
}

#[test_id(tpb1x0k)]
#[test]
fn a_branch_soft_reset_onto_an_advanced_landing_ref_is_refused_naming_the_files_and_landings() {
    let f = Fixture::new();
    let landing = f.land_over_base("sp-x: change base", "landed\n");
    f.squash_onto_main("sp-a: squashed");
    let (code, out) = f.prepared(&[]);
    assert_eq!(
        (code, out["outcome"].as_str()),
        (3, Some("rejected")),
        "{out}"
    );
    let msg = out["message"].as_str().unwrap();
    assert!(
        msg.contains("base.txt") && msg.contains(&landing[..10]),
        "{msg}"
    );
    assert!(msg.contains("Rebase onto main"), "{msg}");
    assert!(!msg.contains("rebase -i"), "{msg}");
}

#[test_id(t8d2m4c)]
#[test]
fn a_branch_whose_own_commits_change_a_file_on_an_unmoved_base_still_submits() {
    let f = Fixture::new();
    f.commit("sp-a: more", "base.txt", "mine\n");
    let (code, out) = f.prepared(&[]);
    assert_eq!((code, out["outcome"].as_str()), (0, Some("ready")), "{out}");
}

#[test_id(tq5n7zr)]
#[test]
fn a_put_back_tip_is_accepted_naming_the_landing_it_reverts_and_not_by_a_revert_message() {
    let f = Fixture::new();
    let landing = f.land_over_base("sp-x: change base", "landed\n");
    f.squash_onto_main("Revert \"sp-x: change base\"\n\nsp-a: undo it");
    let (code, out) = f.prepared(&[]);
    assert_eq!(
        (code, out["outcome"].as_str()),
        (3, Some("rejected")),
        "{out}"
    );
    let (code, out) = f.prepared(&["--reverts", &landing]);
    assert_eq!((code, out["outcome"].as_str()), (0, Some("ready")), "{out}");
    let (code, out) = f.prepared(&["--reverts", "main~1"]);
    assert_eq!(
        (code, out["outcome"].as_str()),
        (3, Some("rejected")),
        "{out}"
    );
    assert!(
        out["message"]
            .as_str()
            .unwrap()
            .contains("does not name all of those"),
        "{out}"
    );
}

#[test_id(t7ppcna)]
#[test]
fn naming_a_landing_merge_covers_the_commit_it_brought_in_and_the_refusal_gives_that_command() {
    let f = Fixture::new();
    testkit::git(&f.repo, &["checkout", "-q", "-b", "item", "main"]);
    let own = f.commit("sp-x: change base", "base.txt", "first\n");
    testkit::git(&f.repo, &["checkout", "-q", "main"]);
    testkit::git(&f.repo, &["merge", "-q", "--no-ff", "--no-commit", "item"]);
    let landing = f.commit("land sp-x", "base.txt", "amended\n");
    f.put_back_base();

    let msg = f.refused(&[]);
    let command = format!("`work submit --reverts {}`", &landing[..10]);
    assert!(msg.contains(&command), "{msg}");
    let msg = f.refused(&["--reverts", &own]);
    assert!(msg.contains(&command), "{msg}");
    let (code, out) = f.prepared(&["--reverts", &landing[..10]]);
    assert_eq!((code, out["outcome"].as_str()), (0, Some("ready")), "{out}");
}

#[test_id(t0gush9)]
#[test]
fn two_separate_landings_are_undone_only_when_both_are_named() {
    let f = Fixture::new();
    let first = f.land_over_base("sp-x: change base", "one\n");
    let second = f.land_over_base("sp-y: change base again", "two\n");
    f.put_back_base();

    let msg = f.refused(&[]);
    let command = format!(
        "`work submit --reverts {} --reverts {}`",
        &second[..10],
        &first[..10]
    );
    assert!(msg.contains(&command), "{msg}");
    for one in [&first, &second] {
        let msg = f.refused(&["--reverts", one]);
        assert!(msg.contains(&command), "{msg}");
    }
    let (code, out) = f.prepared(&["--reverts", &first, "--reverts", &second]);
    assert_eq!((code, out["outcome"].as_str()), (0, Some("ready")), "{out}");
}

#[test_id(tj6w3ye)]
#[test]
fn a_tip_that_conflicts_with_the_landing_ref_is_refused_at_submit_naming_the_files() {
    let f = Fixture::new();
    f.commit("sp-a: edit base", "base.txt", "mine\n");
    f.land_over_base("sp-x: change base", "landed\n");
    let (code, out) = f.prepared(&[]);
    assert_eq!(
        (code, out["outcome"].as_str()),
        (3, Some("rejected")),
        "{out}"
    );
    let msg = out["message"].as_str().unwrap();
    assert!(msg.contains("base.txt") && msg.contains("Rebase"), "{msg}");
}
