//! SKULD DRAFTS: a Skuld request that is DONE and holds a draft neither filed nor declined is one
//! retained condition on `watch/skuld-drafts/<request>` until none is unfiled. A look reads what
//! moved in the store, the states of those requests and the ones already held, and the content
//! of each that is DONE; the decision over what it read is `settle`. The first look takes the
//! head as its baseline, so a request that was DONE before the task ran is not raised.

use std::collections::BTreeSet;

use conditions::{resend, Change, Standing, Watching};
use decider::{
    store_argv, Arg, Ask, Asked, Decider, Decision, Effect, Event, Facts, Input, Outcome, Request,
    Row, Values, PUBLISH, STORE_CALL,
};
use drafts::{draft_dispositions, unjudged, Called, Disposition};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const NAME: &str = "skuld-drafts";
const LABEL_KEY: &str = "SPIRA_SKULD_LABEL";
const DEADLINE_KEY: &str = "SPIRA_STEWARD_DEADLINE_SECS";
/// The shortest gap between looks, and the wait before one that did not finish is made again.
pub const CADENCE_MS: u64 = 60_000;
const SHOW_DEADLINE_MS: u64 = 10_000;
const HEAD: &str = "head";
const MOVED: &str = "moved";
const STATES: &str = "states";
/// The most revisions one read of what moved covers, as the store's other readers take.
pub const EVENT_SEQ_SPAN: u64 = 10_000;
/// The most states one read asks for.
pub const ROUND: usize = 100;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub label: String,
    pub steward_deadline_secs: u64,
}

/// A DONE request with the label, read: what its drafts came to.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Req {
    pub id: String,
    pub title: String,
    pub priority: u8,
    pub drafts: usize,
    pub unfiled: usize,
    /// Set while a dispatched steward pass owes verdicts.
    pub steward: Option<Owed>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Owed {
    pub pass: String,
    pub drafts: usize,
    pub due_ms: u64,
}

/// A look under way: the revision it reads to, the candidates not yet read, the ones whose states
/// are read now, the content asked for and not yet answered, and what it has read.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Look {
    pub to: u64,
    pub todo: Vec<String>,
    pub round: Vec<String>,
    pub read: bool,
    pub asked: Vec<String>,
    pub requests: Vec<Req>,
    /// Candidates whose read failed: a held one stays held.
    pub unreadable: Vec<String>,
}

/// The store revision read through (`None` before the baseline), what is held, the arguments of
/// the next reads, and the look under way.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub through: Option<u64>,
    pub watch: Watching,
    pub since: String,
    pub until: String,
    pub ids: String,
    pub look: Option<Look>,
}

impl Carry {
    /// A carry journaled before its reads were kept: its reads would settle to their defaults.
    fn lacks_reads(&self) -> bool {
        self.through.is_some() && (self.since.is_empty() || self.until.is_empty())
    }

    fn with_reads(mut self) -> Carry {
        self.since = self.through.unwrap_or(0).to_string();
        self.until = self
            .through
            .map_or(0, |t| t.saturating_add(EVENT_SEQ_SPAN))
            .to_string();
        self
    }
}

pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        let text = |words: &[&str]| words.iter().map(|w| Arg::text(w)).collect::<Vec<_>>();
        let mut moved = text(&["event-seq", "--since"]);
        moved.push(Arg::carried("/since", "0")); // not a path: a JSON pointer into the carry
        moved.push(Arg::text("--through"));
        moved.push(Arg::carried("/until", "0")); // not a path: a JSON pointer into the carry
        let mut states = text(&["list", "--bare", "--ids"]);
        states.push(Arg::carried("/ids", "")); // not a path: a JSON pointer into the carry
        Decide {
            asks: vec![
                Ask::read(HEAD, text(&["event-seq", "--head"])),
                Ask::read(MOVED, moved),
                Ask::read(STATES, states),
            ],
        }
    }
}

/// The title as the line shows it: a bare priority word in it would be read as the line's level.
fn plain(title: &str) -> String {
    title
        .split_whitespace()
        .map(|w| {
            if matches!(w, "P0" | "P1" | "P2" | "P3") {
                "P-"
            } else {
                w
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn line(r: &Req, now_ms: u64) -> String {
    let (id, title, n) = (&r.id, plain(&r.title), r.priority);
    if let Some(owed) = &r.steward {
        let (waiting, pass) = (owed.drafts, &owed.pass);
        return if now_ms >= owed.due_ms {
            format!("Skuld request {id} \"{title}\" P{n} — OVERDUE: no steward verdict on {waiting} draft(s) by the pass's deadline (pass {pass}); they stay unfileable")
        } else {
            format!("Skuld request {id} \"{title}\" P{n} — {waiting} draft(s) await the steward's verdict (pass {pass}); file after it")
        };
    }
    format!(
        "Skuld request {id} \"{title}\" P{n} — {} drafts, {} unfiled — drafts: work read {id}; file each in order: bead.sh file \"<title>\" --for builder --repo <repo> --priority {n} --body-file <its body> --drafted-by {id} [--depends-on <id>]...; decline one: bead.sh decline-draft --request {id} --title \"<title>\" --reason \"<why>\"",
        r.drafts, r.unfiled
    )
}

/// `event-seq`'s answer: the revision read through, and the keys that moved.
fn seq(fact: &str, printed: &str) -> Result<(u64, Vec<String>), String> {
    let seen: Value = serde_json::from_str(printed).map_err(|e| format!("{fact} unparsed: {e}"))?;
    let through = seen["seq"]
        .as_u64()
        .ok_or_else(|| format!("{fact}: no seq"))?;
    let keys = seen["keys"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|k| k.as_str().map(str::to_string))
        .collect();
    Ok((through, keys))
}

/// The ids whose state, as `list --bare` prints it, leads with the capitals `DONE`.
fn done(printed: &str) -> Result<BTreeSet<String>, String> {
    let rows: Vec<Value> =
        serde_json::from_str(printed).map_err(|e| format!("{STATES} unparsed: {e}"))?;
    Ok(rows
        .iter()
        .filter(|r| {
            let state = r["state"].as_str().unwrap_or("");
            state
                .chars()
                .take_while(char::is_ascii_uppercase)
                .collect::<String>()
                == "DONE"
        })
        .filter_map(|r| r["bead_id"].as_str().map(str::to_string))
        .collect())
}

fn show(id: &str) -> Effect {
    Effect::Probe(Request::store_call(
        &format!("{NAME}:show:{id}"),
        &["content", "show", id, "--json"],
        SHOW_DEADLINE_MS,
    ))
}

/// What `content show --json` printed for the request `id`: its drafts as they stand, or nothing
/// when it does not carry the label.
fn read(id: &str, printed: &str, config: &Config) -> Result<Option<Req>, String> {
    let at = printed.find(['[', '{']).ok_or("no JSON")?;
    let row = match serde_json::from_str::<Value>(&printed[at..]).map_err(|e| e.to_string())? {
        Value::Array(a) => a.into_iter().next().ok_or("empty")?,
        o => o,
    };
    let labelled = row["labels"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|l| l.as_str() == Some(config.label.as_str()));
    if !labelled {
        return Ok(None);
    }
    let notes = row["notes"].as_str().unwrap_or("");
    let metadata = row["metadata"].as_object().cloned().unwrap_or_default();
    let all = draft_dispositions(notes, &metadata);
    let unfiled = all
        .iter()
        .filter(|(_, d)| matches!(d, Disposition::Unfiled))
        .count();
    let steward = Called::recorded(&metadata).and_then(|called| {
        let waiting = unjudged(notes, &metadata).len();
        (waiting > 0).then(|| Owed {
            pass: called.pass,
            drafts: waiting,
            due_ms: (called.ready.max(0) as u64 + config.steward_deadline_secs) * 1000,
        })
    });
    Ok(Some(Req {
        id: id.to_string(),
        title: row["title"].as_str().unwrap_or("").to_string(),
        priority: row["priority"].as_u64().map_or(2, |p| p.min(3) as u8),
        drafts: all.len(),
        unfiled,
        steward,
    }))
}

impl Decide {
    fn unchanged(carry: &Carry, next_wake_ms: Option<u64>) -> Decision<Carry> {
        Decision {
            effects: vec![],
            carry: carry.clone(),
            next_wake_ms,
        }
    }

    /// The carry `next` after `carry`, kept in memory: a journaled write would move the head the
    /// next look reads.
    fn kept(
        carry: &Carry,
        next: Carry,
        mut effects: Vec<Effect>,
        wake: Option<u64>,
    ) -> Decision<Carry> {
        if next != *carry {
            effects.push(Effect::CarryUnjournaled);
        }
        Decision {
            effects,
            carry: next,
            next_wake_ms: wake,
        }
    }

    /// A read the scheduler could not make: a carry that lacks the arguments of its reads is made
    /// whole and asked again at once, any other failure after the cadence.
    fn unread(input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let carry = input.carried;
        let whole = Carry {
            ids: carry
                .look
                .as_ref()
                .map_or_else(String::new, |l| l.round.join(",")),
            ..carry.clone().with_reads()
        };
        if whole != *carry {
            return Self::kept(carry, whole, vec![], Some(input.now_ms));
        }
        Self::unchanged(carry, Some(input.now_ms + CADENCE_MS))
    }

    /// The look moved on to its next round of states, or ended.
    fn next_round(
        input: &Input<'_, Carry, Config>,
        look: Look,
        effects: Vec<Effect>,
    ) -> Decision<Carry> {
        let carry = input.carried;
        if look.todo.is_empty() {
            return Self::settle(input, look, effects);
        }
        let mut look = look;
        let at = look.todo.len().min(ROUND);
        look.round = look.todo.drain(..at).collect();
        look.read = false;
        let next = Carry {
            ids: look.round.join(","),
            look: Some(look),
            ..carry.clone()
        };
        Self::kept(carry, next, effects, Some(input.now_ms))
    }

    /// What the finished look decides: the conditions held, the revision, and the next wake.
    fn settle(
        input: &Input<'_, Carry, Config>,
        look: Look,
        mut effects: Vec<Effect>,
    ) -> Decision<Carry> {
        let (carry, now) = (input.carried, input.now_ms);
        let mut standing: Vec<Standing> = look
            .requests
            .iter()
            .filter(|r| r.unfiled > 0)
            .map(|r| Standing {
                id: r.id.clone(),
                subject: r.id.clone(),
                line: line(r, now),
            })
            .collect();
        standing.extend(
            look.unreadable
                .iter()
                .filter_map(|id| carry.watch.find(id, id).cloned()),
        );
        let blind = look
            .unreadable
            .iter()
            .any(|id| carry.watch.find(id, id).is_none());
        let mut next = Carry {
            through: if blind {
                carry.through
            } else {
                carry.through.max(Some(look.to))
            },
            ids: String::new(),
            look: None,
            ..carry.clone()
        }
        .with_reads();
        let change: Option<Change> = next.watch.pass(NAME, standing, now);
        effects.extend(change.map(Effect::Publish));
        let full = carry
            .through
            .is_some_and(|from| look.to == from.saturating_add(EVENT_SEQ_SPAN));
        let deadline = look
            .requests
            .iter()
            .filter_map(|r| r.steward.as_ref())
            .map(|o| o.due_ms)
            .filter(|at| *at > now)
            .min();
        let retry = (blind || full).then_some(now + CADENCE_MS);
        let wake = [deadline, retry].into_iter().flatten().min();
        if next.watch != carry.watch {
            return Decision {
                effects,
                carry: next,
                next_wake_ms: wake,
            };
        }
        Self::kept(carry, next, effects, wake)
    }

    fn woke(input: &Input<'_, Carry, Config>, facts: &Facts) -> Result<Decision<Carry>, String> {
        let carry = input.carried;
        if let Some(look) = &carry.look {
            if look.read || !look.asked.is_empty() {
                return Ok(Self::unchanged(carry, None));
            }
            let states = done(facts.read(STATES)?)?;
            let mut look = look.clone();
            look.read = true;
            look.asked = look
                .round
                .iter()
                .filter(|id| states.contains(*id))
                .cloned()
                .collect();
            let asks: Vec<Effect> = look.asked.iter().map(|id| show(id)).collect();
            if asks.is_empty() {
                return Ok(Self::next_round(input, look, vec![]));
            }
            let next = Carry {
                look: Some(look),
                ..carry.clone()
            };
            return Ok(Self::kept(carry, next, asks, None));
        }
        let Some(from) = carry.through else {
            let (head, _) = seq(HEAD, facts.read(HEAD)?)?;
            let next = Carry {
                through: Some(head),
                ..carry.clone()
            }
            .with_reads();
            return Ok(Decision {
                effects: vec![],
                carry: next,
                next_wake_ms: None,
            });
        };
        let (to, keys) = seq(MOVED, facts.read(MOVED)?)?;
        if to < from {
            return Ok(Self::unchanged(carry, None));
        }
        let candidates: BTreeSet<String> = keys
            .into_iter()
            .chain(carry.watch.held.iter().map(|h| h.id.clone()))
            .collect();
        let look = Look {
            to,
            todo: candidates.into_iter().collect(),
            ..Look::default()
        };
        Ok(Self::next_round(input, look, vec![]))
    }

    /// The step after the store answered the content of `id`.
    fn answered(input: &Input<'_, Carry, Config>, id: &str, outcome: &Outcome) -> Decision<Carry> {
        let carry = input.carried;
        let Some(look) = carry
            .look
            .as_ref()
            .filter(|l| l.asked.iter().any(|a| a == id))
        else {
            return Self::unchanged(carry, None);
        };
        let mut look = look.clone();
        look.asked.retain(|a| a != id);
        let read = match outcome {
            Outcome::Succeeded(printed) => read(id, printed, input.config),
            Outcome::Failed(why) => Err(why.clone()),
            Outcome::TimedOut { .. } => Err("timed out".to_string()),
            Outcome::Shadowed => Err("not run".to_string()),
        };
        match read {
            Ok(Some(req)) => look.requests.push(req),
            Ok(None) => {}
            Err(_) => look.unreadable.push(id.to_string()),
        }
        if look.asked.is_empty() {
            return Self::next_round(input, look, vec![]);
        }
        let next = Carry {
            look: Some(look),
            ..carry.clone()
        };
        Self::kept(carry, next, vec![], None)
    }

    fn lost_publish(carry: &Carry, asked: &Asked) -> Option<Change> {
        let lost: Change = serde_json::from_str(&asked.input).ok()?;
        resend(&lost, &carry.watch.published)
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    const ROWS: &'static [Row] = &[
        Row::Field("through"),
        Row::Field("watch"),
        Row::Field("since"),
        Row::Field("until"),
        Row::Field("ids"),
        Row::Field("look"),
    ];

    fn min_gap_ms(_: &Config) -> u64 {
        CADENCE_MS
    }

    fn configure(values: &Values) -> Result<Config, String> {
        let label = values.get(LABEL_KEY)?.trim().to_string();
        if label.is_empty() {
            return Err(format!("{LABEL_KEY} is not set"));
        }
        let raw = values.get(DEADLINE_KEY)?;
        let steward_deadline_secs = raw
            .trim()
            .parse::<u64>()
            .map_err(|_| format!("{DEADLINE_KEY} must be a number of seconds, got {raw:?}"))?;
        Ok(Config {
            label,
            steward_deadline_secs,
        })
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let carry = input.carried;
        match input.event {
            Event::Woke if carry.lacks_reads() => Self::unread(input),
            Event::Woke => input
                .facts
                .map_err(str::to_string)
                .and_then(|facts| Self::woke(input, facts))
                .unwrap_or_else(|_| Self::unread(input)),
            Event::Answered {
                asked,
                outcome:
                    Outcome::TimedOut {
                        lost_at_restart: true,
                    },
            } if asked.name == PUBLISH => Decision {
                effects: Self::lost_publish(carry, asked)
                    .map(Effect::Publish)
                    .into_iter()
                    .collect(),
                carry: carry.clone(),
                next_wake_ms: None,
            },
            Event::Answered { asked, outcome } if asked.name == STORE_CALL => {
                match store_argv(&asked.input).as_deref() {
                    Some([content, show, id, ..]) if content == "content" && show == "show" => {
                        Self::answered(input, id, outcome)
                    }
                    _ => Self::unchanged(carry, None),
                }
            }
            Event::Answered { .. } | Event::Heard { .. } => Self::unchanged(carry, None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use drafts::{draft_key, DraftMark};
    use std::collections::BTreeMap;

    const NOW: u64 = 1_000_000;

    fn config() -> Config {
        Config {
            label: "skuld".into(),
            steward_deadline_secs: 600,
        }
    }

    /// What the store holds: each id's state, and what `content show` prints for it.
    #[derive(Default)]
    struct World {
        states: BTreeMap<String, String>,
        shown: BTreeMap<String, Result<String, String>>,
    }

    impl World {
        fn with(mut self, id: &str, state: &str, shown: Result<String, &str>) -> World {
            self.states.insert(id.into(), state.into());
            self.shown.insert(id.into(), shown.map_err(str::to_string));
            self
        }
    }

    fn content(labels: &[&str], notes: &str, metadata: Value) -> String {
        serde_json::json!([{"title": "Plan P1 work", "priority": 2, "labels": labels, "notes": notes, "metadata": metadata}]).to_string()
    }

    /// A request with one draft per title, those in `filed` filed.
    fn request(titles: &[&str], filed: &[&str]) -> String {
        let notes: String = titles.iter().map(|t| format!("### Draft: {t}\n\nthe text\n\n")).collect();
        let metadata: serde_json::Map<String, Value> = filed
            .iter()
            .map(|t| (draft_key(DraftMark::Filed, t), Value::from("sp-new")))
            .collect();
        content(&["skuld"], &notes, Value::Object(metadata))
    }

    fn facts(carry: &Carry, to: u64, keys: &[&str], world: &World) -> Facts {
        let states: Vec<Value> = carry
            .ids
            .split(',')
            .filter(|id| !id.is_empty())
            .filter_map(|id| Some(serde_json::json!({"bead_id": id, "state": world.states.get(id)?})))
            .collect();
        Facts {
            reads: [
                (HEAD.to_string(), format!(r#"{{"seq":{to},"keys":[]}}"#)),
                (
                    MOVED.to_string(),
                    serde_json::json!({"seq": to, "keys": keys}).to_string(),
                ),
                (STATES.to_string(), Value::from(states).to_string()),
            ]
            .into(),
            ..Facts::default()
        }
    }

    fn turn(event: &Event, facts: Result<&Facts, &str>, carried: &Carry, now_ms: u64) -> Decision<Carry> {
        Decide::default().decide(&Input {
            event,
            now_ms,
            facts,
            delivered: &[],
            carried,
            config: &config(),
        })
    }

    fn shown_of(d: &Decision<Carry>) -> Vec<String> {
        d.effects
            .iter()
            .filter_map(|e| match e {
                Effect::Probe(r) => store_argv(&r.input).map(|a| a[2].clone()),
                _ => None,
            })
            .collect()
    }

    /// The turns of one look from the carry `from`, until it ends: the reads of what moved, of the
    /// states, and each answer of `content show`. The last decision is returned.
    fn look(from: &Carry, to: u64, keys: &[&str], world: &World, now: u64) -> Decision<Carry> {
        let mut d = turn(&Event::Woke, Ok(&facts(from, to, keys, world)), from, now);
        for _ in 0..50 {
            let Some(under_way) = d.carry.look.clone() else {
                return d;
            };
            let asked = shown_of(&d);
            if asked.is_empty() {
                let f = facts(&d.carry, to, keys, world);
                d = turn(&Event::Woke, Ok(&f), &d.carry, now);
                continue;
            }
            assert_eq!(under_way.asked, asked);
            for id in asked {
                let outcome = match &world.shown[&id] {
                    Ok(printed) => Outcome::Succeeded(printed.clone()),
                    Err(why) => Outcome::Failed(why.clone()),
                };
                let event = Event::Answered {
                    asked: Asked {
                        name: STORE_CALL.into(),
                        input: serde_json::json!({"argv": ["content", "show", id, "--json"]}).to_string(),
                    },
                    outcome,
                };
                d = turn(&event, Err("not asked"), &d.carry, now);
            }
        }
        panic!("the look does not end: {:?}", d.carry);
    }

    fn at(through: u64) -> Carry {
        Carry {
            through: Some(through),
            ..Carry::default()
        }
        .with_reads()
    }

    fn held(d: &Decision<Carry>) -> Vec<String> {
        d.carry.watch.held.iter().map(|h| h.id.clone()).collect()
    }

    fn published(d: &Decision<Carry>) -> Vec<Change> {
        d.effects
            .iter()
            .filter_map(|e| match e {
                Effect::Publish(c) => Some(c.clone()),
                _ => None,
            })
            .collect()
    }

    fn unjournaled(d: &Decision<Carry>) -> bool {
        d.effects.contains(&Effect::CarryUnjournaled)
    }

    fn holding(ids: &[&str], world: &World) -> Carry {
        let mut carry = at(40);
        let d = look(&carry, 40, ids, world, NOW);
        carry = d.carry;
        carry
    }

    #[test_id(twdx6ek)]
    #[test]
    fn with_no_revision_yet_the_head_is_the_baseline_and_journaled_and_nothing_is_held() {
        let world = World::default().with("sp-r", "DONE", Ok(request(&["A"], &[])));
        let d = turn(&Event::Woke, Ok(&facts(&Carry::default(), 100, &["sp-r"], &world)), &Carry::default(), NOW);
        assert_eq!(d.carry.through, Some(100));
        assert!(held(&d).is_empty() && published(&d).is_empty());
        assert!(!unjournaled(&d));
    }

    #[test_id(t37cwyk)]
    #[test]
    fn a_done_request_with_an_unfiled_draft_is_held_on_its_topic_and_journaled() {
        let world = World::default().with("sp-r", "DONE", Ok(request(&["A", "B"], &["B"])));
        let d = look(&at(40), 60, &["sp-r"], &world, NOW);
        assert_eq!(held(&d), ["sp-r"]);
        assert_eq!(d.carry.through, Some(60));
        let line = &d.carry.watch.held[0].line;
        assert!(line.contains("2 drafts, 1 unfiled")
                && line.contains("work read sp-r")
                && line.contains("bead.sh file \"<title>\" --for builder")
                && line.contains("--priority 2")
                && line.contains("--drafted-by sp-r")
                && !line.contains("skuld-file.sh"),
            "{line}"
        );
        assert_eq!(published(&d)[0].prefix, "watch/skuld-drafts");
        assert!(!unjournaled(&d));
        assert_eq!(d.carry.look, None);
    }

    #[test_id(t7g3n2j)]
    #[test]
    fn a_request_that_is_not_done_or_not_labelled_or_fully_filed_is_not_held() {
        let world = World::default()
            .with("sp-open", "OPEN", Ok(request(&["A"], &[])))
            .with("sp-plain", "DONE", Ok(content(&[], "### Draft: A\n\nx\n", Value::Null)))
            .with("sp-filed", "DONE", Ok(request(&["A"], &["A"])));
        let d = look(&at(40), 60, &["sp-open", "sp-plain", "sp-filed"], &world, NOW);
        assert!(held(&d).is_empty() && published(&d).is_empty());
        assert_eq!(d.carry.through, Some(60));
        assert!(unjournaled(&d), "a revision that moved alone is kept in memory");
    }

    #[test_id(t5p4446)]
    #[test]
    fn a_held_request_whose_drafts_are_all_filed_or_declined_has_its_condition_cleared() {
        let held_world = World::default().with("sp-r", "DONE", Ok(request(&["A"], &[])));
        let carry = holding(&["sp-r"], &held_world);
        assert_eq!(carry.watch.held.len(), 1);
        let filed = World::default().with("sp-r", "DONE", Ok(request(&["A"], &["A"])));
        let d = look(&carry, 70, &["sp-r"], &filed, NOW + 1);
        assert!(held(&d).is_empty());
        assert_eq!(published(&d)[0].clear, ["sp-r"]);
        let declined = content(
            &["skuld"],
            "### Draft: A\n\nx\n",
            serde_json::json!({ draft_key(DraftMark::Declined, "A"): "not needed" }),
        );
        let d = look(&carry, 70, &[], &World::default().with("sp-r", "DONE", Ok(declined)), NOW + 1);
        assert!(held(&d).is_empty(), "a held request is read again though nothing moved for it");
    }

    #[test_id(tlonvbm)]
    #[test]
    fn a_request_that_is_held_is_read_again_whatever_moved_so_it_is_released_when_it_stops_being_done() {
        let carry = holding(&["sp-r"], &World::default().with("sp-r", "DONE", Ok(request(&["A"], &[]))));
        let reopened = World::default().with("sp-r", "REWORK", Ok(request(&["A"], &[])));
        let d = look(&carry, 70, &[], &reopened, NOW + 1);
        assert!(held(&d).is_empty() && !published(&d).is_empty());
    }

    fn owed(ready: &[i64], now: u64) -> Decision<Carry> {
        let mut world = World::default();
        let mut keys = vec![];
        for (n, ready) in ready.iter().enumerate() {
            let mut metadata = serde_json::Map::new();
            metadata.insert("steward_pass".into(), format!("p9@{ready}@x").into());
            let printed = content(&["skuld"], "### Draft: A\n\nx\n", Value::Object(metadata));
            world = world.with(&format!("sp-{n}"), "DONE", Ok(printed));
            keys.push(format!("sp-{n}"));
        }
        let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
        look(&at(40), 60, &keys, &world, now)
    }

    #[test_id(t6z4zh8)]
    #[test]
    fn a_line_says_drafts_await_the_steward_until_the_deadline_and_overdue_after_it() {
        let due = (1_000u64 + 600) * 1000;
        let before = owed(&[1_000], due - 1);
        assert!(before.carry.watch.held[0]
            .line
            .contains("await the steward's verdict (pass p9)"));
        let after = owed(&[1_000], due);
        assert!(after.carry.watch.held[0].line.contains("OVERDUE"));
    }

    #[test_id(tv7bi0h)]
    #[test]
    fn the_deadline_of_a_pass_that_is_owed_is_a_wake_of_its_own_and_the_earliest_wins() {
        let due = |ready: u64| (ready + 600) * 1000;
        let now = due(1_000) - 5_000;
        assert_eq!(owed(&[1_000], now).next_wake_ms, Some(due(1_000)));
        assert_eq!(owed(&[3_000, 1_000, 2_000], now).next_wake_ms, Some(due(1_000)));
        assert_eq!(owed(&[100, 1_000], now).next_wake_ms, Some(due(1_000)), "a deadline behind is no wake");
        assert_eq!(owed(&[1_000], due(1_000) + 1).next_wake_ms, None);
    }

    fn two(first: Result<String, &str>, second: Result<String, &str>) -> World {
        World::default().with("sp-a", "DONE", first).with("sp-b", "DONE", second)
    }

    #[test_id(t62m21p)]
    #[test]
    fn an_unreadable_request_that_was_held_stays_held_beside_a_readable_one_that_is_still_decided() {
        let both = two(Ok(request(&["A"], &[])), Ok(request(&["A"], &[])));
        let carry = holding(&["sp-a", "sp-b"], &both);
        let world = two(Err("store down"), Ok(request(&["A"], &["A"])));
        let d = look(&carry, 70, &[], &world, NOW + 1);
        assert_eq!(held(&d), ["sp-a"], "the unreadable stays and the filed one is released");
        assert_eq!(d.carry.through, Some(70), "the revision moves past what was held");
        assert_eq!(published(&d)[0].clear, ["sp-b"]);
    }

    #[test_id(tjd2xou)]
    #[test]
    fn an_unreadable_request_that_was_not_held_keeps_the_revision_beside_a_readable_one_that_is_still_decided() {
        let world = two(Err("store down"), Ok(request(&["A"], &[])));
        let d = look(&at(40), 70, &["sp-a", "sp-b"], &world, NOW);
        assert_eq!(held(&d), ["sp-b"]);
        assert_eq!(d.carry.through, Some(40), "the revision does not move past it");
        assert_eq!(d.next_wake_ms, Some(NOW + CADENCE_MS), "it is read again");
        assert!(!unjournaled(&d), "what is held changed");
    }

    #[test_id(tif1uam)]
    #[test]
    fn a_look_that_read_a_whole_slice_looks_again_after_a_cadence() {
        let world = World::default();
        let d = look(&at(40), 40 + EVENT_SEQ_SPAN, &[], &world, NOW);
        assert_eq!(d.carry.through, Some(40 + EVENT_SEQ_SPAN));
        assert_eq!(d.next_wake_ms, Some(NOW + CADENCE_MS));
        assert_eq!(look(&at(40), 60, &[], &world, NOW).next_wake_ms, None);
    }

    #[test_id(ts5b0gf)]
    #[test]
    fn a_look_that_failed_is_asked_again_after_a_cadence_and_moves_nothing() {
        let d = turn(&Event::Woke, Err("store down"), &at(40), NOW);
        assert_eq!(d.carry, at(40));
        assert_eq!(d.next_wake_ms, Some(NOW + CADENCE_MS));
        assert!(d.effects.is_empty());
        let mid = Carry {
            look: Some(Look {
                to: 60,
                round: vec!["sp-r".into()],
                ..Look::default()
            }),
            ids: "sp-r".into(),
            ..at(40)
        };
        let again = turn(&Event::Woke, Err("states unread"), &mid, NOW);
        assert_eq!((again.carry, again.next_wake_ms), (mid, Some(NOW + CADENCE_MS)));
    }

    #[test_id(tiqfo3p)]
    #[test]
    fn a_publish_lost_at_a_restart_is_said_again_when_still_owed_and_not_when_it_was_cleared() {
        let world = World::default().with("sp-r", "DONE", Ok(request(&["A"], &[])));
        let d = look(&at(40), 60, &["sp-r"], &world, NOW);
        let lost = published(&d).remove(0);
        let lost_event = |change: &Change| Event::Answered {
            asked: Asked {
                name: PUBLISH.into(),
                input: serde_json::to_string(change).unwrap(),
            },
            outcome: Outcome::TimedOut {
                lost_at_restart: true,
            },
        };
        let again = turn(&lost_event(&lost), Err("none"), &d.carry, NOW + 1);
        assert_eq!(published(&again).len(), 1);
        let cleared = look(&d.carry, 70, &[], &World::default().with("sp-r", "DONE", Ok(request(&["A"], &["A"]))), NOW + 2);
        let quiet = turn(&lost_event(&lost), Err("none"), &cleared.carry, NOW + 3);
        assert!(published(&quiet).is_empty());
    }

    #[test_id(t361whr)]
    #[test]
    fn more_candidates_than_one_round_are_read_a_round_at_a_time_and_the_look_ends_after_the_last() {
        let ids: Vec<String> = (0..ROUND + 5).map(|n| format!("sp-{n:03}")).collect();
        let mut world = World::default();
        for id in &ids {
            world = world.with(id, "OPEN", Ok(String::new()));
        }
        let keys: Vec<&str> = ids.iter().map(String::as_str).collect();
        let first = turn(&Event::Woke, Ok(&facts(&at(40), 60, &keys, &world)), &at(40), NOW);
        let under_way = first.carry.look.as_ref().expect("a look is under way");
        assert_eq!((under_way.round.len(), under_way.todo.len()), (ROUND, 5));
        assert_eq!(first.next_wake_ms, Some(NOW));
        let done = look(&at(40), 60, &keys, &world, NOW);
        assert_eq!(done.carry.through, Some(60));
        assert_eq!(done.carry.look, None);
    }

    #[test_id(ttg44hr)]
    #[test]
    fn a_carry_journaled_before_its_reads_were_kept_is_made_whole_in_memory_with_its_conditions() {
        let world = World::default().with("sp-r", "DONE", Ok(request(&["A"], &[])));
        let held = holding(&["sp-r"], &world);
        let main = format!(
            r#"{{"through":70,"watch":{}}}"#,
            serde_json::to_string(&held.watch).unwrap()
        );
        let old: Carry = serde_json::from_str(&main).unwrap();
        let d = turn(&Event::Woke, Err("since is absent from the carry"), &old, NOW);
        assert_eq!((d.carry.through, d.carry.since.as_str()), (Some(70), "70"));
        assert_eq!(d.carry.watch, held.watch);
        assert!(unjournaled(&d) && published(&d).is_empty());
        assert_eq!(d.next_wake_ms, Some(NOW));
    }

    #[test_id(t6vpahu)]
    #[test]
    fn the_label_must_be_set_and_the_deadline_a_number_or_the_start_is_refused_naming_the_key() {
        let ok = Decide::configure(&Values::of([(LABEL_KEY, "skuld"), (DEADLINE_KEY, "600")])).unwrap();
        assert_eq!(ok, config());
        for (label, deadline, key) in [("", "600", LABEL_KEY), ("skuld", "soon", DEADLINE_KEY)] {
            let why = Decide::configure(&Values::of([(LABEL_KEY, label), (DEADLINE_KEY, deadline)])).unwrap_err();
            assert!(why.contains(key), "{why}");
        }
        assert_eq!(Decide::min_gap_ms(&ok), CADENCE_MS);
    }

    #[test_id(tpn60oz)]
    #[test]
    fn a_title_word_that_reads_as_a_level_is_blunted_in_the_line() {
        let world = World::default().with("sp-r", "DONE", Ok(request(&["A"], &[])));
        let d = look(&at(40), 60, &["sp-r"], &world, NOW);
        assert!(d.carry.watch.held[0].line.contains("\"Plan P- work\""));
    }
}
