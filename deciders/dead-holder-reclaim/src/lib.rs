//! DEAD HOLDER RECLAIM: a WORKING row whose lease lapsed or whose holder's session is gone is taken
//! back. A holder still alive is asked to stop and the row is left for a later turn; a dead one gets
//! one versioned `HolderDead` event, a `reclaimed` fact and a note.

use decider::{Arg, Ask, Decider, Decision, Effect, Event, Input, Request, Values};
use serde::Serialize;

use crate::sentinel_rows::{parse_rows, LcRow};
use crate::sentinel_wire::{
    reaper_off, reclaim_grace_secs, Liveness, EVERY_MS, LIVENESS, STORE_MS,
};

pub const NAME: &str = "dead-holder-reclaim";
const ROWS: &str = "rows";
pub const STOP_HOLDER: &str = "sentinel-pass.stop_holder";
const STOP_MS: u64 = 30_000;
const HOLDER_DEAD: &str = "\"HolderDead\"";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub grace_secs: u64,
    pub off: bool,
}

/// What the stop's runner is handed.
#[derive(Serialize)]
struct Stop<'a> {
    id: &'a str,
}

pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        Decide {
            asks: vec![
                Ask::read(ROWS, ["list", "--live"].map(Arg::text).to_vec()),
                Ask::Published { fact: LIVENESS },
            ],
        }
    }
}

/// A row held `wait`, or held while a registered attempt owes a completed result under its claim.
fn waiting(r: &LcRow) -> bool {
    r.holds.iter().any(|h| h == "wait" || h == RESULT_OWED)
}

const RESULT_OWED: &str = "result-owed";

/// The WORKING rows not held `wait` whose lease expired more than `grace` ago, or expired at all
/// with no live holder, or whose holder's session is provably gone, each with the seconds since the
/// lease ended and whether the holder is alive. A holder `alive` cannot tell counts as dead.
pub fn stale_leases<'a>(
    rows: &'a [LcRow],
    now: i64,
    grace: i64,
    alive: &dyn Fn(&str) -> Option<bool>,
    gone: &dyn Fn(&str) -> bool,
) -> Vec<(&'a LcRow, i64, bool)> {
    rows.iter()
        .filter(|r| r.state == "WORKING" && !waiting(r))
        .filter_map(|r| {
            let lives = alive(&r.bead_id).unwrap_or(false);
            let past = now - r.lease_until.unwrap_or(now);
            let session_gone = r.holder.as_deref().is_some_and(gone);
            (session_gone
                || (r.lease_until.is_some() && (past > grace || (past > 0 && !lives))))
            .then_some((r, past, lives))
        })
        .collect()
}

/// The first moment after `now_ms` a lease or its grace ends on a row this decider watches.
pub fn next_due(rows: &[LcRow], now_ms: u64, grace_secs: u64) -> Option<u64> {
    rows.iter()
        .filter(|r| r.state == "WORKING" && !waiting(r))
        .filter_map(|r| r.lease_until)
        .flat_map(|lease| {
            let lease = lease.max(0) as u64 * 1000;
            [lease + 1000, lease + grace_secs * 1000 + 1000]
        })
        .filter(|t| *t > now_ms)
        .min()
}

fn reclaim(row: &LcRow, ago: i64, now_s: i64) -> Vec<Effect> {
    let id = row.bead_id.as_str();
    let version = row.version.to_string();
    let text = if ago > 0 {
        format!("Reclaimed by CHECK 2: in_progress with a lease that expired {}m ago and was never released.", ago / 60)
    } else {
        "Reclaimed by CHECK 2: the holder's session is gone and never released the claim.".to_string()
    };
    vec![
        Effect::Request(Request::store_call(
            &format!("{id}:{}:HolderDead", row.version),
            &[
                "event", "bead", id, "--expect", &row.state, "--version", &version, "--actor",
                "sentinel", "--kind", HOLDER_DEAD,
            ],
            STORE_MS,
        )),
        Effect::Request(Request::store_call(
            &format!("{id}:reclaimed:stale-lease:{now_s}"),
            &[
                "fact", "add", id, "--kind", "reclaimed", "--actor", "harness", "--cause",
                "stale-lease",
            ],
            STORE_MS,
        )),
        Effect::Request(Request::store_call_with_body(
            &format!("{id}:{}", text.len()),
            &["work", id, "note", "-", "--writer", "dead-holder-reclaim"],
            &text,
            STORE_MS,
        )),
    ]
}

impl Decider for Decide {
    type State = ();
    type Config = Config;
    const UNITS: &'static [&'static str] = &["*"];

    fn min_gap_ms(_: &Config) -> u64 {
        EVERY_MS
    }

    fn period_ms(_: &Config) -> u64 {
        EVERY_MS
    }

    fn configure(values: &Values) -> Result<Config, String> {
        Ok(Config {
            grace_secs: reclaim_grace_secs(values.get("SPIRA_RECLAIM_GRACE_SECS")?),
            off: reaper_off(values.get("SPIRA_SKIP_RECLAIM")?),
        })
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, (), Config>) -> Decision<()> {
        let config = input.config;
        let sample = input.now_ms + EVERY_MS;
        let mut next = None;
        let mut effects = vec![];
        if let (Event::Woke, Ok(facts), false) = (input.event, input.facts, config.off) {
            let read = (|| {
                Ok::<_, String>((
                    parse_rows(facts.read(ROWS)?)?,
                    facts.published::<Liveness>(LIVENESS)?,
                ))
            })();
            if let Ok((rows, live)) = read {
                let now_s = (input.now_ms / 1000) as i64;
                let alive = |id: &str| live.holder_alive.get(id).copied();
                let gone = |s: &str| live.session_gone.get(s).copied().unwrap_or(false);
                for (row, ago, lives) in
                    stale_leases(&rows, now_s, config.grace_secs as i64, &alive, &gone)
                {
                    if lives {
                        effects.push(Effect::Request(Request {
                            name: STOP_HOLDER.into(),
                            key: row.bead_id.clone(),
                            input: serde_json::to_string(&Stop { id: &row.bead_id })
                                .unwrap_or_default(),
                            deadline_ms: STOP_MS,
                        }));
                    } else {
                        effects.extend(reclaim(row, ago, now_s));
                    }
                }
                let due = next_due(&rows, input.now_ms, config.grace_secs);
                let held = rows.iter().any(|r| r.state == "WORKING" && !waiting(r));
                next = held.then(|| due.map_or(sample, |d| d.min(sample))).or(due);
            } else {
                next = Some(sample);
            }
        }
        Decision {
            effects,
            carry: (),
            next_wake_ms: next,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use decider::Facts;

    const NOW_MS: u64 = 100_000_000;
    const NOW_S: i64 = 100_000;

    fn config() -> Config {
        Config {
            grace_secs: 10_800,
            off: false,
        }
    }

    fn working(id: &str, lease: i64, holds: &str) -> String {
        format!(
            r#"{{"bead_id":"{id}","state":"WORKING","version":"7","holder":"dwarf-a@1.2","lease_until":"{lease}","holds":{holds}}}"#
        )
    }

    fn facts(rows: &[String], live: &Liveness) -> Facts {
        Facts {
            reads: [(ROWS.to_string(), format!("[{}]", rows.join(",")))].into(),
            published: [(LIVENESS.to_string(), serde_json::to_string(live).unwrap())].into(),
            ..Facts::default()
        }
    }

    fn turn_with(config: &Config, facts: Result<&Facts, &str>) -> Decision<()> {
        Decide::default().decide(&Input {
            event: &Event::Woke,
            now_ms: NOW_MS,
            facts,
            delivered: &[],
            carried: &(),
            config,
        })
    }

    fn lives(alive: bool, gone: bool) -> Liveness {
        Liveness {
            holder_alive: [("sp-a".to_string(), alive)].into(),
            session_gone: [("dwarf-a@1.2".to_string(), gone)].into(),
            ..Liveness::default()
        }
    }

    fn requests(d: &Decision<()>) -> Vec<&Request> {
        d.effects
            .iter()
            .filter_map(|e| match e {
                Effect::Request(r) => Some(r),
                _ => None,
            })
            .collect()
    }

    #[test_id(t1vjwui)]
    #[test]
    fn a_row_whose_lease_lapsed_with_a_dead_holder_is_reclaimed_by_one_versioned_event_a_fact_and_a_note() {
        let f = facts(&[working("sp-a", NOW_S - 600, "[]")], &lives(false, false));
        let d = turn_with(&config(), Ok(&f));
        let got = requests(&d);
        assert_eq!(got.len(), 3, "{:?}", d.effects);
        let argvs: Vec<Vec<String>> = got.iter().map(|r| decider::store_argv(&r.input).unwrap()).collect();
        assert_eq!(
            argvs[0],
            ["event", "bead", "sp-a", "--expect", "WORKING", "--version", "7", "--actor", "sentinel", "--kind", "\"HolderDead\""]
        );
        assert_eq!(
            argvs[1],
            ["fact", "add", "sp-a", "--kind", "reclaimed", "--actor", "harness", "--cause", "stale-lease"]
        );
        assert_eq!(argvs[2], ["work", "sp-a", "note", "-", "--writer", "dead-holder-reclaim"]);
        assert_eq!(
            decider::store_body(&got[2].input).unwrap(),
            "Reclaimed by CHECK 2: in_progress with a lease that expired 10m ago and was never released."
        );
        assert_eq!(got[0].key, "sp-a:7:HolderDead");
    }

    #[test_id(t4wnwwu)]
    #[test]
    fn a_stale_row_whose_holder_is_alive_is_asked_to_stop_and_not_reclaimed_in_that_turn() {
        let f = facts(&[working("sp-a", NOW_S - 20_000, "[]")], &lives(true, false));
        let d = turn_with(&config(), Ok(&f));
        let got = requests(&d);
        assert_eq!(got.len(), 1, "{:?}", d.effects);
        assert_eq!((got[0].name.as_str(), got[0].key.as_str()), (STOP_HOLDER, "sp-a"));
        assert_eq!(got[0].input, r#"{"id":"sp-a"}"#);
    }

    #[test_id(ttw1i4j)]
    #[test]
    fn a_holder_whose_session_is_gone_is_reclaimed_with_the_session_note_before_its_lease_ends() {
        let f = facts(&[working("sp-a", NOW_S + 5_000, "[]")], &lives(false, true));
        let d = turn_with(&config(), Ok(&f));
        let got = requests(&d);
        assert_eq!(got.len(), 3, "{:?}", d.effects);
        assert!(decider::store_body(&got[2].input).unwrap().contains("session is gone"));
    }

    #[test_id(tmq4ez8)]
    #[test]
    fn a_holder_the_source_could_not_tell_is_reclaimed_once_its_lease_has_lapsed() {
        let rows = [working("sp-a", NOW_S - 600, "[]")];
        let untold = Liveness::default();
        let d = turn_with(&config(), Ok(&facts(&rows, &untold)));
        assert_eq!(requests(&d).len(), 3, "{:?}", d.effects);
    }

    #[test_id(tojael1)]
    #[test]
    fn a_lease_still_in_force_a_wait_hold_and_the_reaper_turned_off_each_reclaim_nothing() {
        let live = lives(false, false);
        for rows in [
            vec![working("sp-a", NOW_S + 600, "[]")],
            vec![working("sp-a", NOW_S - 20_000, r#"["wait"]"#)],
        ] {
            let d = turn_with(&config(), Ok(&facts(&rows, &live)));
            assert!(d.effects.is_empty(), "{rows:?}: {:?}", d.effects);
        }
        let off = Config { off: true, ..config() };
        let stale = facts(&[working("sp-a", NOW_S - 20_000, "[]")], &live);
        assert!(turn_with(&off, Ok(&stale)).effects.is_empty());
    }

    #[test_id(t03k8d8)]
    #[test]
    fn a_row_held_while_a_result_is_owed_is_not_reclaimed_past_its_lease_or_with_its_holder_gone() {
        let gone = lives(false, true);
        for lease in [NOW_S - 20_000, NOW_S + 600] {
            let rows = [working("sp-a", lease, r#"["result-owed"]"#)];
            let d = turn_with(&config(), Ok(&facts(&rows, &gone)));
            assert!(d.effects.is_empty(), "{lease}: {:?}", d.effects);
        }
        let plain = [working("sp-a", NOW_S - 20_000, "[]")];
        assert_eq!(requests(&turn_with(&config(), Ok(&facts(&plain, &gone)))).len(), 3);
    }

    #[test_id(t8btydq)]
    #[test]
    fn a_source_that_is_down_or_has_published_nothing_reclaims_nothing_and_the_next_look_is_one_cadence_on() {
        let stale = working("sp-a", NOW_S - 20_000, "[]");
        let down = turn_with(&config(), Err("source-disk: exited"));
        assert!(down.effects.is_empty());
        assert_eq!(down.next_wake_ms, None);
        let unpublished = Facts {
            reads: [(ROWS.to_string(), format!("[{stale}]"))].into(),
            ..Facts::default()
        };
        assert!(turn_with(&config(), Ok(&unpublished)).effects.is_empty());
    }

    #[test_id(tcjz033)]
    #[test]
    fn the_next_wake_is_one_second_past_a_lease_and_past_its_grace_and_never_beyond_a_cadence() {
        let rows = parse_rows(&format!("[{}]", working("sp-a", NOW_S + 30, "[]"))).unwrap();
        assert_eq!(next_due(&rows, NOW_MS, 10_800), Some(NOW_MS + 31_000));
        let past = parse_rows(&format!("[{}]", working("sp-a", NOW_S - 10, "[]"))).unwrap();
        assert_eq!(next_due(&past, NOW_MS, 100), Some(NOW_MS + 91_000));
        assert_eq!(next_due(&past, NOW_MS, 10_800), Some(NOW_MS + 10_801_000 - 10_000));
        let f = facts(&[working("sp-a", NOW_S + 30, "[]")], &lives(true, false));
        assert_eq!(turn_with(&config(), Ok(&f)).next_wake_ms, Some(NOW_MS + 31_000));
    }
}
