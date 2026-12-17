const DISPATCHED: &str = "\
    bash-stdin capacity direct dwarf-named fast-tier pin-exec search-fence stop tools-fence transcript";

#[test_id(tcj44rq)]
#[test]
fn verbs_are_stated_with_no_config_or_socket_and_nothing_is_written() {
    testkit::assert_states_verbs("dwarf", DISPATCHED);
}
