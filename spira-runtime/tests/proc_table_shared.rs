//! The periodic tasks that look for processes share one process table: after the first walk,
//! none of them reads `/proc` again inside the table's window (sp-fscaez).

#[macro_use]
extern crate spira_test_id;
use runtime::ports::thread_read_calls;
use runtime::usage::{sample, Roots};
use sentinel::tower;
use spira_runtime::tasks::e::watch_testenv_cap;

/// What a call after the first may still read: files under the temp dirs (the config fixture) and, for
/// `sample`, the one process's own `self/cgroup` and `self/mountinfo`. Not a walk of `/proc`.
const OWN_FILE_READS: u64 = 16;

/// A fixture cgroup tree holding the one podman scope that makes `sample` look up container names.
fn cgroup_with_a_scope(root: &std::path::Path) {
    let own = std::fs::read_to_string(format!("{}/self/cgroup", system_paths::PROC)).unwrap();
    let own = own.lines().last().unwrap().rsplit(':').next().unwrap().trim_start_matches('/').to_string();
    let parts: Vec<&str> = own.split('/').collect();
    let manager = match parts.iter().position(|c| c.starts_with("user@") && c.ends_with(".service")) {
        Some(i) => parts[..=i].join("/"),
        None => parts[..parts.len().saturating_sub(1)].join("/"),
    };
    std::fs::create_dir_all(root.join(manager).join("app.slice/libpod-abc.scope")).unwrap();
}

fn reads(f: impl FnOnce()) -> u64 {
    let before = thread_read_calls().expect("syscr is readable");
    f();
    thread_read_calls().unwrap().saturating_sub(before + 1)
}

#[test_id(twjgj3u)]
#[test]
fn every_walker_after_the_first_reads_the_shared_process_table_not_proc() {
    let t = testkit::TempDir::new("proc-table-shared");
    let run_dir = t.path().display().to_string();
    let toml = spira_config::process::fixture_toml(t.path(), &[("SPIRA_RUN", &run_dir)]);
    let home = spira_config::process::fixture_home().display().to_string();
    let _env = testkit::env(&[("SPIRA_TOML", toml.to_str()), ("SPIRA_HOME", Some(&home)), ("SPIRA_RELEASE", None), ("SPIRA_LOAD_FENCE_COMMS", Some("no-such-comm"))]);
    let cgroup = t.path().join("cgroup");
    cgroup_with_a_scope(&cgroup);
    let roots = Roots { cgroup, sys: t.path().join("sys"), bases: vec![t.path().join("builds")], tmp: t.path().join("tmp"), ..Roots::live(t.path()) };
    let carry = tower::Carry::default();
    spira_config::process::with_fresh(|| {
        let first = reads(|| {
            watch_testenv_cap::observe(&run_dir).unwrap();
        });
        assert!(first > 0, "the first walk reads the table from /proc: {first}");
        let mut later = vec![];
        for check in ["load-fence-check", "lock-holders-check", "sccache-wedge-check"] {
            later.push((check, reads(|| drop(tower::run(check, &carry)))));
        }
        later.push(("usage::sample", reads(|| drop(sample(&roots)))));
        later.push(("testenv_cap.observe", reads(|| drop(watch_testenv_cap::observe(&run_dir)))));
        for (what, n) in later {
            assert!(n <= OWN_FILE_READS, "{what} read {n} times after the table was held (first walk: {first})");
        }
    })
    .unwrap();
}
