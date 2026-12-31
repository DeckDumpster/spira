//! `watch.alarm_delivery.observe`: the webhook requests Grafana says it has made and failed, and
//! a test post from it.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use deciders::watch_alarm_delivery::{Snapshot, OBSERVE};
use spira_config::process::cfg;

const MADE: &str = "grafana_alerting_notification_requests_total";
const FAILED: &str = "grafana_alerting_notification_requests_failed_total";

/// The sum of `name`'s series; a counter nothing has moved has none.
fn total(metrics: &str, name: &str) -> u64 {
    metrics
        .lines()
        .filter_map(|l| l.strip_prefix(name))
        .filter(|rest| rest.starts_with(['{', ' ']))
        .filter_map(|rest| rest.rsplit(' ').next()?.parse::<f64>().ok())
        .sum::<f64>() as u64
}

/// What `metrics-stack.sh probe` said; anything else is a post that was never sent.
fn verdict(said: &str) -> Option<bool> {
    match said.trim() {
        "taken" => Some(true),
        "refused" => Some(false),
        _ => None,
    }
}

fn test_post(program: &Path) -> Option<bool> {
    let ran = spira_config::bounded::bounded_for(program, "15")
        .arg("probe")
        .stdin(Stdio::null())
        .output();
    let (said, why) = match ran {
        Ok(out) => (
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        ),
        Err(e) => (String::new(), e.to_string()),
    };
    let taken = verdict(&said);
    if taken.is_none() {
        eprintln!("{OBSERVE}: no test post was sent: {}", why.trim());
    }
    taken
}

pub fn observe_at(grafana: &str, data: &str, test_post: impl FnOnce() -> Option<bool>) -> Snapshot {
    let addr = grafana.trim();
    if addr.is_empty() || data.is_empty() {
        return Snapshot::NotInstalled;
    }
    let metrics = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(5))
        .build()
        .get(&format!("http://{addr}/metrics"))
        .call()
        .ok()
        .and_then(|reply| reply.into_string().ok());
    match metrics {
        Some(body) => Snapshot::Up {
            made: total(&body, MADE),
            failed: total(&body, FAILED),
            test_post: test_post(),
        },
        None => Snapshot::Down { addr: addr.into() },
    }
}

pub fn observe() -> Result<String, String> {
    let snap = observe_at(
        &cfg("SPIRA_METRICS_GRAFANA_ADDR")?,
        &cfg("SPIRA_METRICS_DATA")?,
        || test_post(Path::new("metrics-stack.sh")),
    );
    serde_json::to_string(&snap).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};

    /// A server that answers one request with `body`.
    fn serving(body: &'static str) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(listener.accept().unwrap().0);
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap() > 0 && !line.ends_with("\r\n\r\n") {}
            write!(
                reader.get_mut(),
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        });
        addr
    }

    /// A port that is held and closes every connection unanswered.
    fn hanging_up() -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        std::thread::spawn(move || listener.incoming().for_each(drop));
        addr
    }

    #[test_id(t5nd7qe)]
    #[test]
    fn the_counters_are_summed_as_grafana_writes_them_and_an_unanswered_address_is_down() {
        // As grafana 11.2.0 wrote them after one failed post.
        let addr = serving(
            "# TYPE grafana_alerting_notification_requests_total counter\n\
             grafana_alerting_notification_requests_failed_total{integration=\"webhook\",org=\"1\"} 3\n\
             grafana_alerting_notification_requests_total{integration=\"email\",org=\"1\"} 1\n\
             grafana_alerting_notification_requests_total{integration=\"webhook\",org=\"1\"} 7\n\
             grafana_alerting_notifications_failed_total{integration=\"webhook\",org=\"1\"} 2\n\
             grafana_alerting_notifications_total{integration=\"webhook\",org=\"1\"} 5\n",
        );
        assert_eq!(
            observe_at(&addr, "data", || verdict("refused\n")),
            Snapshot::Up {
                made: 8,
                failed: 3,
                test_post: Some(false)
            }
        );
        let dead = hanging_up();
        assert_eq!(
            observe_at(&dead, "data", || unreachable!("Grafana is down")),
            Snapshot::Down { addr: dead.clone() }
        );
        assert_eq!(
            observe_at(&addr, "", || unreachable!("no Grafana")),
            Snapshot::NotInstalled
        );
    }

    #[test_id(tq4mz7d)]
    #[test]
    fn the_test_post_is_the_launchers_probe_and_only_its_two_words_are_a_verdict() {
        let dir = testkit::TempDir::new("alarm-probe");
        let program = dir.join("metrics-stack.sh");
        for (says, verdict) in [("taken", Some(true)), ("refused", Some(false)), ("", None)] {
            testkit::write_exe(
                &program,
                &format!("#!/bin/sh\n[ \"$*\" = probe ] && echo {says}\n"),
            );
            assert_eq!(test_post(&program), verdict, "{says}");
        }
        assert_eq!(test_post(&dir.join("absent")), None);
    }
}
