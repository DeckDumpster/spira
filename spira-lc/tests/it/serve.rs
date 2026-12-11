use crate::{text, Server, World};

#[test_id(tqd99zc)]
#[test]
fn a_bead_created_through_a_serving_store_is_shown_by_the_next_caller() {
    let w = World::new(&[]);
    let _server = Server::start(&w);
    let made = w.run(&["create-bead", "sp-a", "--ready"]);
    assert!(made.status.success(), "{}", text(&made.stderr));
    let shown = w.run(&["show", "sp-a"]);
    assert!(shown.status.success(), "{}", text(&shown.stderr));
    assert!(
        text(&shown.stdout).contains("sp-a"),
        "{}",
        text(&shown.stdout)
    );
}

#[test_id(t6jepft)]
#[test]
fn a_bead_nobody_created_is_not_shown() {
    let w = World::new(&[]);
    let _server = Server::start(&w);
    let shown = w.run(&["show", "sp-none"]);
    assert_eq!(
        shown.status.code(),
        Some(1),
        "a served store with no such bead refuses (a store not answering exits 2): {}",
        text(&shown.stderr)
    );
}

#[test_id(t4ruggq)]
#[test]
fn republish_dependents_is_a_verb_the_serving_store_answers_and_a_store_with_no_planning_plane_cannot_tell(
) {
    let w = World::new(&[]);
    let _server = Server::start(&w);
    let made = w.run(&["create-bead", "sp-a", "--ready"]);
    assert!(made.status.success(), "{}", text(&made.stderr));
    let asked = w.run(&["republish-dependents", "--changed", "sp-a"]);
    let said = format!("{}{}", text(&asked.stdout), text(&asked.stderr));
    assert_eq!(asked.status.code(), Some(2), "{said}");
    assert!(
        said.contains("republish-dependents") && !said.contains("usage: spira-lc"),
        "a served verb names itself and is no usage line: {said}"
    );
}

#[test_id(tvh750v)]
#[test]
fn republish_dependents_refuses_a_call_naming_more_records_than_one_takes() {
    let w = World::new(&[]);
    let _server = Server::start(&w);
    let many = (0..101)
        .map(|n| format!("sp-{n}"))
        .collect::<Vec<_>>()
        .join(",");
    let asked = w.run(&["republish-dependents", "--changed", &many]);
    let said = format!("{}{}", text(&asked.stdout), text(&asked.stderr));
    assert!(!asked.status.success(), "{said}");
    assert!(said.contains("at most 100"), "{said}");
}
