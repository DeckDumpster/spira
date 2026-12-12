const DISPATCHED: &str = "\
    close comment post reply seen status verdict";

#[test_id(tr9n3ra)]
#[test]
fn verbs_are_stated_with_no_config_or_socket_and_nothing_is_written() {
    testkit::assert_states_verbs("design-review", DISPATCHED);
}
