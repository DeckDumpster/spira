//! The attribute on a well-formed id.

#[test_id(to2hwmc)]
#[test]
fn a_test_is_listed_under_its_name_and_its_id() {
    assert!(
        module_path!().ends_with("::a_test_is_listed_under_its_name_and_its_id"),
        "{}",
        module_path!()
    );
    fn here() {}
    let name = std::any::type_name_of_val(&here);
    let mut tail = name.rsplit("::");
    assert_eq!(tail.next(), Some("here"), "{name}");
    let id = tail.next().expect(name);
    assert_eq!(
        (id.len(), id.starts_with('t')),
        (7, true),
        "the segment before the body is the id: {name}"
    );
    assert_eq!(
        tail.next(),
        Some("a_test_is_listed_under_its_name_and_its_id"),
        "{name}"
    );
}

#[test_id(tbhszxq)]
#[test]
#[should_panic(expected = "kept")]
fn an_attribute_beside_the_id_is_kept() {
    panic!("kept");
}

#[test_id(tn450aq)]
#[test]
fn a_test_returning_a_result_runs_under_its_id() -> Result<(), String> {
    Ok(())
}

#[test_id(tjzemt1)]
#[ignore = "needs nested containers"]
pub fn marked_probe() -> &'static str {
    module_path!()
}

#[test_id(tos5zbo)]
#[test]
fn a_marked_test_is_listed_under_the_module_the_harness_reads() {
    let path = marked_probe::needs_nested_containers::tjzemt1();
    assert!(
        path.ends_with("::marked_probe::needs_nested_containers"),
        "{path}"
    );
    assert_eq!(crate::mark::MODULE, "needs_nested_containers");
    assert_eq!(crate::mark::marks(crate::mark::NESTED_CONTAINERS), Ok(true));
}
