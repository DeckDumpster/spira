const DISPATCHED: &str = "\
    env-bootstrap export get init link-model-bin local-pass mark registry-index repo require \
    resolve retire rune schema set unit unmarked unset validate \
    writer";

#[test_id(tylbji0)]
#[test]
fn verbs_are_stated_with_no_config_or_socket_and_nothing_is_written() {
    testkit::assert_states_verbs("spira-config", DISPATCHED);
}
