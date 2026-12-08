//! `stamp` over the walk the binary uses, on a real git repository.

#[macro_use]
extern crate spira_test_id;

use runtime::ports::SeededRng;
use test_registry::cli::{git_walk, run, Outcome};

fn call(line: &[&str]) -> Outcome {
    let argv: Vec<String> = line.iter().map(|a| a.to_string()).collect();
    run(
        &argv,
        1,
        &|k| Err(format!("{k} unset")),
        &|p| panic!("the registry was opened: {p}"),
        &git_walk,
        &mut SeededRng::new(7),
    )
}

#[test_id(thu0ymv)]
#[test]
fn stamp_never_mints_an_id_held_outside_the_targets_directory() {
    let held = call(&["mint"]).stdout;
    let repo = testkit::TempDir::new("test-registry-git-walk");
    testkit::git(&repo, &["init", "-q", "-b", "main"]);
    for dir in ["a", "b"] {
        std::fs::create_dir(repo.join(dir)).unwrap();
    }
    std::fs::write(
        repo.join("a/held.rs"),
        format!("#[test_id({held})]\n#[test]\nfn held() {{}}\n"),
    )
    .unwrap();
    testkit::git(&repo, &["add", "a/held.rs"]);
    let target = repo.join("b/target.rs");
    std::fs::write(&target, "#[test]\nfn bare() {}\n").unwrap();
    let o = call(&["stamp", "--path", &target.display().to_string()]);
    assert_eq!(o.code, 0, "{}", o.stderr);
    let after = std::fs::read_to_string(&target).unwrap();
    assert!(
        after.contains("#[test_id(t") && !after.contains(&held),
        "{after}"
    );
}

#[test_id(t0x7arr)]
#[test]
fn stamp_outside_a_git_work_tree_is_refused_and_writes_nothing() {
    let dir = testkit::TempDir::new("test-registry-no-repo");
    let target = dir.join("target.rs");
    std::fs::write(&target, "#[test]\nfn bare() {}\n").unwrap();
    let path = target.display().to_string();
    let o = call(&["stamp", "--path", &path]);
    assert_eq!(o.code, 1, "{}", o.stdout);
    assert!(
        o.stderr.contains(&path) && o.stderr.contains("not a git repository"),
        "{}",
        o.stderr
    );
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "#[test]\nfn bare() {}\n"
    );
}
