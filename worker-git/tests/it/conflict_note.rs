// The note leg that adds a merge conflict to a cut, run against a scratch harness whose `bead.sh`
// records what it was asked to write.

use std::fs;

use batcher_cut::io::{Cause, LeftOut, MergeConflict};
use worker_git::batcher_local as worker;

#[test_id(t77vrxp)]
#[test]
fn a_conflict_note_is_written_and_leaves_other_beads_records_alone() {
    let tmp = testkit::TempDir::new("conflict-note");
    let home = tmp.path().to_path_buf();
    testkit::write_exe(
        &home.join("bead.sh"),
        "printf '%s\\n' \"$@\" >>\"$SPIRA_HOME/said\"\n",
    );
    let records = home.join("batcher-left-out/fixture");
    fs::create_dir_all(&records).unwrap();
    fs::write(records.join("other"), "no-sift tip-other\n").unwrap();

    let env = || Ok(batcher_cut::io::lifecycle_tests_env(&home));
    let repo = |_: &batcher_cut::io::Env, name: &str| {
        Ok(batcher_cut::io::Repo {
            name: name.into(),
            path: home.clone(),
            base: "main".into(),
            forge: "forge".into(),
            land: batcher_cut::io::Land::Local,
        })
    };
    let left = vec![LeftOut {
        id: "b2".into(),
        tip: "tip-b2".into(),
        cause: Cause::Conflicted {
            conflict: MergeConflict {
                ahead: vec!["b1".into()],
                round_files: vec!["shared".into()],
                ..Default::default()
            },
            stacked: false,
            per_tip: true,
        },
    }];
    let leg = serde_json::json!({
        "repo": "fixture",
        "append": true,
        "why": serde_json::to_string(&left).unwrap(),
    });
    let refs = spira_pub::refs::RefBus::off();
    let none = |_: &str| Ok(String::new());
    let ports = worker::Ports {
        run: &home,
        env: &env,
        repo: &repo,
        units: None,
        refs: &refs,
        land: &|_, _, _| Err("no queue here".into()),
        rounds: &|_| Ok(vec![]),
        send_ask: &none,
        raise_alarm: &none,
        clear_alarm: &none,
    };

    worker::note_left_out(&ports, &leg.to_string()).unwrap();

    let said = fs::read_to_string(home.join("said")).unwrap();
    assert!(said.contains("amend\nb2\n--note"), "{said}");
    assert!(said.contains("does not merge with b1"), "{said}");
    assert!(records.join("other").exists());
}
