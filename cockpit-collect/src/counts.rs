//! The pane's 24 h counts, read from VictoriaLogs as LogsQL counts over the shipped lifecycle
//! transitions. An unreadable store is an error the caller shows as unknown, never zero.

use spira_otel::vlogs::{transitions_filter, Logs};

const DAY_SECS: u64 = 86_400;
const TERMINAL: &str = "in(\"LANDED\", \"SUPERSEDED\", \"DROPPED\")";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DayCounts {
    pub closed: u64,
    pub claims: u64,
    pub submits: u64,
    pub cuts: u64,
    /// When the newest counted transition happened. It moves on a new one even when an old one
    /// left the day in the same pass and no count rose.
    pub newest: Option<u64>,
}

/// The configured store's counts: `Err` names why they could not be read.
pub fn from_config() -> Result<DayCounts, String> {
    let url = spira_config::process::cfg("SPIRA_VICTORIALOGS_URL")?;
    read(&url)
}

pub fn read(url: &str) -> Result<DayCounts, String> {
    let logs = Logs::new(url).map_err(|e| e.to_string())?;
    let bead = transitions_filter("bead", None, DAY_SECS);
    let count = |extra: &str| logs.count(&format!("{bead} {extra}")).map_err(|e| e.to_string());
    let newest = logs.newest_at(&format!("{bead} (to:{TERMINAL} OR event:in(\"Claim\", \"Submit\", \"Deliver\"))")).map_err(|e| e.to_string())?;
    Ok(DayCounts {
        newest,
        closed: count(&format!("to:{TERMINAL}"))?,
        claims: count("event:\"Claim\"")?,
        submits: count("event:\"Submit\"")?,
        cuts: count("event:\"Deliver\"")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_otel::vlogs::fake::{FakeLogs, Script};

    /// A fragment answers the first query that holds it, in the order given.
    fn answer(logs: &FakeLogs, pairs: &[(&str, u64)]) {
        for (fragment, n) in pairs {
            logs.answer(fragment, Script { status: 200, body: format!("{{\"n\":\"{n}\"}}\n"), hang: false });
        }
    }

    #[test_id(tgp5a3z)]
    #[test]
    fn the_closed_in_24h_is_a_logsql_count_of_bead_transitions_into_a_terminal_state() {
        let logs = FakeLogs::start();
        logs.answer("max(at)", Script { status: 200, body: "{\"newest\":\"77\"}\n".into(), hang: false });
        answer(&logs, &[("to:in(", 41), ("event:\"Claim\"", 50), ("event:\"Submit\"", 44), ("event:\"Deliver\"", 40)]);
        let got = read(&logs.url()).unwrap();
        assert_eq!(got, DayCounts { closed: 41, claims: 50, submits: 44, cuts: 40, newest: Some(77) });
        let asked = logs.queries();
        assert!(asked.iter().all(|q| q.starts_with(&transitions_filter("bead", None, 86_400))), "{asked:?}");
        assert!(asked.iter().any(|q| q.contains("to:in(\"LANDED\"")), "{asked:?}");
    }

    #[test_id(t7ilmaw)]
    #[test]
    fn an_unreadable_store_is_an_error_not_a_zero() {
        let logs = FakeLogs::start();
        logs.answer("stats", Script { status: 503, body: "busy".into(), hang: false });
        assert!(read(&logs.url()).unwrap_err().contains("victorialogs-refused"));
        assert!(read("").unwrap_err().contains("not-configured"));
    }
}
