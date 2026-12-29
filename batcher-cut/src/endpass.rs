//! The end of a red pass: wait for every mender, bounded by the last deadline, then hand the
//! settled outcomes to the pure decision. The machine owns each mender's deadline; this wait
//! only reads the rows, asks the machine to sweep what is overdue, and never outlives the
//! last deadline whatever the rows say or fail to say.

use batcher::mender::{Failure, Lapse, Outcome};
use lifecycle::mending::Provisional;
use serde_json::Value;
use std::collections::BTreeMap;

pub const POLL_SECS: i64 = 2;

/// The rune whose refusal the scheduler records under `uncalled`.
const MENDER_RUNE: &str = "mender";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub pass: u32,
    pub suite: String,
    pub state: String,
    pub deadline: Option<i64>,
    pub diagnosis: String,
    /// The round members a return sends back; none for a deadline expiry.
    pub returned: Vec<String>,
    pub picked_at: Option<i64>,
    /// The item filed to mend the row, and when its present claim was taken.
    pub mender: Option<String>,
    pub claimed_at: Option<i64>,
    /// When the row was opened.
    pub failed_at: Option<i64>,
    /// RETURNED by the deadline, not by anyone's verdict.
    pub expired: bool,
    /// The verdict the mender last leaned to, which an expired row settled at.
    pub provisional: Option<Provisional>,
}

pub trait Menders {
    fn now(&self) -> i64;
    fn sleep(&mut self, secs: i64);
    fn rows(&mut self) -> Result<Vec<Row>, String>;
    /// Applies the machine's expiry to every overdue MENDING row.
    fn sweep(&mut self) -> Result<(), String>;
    /// The scheduler's recorded reason for not calling `rune`, `None` when it recorded none.
    fn uncalled(&mut self, rune: &str) -> Result<Option<String>, String>;
}

/// Every row of the listing, each carrying the pass it belongs to.
pub fn parse_rows(json: &str) -> Result<Vec<Row>, String> {
    let v: Vec<Value> =
        serde_json::from_str(json).map_err(|e| format!("mending list: unparsed reply: {e}"))?;
    v.iter().filter_map(row_of).collect()
}

fn row_of(r: &Value) -> Option<Result<Row, String>> {
    let provisional = match r.get("provisional") {
        None | Some(Value::Null) => None,
        Some(p) => match serde_json::from_value(p.clone()) {
            Ok(p) => Some(p),
            Err(e) => {
                return Some(Err(format!(
                    "mending list: unparsed provisional verdict: {e}"
                )))
            }
        },
    };
    Some(Ok(Row {
        pass: u32::try_from(r.get("pass")?.as_u64()?).ok()?,
        suite: r.get("suite")?.as_str()?.to_string(),
        state: r.get("state")?.as_str()?.to_string(),
        deadline: r.get("deadline").and_then(Value::as_i64),
        diagnosis: r
            .get("diagnosis")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        returned: r
            .get("returned")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|m| m.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default(),
        picked_at: r.get("picked_at").and_then(Value::as_i64),
        mender: r.get("mender").and_then(Value::as_str).map(String::from),
        claimed_at: None,
        failed_at: r.get("failed_at").and_then(Value::as_i64),
        expired: r.get("expired").and_then(Value::as_bool).unwrap_or(false),
        provisional,
    }))
}

fn live(r: &Row) -> bool {
    matches!(r.state.as_str(), "WAITING" | "MENDING")
}

/// The suites of `pass` whose mender is still working; pass 0 holds merge rows, which are no red.
pub fn live_reds(rows: &[Row], pass: u32) -> Vec<String> {
    rows.iter()
        .filter(|r| pass > 0 && r.pass == pass && live(r))
        .map(|r| r.suite.clone())
        .collect()
}

fn outcome(state: &str) -> Option<Outcome> {
    Some(match state {
        "MENDED" => Outcome::Mended,
        "ENVIRONMENT" => Outcome::Environment,
        "FLAKY" => Outcome::Flaky,
        "RETURNED" => Outcome::Returned,
        "UNSURE" => Outcome::Unsure,
        "UNREACHED" => Outcome::Unreached,
        _ => return None,
    })
}

fn unpicked(r: &Row) -> bool {
    r.state == "WAITING"
}

/// The latest moment the wait may still be going: a row nobody has picked up may wait until
/// `pickup_s` after it opened or its mender was claimed, a picked-up row until its own deadline.
fn cap(rows: &[Row], began: i64, deadline_s: i64, pickup_s: i64) -> i64 {
    rows.iter()
        .filter(|r| live(r))
        .map(|r| match unpicked(r) {
            true => r.failed_at.unwrap_or(began).max(r.claimed_at.unwrap_or(0)) + pickup_s,
            false => r.deadline.unwrap_or(began + deadline_s),
        })
        .max()
        .unwrap_or(began)
}

fn past_deadline(why: String) -> String {
    format!("no mender outcome by the last deadline: {why}")
}

/// A store that cannot tell has not answered: `read` is tried again each poll, and its error is
/// returned only once `deadline_s` has passed.
pub fn retried<M: Menders, T>(
    m: &mut M,
    deadline_s: i64,
    mut read: impl FnMut(&mut M) -> Result<T, String>,
) -> Result<T, String> {
    let until = m.now() + deadline_s;
    loop {
        match read(m) {
            Ok(v) => return Ok(v),
            Err(why) if m.now() >= until => return Err(past_deadline(why)),
            Err(_) => m.sleep(POLL_SECS.min(until - m.now())),
        }
    }
}

/// The rows once none is live, or as they stand past the last deadline.
fn settled_rows<M: Menders>(m: &mut M, deadline_s: i64, pickup_s: i64) -> Result<Vec<Row>, String> {
    let began = m.now();
    let mut rows = retried(m, deadline_s, M::rows)?;
    let mut ceiling = cap(&rows, began, deadline_s, pickup_s);
    while rows.iter().any(live) {
        let now = m.now();
        if now >= ceiling {
            let swept = m.sweep();
            rows = m.rows().map_err(past_deadline)?;
            if rows.iter().any(live) {
                swept.map_err(past_deadline)?;
            }
            break;
        }
        m.sleep(POLL_SECS.min(ceiling - now));
        let Ok(read) = m.rows() else { continue };
        rows = read;
        ceiling = cap(&rows, began, deadline_s, pickup_s);
    }
    Ok(rows)
}

/// What the scheduler said of not calling the mender rune, read only when a filed mender went
/// unclaimed.
fn why_unpicked<M: Menders>(m: &mut M, rows: &[Row]) -> String {
    let unclaimed = |r: &Row| unpicked(r) && r.claimed_at.is_none() && r.mender.is_some();
    if !rows.iter().any(unclaimed) {
        return String::new();
    }
    match m.uncalled(MENDER_RUNE) {
        Ok(Some(why)) => why,
        Ok(None) => "the scheduler refused no mender call, and none claimed its item".into(),
        Err(e) => format!("the scheduler's reason could not be read: {e}"),
    }
}

/// `queue round return` refuses to name nobody, so a RETURNED row that names nobody was not a
/// mender's verdict.
fn lapse(r: &Row) -> Option<Lapse> {
    let unworked = [
        lifecycle::mending::SILENT_SINCE,
        lifecycle::mending::NO_MENDER,
    ];
    if r.state == "UNSURE" && unworked.iter().any(|end| r.diagnosis.ends_with(end)) {
        return Some(Lapse::Unpicked);
    }
    if let Some(p) = r.provisional.as_ref().filter(|_| r.expired) {
        return Some(Lapse::Settled {
            kind: p.name().into(),
        });
    }
    (r.state == "RETURNED" && r.returned.is_empty()).then(|| match r.expired {
        true => Lapse::Expired {
            deadline: r
                .deadline
                .and_then(|d| u64::try_from(d).ok())
                .map_or_else(|| "an unrecorded deadline".into(), crate::io::utc_stamp),
        },
        false if r.diagnosis.ends_with(lifecycle::mending::BATCH_CLOSED) => Lapse::BatchClosed,
        false => Lapse::Refused,
    })
}

fn failure(r: Row, pickup_s: i64, unpicked_why: &str) -> Failure {
    if unpicked(&r) {
        let diagnosis = match r.claimed_at {
            Some(at) => format!(
                "the mender of {} was taken at {}, {}",
                r.suite,
                u64::try_from(at).map_or_else(|_| at.to_string(), crate::io::utc_stamp),
                lifecycle::mending::SILENT_SINCE
            ),
            None => format!(
                "no mender picked up {} within {pickup_s} s of its red; {}",
                r.suite,
                // A row with no item was never the scheduler's to call: its own note says why.
                match (&r.mender, r.diagnosis.trim()) {
                    (Some(_), _) => unpicked_why,
                    (None, "") => "no mender item is bound to it, and no reason was recorded",
                    (None, said) => said,
                }
            ),
        };
        return Failure {
            diagnosis,
            suite: r.suite,
            outcome: Outcome::Unsure,
            members: vec![],
            lapse: Some(Lapse::Unpicked),
        };
    }
    let lapse = lapse(&r);
    match outcome(&r.state) {
        Some(o) => Failure {
            suite: r.suite,
            outcome: o,
            diagnosis: r.diagnosis,
            members: r.returned,
            lapse,
        },
        None => Failure {
            suite: r.suite,
            outcome: Outcome::Unsure,
            diagnosis: format!("no mender outcome by the last deadline ({})", r.state),
            members: vec![],
            lapse,
        },
    }
}

/// Blocks until every row of the pass is settled. A row still live once the cap has passed and
/// the machine has swept is reported as unsure, so that a guess never ejects anyone.
pub fn wait<M: Menders>(m: &mut M, deadline_s: i64, pickup_s: i64) -> Result<Vec<Failure>, String> {
    let rows = settled_rows(m, deadline_s, pickup_s)?;
    let why = why_unpicked(m, &rows);
    Ok(rows
        .into_iter()
        .map(|r| failure(r, pickup_s, &why))
        .collect())
}

/// Waits on the row of `red` and answers what its mender said; a row still live past its
/// deadline said nothing.
pub fn answer<M: Menders>(
    m: &mut M,
    red: &str,
    deadline_s: i64,
    pickup_s: i64,
) -> Result<Failure, String> {
    let rows = settled_rows(m, deadline_s, pickup_s)?;
    let why = why_unpicked(m, &rows);
    let row = rows
        .into_iter()
        .find(|r| r.suite == red)
        .ok_or_else(|| format!("no mender row of {red}"))?;
    if unpicked(&row) {
        return Ok(failure(row, pickup_s, &why));
    }
    if live(&row) {
        return Err(format!(
            "no mender outcome of {red} by the last deadline ({})",
            row.state
        ));
    }
    Ok(failure(row, pickup_s, &why))
}

/// The answer of the mender of `red`: `locate` points `m` at the batch's pass, and `open` is
/// called when a read shows that pass has no row of `red`.
pub fn open_and_answer<M: Menders>(
    m: &mut M,
    red: &str,
    deadline_s: i64,
    pickup_s: i64,
    locate: impl FnMut(&mut M) -> Result<(), String>,
    open: impl FnOnce() -> Result<(), String>,
) -> Result<Failure, String> {
    retried(m, deadline_s, locate)?;
    let opened =
        |m: &mut M| retried(m, deadline_s, M::rows).map(|rows| rows.iter().any(|r| r.suite == red));
    if !opened(m)? {
        open()?;
        if !opened(m)? {
            return Err(format!("no mender row of {red} was opened"));
        }
    }
    answer(
        &mut OneSuite {
            inner: m,
            suite: red,
        },
        red,
        deadline_s,
        pickup_s,
    )
}

/// Holds the round's first pass on its pass-0 merge rows: `None` when the cut left no member to
/// a mender, else the settled outcomes once the last row settles or its deadline passes.
pub fn settle_merges<M: Menders>(
    m: &mut M,
    deadline_s: i64,
    pickup_s: i64,
) -> Result<Option<Vec<Failure>>, String> {
    if retried(m, deadline_s, M::rows)?.is_empty() {
        return Ok(None);
    }
    wait(m, deadline_s, pickup_s).map(Some)
}

/// The members the cut left to a mender: those with a pass-0 merge row, in any state.
/// What the hold decides from when `settle_merges` found no rows: every pending member is unsure.
pub fn unopened_merge_failures(pending: &std::collections::BTreeSet<String>) -> Vec<Failure> {
    pending
        .iter()
        .map(|id| Failure {
            suite: batcher::mender::merge_suite(id),
            outcome: Outcome::Unsure,
            diagnosis: "no merge row was opened for this conflict, so no mender was called".into(),
            members: vec![],
            lapse: None,
        })
        .collect()
}

/// The members whose merge row settled mended.
pub fn mended_owners(failures: &[Failure]) -> Vec<String> {
    failures
        .iter()
        .filter(|f| f.outcome == Outcome::Mended)
        .filter_map(|f| batcher::mender::merge_member(&f.suite).map(String::from))
        .collect()
}

/// The resolution tip of each of `members` in `owners`, from a `mending tips` reply.
pub fn mended_tips(
    reply: &str,
    owners: &[String],
    members: &[batcher::core::Member],
) -> Result<std::collections::BTreeMap<String, String>, String> {
    let tips: std::collections::BTreeMap<String, Option<String>> =
        serde_json::from_str(reply).map_err(|e| format!("mending tips: unparsed reply: {e}"))?;
    Ok(members
        .iter()
        .filter(|m| owners.contains(&m.id))
        .filter_map(|m| {
            tips.get(&m.id)
                .cloned()
                .flatten()
                .map(|t| (m.id.clone(), t))
        })
        .collect())
}

pub fn pending_merges(rows: &[Row]) -> std::collections::BTreeSet<String> {
    rows.iter()
        .filter(|r| r.pass == 0)
        .filter_map(|r| batcher::mender::merge_member(&r.suite).map(String::from))
        .collect()
}

/// The RETURNED rows that name at least one member and decide their suite, each with the pass it
/// was returned on: per suite the newest settled row, whatever its pass, decides; a row still
/// WAITING or MENDING hides none. A settled merge row that is not mended always returns its
/// member, however it settled and whatever it lists.
pub fn returns_by_pass(rows: Vec<Row>) -> Vec<(u32, Failure)> {
    let mut newest: BTreeMap<String, Row> = BTreeMap::new();
    for r in rows.into_iter().filter(|r| !live(r)) {
        if newest.get(&r.suite).is_none_or(|kept| r.pass >= kept.pass) {
            newest.insert(r.suite.clone(), r);
        }
    }
    newest
        .into_values()
        .filter_map(|r| {
            let pass = r.pass;
            if batcher::mender::merge_member(&r.suite).is_some() {
                return (r.state != "MENDED")
                    .then(|| (pass, batcher::mender::as_merge(&failure(r, 0, ""))));
            }
            if r.state != "RETURNED" || r.returned.is_empty() {
                return None;
            }
            let failure = Failure {
                suite: r.suite,
                outcome: Outcome::Returned,
                diagnosis: r.diagnosis,
                members: r.returned,
                lapse: None,
            };
            Some((pass, failure))
        })
        .collect()
}

pub fn returns(rows: Vec<Row>) -> Vec<Failure> {
    returns_by_pass(rows).into_iter().map(|(_, f)| f).collect()
}

/// Reads the claim of each WAITING row's mender off its item. A claim that cannot be read is
/// no claim, which is judged by the bound from the red.
fn claims(rows: &mut [Row], show: impl Fn(&str) -> Result<String, String>) {
    for r in rows.iter_mut().filter(|r| unpicked(r)) {
        let Some(bead) = r.mender.as_deref() else {
            continue;
        };
        let item = show(bead).and_then(|out| spira_store::lc_state::parse_show(&out));
        r.claimed_at = item
            .ok()
            .flatten()
            .filter(|i| i.working())
            .and_then(|i| i.since);
    }
}

/// The batch's mending rows of every pass.
pub fn all_rows(env: &crate::io::Env, batch: &str) -> Result<Vec<Row>, String> {
    parse_rows(&crate::io::lcq(
        env,
        &["mending", "list", "--batch", batch],
    )?)
}

pub struct LcMenders<'a> {
    pub env: &'a crate::io::Env,
    pub batch: &'a str,
    pub pass: u32,
    /// Called between polls: the round answering what the menders asked of it.
    pub serve: Option<&'a mut dyn FnMut()>,
}

fn uncalled_in(body: &str, rune: &str) -> Result<Option<String>, String> {
    let said: BTreeMap<String, String> = serde_json::from_str(body)
        .map_err(|e| format!("the scheduler's uncalled answer does not decode: {e}"))?;
    Ok(said.get(rune).cloned())
}

impl Menders for LcMenders<'_> {
    fn now(&self) -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64)
    }
    fn sleep(&mut self, secs: i64) {
        if let Some(serve) = self.serve.as_mut() {
            serve();
        }
        std::thread::sleep(std::time::Duration::from_secs(secs.max(0) as u64));
    }
    fn rows(&mut self) -> Result<Vec<Row>, String> {
        let pass = self.pass;
        let mut rows: Vec<Row> = all_rows(self.env, self.batch)?
            .into_iter()
            .filter(|r| r.pass == pass)
            .collect();
        claims(&mut rows, |bead| crate::io::lcq(self.env, &["show", bead]));
        Ok(rows)
    }
    fn sweep(&mut self) -> Result<(), String> {
        crate::io::lcq(self.env, &["mending", "sweep", "--actor", "batcher"]).map(|_| ())
    }
    fn uncalled(&mut self, rune: &str) -> Result<Option<String>, String> {
        let sock = spira_config::process::cfg("SPIRA_RUNTIME_SOCKET")?;
        let body = spira_config::scheduler_link::call(
            std::path::Path::new(sock.trim()),
            &["scheduler", "uncalled"],
        )?;
        uncalled_in(&body, rune)
    }
}

impl<M: Menders> Menders for &mut M {
    fn now(&self) -> i64 {
        (**self).now()
    }
    fn sleep(&mut self, secs: i64) {
        (**self).sleep(secs)
    }
    fn rows(&mut self) -> Result<Vec<Row>, String> {
        (**self).rows()
    }
    fn sweep(&mut self) -> Result<(), String> {
        (**self).sweep()
    }
    fn uncalled(&mut self, rune: &str) -> Result<Option<String>, String> {
        (**self).uncalled(rune)
    }
}

/// The mending rows of one suite alone.
pub struct OneSuite<'a, M> {
    pub inner: M,
    pub suite: &'a str,
}

impl<M: Menders> Menders for OneSuite<'_, M> {
    fn now(&self) -> i64 {
        self.inner.now()
    }
    fn sleep(&mut self, secs: i64) {
        self.inner.sleep(secs)
    }
    fn rows(&mut self) -> Result<Vec<Row>, String> {
        Ok(self
            .inner
            .rows()?
            .into_iter()
            .filter(|r| r.suite == self.suite)
            .collect())
    }
    fn sweep(&mut self) -> Result<(), String> {
        self.inner.sweep()
    }
    fn uncalled(&mut self, rune: &str) -> Result<Option<String>, String> {
        self.inner.uncalled(rune)
    }
}

/// The reason the lifecycle recorded for `batch`'s newest pass, when that pass ended
/// `PassIncomplete`; `listed` is the answer of `spira-lc list --batches --batch <batch>`.
pub fn pass_without_verdict(listed: &str, batch: &str) -> Result<Option<String>, String> {
    let rows: Vec<serde_json::Value> = serde_json::from_str(listed)
        .map_err(|e| format!("spira-lc list --batches {batch}: not a batch list: {e}"))?;
    let row = rows
        .iter()
        .find(|b| b["batch_id"] == batch)
        .ok_or_else(|| format!("spira-lc list --batches {batch}: no such batch"))?;
    let newest = row["passes"].as_array().and_then(|p| p.last());
    Ok(newest
        .filter(|p| p["verdict"] == "incomplete")
        .map(|p| p["reason"].as_str().unwrap_or_default().to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(ttrrpo9)]
    #[test]
    fn the_newest_pass_that_ended_incomplete_gives_its_recorded_reason_and_a_judged_one_gives_none()
    {
        let listed = |passes: &str| format!(r#"[{{"batch_id":"b1","passes":{passes}}}]"#);
        let incomplete = listed(
            r#"[{"n":1,"verdict":"red"},{"n":2,"verdict":"incomplete","reason":"FAULT phase=x rc=75"}]"#,
        );
        assert_eq!(
            pass_without_verdict(&incomplete, "b1").unwrap().as_deref(),
            Some("FAULT phase=x rc=75")
        );
        let judged =
            listed(r#"[{"n":1,"verdict":"incomplete","reason":"r"},{"n":2,"verdict":"green"}]"#);
        assert_eq!(pass_without_verdict(&judged, "b1"), Ok(None));
        assert!(pass_without_verdict(&incomplete, "other").is_err());
        assert!(pass_without_verdict("garbage", "b1").is_err());
    }

    #[test_id(tygk57p)]
    #[test]
    fn an_unreached_row_reads_as_the_unreached_outcome_and_no_other() {
        assert_eq!(outcome("UNREACHED"), Some(Outcome::Unreached));
        assert_ne!(outcome("UNREACHED"), outcome("FLAKY"));
        assert_ne!(outcome("UNREACHED"), outcome("RETURNED"));
    }
    use spira_test_id::test_id;

    struct Unclaimed {
        now: i64,
        rows: Vec<Row>,
    }

    impl Menders for Unclaimed {
        fn now(&self) -> i64 {
            self.now
        }
        fn sleep(&mut self, secs: i64) {
            self.now += secs;
        }
        fn rows(&mut self) -> Result<Vec<Row>, String> {
            Ok(self.rows.clone())
        }
        fn sweep(&mut self) -> Result<(), String> {
            Ok(())
        }
        fn uncalled(&mut self, _: &str) -> Result<Option<String>, String> {
            Ok(None)
        }
    }

    #[test_id(tlpzsz4)]
    #[test]
    fn a_row_its_dead_mender_left_waiting_is_given_up_at_the_pickup_bound_as_unsure() {
        let rows =
            parse_rows(r#"[{"pass":1,"suite":"s","state":"WAITING","failed_at":1000,"lost":1}]"#)
                .unwrap();
        let mut m = Unclaimed { now: 1100, rows };
        let said = wait(&mut m, 300, 900).unwrap();
        assert_eq!(m.now, 1900);
        assert_eq!(said[0].outcome, Outcome::Unsure);
        assert_eq!(said[0].lapse, Some(Lapse::Unpicked));
    }

    #[test_id(t534xc4)]
    #[test]
    fn a_red_no_mender_is_called_for_is_answered_at_once_with_the_red_as_its_reason() {
        let why = format!(
            "r was refused (IMAGE-ABSENT); {}",
            lifecycle::mending::NO_MENDER
        );
        let listed = format!(r#"[{{"pass":1,"suite":"s","state":"UNSURE","diagnosis":"{why}"}}]"#);
        let mut m = Unclaimed {
            now: 1000,
            rows: parse_rows(&listed).unwrap(),
        };
        let said = answer(&mut m, "s", 300, 900).unwrap();
        assert_eq!(m.now, 1000);
        assert_eq!(said.lapsed(), Some(why));
    }

    #[test_id(tv7ehx8)]
    #[test]
    fn an_unpicked_row_gives_its_note_when_no_item_was_filed_and_the_schedulers_word_when_one_was()
    {
        let said = |row: &str| {
            let rows = parse_rows(&format!("[{row}]")).unwrap();
            let mut m = Unclaimed { now: 1000, rows };
            wait(&mut m, 300, 900).unwrap()[0].diagnosis.clone()
        };
        let row = |more: &str| {
            format!(r#"{{"pass":1,"suite":"s","state":"WAITING","failed_at":1000{more}}}"#)
        };
        let noted = said(&row(r#","diagnosis":"the spec could not be written""#));
        assert!(
            noted.ends_with("; the spec could not be written"),
            "{noted}"
        );
        let unnoted = said(&row(""));
        assert!(unnoted.contains("no mender item is bound"), "{unnoted}");
        let filed = said(&row(r#","mender":"sp-m","diagnosis":"an earlier note""#));
        assert!(
            filed.contains("the scheduler refused no mender call"),
            "{filed}"
        );
    }

    #[test_id(tafyng5)]
    #[test]
    fn a_taken_row_whose_agent_never_spoke_is_waited_on_from_its_claim_and_said_to_be_taken() {
        let listed =
            r#"[{"pass":1,"suite":"s","state":"WAITING","failed_at":1000,"mender":"sp-m"}]"#;
        let mut rows = parse_rows(listed).unwrap();
        claims(&mut rows, |id| {
            Ok(format!(
                r#"{{"bead":{{"bead_id":"{id}","state":"WORKING","since":1500}}}}"#
            ))
        });
        let mut m = Unclaimed { now: 1100, rows };
        let said = wait(&mut m, 300, 900).unwrap();
        assert_eq!(m.now, 2400);
        assert_eq!(
            said[0].lapsed().unwrap(),
            "the mender of s was taken at 19700101T002500Z, silent since"
        );

        let mut unread = parse_rows(listed).unwrap();
        claims(&mut unread, |_| Err("store unreachable".into()));
        assert_eq!(unread[0].claimed_at, None);
    }

    #[test_id(ti3oxbc)]
    #[test]
    fn a_failure_given_up_after_silent_starts_reads_as_no_mender_having_worked_it() {
        let rows = parse_rows(
            r#"[{"pass":1,"suite":"s","state":"UNSURE","diagnosis":"taken at noon, silent since"}]"#,
        )
        .unwrap();
        let said = failure(rows[0].clone(), 900, "");
        assert_eq!(said.lapse, Some(Lapse::Unpicked));
        assert_eq!(said.lapsed().unwrap(), "taken at noon, silent since");
    }

    #[test_id(teo0dvg)]
    #[test]
    fn an_expired_row_settled_at_a_provisional_return_names_its_members_and_the_settlement() {
        let rows = parse_rows(
            r#"[{"pass":1,"suite":"s","state":"RETURNED","deadline":5,"diagnosis":"d","returned":["sp-a"],"expired":true,"provisional":{"Return":{"members":["sp-a"]}}},
                {"pass":1,"suite":"t","state":"FLAKY","deadline":5,"diagnosis":"d","expired":true,"provisional":"Flaky"},
                {"pass":1,"suite":"u","state":"RETURNED","deadline":5,"diagnosis":"d","expired":true}]"#,
        )
        .unwrap();
        let said: Vec<Failure> = rows.into_iter().map(|r| failure(r, 900, "")).collect();
        assert_eq!(said[0].outcome, Outcome::Returned);
        assert_eq!(said[0].members, ["sp-a"]);
        assert_eq!(
            said[0].lapse,
            Some(Lapse::Settled {
                kind: "return".into()
            })
        );
        assert_eq!(said[1].outcome, Outcome::Flaky);
        assert_eq!(
            said[1].lapse,
            Some(Lapse::Settled {
                kind: "flaky".into()
            })
        );
        assert!(matches!(said[2].lapse, Some(Lapse::Expired { .. })));
    }

    #[test_id(tk5domm)]
    #[test]
    fn a_merge_row_that_settled_unmended_returns_its_member_however_it_settled() {
        let rows = parse_rows(
            r#"[{"pass":0,"suite":"merge:sp-r","state":"RETURNED","diagnosis":"not a merge commit","returned":[]},
                {"pass":0,"suite":"merge:sp-e","state":"RETURNED","deadline":5,"diagnosis":"","expired":true},
                {"pass":0,"suite":"merge:sp-u","state":"UNSURE","diagnosis":"two readings"},
                {"pass":0,"suite":"merge:sp-m","state":"MENDED","diagnosis":"d"},
                {"pass":0,"suite":"merge:sp-w","state":"MENDING","diagnosis":"d"}]"#,
        )
        .unwrap();
        let said = returns(rows);
        let named: Vec<(&str, &str)> = said
            .iter()
            .map(|f| (f.suite.as_str(), f.members[0].as_str()))
            .collect();
        assert_eq!(
            named,
            [
                ("merge:sp-e", "sp-e"),
                ("merge:sp-r", "sp-r"),
                ("merge:sp-u", "sp-u")
            ]
        );
        assert!(said.iter().all(|f| f.outcome == Outcome::Returned));
        assert!(said[0].diagnosis.starts_with("mender expired at "));
        assert_eq!(said[1].diagnosis, "mend refused: not a merge commit");
        assert_eq!(said[2].diagnosis, "two readings");
    }

    #[test_id(tpr0v1d)]
    #[test]
    fn a_provisional_verdict_that_cannot_be_read_is_an_error_not_an_unjudged_expiry() {
        let planted =
            r#"[{"pass":1,"suite":"s","state":"FLAKY","expired":true,"provisional":"Sleepy"}]"#;
        assert!(parse_rows(planted).unwrap_err().contains("provisional"));
    }
}
