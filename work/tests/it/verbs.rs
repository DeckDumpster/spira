const DISPATCHED: &str = "\
    ack ask blocked census checks cite-check close-other crates dep-add done fence file \
    file-followup groom hel help incident issue label-add label-remove landing-pass law list logs \
    mender note note-on open-items pass-done prime queue read relate reopen review search sheet show \
    sop split stack-on statute-check strand submit superseded-by test";

#[test_id(trh8mt8)]
#[test]
fn verbs_are_stated_with_no_config_or_socket_and_nothing_is_written() {
    testkit::assert_states_verbs("work", DISPATCHED);
}
