const DISPATCHED: &str = "\
    amend backfill-drafted-by contract czar-fence decline-draft dep drop event external-ref \
    file label lint owed-done pilgrimage withdraw-decline";

#[test_id(t90m0qk)]
#[test]
fn verbs_are_stated_with_no_config_or_socket_and_nothing_is_written() {
    testkit::assert_states_verbs("bead", DISPATCHED);
}
