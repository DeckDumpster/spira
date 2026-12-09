//! What only a real git can say: merge results, pathspec and diff filters, ref globs, and a
//! round tree a live process holds. The decisions made from git's answers are unit tests on
//! `gitport::FakeGit`.

#[macro_use]
extern crate spira_test_id;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use batcher::core::Member;
use batcher::drive::RoundRunner;
use batcher_cut::io::{self, lifecycle_tests_env, Cause, Land, LeftOut, Repo};
use batcher_cut::vm::VmRunner;

const CONFIG_DELTA_DIR: &str = "spira/config-delta.d";

fn init(d: &Path) {
    fs::create_dir_all(d).unwrap();
    testkit::git(d, &["init", "-q", "-b", "main"]);
}

fn commit(d: &Path, msg: &str) -> String {
    testkit::git(d, &["add", "-A"]);
    testkit::git(d, &["commit", "-q", "--allow-empty", "-m", msg]);
    testkit::git(d, &["rev-parse", "HEAD"])
}

/// A branch off `main` holding `files`, left checked out on `main`.
fn branch(d: &Path, name: &str, files: &[(&str, &str)]) -> String {
    testkit::git(d, &["checkout", "-q", "-b", name, "main"]);
    for (path, text) in files {
        fs::create_dir_all(d.join(path).parent().unwrap()).unwrap();
        fs::write(d.join(path), text).unwrap();
    }
    let tip = commit(d, name);
    testkit::git(d, &["checkout", "-q", "main"]);
    tip
}

fn repo(d: &Path) -> Repo {
    Repo {
        name: "alpha".into(),
        path: d.to_path_buf(),
        base: "main".into(),
        forge: PathBuf::new(),
        land: Land::Local,
    }
}

fn member(id: &str, tip: &str) -> Member {
    Member {
        id: id.into(),
        tip: tip.into(),
        title: String::new(),
        priority: None,
        express: false,
        base_fix: false,
        certified_at: 0,
        stack: Default::default(),
        blocked_by: vec![],
        provisional: false,
        entangled: vec![],
    }
}

fn fragment(id: &str, key: &str) -> (String, String) {
    (
        format!("{CONFIG_DELTA_DIR}/{id}.toml"),
        format!("removed = [\"{key}\"]\n"),
    )
}

/// A base delta file and one branch per `(id, key)`, each retiring its key in its own fragment.
fn fragment_branches(d: &Path, keys: &[(&str, &str)]) -> (String, Vec<String>) {
    init(d);
    fs::create_dir_all(d.join("spira")).unwrap();
    fs::write(d.join(io::CONFIG_DELTA), "[spira]\nk = 1\n").unwrap();
    let base = commit(d, "base");
    let tips = keys
        .iter()
        .map(|(id, key)| {
            let (path, text) = fragment(id, key);
            branch(d, id, &[(&path, &text)])
        })
        .collect();
    (base, tips)
}

/// A base delta file whose two members each add a `removed` line far enough apart to merge clean.
fn removed_line_branches(d: &Path) -> (String, String, String) {
    init(d);
    fs::create_dir_all(d.join("spira")).unwrap();
    let delta = |head: &str, tail: &str| {
        format!("# head\n{head}\n\n\n\n\n\n# tail\n{tail}\n[spira]\nk = 1\n")
    };
    fs::write(d.join(io::CONFIG_DELTA), delta("", "")).unwrap();
    let base = commit(d, "base");
    let a = branch(
        d,
        "a",
        &[(io::CONFIG_DELTA, &delta("removed = [\"x\"]", ""))],
    );
    let b = branch(
        d,
        "b",
        &[(io::CONFIG_DELTA, &delta("", "removed = [\"y\"]"))],
    );
    (base, a, b)
}

#[test_id(tr6rj5n)]
#[test]
fn two_clean_merged_removed_lines_are_a_delta_that_does_not_parse_and_one_alone_is_not() {
    let _env = testkit::env_read();
    let root = testkit::TempDir::new("config-delta-merge");
    let d = root.path();
    let (_, a, b) = removed_line_branches(d);
    let repo = repo(d);
    let parses = |rev: &str| {
        io::file_at(&repo, rev, io::CONFIG_DELTA)
            .is_none_or(|t| spira_config::delta_added(&t).is_ok())
    };
    assert!(parses(&a) && parses(&b), "each member alone parses");
    testkit::git(d, &["checkout", "-q", "a"]);
    testkit::git(d, &["merge", "-q", "--no-edit", &b]);
    assert!(
        !parses("HEAD"),
        "git merged both lines without a conflict, and the result is not TOML"
    );
}

/// A probe tree is built as the round tree is, fold included: a red that reads the fold cannot
/// rerun green on a tree without it.
#[test_id(tut8cm9)]
#[test]
fn a_probe_tree_of_the_full_membership_folds_the_fragments_as_the_round_tree_does() {
    let _env = testkit::env_read();
    let d = testkit::TempDir::new("vm-probe-fold");
    let env = lifecycle_tests_env(d.path());
    let repo = repo(&d.path().join("repo"));
    let (base, tips) = fragment_branches(&repo.path, &[("sp-a", "spira.x"), ("sp-b", "spira.y")]);
    let (ma, mb) = (member("sp-a", &tips[0]), member("sp-b", &tips[1]));
    let mut run = VmRunner::new(&env, &repo, &repo.path, &base, "r1", BTreeMap::new()).unwrap();
    run.set_members(&[ma.clone(), mb.clone()]);
    run.filter_green_in("fence-none", &[], &[ma, mb]);
    let probe = "spira/batcher-attr/alpha-r1-b1";
    let fragments = testkit::git(
        &repo.path,
        &[
            "ls-tree",
            "--name-only",
            &tips[0],
            &format!("{CONFIG_DELTA_DIR}/"),
        ],
    );
    assert!(
        !fragments.is_empty(),
        "positive control: a member's tip carries its fragment"
    );
    assert_eq!(
        testkit::git(
            &repo.path,
            &[
                "ls-tree",
                "--name-only",
                probe,
                &format!("{CONFIG_DELTA_DIR}/")
            ]
        ),
        "",
        "the probe tree's fragments are folded away"
    );
    let folded = testkit::git(
        &repo.path,
        &["show", &format!("{probe}:{}", io::CONFIG_DELTA)],
    );
    assert!(
        folded.contains("spira.x") && folded.contains("spira.y"),
        "{folded}"
    );
}

/// A probe tree carries the round's integration fix: a red that reads the fixed tree cannot
/// rerun green on a tree without it.
#[test_id(th1d6zg)]
#[test]
fn a_probe_tree_of_the_full_membership_carries_the_integration_fix_as_the_round_tree_does() {
    let _env = testkit::env_read();
    let d = testkit::TempDir::new("vm-probe-integration-fix");
    let env = lifecycle_tests_env(d.path());
    let repo = repo(&d.path().join("repo"));
    init(&repo.path);
    testkit::git(&repo.path, &["config", "core.filemode", "true"]);
    let base = commit(&repo.path, "base");
    let tip = branch(&repo.path, "sp-a", &[("spira/new.sh", "true\n")]);
    let ma = member("sp-a", &tip);
    let mut run = VmRunner::new(&env, &repo, &repo.path, &base, "r1", BTreeMap::new()).unwrap();
    run.set_members(std::slice::from_ref(&ma));
    run.filter_green_in("fence-none", &[], &[ma]);
    let mode = |rev: &str| testkit::git(&repo.path, &["ls-tree", rev, "spira/new.sh"]);
    assert!(
        mode(&tip).starts_with("100644"),
        "positive control: the member adds its script unexecutable: {}",
        mode(&tip)
    );
    let probe = mode("spira/batcher-attr/alpha-r1-b1");
    assert!(
        probe.starts_with("100755"),
        "the probe tree's new script is made executable: {probe}"
    );
}

#[test_id(t88iwrx)]
#[test]
fn a_tip_adds_only_the_file_it_creates_not_one_it_edits() {
    let _env = testkit::env_read();
    let root = testkit::TempDir::new("adds-path");
    let d = root.path();
    init(d);
    fs::create_dir_all(d.join("spira")).unwrap();
    fs::write(d.join("spira/test-old.sh"), "a\n").unwrap();
    let base = commit(d, "base");
    fs::write(d.join("spira/test-new.sh"), "b\n").unwrap();
    fs::write(d.join("spira/test-old.sh"), "c\n").unwrap();
    let tip = commit(d, "tip");
    assert!(io::adds_path(d, &base, &tip, "spira/test-new.sh"));
    assert!(!io::adds_path(d, &base, &tip, "spira/test-old.sh"));
    assert!(!io::adds_path(d, &base, "no-such-ref", "spira/test-new.sh"));
}

#[test_id(tnjh7bv)]
#[test]
fn a_moved_file_lists_its_old_path_among_the_checked_changes() {
    let _env = testkit::env_read();
    let root = testkit::TempDir::new("batcher-cut-moved-path");
    let d = root.path();
    init(d);
    fs::create_dir_all(d.join("spira")).unwrap();
    fs::write(d.join("spira/fence.sh"), "echo fence\n".repeat(20)).unwrap();
    let base = commit(d, "base");
    testkit::git(d, &["mv", "spira/fence.sh", "elsewhere.sh"]);
    let tip = commit(d, "move");
    let repo = repo(d);
    assert_eq!(
        io::changed_paths_checked(&repo, &base, &tip).unwrap(),
        ["elsewhere.sh", "spira/fence.sh"]
    );
    assert_eq!(
        io::changed_paths(&repo, &base, &tip),
        ["elsewhere.sh"],
        "positive control: git does see a rename here"
    );
}

#[test_id(t8fjfud)]
#[test]
fn reaping_takes_only_this_repositorys_attribution_branches() {
    let _env = testkit::env_read();
    let t = testkit::TempDir::new("batcher-cut-reap-attr");
    let d = t.path();
    init(d);
    commit(d, "base");
    for b in [
        "spira/batcher-attr/r-1-b1",
        "spira/batcher-attr/r-1",
        "spira/batcher-attr/other-1",
    ] {
        testkit::git(d, &["branch", b]);
    }
    let repo = Repo {
        name: "r".into(),
        ..repo(d)
    };
    io::reap_attribution_branches("batcher", &repo);
    assert_eq!(
        testkit::git(
            d,
            &[
                "for-each-ref",
                "--format=%(refname:short)",
                "refs/heads/spira/"
            ]
        ),
        "spira/batcher-attr/other-1"
    );
}

/// The round tree as a cut builds it: reset, one merge per member, the fragments folded.
#[test_id(t2aasbj)]
#[test]
fn a_rebuilt_round_tree_folds_the_members_fragments_once_into_a_clean_commit() {
    let _env = testkit::env_read();
    let root = testkit::TempDir::new("batcher-cut-fold-real");
    let r = root.path().join("repo");
    let (base, tips) = fragment_branches(&r, &[("sp-a", "spira.x"), ("sp-b", "spira.y")]);
    let env = lifecycle_tests_env(root.path());
    let repo = repo(&r);
    let members = [member("sp-a", &tips[0]), member("sp-b", &tips[1])];
    let wt = root.path().join("wt");
    for _ in 0..2 {
        io::worktree_reset(&repo, &wt, &base).unwrap();
        for m in &members {
            assert_eq!(
                io::merge_member(&env, &wt, &m.id, &m.tip),
                batcher::core::MergeResult::Ok
            );
        }
        let head = io::fold_config_delta(&env, &wt, &members)
            .unwrap()
            .expect("a fold commit");
        assert_eq!(io::head_of(&wt).unwrap(), head);
    }
    assert_eq!(
        testkit::git(&wt, &["status", "--porcelain"]),
        "",
        "the fold is committed, not left dirty"
    );
    assert!(testkit::git(&wt, &["log", "-1", "--format=%B"]).contains("Members: sp-a sp-b"));
    assert_eq!(
        testkit::git(&wt, &["rev-list", "--count", &format!("{base}..HEAD")]),
        "5",
        "two members, two merges, one fold"
    );
    let text = fs::read_to_string(wt.join(io::CONFIG_DELTA)).unwrap();
    assert!(
        text.contains("spira.x") && text.contains("spira.y"),
        "{text}"
    );
}

#[test_id(td85qow)]
#[test]
fn a_member_whose_branch_only_rebased_has_not_moved_and_one_with_a_new_patch_has() {
    let _env = testkit::env_read();
    let root = testkit::TempDir::new("moved-members");
    let d = root.path();
    init(d);
    commit(d, "base");
    let rebased = branch(d, "spira/sp-a", &[("a.txt", "a\n")]);
    let changed = branch(d, "spira/sp-b", &[("b.txt", "b\n")]);
    fs::write(d.join("main.txt"), "moved\n").unwrap();
    let base = commit(d, "main moves");
    testkit::git(d, &["checkout", "-q", "spira/sp-a"]);
    testkit::git(d, &["rebase", "-q", "main"]);
    testkit::git(d, &["checkout", "-q", "spira/sp-b"]);
    fs::write(d.join("b.txt"), "b, amended\n").unwrap();
    commit(d, "amend");
    testkit::git(d, &["checkout", "-q", "main"]);
    let members = [member("sp-a", &rebased), member("sp-b", &changed)];
    assert_eq!(io::moved_members(&repo(d), &base, &members), ["sp-b"]);
}

#[test_id(thujrtx)]
#[test]
fn the_integration_fix_commit_takes_its_message_from_stdin() {
    let _env = testkit::env_read();
    let root = testkit::TempDir::new("integration-fix-message");
    let d = root.path();
    init(d);
    testkit::git(d, &["config", "core.filemode", "true"]);
    let base = commit(d, "base");
    fs::create_dir_all(d.join("spira")).unwrap();
    fs::write(d.join("spira/new.sh"), "true\n").unwrap();
    commit(d, "add a script");
    let env = lifecycle_tests_env(d);
    let (fixes, sha) = io::integration_fix(&env, d, &base, &[member("sp-a", &base)]).unwrap();
    assert_eq!(fixes, ["chmod +x new scripts"]);
    assert_eq!(sha, Some(testkit::git(d, &["rev-parse", "HEAD"])));
    let want = batcher::core::integration_fix_message(&fixes, &["sp-a".to_string()]);
    assert_eq!(
        testkit::git(d, &["log", "-1", "--format=%B"]).trim(),
        want.trim()
    );
}

const LIST: &str = "fn a() {\n}\n\nconst ALL: &[&str] = &[\n    \"one\",\n    \"two\",\n];\n";

fn list_with(extra: &str) -> String {
    LIST.replace(
        "    \"two\",\n",
        &format!("    \"two\",\n    \"{extra}\",\n"),
    )
}

fn cut_tree(d: &Path) -> PathBuf {
    let wt = d.join("cut-tree");
    testkit::git(
        d,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            wt.to_str().unwrap(),
            "main",
        ],
    );
    wt
}

#[test_id(t4k1fzq)]
#[test]
fn a_member_whose_insertion_conflicts_with_the_base_is_merged_at_its_resolution_and_a_rebuild_merges_it_again(
) {
    let _env = testkit::env_read();
    let root = testkit::TempDir::new("cut-resolves-base");
    let d = root.path().join("repo");
    init(&d);
    fs::write(d.join("list.rs"), LIST).unwrap();
    commit(&d, "base");
    let tip = branch(&d, "mine", &[("list.rs", &list_with("mine"))]);
    fs::write(d.join("list.rs"), list_with("landed")).unwrap();
    let base_sha = commit(&d, "landed");
    let env = lifecycle_tests_env(root.path());
    let wt = cut_tree(&d);

    let sorted = [member("sp-mine", &tip)];
    let (merges, _) =
        batcher_cut::resolution::merge_members(&env, &repo(&d), &wt, &sorted, &base_sha, "cut-1");

    assert_eq!(merges["sp-mine"], batcher::core::MergeResult::Ok);
    let text = fs::read_to_string(wt.join("list.rs")).unwrap();
    assert!(
        text.contains("\"mine\"") && text.contains("\"landed\""),
        "{text}"
    );
    let resolved = batcher_cut::resolution::remembered(&env, &repo(&d), "sp-mine", &tip)
        .expect("the resolution is remembered");
    assert!(testkit::git(&d, &["log", "-1", "--format=%s", &resolved])
        .contains("spira: sp-mine: resolve conflict with main"));

    io::worktree_reset(&repo(&d), &wt, &base_sha).unwrap();
    assert_eq!(
        io::merge_member(&env, &wt, "sp-mine", &tip),
        batcher::core::MergeResult::Ok,
        "a rebuilt tree merges the remembered resolution"
    );
}

#[test_id(tw8c3nr)]
#[test]
fn a_member_whose_insertion_conflicts_with_an_earlier_member_is_resolved_against_that_member() {
    let _env = testkit::env_read();
    let root = testkit::TempDir::new("cut-resolves-sibling");
    let d = root.path().join("repo");
    init(&d);
    fs::write(d.join("list.rs"), LIST).unwrap();
    let base_sha = commit(&d, "base");
    let first = branch(&d, "first", &[("list.rs", &list_with("first"))]);
    let second = branch(&d, "second", &[("list.rs", &list_with("second"))]);
    let env = lifecycle_tests_env(root.path());
    let wt = cut_tree(&d);

    let sorted = [member("sp-first", &first), member("sp-second", &second)];
    let (merges, _) =
        batcher_cut::resolution::merge_members(&env, &repo(&d), &wt, &sorted, &base_sha, "cut-1");

    assert_eq!(
        (&merges["sp-first"], &merges["sp-second"]),
        (
            &batcher::core::MergeResult::Ok,
            &batcher::core::MergeResult::Ok
        )
    );
    let text = fs::read_to_string(wt.join("list.rs")).unwrap();
    assert!(
        text.contains("\"first\"") && text.contains("\"second\""),
        "{text}"
    );
}

#[test_id(tz2p6vd)]
#[test]
fn a_member_whose_body_edit_conflicts_with_the_base_is_pending_for_a_mender_and_never_remembered() {
    let _env = testkit::env_read();
    let root = testkit::TempDir::new("cut-unresolved");
    let d = root.path().join("repo");
    init(&d);
    fs::write(d.join("body.rs"), "fn a() {\n    one();\n}\n").unwrap();
    commit(&d, "base");
    let tip = branch(&d, "mine", &[("body.rs", "fn a() {\n    mine();\n}\n")]);
    fs::write(d.join("body.rs"), "fn a() {\n    landed();\n}\n").unwrap();
    let base_sha = commit(&d, "landed");
    let env = lifecycle_tests_env(root.path());
    let wt = cut_tree(&d);

    let sorted = [member("sp-mine", &tip)];
    let (merges, _) =
        batcher_cut::resolution::merge_members(&env, &repo(&d), &wt, &sorted, &base_sha, "cut-1");

    assert_eq!(merges["sp-mine"], batcher::core::MergeResult::Pending);
    assert!(batcher_cut::resolution::remembered(&env, &repo(&d), "sp-mine", &tip).is_none());
}

#[test_id(tk20vux)]
#[test]
fn a_menders_merge_is_proved_per_file_both_sides_changed_against_each_side() {
    let _env = testkit::env_read();
    let root = testkit::TempDir::new("cut-proof");
    let d = root.path().join("repo");
    init(&d);
    fs::write(d.join("body.rs"), "a\nb\nc\n").unwrap();
    fs::write(d.join("other.rs"), "x\n").unwrap();
    commit(&d, "base");
    let mine = branch(
        &d,
        "mine",
        &[("body.rs", "a\nmine\nc\n"), ("only-mine.rs", "m\n")],
    );
    fs::write(d.join("body.rs"), "a\nlanded\nc\n").unwrap();
    fs::write(d.join("other.rs"), "y\n").unwrap();
    let onto = commit(&d, "landed");
    testkit::git(&d, &["checkout", "-q", "--detach", &mine]);
    fs::write(d.join("body.rs"), "a\nmine\nlanded\nc\n").unwrap();
    testkit::git(&d, &["add", "-A"]);
    let tree = testkit::git(&d, &["write-tree"]);
    let subject = "spira: sp-mine: resolve conflict with sp-landed for round b-1";
    let tip = testkit::git(
        &d,
        &[
            "commit-tree",
            &tree,
            "-p",
            &mine,
            "-p",
            &onto,
            "-m",
            subject,
        ],
    );
    let env = lifecycle_tests_env(root.path());

    let notes = batcher_cut::resolution::mender_proof_notes(&env, &d, "sp-mine", &mine, &tip);

    assert_eq!(
        notes.len(),
        1,
        "only the file both sides changed is proved: {notes:?}"
    );
    assert!(
        notes[0].contains("resolved-conflict sp-mine body.rs")
            && notes[0].contains("against sp-landed:"),
        "{}",
        notes[0]
    );
    assert!(
        notes[0].contains("+landed"),
        "the diff against the member's tip shows the other side's line: {}",
        notes[0]
    );
}

fn numbered(edit: &[(u32, &str)]) -> String {
    (1..=30)
        .map(|i| {
            edit.iter()
                .find(|(n, _)| *n == i)
                .map_or(format!("line {i}\n"), |(_, t)| format!("{t}\n"))
        })
        .collect()
}

/// A repository with `f` and `g`, and a stand-in `spira-lc` that answers every `list` with `rows`.
fn waiting_fixture(d: &Path) -> (io::Env, testkit::EnvGuard) {
    init(d);
    fs::write(d.join(".git/info/exclude"), "run\nrows.json\nspira-lc\n").unwrap();
    fs::write(d.join("f"), numbered(&[])).unwrap();
    fs::write(d.join("g"), numbered(&[])).unwrap();
    commit(d, "base");
    let mut env = lifecycle_tests_env(d);
    env.run = d.join("run");
    env.lc_bin = Some(d.join("spira-lc"));
    let toml = spira_config::process::fixture_toml(d, &[])
        .display()
        .to_string();
    let guard = testkit::env(&[
        ("SPIRA_TOML", Some(&toml)),
        (
            "SPIRA_LC_BIN",
            Some(&d.join("spira-lc").display().to_string()),
        ),
    ]);
    (env, guard)
}

fn write_rows(d: &Path, rows: &[(&str, &str, &str)], text: &str) {
    let rows: Vec<_> = rows.iter().map(|(id, state, tip)| serde_json::json!({"bead_id": id, "state": state, "tip": tip, "repo": "alpha", "title": text, "description": text})).collect();
    fs::write(
        d.join("rows.json"),
        serde_json::Value::Array(rows).to_string(),
    )
    .unwrap();
    testkit::write_exe(
        d.join("spira-lc"),
        &format!("exec /bin/cat '{}'\n", d.join("rows.json").display()),
    );
}

fn cache_files(d: &Path) -> Vec<String> {
    let mut names: Vec<String> =
        fs::read_dir(batcher_cut::pairs::cache_dir(&d.join("run"), "alpha"))
            .map(|r| {
                r.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
    names.sort();
    names
}

#[test_id(t9n5lnd)]
#[test]
fn a_pair_verdict_is_read_from_its_cache_until_a_tip_moves_and_then_only_that_tips_pairs_are_recomputed(
) {
    let d = testkit::TempDir::new("pairs-cache");
    let (env, _env) = waiting_fixture(d.path());
    let a = branch(
        d.path(),
        "spira/sp-a",
        &[("f", &numbered(&[(5, "from a")]))],
    );
    let b = branch(
        d.path(),
        "spira/sp-b",
        &[("f", &numbered(&[(5, "from b")]))],
    );
    let c = branch(
        d.path(),
        "spira/sp-c",
        &[("g", &numbered(&[(5, "from c")]))],
    );
    write_rows(
        d.path(),
        &[
            ("sp-a", "SUBMITTED", &a),
            ("sp-b", "CERTIFIED", &b),
            ("sp-c", "SUBMITTED", &c),
        ],
        "",
    );

    let got = batcher_cut::pairs::pairs(&env, &repo(d.path())).unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(
        (got[0].a.as_str(), got[0].b.as_str(), got[0].kind()),
        ("sp-a", "sp-b", "conflict")
    );
    assert_eq!(
        got[0].verdict,
        spira_config::rebase_check::Pair::Conflict {
            paths: vec!["f".into()]
        }
    );
    let first = cache_files(d.path());
    assert_eq!(first.len(), 3);

    let ab = first
        .iter()
        .find(|n| n.contains(&a[..12]) && n.contains(&b[..12]))
        .unwrap()
        .clone();
    fs::write(
        batcher_cut::pairs::cache_dir(&d.path().join("run"), "alpha").join(&ab),
        r#"{"kind":"merge"}"#,
    )
    .unwrap();
    let again = batcher_cut::pairs::pairs(&env, &repo(d.path())).unwrap();
    assert_eq!(
        again[0].kind(),
        "merge",
        "an unchanged triple is read from its file, not merged again"
    );
    assert_eq!(cache_files(d.path()), first);

    testkit::git(d.path(), &["checkout", "-q", "spira/sp-c"]);
    fs::write(d.path().join("g"), numbered(&[(9, "moved c")])).unwrap();
    let c2 = commit(d.path(), "c moves");
    testkit::git(d.path(), &["checkout", "-q", "main"]);
    write_rows(
        d.path(),
        &[
            ("sp-a", "SUBMITTED", &a),
            ("sp-b", "CERTIFIED", &b),
            ("sp-c", "SUBMITTED", &c2),
        ],
        "",
    );
    let after = batcher_cut::pairs::pairs(&env, &repo(d.path())).unwrap();
    assert_eq!(
        after[0].kind(),
        "merge",
        "the pair of unmoved tips is still its cached file"
    );
    let files = cache_files(d.path());
    assert_eq!(files.len(), 3);
    assert!(files.contains(&ab));
    assert_eq!(
        files.iter().filter(|n| first.contains(n)).count(),
        1,
        "only c's two pairs are new files"
    );
    assert!(files
        .iter()
        .filter(|n| !first.contains(n))
        .all(|n| n.contains(&c2[..12])));
}

#[test_id(tnovewd)]
#[test]
fn a_branch_built_on_another_is_reported_as_carried_by_its_bead_id_in_json_and_text() {
    let d = testkit::TempDir::new("pairs-contains");
    let (env, _env) = waiting_fixture(d.path());
    let a = branch(
        d.path(),
        "spira/sp-a",
        &[("f", &numbered(&[(5, "from a")]))],
    );
    testkit::git(d.path(), &["checkout", "-q", "-b", "spira/sp-b", &a]);
    fs::write(
        d.path().join("f"),
        numbered(&[(5, "from a"), (9, "from b")]),
    )
    .unwrap();
    let b = commit(d.path(), "b");
    testkit::git(d.path(), &["checkout", "-q", "main"]);
    write_rows(
        d.path(),
        &[("sp-a", "SUBMITTED", &a), ("sp-b", "SUBMITTED", &b)],
        "",
    );

    let got = batcher_cut::pairs::pairs(&env, &repo(d.path())).unwrap();

    assert_eq!(got.len(), 1);
    let j = got[0].json();
    assert_eq!(
        (
            j["verdict"].as_str(),
            j["outer"].as_str(),
            j["inner"].as_str()
        ),
        (Some("contains"), Some("sp-b"), Some("sp-a"))
    );
    assert!(
        got[0].line().ends_with("sp-b carries sp-a"),
        "{}",
        got[0].line()
    );
}

#[test_id(tnincxt)]
#[test]
fn items_whose_descriptions_name_the_same_path_but_whose_branches_touch_different_files_are_disjoint(
) {
    let d = testkit::TempDir::new("pairs-text");
    let (env, _env) = waiting_fixture(d.path());
    let a = branch(
        d.path(),
        "spira/sp-a",
        &[("f", &numbered(&[(5, "from a")]))],
    );
    let b = branch(
        d.path(),
        "spira/sp-b",
        &[("g", &numbered(&[(5, "from b")]))],
    );
    write_rows(
        d.path(),
        &[("sp-a", "SUBMITTED", &a), ("sp-b", "SUBMITTED", &b)],
        "Files: f g",
    );
    assert_eq!(
        batcher_cut::pairs::pairs(&env, &repo(d.path())).unwrap(),
        vec![]
    );
}

#[test_id(tgv3rtx)]
#[test]
fn only_waiting_rows_whose_branch_is_at_the_recorded_tip_are_paired() {
    let d = testkit::TempDir::new("pairs-rows");
    let (env, _env) = waiting_fixture(d.path());
    let tip = |id: &str, n: &str| {
        branch(
            d.path(),
            &format!("spira/{id}"),
            &[("f", &numbered(&[(5, n)]))],
        )
    };
    let (a, b, c) = (
        tip("sp-a", "from a"),
        tip("sp-b", "from b"),
        tip("sp-c", "from c"),
    );
    tip("sp-e", "from e");
    write_rows(
        d.path(),
        &[
            ("sp-a", "IN_DELIVERY", &a),
            ("sp-b", "SUBMITTED", &b),
            ("sp-c", "LANDED", &c),
            ("sp-e", "SUBMITTED", &"0".repeat(40)),
        ],
        "",
    );
    let got = batcher_cut::pairs::pairs(&env, &repo(d.path())).unwrap();
    assert_eq!(
        got.iter()
            .map(|p| (p.a.as_str(), p.b.as_str(), p.state_a.as_str()))
            .collect::<Vec<_>>(),
        [("sp-a", "sp-b", "IN_DELIVERY")]
    );
}

#[test_id(tczx51t)]
#[test]
fn a_moved_landing_ref_gives_every_pair_a_new_verdict_and_removes_the_old_files() {
    let d = testkit::TempDir::new("pairs-base");
    let (env, _env) = waiting_fixture(d.path());
    let a = branch(
        d.path(),
        "spira/sp-a",
        &[("f", &numbered(&[(5, "from a")]))],
    );
    let b = branch(
        d.path(),
        "spira/sp-b",
        &[("f", &numbered(&[(5, "from b")]))],
    );
    write_rows(
        d.path(),
        &[("sp-a", "SUBMITTED", &a), ("sp-b", "SUBMITTED", &b)],
        "",
    );
    batcher_cut::pairs::pairs(&env, &repo(d.path())).unwrap();
    let before = cache_files(d.path());
    fs::write(d.path().join("g"), numbered(&[(9, "landed")])).unwrap();
    commit(d.path(), "landing moves");
    batcher_cut::pairs::pairs(&env, &repo(d.path())).unwrap();
    let after = cache_files(d.path());
    assert_eq!((before.len(), after.len()), (1, 1));
    assert_ne!(before, after);
}

#[test_id(tr1e4wm)]
#[test]
fn two_waiting_branches_that_append_to_one_list_are_cut_together_or_neither_and_merge_in_one_round()
{
    let d = testkit::TempDir::new("cut-entangled");
    let (env, _guard) = waiting_fixture(d.path());
    fs::write(d.path().join("list.rs"), LIST).unwrap();
    let base_sha = commit(d.path(), "list");
    let first = branch(d.path(), "spira/sp-a", &[("list.rs", &list_with("first"))]);
    let second = branch(d.path(), "spira/sp-b", &[("list.rs", &list_with("second"))]);
    write_rows(
        d.path(),
        &[
            ("sp-a", "CERTIFIED", &first),
            ("sp-b", "CERTIFIED", &second),
        ],
        "",
    );
    let verdicts = batcher_cut::pairs::pairs(&env, &repo(d.path())).unwrap();
    assert_eq!(verdicts.len(), 1, "{verdicts:?}");
    assert_eq!(verdicts[0].kind(), "conflict");

    let unsifted = io::LeftOut {
        id: "sp-b".into(),
        tip: second.clone(),
        cause: io::Cause::NoSift,
    };
    let (kept, held) =
        batcher_cut::pairs::entangle(vec![member("sp-a", &first)], &[unsifted], &verdicts);
    assert!(kept.is_empty(), "the first cut takes neither");
    assert_eq!(held[0].tag(), "conflict-partner");

    let (pool, held) = batcher_cut::pairs::entangle(
        vec![member("sp-a", &first), member("sp-b", &second)],
        &[],
        &verdicts,
    );
    assert!(held.is_empty());
    assert_eq!(pool[0].entangled, ["sp-b"]);
    let wt = cut_tree(d.path());
    let (merges, _) = batcher_cut::resolution::merge_members(
        &env,
        &repo(d.path()),
        &wt,
        &pool,
        &base_sha,
        "cut-1",
    );
    assert_eq!(
        (&merges["sp-a"], &merges["sp-b"]),
        (
            &batcher::core::MergeResult::Ok,
            &batcher::core::MergeResult::Ok
        )
    );
    let text = fs::read_to_string(wt.join("list.rs")).unwrap();
    assert!(
        text.contains("\"first\"") && text.contains("\"second\""),
        "{text}"
    );
}

mod expired_mend {
    use super::*;
    use batcher_cut::endpass::Row;
    use batcher_cut::expired::{carry, moved_branches, Found, Move, Round};

    /// A base with the fence list, and member `sp-a` whose branch changed `a.rs`.
    fn round(d: &Path) -> (String, Member) {
        init(d);
        fs::create_dir_all(d.join("spira")).unwrap();
        fs::write(d.join("spira/mend-fences"), "# fences\ngate/\n").unwrap();
        let base = commit(d, "base");
        let tip = branch(d, "spira/sp-a", &[("a.rs", "one\n")]);
        (base, member("sp-a", &tip))
    }

    fn mend(d: &Path, path: &str) -> String {
        testkit::git(d, &["checkout", "-q", "spira/sp-a"]);
        fs::write(d.join(path), "two\n").unwrap();
        let tip = commit(d, "mend");
        testkit::git(d, &["checkout", "-q", "main"]);
        tip
    }

    fn made(d: &Path, rev: &str) -> i64 {
        testkit::git(d, &["log", "-1", "--format=%ct", rev])
            .parse()
            .unwrap()
    }

    fn picked(at: i64) -> Row {
        Row {
            pass: 1,
            suite: "unit-tests".into(),
            state: "RETURNED".into(),
            deadline: Some(at + 300),
            diagnosis: String::new(),
            returned: vec![],
            failed_at: None,
            picked_at: Some(at),
            expired: true,
        }
    }

    fn look(d: &Path, base: &str, m: &Member, at: i64) -> Found {
        moved_branches(
            d,
            base,
            &[picked(at)],
            std::slice::from_ref(m),
            &BTreeMap::new(),
        )
        .unwrap()
    }

    #[test_id(t34aca5)]
    #[test]
    fn a_commit_made_after_the_pickup_is_taken_and_an_earlier_or_absent_one_is_not() {
        let _env = testkit::env_read();
        let dir = testkit::TempDir::new("expired-mend");
        let d = dir.path();
        let (base, m) = round(d);
        assert_eq!(look(d, &base, &m, 0), Found::default(), "unmoved");
        let to = mend(d, "a.rs");
        let at = made(d, &to);
        assert_eq!(
            look(d, &base, &m, at).moves,
            [Move {
                bead: "sp-a".into(),
                from: m.tip.clone(),
                to,
                suite: "unit-tests".into(),
            }]
        );
        let earlier = look(d, &base, &m, at + 1);
        assert!(earlier.moves.is_empty(), "{earlier:?}");
        assert!(earlier.left[0].contains("before"), "{earlier:?}");
    }

    #[test_id(tuye1fk)]
    #[test]
    fn a_late_commit_that_would_be_reported_or_leaves_the_round_tip_behind_is_not_taken() {
        let _env = testkit::env_read();
        let dir = testkit::TempDir::new("expired-mend-reportable");
        let d = dir.path();
        let (base, m) = round(d);
        mend(d, "elsewhere.rs");
        let found = look(d, &base, &m, 0);
        assert!(found.moves.is_empty(), "{found:?}");
        assert!(found.left[0].contains("outside every member"), "{found:?}");
        testkit::git(d, &["branch", "-f", "spira/sp-a", &base]);
        let found = look(d, &base, &m, 0);
        assert!(found.moves.is_empty(), "{found:?}");
        assert!(found.left[0].contains("not built on"), "{found:?}");
    }

    #[test_id(tc7pyt3)]
    #[test]
    fn an_unmoved_branch_reads_no_fence_list_and_a_recorded_move_is_taken_as_it_stands() {
        let _env = testkit::env_read();
        let dir = testkit::TempDir::new("expired-mend-recorded");
        let d = dir.path();
        let (_, m) = round(d);
        assert_eq!(look(d, "no-such-base", &m, 0), Found::default());
        let to = mend(d, "elsewhere.rs");
        let recorded = BTreeMap::from([("sp-a".to_string(), to.clone())]);
        let found = moved_branches(
            d,
            "no-such-base",
            &[picked(0)],
            std::slice::from_ref(&m),
            &recorded,
        )
        .unwrap();
        assert_eq!((found.moves[0].to.as_str(), found.moves.len()), (&*to, 1));
    }

    /// `carry` of sp-a's pass-1 unit-tests red against a store holding `rows`; returns what it
    /// took and every argv it sent.
    fn carried(rows: &str, refuse: bool) -> (Vec<String>, BTreeMap<String, String>, Vec<String>) {
        let dir = testkit::TempDir::new("expired-mend-carry");
        let d = dir.path();
        let (base, m) = round(d);
        let to = mend(d, "a.rs");
        let mut sent = vec![];
        let mut lc = |args: &[&str]| {
            sent.push(args.join(" "));
            match args[1] {
                "list" => Ok(rows.to_string()),
                "tips" => Ok(r#"{"sp-a":null}"#.to_string()),
                _ if refuse => Err("refused: MendCap".to_string()),
                _ => Ok("CARRIED".to_string()),
            }
        };
        let at = Round {
            name: "fx",
            repo: d,
            base: &base,
            batch: "b-1",
            pass: 1,
        };
        let got = carry(&mut lc, &at, &["unit-tests"], std::slice::from_ref(&m)).unwrap();
        let sent = sent
            .iter()
            .map(|l| l.replace(&to, "NEW").replace(&m.tip, "OLD"))
            .collect();
        let tips = got
            .tips
            .into_iter()
            .map(|(b, t)| (b, t.replace(&to, "NEW")))
            .collect();
        (got.reds, tips, sent)
    }

    const EXPIRED: &str =
        r#"[{"pass":1,"suite":"unit-tests","state":"RETURNED","picked_at":0,"expired":true}]"#;

    #[test_id(twd70b7)]
    #[test]
    fn a_move_is_recorded_against_its_expired_row_and_a_refused_one_is_not_taken() {
        let _env = testkit::env_read();
        let (reds, tips, sent) = carried(EXPIRED, false);
        assert_eq!(reds, ["unit-tests"]);
        assert_eq!(tips, BTreeMap::from([("sp-a".into(), "NEW".into())]));
        assert_eq!(
            sent[2],
            "mending carry b-1 --pass 1 --suite unit-tests --members sp-a:OLD:NEW --actor batcher"
        );
        let (_, tips, _) = carried(EXPIRED, true);
        assert!(tips.is_empty(), "{tips:?}");
    }

    #[test_id(t04y1tu)]
    #[test]
    fn a_row_of_another_pass_or_red_or_one_that_did_not_expire_carries_nothing() {
        let _env = testkit::env_read();
        for (was, now) in [
            ("\"pass\":1", "\"pass\":2"),
            ("unit-tests", "spira-lint"),
            ("\"expired\":true", "\"expired\":false"),
        ] {
            let (reds, tips, sent) = carried(&EXPIRED.replace(was, now), false);
            assert!(reds.is_empty() && tips.is_empty(), "{now}: {reds:?}");
            assert_eq!(sent.len(), 1, "{now}: {sent:?}");
        }
    }
}

/// A stand-in `spira-lc` holding two CERTIFIED rows, no steward fact but what `facts.json` holds.
fn pool_fixture(d: &Path, held: &str, free: &str) -> (io::Env, testkit::EnvGuard) {
    let (env, guard) = waiting_fixture(d);
    fs::write(
        d.join(".git/info/exclude"),
        "run\nrows.json\nitems.json\nfacts.json\nspira-lc\n",
    )
    .unwrap();
    write_rows(
        d,
        &[
            ("sp-held", "CERTIFIED", held),
            ("sp-free", "CERTIFIED", free),
        ],
        "t",
    );
    fs::write(
        d.join("items.json"),
        r#"{"items":[{"id":"sp-held","title":"h"},{"id":"sp-free","title":"f"}]}"#,
    )
    .unwrap();
    fs::write(d.join("facts.json"), "[]").unwrap();
    let say = |f: &str| format!("exec /bin/cat '{}'", d.join(f).display());
    testkit::write_exe(
        d.join("spira-lc"),
        &format!(
            "case \"$1 $2\" in\n'fact list') {} ;;\n'plan items') {} ;;\n'show '*) echo '{{}}' ;;\n*) {} ;;\nesac\n",
            say("facts.json"),
            say("items.json"),
            say("rows.json"),
        ),
    );
    (env, guard)
}

#[test_id(td1ok6t)]
#[test]
fn a_tip_the_steward_has_not_read_is_left_out_of_the_pool_and_the_rest_are_cut() {
    let d = testkit::TempDir::new("pool-steward");
    init(d.path());
    fs::create_dir_all(d.path().join(".spira")).unwrap();
    fs::write(
        d.path().join(".spira/product.md"),
        "## Surfaces\n- Cli: served by `cli/`\n",
    )
    .unwrap();
    commit(d.path(), "brief");
    let held = branch(d.path(), "spira/sp-held", &[("cli/main.rs", "x\n")]);
    let free = branch(d.path(), "spira/sp-free", &[("other.rs", "y\n")]);
    let (env, _env) = pool_fixture(d.path(), &held, &free);

    let (pool, left) = io::certified_pool_left_out(&env, &repo(d.path())).unwrap();
    assert_eq!(
        pool.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
        ["sp-free"]
    );
    assert_eq!(
        left,
        [LeftOut {
            id: "sp-held".into(),
            tip: held.clone(),
            cause: Cause::Steward { unread: None },
        }]
    );

    fs::write(
        d.path().join("facts.json"),
        format!(r#"[{{"event_type":"steward-verdict","new_value":"{held} fits"}}]"#),
    )
    .unwrap();
    io::lc_forget(&env);
    let (pool, left) = io::certified_pool_left_out(&env, &repo(d.path())).unwrap();
    assert_eq!(pool.len(), 2, "{left:?}");
}
