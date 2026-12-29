//! `lockfile-lint` over a round's merges, in a real git repository.

use spira_lint::{all_rules, Tree};
use std::path::Path;

use crate::write;

fn lock(serde: &str, regex: &str) -> String {
    format!("[[package]]\nname = \"serde\"\nversion = \"{serde}\"\n\n[[package]]\nname = \"libc\"\nversion = \"0.2.0\"\n\n[[package]]\nname = \"log\"\nversion = \"0.4.0\"\n\n[[package]]\nname = \"regex\"\nversion = \"{regex}\"\n")
}

fn member(root: &Path, id: &str, files: &[(&str, String)]) {
    testkit::git(root, &["checkout", "-q", "-b", id, "main"]);
    for (path, text) in files {
        write(root, path, text);
    }
    testkit::git(root, &["add", "-A"]);
    testkit::git(root, &["commit", "-qm", id]);
    testkit::git(root, &["checkout", "-q", "round"]);
    let subject = format!("spira: land {id} \u{2014} a title");
    testkit::git(root, &["merge", "-q", "--no-ff", "-m", &subject, id]);
}

fn findings(root: &Path, upgrades: &[&str]) -> Vec<String> {
    let tree = Tree::from_git(root)
        .unwrap()
        .with_base(Some("main".into()))
        .with_upgrade_members(upgrades.iter().map(|s| s.to_string()));
    let rules = all_rules();
    let rule = rules.iter().find(|r| r.name() == "lockfile-lint").unwrap();
    let found = rule.check(&tree).unwrap();
    found.into_iter().map(|f| f.message).collect()
}

#[test_id(tjnwnbr)]
#[test]
fn a_mixed_round_allows_an_upgrade_members_bumps_and_no_other_members() {
    let t = testkit::TempDir::new("lockfile-round");
    write(&t, "Cargo.toml", "[workspace]\n");
    write(&t, "Cargo.lock", &lock("1.0.0", "1.0.0"));
    testkit::git(&t, &["init", "-q", "-b", "main"]);
    testkit::git(&t, &["add", "-A"]);
    testkit::git(&t, &["commit", "-qm", "base"]);
    testkit::git(&t, &["checkout", "-q", "-b", "round"]);
    member(&t, "sp-up", &[("Cargo.lock", lock("1.0.1", "1.0.0"))]);
    member(
        &t,
        "sp-plain",
        &[("Cargo.toml", "[workspace]\nresolver = \"2\"\n".into())],
    );
    assert_eq!(findings(&t, &["sp-up"]), Vec::<String>::new());

    member(&t, "sp-drift", &[("Cargo.lock", lock("1.0.0", "1.0.1"))]);
    assert_eq!(
        findings(&t, &["sp-up"]),
        ["regex 1.0.0 -> 1.0.1 with no matching Cargo.toml change"]
    );
}
