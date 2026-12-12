const DISPATCHED: &str = "\
    archive count done ensure list read send sendmail";

#[test_id(tnhszro)]
#[test]
fn verbs_are_stated_with_no_config_or_socket_and_nothing_is_written() {
    testkit::assert_states_verbs("mail", DISPATCHED);
}
