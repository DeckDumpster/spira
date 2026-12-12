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
const SERVING: [&str; 3] = [
    "finished to provision alerting",
    "finished to provision dashboards",
    "HTTP Server Listen",
];

fn field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    line.split(" msg=")
        .next()?
        .split(' ')
        .find_map(|t| t.strip_prefix(key)?.strip_prefix('='))
}

/// Errors from the provisioners of what the tree carries; Grafana's other error lines (a bundled
/// plugin registered twice, no plugins provisioning directory) say nothing about the tree.
fn refuses(line: &str) -> bool {
    field(line, "level") == Some("error")
        && field(line, "logger").is_some_and(|g| JUDGED.contains(&g))
}

fn note_said(line: &str, said: &mut [bool; 3]) {
    for (seen, msg) in said.iter_mut().zip(SERVING) {
        *seen |= line.contains(&format!("msg=\"{msg}\""));
    }
}

fn verdict(refused: Vec<String>, said: [bool; 3]) -> Reading {
    if !refused.is_empty() {
        Reading::Refused(refused)
    } else if said == [true; 3] {
        Reading::Provisioned
    } else {
        Reading::Pending
    }
}

/// The verdict on a whole log.
pub fn read(log: &str) -> Reading {
    let (mut refused, mut said) = (Vec::new(), [false; 3]);
    for line in log.lines() {
        if refuses(line) {
            refused.push(line.to_string());
        }
        note_said(line, &mut said);
    }
    verdict(refused, said)
}

/// The verdict on a log still being written: returns at the line that decides it, having copied
/// every line it read to `keep`.
pub fn follow(
    mut log: impl std::io::BufRead,
    keep: &mut impl std::io::Write,
) -> std::io::Result<Reading> {
    let (mut said, mut bytes) = ([false; 3], Vec::new());
    while log.read_until(b'\n', &mut bytes)? > 0 {
        keep.write_all(&bytes)?;
        let line = String::from_utf8_lossy(&bytes);
        let line = line.trim_end_matches(['\r', '\n']);
        let refused = refuses(line).then(|| line.to_string());
        note_said(line, &mut said);
        match verdict(refused.into_iter().collect(), said) {
            Reading::Pending => bytes.clear(),
            decided => return Ok(decided),
        }
    }
    Ok(Reading::Pending)
}

/// Exit 0 provisioned, 1 refused (the lines printed), 3 not finished.
pub fn main(args: &[String]) -> i32 {
    let reading = match args {
        [] => std::io::read_to_string(std::io::stdin()).map(|log| read(&log)),
        [flag, keep] if flag == "--follow" => std::fs::File::create(keep)
            .and_then(|mut keep| follow(std::io::stdin().lock(), &mut keep)),
        _ => {
            eprintln!("gate grafana-log: unknown arguments: {args:?}");
            return 2;
        }
    };
    let reading = match reading {
        Ok(r) => r,
        Err(e) => {
            eprintln!("gate grafana-log: reading the log: {e}");
            return 2;
        }
    };
    match reading {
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
logger=provisioning.dashboard t=2026-12-05T05:08:53.590415938Z level=info msg="finished to provision dashboards"
logger=http.server t=2026-12-05T05:08:53.701220114Z level=info msg="HTTP Server Listen" address=[::]:3000 protocol=http subUrl= socket="#;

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

    #[test_id(tgsmip0)]
    #[test]
    fn a_log_that_provisioned_but_never_listened_is_pending() {
        let log: String = CLEAN_START
            .lines()
            .filter(|l| !l.contains("HTTP Server Listen"))
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(read(&log), Reading::Pending);
    }

    #[test_id(t6ho2vf)]
    #[test]
    fn a_followed_log_is_judged_at_the_line_that_decides_it_and_read_no_further() {
        use std::io::{BufReader, Read};
        struct StillOpen;
        impl Read for StillOpen {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("read past the verdict"))
            }
        }
        for (log, want) in [
            (format!("{CLEAN_START}\n"), Reading::Provisioned),
            (
                format!("{FAILED_ALERTING}\n"),
                Reading::Refused(vec![FAILED_ALERTING.to_string()]),
            ),
        ] {
            let stream = BufReader::new(log.as_bytes().chain(StillOpen));
            let mut kept = Vec::new();
            assert_eq!(follow(stream, &mut kept).unwrap(), want);
            assert!(log.as_bytes().starts_with(&kept) && !kept.is_empty());
        }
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
