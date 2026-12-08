//! The scanner against its fixtures, in process: each planted shape is a finding of its class,
//! and `--gate` refuses only the classes it enforces (sp-ao9dn2: once tests/cli.rs, through the
//! binary).

use super::*;

fn fixture(name: &str) -> PathBuf {
    testkit::manifest_dir().join("tests/fixtures").join(name)
}

/// The findings a plain `lifecycle-guard <dir>` prints.
fn run(dir: &str) -> Vec<Finding> {
    let (_, findings) = run_one(&fixture(dir), false).expect("scan");
    findings
}

fn classes(findings: &[Finding]) -> Vec<&'static str> {
    findings.iter().map(|f| f.class.as_str()).collect()
}

#[test_id(t9qkdm3)]
#[test]
fn lifecycle_read_in_a_conditional_is_reported() {
    let findings = run("lifecycle_read");
    assert_eq!(classes(&findings), vec!["lifecycle-read"]);
}

/// The `--gate` run on `dir`: its exit code, how many files it checked, and its findings.
fn gate(dir: &std::path::Path) -> (u8, usize, Vec<Finding>) {
    match run_one(dir, true) {
        Ok((n, f)) => (gate_verdict(n, &f), n, f),
        Err(_) => (2, 0, vec![]),
    }
}

/// A fence that checked nothing refuses instead of passing silent.
#[test_id(tyz3a20)]
#[test]
fn gate_mode_refuses_a_tree_with_nothing_to_check() {
    let tmp = testkit::TempDir::new("lg-gate-empty");
    let dir = tmp.path().to_path_buf();
    std::fs::create_dir_all(dir.join("tests/fixtures")).unwrap();
    std::fs::write(dir.join("tests/fixtures/x.sh"), "#!/bin/bash\nbd close a\n").unwrap();
    let (code, checked, findings) = gate(&dir);
    assert_eq!(code, 2, "{findings:#?}");
    assert_eq!(checked, 0);
}

/// sp-voip5: the verb follows bd's leading global flags. `bd -C x close y` was read as verb
/// `-C` and went unseen; `-C`/`--db`/`--actor` take a value word, `--json`/`--actor=…` do
/// not, an array of flags is looked through, and `ready --claim` is a claim.
#[test_id(tmh10zl)]
#[test]
fn verbs_after_leading_global_flags_are_judged() {
    let findings = run("global_flags");
    let at = |line: usize| -> Vec<&str> {
        findings
            .iter()
            .filter(|f| f.line == line)
            .map(|f| f.class.as_str())
            .collect()
    };
    let detail = |line: usize| -> String {
        findings
            .iter()
            .filter(|f| f.line == line)
            .map(|f| f.detail.as_str())
            .collect()
    };
    assert_eq!(
        at(3),
        vec!["direct-write"],
        "bd -C x close y: {findings:#?}"
    );
    assert!(detail(3).contains("bd close"), "{findings:#?}");
    assert_eq!(
        at(4),
        vec!["direct-write"],
        "bdq --db … update --status: {findings:#?}"
    );
    assert_eq!(
        at(5),
        vec!["direct-write"],
        "bd --actor=me --json reopen: {findings:#?}"
    );
    assert_eq!(
        at(6),
        vec!["direct-write"],
        "bd ready --claim: {findings:#?}"
    );
    assert!(detail(6).contains("ready --claim"), "{findings:#?}");
    assert_eq!(
        at(7),
        Vec::<&str>::new(),
        "a plain ready is a read: {findings:#?}"
    );
    assert_eq!(
        at(8),
        vec!["dynamic-verb"],
        "a dynamic verb after -C: {findings:#?}"
    );
    assert_eq!(
        at(9),
        Vec::<&str>::new(),
        "update --title is metadata: {findings:#?}"
    );
    assert_eq!(
        at(10),
        vec!["lifecycle-read"],
        "bd -C x show in a test: {findings:#?}"
    );
    assert_eq!(
        at(12),
        vec!["direct-write"],
        "flags held in an array: {findings:#?}"
    );
    assert_eq!(at(13), Vec::<&str>::new(), "no verb at all: {findings:#?}");
}

/// sp-voip5: the gate refuses a planted `bd -C x close y` — the shape the old analyser,
/// reading argv[1] as the verb, let through.
#[test_id(to6guxa)]
#[test]
fn gate_mode_refuses_a_close_behind_a_directory_flag() {
    let tmp = testkit::TempDir::new("lg-voip5");
    let dir = tmp.path().to_path_buf();
    std::fs::write(dir.join("planted.sh"), "#!/bin/bash\nbd -C x close y\n").unwrap();
    let (code, _, findings) = gate(&dir);
    assert_eq!(code, 1, "{findings:#?}");
    assert!(
        findings.iter().any(|f| f.file == "planted.sh"
            && f.line == 2
            && f.class == Class::DirectWrite
            && f.detail.contains("bd close")),
        "{findings:#?}"
    );
}

/// A word starting with `-` is never taken for a path: walking a path that does not exist
/// finds nothing and would pass.
#[test_id(tun55d6)]
#[test]
fn an_unknown_argument_is_refused() {
    let tree = fixture("lifecycle_read").to_string_lossy().into_owned();
    for extra in [["--rules", "x"].as_slice(), &["--json"], &["--gaet"]] {
        let mut args: Vec<String> = extra.iter().map(|a| a.to_string()).collect();
        args.push(tree.clone());
        assert_eq!(crate::run(args), 2, "{extra:?}");
    }
}
