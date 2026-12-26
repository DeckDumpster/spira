use super::*;
use std::collections::BTreeMap;

// Exception to law-a-unit-test-calls-no-binary: the real spawn path is what it measures.
#[test_id(tw9nm62)]
#[test]
fn the_containment_checks_remote_listing_counts_each_git_it_starts() {
    let d = testkit::TempDir::new("bounded-containment");
    testkit::git(d.path(), &["init", "-q"]);
    let (_, got) = counting(|| crate::containment::fetch_remotes(&d.path().to_string_lossy()));
    assert_eq!(got, BTreeMap::from([("git".to_string(), 2)]));
}

// Exception to law-a-unit-test-calls-no-binary: the real spawn path is what it measures.
#[test_id(tmycjad)]
#[test]
fn the_git_remotes_fallback_is_counted_in_the_callers_tally() {
    let d = testkit::TempDir::new("bounded-remotes");
    assert!(
        crate::git_refs::remotes(d.path()).is_none(),
        "the fallback is what runs"
    );
    let (_, got) = counting(|| crate::repos::git_remotes(&d.path().to_string_lossy()));
    assert_eq!(got, BTreeMap::from([("git".to_string(), 1)]));
}

#[test_id(tlz82we)]
#[cfg_attr(
    not(target_os = "linux"),
    ignore = "counts read calls, which only Linux reports for a thread"
)]
#[test]
fn children_reads_only_its_own_task_files_not_the_process_table() {
    let tasks = std::fs::read_dir(format!("{}/self/task", system_paths::PROC))
        .unwrap()
        .count() as u64;
    let before = ports::thread_read_calls().expect("syscr is readable");
    let _ = children(std::process::id());
    let reads = ports::read_calls_since(before).unwrap();
    assert!(
        reads <= 2 * tasks,
        "{reads} reads for {tasks} tasks: a walk of the process table reads every pid"
    );
}
