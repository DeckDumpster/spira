use crate::{text, Server, World};

#[test_id(tqd99zc)]
#[test]
fn a_bead_created_through_a_serving_store_is_shown_by_the_next_caller() {
    let w = World::new(&[]);
    let _server = Server::start(&w);
    let made = w.run(&["create-bead", "sp-a", "--ready"]);
    assert!(made.status.success(), "{}", text(&made.stderr));
    let shown = w.run(&["show", "sp-a"]);
    assert!(shown.status.success(), "{}", text(&shown.stderr));
    assert!(
        text(&shown.stdout).contains("sp-a"),
        "{}",
        text(&shown.stdout)
    );
}

#[test_id(t6jepft)]
#[test]
fn a_bead_nobody_created_is_not_shown() {
    let w = World::new(&[]);
    let _server = Server::start(&w);
    let shown = w.run(&["show", "sp-none"]);
    assert_eq!(
        shown.status.code(),
        Some(1),
        "a served store with no such bead refuses (a store not answering exits 2): {}",
        text(&shown.stderr)
    );
}

#[test_id(t4ruggq)]
#[test]
fn republish_dependents_is_a_verb_the_serving_store_answers_and_a_store_with_no_planning_plane_cannot_tell(
) {
    let w = World::new(&[]);
    let _server = Server::start(&w);
    let made = w.run(&["create-bead", "sp-a", "--ready"]);
    assert!(made.status.success(), "{}", text(&made.stderr));
    let asked = w.run(&["republish-dependents", "--changed", "sp-a"]);
    let said = format!("{}{}", text(&asked.stdout), text(&asked.stderr));
    assert_eq!(asked.status.code(), Some(2), "{said}");
    assert!(
        said.contains("republish-dependents") && !said.contains("usage: spira-lc"),
        "a served verb names itself and is no usage line: {said}"
    );
}

#[test_id(tvh750v)]
#[test]
fn republish_dependents_refuses_a_call_naming_more_records_than_one_takes() {
    let w = World::new(&[]);
    let _server = Server::start(&w);
    let many = (0..101)
        .map(|n| format!("sp-{n}"))
        .collect::<Vec<_>>()
        .join(",");
    let asked = w.run(&["republish-dependents", "--changed", &many]);
    let said = format!("{}{}", text(&asked.stdout), text(&asked.stderr));
    assert!(!asked.status.success(), "{said}");
    assert!(said.contains("at most 100"), "{said}");
}

#[test_id(tu3d8rx)]
#[test]
fn with_a_lease_it_cannot_reach_a_change_is_refused_and_logged() {
    let dir = testkit::TempDir::new("lease-unreachable");
    let key = dir.path().join("lease.env");
    std::fs::write(
        &key,
        "AWS_ACCESS_KEY_ID=k\nAWS_SECRET_ACCESS_KEY=s\nAWS_DEFAULT_REGION=r\nAWS_ENDPOINT_URL_S3=http://127.0.0.1:9\n",
    )
    .unwrap();
    let w = World::new(&[
        ("SPIRA_LEASE_URL", "s3://b/lease/active.json"),
        ("SPIRA_LEASE_KEY_FILE", key.to_str().unwrap()),
    ]);
    let _server = Server::start(&w);
    let made = w.run(&["create-bead", "sp-a", "--ready"]);
    assert_eq!(made.status.code(), Some(2), "{}", text(&made.stdout));
    let said = text(&made.stderr);
    assert!(
        said.contains("does not hold the active-installation lease"),
        "{said}"
    );
    let read = w.run(&["list", "--live"]);
    assert!(read.status.success(), "{}", text(&read.stderr));
    let checked = w.run(&["lease", "check"]);
    assert_eq!(checked.status.code(), Some(3), "{}", text(&checked.stdout));
    // The line is queued, so it can land after the answer.
    let log = w.dir.join("run/lease.log");
    let end = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let said = std::fs::read_to_string(&log).unwrap_or_default();
        if said.contains("refused change to work: create-bead sp-a --ready") {
            return;
        }
        assert!(std::time::Instant::now() < end, "lease.log says: {said:?}");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}
