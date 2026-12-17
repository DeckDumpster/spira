const DISPATCHED: &str = "\
    amend contract czar-fence dep drop event external-ref \
    file label lint pilgrimage";

#[test_id(t90m0qk)]
#[test]
fn verbs_are_stated_with_no_config_or_socket_and_nothing_is_written() {
    testkit::assert_states_verbs("bead", DISPATCHED);
}
