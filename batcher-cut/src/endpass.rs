//! The end of a red pass: wait for every mender, bounded by the last deadline, then hand the
//! settled outcomes to the pure decision. The machine owns each mender's deadline; this wait
//! only reads the rows, asks the machine to sweep what is overdue, and never outlives the
//! last deadline whatever the rows say or fail to say.

use batcher::mender::{Failure, Lapse, Outcome};
use serde_json::Value;
use std::collections::BTreeMap;

pub const POLL_SECS: i64 = 2;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub pass: u32,
    pub suite: String,
    pub state: String,
    pub deadline: Option<i64>,
    pub diagnosis: String,
    /// The round members a return sends back; none for a deadline expiry.
    pub returned: Vec<String>,
    /// The mend waits on an open ask; no deadline binds the wait while this holds.
    pub ask_open: bool,
    pub picked_at: Option<i64>,
    /// RETURNED by the deadline, not by anyone's verdict.
    pub expired: bool,
}

pub trait Menders {
    fn now(&self) -> i64;
    fn sleep(&mut self, secs: i64);
    fn rows(&mut self) -> Result<Vec<Row>, String>;
    /// Applies the machine's expiry to every overdue MENDING row, and gives a row whose awaited
    /// ask has closed a fresh `deadline_s` to record its mend.
    fn sweep(&mut self, deadline_s: i64) -> Result<(), String>;
}

/// Every row of the listing, each carrying the pass it belongs to.
pub fn parse_rows(json: &str) -> Result<Vec<Row>, String> {
    let v: Vec<Value> =
        serde_json::from_str(json).map_err(|e| format!("mending list: unparsed reply: {e}"))?;
    Ok(v.iter()
        .filter_map(|r| {
            Some(Row {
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
                ask_open: r.get("ask_open").and_then(Value::as_bool).unwrap_or(false),
                picked_at: r.get("picked_at").and_then(Value::as_i64),
                expired: r.get("expired").and_then(Value::as_bool).unwrap_or(false),
            })
        })
        .collect())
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
        _ => return None,
    })
}

/// The latest moment the wait may still be going: the last MENDING deadline, and for a row not
/// yet picked up a full `deadline_s` from now, which is the latest its own deadline can fall.
fn cap(rows: &[Row], now: i64, deadline_s: i64) -> i64 {
    rows.iter()
        .filter(|r| live(r))
        .map(|r| r.deadline.unwrap_or(now + deadline_s))
        .max()
        .unwrap_or(now)
}

fn asks(rows: &[Row]) -> bool {
    rows.iter().any(|r| live(r) && r.ask_open)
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
fn settled_rows<M: Menders>(m: &mut M, deadline_s: i64) -> Result<Vec<Row>, String> {
    let began = m.now();
    let mut rows = retried(m, deadline_s, M::rows)?;
    let mut ceiling = cap(&rows, began, deadline_s);
    if asks(&rows) {
        ceiling = ceiling.max(m.now() + deadline_s);
    }
    let mut cut = false;
    while rows.iter().any(live) {
        let now = m.now();
        let asked = asks(&rows);
        // A stale ask holds nothing open: only a read that shows it does.
        if now >= ceiling && (cut || !asked) {
            let swept = m.sweep(deadline_s);
            rows = m.rows().map_err(past_deadline)?;
            if rows.iter().any(live) {
                swept.map_err(past_deadline)?;
            }
            break;
        }
        let read = if asked {
            m.sleep(POLL_SECS);
            m.sweep(deadline_s).and_then(|()| m.rows())
        } else {
            m.sleep(POLL_SECS.min(ceiling - now));
            m.rows()
        };
        cut = read.is_err();
        let Ok(read) = read else { continue };
        rows = read;
        ceiling = ceiling.max(if asked || asks(&rows) {
            m.now() + deadline_s
        } else {
            rows.iter()
                .filter(|r| r.state == "MENDING")
                .filter_map(|r| r.deadline)
                .max()
                .unwrap_or(ceiling)
        });
    }
    Ok(rows)
}

/// `queue round return` refuses to name nobody, so a RETURNED row that names nobody was not a
/// mender's verdict.
fn lapse(r: &Row) -> Option<Lapse> {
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

fn failure(r: Row) -> Failure {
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
pub fn wait<M: Menders>(m: &mut M, deadline_s: i64) -> Result<Vec<Failure>, String> {
    Ok(settled_rows(m, deadline_s)?
        .into_iter()
        .map(failure)
        .collect())
}

/// Waits on the row of `red` and answers what its mender said; a row still live past its
/// deadline said nothing.
pub fn answer<M: Menders>(m: &mut M, red: &str, deadline_s: i64) -> Result<Failure, String> {
    let row = settled_rows(m, deadline_s)?
        .into_iter()
        .find(|r| r.suite == red)
        .ok_or_else(|| format!("no mender row of {red}"))?;
    if live(&row) {
        return Err(format!(
            "no mender outcome of {red} by the last deadline ({})",
            row.state
        ));
    }
    Ok(failure(row))
}

/// The answer of the mender of `red`: `locate` points `m` at the batch's pass, and `open` is
/// called when a read shows that pass has no row of `red`.
pub fn open_and_answer<M: Menders>(
    m: &mut M,
    red: &str,
    deadline_s: i64,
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
    )
}

/// Holds the round's first pass on its pass-0 merge rows: `None` when the cut left no member to
/// a mender, else the settled outcomes once the last row settles or its deadline passes.
pub fn settle_merges<M: Menders>(
    m: &mut M,
    deadline_s: i64,
) -> Result<Option<Vec<Failure>>, String> {
    if retried(m, deadline_s, M::rows)?.is_empty() {
        return Ok(None);
    }
    wait(m, deadline_s).map(Some)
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
/// WAITING or MENDING hides none.
pub fn returns_by_pass(rows: Vec<Row>) -> Vec<(u32, Failure)> {
    let mut newest: BTreeMap<String, Row> = BTreeMap::new();
    for r in rows.into_iter().filter(|r| !live(r)) {
        if newest.get(&r.suite).is_none_or(|kept| r.pass >= kept.pass) {
            newest.insert(r.suite.clone(), r);
        }
    }
    newest
        .into_values()
        .filter(|r| r.state == "RETURNED" && !r.returned.is_empty())
        .map(|r| {
            let failure = Failure {
                suite: r.suite,
                outcome: Outcome::Returned,
                diagnosis: r.diagnosis,
                members: r.returned,
                lapse: None,
            };
            (r.pass, failure)
        })
        .collect()
}

pub fn returns(rows: Vec<Row>) -> Vec<Failure> {
    returns_by_pass(rows).into_iter().map(|(_, f)| f).collect()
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
        Ok(all_rows(self.env, self.batch)?
            .into_iter()
            .filter(|r| r.pass == pass)
            .collect())
    }
    fn sweep(&mut self, deadline_s: i64) -> Result<(), String> {
        crate::io::lcq(
            self.env,
            &[
                "mending",
                "sweep",
                "--actor",
                "batcher",
                "--deadline-secs",
                &deadline_s.to_string(),
            ],
        )
        .map(|_| ())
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
    fn sweep(&mut self, deadline_s: i64) -> Result<(), String> {
        (**self).sweep(deadline_s)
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
    fn sweep(&mut self, deadline_s: i64) -> Result<(), String> {
        self.inner.sweep(deadline_s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t2rs4hh)]
    #[test]
    fn only_the_live_rows_of_the_current_pass_are_reds_still_being_mended() {
        let rows = parse_rows(
            r#"[{"pass":0,"suite":"merge:a","state":"MENDING"},
                {"pass":1,"suite":"old","state":"MENDING"},
                {"pass":2,"suite":"unit-tests","state":"MENDING"},
                {"pass":2,"suite":"queued","state":"WAITING"},
                {"pass":2,"suite":"settled","state":"RETURNED"}]"#,
        )
        .unwrap();
        assert_eq!(live_reds(&rows, 2), ["unit-tests", "queued"]);
        assert!(live_reds(&rows, 0).is_empty());
    }

    struct Fake {
        t: i64,
        slept: i64,
        script: Vec<(i64, Vec<Row>)>,
        swept: u32,
        stuck: bool,
    }
    fn row(suite: &str, state: &str, deadline: Option<i64>) -> Row {
        Row {
            pass: 1,
            suite: suite.into(),
            state: state.into(),
            deadline,
            diagnosis: "d".into(),
            returned: vec![],
            ask_open: false,
            picked_at: None,
            expired: false,
        }
    }

    #[test_id(t32y495)]
    #[test]
    fn an_expired_row_reads_back_with_its_pickup_from_the_machines_own_json() {
        let mut row = lifecycle::mending::MendingRow::failed("b-1", 2, "unit-tests");
        row.picked_at = Some(1000);
        row.expired = true;
        let mut listed = serde_json::to_value(&row).unwrap();
        listed["state"] = "RETURNED".into();
        let read = parse_rows(&Value::Array(vec![listed]).to_string()).unwrap();
        assert_eq!((read[0].picked_at, read[0].expired), (Some(1000), true));
    }

    #[test_id(tteg7sk)]
    #[test]
    fn a_return_that_names_nobody_is_read_as_what_made_it() {
        let read = |diagnosis: &str, expired| {
            let row = Row {
                diagnosis: diagnosis.into(),
                expired,
                ..row("a", "RETURNED", Some(1300))
            };
            failure(row).lapse
        };
        let closed = format!("half\n{}", lifecycle::mending::BATCH_CLOSED);
        assert_eq!(
            read("half", true),
            Some(Lapse::Expired {
                deadline: "19700101T002140Z".into()
            })
        );
        assert_eq!(read(&closed, false), Some(Lapse::BatchClosed));
        assert_eq!(read("fix no longer applies", false), Some(Lapse::Refused));
        assert_eq!(failure(returned_on(1, "a", "sp-a")).lapse, None);
    }

    #[test_id(t5ykr5v)]
    #[test]
    fn waiting_on_one_suite_ignores_a_live_row_of_another() {
        let script = vec![(
            0,
            vec![
                row("unit-tests", "RETURNED", None),
                row("test-x.sh", "MENDING", Some(10_000)),
            ],
        )];
        let mut m = OneSuite {
            inner: Fake {
                t: 0,
                slept: 0,
                script,
                swept: 0,
                stuck: false,
            },
            suite: "unit-tests",
        };
        let got = wait(&mut m, 300).unwrap();
        assert_eq!(
            got.iter()
                .map(|f| (f.suite.as_str(), f.outcome))
                .collect::<Vec<_>>(),
            [("unit-tests", Outcome::Returned)]
        );
        assert_eq!(m.inner.slept, 0, "the other suite's row is not waited on");
    }

    impl Menders for Fake {
        fn now(&self) -> i64 {
            self.t
        }
        fn sleep(&mut self, secs: i64) {
            self.t += secs;
            self.slept += secs;
        }
        fn rows(&mut self) -> Result<Vec<Row>, String> {
            let t = self.t;
            Ok(self
                .script
                .iter()
                .rev()
                .find(|(at, _)| *at <= t)
                .map(|(_, r)| r.clone())
                .unwrap_or_default())
        }
        fn sweep(&mut self, _deadline_s: i64) -> Result<(), String> {
            self.swept += 1;
            if !self.stuck {
                for (_, rows) in self.script.iter_mut() {
                    for r in rows.iter_mut().filter(|r| r.state == "MENDING") {
                        r.state = "RETURNED".into();
                    }
                }
            }
            Ok(())
        }
    }
    fn fake(script: Vec<(i64, Vec<Row>)>) -> Fake {
        Fake {
            t: 1000,
            slept: 0,
            script,
            swept: 0,
            stuck: false,
        }
    }

    #[test_id(tkdiwm6)]
    #[test]
    fn only_returned_rows_that_name_a_member_are_returns() {
        let mut named = row("test-a.sh", "RETURNED", None);
        named.returned = vec!["m2".into()];
        let rows = vec![
            named,
            row("test-b.sh", "RETURNED", None),
            row("test-c.sh", "MENDED", None),
        ];
        let got = returns(rows);
        assert_eq!(got.len(), 1);
        assert_eq!(
            (got[0].suite.as_str(), got[0].members.clone()),
            ("test-a.sh", vec!["m2".to_string()])
        );
    }

    #[test_id(tfdxcfk)]
    #[test]
    fn settled_rows_return_without_waiting() {
        let mut f = fake(vec![(
            0,
            vec![row("a", "MENDED", Some(1300)), row("b", "FLAKY", None)],
        )]);
        let out = wait(&mut f, 300).unwrap();
        assert_eq!((f.slept, f.swept), (0, 0));
        assert_eq!(
            out.iter().map(|x| x.outcome).collect::<Vec<_>>(),
            [Outcome::Mended, Outcome::Flaky]
        );
    }

    #[test_id(tzoqe7b)]
    #[test]
    fn the_wait_ends_when_the_last_mender_settles_not_at_its_deadline() {
        let mut f = fake(vec![
            (0, vec![row("a", "MENDING", Some(1300))]),
            (1040, vec![row("a", "ENVIRONMENT", Some(1300))]),
        ]);
        let out = wait(&mut f, 300).unwrap();
        assert!((40..=42).contains(&f.slept), "slept {}", f.slept);
        assert_eq!(out[0].outcome, Outcome::Environment);
    }

    fn merge_row(id: &str, state: &str, deadline: Option<i64>) -> Row {
        Row {
            pass: 0,
            ..row(&batcher::mender::merge_suite(id), state, deadline)
        }
    }

    #[test_id(ty6muwp)]
    #[test]
    fn pass_one_does_not_start_while_a_merge_row_is_open_and_starts_as_soon_as_the_last_settles() {
        let mut f = fake(vec![
            (
                0,
                vec![
                    merge_row("sp-a", "MENDING", Some(1900)),
                    merge_row("sp-b", "WAITING", None),
                ],
            ),
            (
                1030,
                vec![
                    merge_row("sp-a", "MENDED", Some(1900)),
                    merge_row("sp-b", "WAITING", None),
                ],
            ),
            (
                1070,
                vec![
                    merge_row("sp-a", "MENDED", Some(1900)),
                    merge_row("sp-b", "RETURNED", Some(1900)),
                ],
            ),
        ]);
        let out = settle_merges(&mut f, 900)
            .unwrap()
            .expect("a row is held on");
        assert!(
            (70..=72).contains(&f.slept),
            "held {}s: the last row settled at 70s, not at its deadline",
            f.slept
        );
        assert_eq!(f.swept, 0);
        assert_eq!(
            out.iter()
                .map(|x| (x.suite.as_str(), x.outcome))
                .collect::<Vec<_>>(),
            [
                ("merge:sp-a", Outcome::Mended),
                ("merge:sp-b", Outcome::Returned)
            ]
        );
    }

    #[test_id(tczhdmc)]
    #[test]
    fn a_pending_member_with_no_merge_row_is_unsure_and_only_mended_rows_name_owners() {
        let pending: std::collections::BTreeSet<String> = ["sp-a".to_string()].into();
        let none = unopened_merge_failures(&pending);
        assert_eq!(
            (none[0].suite.as_str(), none[0].outcome),
            ("merge:sp-a", Outcome::Unsure)
        );
        let mixed = vec![
            Failure {
                suite: "merge:sp-a".into(),
                outcome: Outcome::Mended,
                diagnosis: String::new(),
                members: vec![],
                lapse: None,
            },
            Failure {
                suite: "merge:sp-b".into(),
                outcome: Outcome::Returned,
                diagnosis: String::new(),
                members: vec![],
                lapse: None,
            },
            Failure {
                suite: "unit".into(),
                outcome: Outcome::Mended,
                diagnosis: String::new(),
                members: vec![],
                lapse: None,
            },
        ];
        assert_eq!(mended_owners(&mixed), ["sp-a"]);
    }

    #[test_id(t4gkotf)]
    #[test]
    fn mended_tips_keep_only_owners_that_are_members_and_have_a_tip() {
        let member = |id: &str| batcher::core::Member {
            id: id.into(),
            tip: "t".into(),
            title: String::new(),
            priority: None,
            express: false,
            base_fix: false,
            certified_at: 0,
            stack: Default::default(),
            blocked_by: vec![],
            provisional: false,
            entangled: vec![],
        };
        let owners = vec!["sp-a".to_string(), "sp-b".to_string(), "sp-c".to_string()];
        let reply = r#"{"sp-a":"aaa","sp-b":null,"sp-z":"zzz"}"#;
        let got = mended_tips(reply, &owners, &[member("sp-a"), member("sp-b")]).unwrap();
        assert_eq!(
            got.into_iter().collect::<Vec<_>>(),
            [("sp-a".to_string(), "aaa".to_string())]
        );
        assert!(mended_tips("nope", &owners, &[]).is_err());
    }

    #[test_id(tjyxrbs)]
    #[test]
    fn the_members_the_cut_left_to_a_mender_are_those_with_a_pass_zero_merge_row() {
        let rows = [
            merge_row("sp-a", "MENDED", None),
            Row {
                pass: 1,
                ..row("merge:sp-late", "WAITING", None)
            },
            Row {
                pass: 0,
                ..row("test-x.sh", "WAITING", None)
            },
        ];
        assert_eq!(
            pending_merges(&rows).into_iter().collect::<Vec<_>>(),
            ["sp-a"]
        );
    }

    #[test_id(tyyqkjg)]
    #[test]
    fn a_round_with_no_merge_row_is_not_held() {
        let mut f = fake(vec![(0, vec![])]);
        assert_eq!(settle_merges(&mut f, 900).unwrap(), None);
        assert_eq!((f.slept, f.swept), (0, 0));
    }

    #[test_id(tn5flke)]
    #[test]
    fn a_merge_row_still_open_at_the_deadline_is_settled_unsure_and_the_hold_ends() {
        let mut f = fake(vec![(0, vec![merge_row("sp-a", "WAITING", None)])]);
        f.stuck = true;
        let out = settle_merges(&mut f, 300).unwrap().unwrap();
        assert!(f.t <= 1300, "held until {}", f.t);
        assert_eq!(out[0].outcome, Outcome::Unsure);
    }

    #[test_id(t9n2tjf)]
    #[test]
    fn an_overdue_row_is_swept_at_the_deadline_and_the_wait_never_passes_it() {
        let mut f = fake(vec![(
            0,
            vec![
                row("a", "MENDING", Some(1300)),
                row("b", "MENDING", Some(1200)),
            ],
        )]);
        let out = wait(&mut f, 300).unwrap();
        assert!(f.t <= 1300, "waited until {}", f.t);
        assert_eq!(f.swept, 1);
        assert!(out.iter().all(|x| x.outcome == Outcome::Returned));
    }

    #[test_id(t7qel2f)]
    #[test]
    fn a_row_the_machine_does_not_settle_is_unsure_and_the_wait_still_ends() {
        let mut f = fake(vec![(0, vec![row("a", "MENDING", Some(1100))])]);
        f.stuck = true;
        let out = wait(&mut f, 300).unwrap();
        assert!(f.t <= 1100);
        assert_eq!(out[0].outcome, Outcome::Unsure);
        assert!(out[0].diagnosis.contains("MENDING"));
    }

    #[test_id(tuo65b4)]
    #[test]
    fn a_waiting_row_is_bounded_by_a_full_deadline_from_now() {
        let mut f = fake(vec![(0, vec![row("a", "WAITING", None)])]);
        f.stuck = true;
        let out = wait(&mut f, 300).unwrap();
        assert!(f.t <= 1300, "waited until {}", f.t);
        assert_eq!(out[0].outcome, Outcome::Unsure);
    }

    #[test_id(th69p27)]
    #[test]
    fn a_waiting_row_picked_up_late_never_extends_the_wait_past_a_deadline_from_when_the_wait_began(
    ) {
        let mut f = fake(vec![
            (0, vec![row("a", "WAITING", None)]),
            (1100, vec![row("a", "MENDING", Some(1400))]),
        ]);
        f.stuck = true;
        wait(&mut f, 300).unwrap();
        assert!(f.t <= 1400);
    }

    #[test_id(tydfjq1)]
    #[test]
    fn a_mend_waiting_on_an_open_ask_is_not_returned_at_its_deadline() {
        let waiting = Row {
            ask_open: true,
            ..row("a", "MENDING", Some(1300))
        };
        let mut f = fake(vec![
            (0, vec![waiting]),
            (2000, vec![row("a", "MENDED", Some(2300))]),
        ]);
        f.stuck = true;
        let out = wait(&mut f, 300).unwrap();
        assert!(f.t >= 2000, "returned at {}", f.t);
        assert_eq!(out[0].outcome, Outcome::Mended);
    }

    #[test_id(t2bg5u0)]
    #[test]
    fn the_listing_keeps_every_pass_and_names_each_rows_pass() {
        let json = r#"[{"pass":1,"suite":"a","state":"MENDED","deadline":5,"diagnosis":null},{"pass":2,"suite":"b","state":"MENDING","deadline":9,"diagnosis":"x"}]"#;
        let rows = parse_rows(json).unwrap();
        assert_eq!(
            rows.iter()
                .map(|r| (r.pass, r.suite.as_str()))
                .collect::<Vec<_>>(),
            [(1, "a"), (2, "b")]
        );
        assert_eq!(
            rows[1],
            Row {
                pass: 2,
                suite: "b".into(),
                state: "MENDING".into(),
                deadline: Some(9),
                diagnosis: "x".into(),
                returned: vec![],
                ask_open: false,
                picked_at: None,
                expired: false,
            }
        );
        assert!(parse_rows("nope").is_err());
    }

    fn returned_on(pass: u32, suite: &str, member: &str) -> Row {
        Row {
            pass,
            returned: vec![member.into()],
            ..row(suite, "RETURNED", None)
        }
    }

    #[test_id(tzcza6g)]
    #[test]
    fn a_return_on_an_earlier_pass_still_returns_when_the_later_pass_has_only_a_waiting_row() {
        let waiting = Row {
            pass: 2,
            ..row("s", "WAITING", None)
        };
        let got = returns(vec![
            returned_on(1, "s", "sp-a"),
            waiting,
            Row {
                pass: 2,
                ..row("s", "MENDING", Some(9))
            },
        ]);
        assert_eq!(
            got.iter()
                .map(|f| (f.suite.as_str(), f.members.clone()))
                .collect::<Vec<_>>(),
            [("s", vec!["sp-a".to_string()])]
        );
    }

    #[test_id(t783hd3)]
    #[test]
    fn the_newest_settled_row_of_a_suite_decides_whatever_the_listing_order() {
        let mended = Row {
            pass: 2,
            ..row("s", "MENDED", Some(9))
        };
        assert!(returns(vec![mended.clone(), returned_on(1, "s", "sp-a")]).is_empty());
        assert!(returns(vec![returned_on(1, "s", "sp-a"), mended]).is_empty());
        let later = returned_on(3, "s", "sp-b");
        let got = returns(vec![later, returned_on(1, "s", "sp-a")]);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].members, ["sp-b"]);
    }

    #[test_id(tc2hp00)]
    #[test]
    fn a_row_still_live_past_its_deadline_is_no_answer_and_a_settled_one_is_what_it_said() {
        let mut silent = fake(vec![(0, vec![row("unit-tests", "WAITING", None)])]);
        assert!(answer(&mut silent, "unit-tests", 60)
            .unwrap_err()
            .contains("no mender outcome"));
        let returned = Row {
            returned: vec!["m2".into()],
            ..row("unit-tests", "RETURNED", None)
        };
        assert_eq!(
            answer(&mut fake(vec![(0, vec![returned])]), "unit-tests", 60)
                .unwrap()
                .members,
            ["m2"]
        );
    }

    /// A store whose `rows` reads numbered in `cut` cannot tell.
    struct Cut {
        inner: Fake,
        reads: u32,
        cut: std::ops::Range<u32>,
    }

    impl Menders for Cut {
        fn now(&self) -> i64 {
            self.inner.now()
        }
        fn sleep(&mut self, secs: i64) {
            self.inner.t += secs;
        }
        fn rows(&mut self) -> Result<Vec<Row>, String> {
            self.reads += 1;
            if self.cut.contains(&(self.reads - 1)) {
                return Err("held past max_read_ms".into());
            }
            self.inner.rows()
        }
        fn sweep(&mut self, deadline_s: i64) -> Result<(), String> {
            self.inner.sweep(deadline_s)
        }
    }

    fn cut(reads: std::ops::Range<u32>, script: Vec<(i64, Vec<Row>)>) -> Cut {
        Cut {
            inner: fake(script),
            reads: 0,
            cut: reads,
        }
    }

    #[test_id(tjy3uor)]
    #[test]
    fn a_read_that_cannot_tell_is_retried_and_the_mender_still_answers() {
        let mut m = cut(0..1, vec![(0, vec![row("a", "ENVIRONMENT", None)])]);
        assert_eq!(
            answer(&mut m, "a", 300).unwrap().outcome,
            Outcome::Environment
        );
        let mut m = cut(
            1..3,
            vec![
                (0, vec![row("a", "MENDING", Some(1300))]),
                (1004, vec![row("a", "MENDED", Some(1300))]),
            ],
        );
        assert_eq!(answer(&mut m, "a", 300).unwrap().outcome, Outcome::Mended);
        let mut m = cut(0..1, vec![(0, vec![merge_row("sp-a", "MENDED", None)])]);
        assert_eq!(
            settle_merges(&mut m, 300).unwrap().unwrap()[0].outcome,
            Outcome::Mended
        );
    }

    #[test_id(tad4bq9)]
    #[test]
    fn reads_cut_to_the_end_are_no_answer_only_past_the_deadline_and_name_the_error() {
        let asked = Row {
            ask_open: true,
            ..row("a", "MENDING", Some(1300))
        };
        for (reads, script) in [
            (0..u32::MAX, vec![]),
            (
                1..u32::MAX,
                vec![(0, vec![row("a", "MENDING", Some(1300))])],
            ),
            (1..u32::MAX, vec![(0, vec![asked])]),
        ] {
            let mut m = cut(reads, script);
            let why = answer(&mut m, "a", 300).unwrap_err();
            assert!(why.contains("held past max_read_ms"), "{why}");
            assert!(
                (1300..=1304).contains(&m.inner.t),
                "gave up at {}",
                m.inner.t
            );
        }
    }

    #[test_id(tbe4jsr)]
    #[test]
    fn a_cut_read_just_after_an_ask_is_seen_does_not_end_the_wait() {
        let asked = |deadline| Row {
            ask_open: true,
            ..row("a", "MENDING", Some(deadline))
        };
        let mended = (1008, vec![row("a", "MENDED", None)]);
        for (reads, script) in [
            (
                2..3,
                vec![
                    (0, vec![row("a", "MENDING", Some(1004))]),
                    (1002, vec![asked(1004)]),
                    mended.clone(),
                ],
            ),
            (1..2, vec![(0, vec![asked(900)]), mended.clone()]),
        ] {
            let mut m = cut(reads, script);
            m.inner.stuck = true;
            assert_eq!(answer(&mut m, "a", 300).unwrap().outcome, Outcome::Mended);
        }
    }

    #[test_id(t1smwz1)]
    #[test]
    fn a_cut_read_neither_loses_the_pass_nor_opens_a_second_mender_row() {
        let mut m = cut(0..1, vec![(0, vec![row("a", "MENDED", None)])]);
        let (mut located, mut opened) = (0, false);
        let said = open_and_answer(
            &mut m,
            "a",
            300,
            |_| {
                located += 1;
                (located > 1).then_some(()).ok_or_else(|| "cut".into())
            },
            || {
                opened = true;
                Ok(())
            },
        );
        assert_eq!(said.unwrap().outcome, Outcome::Mended);
        assert_eq!((located, opened), (2, false));
    }
}
