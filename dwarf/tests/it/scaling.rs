//! What a builder's heartbeat costs: with each builder beating, and with old worktrees behind.

use std::path::PathBuf;

use dwarf::trace::{lstat_mtime, LastWrite};
use testkit::scaling::{count, shape, Seeded, BEADS};

// covers: UC-cockpit-observability-55
#[test_id(td2wllw)]
#[test]
fn a_heartbeat_reads_its_own_tree_and_no_old_one() {
    let hosts = Seeded::new(|history| {
        let host = testkit::TempDir::new("heartbeat-scaling");
        history.seed_run(&host.path().join("run"));
        history.seed_trees(&host.path().join("run/worktree"));
        for n in 0..BEADS[BEADS.len() - 1] {
            let live = host.path().join(format!("run/worktree/zz-live{n}"));
            std::fs::create_dir_all(&live).unwrap();
            std::fs::write(live.join("a.rs"), "x").unwrap();
        }
        host
    });
    let got = shape("dwarf", |history, beads| {
        let run = hosts.at(history).path().join("run");
        count(|| {
            for n in 0..beads {
                let wt = run.join(format!("worktree/zz-live{n}"));
                LastWrite::default().newest(
                    &wt,
                    || Some(wt.join("a.rs")),
                    || vec![PathBuf::from("a.rs")],
                    lstat_mtime,
                );
            }
        })
        .1
    });
    assert_eq!(got, Ok(()));
}
