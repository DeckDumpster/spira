//! Bead state as `spira-lc` answers it. A caller that cannot reach spira-lc gets
//! `None`, never an empty list: "cannot tell" must not read as "nothing queued".

use serde_json::Value;
use spira_store::lc_call::{LcClient, LcError};
use spira_store::lc_state::BatchState;
use std::collections::BTreeSet;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BeadRow {
    pub id: String,
    pub tip: String,
    pub since: Option<i64>,
}

fn text(v: &Value, key: &str) -> String {
    match v.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn epoch(v: &Value, key: &str) -> Option<i64> {
    match v.get(key)? {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

/// The answer when it applied (exit 0); a refusal or no answer is `None`, never empty.
fn run_on(client: &LcClient, args: &[&str]) -> Option<String> {
    client.answer(args).ok()
}

/// `content list <args>`'s JSON payload — bd's own rows, through the store's content door —
/// any warning lines before it skipped; `None` when the store did not answer.
pub fn content_list(client: &LcClient, args: &[&str]) -> Option<String> {
    content_list_read(client, args).ok()
}

/// `content_list`, with the store's own text when it did not answer.
pub fn content_list_read(client: &LcClient, args: &[&str]) -> Result<String, String> {
    let argv: Vec<&str> = ["content", "list"]
        .iter()
        .copied()
        .chain(args.iter().copied())
        .collect();
    let out = client.answer(&argv).map_err(|e| e.to_string())?;
    let start = out
        .lines()
        .position(|l| l.starts_with('[') || l.starts_with('{'))
        .ok_or_else(|| format!("no rows in the answer: {}", out.trim()))?;
    Ok(out.lines().skip(start).collect::<Vec<_>>().join("\n"))
}

/// `t` rounded down to the hour: a time bound for a read the store view holds. It only widens the
/// window, and passes within the hour send the same words, so the held answer serves them.
pub fn held_bound(t: i64) -> i64 {
    t - t.rem_euclid(3_600)
}

/// The ids of the beads carrying exactly `reference`, through the store's `content ref` verb:
/// a read bounded by its argument, so no caller is refused it. Err is the store's own text.
pub fn by_ref(client: &LcClient, reference: &str) -> Result<Vec<String>, LcError> {
    let out = client.answer(&["content", "ref", reference, "--json"])?;
    let rows: Vec<Value> = serde_json::from_str(&out)
        .map_err(|e| LcError::Fault(format!("content ref: unparsed reply: {e}")))?;
    Ok(rows
        .iter()
        .filter_map(|r| r.get("id").and_then(Value::as_str).map(String::from))
        .collect())
}

/// The declared route: the service's socket, or `$SPIRA_LC_BIN`'s stand-in in a fixture.
pub fn client() -> Option<LcClient> {
    LcClient::configured().ok()
}

fn rows_on(client: &LcClient, args: &[&str]) -> Option<Vec<Value>> {
    match serde_json::from_str::<Value>(&run_on(client, args)?).ok()? {
        Value::Array(a) => Some(a),
        _ => None,
    }
}

pub fn beads_in(state: &str) -> Option<Vec<BeadRow>> {
    beads_in_on(&client()?, state)
}

/// The rows in a live `state`. A terminal state is not listed whole: the store refuses it.
pub fn beads_in_on(client: &LcClient, state: &str) -> Option<Vec<BeadRow>> {
    let rows = rows_on(client, &["list", "--state", state])?; // BDQ_READ_CONSIDERED="LcClient is the spira-lc door; no bdq"
    Some(
        rows.iter()
            .map(|r| BeadRow {
                id: text(r, "bead_id"),
                tip: text(r, "tip"),
                since: epoch(r, "since"),
            })
            .collect(),
    )
}

/// The repositories with a round short of a terminal state; `None` when the store did not answer.
/// The window bounds only the ended rounds listed: the store adds every open one to it.
pub fn open_round_repos_on(client: &LcClient) -> Option<BTreeSet<String>> {
    let rows = rows_on(client, &["list", "--batches", "--window", "1"])?; // BDQ_READ_CONSIDERED="LcClient is the spira-lc door; no bdq"
    Some(
        rows.iter()
            .filter(|r| {
                !BatchState::from_str(&text(r, "state")).is_some_and(BatchState::is_terminal)
            })
            .map(|r| text(r, "repo"))
            .collect(),
    )
}

/// The newest `LANDED` bead and when it entered that state. A row with no readable `since` is
/// not a landing: it is never credited, so an unreadable record cannot make a stall look fresh.
pub fn last_landed() -> Option<(String, i64)> {
    last_landed_on(&client()?)
}

const LANDED_LOOKBACK_SECS: u64 = 10 * 365 * 86_400;

pub fn last_landed_on(client: &LcClient) -> Option<(String, i64)> {
    let window = LANDED_LOOKBACK_SECS.to_string();
    let answer: Value = serde_json::from_str(&run_on(
        client,
        &[
            "audits",
            "--newest",
            "--to-state",
            "LANDED",
            "--window",
            &window,
        ],
    )?)
    .ok()?;
    Some((
        answer["lc_key"].as_str()?.to_string(),
        answer["newest_at"].as_i64()?,
    ))
}
