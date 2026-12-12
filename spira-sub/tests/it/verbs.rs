const DISPATCHED: &str = "\
    add adopt channel drop follow hello list run session-start set";

#[test_id(tombczu)]
#[test]
fn verbs_are_stated_with_no_config_or_socket_and_nothing_is_written() {
    testkit::assert_states_verbs("spira-sub", DISPATCHED);
}
