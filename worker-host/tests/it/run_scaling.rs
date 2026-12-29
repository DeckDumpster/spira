// What each program that looks in the run folder for a live builder asks of the kernel, as
// builders and finished items' files grow. Each program that breaks the shape is named.

use testkit::scaling::{count, live_builders, shape, Counts, Seeded};

#[test_id(tz4kd1n)]
// covers: UC-cockpit-observability-55
#[test]
fn no_look_in_the_run_folder_grows_with_finished_work() {
    let hosts = Seeded::new(|history| {
        let host = testkit::TempDir::new("run-scaling");
        history.seed_run(&host.path().join("run"));
        // A host that has named a builder before; without it the first take reads one file less.
        std::fs::write(host.path().join("run/.dwarf-name-cursor"), "0").unwrap();
        for n in 0..testkit::scaling::BEADS[testkit::scaling::BEADS.len() - 1] {
            std::fs::create_dir_all(host.path().join(format!("mail/dwarf-zz-idle{n}/new")))
                .unwrap();
        }
        host
    });
    let status = |_: &str| rebase_stale::seam::BeadStatus::Unreachable;
    type Look<'a> = Box<dyn Fn(&std::path::Path, &[String]) + Sync + 'a>;
    let looks: Vec<(&str, Look)> = vec![
        (
            "dwarf",
            Box::new(|run, ids| {
                for id in ids {
                    dwarf::naming::dwarf_name_take(run, "builder");
                    assert!(dwarf::stop::live_identity(run, id, 0).is_some());
                }
            }),
        ),
        (
            "held-inputs",
            Box::new(|run, _| {
                held_inputs::dwarf_writes(run, true);
            }),
        ),
        // Asked of items nobody holds, so no early match cuts the listing short.
        (
            "rebase-stale",
            Box::new(|run, ids| {
                for n in 0..ids.len() {
                    rebase_stale::holder::witness_with(run, &format!("zz-idle{n}"), &status);
                }
            }),
        ),
        (
            "bead",
            Box::new(|run, ids| {
                let mail = run.join("../mail");
                for n in 0..ids.len() {
                    let (run, mail) = (run.to_str().unwrap(), mail.to_str().unwrap());
                    assert!(!bead::claimdesc::live_dwarf(
                        &format!("zz-idle{n}"),
                        run,
                        mail
                    ));
                }
            }),
        ),
        (
            "hel",
            Box::new(|run, ids| {
                for id in ids {
                    assert_eq!(hel::reap::holder_pids(run, id).len(), 1);
                }
            }),
        ),
        (
            "queue",
            Box::new(|run, ids| {
                for _ in ids {
                    queue::ops::landing_log_rotated(run);
                }
            }),
        ),
        (
            "spira-pub",
            Box::new(|run, ids| {
                for _ in ids {
                    spira_pub::standing::world(
                        &spira_pub::report::Reporter::new("t"),
                        run,
                        "t",
                        "t",
                    );
                }
            }),
        ),
    ];
    let mut broken = Vec::new();
    for (program, look) in &looks {
        let got = shape(program, |history, beads| -> Counts {
            let run = hosts.at(history).path().join("run");
            let ids = live_builders(&run, beads);
            count(|| look(&run, &ids)).1
        });
        broken.extend(got.err());
    }
    assert!(broken.is_empty(), "{}", broken.join("\n"));
}
