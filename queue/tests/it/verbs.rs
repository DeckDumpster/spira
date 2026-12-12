const DISPATCHED: &str = "\
    abandon absolve backfill-carriers batch check-config claim eject flush forced-suites \
    hand-land help land-local mode-switch open-batch protect publish publish-settle \
    rebase-waiting regate release resubmit revert rework rollback-local round settle-landed \
    stats step submit to-forge to-local verdict";

#[test_id(tbs1b83)]
#[test]
fn verbs_are_stated_with_no_config_or_socket_and_nothing_is_written() {
    testkit::assert_states_verbs("queue", DISPATCHED);
}
