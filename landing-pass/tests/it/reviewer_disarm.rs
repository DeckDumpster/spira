//! Disarming the test code reviewer, through the real `spira-config`.

use spira_config::writers::{writer_of, Writer};

#[test_id(t45ueii)]
#[test]
fn disarming_the_reviewer_is_recorded_as_a_programs_write() {
    let d = testkit::TempDir::new("landing-pass-disarm");
    let toml =
        spira_config::process::fixture_toml(d.path(), &[("SPIRA_TEST_REVIEW_ARMED", "true")]);
    let program = testkit::bin_exe("spira-config");

    landing_pass::real::disarm_reviewer_in(program.to_str().unwrap(), toml.to_str().unwrap())
        .unwrap();

    assert_eq!(
        writer_of(std::slice::from_ref(&toml), "spira.test_review_armed").unwrap(),
        Some(Writer::Program)
    );
}
