use spira_config::process::parse_bool;

const KEY: &str = "SPIRA_TEST_REVIEW_ARMED";

#[test_id(tb0o1r4)]
#[test]
fn a_boolean_is_read_as_spira_config_renders_it_and_anything_else_is_refused_naming_the_key() {
    assert_eq!(parse_bool(KEY, "true"), Ok(true));
    assert_eq!(parse_bool(KEY, "false"), Ok(false));
    for bad in ["1", "0", "", "yes", "True"] {
        let e = parse_bool(KEY, bad).unwrap_err();
        assert!(e.contains(KEY), "{e}");
    }
}
