use super::*;

const BRIEF: &str = "## Purpose\nCards.\n\n## Surfaces\n- Cards: at `/cards`, served by `web/cards.rs`\n\n## Conventions\n- ids are opaque - example: `web/cards.rs`; code: `lib/id.rs`\n\n## How to run it\n`make run`\n\n## Rulings\n- 2026-01-02 keep ids in `lib/id.rs`: \"ids stay opaque\"\n- 2026-02-03 ids are minted in `lib/id.rs`: \"mint in one place\"\n\n## Known departures\n- the old page `web/legacy.rs` hand-rolls tables; fixed by sp-abc123\n";

fn tree(paths: &'static [&'static str]) -> impl Fn(&str) -> bool {
    move |p| paths.contains(&p)
}

#[test_id(tn7wq3k)]
#[test]
fn a_renamed_surfaces_pointer_gives_a_corrected_brief_that_passes_the_check_in_the_new_tree() {
    let brief = BRIEF.replace("example: `web/cards.rs`", "example: `lib/id.rs`");
    let new = tree(&["web/cards_page.rs", "lib/id.rs", "web/legacy.rs"]);
    let renames = [("web/cards.rs".to_string(), "web/cards_page.rs".to_string())];
    let found = broken_pointers(&brief, &new, &renames);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].kind, Kind::Surfaces);
    let Correction::Renamed(text) = surfaces_correction(&brief, &found, &new, &renames) else {
        panic!("a rename needs no judgement");
    };
    assert!(text.contains("`web/cards_page.rs`") && !text.contains("`web/cards.rs`"));
    assert_eq!(crate::brief::check(&text, &new), vec![]);
}

#[test_id(t1qp6vd)]
#[test]
fn a_removed_surfaces_path_is_judged_only_when_nothing_else_stands_in_the_way() {
    let brief = BRIEF.replace("example: `web/cards.rs`", "example: `lib/id.rs`");
    let gone = tree(&["lib/id.rs", "web/legacy.rs"]);
    let found = broken_pointers(&brief, &gone, &[]);
    assert_eq!(
        surfaces_correction(&brief, &found, &gone, &[]),
        Correction::Judged
    );
    let worse = tree(&["web/legacy.rs"]);
    let found = broken_pointers(&brief, &worse, &[]);
    assert_eq!(
        surfaces_correction(&brief, &found, &worse, &[]),
        Correction::Left
    );
    let shared = broken_pointers(BRIEF, &gone, &[]);
    assert_eq!(shared[0].kind, Kind::Pointer, "Conventions names it too");
}

#[test_id(t4dgs6p)]
#[test]
fn a_pointer_that_went_without_a_rename_is_an_amendment_with_no_text_to_propose() {
    let found = broken_pointers(BRIEF, &tree(&["lib/id.rs", "web/legacy.rs"]), &[]);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].text, None);
    assert!(broken_pointers(BRIEF, &|_| true, &[]).is_empty());
}

#[test_id(tf29ahz)]
#[test]
fn a_surface_the_brief_does_not_list_is_proposed_as_a_surfaces_entry_and_a_listed_one_is_not() {
    let a = unlisted_surface(BRIEF, "topic", "decks/changed", "web/decks.rs").expect("unlisted");
    let text = a.text.as_deref().unwrap();
    assert!(text.contains("- decks/changed (topic): served by `web/decks.rs`"));
    assert!(crate::brief::surfaces(text)
        .iter()
        .any(|s| s.paths == ["web/decks.rs"]));
    assert_eq!(
        unlisted_surface(BRIEF, "page", "cards", "web/cards.rs"),
        None
    );
}

#[test_id(tk5y8mc)]
#[test]
fn a_departure_whose_fixer_landed_is_proposed_for_striking_only_once_its_check_finds_it_gone() {
    let landed = ["sp-abc123".to_string()];
    let none = |_: &str, _: &str| false;
    let gone = fixed_departures(BRIEF, &landed, &tree(&["lib/id.rs"]), &none);
    assert_eq!(gone.len(), 1);
    let text = gone[0].text.as_deref().unwrap();
    assert!(!text.contains("web/legacy.rs") && text.contains("## Known departures"));
    let still = fixed_departures(BRIEF, &landed, &tree(&["web/legacy.rs"]), &none);
    assert!(still.is_empty(), "the path is still there: {still:?}");
    let other = ["sp-zzz999".to_string()];
    assert!(fixed_departures(BRIEF, &other, &tree(&[]), &none).is_empty());
}

#[test_id(tp3r0ve)]
#[test]
fn a_departure_with_a_still_clause_is_gone_when_its_needle_is_no_longer_in_its_path() {
    let brief = "## Known departures\n- tables are hand-rolled; still: `hand_table(` in `web/t.rs`; fixed by sp-abc123\n";
    let landed = ["sp-abc123".to_string()];
    let has = |_: &str, _: &str| true;
    let hasnt = |_: &str, _: &str| false;
    assert!(fixed_departures(brief, &landed, &|_| true, &has).is_empty());
    assert_eq!(fixed_departures(brief, &landed, &|_| true, &hasnt).len(), 1);
}

#[test_id(tz1u9xe)]
#[test]
fn rulings_a_landing_touched_or_two_on_one_path_are_flagged_for_judgement() {
    let touched = rulings_to_judge(BRIEF, &["lib/id.rs".to_string()]);
    assert!(
        touched.iter().any(|t| t.contains("changed lib/id.rs")),
        "{touched:?}"
    );
    let pair = rulings_to_judge(BRIEF, &[]);
    assert_eq!(pair.len(), 1, "{pair:?}");
    assert!(pair[0].starts_with("two rulings point at lib/id.rs"));
}

#[test_id(tr1k6bh)]
#[test]
fn a_ruling_to_judge_is_one_amendment_with_no_text_and_the_same_line_keeps_its_key() {
    let one = ruling_amendments(BRIEF, &[]);
    let again = ruling_amendments(BRIEF, &["web/other.rs".to_string()]);
    assert_eq!(one.len(), 1);
    assert!(one[0].text.is_none() && one[0].kind == Kind::Ruling);
    assert_eq!(
        one[0].key, again[0].key,
        "a later landing sees the same amendment"
    );
}
