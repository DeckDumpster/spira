use spira_test_id::test_id;
const DISPATCHED: &str = "\
    brief-check depart look machinery overrule rule";

#[test_id(ts90bfu)]
#[test]
fn verbs_are_stated_with_no_config_or_socket_and_nothing_is_written() {
    testkit::assert_states_verbs("steward", DISPATCHED);
}
