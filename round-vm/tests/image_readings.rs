//! The image setup's trim run for real against a stub `fstrim`.

#[macro_use]
extern crate spira_test_id;
use std::process::Command;

const AMI_SETUP: &str = include_str!("../ami-setup.sh");

fn run(
    name: &str,
    stub: &str,
    text: &str,
    script: &str,
    env: &[(&str, &str)],
) -> (Option<i32>, String) {
    let tmp = testkit::TempDir::new("image-readings");
    testkit::write_exe(tmp.path().join(name), stub);
    let o = Command::new("bash")
        .args(["-c", &format!("exec 2>&1\n{script}"), text])
        .env_clear()
        .env("PATH", format!("{}:/usr/bin:/bin", tmp.path().display()))
        .envs(env.iter().copied())
        .output()
        .unwrap();
    (
        o.status.code(),
        String::from_utf8_lossy(&o.stdout).into_owned(),
    )
}

#[test_id(tjzvikx)]
#[test]
fn only_a_disk_that_cannot_discard_lets_a_refused_trim_pass() {
    let tail = &AMI_SETUP[AMI_SETUP
        .find("if ! trimmed=")
        .expect("ami-setup.sh trims the root")..];
    let trim = |says: &str, rc: &str| {
        run(
            "fstrim",
            "#!/bin/sh\necho \"$SAYS\"\nexit \"$RC\"\n",
            "ami-setup",
            &format!("set -euo pipefail\n{tail}"),
            &[("SAYS", says), ("RC", rc)],
        )
    };
    assert_eq!(
        trim("/: 5 bytes trimmed", "0"),
        (Some(0), "image-bytes /: 5 bytes trimmed\n".into())
    );
    let (rc, out) = trim("fstrim: /: the discard operation is not supported", "1");
    assert_eq!(
        (rc, out.starts_with("image-bytes fstrim: ")),
        (Some(0), true),
        "{out}"
    );
    let (rc, out) = trim("fstrim: /: FITRIM ioctl failed: Input/output error", "1");
    assert_eq!((rc, out.contains("image-bytes")), (Some(1), false), "{out}");
}
