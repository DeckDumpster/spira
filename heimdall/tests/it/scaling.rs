//! What heimdall's look at the builders' still periods costs as builders and finished files grow.

use testkit::scaling::{count, live_builders, shape, Seeded};

// covers: UC-cockpit-observability-55
#[test_id(tt8nwoz)]
#[test]
fn the_still_periods_are_read_without_listing_what_finished_work_left() {
    let hosts = Seeded::new(|history| {
        let host = testkit::TempDir::new("stills-scaling");
        history.seed_run(host.path());
        std::fs::create_dir_all(host.path().join("dwarf")).unwrap();
        host
    });
    let got = shape("spira-heimdall", |history, beads| {
        let run = hosts.at(history).path();
        let stills = run.join("dwarf");
        for e in std::fs::read_dir(&stills).unwrap() {
            std::fs::remove_file(e.unwrap().path()).unwrap();
        }
        for id in live_builders(run, beads) {
            let still = r#"{"since":1,"command":"c"}"#;
            std::fs::write(stills.join(format!("{id}.still")), still).unwrap();
        }
        let (found, counts) = count(|| heimdall::pass::stills(run));
        assert_eq!(found.len(), beads);
        counts
    });
    assert_eq!(got, Ok(()));
}
