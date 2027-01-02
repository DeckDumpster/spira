//! `batcher.local` on the decider contract: the observe request reads what is outside the
//! store, the store reads arrive as facts, and each leg, git action, write and hand-off is an
//! effect asked for.

use std::collections::BTreeMap;

use batcher_pure::pace;
use decider::{
    Arg, Asked, Decider, Decision, Effect, Event, Facts, Input, Outcome, Request, Root, Row, Values,
    Watch,
};
use task_names::{CUT_WANTED, LOST_AT_RESTART, SHADOWED, WORK_SUBMITTED};
use unit_model::{
    EventKind, RanOutput, UnitFacts, UnitHandle, UnitRan, UnitState, UNIT_FACTS, UNIT_RAN,
};

use super::{
    ABANDON,
    decide_with, lifecycle_driven, notes, on_outcome, on_ran_seeing, Act, Carry, Leg, Policy, Repo,
    RepoCarry, Round, Snapshot, State, ACTS, CADENCE_MS, EFFECTS, EMITS, KEYS, NOTE_LEFT_OUT, WITHDRAW,
    LEG_MISSING_OBSERVES, LEG_START_GRACE_MS, NAME, OBSERVE, OBSERVE_DEADLINE_MS, OUTCOME_WAIT_MS,
    STREAM, UNDRIVEN_GRACE_S, VOID_GRACE_MS,
};

/// The fact name of the SUBMITTED and CERTIFIED rows, handed to the observe.
pub const POOL: &str = "pool";
/// The fact name of the rounds the store holds, open ones and those opened this second.
pub const BATCHES: &str = "batches";
/// The fact name of the effects the scheduler has asked for and not had answered.
pub const OPEN_EFFECTS: &str = "open-effects";
/// The fact name of the lifecycle rows of the beads the last observe asked after beyond the pool.
pub const ROWS_FACT: &str = "rows";
/// How many carried rounds are read by id each turn; a round past them is read when an earlier one has settled.
pub const ROUND_SLOTS: usize = 8;
/// What a carried argument stands for before there is anything to read.
pub const NONE: &str = "none";
/// The fact name of the carried round in slot `slot`.
pub fn round_fact(slot: usize) -> String {
    format!("round-{slot}")
}
/// The stream the publish task listens on; `queue.step.publish_wanted` is handed to it.
pub const PUBLISH_STREAM: &str = "task.publish";
/// How long a `unit.facts` read may take.
pub const FACTS_DEADLINE_MS: u64 = 10_000;
/// What the store calls a round that has ended.
const ENDED: [&str; 2] = ["LANDED", "ABANDONED"];

/// What the observe request is asked: the keys pinned at start, the facts the store gave, and the
/// state it reads for.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ObserveIn {
    pub pinned: BTreeMap<String, String>,
    pub enabled: bool,
    pub now_ms: u64,
    /// The rows of SUBMITTED and CERTIFIED beads as the store listed them; `None` when it could not.
    pub pool: Option<String>,
    /// The rounds the store holds, open ones and those opened this second, as listed.
    #[serde(default)]
    pub batches: Option<String>,
    /// The rows of `rows_for`, as listed; `None` when the store could not.
    #[serde(default)]
    pub rows: Option<String>,
    #[serde(default)]
    pub rows_for: Vec<String>,
    /// Each carried round the store listed by id, as it listed it.
    #[serde(default)]
    pub shown: BTreeMap<String, String>,
    pub carry: Carry,
}

/// What the next turn's facts are asked of, taken from this turn's carry: the store reads whose
/// argument is a bead or a round.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Want {
    /// The beads whose rows are read, comma-joined.
    pub rows: String,
    /// The carried rounds read by id, padded to [`ROUND_SLOTS`].
    pub rounds: Vec<String>,
}

impl Default for Want {
    fn default() -> Self {
        Want {
            rows: NONE.into(),
            rounds: vec![NONE.into(); ROUND_SLOTS],
        }
    }
}

impl Want {
    fn of(carry: &Carry, ids: &[String]) -> Want {
        let mut rounds: Vec<String> = carry
            .repos
            .values()
            .flat_map(|rc| rc.rounds())
            .filter(|r| lifecycle_driven(r.state))
            .filter_map(|r| r.batch)
            .collect();
        rounds.sort();
        rounds.dedup();
        rounds.truncate(ROUND_SLOTS);
        rounds.resize(ROUND_SLOTS, NONE.into());
        let mut ids: Vec<&str> = ids.iter().map(String::as_str).collect();
        ids.sort();
        ids.dedup();
        Want {
            rows: if ids.is_empty() {
                NONE.into()
            } else {
                ids.join(",")
            },
            rounds,
        }
    }

    fn row_ids(&self) -> Vec<String> {
        self.rows
            .split(',')
            .filter(|i| *i != NONE)
            .map(String::from)
            .collect()
    }
}

/// Whether finished work waits for a cut, as the turn's read of the pool lists it.
pub fn work_waits(facts: Result<&Facts, &str>) -> bool {
    facts
        .ok()
        .and_then(|f| f.read(POOL).ok())
        .and_then(|rows| serde_json::from_str::<Vec<serde::de::IgnoredAny>>(rows).ok())
        .is_some_and(|rows| !rows.is_empty())
}

/// The carry, and the requests asked for and not yet answered, by request key: a request a halt
/// holds is in none of the store's open effects, and is asked for again if only they are read.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Kept {
    #[serde(flatten)]
    pub carry: Carry,
    #[serde(default)]
    pub asked: BTreeMap<String, Flight>,
    #[serde(default)]
    pub want: Want,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Flight {
    pub repo: String,
    pub effect: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub pinned: BTreeMap<String, String>,
    pub policy: Policy,
    /// Whether the home repository is admitted: `SPIRA_BATCHER_ENABLE` is not `0`.
    pub enabled: bool,
}

pub struct Decide {
    asks: Vec<decider::Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        let read = |fact: &str, argv: &[&str]| {
            decider::Ask::read(fact, argv.iter().map(|a| Arg::text(a)).collect())
        };
        let by_carry = |fact: &str, argv: &[&str], pointer: &str| {
            let mut argv: Vec<Arg> = argv.iter().map(|a| Arg::text(a)).collect();
            argv.push(Arg::carried(pointer, NONE)); // not a path: a JSON pointer into the carry
            decider::Ask::read(fact, argv)
        };
        let mut asks = vec![
            read(POOL, &["list", "--state", "SUBMITTED,CERTIFIED"]),
            read(BATCHES, &["list", "--batches", "--window", "1"]),
            read(OPEN_EFFECTS, &["journal", "open-effects"]),
            by_carry(ROWS_FACT, &["list", "--ids"], "/want/rows"), // not a path: a JSON pointer into the carry
        ];
        asks.extend((0..ROUND_SLOTS).map(|slot| {
            by_carry(
                &round_fact(slot),
                &["list", "--batches", "--batch"],
                &format!("/want/rounds/{slot}"), // not a path: a JSON pointer into the carry
            )
        }));
        Decide { asks }
    }
}

/// The line a turn logs when its facts could not be fetched, the fetch's reason as it came.
pub fn unavailable_line(why: &str) -> String {
    format!("{NAME}: facts unavailable, no observe asked: {why}")
}

fn deadline_of(effect: &str) -> u64 {
    ACTS.iter()
        .find(|(name, _)| *name == effect)
        .map(|(_, ms)| *ms)
        .unwrap_or_else(|| {
            panic!("{NAME}: decide asked for {effect}, which its Act table does not name")
        })
}

fn effect(act: Act) -> Vec<Effect> {
    if EMITS.contains(&act.effect.as_str()) {
        let stream = match act.effect.as_str() {
            task_names::ROUND_LAND_REFUSED => task_names::WATCH_THROUGHPUT_STREAM,
            _ => PUBLISH_STREAM,
        };
        return vec![Effect::Emit {
            stream: stream.into(),
            tag: act.effect,
            body: act.input,
        }];
    }
    let deadline_ms = deadline_of(&act.effect);
    vec![Effect::Request(Request {
        name: act.effect,
        key: act.key,
        input: act.input,
        deadline_ms,
    })]
}

/// The first time after `now_ms` (the snapshot's clock) that a clock only the snapshot shows changes what `decide` does:
/// an open round's undriven grace, a pause's own-lift bound, a cut hold's end.
pub fn snapshot_look(policy: &Policy, rc: &RepoCarry, repo: &Repo, now_ms: u64) -> Option<u64> {
    let undriven = repo
        .open_round
        .as_ref()
        .filter(|o| !o.driven && o.phase == "opened" && o.age_secs < UNDRIVEN_GRACE_S)
        .map(|o| now_ms + (UNDRIVEN_GRACE_S - o.age_secs) * 1000);
    let own_lift = repo
        .paused
        .as_deref()
        .filter(|text| !text.starts_with("hold:") && rc.pace.pause_lifts < pace::PAUSE_LIFTS_MAX)
        .zip(repo.paused_since)
        .map(|(_, since)| (since + policy.pause_lift_s) * 1000);
    let cut_hold = repo.cut_hold_until.map(|until| until * 1000);
    [undriven, own_lift, cut_hold]
        .into_iter()
        .flatten()
        .filter(|at| *at > now_ms)
        .min()
}

/// The first time after `now_ms` that a clock the carry holds runs out: each leg's start grace, its observe-miss spacing and
/// deadline, a waiting round's outcome bound, a stacked round's void grace, an orphan's wait, and the snapshot's look.
pub fn next_due(policy: &Policy, carry: &Carry, now_ms: u64) -> Option<u64> {
    let mut at = vec![];
    for rc in carry.repos.values() {
        at.push(rc.look_at_ms);
        if let Some(since) = rc.pace.orphan.first().map(|_| rc.pace.orphan_since_ms) {
            at.push(since + policy.orphan_wait_s * 1000);
        }
        for owed in &rc.owed_abandons {
            at.extend(super::retry_due_ms(owed.tries, owed.at_ms));
        }
        for rebase in rc.rebases.values() {
            at.extend(rebase.due_ms(now_ms));
        }
        for r in rc.rounds() {
            if r.state == State::Landing && r.land_deferred {
                let batch = r.batch.as_deref().unwrap_or_default();
                at.push(super::land_due_ms(&rc.land_attempts, batch, &r.head));
            }
            if r.leg.is_some() && leg_state(r.state) {
                at.push(r.leg_at_ms + LEG_START_GRACE_MS);
                at.push(
                    r.leg_at_ms
                        + super::leg_deadline_ms(
                            policy,
                            r.state == State::Attributing,
                            r.members.len(),
                        )
                        + 1,
                );
                if r.leg_missing > 0 && r.leg_missing < LEG_MISSING_OBSERVES {
                    at.push(now_ms + CADENCE_MS);
                }
            }
            if r.stacked {
                at.push(r.leg_at_ms + VOID_GRACE_MS + 1);
            }
            if let Some(w) = r.waiting.filter(|w| w.state == r.state) {
                at.push(w.since_ms + OUTCOME_WAIT_MS + 1);
                at.push(w.since_ms + VOID_GRACE_MS + 1);
            }
        }
    }
    at.into_iter().filter(|at| *at > now_ms).min()
}

fn leg_state(state: State) -> bool {
    matches!(
        state,
        State::Corpus | State::Attributing | State::Certifying
    )
}

/// The unit keys of the legs the carry has in flight: each is read through `unit.facts` on a
/// tick, so a leg whose `unit.ran` was lost still ends.
pub fn legs(carry: &Carry) -> Vec<String> {
    let rounds = carry
        .repos
        .values()
        .flat_map(|rc| rc.rounds())
        .filter(|r| leg_state(r.state))
        .filter_map(|r| r.leg);
    rounds
        .chain(carry.repos.values().flat_map(|rc| {
            rc.rebases
                .values()
                .filter(|r| r.step == super::RebaseStep::Running)
                .map(|r| r.leg.unit.clone())
        }))
        .chain(
            carry
                .repos
                .values()
                .flat_map(|rc| rc.images.values().filter_map(|w| w.unit.clone())),
        )
        .collect()
}

fn facts_probe(key: &str) -> Option<Effect> {
    let handle = UnitHandle::of(NAME, key).ok()?;
    Some(Effect::Probe(Request {
        name: UNIT_FACTS.into(),
        key: format!("{UNIT_FACTS}/{}", handle.name),
        input: serde_json::to_string(&handle).ok()?,
        deadline_ms: FACTS_DEADLINE_MS,
    }))
}

/// The run `body` (a `unit.facts` answer) reports for the unit `input` names, once it has ended.
fn ran_from_facts(input: &str, body: &str) -> Option<UnitRan> {
    let handle: UnitHandle = serde_json::from_str(input).ok()?;
    let facts: UnitFacts = serde_json::from_str(body).ok()?;
    let ended = matches!(facts.state, UnitState::Inactive | UnitState::Failed);
    Some(UnitRan {
        handle,
        exit: facts.exit.filter(|_| ended)?,
        duration_ms: 0,
    })
}

/// The rounds the store listed, by batch id.
fn listed_rounds(facts: &Facts) -> Result<BTreeMap<String, serde_json::Value>, String> {
    let body = facts.read(BATCHES)?;
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(body).map_err(|e| format!("{BATCHES} is unreadable: {e}"))?;
    Ok(rows
        .into_iter()
        .filter_map(|r| Some((r["batch_id"].as_str()?.to_string(), r)))
        .collect())
}

fn ended(row: &serde_json::Value) -> bool {
    row["state"].as_str().is_some_and(|s| ENDED.contains(&s))
}

/// The round `batch` of `repo` as the store lists it now, when it is open.
fn round_now(facts: Result<&Facts, &str>, repo: &str, batch: &str) -> Option<Round> {
    let rounds = listed_rounds(facts.ok()?).ok()?;
    let row = rounds
        .get(batch)
        .filter(|r| r["repo"] == repo && !ended(r))?;
    let text = |v: &serde_json::Value, k: &str| v[k].as_str().unwrap_or_default().to_string();
    let each = |k: &str| row[k].as_array().cloned().unwrap_or_default();
    let members = each("members");
    let ejected = each("queue_ejected");
    Some(Round {
        id: batch.to_string(),
        members: members.iter().map(|m| text(m, "bead_id")).collect(),
        tips: members.iter().map(|m| text(m, "tip")).collect(),
        head: text(row, "head"),
        ejected: ejected.iter().map(|e| text(e, "bead_id")).collect(),
        ejected_by: ejected.iter().map(|e| text(e, "by")).collect(),
        ..Round::default()
    })
}

/// The batch whose leg `ran` ends, when the carry holds one.
fn leg_batch(carry: &Carry, ran: &UnitRan) -> Option<(String, String)> {
    let key = ran.key_for(NAME)?;
    carry.repos.iter().find_map(|(repo, rc)| {
        rc.rounds()
            .into_iter()
            .find(|r| r.leg.as_deref() == Some(key.as_str()) && leg_state(r.state))
            .and_then(|r| r.batch)
            .map(|b| (repo.clone(), b))
    })
}

/// An attribution leg's exit 0 read from the unit's facts: the facts carry no capture, and the
/// outcome line only the leg's own `unit.ran` brings is what judges the round.
fn exit_zero_of_attribution(carry: &Carry, ran: &UnitRan) -> bool {
    let Some(key) = ran.key_for(NAME) else {
        return false;
    };
    ran.exit == unit_model::Exit::Code(0)
        && carry.repos.values().any(|rc| {
            rc.rounds()
                .iter()
                .any(|r| r.leg.as_deref() == Some(key.as_str()) && r.state == State::Attributing)
        })
}

/// The scheduler admits one request per key and never answers a second, so the carry holds one
/// flight per key. A flight filed under its effect's name is from a release that did otherwise and
/// may never be answered; it is dropped.
fn keyed(asked: &BTreeMap<String, Flight>) -> BTreeMap<String, Flight> {
    let mut asked = asked.clone();
    asked.retain(|key, f| {
        !key.strip_prefix(&f.effect)
            .is_some_and(|rest| rest.starts_with(':'))
    });
    asked
}

/// The names of the effects of this task asked for and not answered, by the repo each one's
/// input names.
fn flying(facts: &Facts) -> Result<BTreeMap<String, Vec<String>>, String> {
    let body = facts.read(OPEN_EFFECTS)?;
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(body).map_err(|e| format!("{OPEN_EFFECTS} is unreadable: {e}"))?;
    let mut by_repo: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for row in rows.iter().filter(|r| r["stream"] == STREAM) {
        let (Some(name), Some(input)) =
            (row["spec"]["name"].as_str(), row["spec"]["input"].as_str())
        else {
            continue;
        };
        if let Ok(leg) = serde_json::from_str::<Leg>(input) {
            by_repo.entry(leg.repo).or_default().push(name.to_string());
        }
    }
    Ok(by_repo)
}

impl Decide {
    fn unchanged(&self, input: &Input<'_, Kept, Config>) -> Decision<Kept> {
        Decision {
            effects: vec![],
            carry: input.carried.clone(),
            next_wake_ms: next_due(&input.config.policy, &input.carried.carry, input.now_ms),
        }
    }

    /// The observe the turn's facts can ask for; with none fetched there is nothing to ask it of.
    fn observe(&self, input: &Input<'_, Kept, Config>) -> Option<Effect> {
        let facts = match input.facts {
            Ok(facts) => facts,
            Err(why) => {
                eprintln!("{}", unavailable_line(why));
                return None;
            }
        };
        let fact = |name: &str| facts.read(name).ok().map(str::to_string);
        let ask = ObserveIn {
            pinned: input.config.pinned.clone(),
            enabled: input.config.enabled,
            now_ms: input.now_ms,
            pool: fact(POOL),
            batches: fact(BATCHES),
            rows: fact(ROWS_FACT),
            rows_for: input.carried.want.row_ids(),
            shown: input
                .carried
                .want
                .rounds
                .iter()
                .enumerate()
                .filter(|(_, batch)| *batch != NONE)
                .filter_map(|(slot, batch)| Some((batch.clone(), fact(&round_fact(slot))?)))
                .collect(),
            carry: input.carried.carry.clone(),
        };
        Some(Effect::Probe(Request {
            name: OBSERVE.into(),
            key: OBSERVE.into(),
            input: serde_json::to_string(&ask).unwrap_or_default(),
            deadline_ms: OBSERVE_DEADLINE_MS,
        }))
    }

    /// A look that saw nothing is owed another while work waits on it: the work has had its wake.
    fn look_again(&self, input: &Input<'_, Kept, Config>) -> Decision<Kept> {
        let mut decision = self.unchanged(input);
        let again = work_waits(input.facts).then_some(input.now_ms + CADENCE_MS);
        decision.next_wake_ms = decision.next_wake_ms.into_iter().chain(again).min();
        decision
    }

    /// `unchanged`, and the observe when the turn's facts were fetched.
    fn observing(&self, input: &Input<'_, Kept, Config>) -> Decision<Kept> {
        let mut decision = self.unchanged(input);
        decision.effects.extend(self.observe(input));
        decision
    }

    /// The tick: observe, and read each leg in flight so that a lost `unit.ran` still ends it.
    fn wake(&self, input: &Input<'_, Kept, Config>) -> Decision<Kept> {
        let mut decision = self.observing(input);
        decision.effects.extend(
            legs(&input.carried.carry)
                .iter()
                .filter_map(|k| facts_probe(k)),
        );
        decision
    }

    fn stepped(
        &self,
        input: &Input<'_, Kept, Config>,
        next: Carry,
        acts: Vec<Act>,
        look_again: bool,
        rows: &[String],
    ) -> Decision<Kept> {
        let due = next_due(&input.config.policy, &next, input.now_ms);
        let mut asked = keyed(&input.carried.asked);
        for act in acts.iter().filter(|a| !EMITS.contains(&a.effect.as_str())) {
            let repo = serde_json::from_str::<Leg>(&act.input).map(|l| l.repo);
            asked.entry(act.key.clone()).or_insert_with(|| Flight {
                repo: repo.unwrap_or_default(),
                effect: act.effect.clone(),
            });
        }
        Decision {
            effects: acts.into_iter().flat_map(effect).collect(),
            carry: Kept {
                want: Want::of(&next, rows),
                carry: next,
                asked,
            },
            next_wake_ms: if look_again { Some(input.now_ms) } else { due },
        }
    }

    fn ran(
        &self,
        input: &Input<'_, Kept, Config>,
        ran: &UnitRan,
        out: &RanOutput,
    ) -> Decision<Kept> {
        let carry = &input.carried.carry;
        let ended = leg_batch(carry, ran).is_some_and(|(repo, batch)| {
            input
                .facts
                .ok()
                .and_then(|f| listed_rounds(f).ok())
                .and_then(|rounds| rounds.get(&batch).map(|r| r["repo"] == repo && ended(r)))
                .unwrap_or(false)
        });
        if ended {
            return self.unchanged(input);
        }
        let seen = |repo: &str, batch: &str| round_now(input.facts, repo, batch);
        match on_ran_seeing(carry, ran, out, input.now_ms, &seen) {
            Some((next, acts)) => self.stepped(input, next, acts, true, &input.carried.want.row_ids()),
            None => self.unchanged(input),
        }
    }

    fn observed(&self, input: &Input<'_, Kept, Config>, body: &str) -> Decision<Kept> {
        let Ok(mut snap) = serde_json::from_str::<Snapshot>(body) else {
            eprintln!("{NAME}: observe answered something that is not a snapshot");
            return self.unchanged(input);
        };
        let wanted = Want::of(&input.carried.carry, &snap.rows_asked);
        if snap.rows_asked.iter().any(|id| !snap.rows_covered.contains(id)) {
            let mut waiting = self.unchanged(input);
            waiting.next_wake_ms =
                (wanted.rows != input.carried.want.rows).then_some(input.now_ms);
            waiting.carry.want = wanted;
            return waiting;
        }
        let mut flying = match input.facts.map_err(str::to_string).and_then(flying) {
            Ok(f) => Some(f),
            Err(why) => {
                eprintln!("{NAME}: the effects in flight are unknown: {why}");
                None
            }
        };
        for flight in keyed(&input.carried.asked).values() {
            if let Some(f) = flying.as_mut() {
                f.entry(flight.repo.clone())
                    .or_default()
                    .push(flight.effect.clone());
            }
        }
        for (name, repo) in &mut snap.repos {
            repo.in_flight = flying.as_mut().map(|f| f.remove(name).unwrap_or_default());
        }
        let policy = &input.config.policy;
        let (mut next, acts) = decide_with(policy, &input.carried.carry, &snap);
        for (name, repo) in &snap.repos {
            if let Some(rc) = next.repos.get_mut(name) {
                rc.look_at_ms = snapshot_look(policy, rc, repo, snap.now_ms)
                    .map_or(0, |at| input.now_ms + (at - snap.now_ms));
            }
        }
        for line in notes(&input.carried.carry, &next) {
            eprintln!("{line}");
        }
        self.stepped(input, next, acts, false, &snap.rows_asked)
    }

    fn answered(
        &self,
        input: &Input<'_, Kept, Config>,
        asked: &Asked,
        outcome: &Outcome,
    ) -> Decision<Kept> {
        let name = asked.name.as_str();
        match (name, outcome) {
            (UNIT_FACTS, Outcome::Succeeded(body)) => match ran_from_facts(&asked.input, body) {
                Some(ran) if exit_zero_of_attribution(&input.carried.carry, &ran) => {
                    self.unchanged(input)
                }
                Some(ran) => self.ran(input, &ran, &RanOutput::default()),
                None => self.unchanged(input),
            },
            (UNIT_FACTS, _) => self.unchanged(input),
            (OBSERVE, Outcome::Succeeded(body)) => self.observed(input, body),
            (OBSERVE, _) => {
                eprintln!("{NAME}: observe did not succeed: {outcome:?}");
                self.look_again(input)
            }
            (effect, _) if EFFECTS.contains(&effect) => {
                match serde_json::from_str::<Leg>(&asked.input) {
                    Ok(leg) => {
                        let (ok, body) = match outcome {
                            Outcome::Succeeded(body) => (true, body.as_str()),
                            Outcome::Failed(why) => (false, why.as_str()),
                            Outcome::TimedOut { lost_at_restart } => (
                                false,
                                if *lost_at_restart {
                                    LOST_AT_RESTART
                                } else {
                                    "timed out"
                                },
                            ),
                            Outcome::Shadowed => (false, SHADOWED),
                        };
                        // Out of flight before the next requests are filed: one may reuse its key.
                        let mut carried = input.carried.clone();
                        carried.asked.remove(&leg.key);
                        let input = &Input {
                            carried: &carried,
                            ..*input
                        };
                        let (next, acts) =
                            on_outcome(&input.carried.carry, effect, ok, body, &leg, input.now_ms);
                        let live = |c: &Carry| c.repos.values().map(|rc| rc.rounds().len()).sum::<usize>();
                        let ended = live(&next) < live(&input.carried.carry);
                        let mut stepped = self.stepped(
                            input,
                            next,
                            acts,
                            effect == ABANDON && ok,
                            &input.carried.want.row_ids(),
                        );
                        if !ok && [NOTE_LEFT_OUT, WITHDRAW].contains(&effect) {
                            stepped.next_wake_ms = self.look_again(input).next_wake_ms;
                        }
                        if ended && !(effect == ABANDON && ok) {
                            let again = input.now_ms + CADENCE_MS;
                            stepped.next_wake_ms =
                                Some(stepped.next_wake_ms.map_or(again, |w| w.min(again)));
                        }
                        stepped
                    }
                    Err(_) => self.unchanged(input),
                }
            }
            _ => self.unchanged(input),
        }
    }
}

impl Decider for Decide {
    type State = Kept;
    type Config = Config;
    const ROWS: &'static [Row] = &[Row::Map("repos"), Row::Map("asked"), Row::Field("want")];
    const WATCHES: &'static [Watch] = &[
        Watch::RepoMap,
        Watch::TreeTo(Root::Run, 0),
        Watch::File(Root::Run, "stack-conflict"),
        Watch::EachRepo(Root::Run, "rounds-pace"),
        Watch::EachRepo(Root::Queue, ""),
        Watch::File(Root::Run, "rounds"),
        Watch::File(Root::Run, "worktree"),
    ];
    const TOPICS: &'static [&'static str] = &[
        "gate/+/+",
        "ref/@land",
        "ref/+/refs/heads/spira/#",
        "world/state",
        "stop/#",
    ];
    const HEARS: &'static [&'static str] = &[WORK_SUBMITTED, CUT_WANTED, UNIT_RAN];

    fn min_gap_ms(_: &Config) -> u64 {
        CADENCE_MS
    }

    fn configure(values: &Values) -> Result<Config, String> {
        let pinned: BTreeMap<String, String> = KEYS
            .iter()
            .map(|k| values.get(k).map(|v| (k.to_string(), v.to_string())))
            .collect::<Result<_, _>>()?;
        Ok(Config {
            policy: Policy::pinned(&pinned),
            enabled: pinned
                .get("SPIRA_BATCHER_ENABLE")
                .is_some_and(|v| v.trim() != "0"),
            pinned,
        })
    }

    fn declares(&self) -> &[decider::Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Kept, Config>) -> Decision<Kept> {
        match input.event {
            Event::Woke => self.wake(input),
            Event::Heard { tag, body } if tag == UNIT_RAN => {
                let kind = EventKind::new(UNIT_RAN, body);
                match UnitRan::from_event_kind(&kind) {
                    Some(ran) => self.ran(
                        input,
                        &ran,
                        &RanOutput::from_event_kind(&kind).unwrap_or_default(),
                    ),
                    None => self.unchanged(input),
                }
            }
            Event::Heard { tag, .. } if tag == WORK_SUBMITTED || tag == CUT_WANTED => {
                self.observing(input)
            }
            Event::Heard { .. } => self.unchanged(input),
            Event::Answered { asked, outcome } => self.answered(input, asked, outcome),
        }
    }
}

#[cfg(test)]
mod tests;
