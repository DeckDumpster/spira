//! Drives `Decide` as the scheduler does, one event at a time with the store's facts, and reads
//! back the decision.

use super::*;

pub(super) fn config_with(policy: Policy) -> Config {
    Config {
        pinned: BTreeMap::new(),
        policy,
        enabled: true,
    }
}

/// `event` decided at `now_ms` under `config`.
pub(super) fn turn_at(
    config: &Config,
    now_ms: u64,
    event: Event,
    carried: &Kept,
    facts: &Facts,
) -> Decision<Kept> {
    Decide::default().decide(&Input {
        event: &event,
        now_ms,
        facts: Ok(facts),
        delivered: &[],
        carried,
        config,
    })
}

pub(super) fn turn_with(
    policy: &Policy,
    event: Event,
    carried: &Kept,
    facts: &Facts,
) -> Decision<Kept> {
    turn_at(&config_with(policy.clone()), NOW, event, carried, facts)
}

pub(super) fn turn(event: Event, carried: &Kept, facts: &Facts) -> Decision<Kept> {
    turn_with(&Policy::default(), event, carried, facts)
}

/// No round listed and no effect in flight but those the carry remembers asking for.
pub(super) fn quiet() -> Facts {
    facts("[]", "[]")
}

pub(super) fn pooled(ids: &[&str]) -> Repo {
    Repo {
        pool: ids.iter().map(|i| member(i)).collect(),
        base_sha: "base0".into(),
        ..Repo::default()
    }
}

pub(super) fn members(ids: &[&str]) -> Vec<(String, String)> {
    ids.iter()
        .map(|i| (i.to_string(), format!("tip-{i}")))
        .collect()
}

/// The observe answered with a snapshot of `repo` at [`NOW`].
pub(super) fn observe_answer(repo: Repo) -> Event {
    observe_answer_at(repo, NOW)
}

pub(super) fn observe_answer_at(repo: Repo, now_ms: u64) -> Event {
    snapshot_answer(Snapshot {
        repos: [(R.to_string(), repo)].into(),
        now_ms,
        ..Snapshot::default()
    })
}

pub(super) fn snapshot_answer(snap: Snapshot) -> Event {
    answered(
        OBSERVE,
        "",
        Outcome::Succeeded(serde_json::to_string(&snap).unwrap()),
    )
}

/// `repo` observed at `now_ms`, the snapshot read at the same time.
pub(super) fn observed_at(
    policy: &Policy,
    carried: &Kept,
    repo: Repo,
    now_ms: u64,
) -> Decision<Kept> {
    turn_at(
        &config_with(policy.clone()),
        now_ms,
        observe_answer_at(repo, now_ms),
        carried,
        &quiet(),
    )
}

/// A tick at `now_ms`: what the decision says of when to look next.
pub(super) fn woke_at(policy: &Policy, carried: &Kept, now_ms: u64) -> Option<u64> {
    turn_at(
        &config_with(policy.clone()),
        now_ms,
        Event::Woke,
        carried,
        &quiet(),
    )
    .next_wake_ms
}

pub(super) fn kept(repos: &[(&str, RepoCarry)]) -> Kept {
    Kept {
        carry: Carry {
            repos: repos
                .iter()
                .map(|(r, c)| (r.to_string(), c.clone()))
                .collect(),
        },
        ..Kept::default()
    }
}

pub(super) fn observed_with(policy: &Policy, carried: &Kept, repo: Repo) -> Decision<Kept> {
    turn_with(policy, observe_answer(repo), carried, &quiet())
}

pub(super) fn observed(carried: &Kept, repo: Repo) -> Decision<Kept> {
    observed_with(&Policy::default(), carried, repo)
}

/// The input of the request `name` the decision asked for, as the scheduler hands it back.
pub(super) fn input_of(d: &Decision<Kept>, name: &str) -> String {
    d.effects
        .iter()
        .find_map(|e| match e {
            Effect::Request(r) if r.name == name => Some(r.input.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("{name} was not asked: {:?}", names(d)))
}

pub(super) fn key_of(d: &Decision<Kept>, name: &str) -> String {
    d.effects
        .iter()
        .find_map(|e| match e {
            Effect::Request(r) if r.name == name => Some(r.key.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("{name} was not asked: {:?}", names(d)))
}

pub(super) fn answer(
    carried: &Kept,
    effect: &str,
    input: &str,
    outcome: Outcome,
) -> Decision<Kept> {
    turn(answered(effect, input, outcome), carried, &quiet())
}

/// `effect`, as `asked` asked for it, answered with `outcome` against `asked`'s carry.
pub(super) fn reply(asked: &Decision<Kept>, effect: &str, outcome: Outcome) -> Decision<Kept> {
    answer(&asked.carry, effect, &input_of(asked, effect), outcome)
}

pub(super) fn ok<T: serde::Serialize>(body: &T) -> Outcome {
    Outcome::Succeeded(serde_json::to_string(body).unwrap())
}

pub(super) fn failed(why: &str) -> Outcome {
    Outcome::Failed(why.into())
}

pub(super) fn lost() -> Outcome {
    Outcome::TimedOut {
        lost_at_restart: true,
    }
}

pub(super) fn assembled(ids: &[&str]) -> Assembled {
    Assembled {
        merged: members(ids),
        wt: "wt0".into(),
        base: "base0".into(),
        ..Assembled::default()
    }
}

pub(super) fn named(batch: &str) -> Opened {
    Opened {
        batch: batch.into(),
        ..Opened::default()
    }
}

/// An idle repo's pool of `ids` cut: the fetch and the assemble asked for.
pub(super) fn round_cut(ids: &[&str]) -> Decision<Kept> {
    observed(&Kept::default(), pooled(ids))
}

/// The cut assembled with every member merged: the open asked for.
pub(super) fn round_assembled(ids: &[&str]) -> Decision<Kept> {
    reply(&round_cut(ids), ASSEMBLE, ok(&assembled(ids)))
}

/// The round opened as `B1`: its certify leg asked for.
pub(super) fn round_certifying(ids: &[&str]) -> Decision<Kept> {
    reply(&round_assembled(ids), ROUND_OPEN, ok(&named("B1")))
}

/// `b1`'s round certifying, and its certify leg's unit.
pub(super) fn certifying_b1() -> (Kept, String) {
    let carry = round_certifying(&["b1"]).carry;
    let unit = rc(&carry).leg.clone().expect("a certify leg");
    (carry, unit)
}

pub(super) fn rc(k: &Kept) -> &RepoCarry {
    k.carry.repos.get(R).expect("a carry for the repo")
}

pub(super) fn state_of(k: &Kept) -> State {
    k.carry.repos.get(R).map(|r| r.state).unwrap_or_default()
}

pub(super) fn no_batch(k: &Kept) -> bool {
    k.carry.repos.get(R).is_none_or(|r| r.batch.is_none())
}

pub(super) fn ran_heard(unit: &str, exit: Exit, said: &str) -> Event {
    let mut body = serde_json::to_value(UnitRan {
        handle: UnitHandle::of(NAME, unit).unwrap(),
        exit,
        duration_ms: 1,
    })
    .unwrap();
    body["stdout_tail"] = said.into();
    Event::Heard {
        tag: UNIT_RAN.into(),
        body: body.to_string(),
    }
}

/// The unit of the repo's carried leg ended with `exit`, having written `said`.
pub(super) fn leg_ran(carried: &Kept, exit: Exit, said: &str) -> Decision<Kept> {
    let unit = rc(carried).leg.clone().expect("a carried leg");
    turn(ran_heard(&unit, exit, said), carried, &quiet())
}

pub(super) fn round_attributing(ids: &[&str]) -> Kept {
    leg_ran(&round_certifying(ids).carry, Exit::Code(1), "").carry
}

/// The certify ended green: the lifecycle certify and the land asked for.
pub(super) fn round_landing(ids: &[&str]) -> Decision<Kept> {
    leg_ran(&round_certifying(ids).carry, Exit::Code(0), "")
}
