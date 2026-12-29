//! What the look at the live builders' files costs, which the collector and the snapshot's file
//! watch both take.

use testkit::scaling::{count, live_builders, shape, Seeded};

// covers: UC-cockpit-observability-55
#[test_id(td1r2qy)]
#[test]
fn the_stamp_of_the_builders_files_reads_nothing_of_finished_work() {
    let hosts = Seeded::new(|history| {
        let host = testkit::TempDir::new("stamp-scaling");
        history.seed_run(host.path());
        host
    });
    let got = shape("cockpit-collect and cockpit-snapshot", |history, beads| {
        let run = hosts.at(history).path();
        live_builders(run, beads);
        count(|| cockpit_collect::probes::inputs::dwarf_writes(run, true)).1
    });
    assert_eq!(got, Ok(()));
}
