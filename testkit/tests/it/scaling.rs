//! The counter and the shape, each shown to name an offender planted for it.

use testkit::scaling::{count, shape, History};
use testkit::TempDir;

fn host(history: History) -> TempDir {
    let d = TempDir::new("scaling");
    for n in 0..history.finished_files().min(2_000) {
        std::fs::write(d.path().join(format!("sp-old{n}.log")), "").unwrap();
    }
    d
}

// covers: UC-cockpit-observability-55
#[test_id(tw0a2dw)]
#[test]
fn a_count_sees_each_class_of_call_from_threads_the_work_starts() {
    let d = TempDir::new("scaling-count");
    let file = d.path().join("f");
    std::fs::write(&file, "x").unwrap();
    let ((), got) = count(|| {
        std::thread::scope(|s| {
            s.spawn(|| {
                for _ in 0..5 {
                    std::fs::metadata(&file).unwrap();
                    std::fs::read(&file).unwrap();
                    assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 1);
                }
            });
        });
        std::process::Command::new("true").status().unwrap();
    });
    assert!(got.file_checks >= 5, "{got:?}");
    assert!(got.file_opens >= 10, "{got:?}");
    assert!(got.folder_reads >= 10, "{got:?}");
    assert!(got.programs >= 1, "{got:?}");
}

// covers: UC-cockpit-observability-55
#[test_id(t3jz6aq)]
#[test]
fn a_program_that_reads_one_file_a_bead_has_the_shape() {
    let got = shape("per-bead", |history, beads| {
        let d = host(history);
        count(|| {
            for _ in 0..beads {
                std::fs::metadata(d.path()).unwrap();
            }
        })
        .1
    });
    assert_eq!(got, Ok(()));
}

// covers: UC-cockpit-observability-55
#[test_id(tp65g2j)]
#[test]
fn a_program_that_lists_the_history_is_named_as_growing_with_it() {
    let got = shape("lister", |history, _| {
        let d = host(history);
        count(|| std::fs::read_dir(d.path()).unwrap().count()).1
    });
    let said = got.unwrap_err();
    assert!(
        said.starts_with("lister: folder reads: grows with history"),
        "{said}"
    );
}

// covers: UC-cockpit-observability-55
#[test_id(t07iqse)]
#[test]
fn a_program_that_checks_every_pair_of_beads_is_named_as_more_than_linear() {
    let got = shape("pairs", |_, beads| {
        count(|| {
            for _ in 0..beads * beads {
                std::fs::metadata("/").unwrap();
            }
        })
        .1
    });
    let said = got.unwrap_err();
    assert!(said.contains("file checks: more than linear"), "{said}");
}
