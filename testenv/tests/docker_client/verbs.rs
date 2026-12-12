use spira_test_id::test_id;
const DISPATCHED: &str = "\
    container lint owed plan preflight sandbox-supervise session-reap shots status test-bins \
    testdb ui wait warm";

#[test_id(tws67x6)]
#[test]
fn verbs_are_stated_with_no_config_or_socket_and_nothing_is_written() {
    testkit::assert_states_verbs("testenv", DISPATCHED);
}
