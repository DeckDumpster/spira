const DISPATCHED: &str =
    "audit case code enact list point render-memories retire show system-prompt-split";

#[test_id(t8s7o2y)]
#[test]
fn verbs_are_stated_with_no_config_or_socket_and_nothing_is_written() {
    testkit::assert_states_verbs("rule", DISPATCHED);
}
