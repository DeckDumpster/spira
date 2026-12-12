#[test_id(t0223pg)]
#[test]
fn verbs_are_stated_with_no_config_or_socket_and_nothing_is_written() {
    testkit::assert_states_verbs("rebuild", "probe");
}
