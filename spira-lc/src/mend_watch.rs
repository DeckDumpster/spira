//! `mend-watch [--seen FILE | --times]`: one alarm line per breach of the mender bounds. A MENDING row
//! past its deadline should never exist (the sweep returns it), and a bead mended more than
//! `MAX_MENDS_PER_DAY` times in a day is a loop. Silence on stdout means no breach; with
//! `--seen`, a breach already announced is not repeated until it clears and returns. With `--times`
//! the breach lines are followed by `MEND-WATCH NEXT-DEADLINE <epoch>` and `MEND-WATCH NEXT-AGE-OUT <epoch>`.

use std::collections::BTreeSet;

use crate::{flag, CANNOT_TELL};

pub const MAX_MENDS_PER_DAY: i64 = 2;
const DAY_S: i64 = 86_400;

#[derive(Debug, PartialEq, Eq)]
pub struct Breach {
    pub key: String,
    pub line: String,
}

pub fn overdue_breach(batch: &str, pass: &str, suite: &str, deadline: i64, now: i64) -> Breach {
    let key = format!("overdue:{batch}#{pass}#{suite}");
    let line = format!("MEND-WATCH OVERDUE {batch}#{pass}#{suite} is MENDING {}s past its deadline; the sweep did not return it", now - deadline);
    Breach { key, line }
}

pub fn mends_breach(bead: &str, n: i64) -> Option<Breach> {
    (n > MAX_MENDS_PER_DAY).then(|| Breach {
        key: format!("mends:{bead}"),
        line: format!(
            "MEND-WATCH MENDS {bead} was mended {n} times in 24h (limit {MAX_MENDS_PER_DAY})"
        ),
    })
}

/// The breaches not yet in `seen`, in order.
pub fn fresh<'a>(breaches: &'a [Breach], seen: &BTreeSet<String>) -> Vec<&'a Breach> {
    breaches.iter().filter(|b| !seen.contains(&b.key)).collect()
}

fn text(row: &serde_json::Value, col: &str) -> String {
    match row.get(col) {
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(v) if !v.is_null() => v.to_string(),
        _ => String::new(),
    }
}

/// The rows still MENDING past their deadline, soonest first.
fn overdue_rows<B: state_store::Backend>(
    store: &crate::control::store::Store<B>,
    now: i64,
) -> Result<Vec<serde_json::Value>, state_store::Error> {
    let mut rows: Vec<_> = store
        .live_mendings()?
        .into_iter()
        .filter_map(|m| {
            m.row
                .live_deadline(now)
                .filter(|d| *d <= now)
                .map(|d| (d, m))
        })
        .collect();
    rows.sort_by_key(|(d, _)| *d);
    Ok(rows.into_iter().map(|(d, m)| serde_json::json!({ "batch_id": m.row.batch_id, "pass": m.row.pass.to_string(), "suite": m.row.suite, "deadline": d.to_string() })).collect())
}

/// When the answer next changes with no write: the earliest future deadline of a MENDING row,
/// and the earliest time a bead over the daily cap sheds its oldest counted mend.
fn next_times<B: state_store::Backend>(
    store: &crate::control::store::Store<B>,
    now: i64,
) -> Result<(Option<i64>, Option<i64>), state_store::Error> {
    let deadline = store
        .live_mendings()?
        .into_iter()
        .filter_map(|m| m.row.live_deadline(now).filter(|d| *d > now))
        .min();
    let mut by_bead: std::collections::BTreeMap<String, Vec<i64>> = Default::default();
    for m in store.mends_since(now - DAY_S)? {
        by_bead.entry(m.bead_id).or_default().push(m.at);
    }
    let age_out = by_bead
        .values()
        .filter(|ats| ats.len() as i64 > MAX_MENDS_PER_DAY)
        .filter_map(|ats| ats.iter().min())
        .map(|oldest| oldest + DAY_S)
        .min();
    Ok((deadline, age_out))
}

/// The two lines `--times` appends, each only when there is a time.
fn times_lines(deadline: Option<i64>, age_out: Option<i64>) -> Vec<String> {
    deadline
        .map(|t| format!("MEND-WATCH NEXT-DEADLINE {t}"))
        .into_iter()
        .chain(age_out.map(|t| format!("MEND-WATCH NEXT-AGE-OUT {t}")))
        .collect()
}

/// Per bead, the mends recorded in the last day.
fn mend_counts<B: state_store::Backend>(
    store: &crate::control::store::Store<B>,
    now: i64,
) -> Result<Vec<serde_json::Value>, state_store::Error> {
    let mut counts: std::collections::BTreeMap<String, u64> = Default::default();
    for m in store.mends_since(now - DAY_S)? {
        *counts.entry(m.bead_id).or_default() += 1;
    }
    Ok(counts
        .into_iter()
        .map(|(bead, n)| serde_json::json!({ "bead": bead, "n": n.to_string() }))
        .collect())
}

/// Overdue rows (deadline at or before `now`) then beads over the daily cap, as breaches.
pub(crate) fn collect(
    overdue: &[serde_json::Value],
    mends: &[serde_json::Value],
    now: i64,
) -> Vec<Breach> {
    let mut breaches: Vec<Breach> = overdue
        .iter()
        .filter(|r| text(r, "deadline").parse().map_or(true, |d: i64| d <= now))
        .map(|r| {
            overdue_breach(
                &text(r, "batch_id"),
                &text(r, "pass"),
                &text(r, "suite"),
                text(r, "deadline").parse().unwrap_or(now),
                now,
            )
        })
        .collect();
    breaches.extend(mends.iter().filter_map(|r| {
        let bead = text(r, "bead");
        (!bead.is_empty() && bead != "null")
            .then(|| mends_breach(&bead, text(r, "n").parse().unwrap_or(0)))
            .flatten()
    }));
    breaches
}

pub(crate) fn run(host: &crate::control::served::Host, args: &[String]) -> (i32, String) {
    let store = match host.store() {
        Ok(s) => s,
        Err(e) => return (CANNOT_TELL, format!("cannot tell: {e}")),
    };
    answer(&store, args, host.now())
}

pub(crate) fn answer<B: state_store::Backend>(
    store: &crate::control::store::Store<B>,
    args: &[String],
    now: i64,
) -> (i32, String) {
    // No retry here: the request deadline is shorter than any useful pause, and the caller polls.
    let (overdue, mends) =
        match overdue_rows(store, now).and_then(|o| Ok((o, mend_counts(store, now)?))) {
            Ok(read) => read,
            Err(e) => return (CANNOT_TELL, format!("cannot tell: {e}")),
        };
    let breaches = collect(&overdue, &mends, now);
    if args.iter().any(|a| a == "--times") {
        return match next_times(store, now) {
            Ok((deadline, age_out)) => (
                0,
                breaches
                    .iter()
                    .map(|b| b.line.clone())
                    .chain(times_lines(deadline, age_out))
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            Err(e) => (CANNOT_TELL, format!("cannot tell: {e}")),
        };
    }
    let Some(path) = flag(args, "--seen") else {
        return (
            0,
            breaches
                .iter()
                .map(|b| b.line.as_str())
                .collect::<Vec<_>>()
                .join("\n"),
        );
    };
    let fs = crate::disk::fs();
    let seen: BTreeSet<String> = crate::disk::read_to_string(&path)
        .unwrap_or_default()
        .lines()
        .map(String::from)
        .collect();
    let out = fresh(&breaches, &seen)
        .iter()
        .map(|b| b.line.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let now_seen: Vec<&str> = breaches.iter().map(|b| b.key.as_str()).collect();
    if let Err(e) = fs.write(
        std::path::Path::new(&path),
        now_seen
            .iter()
            .map(|k| format!("{k}\n"))
            .collect::<String>()
            .as_bytes(),
    ) {
        return (CANNOT_TELL, format!("cannot record {path}: {e}"));
    }
    (0, out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::keys;
    use crate::control::records::encode;
    use crate::control::store::{MendRecord, MendingRecord, Store};
    use state_store::{Config, Contract, MemBackend, Object, Ports, Request, Txn};

    fn store() -> Store<MemBackend> {
        let clock = runtime::ports::VirtualClock::new(0);
        let c = Contract::open(
            MemBackend::new(),
            Ports::virtual_clock(&clock),
            Config {
                min_lock_ttl_ms: 1_000,
            },
        )
        .unwrap();
        Store::new(c, 1_000)
    }

    fn put(s: &Store<MemBackend>, key: &str, v: serde_json::Value) {
        s.contract()
            .txn(
                &Txn::new().put(key, Object::new(v)),
                &Request::new(&format!("put-{key}"), "t", "t"),
            )
            .unwrap();
    }

    #[test_id(ttnzvja)]
    #[test]
    fn a_mending_row_past_its_deadline_is_overdue_and_a_waiting_or_early_one_is_not() {
        let s = store();
        let row = |suite: &str, state: lifecycle::mending::MendingState, deadline: i64| {
            let mut m = MendingRecord::failed("batch-1", 1, suite, 10);
            m.row.state = state;
            m.row.deadline = Some(deadline);
            put(&s, &keys::mending(&m.row.key()), encode(&m).unwrap());
        };
        use lifecycle::mending::MendingState::{Mending, Waiting};
        row("late.sh", Mending, 900);
        row("early.sh", Mending, 1_100);
        row("waiting.sh", Waiting, 900);
        let rows = overdue_rows(&s, 1_000).unwrap();
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(
            (rows[0]["suite"].as_str(), rows[0]["deadline"].as_str()),
            (Some("late.sh"), Some("900"))
        );
    }

    #[test_id(t0di2yp)]
    #[test]
    fn a_row_inside_the_deadline_its_compiles_moved_is_not_overdue() {
        use lifecycle::mending::{Compile, MendingState, Reporter};
        let s = store();
        let row = |suite: &str, deadline: i64, since: Option<i64>| {
            let mut m = MendingRecord::failed("batch-1", 1, suite, 10);
            m.row.state = MendingState::Mending;
            m.row.deadline = Some(deadline);
            m.row.compile = since.map(|since| Compile {
                since,
                until: since + 3600,
                reporters: vec![Reporter { pid: 41, start: 7 }],
                checks: Vec::new(),
            });
            put(&s, &keys::mending(&m.row.key()), encode(&m).unwrap());
        };
        row("compiling.sh", 900, Some(700));
        row("compiled.sh", 1_100, None);
        let (rc, out) = answer(&s, &["--times".to_string()], 1_000);
        assert_eq!(rc, 0, "{out}");
        assert_eq!(out, "MEND-WATCH NEXT-DEADLINE 1100", "no overdue line");
        assert_eq!(overdue_rows(&s, 1_000).unwrap().len(), 0);
    }

    #[test_id(tlnq23q)]
    #[test]
    fn mends_are_counted_per_bead_over_the_last_day_only() {
        let s = store();
        let mend = |bead: &str, n: usize, at: i64| {
            let m = MendRecord {
                batch_id: "b".into(),
                pass: 1,
                suite: "s".into(),
                bead_id: bead.into(),
                from_tip: "f".into(),
                tip: "t".into(),
                checked: vec![],
                diagnosis: None,
                at,
                opened_at: at,
            };
            put(&s, &keys::mend(bead, at as u64, n), encode(&m).unwrap());
        };
        let now = 200_000;
        for n in 0..3 {
            mend("sp-loop", n, now - 100 + n as i64);
        }
        mend("sp-once", 0, now - 100);
        mend("sp-loop", 9, now - DAY_S - 1);
        let counts = mend_counts(&s, now).unwrap();
        let n = |bead: &str| {
            counts
                .iter()
                .find(|r| r["bead"] == bead)
                .map(|r| r["n"].as_str().unwrap().to_string())
        };
        assert_eq!(
            (n("sp-loop"), n("sp-once")),
            (Some("3".to_string()), Some("1".to_string()))
        );
        assert!(collect(&[], &counts, now)
            .iter()
            .any(|b| b.key == "mends:sp-loop"));
    }

    #[test_id(tnp3hpw)]
    #[test]
    fn mend_counts_read_the_opened_at_index_not_every_mend_ever() {
        use crate::control::store::counting::Counting;
        let clock = runtime::ports::VirtualClock::new(0);
        let c = Contract::open(
            Counting::default(),
            Ports::virtual_clock(&clock),
            Config {
                min_lock_ttl_ms: 1_000,
            },
        )
        .unwrap();
        let s = Store::new(c, 1_000);
        let now = 400_000;
        let record = |bead: &str, n: usize, at: i64| {
            let mut row = MendingRecord::failed("b", n as u32, "s", at);
            row.row.state = lifecycle::mending::MendingState::Mending;
            let key = keys::mending(&row.row.key());
            s.contract()
                .txn(
                    &Txn::new().put(&key, Object::new(encode(&row).unwrap())),
                    &Request::new(&format!("row-{bead}-{n}"), "t", "t"),
                )
                .unwrap();
            s.record_mend(
                &row.row,
                &[(bead.into(), "f".into(), "t".into())],
                &[],
                None,
                None,
                None,
                "a",
                at,
                &Request::new(&format!("mend-{bead}-{n}"), "t", "t"),
            )
            .unwrap();
        };
        for n in 0..200 {
            record("sp-old", n, now - DAY_S - 1_000 - n as i64);
        }
        for n in 0..3 {
            record("sp-new", 1_000 + n, now - 100 - n as i64);
        }
        s.contract().backend().take();
        let counts = mend_counts(&s, now).unwrap();
        let n = |bead: &str| {
            counts
                .iter()
                .find(|r| r["bead"] == bead)
                .map(|r| r["n"].as_str().unwrap().to_string())
        };
        assert_eq!((n("sp-new"), n("sp-old")), (Some("3".to_string()), None));
        let reads = s.contract().backend().take();
        assert!(
            reads
                .iter()
                .all(|(k, p, _)| !(*k == "range" && p.starts_with(keys::MENDS))),
            "{reads:?}"
        );
        assert!(
            reads
                .iter()
                .any(|(k, p, _)| *k == "range_newest_opened" && p.starts_with(keys::MENDS)),
            "{reads:?}"
        );
    }

    #[test_id(tjccnx6)]
    #[test]
    fn more_recent_mends_than_the_first_page_are_all_counted() {
        let clock = runtime::ports::VirtualClock::new(0);
        let c = Contract::open(
            MemBackend::new(),
            Ports::virtual_clock(&clock),
            Config {
                min_lock_ttl_ms: 1_000,
            },
        )
        .unwrap();
        let s = Store::new(c, 1_000);
        let now = 400_000;
        for n in 0..300usize {
            let mut row = MendingRecord::failed("b", n as u32, "s", now - 100 - n as i64);
            row.row.state = lifecycle::mending::MendingState::Mending;
            let key = keys::mending(&row.row.key());
            s.contract()
                .txn(
                    &Txn::new().put(&key, Object::new(encode(&row).unwrap())),
                    &Request::new(&format!("row-{n}"), "t", "t"),
                )
                .unwrap();
            s.record_mend(
                &row.row,
                &[("sp-many".into(), "f".into(), "t".into())],
                &[],
                None,
                None,
                None,
                "a",
                now - 100 - n as i64,
                &Request::new(&format!("mend-{n}"), "t", "t"),
            )
            .unwrap();
        }
        let counts = mend_counts(&s, now).unwrap();
        assert_eq!(
            counts
                .iter()
                .find(|r| r["bead"] == "sp-many")
                .map(|r| r["n"].as_str().unwrap().to_string()),
            Some("300".to_string())
        );
    }

    #[test_id(t1yp274)]
    #[test]
    fn a_failed_read_answers_cannot_tell_after_one_attempt_so_the_caller_owns_the_retry() {
        use crate::control::store::counting::Counting;
        for failing in ["range_in_state", "range_newest_opened"] {
            let clock = runtime::ports::VirtualClock::new(0);
            let c = Contract::open(
                Counting::default(),
                Ports::virtual_clock(&clock),
                Config {
                    min_lock_ttl_ms: 1_000,
                },
            )
            .unwrap();
            let s = Store::new(c, 1_000);
            s.contract().backend().take();
            *s.contract().backend().failing.lock().unwrap() = Some(failing);
            let (rc, out) = answer(&s, &[], 1_000);
            assert_eq!(rc, CANNOT_TELL, "{out}");
            assert!(
                out.contains("cannot tell") && out.contains("read ended"),
                "{out}"
            );
            let attempts = s
                .contract()
                .backend()
                .take()
                .iter()
                .filter(|(k, _, _)| *k == failing)
                .count();
            assert_eq!(attempts, 1, "{failing}");
        }
    }

    #[test_id(tvt5ner)]
    #[test]
    fn the_times_flag_adds_the_next_deadline_and_when_a_bead_over_the_cap_sheds_its_oldest_mend() {
        let clock = runtime::ports::VirtualClock::new(0);
        let c = Contract::open(
            MemBackend::new(),
            Ports::virtual_clock(&clock),
            Config {
                min_lock_ttl_ms: 1_000,
            },
        )
        .unwrap();
        let s = Store::new(c, 1_000);
        let now = 400_000;
        let mut row = MendingRecord::failed("b", 1, "s", now - 10);
        row.row.state = lifecycle::mending::MendingState::Mending;
        row.row.deadline = Some(now + 500);
        for (n, at) in [now - 9_000, now - 5_000, now - 100]
            .into_iter()
            .enumerate()
        {
            let mut each = MendingRecord::failed("b", n as u32 + 10, "s", at);
            each.row.state = lifecycle::mending::MendingState::Mending;
            s.contract()
                .txn(
                    &Txn::new().put(
                        &keys::mending(&each.row.key()),
                        Object::new(encode(&each).unwrap()),
                    ),
                    &Request::new(&format!("row-{n}"), "t", "t"),
                )
                .unwrap();
            s.record_mend(
                &each.row,
                &[("sp-loop".into(), "f".into(), "t".into())],
                &[],
                None,
                None,
                None,
                "a",
                at,
                &Request::new(&format!("mend-{n}"), "t", "t"),
            )
            .unwrap();
        }
        s.contract()
            .txn(
                &Txn::new().put(
                    &keys::mending(&row.row.key()),
                    Object::new(encode(&row).unwrap()),
                ),
                &Request::new("row", "t", "t"),
            )
            .unwrap();
        let (rc, out) = answer(&s, &["--times".to_string()], now);
        assert_eq!(rc, 0, "{out}");
        let lines: Vec<&str> = out.lines().collect();
        assert!(
            lines.contains(&format!("MEND-WATCH NEXT-DEADLINE {}", now + 500).as_str()),
            "{out}"
        );
        assert!(
            lines.contains(&format!("MEND-WATCH NEXT-AGE-OUT {}", now - 9_000 + DAY_S).as_str()),
            "{out}"
        );
        assert!(
            !answer(&s, &[], now).1.contains("NEXT-"),
            "the bare verb prints no times"
        );
    }

    #[test_id(t212mol)]
    #[test]
    fn more_than_two_mends_in_a_day_breaches_and_two_does_not() {
        assert!(mends_breach("sp-x", 2).is_none());
        assert_eq!(mends_breach("sp-x", 3).unwrap().key, "mends:sp-x");
    }

    #[test_id(tykrraf)]
    #[test]
    fn an_announced_breach_is_not_repeated_until_it_clears() {
        let bs = vec![
            overdue_breach("b", "1", "s", 10, 20),
            mends_breach("sp-x", 3).unwrap(),
        ];
        let seen: BTreeSet<String> = ["overdue:b#1#s".to_string()].into();
        assert_eq!(
            fresh(&bs, &seen)
                .iter()
                .map(|b| b.key.as_str())
                .collect::<Vec<_>>(),
            vec!["mends:sp-x"]
        );
        assert_eq!(fresh(&bs, &BTreeSet::new()).len(), 2);
    }

    #[test_id(t6boc8r)]
    #[test]
    fn the_overdue_line_says_how_late() {
        assert!(overdue_breach("b", "1", "s", 10, 70)
            .line
            .contains("60s past its deadline"));
    }

    fn overdue_row(deadline: i64) -> serde_json::Value {
        serde_json::json!({"batch_id": "batch-mend", "pass": "1", "suite": "test-f.sh", "deadline": deadline.to_string()})
    }

    #[test_id(tvk3ij5)]
    #[test]
    fn a_row_inside_its_deadline_is_no_breach() {
        assert!(collect(&[overdue_row(1_100)], &[], 1_000).is_empty());
    }

    #[test_id(tvwuwjy)]
    #[test]
    fn an_overdue_row_fires_the_alarm_naming_its_key() {
        let bs = collect(&[overdue_row(970)], &[], 1_000);
        assert_eq!(bs.len(), 1);
        assert!(
            bs[0]
                .line
                .starts_with("MEND-WATCH OVERDUE batch-mend#1#test-f.sh "),
            "{}",
            bs[0].line
        );
    }

    #[test_id(tacd8tu)]
    #[test]
    fn without_a_seen_set_every_breach_is_reported() {
        let bs = collect(&[overdue_row(970)], &[], 1_000);
        assert_eq!(fresh(&bs, &BTreeSet::new()).len(), 1);
    }

    #[test_id(torbq5h)]
    #[test]
    fn a_third_mend_in_a_day_fires_the_alarm_and_two_do_not() {
        let mends = [
            serde_json::json!({"bead": "sp-twice", "n": "2"}),
            serde_json::json!({"bead": "sp-loop", "n": "3"}),
        ];
        let bs = collect(&[], &mends, 1_000);
        assert_eq!(bs.len(), 1);
        assert!(
            bs[0]
                .line
                .starts_with("MEND-WATCH MENDS sp-loop was mended 3 times"),
            "{}",
            bs[0].line
        );
    }
}
