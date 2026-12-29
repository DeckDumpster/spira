//! `dwarf tidy-run` over a run folder: what stays, what moves, and the way back.

use std::collections::BTreeMap;
use std::path::Path;

use dwarf::ship_pass::Job;
use dwarf::tidy_run::{run, Host};
use testkit::TempDir;

fn states(ids: &[String]) -> Result<BTreeMap<String, Job>, String> {
    Ok(ids
        .iter()
        .filter(|id| *id != "zz-norow")
        .map(|id| {
            let state = if id == "zz-open" { "READY" } else { "DONE" };
            let show = format!(
                r#"{{"bead":{{"bead_id":"{id}","state":"{state}","tip":"abc","persona":"builder","holds":[]}},"delivery":null}}"#
            );
            (id.clone(), Job { show, content: None })
        })
        .collect())
}

fn tidy(run_dir: &Path, args: &[&str]) -> (i32, String) {
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    let host = || {
        Ok(Host {
            run: run_dir.to_path_buf(),
            queue: run_dir.join("queue"),
            prefix: "zz".into(),
            now: 7,
        })
    };
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run(&args, host, &states, &mut out, &mut err);
    out.extend(err);
    (code, String::from_utf8(out).unwrap())
}

fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .filter(|e| e.path().is_file())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

const STAYS: [&str; 5] = [
    "hold-zz-held.pid",
    "zz-held.task.md",
    "zz-open.task.md",
    "zz-unsent.log",
    "zz-unshipped.saga",
];
const LEAVES: [&str; 5] = [
    "ctx-operator.ptr.1",
    "release-activate-abc123.log",
    "zz-bare.task.md",
    "zz-norow.saga",
    "zz-shipped.saga",
];

fn planted() -> TempDir {
    let t = TempDir::new("tidy-run");
    for name in STAYS.iter().chain(&LEAVES) {
        std::fs::write(t.path().join(name), "x").unwrap();
    }
    std::fs::write(
        t.path().join("hold-zz-held.pid"),
        std::process::id().to_string(),
    )
    .unwrap();
    std::fs::create_dir_all(t.path().join("ship")).unwrap();
    std::fs::write(t.path().join("ship/shipped"), "job zz-shipped\n").unwrap();
    t
}

// covers: UC-dwarf-execution-29
#[test_id(thist05)]
#[test]
fn unshipped_and_live_items_stay_and_what_moved_comes_back() {
    let t = planted();
    let dir = t.path();
    let before = names(dir);

    let (code, said) = tidy(dir, &["--dry-run"]);
    assert_eq!(code, 0, "{said}");
    assert_eq!(names(dir), before);
    assert!(!dir.join("history").exists());

    let (code, said) = tidy(dir, &[]);
    assert_eq!(code, 0, "{said}");
    let mut kept = names(dir);
    kept.retain(|n| n != "landing.lock");
    assert_eq!(kept, STAYS, "{said}");
    assert!(dir.join("history/zz-shipped/zz-shipped.saga").is_file());
    assert!(dir
        .join("release-logs/release-activate-abc123.log")
        .is_file());

    let record = dir.join("history/moves-7").display().to_string();
    let (code, said) = tidy(dir, &["--undo", &record]);
    assert_eq!(code, 0, "{said}");
    let back = names(dir);
    for name in LEAVES.iter().filter(|n| !n.starts_with("ctx-")) {
        assert!(back.contains(&name.to_string()), "{name}: {back:?}");
    }
    assert!(!back.contains(&"ctx-operator.ptr.1".to_string()));
}

// covers: UC-dwarf-execution-29
#[test_id(thist06)]
#[test]
fn a_held_landing_lock_refuses_the_move() {
    let t = planted();
    let lock = std::fs::File::create(t.path().join("landing.lock")).unwrap();
    // SAFETY: the descriptor is open for the whole test.
    unsafe { libc::flock(std::os::fd::AsRawFd::as_raw_fd(&lock), libc::LOCK_EX) };
    let before = names(t.path());
    let (code, said) = tidy(t.path(), &[]);
    assert_eq!(code, 1, "{said}");
    assert!(said.contains("a landing round is running"), "{said}");
    assert_eq!(names(t.path()), before);
}
