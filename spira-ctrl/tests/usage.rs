#[macro_use]
extern crate spira_test_id;

use std::process::Command;

#[test_id(tpmwip2)]
#[test]
fn usage_names_the_binary_that_ships() {
    let out = Command::new(env!("CARGO_BIN_EXE_ctrl")).output().unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(said.contains("\n  ctrl suspend <subject> "), "{said}");
}
