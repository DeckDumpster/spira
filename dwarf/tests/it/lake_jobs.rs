//! The shipping pass's store read, through the real `spira-lc` over a served store.

use testkit::filing_store::FilingStore;

#[test_id(tlkjb01)]
#[test]
fn more_ids_than_one_argument_can_hold_still_read_their_rows_and_content() {
    let store = FilingStore::serving("lake-jobs", &[]);
    let made = store.ok(&["content", "create", "A job", "--silent", "-l", "repo:demo"]);
    let id = made.lines().last().expect("an id").trim().to_string();
    store.ok(&["create-bead", &id, "--repo", "demo", "--ready"]);

    let mut ids: Vec<String> = (0..14_000).map(|n| format!("zz-{n:07}")).collect();
    ids.push(id.clone());
    assert!(ids.join(",").len() > 131_072);

    let lc = || Ok(store.command(&testkit::bin_exe("spira-lc")));
    let jobs = dwarf::lake_jobs::read(&lc, &ids).expect("the read is answered");

    assert_eq!(jobs.keys().collect::<Vec<_>>(), [&id]);
    let job = &jobs[&id];
    assert!(job.show.contains(&id), "{}", job.show);
    assert!(
        job.content.as_deref().is_some_and(|c| c.contains("A job")),
        "{:?}",
        job.content
    );
}

#[test_id(tlkjb02)]
#[test]
fn a_spira_lc_that_fails_is_an_error_not_an_empty_answer() {
    let lc = || {
        let mut c = std::process::Command::new("sh");
        c.args(["-c", "exit 2"]);
        Ok(c)
    };
    let err = dwarf::lake_jobs::read(&lc, &["zz-1".to_string()])
        .err()
        .expect("an error");
    assert!(err.contains("exited"), "{err}");
}
