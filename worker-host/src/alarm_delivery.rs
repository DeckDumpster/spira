//! `watch.alarm_delivery.observe`: the webhook requests Grafana says it has made and failed.

use std::time::Duration;

use deciders::watch_alarm_delivery::Snapshot;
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

pub fn observe_at(grafana: &str, data: &str) -> Snapshot {
    let addr = grafana.trim();
    if addr.is_empty() || data.is_empty() {
        return Snapshot::NotInstalled;
    }
    let metrics = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(5))
        .build()
        .get(&format!("http://{addr}/metrics")) // not a path: a URL path
        .call()
        .ok()
        .and_then(|reply| reply.into_string().ok());
    match metrics {
        Some(body) => Snapshot::Up {
            made: total(&body, MADE),
            failed: total(&body, FAILED),
        },
        None => Snapshot::Down { addr: addr.into() },
    }
}

pub fn observe() -> Result<String, String> {
    let snap = observe_at(
        &cfg("SPIRA_METRICS_GRAFANA_ADDR")?,
        &cfg("SPIRA_METRICS_DATA")?,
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
            observe_at(&addr, "data"),
            Snapshot::Up { made: 8, failed: 3 }
        );
        assert_eq!(
            observe_at("127.0.0.1:9", "data"),
            Snapshot::Down {
                addr: "127.0.0.1:9".into()
            }
        );
        assert_eq!(observe_at(&addr, ""), Snapshot::NotInstalled);
    }
}
