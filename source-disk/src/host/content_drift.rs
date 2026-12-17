//! `content-drift.read`, for `content-drift-check`: a `reconcile-content` dry run over the beads
//! with a lifecycle event since the asked seq, plus the asked ids.

use deciders::content_drift_check::{DriftRead, Seen, Since};
use spira_store::lc_call::LcClient;

use crate::sentinel::Env;

pub const FACT: &str = "content-drift.read";

/// The seq the dry run read through and the beads it would close; none when its last line is
/// not its summary or it names no seq.
pub fn drift_read(text: &str) -> Option<DriftRead> {
    text.lines()
        .rev()
        .find(|l| !l.trim().is_empty())?
        .strip_prefix("reconcile-content: ")?;
    let through = text
        .lines()
        .find_map(|l| l.strip_prefix("through-seq: "))?
        .trim()
        .parse()
        .ok()?;
    let drifted = text
        .lines()
        .filter_map(|l| {
            l.strip_prefix("would close ")?
                .split_whitespace()
                .next()
                .map(String::from)
        })
        .collect();
    Some(DriftRead {
        through,
        drifted,
        due_ms: None,
    })
}

fn dry_run(ask: &Since) -> Result<DriftRead, String> {
    let since = ask.since.to_string();
    let argv: Vec<&str> = ["reconcile-content", "--since-seq", &since]
        .into_iter()
        .chain(ask.ids.iter().map(String::as_str))
        .collect();
    let out = LcClient::configured()?
        .answer(&argv)
        .map_err(|e| e.to_string())?;
    drift_read(&out).ok_or_else(|| format!("reconcile-content: unread answer: {}", out.trim()))
}

pub fn read(env: &Env, input: &str) -> Result<String, String> {
    let ask: Since = serde_json::from_str(input).map_err(|e| format!("{FACT}: {e}"))?;
    let number = |key: &str, default: i64| {
        (env.getenv)(key)
            .and_then(|v| v.trim().parse::<i64>().ok())
            .unwrap_or(default)
    };
    super::said(
        FACT,
        &Seen {
            read: dry_run(&ask),
            slack: number("SPIRA_CONTENT_DRIFT_SLACK", 10).max(0) as usize,
            sustain_secs: number("SPIRA_CONTENT_DRIFT_SUSTAIN_SECS", 1800),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tha2ck3)]
    #[test]
    fn a_dry_run_reads_as_its_seq_and_the_beads_it_would_close_and_one_cut_short_does_not() {
        let whole = "through-seq: 41\nwould close sp-a (row LANDED)\nwould close sp-b (row SUPERSEDED)\nreconcile-content: 2 would close\n";
        assert_eq!(
            drift_read(whole),
            Some(DriftRead {
                through: 41,
                drifted: vec!["sp-a".into(), "sp-b".into()],
                due_ms: None,
            })
        );
        assert_eq!(drift_read("through-seq: 41\nwould close sp-a\n"), None);
        assert_eq!(drift_read("reconcile-content: 0 would close\n"), None);
    }
}
