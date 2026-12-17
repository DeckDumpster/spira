//! The loop world's source of facts: what the scheduler fetches before a decider's turn, answered
//! from the scenario's own world. Each modelled store call is a file of its own under `src/calls/`;
//! an answer depends on the call a task declares, never on which task declares it, and a call no
//! file answers is refused, naming it.

use std::sync::{Arc, Mutex};

use decider::{Arg, Ask, Facts, LiveItem};
use lifecycle::bead::{BeadState, HoldKind, LifecycleRow};
use runtime::facts::FactSource;
use runtime::journal::Journal;
use serde_json::{json, Value};

use crate::loopworld::{Lc, World, RUNE};

mod calls {
    include!(concat!(env!("OUT_DIR"), "/calls.rs"));
}

/// What a call's place answers from: the scenario's world and the run's own journal.
pub(crate) struct Asked<'a> {
    pub world: &'a World,
    pub journal: &'a dyn Journal,
}

/// A call's place: `None` for an argv it does not model, else the answer or its refusal. A
/// refusal yields to another place's answer, so a verb's refusal can sit apart from its shapes.
pub(crate) type Answer = fn(&Asked, &[&str]) -> Option<Result<String, String>>;

#[allow(clippy::type_complexity)]
fn answer_from<A>(
    places: &[(&str, fn(&A, &[&str]) -> Option<Result<String, String>>)],
    asked: &A,
    argv: &[&str],
) -> Result<String, String> {
    let (answers, refusals): (Vec<_>, Vec<_>) = places
        .iter()
        .filter_map(|(name, answer)| answer(asked, argv).map(|a| (*name, a)))
        .partition(|(_, a)| a.is_ok());
    match (&answers[..], refusals.into_iter().next()) {
        ([(_, answer)], _) => answer.clone(),
        ([], Some((_, refusal))) => refusal,
        ([], None) => Err(format!("the call {argv:?} is not modelled")),
        ([(first, _), (second, _), ..], _) => Err(format!(
            "the call {argv:?} is modelled twice, by {first} and {second}"
        )),
    }
}

/// A declared fact the world could not answer: the task, the fact it declared, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unanswered {
    pub task: String,
    pub fact: String,
    pub why: String,
}

pub struct WorldFacts {
    world: Arc<World>,
    journal: Arc<dyn Journal>,
    unanswered: Mutex<Vec<Unanswered>>,
}

impl WorldFacts {
    pub fn new(world: Arc<World>, journal: Arc<dyn Journal>) -> WorldFacts {
        WorldFacts {
            world,
            journal,
            unanswered: Mutex::default(),
        }
    }

    /// Every fetch that failed, in the order they were made.
    pub fn unanswered(&self) -> Vec<Unanswered> {
        self.unanswered
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn refuse(&self, task: &str, fact: &str, why: String) -> String {
        self.unanswered
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Unanswered {
                task: task.into(),
                fact: fact.into(),
                why: why.clone(),
            });
        format!("{task}: the fact {fact} is not answered by the world: {why}")
    }

    fn answer(&self, argv: &[&str]) -> Result<String, String> {
        let asked = Asked {
            world: &self.world,
            journal: self.journal.as_ref(),
        };
        answer_from(calls::CALLS, &asked, argv)
    }

    fn live_items(&self) -> Result<Vec<LiveItem>, String> {
        let lc = self.world.lc();
        Ok(lc
            .rows
            .values()
            .filter(|r| !r.state.is_terminal())
            .map(|r| LiveItem {
                id: r.bead_id.clone(),
                builder_claims: r.builder_claims,
                session_ends: session_ends(r),
            })
            .collect())
    }
}

impl FactSource for WorldFacts {
    fn fetch(&self, task: &str, asks: &[Ask]) -> Result<Facts, String> {
        let mut facts = Facts::default();
        for ask in asks {
            match ask {
                Ask::LiveLifecycle => {
                    facts.live = self
                        .live_items()
                        .map_err(|why| self.refuse(task, "live lifecycle", why))?
                }
                Ask::Read { fact, argv } => {
                    let mut owned: Vec<String> = vec![];
                    let mut idless = false;
                    for a in argv {
                        match a {
                            Arg::Text(t) => owned.push(t.clone()),
                            Arg::Carried { pointer, .. } => {
                                return Err(self.refuse(
                                    task,
                                    fact,
                                    format!("{pointer} reached the world unresolved"),
                                ))
                            }
                            Arg::Ids(picks) => {
                                let ids = decider::ids_of(picks, &facts.reads);
                                idless |= ids.is_empty();
                                owned.push(ids.join(","))
                            }
                        }
                    }
                    if idless {
                        facts.reads.insert(fact.clone(), "[]".into());
                        continue;
                    }
                    let argv: Vec<&str> = owned.iter().map(String::as_str).collect();
                    let printed = self
                        .answer(&argv)
                        .map_err(|why| self.refuse(task, fact, why))?;
                    facts.reads.insert(fact.clone(), printed);
                }
                // Published facts come from the source programs' doubles, carries from the scheduler.
                Ask::WikiDirty | Ask::Published { .. } | Ask::Carry { .. } => {}
            }
        }
        Ok(facts)
    }
}

pub(crate) fn has(args: &[&str], name: &str) -> bool {
    for a in args {
        if *a == name {
            return true;
        }
    }
    false
}

/// The value after `name` in `args`.
pub(crate) fn flag<'a>(args: &[&'a str], name: &str) -> Option<&'a str> {
    args.iter()
        .position(|a| *a == name)
        .and_then(|i| args.get(i + 1))
        .copied()
}

fn session_ends(r: &LifecycleRow) -> Vec<Value> {
    serde_json::to_value(&r.session_ends)
        .ok()
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
}

/// A SQL JSON column as the server prints it: `", "` between items and `": "` after keys.
fn sql_json(v: &Value) -> String {
    match v {
        Value::Array(a) => format!(
            "[{}]",
            a.iter().map(sql_json).collect::<Vec<_>>().join(", ")
        ),
        Value::Object(o) => format!(
            "{{{}}}",
            o.iter()
                .map(|(k, v)| format!("{}: {}", Value::String(k.clone()), sql_json(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        other => other.to_string(),
    }
}

/// The claim verdict of a READY or REWORK row: its blocker, and the stack a claim would carry.
pub(crate) struct Judged {
    pub verdict: &'static str,
    pub blocker: Option<String>,
    pub stack: lifecycle::bead::Stack,
}

impl Judged {
    pub(crate) fn runes(&self) -> Vec<&'static str> {
        if self.verdict == "claimable" {
            vec![RUNE]
        } else {
            vec![]
        }
    }
}

pub(crate) fn judged(w: &World, lc: &Lc, r: &LifecycleRow) -> Judged {
    let none = lifecycle::bead::Stack::new;
    let (verdict, blocker, stack) = if r.holds.iter().any(|h| *h != HoldKind::Wait) {
        ("held", None, none())
    } else {
        match lc.stack_or_blocker(&w.script, &r.bead_id) {
            Ok(stack) => ("claimable", None, stack),
            Err(blocker) => ("blocked", Some(blocker), none()),
        }
    };
    Judged {
        verdict,
        blocker,
        stack,
    }
}

/// A row as `list` prints it: numbers as text, the hold set and the stack as SQL JSON. A `full`
/// row carries the claim view and what still blocks it.
pub(crate) fn row_json(w: &World, lc: &Lc, r: &LifecycleRow, full: bool) -> Value {
    let text = |v: Option<&str>| v.map_or(Value::Null, |s| Value::String(s.into()));
    let number = |v: Option<i64>| v.map_or(Value::Null, |n| Value::String(n.to_string()));
    let bead = w.bead(&r.bead_id);
    let blocks = bead.map(|b| b.blocks.clone()).unwrap_or_default();
    let blocking: Vec<&String> = blocks
        .iter()
        .filter(|b| {
            full && lc
                .rows
                .get(b.as_str())
                .is_some_and(|x| !x.state.is_terminal())
        })
        .collect();
    let view = match (full, r.state) {
        (true, BeadState::Ready | BeadState::Rework) => {
            let j = judged(w, lc, r);
            json!({
                "verdict": j.verdict,
                "blocker": j.blocker,
                "runes": j.runes(),
                "missing": [],
            })
        }
        _ => Value::Null,
    };
    let filed = lc
        .history
        .iter()
        .find(|(_, id, from, _)| *id == r.bead_id && from == "-")
        .map(|(at_ms, ..)| (at_ms / 1000) as i64);
    let since = r.since.or(filed);
    json!({
        "bead_id": r.bead_id,
        "state": r.state.as_str(),
        "tip": text(r.tip.as_deref()),
        "gate_key": text(r.gate_key.as_deref()),
        "holder": text(r.holder.as_deref()),
        "persona": text(r.persona.as_deref()),
        "lease_until": number(r.lease_until),
        "holds": sql_json(&Value::Array(
            r.holds.iter().map(|h| Value::String(h.as_str().into())).collect()
        )),
        "reason": text(r.reason.as_deref()),
        "updated_at": number(Some(since.unwrap_or(0))),
        "version": number(Some(r.version as i64)),
        "stack": sql_json(&Value::Object(
            r.stack.iter().map(|(k, v)| (k.clone(), Value::String(v.clone()))).collect()
        )),
        "stack_depth": number(Some(i64::from(r.stack_depth))),
        "since": number(since),
        "unheld_at": number(r.unheld_at),
        "waiting_since": number(r.waiting_since),
        "worked_s": number(Some(r.worked_s)),
        "sessions": number(Some(i64::from(r.sessions))),
        "builder_claims": number(Some(i64::from(r.builder_claims))),
        "session_ends": session_ends(r),
        "express": number(Some(i64::from(r.express))),
        "dwarf_phase": text(r.phase.map(|p| p.as_str())),
        "disposition": text(r.disposition.map(|d| d.as_str())),
        "disposition_note": text(r.disposition_note.as_deref()),
        "ejected_red_tip": text(r.ejected_red_tip.as_deref()),
        "round_red_tip": text(r.round_red_tip.as_deref()),
        "round_red_cause": text(r.round_red_cause.as_deref()),
        "known_red": number(Some(i64::from(lifecycle::bead::known_red(r)))),
        "sifted_tip": text(r.sifted_tip.as_deref()),
        "repo": lc.repo_of(&r.bead_id),
        "blocked_by": blocking,
        "claimable_since": null,
        "claim_view": view,
        "claim": {
            "blocks": blocks,
            "parent": null,
            "labels": bead.map(|b| b.labels.clone()).unwrap_or_default(),
        },
        "carried_by": null,
        "manual_hold": null,
        "takeover": null,
        "ask_since": number(r.ask_since),
        "red_deny": text(r.red_deny.as_deref()),
    })
}

/// One task declaring one call, run through a loop world, and the answer it was given.
#[cfg(test)]
pub(crate) mod probe {
    use super::*;
    use crate::loopworld::{parse, run_with_fixtures, Fixture};
    use runtime::{
        Command, Ctx, Event, EventKind, EventKindTag, Handler, Projection, Registration,
    };

    pub(crate) const TICK: EventKindTag = "fixture.tick";

    pub(crate) type Seen = Arc<Mutex<Vec<(String, Result<String, String>)>>>;

    struct Reads {
        name: &'static str,
        fact: &'static str,
        seen: Seen,
    }

    impl Handler for Reads {
        fn interests(&self) -> &[EventKindTag] {
            &[TICK]
        }

        fn handle(&self, ctx: &Ctx, _: &Projection, _: &Event) -> Vec<Command> {
            let seen = match ctx.facts() {
                Some(Ok(facts)) => facts.read(self.fact).map(str::to_string),
                Some(Err(why)) => Err(why.clone()),
                None => Err("no facts".into()),
            };
            self.seen
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push((self.name.to_string(), seen));
            vec![]
        }
    }

    pub(crate) fn fixture_over(
        name: &'static str,
        fact: &'static str,
        asks: Vec<Ask>,
        seen: &Seen,
    ) -> Fixture {
        Fixture {
            reg: Registration::new(
                name,
                Reads {
                    name,
                    fact,
                    seen: seen.clone(),
                },
            )
            .with_facts(&asks),
            stream: format!("{name}.stream"),
            tick: EventKind::new(TICK, ""),
        }
    }

    pub(crate) fn fixture(
        name: &'static str,
        fact: &'static str,
        argv: &[&str],
        seen: &Seen,
    ) -> Fixture {
        let stream = format!("{name}.stream");
        let read = Ask::read(fact, argv.iter().map(|a| Arg::text(a)).collect());
        Fixture {
            reg: Registration::new(
                name,
                Reads {
                    name,
                    fact,
                    seen: seen.clone(),
                },
            )
            .with_facts(&[read]),
            stream,
            tick: EventKind::new(TICK, ""),
        }
    }

    pub(crate) fn script() -> crate::loopworld::Script {
        parse("driver = \"loop\"\nuntil = 120000\n[[bead]]\nid = \"sp-a\"\nsubmits = [1000]\n")
            .expect("a scenario")
    }

    /// The answer the world gives a task that declares `argv`.
    pub(crate) fn told(argv: &[&str]) -> Result<String, String> {
        let seen = Seen::default();
        let asking = fixture("asking", "answer", argv, &seen);
        run_with_fixtures(7, script(), vec![asking], |d, _| d).expect("the run");
        let told = seen.lock().unwrap_or_else(|e| e.into_inner()).clone();
        match &told[..] {
            [(_, answer)] => answer.clone(),
            other => panic!("one turn was expected: {other:?}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::probe::{fixture, fixture_over, script, Seen, TICK};
    use super::*;
    use crate::loopworld::{parse, run_with_fixtures, Fixture};
    use runtime::{
        Command, Ctx, Event, EventKind, EventKindTag, Handler, Projection, Registration,
    };

    #[test_id(t88ego3)]
    #[test]
    fn a_task_declaring_a_call_the_world_does_not_model_fails_the_run_naming_the_task_and_the_fact()
    {
        let seen = Seen::default();
        let odd = fixture("odd-task", "odd-fact", &["frobnicate", "--all"], &seen);
        let run = run_with_fixtures(7, script(), vec![odd], |d, _| d).expect("the run");
        let missed = run.missed(&script()).expect("the run fails");
        assert!(
            missed.contains("odd-task") && missed.contains("odd-fact"),
            "{missed}"
        );
        assert_eq!(
            run.unanswered_facts
                .iter()
                .map(|u| (u.task.as_str(), u.fact.as_str()))
                .collect::<Vec<_>>(),
            [("odd-task", "odd-fact")]
        );
        let told = seen.lock().unwrap().clone();
        assert!(
            matches!(&told[..], [(_, Err(why))] if why.contains("not modelled")),
            "{told:?}"
        );
    }

    #[test_id(t7r4ro5)]
    #[test]
    fn a_read_over_ids_no_earlier_fact_named_is_not_made_and_reads_as_an_empty_list() {
        let seen = Seen::default();
        let by_ids = vec![
            Arg::text("list"),
            Arg::text("--ids"),
            Arg::Ids(vec![("unread".into(), decider::Pick::Rows)]),
        ];
        let asking = fixture_over("idless", "rows", vec![Ask::read("rows", by_ids)], &seen);
        let run = run_with_fixtures(7, script(), vec![asking], |d, _| d).expect("the run");
        assert_eq!(run.unanswered_facts, vec![]);
        let told = seen.lock().unwrap().clone();
        assert!(
            matches!(&told[..], [(_, Ok(rows))] if rows == "[]"),
            "{told:?}"
        );
    }

    #[test_id(t6x8jdq)]
    #[test]
    fn a_dwell_is_answered_from_the_worlds_items_with_the_windows_horizon_and_the_landings_after() {
        let told =
            probe::told(&["dwell", "--window", "600", "--landed-after", "0"]).expect("an answer");
        let dwell: serde_json::Value = serde_json::from_str(&told).expect("json");
        let bead = dwell["beads"]
            .as_array()
            .and_then(|b| b.iter().find(|b| b["id"] == "sp-a"))
            .unwrap_or_else(|| panic!("the world's item is not dwelling: {told}"));
        assert!(
            bead["since"].is_number() && bead["state"].is_string(),
            "{told}"
        );
        assert_eq!(dwell["window_s"], 600);
        assert!(dwell["horizon"].is_number(), "{told}");
        assert!(dwell["last"].is_object(), "{told}");
        assert!(
            dwell.get("landed_after").is_none(),
            "nothing landed: {told}"
        );
    }

    #[test_id(thq36cb)]
    #[test]
    fn two_tasks_declaring_the_same_modelled_call_are_given_the_same_answer_and_neither_is_named_by_the_source(
    ) {
        let seen = Seen::default();
        let list = ["list", "--state", "READY,WORKING,SUBMITTED"];
        let tasks = vec![
            fixture("first-reader", "rows", &list, &seen),
            fixture("second-reader", "listing", &list, &seen),
        ];
        let run = run_with_fixtures(7, script(), tasks, |d, _| d).expect("the run");
        assert_eq!(run.unanswered_facts, vec![]);
        let told = seen.lock().unwrap().clone();
        let by = |who: &str| -> String {
            told.iter()
                .find(|(n, _)| n == who)
                .unwrap_or_else(|| panic!("{who} was not given facts: {told:?}"))
                .1
                .clone()
                .expect("an answer")
        };
        let (a, b) = (by("first-reader"), by("second-reader"));
        assert_eq!(a, b);
        assert!(a.contains("sp-a"), "{a}");
        let places = calls::SOURCES
            .iter()
            .chain([&("storefacts", include_str!("storefacts.rs"))]);
        for (place, source) in places {
            let code = source.split("#[cfg(test)]").next().unwrap_or_default();
            assert!(
                !code.contains("first-reader") && !code.contains("second-reader"),
                "{place} names a task"
            );
        }
    }

    #[test_id(tudzqza)]
    #[test]
    fn a_call_two_places_answer_is_refused_naming_both() {
        fn first(_: &(), argv: &[&str]) -> Option<Result<String, String>> {
            (argv == ["probe"]).then(|| Ok("first".into()))
        }
        fn second(_: &(), argv: &[&str]) -> Option<Result<String, String>> {
            (argv == ["probe"]).then(|| Ok("second".into()))
        }
        fn refusing(_: &(), argv: &[&str]) -> Option<Result<String, String>> {
            (argv.first() == Some(&"probe")).then(|| Err("probe is refused".into()))
        }
        let places = [
            ("first", first as fn(&(), &[&str]) -> _),
            ("refusing", refusing),
            ("second", second),
        ];
        let twice = answer_from(&places, &(), &["probe"]).expect_err("refused");
        assert!(
            twice.contains("first") && twice.contains("second"),
            "{twice}"
        );
        assert_eq!(
            answer_from(&places[..2], &(), &["probe"]),
            Ok("first".into())
        );
        assert_eq!(
            answer_from(&places[..2], &(), &["probe", "--other"]),
            Err("probe is refused".into())
        );
    }

    struct Registered(Arc<Mutex<Vec<Vec<String>>>>);

    impl Handler for Registered {
        fn interests(&self) -> &[EventKindTag] {
            &[TICK]
        }

        fn handle(&self, _: &Ctx, _: &Projection, _: &Event) -> Vec<Command> {
            let names = task_kernel::topics::registry().map(|r| r.all());
            self.0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(names.unwrap_or_default());
            vec![]
        }
    }

    #[test_id(tc95khk)]
    #[test]
    fn a_decider_reads_the_scenario_registry_from_inside_its_turn() {
        let _env = testkit::env(&[("SPIRA_TOML", None)]);
        let seen = Arc::new(Mutex::new(vec![]));
        let fixture = Fixture {
            reg: Registration::new("registry-reader", Registered(seen.clone())),
            stream: "registry-reader.stream".into(),
            tick: EventKind::new(TICK, ""),
        };
        run_with_fixtures(7, script(), vec![fixture], |d, _| d).expect("the run");
        let seen = seen.lock().unwrap().clone();
        assert_eq!(seen, [[crate::loopworld::REPO.to_string()]]);
    }

    #[test_id(t7mvpjp)]
    #[test]
    fn a_repository_that_expects_a_batch_the_run_never_asks_for_fails_the_run_naming_it() {
        let scenario = "driver = \"loop\"\nuntil = 60000\n[[repo]]\nname = \"far\"\nlands = \"forge\"\nexpects_batch = true\n[[bead]]\nid = \"sp-far\"\nrepo = \"far\"\n";
        let script = parse(scenario).expect("a scenario");
        let run = crate::loopworld::run(7, script.clone()).expect("the run");
        let missed = run.missed(&script).expect("no batch was asked for");
        assert!(
            missed.contains("far") && missed.contains("sp-far"),
            "{missed}"
        );
        let certified =
            parse(&scenario.replace("repo = \"far\"\n", "repo = \"far\"\ncertified = true\n"))
                .expect("a scenario");
        let run = crate::loopworld::run(7, certified.clone()).expect("the run");
        assert_eq!(
            run.forge_asked,
            [("far".to_string(), vec!["sp-far".to_string()])]
        );
        assert_eq!(run.missed(&certified), None);
    }
}
