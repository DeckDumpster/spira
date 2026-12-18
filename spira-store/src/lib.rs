#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
/// The metadata key a fix item records the test it fixes under.
pub const FLIP_TEST_KEY: &str = "flip_test";

pub mod askers;
pub mod asks;
pub mod bias;
pub mod history;
pub mod incident;
pub mod incoming_hold;
pub mod lc_call;
pub mod lc_state;
pub mod lifecycle_row;
pub mod planning;
pub mod session_door;
