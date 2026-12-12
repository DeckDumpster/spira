const DISPATCHED: &str = "\
    add change done help list show withdraw";

#[test_id(tssmvlx)]
#[test]
fn verbs_are_stated_with_no_config_or_socket_and_nothing_is_written() {
    testkit::assert_states_verbs("duty", DISPATCHED);
}
