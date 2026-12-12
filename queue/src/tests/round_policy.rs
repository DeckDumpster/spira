//! A round of a repository with an operator-registered check policy is certified and landed
//! only on the registered round checks: the queue's real verbs over a real configuration
//! document, with the round VM as the stand-in the other round tests use.

use super::round::{batch_of, round_world};
use super::*;

const OWN_IMAGE: &str = "registry.example/own:1";

pub(super) struct Doc {
    pub(super) toml: PathBuf,
    pub(super) fixture: PathBuf,
}

fn policy_text(doc: &Doc, gate_argv: &str, round_argv: &str, fixture_digest: &str) -> String {
    format!(
        "[[check]]\nname = \"fast\"\nargv = [\"{gate_argv}\"]\nimage = \"img\"\n\
         [[round_check]]\nname = \"slow\"\nargv = [\"{round_argv}\"]\nimage = \"img\"\nfixtures = [\"data\"]\n\
         [[fixture]]\nname = \"data\"\npath = \"{}\"\nsha256 = \"{fixture_digest}\"\n",
        doc.fixture.display()
    )
}

pub(super) fn digest_of(doc: &Doc) -> String {
    spira_config::check_policy::digest_path(&doc.fixture).unwrap()
}

pub(super) fn register(t: &T, doc: &Doc, gate_argv: &str, round_argv: &str, fixture_digest: &str) {
    spira_config::repo_policy::set(
        "spira",
        "home",
        &policy_text(doc, gate_argv, round_argv, fixture_digest),
        &spira_config::repo_admin::Targets {
            map: None,
            toml: Some(doc.toml.clone()),
        },
    )
    .unwrap_or_else(|e| panic!("{e}\n{}", t.err()));
}

/// A queue.local round world whose repository has a registered policy.
pub(super) fn policy_world() -> (T, Doc) {
    let mut t = round_world();
    let toml = t.dir.join("operator.toml");
    fs::write(
        &toml,
        "[spira]\nid_prefix = \"sp\"\n[repo.spira]\npath = \"/srv/r\"\nmode = \"queue.local\"\nlanes = [\"plan\"]\n",
    )
    .unwrap();
    let fixture = t.dir.join("fixture-data");
    fs::write(&fixture, "corpus v1").unwrap();
    let doc = Doc { toml, fixture };
    register(&t, &doc, "true", "make-slow", &digest_of(&doc));
    t.lib.toml = Some(doc.toml.clone());
    (t, doc)
}

pub(super) fn open(t: &T, members: &str) -> String {
    assert_eq!(
        t.run(&["round", "open", "--members", members]),
        0,
        "{}",
        t.err()
    );
    batch_of(t)
}

fn declare_tree_testenv(t: &T, ci_entry: &str) {
    let rec = fs::read_to_string(t.qfile("round")).unwrap();
    let wt = rec
        .lines()
        .find_map(|l| l.strip_prefix("worktree="))
        .unwrap();
    let dir = PathBuf::from(wt).join(".spira");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("testenv.toml"),
        format!("ci_entry = \"{ci_entry}\"\nimage = \"{OWN_IMAGE}\"\n"),
    )
    .unwrap();
}

pub(super) fn certificate(t: &T) -> gate::cert::Cert {
    let p = gate::cert::path(&t.s().run.join("verdicts"), "spira", super::round::T_ROUND).unwrap();
    gate::cert::certifies(
        &fs::read_to_string(p).unwrap(),
        "spira",
        super::round::T_ROUND,
    )
    .unwrap()
}

pub(super) fn runs(t: &T, check: &str) -> usize {
    t.scripts
        .policy_runs
        .borrow()
        .get(check)
        .copied()
        .unwrap_or(0)
}

#[test_id(t0xq5x9)]
#[test]
fn a_check_pass_refused_by_round_vm_names_the_refusal_and_keeps_the_stderr() {
    let (t, _doc) = policy_world();
    let batch = open(&t, "sp-a");
    *t.scripts.policy_unjudged.borrow_mut() = Some(vec![]);
    *t.scripts.policy_unjudged_out.borrow_mut() = Some(super::round::refusing_vm());
    assert_eq!(t.run(&["round", "certify", &batch]), 4, "{}", t.err());
    super::round::assert_refusal_recorded(&t, &batch, &t.err());
}

#[test_id(tw1dxk7)]
#[test]
fn a_failing_round_check_is_red_whatever_the_member_declares_and_nothing_lands() {
    for declares in [true, false] {
        let (t, _doc) = policy_world();
        t.scripts.policy_rc.borrow_mut().insert("slow".into(), 1);
        *t.scripts.repo_testenv.borrow_mut() = RunOut {
            rc: 0,
            out: "the member's own ci_entry passes".into(),
            err: String::new(),
        };
        let batch = open(&t, "sp-a:ta,sp-b:tb");
        if declares {
            declare_tree_testenv(&t, "true");
        }
        assert_eq!(t.run(&["round", "certify", &batch]), 1, "{}", t.err());
        assert!(t.out().contains("red=slow"), "{}", t.out());
        assert!(
            t.out()
                .lines()
                .any(|l| l.starts_with("red-output=") && l.ends_with("check.slow.out")),
            "{}",
            t.out()
        );
        assert!(
            !t.scripts
                .calls
                .borrow()
                .iter()
                .any(|c| c.starts_with("repo-round-vm ")),
            "the tree's declaration is never run: {:?}",
            t.scripts.calls.borrow()
        );
        assert!(
            !gate::cert::path(&t.s().run.join("verdicts"), "spira", super::round::T_ROUND)
                .unwrap()
                .exists()
        );
        assert_eq!(t.run(&["round", "land", &batch]), 1);
        assert_eq!(t.landed_ref().as_deref(), Some("b0"), "declares={declares}");
    }
}

#[test_id(t3vmyw5)]
#[test]
fn the_slow_round_check_runs_once_in_the_round_and_the_round_lands_without_an_attest() {
    let (t, doc) = policy_world();
    let batch = open(&t, "sp-a:ta,sp-b:tb");
    assert_eq!(t.run(&["round", "certify", &batch]), 0, "{}", t.err());
    assert_eq!(runs(&t, "slow"), 1);
    assert_eq!(
        runs(&t, "fast"),
        0,
        "a gate check is not run by the round unless it is a round check"
    );
    let calls = t.scripts.calls.borrow().clone();
    assert!(
        calls
            .iter()
            .any(|c| c.starts_with("policy-round-vm ") && c.contains("checks=slow fixtures=data")),
        "{calls:?}"
    );
    let cert = certificate(&t);
    let p = spira_config::check_policy::read_in(&doc.toml, "spira")
        .unwrap()
        .unwrap();
    assert_eq!(cert.policy, p.round_identity());
    assert_eq!(cert.fixtures, vec![("data".to_string(), digest_of(&doc))]);
    assert_eq!(cert.suites, p.round_check_record().join(","));
    assert_eq!(cert.rev, "merged-tb");
    assert_eq!(t.run(&["round", "land", &batch]), 0, "{}", t.err());
    assert_eq!(t.landed_ref().as_deref(), Some("merged-tb"));
    assert_eq!(runs(&t, "slow"), 1, "landing earned nothing again");
}

#[test_id(tndnqq6)]
#[test]
fn a_green_round_lands_only_under_the_round_checks_and_fixture_digests_in_force() {
    let (t, doc) = policy_world();
    let batch = open(&t, "sp-a:ta,sp-b:tb");
    assert_eq!(t.run(&["round", "certify", &batch]), 0, "{}", t.err());
    let good = digest_of(&doc);

    // A change to the gate checks alone does not stop the landing: it does not move the round identity.
    register(&t, &doc, "true --changed", "make-slow", &good);
    let head = [
        "land-local",
        "--head",
        "merged-tb",
        "--members",
        "sp-a:ta,sp-b:tb",
    ];
    let _ = fs::remove_file(t.qfile("round"));
    assert_eq!(t.run(&head), 0, "{}", t.err());
    assert_eq!(t.landed_ref().as_deref(), Some("merged-tb"));

    for (what, gate_argv, round_argv, digest) in [
        ("round check slow", "true", "make-other", good.clone()),
        ("fixture data", "true", "make-slow", "1".repeat(64)),
    ] {
        let (t, doc) = policy_world();
        let batch = open(&t, "sp-a:ta,sp-b:tb");
        assert_eq!(t.run(&["round", "certify", &batch]), 0, "{}", t.err());
        register(&t, &doc, gate_argv, round_argv, &digest);
        t.io.err.borrow_mut().clear();
        assert_eq!(t.run(&["round", "land", &batch]), 1, "{what}");
        assert!(t.err().contains(what), "{what}: {}", t.err());
        assert_eq!(t.landed_ref().as_deref(), Some("b0"));
        t.io.err.borrow_mut().clear();
        let record = fs::read_to_string(t.qfile("round")).unwrap();
        let _ = fs::remove_file(t.qfile("round"));
        assert_eq!(t.run(&head), 1, "{what}: land-local");
        assert!(
            t.err().contains(what) && t.err().contains("refused, nothing changed"),
            "{what}: {}",
            t.err()
        );
        assert_eq!(t.landed_ref().as_deref(), Some("b0"));
        fs::write(t.qfile("round"), record).unwrap();
        if digest == good {
            continue;
        }
        // the fixture on the host still holds what was registered: restore it so the pass can run
        register(&t, &doc, gate_argv, round_argv, &good);
        assert_eq!(t.run(&["round", "certify", &batch]), 0, "{}", t.err());
        assert_eq!(t.run(&["round", "land", &batch]), 0, "{}", t.err());
    }

    // A head with a different tree is not the tree the pass certified.
    let (t, _doc) = policy_world();
    let batch = open(&t, "sp-a:ta,sp-b:tb");
    assert_eq!(t.run(&["round", "certify", &batch]), 0, "{}", t.err());
    t.git.trees.borrow_mut().insert(
        "merged-tb".into(),
        "4444444444444444444444444444444444444444".into(),
    );
    let _ = fs::remove_file(t.qfile("round"));
    assert_eq!(t.run(&head), 1);
    assert!(t.err().contains("no round GREEN"), "{}", t.err());
}

#[test_id(tzeoume)]
#[test]
fn a_changed_round_check_makes_certify_run_the_current_checks_on_the_green_round_and_it_lands() {
    let (t, doc) = policy_world();
    let batch = open(&t, "sp-a:ta,sp-b:tb");
    assert_eq!(t.run(&["round", "certify", &batch]), 0, "{}", t.err());
    register(&t, &doc, "true", "make-other", &digest_of(&doc));
    assert_eq!(t.run(&["round", "land", &batch]), 1);
    assert!(t.err().contains("round check slow"), "{}", t.err());
    assert!(
        t.err().contains("queue round certify"),
        "the refusal names its exit: {}",
        t.err()
    );
    assert_eq!(t.run(&["round", "certify", &batch]), 0, "{}", t.err());
    assert_eq!(
        runs(&t, "slow"),
        2,
        "the current round checks ran on the green round"
    );
    assert_eq!(t.run(&["round", "land", &batch]), 0, "{}", t.err());
    assert_eq!(t.landed_ref().as_deref(), Some("merged-tb"));
}

#[test_id(tpzegzg)]
#[test]
fn a_certify_of_a_green_round_under_the_checks_in_force_earns_nothing_again() {
    let (t, _doc) = policy_world();
    let batch = open(&t, "sp-a:ta,sp-b:tb");
    assert_eq!(t.run(&["round", "certify", &batch]), 0, "{}", t.err());
    assert_eq!(t.run(&["round", "certify", &batch]), 0, "{}", t.err());
    assert_eq!(runs(&t, "slow"), 1);
}

#[test_id(t6ztnbd)]
#[test]
fn attest_with_ran_alone_is_refused_until_a_pass_of_the_round_checks_is_recorded() {
    let (t, _doc) = policy_world();
    let batch = open(&t, "sp-a:ta,sp-b:tb");
    let attest = [
        "round",
        "certify",
        &batch,
        "--attest",
        "merged-tb",
        "--ran",
        "3",
    ];
    assert_eq!(t.run(&attest), 1);
    let e = t.err();
    assert!(
        e.contains("--ran alone is no evidence")
            && e.contains(&format!("queue round certify {batch}")),
        "{e}"
    );
    assert!(
        !gate::cert::path(&t.s().run.join("verdicts"), "spira", super::round::T_ROUND)
            .unwrap()
            .exists()
    );
    assert_eq!(t.run(&["round", "certify", &batch]), 0, "{}", t.err());
    assert_eq!(runs(&t, "slow"), 1);
}

#[test_id(t1la6t0)]
#[test]
fn a_fixture_of_another_digest_is_a_pass_with_no_verdict_and_no_member_is_ejected() {
    let (t, doc) = policy_world();
    let batch = open(&t, "sp-a:ta,sp-b:tb");
    fs::write(&doc.fixture, "corpus v2").unwrap();
    let rc = t.run(&["round", "certify", &batch]);
    assert_ne!(rc, 0);
    assert!(
        t.err().contains("fixture data") && t.err().contains("no check ran"),
        "{}",
        t.err()
    );
    assert_eq!(runs(&t, "slow"), 0, "no check started");
    assert!(!t.lc.has("eject-member") && !t.lib.has("bead_reopen"));
    assert!(t.out().contains("fault="), "{}", t.out());
    assert!(
        !gate::cert::path(&t.s().run.join("verdicts"), "spira", super::round::T_ROUND)
            .unwrap()
            .exists()
    );
}

#[test_id(tzrcgot)]
#[test]
fn a_member_ejected_on_a_round_check_red_is_gated_next_by_the_gate_checks_only() {
    let (t, _doc) = policy_world();
    t.scripts.policy_rc.borrow_mut().insert("slow".into(), 1);
    let batch = open(&t, "sp-a:ta,sp-b:tb");
    assert_eq!(t.run(&["round", "certify", &batch]), 1);
    let eject = |suites: &str| {
        t.run(&[
            "round",
            "eject",
            &batch,
            "sp-b",
            "--reason",
            "red",
            "--no-rebuild",
            "--red",
            "--suites",
            suites,
        ])
    };
    assert_eq!(eject("nothing-registered"), 1);
    assert!(
        t.err().contains("gate checks: fast") && t.err().contains("round checks: slow"),
        "{}",
        t.err()
    );
    assert_eq!(eject("slow"), 0, "{}", t.err());
    assert!(
        t.lib.has("bead_reopen sp-b eject-red "),
        "the round check is never forced into a gate: {:?}",
        t.lib.calls.borrow()
    );
    assert!(!t.lib.has("bead_reopen sp-b eject-red slow"));
}

#[test_id(t5mlcju)]
#[test]
fn a_staged_pass_is_attested_at_promotion_only_while_its_identity_is_in_force() {
    for changed in [false, true] {
        let (mut t, doc) = policy_world();
        let toml = doc.toml.clone();
        t.lib.toml = Some(toml);
        let n = open(&t, "sp-a:ta");
        assert_eq!(t.run(&["round", "certify", &n]), 0, "{}", t.err());
        t.lc.batch_states
            .borrow_mut()
            .insert(n.clone(), ("GREEN".into(), "5".into()));
        t.git.ancestor("ta", "merged-ta");
        t.git.ancestor("merged-ta", "merged-tb");
        t.git.trees.borrow_mut().insert(
            "merged-tb".into(),
            "5555555555555555555555555555555555555555".into(),
        );
        t.io.out.borrow_mut().clear();
        assert_eq!(
            t.run(&[
                "round",
                "stage",
                "--members",
                "sp-b:tb",
                "--name",
                "spira-staged"
            ]),
            0,
            "{}",
            t.err()
        );
        assert_eq!(t.run(&["round", "stage-test"]), 0, "{}", t.err());
        assert_eq!(
            runs(&t, "slow"),
            2,
            "the open round's pass and the staged pass"
        );
        assert_eq!(t.run(&["round", "land", &n]), 0, "{}", t.err());
        t.lc.batch_states
            .borrow_mut()
            .insert(n.clone(), ("LANDED".into(), "9".into()));
        t.lc.batch_states
            .borrow_mut()
            .insert("spira-staged".into(), ("CI_RUNNING".into(), "2".into()));
        if changed {
            register(&t, &doc, "true", "make-other", &digest_of(&doc));
        }
        t.io.out.borrow_mut().clear();
        assert_eq!(t.run(&["round", "promote"]), 0, "{}", t.err());
        assert!(
            t.out().contains(&format!("\"attested\":{}", !changed)),
            "changed={changed}: {}{}",
            t.out(),
            t.err()
        );
        if changed {
            assert!(t.out().contains("gets a pass of its own"), "{}", t.out());
        }
    }
}

#[test_id(tvp48ro)]
#[test]
fn a_policy_with_no_round_checks_leaves_the_rounds_of_the_repository_as_they_were() {
    let mut t = round_world();
    let toml = t.dir.join("operator.toml");
    fs::write(
        &toml,
        "[spira]\nid_prefix = \"sp\"\n[repo.spira]\npath = \"/srv/r\"\nmode = \"push\"\nlanes = [\"plan\"]\n",
    )
    .unwrap();
    spira_config::repo_policy::set(
        "spira",
        "home",
        "[[check]]\nname = \"fast\"\nargv = [\"true\"]\nimage = \"img\"\n",
        &spira_config::repo_admin::Targets {
            map: None,
            toml: Some(toml.clone()),
        },
    )
    .unwrap();
    t.lib.toml = Some(toml);
    *t.scripts.round_vm_results.borrow_mut() = vec![("test-a.sh".into(), "ok 3 1 fp p e 0".into())];
    let batch = open(&t, "sp-a:ta,sp-b:tb");
    assert_eq!(t.run(&["round", "certify", &batch]), 0, "{}", t.err());
    assert_eq!(runs(&t, "fast"), 0);
    assert!(t
        .scripts
        .calls
        .borrow()
        .iter()
        .any(|c| c.starts_with("round-vm ")));
    assert_eq!(t.run(&["round", "land", &batch]), 0, "{}", t.err());
}

#[test_id(t78si6u)]
#[test]
fn a_round_check_that_left_no_verdict_charges_only_the_suspect_whose_diff_reaches_its_reported_inputs(
) {
    let (t, _doc) = policy_world();
    t.lc_row("sp-d", "CERTIFIED", "td", 100);
    t.git.ancestor("td", "merged-tc");
    let batch = open(&t, "sp-a:ta,sp-b:tb,sp-c:tc,sp-d:td");
    super::round::seed_faulted_pass(&t, "sp-a,sp-b");
    super::round::member_changes(&t, "round", "ta", &["round-vm/src/run.rs"]);
    super::round::member_changes(&t, "round", "tb", &["spira/container-client.sh"]);
    *t.scripts.policy_unjudged.borrow_mut() = Some(vec![(
        "step-inputs.jsonl".into(),
        super::round::METRICS_READY_INPUTS.into(),
    )]);

    assert_eq!(t.run(&["round", "certify", &batch]), 4, "{}", t.err());

    assert!(
        t.lib.has("bead_reopen sp-b eject-red"),
        "{:?} {}",
        t.lib.calls.borrow(),
        t.err()
    );
    for kept in ["sp-a", "sp-c", "sp-d"] {
        assert!(!t.lib.has(&format!("bead_reopen {kept}")), "{kept}");
    }
}

const PINNED: &str =
    "registry.example/check@sha256:1111111111111111111111111111111111111111111111111111111111111111";

/// Registers the world's policy on a digest-pinned image, under the offline profile or without it.
pub(super) fn register_pinned(t: &T, doc: &Doc, profiled: bool) {
    let text = policy_text(doc, "true", "make-slow", &digest_of(doc))
        .replace("image = \"img\"", &format!("image = \"{PINNED}\""));
    let profile = if profiled {
        "isolation = \"offline\"\n"
    } else {
        ""
    };
    spira_config::repo_policy::set(
        "spira",
        "home",
        &format!("{profile}{text}"),
        &spira_config::repo_admin::Targets {
            map: None,
            toml: Some(doc.toml.clone()),
        },
    )
    .unwrap_or_else(|e| panic!("{e}\n{}", t.err()));
}

#[test_id(t1w1223)]
#[test]
fn a_profiled_round_refused_where_it_runs_is_no_verdict_and_no_member_is_ejected() {
    use spira_config::check_policy::{FIXTURES_REFUSED, ISOLATION_REFUSED};
    for (file, cause) in [
        (
            ISOLATION_REFUSED,
            "the image is not on the host under its digest",
        ),
        (ISOLATION_REFUSED, "this podman is not rootless"),
        (FIXTURES_REFUSED, "fixture data: absent at the executor"),
    ] {
        let (t, doc) = policy_world();
        register_pinned(&t, &doc, true);
        t.lc_row("sp-d", "CERTIFIED", "td", 100);
        t.git.ancestor("td", "merged-tc");
        let batch = open(&t, "sp-a:ta,sp-b:tb,sp-c:tc,sp-d:td");
        super::round::seed_faulted_pass(&t, "sp-a,sp-b");
        super::round::member_changes(&t, "round", "ta", &["round-vm/src/run.rs"]);
        super::round::member_changes(&t, "round", "tb", &["spira/container-client.sh"]);
        *t.scripts.policy_unjudged.borrow_mut() = Some(vec![
            (file.into(), format!("round-vm: {cause}\n")),
            (
                "step-inputs.jsonl".into(),
                super::round::METRICS_READY_INPUTS.into(),
            ),
        ]);
        *t.scripts.policy_unjudged_out.borrow_mut() = Some(super::round::refusing_vm());

        assert_ne!(t.run(&["round", "certify", &batch]), 0, "{}", t.err());

        assert!(
            t.err().contains(cause) && t.err().contains("no check ran"),
            "{}",
            t.err()
        );
        assert!(
            !t.lc.has("eject-member") && !t.lib.has("bead_reopen"),
            "{:?}",
            t.lib.calls.borrow()
        );
        assert!(t.out().contains("fault="), "{}", t.out());
        assert!(
            !gate::cert::path(&t.s().run.join("verdicts"), "spira", super::round::T_ROUND)
                .unwrap()
                .exists()
        );
    }
}

#[test_id(tkaf5ub)]
#[test]
fn a_changed_isolation_profile_makes_certify_run_the_checks_again_on_the_green_round_and_it_lands()
{
    let (t, doc) = policy_world();
    register_pinned(&t, &doc, false);
    let batch = open(&t, "sp-a:ta,sp-b:tb");
    assert_eq!(t.run(&["round", "certify", &batch]), 0, "{}", t.err());
    register_pinned(&t, &doc, true);
    assert_eq!(t.run(&["round", "land", &batch]), 1);
    assert!(t.err().contains("queue round certify"), "{}", t.err());
    assert_eq!(t.run(&["round", "certify", &batch]), 0, "{}", t.err());
    assert_eq!(runs(&t, "slow"), 2);
    assert_eq!(t.run(&["round", "land", &batch]), 0, "{}", t.err());
    assert_eq!(t.landed_ref().as_deref(), Some("merged-tb"));
}
