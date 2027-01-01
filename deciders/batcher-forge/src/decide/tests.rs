use super::super::*;
use super::*;
use decider::Facts;

const R: &str = "repo-a";
const NOW: u64 = 1_000_000_000;

fn config(enabled: bool) -> Config {
    Config {
        policy: Policy::default(),
        enabled,
    }
}

/// One open forge round of `R` as the store lists it, holding `members` (`id:tip` words).
fn batch_row(pr: Option<&str>, members: &str) -> serde_json::Value {
    let mut round = serde_json::json!({
        "forge.phase": "armed",
        "owner": "batcher",
        "head": "h9",
        "members": members,
    });
    if let Some(pr) = pr {
        round["pr"] = serde_json::json!(pr);
    }
    serde_json::json!({
        "key": format!("batches/{R}/B9"),
        "create_rev": { "main": 1 },
        "value": { "data": { "batch_id": "B9", "repo": R, "state": "Open", "round": round } },
    })
}

fn facts(batches: &[serde_json::Value], open: &str) -> Facts {
    let listed = serde_json::json!({ "ok": { "items": batches, "list_rev": 1 } }).to_string();
    Facts {
        reads: [
            (POOL.to_string(), "[]".to_string()),
            (BATCHES.to_string(), listed),
            (OPEN_EFFECTS.to_string(), open.to_string()),
        ]
        .into(),
        ..Facts::default()
    }
}

fn none() -> Facts {
    facts(&[], "[]")
}

/// `none`, with one finished item waiting for a cut.
fn waiting() -> Facts {
    let mut facts = none();
    facts.reads.insert(POOL.into(), r#"[{"bead_id":"b1"}]"#.into());
    facts
}

fn turn_as(enabled: bool, event: Event, carried: &Kept, facts: &Facts) -> Decision<Kept> {
    Decide::default().decide(&Input {
        event: &event,
        now_ms: NOW,
        facts: Ok(facts),
        delivered: &[],
        carried,
        config: &config(enabled),
    })
}

fn turn(event: Event, carried: &Kept, facts: &Facts) -> Decision<Kept> {
    turn_as(true, event, carried, facts)
}

fn answered(name: &str, input: &str, outcome: Outcome) -> Event {
    Event::Answered {
        asked: Asked {
            name: name.into(),
            input: input.into(),
        },
        outcome,
    }
}

fn member(id: &str) -> Member {
    Member {
        id: id.into(),
        state: "CERTIFIED".into(),
        tip: format!("tip-{id}"),
        sifted_tip: Some(format!("tip-{id}")),
        ..Member::default()
    }
}

fn pooled(ids: &[&str]) -> Repo {
    Repo {
        pool: ids.iter().map(|i| member(i)).collect(),
        base_sha: "base0".into(),
        base_confirmed: true,
        ..Repo::default()
    }
}

/// The observe answering with `repo` as `R`.
fn observed(repo: Repo) -> Event {
    let snap = Snapshot {
        repos: [(R.to_string(), repo)].into(),
        now_ms: NOW,
        ..Snapshot::default()
    };
    answered(
        OBSERVE,
        "",
        Outcome::Succeeded(serde_json::to_string(&snap).unwrap()),
    )
}

fn names(d: &Decision<Kept>) -> Vec<String> {
    d.effects
        .iter()
        .map(|e| match e {
            Effect::Request(r) | Effect::Probe(r) => r.name.clone(),
            Effect::Emit { tag, .. } => tag.clone(),
            other => format!("{other:?}"),
        })
        .collect()
}

fn request<'a>(d: &'a Decision<Kept>, name: &str) -> &'a Request {
    d.effects
        .iter()
        .find_map(|e| match e {
            Effect::Request(r) if r.name == name => Some(r),
            _ => None,
        })
        .unwrap_or_else(|| panic!("{name} was not asked: {:?}", names(d)))
}

fn leg_asked(d: &Decision<Kept>, name: &str) -> Leg {
    serde_json::from_str(&request(d, name).input).unwrap()
}

/// The answer to the `name` request `d` asked for.
fn answer(d: &Decision<Kept>, name: &str, outcome: Outcome) -> Event {
    answered(name, &request(d, name).input, outcome)
}

fn state_of(k: &Kept) -> State {
    k.carry.repos.get(R).map(|r| r.state).unwrap_or_default()
}

fn merged(ids: &[&str]) -> Vec<(String, String)> {
    ids.iter()
        .map(|i| (i.to_string(), format!("tip-{i}")))
        .collect()
}

fn assembled_body(ids: &[&str]) -> Outcome {
    Outcome::Succeeded(
        serde_json::to_string(&Assembled {
            merged: merged(ids),
            wt: "wt0".into(),
            base: "base0".into(),
            ..Assembled::default()
        })
        .unwrap(),
    )
}

/// The turn that cut a round of `ids`: it asked to fetch and assemble.
fn assembling(ids: &[&str]) -> Decision<Kept> {
    turn(observed(pooled(ids)), &Kept::default(), &none())
}

/// The turn that heard the round of `ids` merged, with no batch recorded: it asked to open one.
fn opening(ids: &[&str]) -> Decision<Kept> {
    let cut = assembling(ids);
    turn(
        answer(&cut, ASSEMBLE, assembled_body(ids)),
        &cut.carry,
        &none(),
    )
}

fn opened_body(pr: &str, head: &str) -> Outcome {
    Outcome::Succeeded(format!(r#"{{"pr":"{pr}","head":"{head}"}}"#))
}

fn lost() -> Outcome {
    Outcome::TimedOut {
        lost_at_restart: true,
    }
}

/// The open-effects fact listing `effect` asked for `R`.
fn in_flight(effect: &str) -> String {
    let leg = serde_json::to_string(&Leg::on(R)).unwrap();
    serde_json::json!([{ "stream": STREAM, "spec": { "name": effect, "input": leg } }]).to_string()
}

#[test_id(tzwyj05)]
#[test]
fn a_wake_or_a_hand_off_asks_the_observe_with_the_time_and_the_pool_the_store_listed() {
    let pool = r#"[{"bead_id":"b1"}]"#;
    let mut f = none();
    f.reads.insert(POOL.into(), pool.into());
    let heard = |tag: &str| Event::Heard {
        tag: tag.into(),
        body: String::new(),
    };
    for event in [Event::Woke, heard(WORK_SUBMITTED), heard(CUT_WANTED)] {
        let d = turn(event.clone(), &Kept::default(), &f);
        assert_eq!(names(&d), [OBSERVE], "{event:?}");
        let Effect::Probe(observe) = &d.effects[0] else {
            panic!("{:?}", d.effects[0])
        };
        let asked: ObserveIn = serde_json::from_str(&observe.input).unwrap();
        assert_eq!((asked.now_ms, asked.pool.as_deref()), (NOW, Some(pool)));
    }
    assert!(turn(heard("something.else"), &Kept::default(), &f)
        .effects
        .is_empty());
    assert_eq!(Decide::HEARS, [WORK_SUBMITTED, CUT_WANTED]);
}

#[test_id(t9b3gi4)]
#[test]
fn the_enable_key_is_read_when_the_decider_is_built() {
    let keys = |enable: &str| {
        Values::of(KEYS.iter().map(|k| {
            (
                *k,
                if *k == "SPIRA_BATCHER_FORGE_ENABLE" {
                    enable
                } else {
                    "1"
                },
            )
        }))
    };
    let off = Decide::configure(&keys(" 0 ")).unwrap();
    assert!(!off.enabled);
    assert!(Decide::configure(&keys("1")).unwrap().enabled);
    let d = Decide::default().decide(&Input {
        event: &observed(pooled(&["b1"])),
        now_ms: NOW,
        facts: Ok(&none()),
        delivered: &[],
        carried: &Kept::default(),
        config: &off,
    });
    assert_eq!(state_of(&d.carry), State::Disabled);
}

#[test_id(to2blrz)]
#[test]
fn an_idle_repo_with_a_pool_cuts_a_round_by_fetching_then_assembling_and_one_with_none_cuts_nothing(
) {
    let cut = assembling(&["b1", "b2"]);
    assert_eq!(state_of(&cut.carry), State::Assembling);
    assert_eq!(names(&cut), [FETCH, ASSEMBLE]);
    let leg = leg_asked(&cut, ASSEMBLE);
    assert_eq!(leg.members.len(), 2);
    assert_eq!(leg.base, "base0");
    assert_eq!(
        cut.carry.carry.repos[R].round_key.as_deref(),
        Some(leg.round_key.as_str())
    );
    assert_eq!(cut.carry.asked.len(), 2, "both requests are remembered");
    let idle = turn(observed(pooled(&[])), &Kept::default(), &none());
    assert!(idle.effects.is_empty());
    assert!(idle.carry.carry.repos.is_empty());
}

#[test_id(tpmbqws)]
#[test]
fn a_pool_member_with_no_sift_pass_at_its_tip_is_noted_as_left_out_and_not_cut() {
    let mut repo = pooled(&["b1"]);
    repo.pool[0].sifted_tip = Some("older".into());
    let d = turn(observed(repo), &Kept::default(), &none());
    assert_eq!(state_of(&d.carry), State::Idle);
    assert_eq!(names(&d), [NOTE_LEFT_OUT]);
    let lost = turn(
        answer(&d, NOTE_LEFT_OUT, Outcome::Failed("no answer".into())),
        &d.carry,
        &waiting(),
    );
    assert_eq!(lost.next_wake_ms, Some(NOW + CADENCE_MS));
    let mut unsifted = pooled(&["b1"]);
    unsifted.pool[0].sifted_tip = Some("older".into());
    let resent = turn(observed(unsifted), &lost.carry, &none());
    assert_eq!(names(&resent), [NOTE_LEFT_OUT]);
}

#[test_id(t05vbd8)]
#[test]
fn a_left_out_bead_is_noted_once_and_not_again_while_unchanged() {
    let mut repo = pooled(&["b1"]);
    repo.left_out = vec![cut::LeftOut {
        id: "x".into(),
        tip: "tx".into(),
        cause: cut::Cause::NoSift,
    }];
    let d = turn(observed(repo.clone()), &Kept::default(), &none());
    assert_eq!(names(&d), [NOTE_LEFT_OUT, FETCH, ASSEMBLE]);
    let mut carried = d.carry.clone();
    carried.carry.repos.get_mut(R).unwrap().state = State::Idle;
    let again = turn(observed(repo), &carried, &none());
    assert!(!names(&again).contains(&NOTE_LEFT_OUT.to_string()));
}

#[test_id(tuncrt1)]
#[test]
fn work_left_out_as_uncertified_is_looked_at_again_for_its_gate_verdict_without_an_event() {
    let mut repo = pooled(&[]);
    repo.left_out = vec![cut::LeftOut {
        id: "x".into(),
        tip: "tx".into(),
        cause: cut::Cause::Uncertified,
    }];
    let d = turn(observed(repo.clone()), &Kept::default(), &none());
    assert_eq!(d.next_wake_ms, Some(NOW + CADENCE_MS));
    repo.left_out[0].cause = cut::Cause::NoSift;
    let d = turn(observed(repo), &Kept::default(), &none());
    assert_eq!(d.next_wake_ms, None);
}

#[test_id(t1uahl9)]
#[test]
fn a_disabled_forge_cuts_nothing_and_enabling_it_cuts_again() {
    let off = turn_as(false, observed(pooled(&["b1"])), &Kept::default(), &none());
    assert_eq!(state_of(&off.carry), State::Disabled);
    assert!(off.effects.is_empty());
    let still = turn_as(false, observed(pooled(&["b1"])), &off.carry, &none());
    assert_eq!(state_of(&still.carry), State::Disabled);
    let enabled_empty = turn(observed(pooled(&[])), &still.carry, &none());
    assert_eq!(state_of(&enabled_empty.carry), State::Idle);
    assert!(enabled_empty.effects.is_empty());
    let enabled = turn(observed(pooled(&["b1"])), &still.carry, &none());
    assert_eq!(state_of(&enabled.carry), State::Assembling);
    assert_eq!(names(&enabled), [FETCH, ASSEMBLE]);
}

#[test_id(tkh9iax)]
#[test]
fn a_round_in_flight_is_forgotten_under_the_disabled_hold_without_a_new_cut() {
    let open = opening(&["b1"]);
    let forgotten = Kept {
        asked: BTreeMap::new(),
        ..open.carry
    };
    let d = turn_as(false, observed(pooled(&["b1"])), &forgotten, &none());
    assert_eq!(state_of(&d.carry), State::Disabled);
    assert!(d.effects.is_empty());
    assert!(d.carry.carry.repos[R].round_key.is_none());
}

#[test_id(t4vxc5s)]
#[test]
fn an_open_batch_hands_its_settlement_to_the_queue_and_arms_the_merge_queue() {
    let held = facts(&[batch_row(Some("7"), "b1:tip-b1")], "[]");
    let d = turn(observed(pooled(&["b1"])), &Kept::default(), &held);
    assert_eq!(state_of(&d.carry), State::Settling);
    assert_eq!(names(&d), [SETTLE_WANTED, ARM]);
    let Effect::Emit { stream, body, .. } = &d.effects[0] else {
        panic!("{:?}", d.effects[0])
    };
    assert_eq!(stream, crate::queue_step::STREAM);
    assert!(body.contains("\"pr\":7") && body.contains(R), "{body}");
    assert_eq!(request(&d, ARM).key, R);
    let settled = turn(observed(pooled(&["b1"])), &d.carry, &none());
    assert_eq!(state_of(&settled.carry), State::Assembling);
    assert_eq!(names(&settled), [FETCH, ASSEMBLE]);
}

#[test_id(ti7ll7j)]
#[test]
fn a_settled_batch_returns_open_to_idle_and_forgets_the_round() {
    let open = opening(&["b1"]);
    let d = turn(
        answer(&open, BATCH_OPEN, opened_body("9", "h9")),
        &open.carry,
        &none(),
    );
    assert_eq!(state_of(&d.carry), State::Open);
    let settled = turn(observed(Repo::default()), &d.carry, &none());
    assert_eq!(state_of(&settled.carry), State::Idle);
    assert!(settled.effects.is_empty());
    let rc = &settled.carry.carry.repos[R];
    assert!(rc.round_key.is_none() && rc.members.is_empty(), "{rc:?}");
}

#[test_id(tu9f5r3)]
#[test]
fn a_merged_round_opens_a_batch_keyed_by_the_round() {
    let d = opening(&["b1", "b2"]);
    assert_eq!(state_of(&d.carry), State::Opening);
    assert_eq!(names(&d), [BATCH_OPEN]);
    let open = leg_asked(&d, BATCH_OPEN);
    assert_eq!(open.wt, "wt0");
    assert_eq!(open.members, merged(&["b1", "b2"]));
    assert!(request(&d, BATCH_OPEN).key.starts_with(&format!("{R}:")));
    let cut = assembling(&["b1"]);
    let unreadable = Facts {
        reads: BTreeMap::new(),
        ..Facts::default()
    };
    let blind = turn(
        answer(&cut, ASSEMBLE, assembled_body(&["b1"])),
        &cut.carry,
        &unreadable,
    );
    assert!(
        blind.effects.is_empty(),
        "no open while the store cannot say which batch is open: {:?}",
        names(&blind)
    );
    assert_eq!(state_of(&blind.carry), State::Opening);
    assert_eq!(blind.next_wake_ms, None);
}

#[test_id(to6yltf)]
#[test]
fn an_assemble_that_merged_nothing_holds_its_key_until_the_pool_changes() {
    let cut = assembling(&["b1"]);
    let round_key = leg_asked(&cut, ASSEMBLE).round_key;
    let held = turn(
        answer(&cut, ASSEMBLE, assembled_body(&[])),
        &cut.carry,
        &none(),
    );
    assert!(held.effects.is_empty());
    assert_eq!(state_of(&held.carry), State::Idle);
    assert_eq!(held.carry.carry.repos[R].held_keys, [round_key]);
    assert_eq!(held.carry.carry.repos[R].round_key, None);
    let same = turn(observed(pooled(&["b1"])), &held.carry, &none());
    assert_eq!(state_of(&same.carry), State::Idle);
    assert!(!names(&same).contains(&ASSEMBLE.to_string()));
    let changed = turn(observed(pooled(&["b1", "b2"])), &held.carry, &none());
    assert_eq!(state_of(&changed.carry), State::Assembling);
    assert!(names(&changed).contains(&ASSEMBLE.to_string()));
}

#[test_id(tzvaji5)]
#[test]
fn a_failed_assemble_returns_to_idle_without_holding_the_key_and_looks_again_a_cadence_later() {
    let cut = assembling(&["b1"]);
    let d = turn(
        answer(&cut, ASSEMBLE, Outcome::Failed("git broke".into())),
        &cut.carry,
        &none(),
    );
    assert!(d.effects.is_empty());
    assert_eq!(state_of(&d.carry), State::Idle);
    assert!(d
        .carry
        .carry
        .repos
        .get(R)
        .is_none_or(|r| r.held_keys.is_empty()));
    assert_eq!(d.next_wake_ms, None);
}

#[test_id(twi0fsd)]
#[test]
fn an_observe_that_fails_or_times_out_is_looked_at_again_a_cadence_later_while_work_waits() {
    for outcome in [
        Outcome::Failed("no".into()),
        Outcome::TimedOut {
            lost_at_restart: false,
        },
    ] {
        for (facts, wake) in [(waiting(), Some(NOW + CADENCE_MS)), (none(), None)] {
            let d = turn(
                answered(OBSERVE, "", outcome.clone()),
                &Kept::default(),
                &facts,
            );
            assert!(d.effects.is_empty());
            assert_eq!(d.next_wake_ms, wake);
        }
    }
    assert_eq!(
        names(&turn(Event::Woke, &Kept::default(), &none())),
        [OBSERVE]
    );
}

#[test_id(thnltv6)]
#[test]
fn the_held_keys_kept_are_bounded() {
    let mut carry = Kept::default();
    for n in 0..HELD_KEYS + 3 {
        let cut = turn(observed(pooled(&[&format!("b{n}")])), &carry, &none());
        carry = turn(
            answer(&cut, ASSEMBLE, assembled_body(&[])),
            &cut.carry,
            &none(),
        )
        .carry;
    }
    assert_eq!(carry.carry.repos[R].held_keys.len(), HELD_KEYS);
}

#[test_id(tuqj7hi)]
#[test]
fn an_assemble_or_an_open_lost_at_a_restart_asks_the_same_leg_again_and_any_other_is_no_refusal() {
    let cut = assembling(&["b1"]);
    let again = turn(answer(&cut, ASSEMBLE, lost()), &cut.carry, &none());
    assert_eq!(names(&again), [ASSEMBLE]);
    assert_eq!(request(&again, ASSEMBLE), request(&cut, ASSEMBLE));
    assert_eq!(again.carry.carry, cut.carry.carry);
    assert_eq!(again.next_wake_ms, None);
    let open = opening(&["b1"]);
    let reopen = turn(answer(&open, BATCH_OPEN, lost()), &open.carry, &none());
    assert_eq!(names(&reopen), [BATCH_OPEN]);
    assert_eq!(request(&reopen, BATCH_OPEN), request(&open, BATCH_OPEN));
    assert_eq!(state_of(&reopen.carry), State::Opening);
    let opened = turn(
        answer(&open, BATCH_OPEN, opened_body("9", "h9")),
        &open.carry,
        &none(),
    );
    let late = turn(answer(&open, BATCH_OPEN, lost()), &opened.carry, &none());
    assert!(late.effects.is_empty());
    assert_eq!(state_of(&late.carry), State::Open);
}

#[test_id(tgah4r4)]
#[test]
fn an_open_lost_at_a_restart_whose_batch_the_store_records_is_adopted_or_waited_on_not_asked_again()
{
    let open = opening(&["b1"]);
    let with_pr = facts(&[batch_row(Some("#9"), "b1:tip-b1")], "[]");
    let adopted = turn(answer(&open, BATCH_OPEN, lost()), &open.carry, &with_pr);
    assert_eq!(state_of(&adopted.carry), State::Open);
    assert_eq!(names(&adopted), [SETTLE_WANTED, SHOTS]);
    let shots = leg_asked(&adopted, SHOTS);
    assert_eq!((shots.pr.as_str(), shots.head.as_str()), ("9", "h9"));
    let no_pr = facts(&[batch_row(None, "b1:tip-b1")], "[]");
    let waiting = turn(answer(&open, BATCH_OPEN, lost()), &open.carry, &no_pr);
    assert_eq!(state_of(&waiting.carry), State::Opening);
    assert!(waiting.effects.is_empty());
}

#[test_id(tvkjvt9)]
#[test]
fn a_conflict_streak_counts_each_cut_and_withdraws_the_member_at_the_limit() {
    let conflicted = Outcome::Succeeded(
        serde_json::to_string(&Assembled {
            merged: merged(&["b1"]),
            conflicts: vec![("b2".into(), "tip-b2".into())],
            base: "base0".into(),
            ..Assembled::default()
        })
        .unwrap(),
    );
    let mut pool = pooled(&["b1", "b2"]);
    pool.pool[1].version = 4;
    let cut = turn(observed(pool.clone()), &Kept::default(), &none());
    let first = turn(
        answer(&cut, ASSEMBLE, conflicted.clone()),
        &cut.carry,
        &none(),
    );
    assert_eq!(b2_streak(&first), serde_json::json!(["tip-b2", 1]));
    assert!(!names(&first).contains(&WITHDRAW.to_string()));
    let mut again = first.carry.clone();
    again.carry.repos.get_mut(R).unwrap().state = State::Assembling;
    let second = turn(answer(&cut, ASSEMBLE, conflicted), &again, &none());
    let withdraw = leg_asked(&second, WITHDRAW);
    assert_eq!(withdraw.bead, "b2");
    assert_eq!(request(&second, WITHDRAW).key, "b2:4");
    assert!(!second.carry.carry.repos[R]
        .conflict_streaks
        .contains_key("b2"));
}

#[test_id(ta6c7oo)]
#[test]
fn a_lone_member_that_conflicts_with_the_base_is_returned_on_that_pass_and_again_if_that_fails() {
    let conflicted = Outcome::Succeeded(
        serde_json::to_string(&Assembled {
            conflicts: vec![("b2".into(), "tip-b2".into())],
            base_conflicts: vec!["b2".into()],
            wt: "wt0".into(),
            base: "base0".into(),
            ..Assembled::default()
        })
        .unwrap(),
    );
    let cut = turn(observed(pooled(&["b2"])), &Kept::default(), &none());
    let first = turn(
        answer(&cut, ASSEMBLE, conflicted.clone()),
        &cut.carry,
        &none(),
    );
    assert_eq!(leg_asked(&first, WITHDRAW).bead, "b2");
    let held = turn(observed(pooled(&["b2"])), &first.carry, &none());
    assert!(!names(&held).contains(&ASSEMBLE.to_string()));

    let refused = turn(
        answer(&first, WITHDRAW, Outcome::Failed("store down".into())),
        &held.carry,
        &waiting(),
    );
    assert_eq!(refused.next_wake_ms, Some(NOW + CADENCE_MS));
    let recut = turn(observed(pooled(&["b2"])), &refused.carry, &none());
    let second = turn(answer(&recut, ASSEMBLE, conflicted), &recut.carry, &none());
    assert_eq!(leg_asked(&second, WITHDRAW).bead, "b2");
}

/// An assemble answer that merged `into` and left `b2` out as conflicting at `tip`.
fn b2_conflicting_at(tip: &str) -> Outcome {
    let body = Assembled {
        merged: merged(&["b1"]),
        conflicts: vec![("b2".into(), tip.into())],
        base: "base0".into(),
        ..Assembled::default()
    };
    Outcome::Succeeded(serde_json::to_string(&body).unwrap())
}

/// The next cut of `cut`'s repo, answering `outcome` over what `prev` carried.
fn recut(cut: &Decision<Kept>, prev: &Kept, outcome: Outcome) -> Decision<Kept> {
    let mut carried = prev.clone();
    carried.carry.repos.get_mut(R).unwrap().state = State::Assembling;
    turn(answer(cut, ASSEMBLE, outcome), &carried, &none())
}

fn b2_streak(d: &Decision<Kept>) -> serde_json::Value {
    serde_json::to_value(&d.carry.carry.repos[R]).unwrap()["conflict_streaks"]["b2"].clone()
}

#[test_id(t4x6bo1)]
#[test]
fn a_member_that_merges_into_a_cut_starts_its_conflict_streak_again() {
    let cut = turn(observed(pooled(&["b1", "b2"])), &Kept::default(), &none());
    let first = turn(
        answer(&cut, ASSEMBLE, b2_conflicting_at("tip-b2")),
        &cut.carry,
        &none(),
    );
    let joined = recut(&cut, &first.carry, assembled_body(&["b1", "b2"]));
    let third = recut(&cut, &joined.carry, b2_conflicting_at("tip-b2"));
    assert!(!names(&third).contains(&WITHDRAW.to_string()), "{:?}", names(&third));
    assert_eq!(b2_streak(&third), serde_json::json!(["tip-b2", 1]));
}

#[test_id(tlily0q)]
#[test]
fn a_conflict_at_a_new_tip_starts_the_streak_again() {
    let cut = turn(observed(pooled(&["b1", "b2"])), &Kept::default(), &none());
    let first = turn(
        answer(&cut, ASSEMBLE, b2_conflicting_at("tip-b2")),
        &cut.carry,
        &none(),
    );
    let second = recut(&cut, &first.carry, b2_conflicting_at("tip-b2-new"));
    assert!(!names(&second).contains(&WITHDRAW.to_string()), "{:?}", names(&second));
    assert_eq!(b2_streak(&second), serde_json::json!(["tip-b2-new", 1]));
}

#[test_id(tqeaej1)]
#[test]
fn a_carry_holding_bare_conflict_counts_loads_and_counts_afresh_at_the_tip() {
    let cut = turn(observed(pooled(&["b1", "b2"])), &Kept::default(), &none());
    let mut stored = serde_json::to_value(&cut.carry).unwrap();
    stored["carry"]["repos"][R]["conflict_streaks"] = serde_json::json!({ "b2": 1 });
    let carried: Kept = serde_json::from_value(stored).unwrap();
    let next = turn(
        answer(&cut, ASSEMBLE, b2_conflicting_at("tip-b2")),
        &carried,
        &none(),
    );
    assert!(!names(&next).contains(&WITHDRAW.to_string()), "{:?}", names(&next));
    assert_eq!(b2_streak(&next), serde_json::json!(["tip-b2", 1]));
}

#[test_id(t70tvpz)]
#[test]
fn a_conflict_is_noted_on_the_member_once_with_the_members_and_files_it_conflicts_over() {
    let conflicted = Outcome::Succeeded(
        serde_json::to_string(&Assembled {
            merged: merged(&["b1"]),
            conflicts: vec![("b2".into(), "tip-b2".into())],
            details: [(
                "b2".to_string(),
                batcher_pure::cut::MergeConflict {
                    tip: "tip-b2".into(),
                    base: "base0".into(),
                    landing_ref: "main".into(),
                    round_files: vec!["worker-git/Cargo.toml".into()],
                    ahead: vec!["b1".into()],
                    ..Default::default()
                },
            )]
            .into(),
            base: "base0".into(),
            ..Assembled::default()
        })
        .unwrap(),
    );
    let mut pool = pooled(&["b1", "b2"]);
    pool.pool[1].version = 4;
    let cut = turn(observed(pool), &Kept::default(), &none());
    let first = turn(
        answer(&cut, ASSEMBLE, conflicted.clone()),
        &cut.carry,
        &none(),
    );
    let left: Vec<batcher_pure::cut::LeftOut> =
        serde_json::from_str(&leg_asked(&first, NOTE_LEFT_OUT).why).unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!((left[0].id.as_str(), left[0].tip.as_str()), ("b2", "tip-b2"));
    let line = left[0].line(R);
    assert!(line.contains("b1") && line.contains("worker-git/Cargo.toml"), "{line}");
    assert!(line.contains("a second consecutive conflict at tip"), "{line}");
    let lost = turn(
        answer(&first, NOTE_LEFT_OUT, Outcome::Failed("no".into())),
        &first.carry,
        &none(),
    );
    assert!(lost.carry.carry.repos[R].conflict_noted.is_empty());
    let mut again = first.carry.clone();
    again.carry.repos.get_mut(R).unwrap().state = State::Assembling;
    let second = turn(answer(&cut, ASSEMBLE, conflicted), &again, &none());
    assert!(!names(&second).contains(&NOTE_LEFT_OUT.to_string()), "{:?}", names(&second));
}

#[test_id(tpklqsy)]
#[test]
fn a_moved_base_is_recorded_with_the_time_it_was_seen() {
    let d = opening(&["b1"]);
    assert_eq!(
        d.carry.carry.repos[R].base_moved,
        Some(("base0".into(), NOW))
    );
}

#[test_id(tsivw1d)]
#[test]
fn an_opened_batch_is_open_and_asks_for_shots_at_the_opened_head() {
    let open = opening(&["b1"]);
    let d = turn(
        answer(&open, BATCH_OPEN, opened_body("9", "h9")),
        &open.carry,
        &none(),
    );
    assert_eq!(state_of(&d.carry), State::Open);
    assert_eq!(names(&d), [SETTLE_WANTED, SHOTS]);
    let shots = leg_asked(&d, SHOTS);
    assert_eq!((shots.pr.as_str(), shots.head.as_str()), ("9", "h9"));
    assert_eq!(request(&d, SHOTS).key, format!("{R}:base0:h9"));
    assert!(
        d.carry.asked.keys().all(|k| !k.starts_with(BATCH_OPEN)),
        "the answered open is forgotten: {:?}",
        d.carry.asked
    );
}

#[test_id(tihb5qz)]
#[test]
fn the_observe_adopts_an_open_batch_whose_pr_holds_the_rounds_members_and_asks_no_second_open() {
    let open = opening(&["b1"]);
    let with_pr = facts(&[batch_row(Some("9"), "b1:tip-b1")], "[]");
    let adopted = turn(observed(pooled(&["b1"])), &open.carry, &with_pr);
    assert_eq!(state_of(&adopted.carry), State::Open);
    assert_eq!(names(&adopted), [SETTLE_WANTED]);
    let refused = step(State::Open, Trigger::BatchOpen).unwrap_err();
    assert!(refused.contains("Open"), "{refused}");
}

#[test_id(tmebp80)]
#[test]
fn a_failed_open_writes_a_red_verdict_tells_once_and_keeps_the_round() {
    let open = opening(&["b1"]);
    let failed = fail_open(&open, &open.carry, " fetch: lock held ");
    assert_eq!(names(&failed), [VERDICT_WRITE, TELL, CONDITION]);
    let v = leg_asked(&failed, VERDICT_WRITE);
    assert_eq!((v.bead.as_str(), v.why.as_str()), ("red", "fetch: lock held"));
    assert_eq!(request(&failed, VERDICT_WRITE).key, format!("{R}:{NOW}"));
    let told = leg_asked(&failed, TELL);
    assert!(told.retried);
    assert_eq!((told.why.as_str(), told.members), ("fetch: lock held", merged(&["b1"])));
    assert_eq!(leg_asked(&failed, CONDITION).why, "fetch: lock held");
    assert_eq!(state_of(&failed.carry), State::Opening);
    let moved = turn(
        answer(&open, BATCH_OPEN, Outcome::Succeeded(r#"{"moved":["b1"]}"#.into())),
        &open.carry,
        &none(),
    );
    assert_eq!(
        leg_asked(&moved, VERDICT_WRITE).why,
        "refused to open — b1 changed since the round was built (new patches); rebuild and retest"
    );
    assert_eq!(state_of(&moved.carry), State::Idle);
    assert_eq!(moved.next_wake_ms, None, "looked at again");
    let no_pr = turn(
        answer(&open, BATCH_OPEN, Outcome::Succeeded("{}".into())),
        &open.carry,
        &waiting(),
    );
    assert_eq!(names(&no_pr), [VERDICT_WRITE, TELL, CONDITION]);
    assert_eq!(no_pr.next_wake_ms, Some(NOW + CADENCE_MS));
}

fn fail_open(open: &Decision<Kept>, carried: &Kept, why: &str) -> Decision<Kept> {
    turn(
        answer(open, BATCH_OPEN, Outcome::Failed(why.into())),
        carried,
        &waiting(),
    )
}

#[test_id(tk3ho1v)]
#[test]
fn a_held_round_is_opened_again_without_a_new_cut_and_the_same_error_is_not_said_twice() {
    const REFUSAL: &str = "forge refuses a batch: this installation already has open PR #47";
    let open = opening(&["b1"]);
    // A second-PR refusal: the wake it schedules is all the retry needs.
    let first = fail_open(&open, &open.carry, REFUSAL);
    assert_eq!(first.next_wake_ms, Some(NOW + CADENCE_MS));
    let retry = look(&first.carry, pooled(&["b1"]));
    assert_eq!(names(&retry), [BATCH_OPEN]);
    assert_eq!(request(&retry, BATCH_OPEN), request(&open, BATCH_OPEN));
    let second = fail_open(&retry, &retry.carry, REFUSAL);
    assert_eq!(names(&second), [CONDITION]);
    assert_eq!(second.next_wake_ms, Some(NOW + CADENCE_MS));
    let again = look(&second.carry, pooled(&["b1"]));
    assert_eq!(names(&again), [BATCH_OPEN]);
    let other = fail_open(&again, &again.carry, "forge down");
    assert_eq!(names(&other), [VERDICT_WRITE, TELL, CONDITION]);
    let back = fail_open(&again, &other.carry, REFUSAL);
    assert_eq!(names(&back), [CONDITION], "already said");
    let third = look(&back.carry, pooled(&["b1"]));
    let opened = turn(
        answer(&third, BATCH_OPEN, opened_body("9", "h9")),
        &third.carry,
        &none(),
    );
    assert_eq!(names(&opened), [CONDITION, SETTLE_WANTED, SHOTS]);
    assert_eq!(leg_asked(&opened, CONDITION).why, "");
    assert_eq!(state_of(&opened.carry), State::Open);
    assert_eq!(opened.carry.carry.repos[R].stuck, None);
    let unclear = turn(
        answer(&opened, CONDITION, Outcome::Failed("store down".into())),
        &opened.carry,
        &none(),
    );
    let cleared = look(&unclear.carry, pooled(&["b1"]));
    assert_eq!(leg_asked(&cleared, CONDITION).why, "");
}

#[test_id(th4xq9b)]
#[test]
fn a_condition_that_was_not_raised_is_raised_at_the_next_observe_of_a_refused_round() {
    let (_, d) = refused(&["b1"], &[]);
    let unraised = turn(
        answer(&d, CONDITION, Outcome::Failed("store down".into())),
        &d.carry,
        &none(),
    );
    let next = look(&unraised.carry, pooled(&["b1"]));
    assert_eq!(names(&next), [CONDITION]);
    assert_eq!(leg_asked(&next, CONDITION).why, "no");
}

#[test_id(tm7pd2s)]
#[test]
fn a_batch_opened_by_hand_clears_the_condition() {
    let open = opening(&["b1"]);
    let failed = fail_open(&open, &open.carry, "lock");
    let by_hand = facts(&[batch_row(Some("7"), "zz:tip-zz")], "[]");
    let d = turn(observed(pooled(&["b1"])), &failed.carry, &by_hand);
    assert_eq!(names(&d), [CONDITION, SETTLE_WANTED, ARM]);
    assert_eq!(leg_asked(&d, CONDITION).why, "");
}

#[test_id(tw8cz4n)]
#[test]
fn a_held_round_whose_members_tips_or_base_changed_is_cut_again_and_stays_quiet_about_the_same_error(
) {
    let open = opening(&["b1", "b2"]);
    let failed = fail_open(&open, &open.carry, "lock");
    let mut tipped = pooled(&["b1", "b2"]);
    tipped.pool[1].tip = "tip-new".into();
    tipped.pool[1].sifted_tip = Some("tip-new".into());
    let mut rebased = pooled(&["b1", "b2"]);
    rebased.base_sha = "base1".into();
    for changed in [tipped, rebased, pooled(&["b1", "b2", "b3"])] {
        let cut = look(&failed.carry, changed);
        assert_eq!(names(&cut), [FETCH, ASSEMBLE]);
        assert_eq!(state_of(&cut.carry), State::Assembling);
    }
    let cut = look(&failed.carry, pooled(&["b1", "b2", "b3"]));
    let built = turn(
        answer(&cut, ASSEMBLE, assembled_body(&["b1", "b2", "b3"])),
        &cut.carry,
        &none(),
    );
    assert_eq!(names(&fail_open(&built, &built.carry, "lock")), [CONDITION]);
}

#[test_id(tn5rj7d)]
#[test]
fn a_held_round_waits_on_a_record_with_no_pr_and_is_dropped_under_the_disabled_hold() {
    let open = opening(&["b1"]);
    let failed = fail_open(&open, &open.carry, "push refused");
    let half = facts(&[batch_row(None, "b1:tip-b1")], "[]");
    let swept = turn(observed(pooled(&[])), &failed.carry, &half);
    assert_eq!(names(&swept), [SETTLE_WANTED]);
    assert_eq!(state_of(&swept.carry), State::Opening);
    assert_eq!(swept.next_wake_ms, Some(NOW + CADENCE_MS));
    let off = turn_as(false, observed(pooled(&["b1"])), &failed.carry, &none());
    assert!(off.effects.is_empty());
    assert_eq!(state_of(&off.carry), State::Disabled);
}

#[test_id(tz2mf8q)]
#[test]
fn a_message_that_was_not_delivered_is_sent_at_the_next_failure_of_the_same_round() {
    let open = opening(&["b1"]);
    let failed = fail_open(&open, &open.carry, "lock");
    let untold = turn(
        answer(&failed, TELL, Outcome::Failed("no mail".into())),
        &failed.carry,
        &none(),
    );
    let retry = look(&untold.carry, pooled(&["b1"]));
    assert_eq!(names(&retry), [BATCH_OPEN]);
    assert_eq!(names(&fail_open(&retry, &retry.carry, "lock")), [TELL, CONDITION]);
}

/// The turn that heard the open of `ids` refused as one that would recur.
fn refused(ids: &[&str], carriers: &[(&str, &str)]) -> (Decision<Kept>, Decision<Kept>) {
    let open = opening(ids);
    let body = serde_json::to_string(&Opened {
        refused: Some(Refused {
            why: "no".into(),
            carriers: carriers
                .iter()
                .map(|(id, why)| (id.to_string(), why.to_string()))
                .collect(),
        }),
        ..Opened::default()
    })
    .unwrap();
    let d = turn(
        answer(&open, BATCH_OPEN, Outcome::Succeeded(body)),
        &open.carry,
        &none(),
    );
    (open, d)
}

fn look(carried: &Kept, repo: Repo) -> Decision<Kept> {
    turn(observed(repo), carried, &none())
}

#[test_id(t7kqm2a)]
#[test]
fn a_refusal_for_one_member_sends_it_back_and_the_batch_is_cut_without_it() {
    let (_, d) = refused(&["b1", "b2", "b3"], &[("b3", "brings x")]);
    assert_eq!(names(&d), [VERDICT_WRITE, WITHDRAW]);
    let back = leg_asked(&d, WITHDRAW);
    assert_eq!((back.bead.as_str(), back.why.as_str()), ("b3", "brings x"));
    assert_eq!(back.members, merged(&["b3"]));
    let still = look(&d.carry, pooled(&["b1", "b2", "b3"]));
    assert!(names(&still).is_empty(), "{:?}", names(&still));
    let without = look(&d.carry, pooled(&["b1", "b2"]));
    assert_eq!(leg_asked(&without, ASSEMBLE).members, merged(&["b1", "b2"]));
}

#[test_id(tp4wd9x)]
#[test]
fn a_refusal_naming_no_member_is_told_once_and_not_cut_again_until_the_round_would_differ() {
    let (_, d) = refused(&["b1", "b2"], &[]);
    assert_eq!(names(&d), [VERDICT_WRITE, TELL, CONDITION]);
    let told = leg_asked(&d, TELL);
    assert_eq!((told.why.as_str(), told.members), ("no", merged(&["b1", "b2"])));
    let same = look(&d.carry, pooled(&["b1", "b2"]));
    assert!(names(&same).is_empty(), "{:?}", names(&same));
    let mut tipped = pooled(&["b1", "b2"]);
    tipped.pool[1].tip = "tip-new".into();
    tipped.pool[1].sifted_tip = Some("tip-new".into());
    let mut rebased = pooled(&["b1", "b2"]);
    rebased.base_sha = "base1".into();
    for changed in [tipped, rebased, pooled(&["b1", "b2", "b3"])] {
        assert_eq!(names(&look(&d.carry, changed)), [FETCH, ASSEMBLE]);
    }
}

#[test_id(tb2rn6c)]
#[test]
fn a_refusal_that_could_not_be_acted_on_is_not_left_silent() {
    let (_, d) = refused(&["b1", "b2"], &[("b2", "brings x")]);
    let fail = |carried: &Kept| {
        let down = Outcome::Failed("store down".into());
        turn(answer(&d, WITHDRAW, down), carried, &none())
    };
    let failed = fail(&d.carry);
    assert!(names(&failed).is_empty(), "it may pass by itself");
    assert_eq!(
        names(&look(&failed.carry, pooled(&["b1", "b2"]))),
        [FETCH, ASSEMBLE]
    );
    let twice = fail(&failed.carry);
    assert_eq!(names(&twice), [TELL]);
    assert!(leg_asked(&twice, TELL).why.contains("b2 could not be sent back"));
    assert!(names(&fail(&twice.carry)).is_empty(), "told once");
    let again = turn(answer(&d, WITHDRAW, lost()), &d.carry, &none());
    assert_eq!(names(&again), [WITHDRAW]);
    let (_, d) = refused(&["b1"], &[]);
    let untold = turn(
        answer(&d, TELL, Outcome::Failed("no mail".into())),
        &d.carry,
        &none(),
    );
    assert_eq!(names(&look(&untold.carry, pooled(&["b1"]))), [FETCH, ASSEMBLE]);
}

#[test_id(tomyonh)]
#[test]
fn a_pr_adopted_by_the_observe_still_gets_shots_from_the_late_open_answer() {
    let open = opening(&["b1"]);
    let with_pr = facts(&[batch_row(Some("9"), "b1:tip-b1")], "[]");
    let adopted = turn(observed(pooled(&["b1"])), &open.carry, &with_pr);
    assert_eq!(state_of(&adopted.carry), State::Open);
    let late = turn(
        answer(&open, BATCH_OPEN, opened_body("9", "h9")),
        &adopted.carry,
        &with_pr,
    );
    assert_eq!(names(&late), [SHOTS]);
    assert_eq!(state_of(&late.carry), State::Open);
    for outcome in [
        Outcome::Succeeded("{}".into()),
        Outcome::Failed("refused".into()),
    ] {
        let none_asked = turn(answer(&open, BATCH_OPEN, outcome), &adopted.carry, &with_pr);
        assert!(none_asked.effects.is_empty());
    }
}

#[test_id(tepco71)]
#[test]
fn a_batch_with_no_pr_yet_or_of_other_members_is_not_adopted_as_the_rounds() {
    let open = opening(&["b1"]);
    let flying = in_flight(BATCH_OPEN);
    let seen = |batch: serde_json::Value| {
        turn(
            observed(pooled(&["b1"])),
            &open.carry,
            &facts(&[batch], &flying),
        )
    };
    let no_pr = seen(batch_row(None, "b1:tip-b1"));
    assert_eq!(state_of(&no_pr.carry), State::Opening);
    assert!(no_pr.effects.is_empty());
    let others = seen(batch_row(Some("9"), "zz:tip-zz"));
    assert_eq!(state_of(&others.carry), State::Opening);
    let ours = seen(batch_row(Some("9"), "b1:tip-b1"));
    assert_eq!(state_of(&ours.carry), State::Open);
}

#[test_id(t0gi6xm)]
#[test]
fn a_waiting_state_is_left_alone_while_its_effect_is_in_flight_asked_or_unknown_and_cut_again_when_none_is(
) {
    let open = opening(&["b1"]);
    let forgotten = Kept {
        asked: BTreeMap::new(),
        ..open.carry.clone()
    };
    let look = |carried: &Kept, f: &Facts| turn(observed(pooled(&["b1"])), carried, f);
    let listed = look(&forgotten, &facts(&[], &in_flight(BATCH_OPEN)));
    assert_eq!(
        state_of(&listed.carry),
        State::Opening,
        "the store lists it"
    );
    assert!(listed.effects.is_empty());
    let held = look(&open.carry, &none());
    assert_eq!(
        state_of(&held.carry),
        State::Opening,
        "a halt holds it: the store lists nothing, the carry remembers"
    );
    let mut unknown = none();
    unknown.reads.remove(OPEN_EFFECTS);
    assert_eq!(state_of(&look(&forgotten, &unknown).carry), State::Opening);
    let recut = look(&forgotten, &none());
    assert_eq!(state_of(&recut.carry), State::Assembling);
    assert_eq!(names(&recut), [FETCH, ASSEMBLE]);
    let cut = assembling(&["b1"]);
    let no_pool = turn(
        observed(pooled(&[])),
        &Kept {
            asked: BTreeMap::new(),
            ..cut.carry
        },
        &none(),
    );
    assert_eq!(state_of(&no_pool.carry), State::Idle);
    assert!(!no_pool.carry.carry.repos.contains_key(R));
}

#[test_id(tq7wk39)]
#[test]
fn an_observe_whose_open_batches_the_store_could_not_list_decides_nothing_and_looks_again() {
    let open = opening(&["b1"]);
    let mut silent = waiting();
    silent.reads.remove(BATCHES);
    let d = turn(observed(pooled(&["b1"])), &open.carry, &silent);
    assert!(d.effects.is_empty());
    assert_eq!(d.carry, open.carry);
    assert_eq!(d.next_wake_ms, Some(NOW + CADENCE_MS));
}

#[test_id(tqu76z8)]
#[test]
fn a_failed_note_clears_what_was_noted_and_a_good_one_leaves_it() {
    let mut repo = pooled(&[]);
    repo.left_out = vec![cut::LeftOut {
        id: "x".into(),
        tip: "tx".into(),
        cause: cut::Cause::NoSift,
    }];
    let noted = turn(observed(repo), &Kept::default(), &none());
    assert!(!noted.carry.carry.repos[R].left_noted.is_empty());
    let good = turn(
        answer(&noted, NOTE_LEFT_OUT, Outcome::Succeeded("{}".into())),
        &noted.carry,
        &none(),
    );
    assert!(good.effects.is_empty());
    assert_eq!(good.carry.carry, noted.carry.carry);
    let bad = turn(
        answer(&noted, NOTE_LEFT_OUT, Outcome::Failed("no".into())),
        &noted.carry,
        &none(),
    );
    assert!(bad.effects.is_empty());
    assert!(bad.carry.carry.repos[R].left_noted.is_empty());
}

#[test_id(ttdclji)]
#[test]
fn an_answer_in_the_wrong_state_changes_nothing_but_forgets_its_request() {
    let cut = assembling(&["b1"]);
    let mut idle = cut.carry.clone();
    idle.carry.repos.get_mut(R).unwrap().state = State::Idle;
    let d = turn(
        answer(&cut, ASSEMBLE, assembled_body(&["b1"])),
        &idle,
        &none(),
    );
    assert!(d.effects.is_empty());
    assert_eq!(d.carry.carry, idle.carry);
    assert!(d.carry.asked.keys().all(|k| !k.starts_with(ASSEMBLE)));
}

#[test_id(to90sxg)]
#[test]
fn a_repo_whose_pool_cannot_reach_an_unlanded_blocker_is_listed_as_blocked() {
    let mut repo = pooled(&["b1"]);
    repo.pool[0].deps = vec!["dep".into()];
    repo.blockers = vec!["dep".into()];
    let d = turn(observed(repo), &Kept::default(), &none());
    assert!(!names(&d).contains(&ASSEMBLE.to_string()));
    assert_eq!(d.carry.carry.repos[R].blocked["b1"], "dep");
}

#[test_id(tci4leg)]
#[test]
fn an_observed_pool_is_taken_at_its_sifted_tips_and_collects_its_blockers() {
    let core_member = |id: &str, deps: Vec<String>| core::Member {
        id: id.into(),
        tip: format!("tip-{id}"),
        title: String::new(),
        priority: None,
        express: false,
        base_fix: false,
        certified_at: 0,
        stack: Default::default(),
        blocked_by: deps,
        provisional: false,
        entangled: vec![],
    };
    let repo = observed_repo(
        vec![
            core_member("b1", vec!["d".into()]),
            core_member("b2", vec![]),
        ],
        vec![],
        None,
        "base9".into(),
    );
    assert_eq!(repo.blockers, ["d"]);
    assert_eq!(repo.branch_tips["b2"], "tip-b2");
    assert!(repo
        .pool
        .iter()
        .all(|m| m.sifted_tip.as_deref() == Some(m.tip.as_str())));
    let d = turn(observed(repo), &Kept::default(), &none());
    assert_eq!(leg_asked(&d, ASSEMBLE).members, merged(&["b2"]));
}

#[test_id(tca6o3n)]
#[test]
fn an_assemble_or_an_open_shadowed_under_observe_is_not_asked_again_and_leaves_its_wait() {
    let cut = assembling(&["b1"]);
    let assemble = turn(
        answer(&cut, ASSEMBLE, Outcome::Shadowed),
        &cut.carry,
        &none(),
    );
    assert!(
        !names(&assemble).contains(&ASSEMBLE.to_string()),
        "{:?}",
        names(&assemble)
    );
    assert_ne!(state_of(&assemble.carry), State::Assembling);
    let open = opening(&["b1"]);
    let opened = turn(
        answer(&open, BATCH_OPEN, Outcome::Shadowed),
        &open.carry,
        &none(),
    );
    assert!(
        !names(&opened).contains(&BATCH_OPEN.to_string()),
        "{:?}",
        names(&opened)
    );
    assert_ne!(state_of(&opened.carry), State::Opening);
}
