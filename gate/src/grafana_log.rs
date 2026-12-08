//! `gate grafana-log < log`: reads a started Grafana's log for what it refused to provision.

#[derive(Debug, PartialEq, Eq)]
pub enum Reading {
    Provisioned,
    Refused(Vec<String>),
    Pending,
}

const JUDGED: &[&str] = &[
    "provisioning",
    "provisioning.alerting",
    "provisioning.datasources",
    "provisioning.dashboard",
];
const FINISHED: &[&str] = &[
    "finished to provision alerting",
    "finished to provision dashboards",
];

fn field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    line.split(" msg=")
        .next()?
        .split(' ')
        .find_map(|t| t.strip_prefix(key)?.strip_prefix('='))
}

/// Errors from the provisioners of what the tree carries; Grafana's other error lines (a bundled
/// plugin registered twice, no plugins provisioning directory) say nothing about the tree.
pub fn read(log: &str) -> Reading {
    let refused: Vec<String> = log
        .lines()
        .filter(|l| {
            field(l, "level") == Some("error")
                && field(l, "logger").is_some_and(|g| JUDGED.contains(&g))
        })
        .map(str::to_string)
        .collect();
    if !refused.is_empty() {
        return Reading::Refused(refused);
    }
    let said = |msg: &str| log.lines().any(|l| l.contains(&format!("msg=\"{msg}\"")));
    if FINISHED.iter().all(|m| said(m)) {
        Reading::Provisioned
    } else {
        Reading::Pending
    }
}

/// Exit 0 provisioned, 1 refused (the lines printed), 3 not finished.
pub fn main() -> i32 {
    use std::io::Read as _;
    let mut log = String::new();
    if let Err(e) = std::io::stdin().read_to_string(&mut log) {
        eprintln!("gate grafana-log: reading stdin: {e}");
        return 2;
    }
    match read(&log) {
        Reading::Provisioned => 0,
        Reading::Pending => 3,
        Reading::Refused(lines) => {
            lines.iter().for_each(|l| println!("{l}"));
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FAILED_ALERTING: &str = r#"logger=provisioning t=2026-12-05T04:13:56.830585762Z level=error msg="Failed to provision alerting" error="alert rules: invalid alert rule\ncannot create rule with UID 'spira-forge-issue-delivery-to-act-over-bound': UID is longer than 40 symbols""#;
    const CLEAN_START: &str = r#"logger=settings t=2026-12-05T05:08:49.923454858Z level=info msg="Starting Grafana" version=11.2.0
logger=plugins.registration t=2026-12-05T05:08:52.128779484Z level=error msg="Could not register plugin" pluginId=xychart error="plugin xychart is already registered"
logger=provisioning.datasources t=2026-12-05T05:08:53.101685819Z level=info msg="inserting datasource from configuration" name=VictoriaLogs uid=spira-vl
logger=provisioning.plugins t=2026-12-05T05:08:53.155909978Z level=error msg="Failed to read plugin provisioning files from directory" path=/etc/grafana/provisioning/plugins error="open /etc/grafana/provisioning/plugins: no such file or directory"
logger=provisioning.alerting t=2026-12-05T05:08:53.159386048Z level=info msg="starting to provision alerting"
logger=provisioning.alerting t=2026-12-05T05:08:53.300909669Z level=info msg="finished to provision alerting"
logger=provisioning.dashboard t=2026-12-05T05:08:53.412372845Z level=info msg="starting to provision dashboards"
logger=provisioning.dashboard t=2026-12-05T05:08:53.590415938Z level=info msg="finished to provision dashboards""#;

    #[test_id(te30azr)]
    #[test]
    fn a_failed_alerting_provision_is_refused_with_grafanas_line_verbatim() {
        let log = format!("{CLEAN_START}\n{FAILED_ALERTING}\n");
        assert_eq!(
            read(&log),
            Reading::Refused(vec![FAILED_ALERTING.to_string()])
        );
    }

    #[test_id(t08tp83)]
    #[test]
    fn a_clean_start_with_grafanas_unrelated_error_lines_is_provisioned() {
        assert_eq!(read(CLEAN_START), Reading::Provisioned);
    }

    #[test_id(t6150nx)]
    #[test]
    fn a_log_that_has_not_finished_provisioning_is_pending_not_provisioned() {
        let log: String = CLEAN_START.lines().take(5).collect::<Vec<_>>().join("\n");
        assert_eq!(read(&log), Reading::Pending);
    }

    #[test_id(tpgp7lb)]
    #[test]
    fn a_dashboard_error_in_a_log_that_finished_is_still_refused() {
        let bad = r#"logger=provisioning.dashboard type=file name=spira t=2026-12-05T05:16:33.429714539Z level=error msg="failed to load dashboard from " file=/var/lib/grafana-dashboards/runs-broken.json error="unexpected EOF""#;
        assert_eq!(
            read(&format!("{CLEAN_START}\n{bad}\n")),
            Reading::Refused(vec![bad.to_string()])
        );
    }
}
