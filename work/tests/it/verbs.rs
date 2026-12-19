const DISPATCHED: &str = "\
    ack ask blocked checks cite-check crates done file file-followup help issue law list logs \
    mender note note-on open-items prime read review search sheet show sop split stack-on \
    statute-check submit superseded-by test";

#[test_id(trh8mt8)]
#[test]
fn verbs_are_stated_with_no_config_or_socket_and_nothing_is_written() {
    testkit::assert_states_verbs("work", DISPATCHED);
}
