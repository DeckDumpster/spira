//! `gate grafana-log --follow`, the real binary on a piped log, as the grafana-load fence runs it.

use std::io::Write;
use std::process::{Command, Stdio};
use testkit::TempDir;

const UP: &str = "logger=provisioning.alerting msg=\"finished to provision alerting\"
logger=provisioning.dashboard msg=\"finished to provision dashboards\"
logger=http.server msg=\"HTTP Server Listen\"
";
const REFUSED: &str = "logger=provisioning.alerting level=error msg=\"cannot provision\"";

fn followed(log: &str) -> (Option<i32>, String, String) {
    let dir = TempDir::new("grafana-log-follow");
    let copy = dir.join("copy");
    let mut child = Command::new(env!("CARGO_BIN_EXE_gate"))
        .args(["grafana-log", "--follow"])
        .arg(&copy)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(log.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    (
        out.status.code(),
        String::from_utf8(out.stdout).unwrap(),
        std::fs::read_to_string(&copy).unwrap(),
    )
}

#[test_id(tr75axn)]
#[test]
fn a_followed_log_exits_on_its_verdict_and_keeps_what_it_read() {
    assert_eq!(followed(UP), (Some(0), String::new(), UP.to_string()));
    let refused = format!("{REFUSED}\n");
    assert_eq!(followed(&refused), (Some(1), refused.clone(), refused));
    let starting = "msg=\"starting\"\n".to_string();
    assert_eq!(followed(&starting), (Some(3), String::new(), starting));
}
