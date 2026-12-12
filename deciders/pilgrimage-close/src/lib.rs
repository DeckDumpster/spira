//! PILGRIMAGE CLOSE: an epic of the partition whose every child is over is announced to its
//! subscribers and closed, once; one that grows again is asked for again when it completes.

use std::collections::{BTreeMap, BTreeSet};

use decider::{
    Arg, Ask, Asked, Decider, Decision, Effect, Event, Input, Outcome, Request, Values,
};
use serde::{Deserialize, Serialize};

use crate::sentinel_pure::{children, is_closed, is_terminal, is_work_type, parse_beads, Bead};
use crate::sentinel_rows::parse_rows;
use crate::sentinel_wire::EVERY_MS;

pub const NAME: &str = "pilgrimage-close";
const ROWS: &str = "rows";
const TERMINAL: &str = "terminal";
const BEADS: &str = "beads";
const KIDS: &str = "kids";
/// The fact `source-disk` publishes: each live push-mode `spira/<bead>` branch.
pub const BRANCHES: &str = "push-branches.read";
pub const CLOSE: &str = "sentinel-pass.pilgrimage_close";
const DEADLINE_MS: u64 = 30_000;
/// Stands for no id until the carry holds the ids to read.
pub const NO_IDS: &str = "none";
/// How soon the turn after one that asked for more rows looks.
const REREAD_MS: u64 = 1_000;

/// What `source-disk` publishes as [`BRANCHES`]: each bead with a live branch in a push-mode
/// repository, and the repositories holding it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seen {
    pub branches: BTreeMap<String, Vec<String>>,
}

/// What is carried: the epics already announced, the epics whose children the next read asks
/// for, and the ids the next read of terminal rows asks for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub announced: Vec<String>,
    pub parents: String,
    pub asking: String,
}

impl Default for Carry {
    fn default() -> Self {
        Carry {
            announced: vec![],
            parents: NO_IDS.to_string(),
            asking: NO_IDS.to_string(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    /// `SPIRA_EPIC_LABELS`: the labels an epic must carry, all of them.
    pub epics: Vec<String>,
    /// Who a completion is announced to.
    pub watchers: Vec<String>,
}

/// What the close's runner is handed.
#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct Write {
    id: String,
    subject: String,
    text: String,
    total: usize,
    subscribers: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Epic {
    pub id: String,
    pub title: String,
    pub children: Vec<String>,
    pub closed: usize,
}

impl Epic {
    /// Zero of zero is empty, not complete.
    pub fn complete(&self) -> bool {
        !self.children.is_empty() && self.closed >= self.children.len()
    }
}

pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        let text = |words: &[&str]| words.iter().map(|w| Arg::text(w)).collect::<Vec<_>>();
        let mut ids = text(&["list", "--ids"]);
        ids.push(Arg::carried("/asking", NO_IDS)); // not a path: a JSON pointer into the carry
        let mut kids = text(&["content", "list", "--all", "--limit", "0", "--brief", "--json", "--parent"]);
        kids.push(Arg::carried("/parents", NO_IDS)); // not a path: a JSON pointer into the carry
        Decide {
            asks: vec![
                Ask::read(ROWS, text(&["list", "--live"])),
                Ask::read(TERMINAL, ids),
                Ask::read(
                    BEADS,
                    text(&["content", "list", "--limit", "0", "--brief", "--json"]),
                ),
                Ask::read(KIDS, kids),
                Ask::Published { fact: BRANCHES },
            ],
        }
    }
}

fn csv(text: &str) -> Vec<String> {
    text.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// The open epics carrying every label of `labels`, each with its children, from the same rows. A
/// child is closed when its lifecycle state is terminal; one with no row is closed only when it is
/// not a work bead and its content status is closed.
pub fn epics(beads: &[Bead], labels: &[String], state: &dyn Fn(&str) -> Option<String>) -> Vec<Epic> {
    let kids = children(beads);
    let closed = |id: &str| match state(id) {
        Some(s) => is_terminal(&s),
        None => beads
            .iter()
            .find(|b| b.id == id)
            .is_some_and(|b| !is_work_type(&b.kind) && is_closed(&b.status)),
    };
    beads
        .iter()
        .filter(|b| b.kind == "epic" && !is_closed(&b.status) && labels.iter().all(|l| b.has(l)))
        .map(|e| {
            let children: Vec<String> = kids
                .get(e.id.as_str())
                .map(|s| s.iter().map(|c| c.to_string()).collect())
                .unwrap_or_default();
            Epic {
                id: e.id.clone(),
                title: e.title.clone(),
                closed: children.iter().filter(|c| closed(c)).count(),
                children,
            }
        })
        .collect()
}

/// The open epics carrying every label of `labels`, comma-joined: whose children, closed ones
/// included, the next read asks for.
pub fn parents_of(beads: &[Bead], labels: &[String]) -> String {
    let ids: Vec<String> = epics(beads, labels, &|_| None).into_iter().map(|e| e.id).collect();
    if ids.is_empty() {
        NO_IDS.to_string()
    } else {
        ids.join(",")
    }
}

impl Decide {
    fn woke(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let (now_ms, config, carried) = (input.now_ms, input.config, input.carried);
        let idle = |carry: Carry, next: Option<u64>| Decision {
            effects: vec![],
            carry,
            next_wake_ms: next,
        };
        let read = input.facts.map_err(str::to_string).and_then(|facts| {
            Ok((
                parse_rows(facts.read(ROWS)?)?,
                parse_rows(facts.read(TERMINAL)?)?,
                parse_beads(facts.read(BEADS)?)?,
                parse_beads(facts.read(KIDS)?)?,
                facts.published::<Seen>(BRANCHES)?,
            ))
        });
        let Ok((live, terminal, mut beads, kids, seen)) = read else {
            return idle(carried.clone(), None);
        };
        let parents = parents_of(&beads, &config.epics);
        if parents != carried.parents {
            return idle(
                Carry {
                    parents,
                    ..carried.clone()
                },
                Some(now_ms + REREAD_MS),
            );
        }
        let have: BTreeSet<String> = beads.iter().map(|b| b.id.clone()).collect();
        beads.extend(kids.into_iter().filter(|b| !have.contains(&b.id)));
        let live_ids: BTreeSet<&str> = live.iter().map(|r| r.bead_id.as_str()).collect();
        let wanted: BTreeSet<String> = epics(&beads, &config.epics, &|_| None)
            .into_iter()
            .flat_map(|e| e.children)
            .filter(|c| !live_ids.contains(c.as_str()))
            .collect();
        let asked: BTreeSet<&str> = carried.asking.split(',').filter(|i| *i != NO_IDS).collect();
        if !wanted.iter().all(|w| asked.contains(w.as_str())) {
            let asking = wanted.iter().cloned().collect::<Vec<_>>().join(",");
            return idle(
                Carry {
                    asking,
                    ..carried.clone()
                },
                Some(now_ms + REREAD_MS),
            );
        }
        let states: BTreeMap<&str, &str> = terminal
            .iter()
            .chain(live.iter())
            .map(|r| (r.bead_id.as_str(), r.state.as_str()))
            .collect();
        let state = |id: &str| states.get(id).map(|s| s.to_string());
        let mut carry = carried.clone();
        let mut effects = vec![];
        for epic in epics(&beads, &config.epics, &state) {
            let announced = carry.announced.contains(&epic.id);
            if !epic.complete() {
                carry.announced.retain(|a| *a != epic.id);
                continue;
            }
            let unlanded: Vec<String> = epic
                .children
                .iter()
                .filter(|c| state(c).as_deref() != Some("LANDED"))
                .flat_map(|c| {
                    seen.branches
                        .get(c)
                        .into_iter()
                        .flatten()
                        .map(move |repo| format!("spira/{c} in {repo}"))
                })
                .collect();
            if announced || !unlanded.is_empty() {
                continue;
            }
            carry.announced.push(epic.id.clone());
            effects.push(Effect::Request(Request {
                name: CLOSE.into(),
                key: epic.id.clone(),
                input: serde_json::to_string(&Write {
                    id: epic.id.clone(),
                    subject: format!("PILGRIMAGE COMPLETE — {}: {}", epic.id, epic.title),
                    text: format!(
                        "All {} child beads closed: {} ",
                        epic.children.len(),
                        epic.children.join(" ")
                    ),
                    total: epic.children.len(),
                    subscribers: config.watchers.clone(),
                })
                .unwrap_or_default(),
                deadline_ms: DEADLINE_MS,
            }));
        }
        Decision {
            effects,
            carry,
            next_wake_ms: None,
        }
    }

    /// A close that failed is forgotten, so the next turn asks again.
    fn answered(&self, input: &Input<'_, Carry, Config>, asked: &Asked, outcome: &Outcome) -> Decision<Carry> {
        let mut carry = input.carried.clone();
        if asked.name == CLOSE && !matches!(outcome, Outcome::Succeeded(_)) {
            if let Ok(w) = serde_json::from_str::<Write>(&asked.input) {
                carry.announced.retain(|a| *a != w.id);
            }
        }
        Decision {
            effects: vec![],
            carry,
            next_wake_ms: None,
        }
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;
    const TOPICS: &'static [&'static str] = &["ref/+/refs/heads/spira/#"];

    fn min_gap_ms(_: &Config) -> u64 {
        EVERY_MS
    }

    fn configure(values: &Values) -> Result<Config, String> {
        let default = csv(values.get("SPIRA_DEFAULT_WATCHERS")?);
        Ok(Config {
            epics: csv(values.get("SPIRA_EPIC_LABELS")?),
            watchers: if default.is_empty() {
                csv(values.get("SPIRA_OPERATOR_ACTOR")?)
            } else {
                default
            },
        })
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        match input.event {
            Event::Woke => self.woke(input),
            Event::Answered { asked, outcome } => self.answered(input, asked, outcome),
            Event::Heard { .. } => Decision {
                effects: vec![],
                carry: input.carried.clone(),
                next_wake_ms: None,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use decider::Facts;

    const NOW_MS: u64 = 10_000_000;

    fn config() -> Config {
        Config {
            epics: vec!["spira".into()],
            watchers: vec!["operator".into()],
        }
    }

    const BEADS_ALL: &str = r#"[
        {"id":"sp-e","title":"The epic","issue_type":"epic","status":"open","labels":["spira"]},
        {"id":"sp-a","parent":"sp-e","labels":["spira"]},
        {"id":"sp-b","parent":"sp-e","labels":["spira"]}]"#;
    const LIVE_ONE: &str = r#"[{"bead_id":"sp-b","state":"LANDED"}]"#;
    const TERMINAL_A: &str = r#"[{"bead_id":"sp-a","state":"LANDED"}]"#;

    fn seen(pairs: &[(&str, &str)]) -> String {
        serde_json::to_string(&Seen {
            branches: pairs
                .iter()
                .map(|(c, r)| (c.to_string(), vec![r.to_string()]))
                .collect(),
        })
        .unwrap()
    }

    fn turn_with(config: &Config, live: &str, terminal: &str, beads: &str, branches: &str, carried: &Carry) -> Decision<Carry> {
        turn_kids(config, live, terminal, beads, "[]", branches, carried)
    }

    fn turn_kids(config: &Config, live: &str, terminal: &str, beads: &str, kids: &str, branches: &str, carried: &Carry) -> Decision<Carry> {
        let facts = Facts {
            reads: [
                (ROWS.to_string(), live.to_string()),
                (TERMINAL.to_string(), terminal.to_string()),
                (BEADS.to_string(), beads.to_string()),
                (KIDS.to_string(), kids.to_string()),
            ]
            .into(),
            published: [(BRANCHES.to_string(), branches.to_string())].into(),
            ..Facts::default()
        };
        Decide::default().decide(&Input {
            event: &Event::Woke,
            now_ms: NOW_MS,
            facts: Ok(&facts),
            delivered: &[],
            carried,
            config,
        })
    }

    fn known(asking: &str) -> Carry {
        Carry {
            parents: "sp-e".into(),
            asking: asking.into(),
            ..Carry::default()
        }
    }

    fn turn(live: &str, terminal: &str, branches: &str, carried: &Carry) -> Decision<Carry> {
        turn_with(&config(), live, terminal, BEADS_ALL, branches, carried)
    }

    fn closes(d: &Decision<Carry>) -> Vec<(String, serde_json::Value)> {
        d.effects
            .iter()
            .filter_map(|e| match e {
                Effect::Request(r) if r.name == CLOSE => {
                    Some((r.key.clone(), serde_json::from_str(&r.input).unwrap()))
                }
                _ => None,
            })
            .collect()
    }

    #[test_id(tut66ld)]
    #[test]
    fn an_epic_whose_children_are_all_landed_is_announced_and_closed_once() {
        let d = turn(LIVE_ONE, TERMINAL_A, &seen(&[]), &known("sp-a"));
        let got = closes(&d);
        assert_eq!(got.len(), 1, "{:?}", d.effects);
        assert_eq!(got[0].0, "sp-e");
        assert_eq!(
            got[0].1,
            serde_json::json!({
                "id": "sp-e",
                "subject": "PILGRIMAGE COMPLETE — sp-e: The epic",
                "text": "All 2 child beads closed: sp-a sp-b ",
                "total": 2,
                "subscribers": ["operator"],
            })
        );
        assert_eq!(d.carry.announced, ["sp-e"]);
        let again = turn(LIVE_ONE, TERMINAL_A, &seen(&[]), &d.carry);
        assert!(closes(&again).is_empty());
        assert_eq!(again.carry.announced, ["sp-e"]);
    }

    #[test_id(t4hwapo)]
    #[test]
    fn an_epic_with_a_child_still_open_or_with_no_children_is_not_closed() {
        let working = r#"[{"bead_id":"sp-b","state":"WORKING"}]"#;
        assert!(closes(&turn(working, TERMINAL_A, &seen(&[]), &known("sp-a"))).is_empty());
        let childless = r#"[{"id":"sp-e","issue_type":"epic","status":"open","labels":["spira"]}]"#;
        let d = turn_with(&config(), "[]", "[]", childless, &seen(&[]), &known(NO_IDS));
        assert!(closes(&d).is_empty());
        let other = r#"[{"id":"sp-e","issue_type":"epic","status":"open","labels":["other"]},{"id":"sp-a","parent":"sp-e"}]"#;
        let d = turn_with(&config(), "[]", r#"[{"bead_id":"sp-a","state":"LANDED"}]"#, other, &seen(&[]), &known("sp-a"));
        assert!(closes(&d).is_empty());
    }

    #[test_id(txcjcom)]
    #[test]
    fn a_child_with_a_live_push_branch_its_row_does_not_call_landed_defers_the_close() {
        let submitted = r#"[{"bead_id":"sp-b","state":"DONE"}]"#;
        let d = turn(submitted, TERMINAL_A, &seen(&[("sp-b", "spira")]), &known("sp-a"));
        assert!(closes(&d).is_empty());
        assert!(d.carry.announced.is_empty());
        let landed = turn(LIVE_ONE, TERMINAL_A, &seen(&[("sp-b", "spira")]), &known("sp-a"));
        assert_eq!(closes(&landed).len(), 1);
    }

    #[test_id(t8scjhc)]
    #[test]
    fn an_announced_epic_that_grows_again_is_forgotten_and_announced_again_when_it_completes() {
        let first = turn(LIVE_ONE, TERMINAL_A, &seen(&[]), &known("sp-a"));
        let grown = r#"[
            {"id":"sp-e","title":"The epic","issue_type":"epic","status":"open","labels":["spira"]},
            {"id":"sp-a","parent":"sp-e"},{"id":"sp-b","parent":"sp-e"},{"id":"sp-c","parent":"sp-e"}]"#;
        let working = r#"[{"bead_id":"sp-b","state":"LANDED"},{"bead_id":"sp-c","state":"WORKING"}]"#;
        let open = turn_with(&config(), working, TERMINAL_A, grown, &seen(&[]), &first.carry);
        assert!(open.carry.announced.is_empty());
        let done = r#"[{"bead_id":"sp-b","state":"LANDED"},{"bead_id":"sp-c","state":"LANDED"}]"#;
        let closed = turn_with(&config(), done, TERMINAL_A, grown, &seen(&[]), &open.carry);
        assert_eq!(closes(&closed).len(), 1);
    }

    #[test_id(t9svhk8)]
    #[test]
    fn a_close_that_failed_is_forgotten_so_the_next_turn_asks_again_and_one_that_ran_is_kept() {
        let first = turn(LIVE_ONE, TERMINAL_A, &seen(&[]), &known("sp-a"));
        let Effect::Request(sent) = &first.effects[0] else { panic!("{:?}", first.effects) };
        let asked = Asked { name: sent.name.clone(), input: sent.input.clone() };
        let answered = |outcome| {
            Decide::default().decide(&Input {
                event: &Event::Answered { asked: asked.clone(), outcome },
                now_ms: NOW_MS,
                facts: Ok(&Facts::default()),
                delivered: &[],
                carried: &first.carry,
                config: &config(),
            })
        };
        assert_eq!(answered(Outcome::Succeeded(String::new())).carry.announced, ["sp-e"]);
        for failed in [Outcome::Failed("no".into()), Outcome::TimedOut { lost_at_restart: false }] {
            let d = answered(failed);
            assert!(d.carry.announced.is_empty());
            assert_eq!(closes(&turn(LIVE_ONE, TERMINAL_A, &seen(&[]), &d.carry)).len(), 1);
        }
    }

    #[test_id(tlj6uj1)]
    #[test]
    fn the_terminal_rows_of_a_new_epics_children_are_asked_for_and_nothing_is_decided_before_them() {
        let d = turn(LIVE_ONE, "[]", &seen(&[]), &known(NO_IDS));
        assert!(closes(&d).is_empty());
        assert_eq!(d.carry.asking, "sp-a");
        assert_eq!(d.next_wake_ms, Some(NOW_MS + REREAD_MS));
        let none_wanted = turn_with(&config(), "[]", "[]", "[]", &seen(&[]), &Carry::default());
        assert_eq!(none_wanted.carry, Carry::default());
    }

    #[test_id(t2qchmc)]
    #[test]
    fn a_non_work_child_closed_in_content_counts_and_a_work_child_with_no_row_holds_the_epic_open() {
        let beads = r#"[
            {"id":"sp-e","title":"E","issue_type":"epic","status":"open","labels":["spira"]},
            {"id":"sp-sub","issue_type":"epic","status":"closed","parent":"sp-e"},
            {"id":"sp-w","parent":"sp-e","status":"closed"}]"#;
        let d = turn_with(&config(), "[]", "[]", beads, &seen(&[]), &known("sp-sub,sp-w"));
        assert!(closes(&d).is_empty());
    }

    #[test_id(txg9aij)]
    #[test]
    fn the_children_of_a_new_epic_are_asked_for_by_parent_and_a_closed_one_the_open_list_omits_still_counts() {
        let epic_only = r#"[{"id":"sp-e","title":"The epic","issue_type":"epic","status":"open","labels":["spira"]}]"#;
        let kids = r#"[{"id":"sp-a","parent":"sp-e","status":"closed"},{"id":"sp-b","parent":"sp-e","status":"closed"}]"#;
        let first = turn_kids(&config(), "[]", "[]", epic_only, kids, &seen(&[]), &Carry::default());
        assert!(closes(&first).is_empty());
        assert_eq!((first.carry.parents.as_str(), first.next_wake_ms), ("sp-e", Some(NOW_MS + REREAD_MS)));
        let second = turn_kids(&config(), "[]", "[]", epic_only, kids, &seen(&[]), &first.carry);
        assert_eq!(second.carry.asking, "sp-a,sp-b");
        let terminal = r#"[{"bead_id":"sp-a","state":"LANDED"},{"bead_id":"sp-b","state":"LANDED"}]"#;
        let third = turn_kids(&config(), "[]", terminal, epic_only, kids, &seen(&[]), &second.carry);
        assert_eq!(closes(&third).len(), 1);
        assert_eq!(closes(&third)[0].1["total"], 2);
    }

    #[test_id(tki61df)]
    #[test]
    fn the_watchers_are_the_configured_ones_else_the_operator_and_unreadable_facts_decide_nothing() {
        let both = |watchers: &str, operator: &str| {
            Decide::configure(&Values::of([
                ("SPIRA_EPIC_LABELS", "spira, extra"),
                ("SPIRA_DEFAULT_WATCHERS", watchers),
                ("SPIRA_OPERATOR_ACTOR", operator),
            ]))
            .unwrap()
        };
        assert_eq!(both("a, b", "op").watchers, ["a", "b"]);
        assert_eq!(both("", "op").watchers, ["op"]);
        assert_eq!(both("", "op").epics, ["spira", "extra"]);
        let carried = Carry { announced: vec!["sp-x".into()], ..known("sp-a") };
        for (live, branches) in [("no", seen(&[])), (LIVE_ONE, "no".to_string())] {
            let d = turn(live, TERMINAL_A, &branches, &carried);
            assert!(closes(&d).is_empty());
            assert_eq!(d.carry, carried);
        }
        let down = Decide::default().decide(&Input {
            event: &Event::Woke,
            now_ms: NOW_MS,
            facts: Err("source-disk exited"),
            delivered: &[],
            carried: &carried,
            config: &config(),
        });
        assert_eq!((down.effects.len(), down.carry), (0, carried));
    }
}
