//! The loop world's source of facts: what the scheduler fetches before a decider's turn, answered
//! from the scenario's own world. An answer depends on the call a task declares, never on which
//! task declares it, and a call the world does not model is refused, naming it.

use std::sync::{Arc, Mutex};

use decider::{Arg, Ask, Facts, LiveItem};
use lifecycle::bead::{BeadState, HoldKind, LifecycleRow};
use runtime::facts::FactSource;
use runtime::journal::Journal;
use serde_json::{json, Value};

use crate::loopworld::{Lc, World, BASE, RUNE};

/// The store server's grant verdict before its startup check has run: the world holds no content store.
const WRITER_GRANTS_UNCHECKED: &str = r#"{"checked_at":null,"writer":false,"missing":[],"error":null}"#;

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
        match argv {
            ["list", rest @ ..] => self.list(rest),
            ["claimable"] => Ok(self.claimable()),
            ["ship-status"] => Ok(
                json!({ "head": self.world.lc().history.len(), "oldest_unshipped": null })
                    .to_string(),
            ),
            ["event-seq", rest @ ..] => self.event_seq(rest),
            ["journal", "open-effects"] => self.open_effects(),
            ["rc", "list", "--json", body] => self.rc_list(body),
            ["history", key, "--machine", "bead"] => self.history(key),
            ["content", "list", rest @ ..] => self.content_list(rest),
            ["plan", "items", rest @ ..] => self.plan_items(rest),
            ["plan", "edges", rest @ ..] => self.plan_edges(rest),
            ["mend-watch", "--times"] => Ok(String::new()),
            ["gh-closeout", "pending"] => Ok("[]".into()),
            ["list-asks", "--state", "OPEN"] => self.open_asks(),
            ["ops-refusals", window] => self.ops_refusals(window),
            ["writer-grants"] => Ok(WRITER_GRANTS_UNCHECKED.to_string()),
            ["requeue-orphans", "--actor", _] => self.requeue_orphans(),
            other => Err(format!("the call {other:?} is not modelled")),
        }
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

    fn list(&self, args: &[&str]) -> Result<String, String> {
        if let Some(unmodelled) = args
            .iter()
            .find(|a| matches!(**a, "--delivery" | "--after" | "--limit" | "--batch"))
        {
            return Err(format!("list {unmodelled} is not modelled"));
        }
        if has(args, "--batches") {
            return self.batches(args);
        }
        let csv = |name: &str| {
            flag(args, name).map(|v| {
                v.split(',')
                    .filter(|x| !x.is_empty())
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
        };
        let (states, mut ids) = (csv("--state"), csv("--ids"));
        if let Some(ids) = ids.as_mut() {
            ids.sort();
        }
        let (live, bare) = (has(args, "--live"), has(args, "--bare"));
        let (hold, repo) = (flag(args, "--hold"), flag(args, "--repo"));
        let express = has(args, "--express");
        let names_terminal = states.as_ref().is_some_and(|named| {
            named
                .iter()
                .any(|n| BeadState::TERMINAL.iter().any(|t| t.as_str() == n))
        });
        if ids.is_none() && !live && (states.is_none() || names_terminal) {
            return Err(format!(
                "a list of {args:?} would read every row; the store refuses it"
            ));
        }
        let lc = self.world.lc();
        let rows: Vec<Value> = lc
            .rows
            .values()
            .filter(|r| {
                states
                    .as_ref()
                    .is_none_or(|s| s.iter().any(|x| x == r.state.as_str()))
                    && ids
                        .as_ref()
                        .is_none_or(|i| i.binary_search(&r.bead_id).is_ok())
                    && hold.is_none_or(|k| r.holds.iter().any(|h| h.as_str() == k))
                    && (!express || r.express)
                    && repo.is_none_or(|x| lc.repo_of(&r.bead_id) == x)
                    && (!live || !r.state.is_terminal())
            })
            .map(|r| row_json(&self.world, &lc, r, !bare))
            .collect();
        Ok(Value::Array(rows).to_string())
    }

    fn batches(&self, args: &[&str]) -> Result<String, String> {
        const SHOWN: usize = 8;
        let window = flag(args, "--window")
            .map(|w| w.parse::<u64>().map_err(|e| format!("--window {w:?}: {e}")))
            .transpose()?;
        let lc = self.world.lc();
        let now = self.world.now();
        let mut rounds: Vec<&crate::loopworld::Round> = lc
            .rounds_log
            .iter()
            .filter(|r| window.is_none_or(|w| !r.ended() || r.opened_ms + w * 1000 >= now))
            .collect();
        rounds.sort_by(|a, b| (b.opened_ms, &b.id).cmp(&(a.opened_ms, &a.id)));
        if window.is_none() {
            rounds.truncate(SHOWN);
        }
        Ok(Value::Array(
            rounds
                .into_iter()
                .map(|r| {
                    json!({
                        "batch_id": r.id,
                        "repo": r.repo,
                        "state": r.state,
                        "parent": null,
                        "pr": r.pr,
                        "reason": null,
                        "pass": "1",
                        "phase": null,
                        "progress": null,
                        "opened_at": (r.opened_ms / 1000).to_string(),
                        "version": "1",
                        "head": r.head,
                        "base": BASE,
                        "run": null,
                        "members": r.members.iter().map(|(id, tip)| json!({
                            "batch_id": r.id, "bead_id": id, "outcome": null, "tip": tip
                        })).collect::<Vec<_>>(),
                        "ejected": [],
                        "phase_since": null,
                        "last_pass": null,
                        "passes": [],
                        "last_at": null,
                    })
                })
                .collect(),
        )
        .to_string())
    }

    fn claimable(&self) -> String {
        let lc = self.world.lc();
        let beads: Vec<Value> = lc
            .rows
            .values()
            .filter(|r| matches!(r.state, BeadState::Ready | BeadState::Rework))
            .map(|r| {
                let stack = lc.stack_for(&self.world.script, &r.bead_id);
                let claimable = stack.is_some();
                json!({
                    "bead_id": r.bead_id,
                    "verdict": if claimable { "claimable" } else { "blocked" },
                    "blocker": null,
                    "runes": if claimable { vec![RUNE] } else { vec![] },
                    "missing": [],
                    "depth": stack.as_ref().map_or(0, |s| u32::from(!s.is_empty())),
                    "stack": stack.unwrap_or_default(),
                    "gates": {},
                    "row": row_json(&self.world, &lc, r, false),
                    "content": null,
                })
            })
            .collect();
        json!({ "rev": lc.history.len(), "cannot_tell": 0, "content_error": null, "beads": beads })
            .to_string()
    }

    fn event_seq(&self, args: &[&str]) -> Result<String, String> {
        let lc = self.world.lc();
        let head = lc.history.len();
        if args == ["--head"] {
            return Ok(json!({ "seq": head, "keys": [] }).to_string());
        }
        let number = |name: &str, default: usize| -> Result<usize, String> {
            flag(args, name).map_or(Ok(default), |v| {
                v.parse()
                    .map_err(|e| format!("event-seq {name} {v:?}: {e}"))
            })
        };
        let since = number("--since", 0)?;
        let through = number("--through", head)?.min(head);
        let keys: std::collections::BTreeSet<&str> = lc
            .history
            .iter()
            .enumerate()
            .filter(|(i, _)| *i >= since && *i < through)
            .map(|(_, (_, id, _, _))| id.as_str())
            .collect();
        Ok(json!({ "seq": through, "keys": keys }).to_string())
    }

    fn open_effects(&self) -> Result<String, String> {
        let boot = self.journal.boot().map_err(|e| e.0)?;
        serde_json::to_string(&boot.effects).map_err(|e| e.to_string())
    }

    fn rc_list(&self, body: &str) -> Result<String, String> {
        let asked: Value =
            serde_json::from_str(body).map_err(|e| format!("rc list --json {body:?}: {e}"))?;
        if asked["prefixes"] != json!(["batches/"]) || asked["selector"] != json!("everything") {
            return Err(format!("rc list of {body} is not modelled"));
        }
        let lc = self.world.lc();
        let items: Vec<Value> = lc
            .rounds_log
            .iter()
            .filter(|r| !r.ended())
            .enumerate()
            .map(|(created, r)| {
                let mut round = serde_json::Map::new();
                round.insert("version".into(), "1".into());
                round.insert("owner".into(), "batcher".into());
                round.insert("opened".into(), (r.opened_ms / 1000).to_string().into());
                round.insert("head".into(), r.head.clone().into());
                round.insert(
                    "members".into(),
                    r.members
                        .iter()
                        .map(|(id, tip)| format!("{id}:{tip}"))
                        .collect::<Vec<_>>()
                        .join(" ")
                        .into(),
                );
                if r.forge {
                    round.insert(tasks_landing::queue_step::FORGE_PHASE.into(), "open".into());
                    if let Some(pr) = r.pr {
                        round.insert("pr".into(), pr.to_string().into());
                    }
                }
                json!({
                    "key": format!("batches/{}/{}", r.repo, r.id),
                    "create_rev": { "main": created },
                    "value": { "data": { "batch_id": r.id, "repo": r.repo, "round": round } },
                })
            })
            .collect();
        Ok(json!({ "ok": { "items": items } }).to_string())
    }

    fn history(&self, key: &str) -> Result<String, String> {
        if self.world.lc().rows.contains_key(key) {
            return Err(format!(
                "the history of {key} is not modelled: the world records only its state moves"
            ));
        }
        Ok("[]".into())
    }

    fn content_list(&self, args: &[&str]) -> Result<String, String> {
        if let Some(other) = args.iter().enumerate().find_map(|(i, a)| {
            let value_of = |f: &str| i > 0 && args[i - 1] == f;
            let known = matches!(
                *a,
                "--all" | "--brief" | "--json" | "--limit" | "--id" | "--label-any" | "--parent"
            ) || value_of("--limit")
                || value_of("--parent")
                || value_of("--id")
                || value_of("--label-any");
            (!known).then_some(*a)
        }) {
            return Err(format!("content list {other} is not modelled"));
        }
        let lc = self.world.lc();
        if flag(args, "--parent").is_some() {
            return Ok("[]".into());
        }
        match (flag(args, "--id"), flag(args, "--label-any")) {
            (Some(ids), None) => Ok(Value::Array(
                ids.split(',')
                    .filter(|id| lc.items.contains_key(*id))
                    .map(|id| json!({ "id": id }))
                    .collect(),
            )
            .to_string()),
            (None, Some(_)) => Ok("[]".into()),
            (None, None) if args == ["--limit", "0", "--brief", "--json"] => Ok(Value::Array(
                lc.items
                    .iter()
                    .map(|(id, title)| {
                        json!({ "id": id, "title": title, "status": "open", "issue_type": "task", "labels": [] })
                    })
                    .collect(),
            )
            .to_string()),
            _ => Err("content list of every bead is not modelled".into()),
        }
    }

    /// The world keeps no ask rows, so it answers only while no bead is held on an ask.
    fn open_asks(&self) -> Result<String, String> {
        let held = self
            .world
            .lc()
            .rows
            .values()
            .filter(|r| r.holds.iter().any(|&h| h == HoldKind::Ask))
            .count();
        if held > 0 {
            return Err(format!("the asks of {held} beads held on one are not modelled"));
        }
        Ok("[]".into())
    }

    /// The world records refusals as text only, so it answers the tally only while it has none.
    fn ops_refusals(&self, window: &str) -> Result<String, String> {
        if !window.parse::<u64>().is_ok_and(|w| (1..=86_400).contains(&w)) {
            return Err(format!("ops-refusals {window} is not modelled"));
        }
        let refused = self.world.lc().refused.len();
        if refused > 0 {
            return Err(format!("the classes of {refused} refusals are not modelled"));
        }
        Ok(json!({ "now": self.world.now() / 1000, "classes": [] }).to_string())
    }

    /// A bead in delivery that no open round names. The world keeps no record of the rounds a
    /// requeue would spare, so it names none.
    fn requeue_orphans(&self) -> Result<String, String> {
        let lc = self.world.lc();
        let orphans: Vec<&str> = lc
            .rows
            .values()
            .filter(|r| r.state == BeadState::InDelivery)
            .filter(|r| {
                !lc.rounds_log
                    .iter()
                    .any(|round| !round.ended() && round.members.iter().any(|(id, _)| *id == r.bead_id))
            })
            .map(|r| r.bead_id.as_str())
            .collect();
        Ok(json!({ "orphans": orphans, "repos": {} }).to_string())
    }

    fn plan_items(&self, args: &[&str]) -> Result<String, String> {
        if args == ["--type", "epic", "--open"] {
            return Ok(json!({ "items": [] }).to_string());
        }
        if args == ["--external-prefix", "github", "--full"] {
            return Ok(json!({ "items": [] }).to_string());
        }
        Err(format!("plan items {args:?} is not modelled"))
    }

    fn plan_edges(&self, args: &[&str]) -> Result<String, String> {
        let (Some(ids), true) = (flag(args, "--ids"), has(args, "--dependents")) else {
            return Err(format!("plan edges {args:?} is not modelled"));
        };
        let edges: Vec<Value> = self
            .world
            .script
            .beads
            .iter()
            .flat_map(|b| {
                b.blocks
                    .iter()
                    .filter(|&on| ids.split(',').any(|i| i == on))
                    .map(|on| json!({ "issue_id": b.id, "depends_on_id": on, "type": "blocks" }))
            })
            .collect();
        Ok(json!({ "edges": edges }).to_string())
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
                    let argv = argv
                        .iter()
                        .map(|a| match a {
                            Arg::Text(t) => Ok(t.as_str()),
                            Arg::Carried { pointer, .. } => {
                                Err(format!("{pointer} reached the world unresolved"))
                            }
                        })
                        .collect::<Result<Vec<_>, _>>()
                        .map_err(|why| self.refuse(task, fact, why))?;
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

fn has(args: &[&str], name: &str) -> bool {
    for a in args {
        if *a == name {
            return true;
        }
    }
    false
}

/// The value after `name` in `args`.
fn flag<'a>(args: &[&'a str], name: &str) -> Option<&'a str> {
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

/// A row as `list` prints it: numbers as text, the hold set and the stack as SQL JSON.
fn row_json(w: &World, lc: &Lc, r: &LifecycleRow, with_view: bool) -> Value {
    let text = |v: Option<&str>| v.map_or(Value::Null, |s| Value::String(s.into()));
    let number = |v: Option<i64>| v.map_or(Value::Null, |n| Value::String(n.to_string()));
    let blocked_by: Vec<&String> = w
        .bead(&r.bead_id)
        .map(|b| b.blocks.iter().collect())
        .unwrap_or_default();
    let blocking: Vec<&&String> = blocked_by
        .iter()
        .filter(|b| {
            lc.rows
                .get(b.as_str())
                .is_none_or(|x| !x.state.is_terminal())
        })
        .collect();
    let view = match (with_view, r.state) {
        (true, BeadState::Ready | BeadState::Rework) => {
            let claimable = lc.stack_for(&w.script, &r.bead_id).is_some();
            json!({
                "verdict": if claimable { "claimable" } else { "blocked" },
                "blocker": null,
                "runes": if claimable { vec![RUNE] } else { vec![] },
                "missing": [],
            })
        }
        _ => Value::Null,
    };
    json!({
        "bead_id": r.bead_id,
        "state": r.state.as_str(),
        "tip": text(r.tip.as_deref()),
        "holder": text(r.holder.as_deref()),
        "persona": text(r.persona.as_deref()),
        "lease_until": number(r.lease_until),
        "holds": sql_json(&Value::Array(
            r.holds.iter().map(|h| Value::String(h.as_str().into())).collect()
        )),
        "reason": text(r.reason.as_deref()),
        "updated_at": number(Some(r.since.unwrap_or(0))),
        "version": number(Some(r.version as i64)),
        "stack": sql_json(&Value::Object(
            r.stack.iter().map(|(k, v)| (k.clone(), Value::String(v.clone()))).collect()
        )),
        "stack_depth": number(Some(i64::from(r.stack_depth))),
        "since": number(r.since),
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
        "claim_view": view,
        "claim": null,
        "carried_by": null,
        "manual_hold": null,
        "takeover": null,
        "red_deny": text(r.red_deny.as_deref()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::loopworld::{parse, run_with_fixtures, Fixture};
    use runtime::{
        Command, Ctx, Event, EventKind, EventKindTag, Handler, Projection, Registration,
    };

    const TICK: EventKindTag = "fixture.tick";

    type Seen = Arc<Mutex<Vec<(String, Result<String, String>)>>>;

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

    fn fixture(name: &'static str, fact: &'static str, argv: &[&str], seen: &Seen) -> Fixture {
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

    fn script() -> crate::loopworld::Script {
        parse("driver = \"loop\"\nuntil = 120000\n[[bead]]\nid = \"sp-a\"\nsubmits = [1000]\n")
            .expect("a scenario")
    }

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
        let source = include_str!("storefacts.rs");
        let code = source.split("#[cfg(test)]").next().unwrap_or_default();
        assert!(!code.contains("first-reader") && !code.contains("second-reader"));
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

    #[test_id(tdqonkq)]
    #[test]
    fn the_world_answers_empty_only_for_what_it_has_none_of_and_refuses_the_rest_of_the_same_verbs()
    {
        let seen = Seen::default();
        let tasks = vec![
            fixture(
                "epics",
                "list",
                &["plan", "items", "--type", "epic", "--open"],
                &seen,
            ),
            fixture(
                "asks",
                "list",
                &[
                    "content",
                    "list",
                    "--limit",
                    "0",
                    "--json",
                    "--label-any",
                    "ask",
                ],
                &seen,
            ),
            fixture(
                "tasks",
                "list",
                &["plan", "items", "--type", "task", "--open"],
                &seen,
            ),
            fixture("mends", "list", &["mend-watch", "--times"], &seen),
            fixture("open_asks", "list", &["list-asks", "--state", "OPEN"], &seen),
            fixture("mends_seen", "list", &["mend-watch", "--seen", "f"], &seen),
            fixture("refusals", "list", &["ops-refusals", "86400"], &seen),
            fixture("fortnight", "list", &["ops-refusals", "1209600"], &seen),
            fixture("grants", "list", &["writer-grants"], &seen),
            fixture("orphans", "list", &["requeue-orphans", "--actor", "reconciler"], &seen),
            fixture("orphans_applied", "list", &["requeue-orphans", "--actor", "reconciler", "--apply"], &seen),
            fixture("beads", "beads", &["content", "list", "--limit", "0", "--brief", "--json"], &seen),
            fixture("closeouts", "list", &["gh-closeout", "pending"], &seen),
            fixture("closeout_shown", "list", &["gh-closeout", "show", "b"], &seen),
        ];
        run_with_fixtures(7, script(), tasks, |d, _| d).expect("the run");
        let told = seen.lock().unwrap().clone();
        let by = |who: &str| told.iter().find(|(n, _)| n == who).expect(who).1.clone();
        assert_eq!(by("epics"), Ok("{\"items\":[]}".to_string()));
        assert_eq!(by("asks"), Ok("[]".to_string()));
        assert!(by("tasks").is_err_and(|why| why.contains("not modelled")));
        assert_eq!(by("mends"), Ok(String::new()));
        assert_eq!(by("open_asks"), Ok("[]".to_string()));
        assert!(by("mends_seen").is_err_and(|why| why.contains("not modelled")));
        assert!(by("refusals").is_ok_and(|a| a.contains("\"classes\":[]")));
        assert!(by("fortnight").is_err_and(|why| why.contains("not modelled")));
        assert!(by("grants").is_ok_and(|a| a.contains("\"checked_at\":null")));
        assert_eq!(by("orphans"), Ok(r#"{"orphans":[],"repos":{}}"#.to_string()));
        assert!(by("orphans_applied").is_err_and(|why| why.contains("not modelled")));
        assert!(by("beads").is_ok_and(|a| a.starts_with('[') && !a.contains("\"labels\":[\"")));
        assert_eq!(by("closeouts"), Ok("[]".to_string()));
        assert!(by("closeout_shown").is_err_and(|why| why.contains("not modelled")));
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
