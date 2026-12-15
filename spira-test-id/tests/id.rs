//! The id rule, included as the source file the package carries.

#[macro_use]
extern crate spira_test_id;

#[path = "../src/id.rs"]
mod id;

use id::{check_id, GRAMMAR};

fn refusal(id: &str) -> String {
    check_id(id).expect_err(id)
}

#[test_id(tg6xsaf)]
#[test]
fn a_well_formed_id_is_accepted() {
    assert_eq!(check_id("t7k3m9q"), Ok(()));
    assert_eq!(check_id("t000000"), Ok(()));
    assert_eq!(check_id("tzzzzzz"), Ok(()));
}

#[test_id(t0v5ywe)]
#[test]
fn an_id_of_the_wrong_length_is_refused_with_the_grammar() {
    for id in ["", "t", "t7k3m9", "t7k3m9qq", "t7k3m9q0"] {
        let why = refusal(id);
        assert!(why.contains(GRAMMAR), "{id:?}: {why}");
    }
}

#[test_id(tin3kcd)]
#[test]
fn an_id_without_the_leading_t_is_refused_with_the_grammar() {
    let why = refusal("x7k3m9q");
    assert!(why.contains(GRAMMAR), "{why}");
    assert!(why.contains("x7k3m9q"), "{why}");
}

#[test_id(tue9dc9)]
#[test]
fn an_upper_case_or_other_character_is_refused_with_the_grammar() {
    for id in ["tK3m9q7", "T7k3m9q", "t7k3-9q", "t7k3m9_", "t7k3m9é"] {
        let why = refusal(id);
        assert!(why.contains(GRAMMAR), "{id:?}: {why}");
    }
}
