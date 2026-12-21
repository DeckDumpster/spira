//! The script an activation in a unit of its own runs, run for real.

use std::process::Command;
use std::sync::Arc;

use runtime::ports::VirtualClock;
use runtime::units::{unit_name, Exit, ScriptedUnits};
use watchtower::deploy_fault::{self as df, Attempt, Cfg, ACTIVATION_TASK};

const HEAD: &str = "ae22e0018f8c0000000000000000000000000000";

/// Whether the redrive's unit succeeded, and the retry stamp left after the redrive's unit ran an activation exiting `status`.
fn stamp_after(status: u8) -> (bool, Option<String>) {
    let dir = testkit::TempDir::new("deploy-fault-own-unit");
    let bin = dir.path().join(HEAD).join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    testkit::write_exe(
        bin.join("release"),
        &format!("#!/bin/sh\necho boom >&2\nexit {status}\n"),
    );
    let units = Arc::new(ScriptedUnits::new(Arc::new(VirtualClock::new(0))));
    units.script(ACTIVATION_TASK, 1000, Exit::Code(0));
    let cfg = Cfg {
        release_bin: "release".into(),
        build_timeout_secs: 5,
        releases: None,
        units: units.clone(),
        exec: df::exec,
    };
    let stamp = dir.path().join("stamp");
    df::retry(
        &cfg,
        dir.path(),
        &stamp,
        Attempt {
            head: HEAD,
            at: 7,
            identity: "id",
            built: Some(dir.path()),
            behind: ("", "rolled_back", "checkout"),
            redrive: true,
        },
    );
    let argv = units.argv(&unit_name(ACTIVATION_TASK, HEAD).unwrap());
    let ran = Command::new("timeout")
        .arg("5")
        .args(&argv)
        .status()
        .unwrap();
    (ran.success(), std::fs::read_to_string(&stamp).ok())
}

#[test_id(tqv15xc)]
#[test]
fn a_redrive_in_its_own_unit_refused_for_a_running_activation_leaves_no_stamp() {
    assert_eq!(stamp_after(release::activate::BUSY_STATUS), (true, None));
}

#[test_id(t27r632)]
#[test]
fn a_redrive_in_its_own_unit_that_fails_otherwise_stamps_its_failure() {
    assert_eq!(
        stamp_after(1),
        (
            false,
            Some(format!(
                "{HEAD} 7\nid\nretry `release activate {HEAD}` failed (exit status: 1): boom"
            ))
        )
    );
}
