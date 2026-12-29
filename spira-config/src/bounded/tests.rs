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
#[test]
fn children_reads_only_its_own_task_files_not_the_process_table() {
    let tasks = ports::thread::names().unwrap().len() as u64;
    assert!(tasks > 0);
    let before = ports::thread_read_calls().expect("syscr is readable");
    let _ = children(std::process::id());
    let reads = ports::read_calls_since(before).unwrap();
    assert!(
        reads <= 2 * tasks,
        "{reads} reads for {tasks} tasks: a walk of the process table reads every pid"
    );
}

#[test_id(tc5oufl)]
#[test]
fn a_call_that_printed_nothing_is_named_by_how_it_ended() {
    let said = |c| how_it_ended(c, "5");
    assert_eq!(said(Some(124)), "was killed at its 5s deadline");
    assert_eq!(said(Some(137)), "was killed by signal 9");
    assert_eq!(said(Some(3)), "exited 3 with no message");
    assert!(said(Some(127)).contains("not found"));
    assert!(said(None).contains("no exit status"));
}
