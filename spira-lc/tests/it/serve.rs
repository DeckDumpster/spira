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
