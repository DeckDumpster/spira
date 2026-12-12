//! CZAR OUTCOME CHECK: czar-trigger beads that nobody handed on, and beads the czar closed whose
//! condition came back. The store's rows decide; the label, the window and the ids the reads need
//! are carried, so a read is declared with them as they stood when the turn was called.

use std::collections::{BTreeMap, BTreeSet};

use crate::sentinel_wire::{
    heard, iso_utc, parse_iso_utc, read, Alarm, Heard, HeldSeen, ALARMS_HELD, EVERY_MS,
};
use decider::{Arg, Ask, Decider, Decision, Effect, Facts, Input, Values};
use serde::{Deserialize, Serialize};

pub const NAME: &str = "czar-outcome-check";
const OUTCOME_MINS: &str = "SPIRA_CZAR_OUTCOME_MINS";
const UNCLAIMED_MINS: &str = "SPIRA_CZAR_UNCLAIMED_MINS";
const LABEL: &str = "SPIRA_CZAR_LABEL";
const LOOKBACK_HOURS: &str = "SPIRA_CZAR_OUTCOME_LOOKBACK_HOURS";
const OPEN: &str = "open";
const CLOSED: &str = "closed";
const STATES: [&str; STATE_CALLS] = ["states.0", "states.1", "states.2", "states.3", "states.4"];
/// The state reads declared: the lifecycle list takes `IDS_PER_CALL` ids a call.
const STATE_CALLS: usize = 5;
/// Stands for a label no bead carries, and a window that holds no closed bead, until the carry holds the real ones.
const NO_LABEL: &str = "-";
const NO_WINDOW: &str = "9999-12-31T00:00:00Z";
const NO_IDS: &str = "none";
const IDS_PER_CALL: usize = 100;
/// The wake that follows a turn that only set what the next reads need.
const SETTLE_MS: u64 = 1_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub outcome_mins: i64,
    pub unclaimed_mins: i64,
    pub label: String,
    pub lookback_hours: i64,
}

/// What the reads of the next turn are called with.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub label: String,
    pub closed_after: String,
    pub ids: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        let text = |words: &[&str]| words.iter().map(|w| Arg::text(w)).collect::<Vec<_>>();
        let with = |head: &[&str], label: Arg, tail: &[&str]| {
            let mut argv = text(head);
            argv.push(label);
            argv.extend(text(tail));
            argv
        };
        let label = || Arg::carried("/label", NO_LABEL); // not a path: a JSON pointer into the carry
        let mut closed = with(
            &["content", "list", "--label"],
            label(),
            &["--all", "--limit", "0", "--closed-after"],
        );
        closed.push(Arg::carried("/closed_after", NO_WINDOW)); // not a path: a JSON pointer into the carry
        closed.extend(text(&["--json", "--brief"]));
        let mut asks = vec![
            Ask::read(
                OPEN,
                with(
                    &["content", "list", "--label"],
                    label(),
                    &["--limit", "0", "--json", "--brief"],
                ),
            ),
            Ask::read(CLOSED, closed),
        ];
        for (i, name) in STATES.iter().enumerate() {
            let mut argv = text(&["list", "--ids"]);
            argv.push(Arg::carried(&format!("/ids/{i}"), NO_IDS)); // not a path: a JSON pointer into the carry
            asks.push(Ask::read(name, argv));
        }
        Decide { asks }
    }
}

#[derive(Debug, Clone, Deserialize)]
struct TriggerBead {
    id: String,
    #[serde(skip)]
    state: String,
    #[serde(default)]
    external_ref: String,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    closed_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Outcome {
    Unclaimed { id: String, external_ref: String },
    NotCleared { id: String, external_ref: String },
}

/// The builder has handed the bead on (or it is over): everything but READY, WORKING and REWORK.
fn past_builder(state: &str) -> bool {
    !state.is_empty() && !matches!(state, "READY" | "WORKING" | "REWORK")
}

type Timestamped<'a> = (&'a TriggerBead, Option<i64>, Option<i64>);

/// The beads of each `incident:queue-` class, oldest first.
fn by_class(beads: &[TriggerBead]) -> BTreeMap<String, Vec<Timestamped<'_>>> {
    let mut by_ref: BTreeMap<String, Vec<Timestamped>> = BTreeMap::new();
    for b in beads
        .iter()
        .filter(|b| b.external_ref.starts_with("incident:queue-"))
    {
        by_ref.entry(b.external_ref.clone()).or_default().push((
            b,
            parse_iso_utc(&b.created_at),
            parse_iso_utc(&b.closed_at),
        ));
    }
    for group in by_ref.values_mut() {
        group.sort_by_key(|(_, ct, _)| ct.unwrap_or(0));
    }
    by_ref
}

/// The first bead of a class the czar closed `out_secs` ago or more with a newer bead filed since.
fn not_cleared(now_s: i64, out_secs: i64, group: &[Timestamped<'_>]) -> Option<String> {
    (0..group.len()).find_map(|i| {
        let (bead, _, closed) = &group[i];
        let closed = (*closed).filter(|c| past_builder(&bead.state) && now_s - c >= out_secs)?;
        group[i + 1..]
            .iter()
            .any(|(_, ct, _)| ct.is_some_and(|c| c > closed))
            .then(|| bead.id.clone())
    })
}

/// The classes with a bead the czar has not handed on, or whose closed bead came back, at `now_s`.
fn classify(
    now_s: i64,
    outcome_mins: i64,
    unclaimed_mins: i64,
    beads: &[TriggerBead],
) -> Vec<Outcome> {
    let mut findings = Vec::new();
    for (external_ref, group) in by_class(beads) {
        let (newest, newest_ct, _) = group.last().expect("a group has a bead");
        if !newest.state.is_empty() && !past_builder(&newest.state) {
            if newest_ct.is_some_and(|ct| now_s - ct >= unclaimed_mins * 60) {
                findings.push(Outcome::Unclaimed {
                    id: newest.id.clone(),
                    external_ref,
                });
            }
        } else if let Some(id) = not_cleared(now_s, outcome_mins * 60, &group) {
            findings.push(Outcome::NotCleared { id, external_ref });
        }
    }
    findings
}

/// The rows of a `content list` answer, any warning lines before them skipped.
fn rows_of(printed: &str) -> Result<Vec<TriggerBead>, String> {
    let start = printed
        .lines()
        .position(|l| l.starts_with('[') || l.starts_with('{'))
        .ok_or_else(|| format!("no rows in the answer: {}", printed.trim()))?;
    let body = printed.lines().skip(start).collect::<Vec<_>>().join("\n");
    serde_json::from_str(&body).map_err(|e| format!("unreadable rows ({e})"))
}

/// The open beads and those closed in the window, merged by id, each with the state the store gave it.
fn beads_of(facts: &Facts) -> Result<Vec<TriggerBead>, String> {
    let mut merged: Vec<TriggerBead> = vec![];
    for fact in [OPEN, CLOSED] {
        for bead in rows_of(facts.read(fact)?)? {
            if !merged.iter().any(|m| m.id == bead.id) {
                merged.push(bead);
            }
        }
    }
    let mut listed: Vec<serde_json::Value> = vec![];
    for name in STATES {
        listed.extend(
            serde_json::from_str::<Vec<serde_json::Value>>(facts.read(name)?)
                .map_err(|e| format!("cannot read lifecycle state ({e})"))?,
        );
    }
    let states: BTreeMap<&str, &str> = listed
        .iter()
        .filter_map(|r| Some((r["bead_id"].as_str()?, r["state"].as_str()?)))
        .collect();
    for b in &mut merged {
        b.state = states
            .get(b.id.as_str())
            .copied()
            .unwrap_or_default()
            .to_string();
    }
    Ok(merged)
}

/// The ids whose states the next turn reads, newest first, in the calls the state reads declare.
fn ids_of(beads: &[TriggerBead]) -> Vec<String> {
    let mut newest: Vec<&TriggerBead> = beads.iter().collect();
    newest.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| a.id.cmp(&b.id))
    });
    let ids: BTreeSet<&str> = newest
        .iter()
        .take(IDS_PER_CALL * STATE_CALLS)
        .map(|b| b.id.as_str())
        .collect();
    ids.into_iter()
        .collect::<Vec<_>>()
        .chunks(IDS_PER_CALL)
        .map(|c| c.join(","))
        .collect()
}

/// The start of the window of closed beads, an hour's boundary as a store view holds its answer.
fn window_of(cfg: &Config, now_s: i64) -> String {
    let from = now_s - cfg.lookback_hours * 3600;
    iso_utc(from - from.rem_euclid(3_600))
}

/// When the next bead passes the age at which it is a finding.
fn next_overdue_ms(cfg: &Config, beads: &[TriggerBead], now_s: i64) -> Option<u64> {
    beads
        .iter()
        .flat_map(|b| {
            [
                parse_iso_utc(&b.created_at).map(|t| t + cfg.unclaimed_mins * 60),
                parse_iso_utc(&b.closed_at).map(|t| t + cfg.outcome_mins * 60),
            ]
        })
        .flatten()
        .filter(|at| *at > now_s)
        .min()
        .and_then(|at| u64::try_from(at.saturating_mul(1000)).ok())
}

fn findings(cfg: &Config, beads: &[TriggerBead], now_s: i64) -> (Vec<Alarm>, Vec<String>) {
    let mut alarms = vec![];
    let mut standing = vec![];
    for finding in classify(now_s, cfg.outcome_mins, cfg.unclaimed_mins, beads) {
        let (title, body, reference, cause) = match finding {
            Outcome::Unclaimed { id, external_ref } => (
                format!("CZAR: trigger bead {id} unclaimed ({external_ref})"),
                format!(
                    "Czar-trigger bead {id} (class: {external_ref}) has been open for more than {} minutes without being claimed or closed.\n\nThe czar's calling budget is 5 minutes. If the czar is not running, check: SPIRA_RUNES, the czar rune's RUNE_REACTIVE, and the spira-dwarf-czar unit.\n\nBead: {id}\nClass: {external_ref}\n",
                    cfg.unclaimed_mins
                ),
                format!("incident:czar-unclaimed-{id}"),
                "czar-unclaimed",
            ),
            Outcome::NotCleared { id, external_ref } => (
                format!("CZAR: outcome not cleared — condition returned after {id} closed ({external_ref})"),
                format!(
                    "Czar closed trigger bead {id} (class: {external_ref}) but the condition returned: a newer bead with the same class was filed after the closure, and the outcome window ({}m) has elapsed.\n\nThe czar's action did not hold. Investigate: was the batch actually fixed, or did the same fault recur?\n\nBead: {id}\nClass: {external_ref}\n",
                    cfg.outcome_mins
                ),
                format!("incident:czar-not-cleared-{id}"),
                "czar-not-cleared",
            ),
        };
        alarms.push(Alarm::raise(&title, &body, 1, &reference, cause));
        standing.push(reference);
    }
    (alarms, standing)
}

/// What the reads of this turn were declared with, against what they must be for the turn to decide.
enum Settled {
    /// The carry to set first; the turn decides on the wake after.
    Set(Carry),
    Ready(Vec<TriggerBead>),
    /// The store could not give the rows.
    Unknown,
}

fn settled(cfg: &Config, carried: &Carry, facts: Result<&Facts, &str>, now_s: i64) -> Settled {
    let closed_after = window_of(cfg, now_s);
    if carried.label != cfg.label || carried.closed_after != closed_after {
        return Settled::Set(Carry {
            label: cfg.label.clone(),
            closed_after,
            ids: carried.ids.clone(),
        });
    }
    let Some(beads) = facts.ok().and_then(|f| beads_of(f).ok()) else {
        return Settled::Unknown;
    };
    let ids = ids_of(&beads);
    if ids == carried.ids {
        Settled::Ready(beads)
    } else {
        Settled::Set(Carry {
            ids,
            ..carried.clone()
        })
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    fn min_gap_ms(_: &Config) -> u64 {
        EVERY_MS
    }

    fn configure(values: &Values) -> Result<Config, String> {
        let number = |key: &str| {
            let raw = values.get(key)?;
            raw.trim()
                .parse::<i64>()
                .map_err(|e| format!("{key} must be a number, got {raw:?}: {e}"))
        };
        Ok(Config {
            outcome_mins: number(OUTCOME_MINS)?,
            unclaimed_mins: number(UNCLAIMED_MINS)?,
            label: values.get(LABEL)?.to_string(),
            lookback_hours: number(LOOKBACK_HOURS)?,
        })
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let now_s = (input.now_ms / 1000) as i64;
        let mut decision = Decision {
            effects: vec![],
            carry: input.carried.clone(),
            next_wake_ms: None,
        };
        match heard(input.event, ALARMS_HELD) {
            Heard::Wake => {
                match settled(input.config, input.carried, input.facts, now_s) {
                    Settled::Set(carry) => {
                        decision.carry = carry;
                        decision.next_wake_ms = Some(input.now_ms + SETTLE_MS);
                    }
                    Settled::Ready(_) => decision.effects = vec![read(ALARMS_HELD, &())],
                    Settled::Unknown => {}
                }
            }
            Heard::Read { body: Ok(body), .. } => {
                let held = serde_json::from_str::<HeldSeen>(body);
                if let (Ok(held), Settled::Ready(beads)) = (
                    held,
                    settled(input.config, input.carried, input.facts, now_s),
                ) {
                    let (alarms, standing) = findings(input.config, &beads, now_s);
                    decision.next_wake_ms = next_overdue_ms(input.config, &beads, now_s);
                    let ended: Vec<String> = held
                        .noted
                        .into_iter()
                        .filter(|r| {
                            (r.starts_with("incident:czar-unclaimed-")
                                || r.starts_with("incident:czar-not-cleared-"))
                                && !standing.contains(r)
                        })
                        .collect();
                    decision.effects = alarms
                        .iter()
                        .map(|a| a.effect(input.now_ms))
                        .chain(
                            (!ended.is_empty())
                                .then(|| Alarm::Clear { references: ended }.effect(input.now_ms)),
                        )
                        .collect::<Vec<Effect>>();
                }
            }
            Heard::Read { body: Err(_), .. } | Heard::Other => {}
        }
        decision
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sentinel_wire::ALARM;
    use decider::{Asked, Event, Outcome as Ended};

    #[test_id(txz3b46)]
    #[test]
    fn an_empty_ids_carry_settles_every_state_read_to_no_ids() {
        let own = serde_json::to_string(&Carry {
            ids: vec![],
            ..settled_carry()
        })
        .unwrap();
        let settled =
            runtime::facts::settle(Decide::default().declares(), Some(&own), |_| None).unwrap();
        let states: Vec<_> = settled
            .fetch
            .iter()
            .filter_map(|ask| match ask {
                Ask::Read { fact, argv } if STATES.contains(&fact.as_str()) => {
                    Some(argv.last().cloned())
                }
                _ => None,
            })
            .collect();
        assert_eq!(states, vec![Some(Arg::text(NO_IDS)); STATE_CALLS]);
    }

    const NOW_S: i64 = 1_000_000;

    fn cfg() -> Config {
        Config {
            outcome_mins: 30,
            unclaimed_mins: 10,
            label: "czar-trigger".into(),
            lookback_hours: 24,
        }
    }

    fn settled_carry() -> Carry {
        Carry {
            label: "czar-trigger".into(),
            closed_after: window_of(&cfg(), NOW_S),
            ids: vec!["sp-a,sp-b".into()],
        }
    }

    /// The carry a turn over `facts` finds settled: the ids its beads name.
    fn ready(facts: &Facts) -> Carry {
        Carry {
            ids: ids_of(&beads_of(facts).unwrap()),
            ..settled_carry()
        }
    }

    fn bead(id: &str, class: &str, created_mins_ago: i64, closed_mins_ago: Option<i64>) -> String {
        let at = |m: i64| iso_utc(NOW_S - m * 60);
        format!(
            r#"{{"id":"{id}","external_ref":"{class}","created_at":"{}","closed_at":"{}"}}"#,
            at(created_mins_ago),
            closed_mins_ago.map_or(String::new(), at)
        )
    }

    fn state_rows(states: &[(&str, &str)]) -> String {
        let rows: Vec<String> = states
            .iter()
            .map(|(id, s)| format!(r#"{{"bead_id":"{id}","state":"{s}"}}"#))
            .collect();
        format!("[{}]", rows.join(","))
    }

    fn facts(open: &[String], closed: &[String], states: &[(&str, &str)]) -> Facts {
        let mut f = Facts::default();
        f.reads
            .insert(OPEN.into(), format!("warning: slow\n[{}]", open.join(",")));
        f.reads
            .insert(CLOSED.into(), format!("[{}]", closed.join(",")));
        for (i, name) in STATES.iter().enumerate() {
            let rows = if i == 0 {
                state_rows(states)
            } else {
                "[]".into()
            };
            f.reads.insert((*name).into(), rows);
        }
        f
    }

    fn held(noted: &[&str]) -> Event {
        Event::Answered {
            asked: Asked {
                name: ALARMS_HELD.into(),
                input: "null".into(),
            },
            outcome: Ended::Succeeded(
                serde_json::to_string(&HeldSeen {
                    noted: noted.iter().map(|s| s.to_string()).collect(),
                })
                .unwrap(),
            ),
        }
    }

    fn turn(carried: &Carry, facts: &Facts, event: &Event) -> Decision<Carry> {
        Decide::default().decide(&Input {
            event,
            now_ms: NOW_S as u64 * 1000,
            facts: Ok(facts),
            delivered: &[],
            carried,
            config: &cfg(),
        })
    }

    fn turn_ready(facts: &Facts, event: &Event) -> Decision<Carry> {
        turn(&ready(facts), facts, event)
    }

    fn alarms(d: &Decision<Carry>) -> Vec<serde_json::Value> {
        d.effects
            .iter()
            .filter_map(|e| match e {
                Effect::Request(r) if r.name == ALARM => serde_json::from_str(&r.input).ok(),
                _ => None,
            })
            .collect()
    }

    fn references(d: &Decision<Carry>) -> Vec<String> {
        alarms(d)
            .iter()
            .filter_map(|a| a["raise"]["reference"].as_str().map(String::from))
            .collect()
    }

    const CLASS: &str = "incident:queue-throttle-stall";

    #[test_id(trwdngg)]
    #[test]
    fn a_trigger_bead_open_at_the_unclaimed_window_files_one_incident_and_one_just_under_it_none() {
        let states = [("sp-a", "READY")];
        let at = turn_ready(
            &facts(&[bead("sp-a", CLASS, 10, None)], &[], &states),
            &held(&[]),
        );
        assert_eq!(references(&at), ["incident:czar-unclaimed-sp-a"]);
        let under = turn_ready(
            &facts(&[bead("sp-a", CLASS, 9, None)], &[], &states),
            &held(&[]),
        );
        assert!(under.effects.is_empty(), "{:?}", under.effects);
    }

    #[test_id(tpppo9h)]
    #[test]
    fn a_closed_bead_whose_class_came_back_after_the_outcome_window_files_not_cleared_and_not_before(
    ) {
        let states = [("sp-a", "SUBMITTED"), ("sp-b", "SUBMITTED")];
        let beads = |closed_ago| {
            facts(
                &[bead("sp-b", CLASS, 5, None)],
                &[bead("sp-a", CLASS, 100, Some(closed_ago))],
                &states,
            )
        };
        let at = turn_ready(&beads(30), &held(&[]));
        assert_eq!(references(&at), ["incident:czar-not-cleared-sp-a"]);
        let under = turn_ready(&beads(29), &held(&[]));
        assert!(under.effects.is_empty(), "{:?}", under.effects);
    }

    #[test_id(tou47z0)]
    #[test]
    fn a_closed_bead_whose_class_did_not_come_back_files_nothing() {
        let d = turn_ready(
            &facts(
                &[],
                &[bead("sp-a", CLASS, 100, Some(60))],
                &[("sp-a", "LANDED")],
            ),
            &held(&[]),
        );
        assert!(d.effects.is_empty(), "{:?}", d.effects);
    }

    #[test_id(t0psiih)]
    #[test]
    fn an_incident_whose_condition_ended_is_cleared_and_one_still_standing_is_not() {
        let states = [("sp-a", "READY")];
        let d = turn_ready(
            &facts(&[bead("sp-a", CLASS, 10, None)], &[], &states),
            &held(&[
                "incident:czar-unclaimed-sp-a",
                "incident:czar-unclaimed-sp-gone",
                "incident:czar-not-cleared-sp-old",
                "incident:other",
            ]),
        );
        let clears: Vec<_> = alarms(&d)
            .into_iter()
            .filter_map(|a| a.get("clear").cloned())
            .collect();
        assert_eq!(
            clears,
            [
                serde_json::json!({"references": ["incident:czar-unclaimed-sp-gone", "incident:czar-not-cleared-sp-old"]})
            ]
        );
    }

    #[test_id(tnqeaqg)]
    #[test]
    fn a_bead_with_no_lifecycle_row_is_not_judged() {
        let d = turn_ready(
            &facts(&[bead("sp-a", CLASS, 90, None)], &[], &[]),
            &held(&[]),
        );
        assert!(d.effects.is_empty(), "{:?}", d.effects);
    }

    #[test_id(tmotbqe)]
    #[test]
    fn the_first_wake_sets_the_label_and_the_window_and_the_next_decides_nothing_before_the_ids_are_read(
    ) {
        let first = turn(&Carry::default(), &facts(&[], &[], &[]), &Event::Woke);
        assert_eq!(
            first.carry,
            Carry {
                label: "czar-trigger".into(),
                closed_after: window_of(&cfg(), NOW_S),
                ids: vec![],
            }
        );
        assert!(first.effects.is_empty());
        assert_eq!(first.next_wake_ms, Some(NOW_S as u64 * 1000 + SETTLE_MS));
        let beads = [bead("sp-a", CLASS, 90, None), bead("sp-b", CLASS, 80, None)];
        let second = turn(&first.carry, &facts(&beads, &[], &[]), &Event::Woke);
        assert_eq!(second.carry.ids, ["sp-a,sp-b"]);
        assert!(second.effects.is_empty());
        let third = turn(&second.carry, &facts(&beads, &[], &[]), &Event::Woke);
        let [Effect::Probe(p)] = &third.effects[..] else {
            panic!("{:?}", third.effects)
        };
        assert_eq!(p.name, ALARMS_HELD);
        assert_eq!(third.next_wake_ms, None);
    }

    #[test_id(txdh0gk)]
    #[test]
    fn a_held_alarm_answer_before_the_carry_is_settled_decides_nothing() {
        let d = turn(
            &Carry::default(),
            &facts(&[bead("sp-a", CLASS, 90, None)], &[], &[("sp-a", "READY")]),
            &held(&[]),
        );
        assert!(d.effects.is_empty(), "{:?}", d.effects);
    }

    #[test_id(tibc5ec)]
    #[test]
    fn beads_past_a_calls_hundred_ids_are_read_in_the_next_call_and_only_the_oldest_past_the_calls_declared_are_left(
    ) {
        let beads = |n: i64| -> Vec<TriggerBead> {
            (0..n)
                .map(|i| TriggerBead {
                    id: format!("sp-{i:03}"),
                    state: String::new(),
                    external_ref: String::new(),
                    created_at: iso_utc(NOW_S - 1000 + i),
                    closed_at: String::new(),
                })
                .collect()
        };
        let two = ids_of(&beads(101));
        assert_eq!(
            two.iter().map(|c| c.split(',').count()).collect::<Vec<_>>(),
            [100, 1]
        );
        assert!(two.iter().any(|c| c.contains("sp-000")));
        let all = ids_of(&beads(501)).join(",");
        assert_eq!(all.split(',').count(), 500);
        assert!(!all.contains("sp-000") && all.contains("sp-500"));
        assert!(ids_of(&[]).is_empty());
    }

    #[test_id(t54tffm)]
    #[test]
    fn a_source_reported_down_raises_and_clears_nothing() {
        let states = [("sp-a", "READY")];
        let down = Event::Answered {
            asked: Asked {
                name: ALARMS_HELD.into(),
                input: "null".into(),
            },
            outcome: Ended::Failed("source-disk exited: exit status: 3".into()),
        };
        let d = turn_ready(
            &facts(&[bead("sp-a", CLASS, 90, None)], &[], &states),
            &down,
        );
        assert!(d.effects.is_empty(), "{:?}", d.effects);
    }

    #[test_id(twnewb2)]
    #[test]
    fn rows_the_store_could_not_give_decide_nothing() {
        let d = Decide::default().decide(&Input {
            event: &held(&[]),
            now_ms: NOW_S as u64 * 1000,
            facts: Err("the store is down"),
            delivered: &[],
            carried: &settled_carry(),
            config: &cfg(),
        });
        assert!(d.effects.is_empty());
        assert!(rows_of("no rows here").is_err());
    }

    #[test_id(t3kjm9z)]
    #[test]
    fn the_declared_keys_are_read_and_a_window_that_is_not_a_number_is_refused_by_name() {
        let values = |hours: &str| {
            Values::of([
                (OUTCOME_MINS, "30"),
                (UNCLAIMED_MINS, "10"),
                (LABEL, "czar-trigger"),
                (LOOKBACK_HOURS, hours),
            ])
        };
        assert_eq!(Decide::configure(&values("24")).unwrap(), cfg());
        assert!(Decide::configure(&values("a day"))
            .unwrap_err()
            .contains(LOOKBACK_HOURS));
    }
}
