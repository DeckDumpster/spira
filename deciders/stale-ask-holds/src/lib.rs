//! STALE ASK HOLDS: a row held `ask` whose reason has passed is withdrawn by one versioned
//! `AskWithdrawn` event, and the ask label comes off its bead.

use std::collections::BTreeSet;

use decider::{Arg, Ask, Decider, Decision, Effect, Event, Input, Request, Values};

use crate::sentinel_pure::{is_closed, parse_beads, View};
use crate::sentinel_rows::{parse_rows, LcRow};
use crate::sentinel_wire::{reclaim_grace_secs, Liveness, EVERY_MS, LIVENESS, STORE_MS};

pub const NAME: &str = "stale-ask-holds";
const ROWS: &str = "rows";
const BEADS: &str = "beads";
const WORK_BEAD_LABEL: &str = "work-bead:";
const RAPID_RECUR: &str = "rapid-recur:";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub ask_label: String,
    pub grace_secs: u64,
}

/// The machine condition an ask hold's reason states, in its producer's wording.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Condition {
    Unmapped(String),
    RapidRecur,
}

pub fn condition(reason: &str) -> Option<Condition> {
    if reason.starts_with(RAPID_RECUR) {
        return Some(Condition::RapidRecur);
    }
    let (name, rest) = reason.strip_prefix("repo:")?.split_once(" has no ")?;
    (!name.is_empty() && !name.contains(char::is_whitespace) && rest.ends_with(" entry"))
        .then(|| Condition::Unmapped(name.to_string()))
}

fn held(r: &LcRow) -> bool {
    r.holds.iter().any(|h| h == "ask")
}

/// The repository names the unmapped-repo holds among `rows` wait on: what the source resolves.
pub fn unmapped_repos(rows: &[LcRow]) -> BTreeSet<String> {
    rows.iter()
        .filter(|r| held(r))
        .filter_map(|r| match r.reason.as_deref().and_then(condition) {
            Some(Condition::Unmapped(n)) => Some(n),
            _ => None,
        })
        .collect()
}

fn ask_open(v: &View, id: &str, ask_label: &str) -> bool {
    let Some(b) = v.get(id) else { return true };
    let tag = format!("{WORK_BEAD_LABEL}{id}");
    let open = |status: &str| !is_closed(status);
    b.has(ask_label)
        || v.beads.iter().any(|a| open(&a.status) && a.has(&tag))
        || b.depends
            .iter()
            .any(|t| v.get(t).is_some_and(|a| open(&a.status) && a.has(ask_label)))
}

/// `(row, why)` for every ask hold to withdraw at `now` seconds.
pub fn stale<'a>(
    v: &View<'a>,
    ask_label: &str,
    now: i64,
    grace: i64,
    resolves: &dyn Fn(&str) -> bool,
) -> Vec<(&'a LcRow, String)> {
    let mut out = vec![];
    for r in v.rows.iter().filter(|r| held(r)) {
        let aged = r.updated_at.is_some_and(|t| now - t >= grace);
        let why = match r.reason.as_deref().and_then(condition) {
            Some(Condition::Unmapped(name)) if resolves(&name) => {
                Some(format!("repo:{name} now resolves in the map"))
            }
            Some(Condition::RapidRecur) if aged => {
                Some(format!("rapid-recur hold is {grace}s old — retried"))
            }
            _ if aged && !ask_open(v, &r.bead_id, ask_label) => {
                Some("no open ask remains".to_string())
            }
            _ => None,
        };
        out.extend(why.map(|w| (r, w)));
    }
    out
}

/// The first moment after `now_ms` an ask hold goes stale by age.
pub fn next_due(rows: &[LcRow], now_ms: u64, grace_secs: u64) -> Option<u64> {
    rows.iter()
        .filter(|r| held(r))
        .filter_map(|r| r.updated_at)
        .map(|t| t.max(0) as u64 * 1000 + grace_secs * 1000)
        .filter(|t| *t > now_ms)
        .min()
}

pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        let text = |words: &[&str]| words.iter().map(|w| Arg::text(w)).collect::<Vec<_>>();
        Decide {
            asks: vec![
                Ask::read(ROWS, text(&["list", "--live"])),
                Ask::read(
                    BEADS,
                    text(&["content", "list", "--limit", "0", "--brief", "--json"]),
                ),
                Ask::Published { fact: LIVENESS },
            ],
        }
    }
}

impl Decider for Decide {
    type State = ();
    type Config = Config;

    fn min_gap_ms(_: &Config) -> u64 {
        EVERY_MS
    }

    fn configure(values: &Values) -> Result<Config, String> {
        Ok(Config {
            ask_label: values.get("SPIRA_ASK_LABEL")?.to_string(),
            grace_secs: reclaim_grace_secs(values.get("SPIRA_RECLAIM_GRACE_SECS")?),
        })
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, (), Config>) -> Decision<()> {
        let config = input.config;
        let mut next = input.now_ms + EVERY_MS;
        let mut effects = vec![];
        if let (Event::Woke, Ok(facts)) = (input.event, input.facts) {
            let read = (|| {
                Ok::<_, String>((
                    parse_rows(facts.read(ROWS)?)?,
                    parse_beads(facts.read(BEADS)?)?,
                    facts.published::<Liveness>(LIVENESS)?,
                ))
            })();
            if let Ok((rows, beads, live)) = read {
                let view = View::new(&beads, &rows);
                let resolves = |n: &str| live.repo_resolves.get(n).copied().unwrap_or(false);
                let now_s = (input.now_ms / 1000) as i64;
                for (row, _why) in stale(&view, &config.ask_label, now_s, config.grace_secs as i64, &resolves) {
                    let id = row.bead_id.as_str();
                    let version = row.version.to_string();
                    effects.push(Effect::Request(Request::store_call(
                        &format!("{id}:{}:AskWithdrawn", row.version),
                        &[
                            "event", "bead", id, "--expect", &row.state, "--version", &version,
                            "--actor", "sentinel", "--kind", "\"AskWithdrawn\"",
                        ],
                        STORE_MS,
                    )));
                    if view.get(id).is_some_and(|b| b.has(&config.ask_label)) {
                        effects.push(Effect::Request(Request::store_call(
                            &format!("{id}:{}:remove", config.ask_label),
                            &["content", "label", "remove", id, &config.ask_label],
                            STORE_MS,
                        )));
                    }
                }
                next = next_due(&rows, input.now_ms, config.grace_secs).map_or(next, |d| d.min(next));
            }
        }
        Decision {
            effects,
            carry: (),
            next_wake_ms: Some(next),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use decider::Facts;

    const NOW_S: i64 = 100_000;
    const NOW_MS: u64 = NOW_S as u64 * 1000;
    const GRACE: u64 = 10_800;

    fn config() -> Config {
        Config {
            ask_label: "ask".into(),
            grace_secs: GRACE,
        }
    }

    fn held_row(reason: &str, age_s: i64) -> String {
        format!(
            r#"{{"bead_id":"sp-a","state":"READY","version":"3","holds":["ask"],"reason":"{reason}","updated_at":"{}"}}"#,
            NOW_S - age_s
        )
    }

    fn bead(labels: &str) -> String {
        format!(r#"{{"id":"sp-a","title":"t","status":"open","labels":[{labels}]}}"#)
    }

    fn turn(rows: &str, beads: &str, resolves: &[(&str, bool)], down: bool) -> Decision<()> {
        let live = Liveness {
            repo_resolves: resolves.iter().map(|(n, b)| (n.to_string(), *b)).collect(),
            ..Liveness::default()
        };
        let facts = Facts {
            reads: [
                (ROWS.to_string(), format!("[{rows}]")),
                (BEADS.to_string(), format!("[{beads}]")),
            ]
            .into(),
            published: [(LIVENESS.to_string(), serde_json::to_string(&live).unwrap())].into(),
            ..Facts::default()
        };
        Decide::default().decide(&Input {
            event: &Event::Woke,
            now_ms: NOW_MS,
            facts: if down { Err("source-disk: exited") } else { Ok(&facts) },
            delivered: &[],
            carried: &(),
            config: &config(),
        })
    }

    fn argvs(d: &Decision<()>) -> Vec<Vec<String>> {
        d.effects
            .iter()
            .filter_map(|e| match e {
                Effect::Request(r) => decider::store_argv(&r.input),
                _ => None,
            })
            .collect()
    }

    const UNMAPPED: &str = "repo:docs has no mapping entry";

    #[test_id(ti7fx28)]
    #[test]
    fn an_unmapped_repo_hold_is_withdrawn_once_its_repository_resolves_and_the_ask_label_comes_off() {
        let d = turn(&held_row(UNMAPPED, 5), &bead(r#""ask""#), &[("docs", true)], false);
        let got = argvs(&d);
        assert_eq!(got.len(), 2, "{:?}", d.effects);
        assert_eq!(
            got[0],
            ["event", "bead", "sp-a", "--expect", "READY", "--version", "3", "--actor", "sentinel", "--kind", "\"AskWithdrawn\""]
        );
        assert_eq!(got[1], ["content", "label", "remove", "sp-a", "ask"]);
    }

    #[test_id(tjhk8qx)]
    #[test]
    fn an_unmapped_repo_hold_stays_while_the_repository_does_not_resolve_or_was_not_told() {
        for resolves in [&[("docs", false)][..], &[][..]] {
            let d = turn(&held_row(UNMAPPED, 5), &bead(r#""ask""#), resolves, false);
            assert!(d.effects.is_empty(), "{resolves:?}: {:?}", d.effects);
        }
    }

    #[test_id(tni4jii)]
    #[test]
    fn an_aged_hold_with_no_open_ask_is_withdrawn_and_one_with_an_open_ask_or_not_yet_aged_is_not() {
        let aged = held_row("held for an answer", GRACE as i64 + 1);
        assert_eq!(argvs(&turn(&aged, &bead(""), &[], false)).len(), 1);
        assert!(turn(&aged, &bead(r#""ask""#), &[], false).effects.is_empty());
        let fresh = held_row("held for an answer", 60);
        assert!(turn(&fresh, &bead(""), &[], false).effects.is_empty());
        let asked_about = format!("{},{}", bead(""), r#"{"id":"sp-q","status":"open","labels":["work-bead:sp-a"]}"#);
        assert!(turn(&aged, &asked_about, &[], false).effects.is_empty());
        let closed_ask = format!("{},{}", bead(""), r#"{"id":"sp-q","status":"closed","labels":["work-bead:sp-a"]}"#);
        assert_eq!(argvs(&turn(&aged, &closed_ask, &[], false)).len(), 1);
    }

    #[test_id(tsrwv8p)]
    #[test]
    fn a_rapid_recurrence_hold_is_withdrawn_when_aged_and_the_label_is_removed_only_when_the_bead_has_it() {
        let aged = held_row("rapid-recur: three in ten minutes", GRACE as i64);
        let d = turn(&aged, &bead(r#""ask""#), &[], false);
        assert_eq!(argvs(&d).len(), 2);
        let d = turn(&aged, &bead(""), &[], false);
        assert_eq!(argvs(&d).len(), 1);
    }

    #[test_id(tm8p4lo)]
    #[test]
    fn a_source_or_a_store_read_that_is_down_withdraws_nothing_and_the_next_look_is_a_cadence_on() {
        let down = turn(&held_row(UNMAPPED, 5), &bead(""), &[("docs", true)], true);
        assert!(down.effects.is_empty());
        assert_eq!(down.next_wake_ms, Some(NOW_MS + EVERY_MS));
    }

    #[test_id(tjwkogd)]
    #[test]
    fn the_next_wake_is_the_age_at_which_a_fresh_hold_goes_stale_and_unmapped_repos_name_the_repositories_to_resolve() {
        let rows = parse_rows(&format!("[{}]", held_row(UNMAPPED, 100))).unwrap();
        assert_eq!(next_due(&rows, NOW_MS, GRACE), Some(NOW_MS + (GRACE - 100) * 1000));
        assert_eq!(unmapped_repos(&rows).into_iter().collect::<Vec<_>>(), ["docs"]);
        let plain = parse_rows(&format!("[{}]", held_row("held for an answer", 100))).unwrap();
        assert!(unmapped_repos(&plain).is_empty());
    }
}
