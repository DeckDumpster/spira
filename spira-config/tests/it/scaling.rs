//! What a build folder's lease and release cost as the pool fills.

use spira_config::build_dir::{lease_for, HolderKind};
use testkit::scaling::{count, shape, Seeded};

// covers: UC-cockpit-observability-55
#[test_id(tnhe6x5)]
#[test]
fn a_lease_and_a_release_read_nothing_of_the_folders_they_do_not_take() {
    let hosts = Seeded::new(|history| {
        let host = testkit::TempDir::new("lease-scaling");
        for (n, tree) in history
            .seed_trees(&host.path().join("old"))
            .iter()
            .enumerate()
        {
            let slot = host.path().join(format!("builds/spira/{}", n + 100));
            std::fs::create_dir_all(slot.parent().unwrap()).unwrap();
            std::fs::rename(tree, &slot).unwrap();
            std::fs::write(slot.with_extension("lock"), "").unwrap();
        }
        host
    });
    let got = shape("build lease and release", |history, beads| {
        let bases = vec![hosts.at(history).path().join("builds")];
        count(|| {
            let leases: Vec<_> = (0..beads)
                .map(|n| {
                    lease_for(&bases, &format!("zz-{n}"), "spira", 1000, HolderKind::Dwarf)
                        .expect("a lease")
                })
                .collect();
            for lease in leases {
                lease.release();
            }
        })
        .1
    });
    assert_eq!(got, Ok(()));
}
