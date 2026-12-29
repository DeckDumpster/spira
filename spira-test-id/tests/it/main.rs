#[macro_use]
extern crate spira_test_id;

mod expand;
mod id;
mod refuse;

#[path = "../../src/id.rs"]
mod rule;

#[path = "../../src/mark.rs"]
mod mark;
