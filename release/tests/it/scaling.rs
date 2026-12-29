//! What a read of the activation records costs as releases pile up.

use testkit::scaling::{count, shape, History, Seeded};

// covers: UC-cockpit-observability-55
#[test_id(tbetiew)]
#[test]
fn the_activation_read_does_not_read_every_release_ever_recorded() {
    let hosts = Seeded::new(|history| {
        let host = testkit::TempDir::new("release-scaling");
        let records = match history {
            History::Small => 10,
            History::Large => 2_000,
        };
        for n in 0..records {
            let r = release::machine::Release {
                sha: format!("{n:040x}"),
                events: Vec::new(),
            };
            release::machine::save(host.path(), &r).unwrap();
        }
        host
    });
    let got = shape("release", |history, _| {
        count(|| release::machine::all(hosts.at(history).path()).unwrap()).1
    });
    assert_eq!(got, Ok(()));
}
