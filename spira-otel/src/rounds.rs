//! The one definition of a round event's log record: what the queue and spira-lc write when a
//! round is opened, ejected, abandoned, landed, and the rest, and the query that finds the
//! rounds a hand was on.

use std::time::SystemTime;

use crate::logs::{Attr, LogSink};

pub const EVENT: &str = "round.event";
pub const ACTORS: [&str; 3] = ["batcher", "concierge", "operator"];

pub fn is_hand(by: &str) -> bool {
    matches!(by, "concierge" | "operator")
}

/// Best effort, like `landing.log`: queued, never blocks, and a record that cannot be sent is counted.
#[allow(clippy::too_many_arguments)]
pub fn emit(
    endpoint: &str,
    service: &str,
    kind: &str,
    repo: &str,
    batch: &str,
    by: &str,
    fields: &[(&str, String)],
    now: SystemTime,
) {
    let s = |v: &str| Attr::Str(v.to_string());
    let mut attrs = vec![
        ("kind".to_string(), s(kind)),
        ("repo".to_string(), s(repo)),
        ("batch".to_string(), s(batch)),
        ("by".to_string(), s(by)),
    ];
    attrs.extend(fields.iter().map(|(k, v)| (k.to_string(), s(v))));
    LogSink::new(endpoint, service).write(EVENT, &attrs, now);
}

pub fn hand_managed_query() -> String {
    format!("_msg:\"{EVENT}\" by:in(\"concierge\",\"operator\") | stats by (repo, batch) count() hand_events")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t05czee)]
    #[test]
    fn emit_sends_a_record_with_its_actor_kind_and_the_time_given() {
        let run = testkit::TempDir::new("otel-rounds");
        let fake = crate::fixture::Collector::start();
        let at = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1234);
        emit(
            fake.addr(),
            "queue",
            "eject",
            "r",
            "b1",
            "concierge",
            &[("id", "sp-a".into())],
            at,
        );
        crate::logs::drain(std::time::Duration::from_secs(30));
        let recs = fake.log_records();
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].0, "queue");
        assert_eq!(recs[0].1.time_unix_nano, 1234 * 1_000_000_000);
        let events = fake.events();
        let get = |k: &str| match events[0].attr(k) {
            Some(Attr::Str(s)) => Some(s.clone()),
            _ => None,
        };
        assert_eq!(get("by").as_deref(), Some("concierge"));
        assert_eq!(get("kind").as_deref(), Some("eject"));
        assert_eq!(get("batch").as_deref(), Some("b1"));
        assert_eq!(get("id").as_deref(), Some("sp-a"));
        assert_eq!(std::fs::read_dir(run.path()).unwrap().count(), 0);
    }

    #[test_id(tloroz7)]
    #[test]
    fn only_concierge_and_operator_are_hands() {
        for a in ACTORS {
            assert_eq!(is_hand(a), a != "batcher", "{a}");
        }
        assert!(!is_hand("spira-lc"));
    }

    #[test_id(tjyx70e)]
    #[test]
    fn the_hand_managed_query_is_pinned() {
        assert_eq!(
            hand_managed_query(),
            r#"_msg:"round.event" by:in("concierge","operator") | stats by (repo, batch) count() hand_events"#
        );
    }

    #[test_id(t7judol)]
    #[test]
    fn the_shipped_panel_runs_the_pinned_query() {
        let dash: serde_json::Value = serde_json::from_str(include_str!(
            "../../spira/metrics/grafana/dashboards/rounds.json"
        ))
        .unwrap();
        let panel = dash["panels"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["title"] == "hand-managed rounds")
            .expect("the panel");
        assert_eq!(panel["targets"][0]["expr"], hand_managed_query());
        assert_eq!(panel["datasource"]["uid"], "${DS_VL}");
        let band = dash["panels"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["title"] == "hand-managed round events per repo")
            .expect("the band panel");
        let want = hand_managed_query().replace("stats by (repo, batch)", "stats by (repo)");
        assert_eq!(band["targets"][0]["expr"], want);
    }
}
