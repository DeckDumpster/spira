use std::io::BufReader;
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};

use tower_readings::SweepData;

use crate::transport::ask;

#[test_id(td8meuj)]
#[test]
fn the_failed_unit_reading_names_the_quiet_alarms_that_ended_and_asks_to_be_woken_for_the_rest() {
    let run = testkit::TempDir::new("source-tower-ended");
    let toml = spira_config::process::fixture_toml(
        run.path(),
        &[("SPIRA_RUN", &run.path().display().to_string())],
    );
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let row = |reference: &str, seen: i64| {
        format!("{reference}\t{seen}\t{seen}\tt\t0\t{seen}\t0\tquiet\n")
    };
    let day = 86_400;
    std::fs::write(
        run.path().join("incident-alarms.tsv"),
        row("incident:stale", now - 2 * day) + &row("incident:fresh", now),
    )
    .unwrap();
    let (ours, theirs) = UnixStream::pair().unwrap();
    let mut child = Command::new(testkit::bin_exe("source-tower"))
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("SPIRA_TOML", &toml)
        .env("SPIRA_HOME", spira_config::process::fixture_home())
        .env("SPIRA_RELEASE", run.path().join("release"))
        .env("SPIRA_LC_BIN", testkit::bin_exe("spira-lc"))
        .stdin(Stdio::from(std::os::fd::OwnedFd::from(theirs)))
        .stdout(Stdio::null())
        .spawn()
        .expect("source-tower starts");
    let mut to = ours.try_clone().unwrap();
    let mut from = BufReader::new(ours);

    let answer = ask(&mut to, &mut from, 1, "sweep.failed-units", "");

    assert_eq!(answer.err, None);
    let data: SweepData = serde_json::from_str(&answer.ok.unwrap()).unwrap();
    assert_eq!(data.ended, ["incident:stale"]);
    assert!(
        data.due_at.iter().any(|d| d.at == now + day),
        "{:?}",
        data.due_at
    );

    drop(to);
    drop(from);
    assert!(child.wait().unwrap().success());
}
