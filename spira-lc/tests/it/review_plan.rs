//! `work show --plan`, served: what `work review` hands the reviewer beside the item.

use testkit::filing_store::FilingStore;

const DESIGN: &str = "The deck page shows its progress rail.";

fn create(store: &FilingStore, title: &str, description: &str, extra: &[&str]) -> String {
    let mut args = vec![
        "content",
        "create",
        title,
        "--silent",
        "-l",
        "plan,repo:demo",
        "-d",
        description,
    ];
    args.extend(extra);
    let out = store.ok(&args);
    let id = out.lines().last().expect("an id").trim().to_string();
    if !extra.contains(&"epic") {
        store.ok(&["create-bead", &id, "--repo", "demo", "--ready"]);
    }
    id
}

fn served() -> (testkit::TempDir, FilingStore) {
    let wiki = testkit::TempDir::new("review-plan-wiki");
    std::fs::create_dir_all(wiki.join("wiki/designs")).unwrap();
    std::fs::write(wiki.join("wiki/designs/deck.md"), DESIGN).unwrap();
    let store = FilingStore::serving(
        "review-plan",
        &[("SPIRA_WIKI", &wiki.path().display().to_string())],
    );
    (wiki, store)
}

#[test_id(tujb14t)]
#[test]
fn the_review_is_handed_the_design_the_siblings_and_the_notes_of_a_planned_item_and_nothing_else_of_an_unplanned_one(
) {
    let (_wiki, store) = served();
    let epic = create(&store, "Deck", "The deck pages.", &["--type", "epic"]);
    let item = create(
        &store,
        "Page",
        "## Outcome\nA page, per wiki/designs/deck.md.",
        &["--parent", &epic],
    );
    let sibling = create(
        &store,
        "Rail",
        "## Outcome\nA rail is drawn.",
        &["--parent", &epic],
    );
    store.ok(&[
        "work",
        &item,
        "note",
        "I added a zoom control: the page is unreadable without it.",
        "--writer",
        "session",
    ]);

    let plan = store.ok(&["work", &item, "show", "--plan"]);
    for said in [
        "## The plan",
        DESIGN,
        "### Sibling items",
        &sibling,
        "A rail is drawn.",
        "## The item's notes",
        "I added a zoom control",
    ] {
        assert!(plan.contains(said), "{said:?} is missing from:\n{plan}");
    }

    let alone = create(&store, "Alone", "## Outcome\nSmall.", &[]);
    store.ok(&["work", &alone, "note", "a note", "--writer", "session"]);
    assert_eq!(store.ok(&["work", &alone, "show", "--plan"]).trim(), "");
}
