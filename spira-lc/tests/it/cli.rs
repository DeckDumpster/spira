use crate::{text, World};

#[test_id(t51aps5)]
#[test]
fn a_caller_with_no_server_and_a_spent_retry_budget_exits_2_naming_its_verb_and_the_socket() {
    let w = World::new(&[
        ("SPIRA_LC_RETRY_BUDGET_MS", "60"),
        ("SPIRA_LC_RETRY_BACKOFF_MS", "10"),
        ("SPIRA_LC_RETRY_BACKOFF_MAX_MS", "20"),
    ]);
    let out = w.run(&["show", "sp-a"]);
    let said = text(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{said}");
    assert!(
        said.contains("show")
            && said.contains("store not running")
            && said.contains(&w.socket.display().to_string()),
        "{said}"
    );
}
