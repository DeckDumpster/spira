use super::super::*;
use super::*;
use decider::Facts;
use unit_model::Exit;

mod assemble;
mod carried;
mod cut;
mod facts;
mod images;
mod kit;
mod landing;
mod leg_end;
mod named;
mod next_look;
mod rebase;
mod selection;
mod solo;
mod table;
mod undriven;

use kit::*;

const R: &str = "repo-a";
const NOW: u64 = 1_000_000_000;

fn facts(batches: &str, open: &str) -> Facts {
    Facts {
        reads: [
            (POOL.to_string(), "[]".to_string()),
            (BATCHES.to_string(), batches.to_string()),
            (OPEN_EFFECTS.to_string(), open.to_string()),
        ]
        .into(),
        ..Facts::default()
    }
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
        ..Default::default()
    }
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

fn leg_asked(d: &Decision<Kept>, name: &str) -> Leg {
    let r = d
        .effects
        .iter()
        .find_map(|e| match e {
            Effect::Request(r) if r.name == name => Some(r),
            _ => None,
        })
        .unwrap_or_else(|| panic!("{name} was not asked: {:?}", names(d)));
    serde_json::from_str(&r.input).unwrap()
}

fn listed(state: &str) -> String {
    listed_ejecting(state, serde_json::json!([]))
}

fn listed_ejecting(state: &str, ejected: serde_json::Value) -> String {
    serde_json::json!([{
        "batch_id": "B1",
        "repo": R,
        "state": state,
        "head": "head0",
        "members": [{"batch_id": "B1", "bead_id": "b1", "tip": "tip-b1"}],
        "queue_ejected": ejected,
    }])
    .to_string()
}

#[test_id(tl6d5ms)]
#[test]
fn a_unit_ran_whose_round_the_facts_show_as_settled_changes_nothing() {
    let (carry, unit) = certifying_b1();
    let heard = || ran_heard(&unit, Exit::Code(0), "");
    let open = turn(heard(), &carry, &facts(&listed("CI_RUNNING"), "[]"));
    assert_ne!(open.carry, carry, "an open round moves on its leg's end");
    assert!(
        names(&open).contains(&LC_CERTIFY.to_string()),
        "{:?}",
        names(&open)
    );
    for state in ["LANDED", "ABANDONED"] {
        let settled = turn(heard(), &carry, &facts(&listed(state), "[]"));
        assert_eq!(settled.carry, carry, "{state}");
        assert!(settled.effects.is_empty(), "{state}: {:?}", names(&settled));
    }
}

#[test_id(tc1bn3r)]
#[test]
fn a_tick_with_a_leg_already_in_flight_asks_for_no_second_leg() {
    let none = quiet();
    let cut = turn(observe_answer(pooled(&["b1"])), &Kept::default(), &none);
    assert!(names(&cut).contains(&ASSEMBLE.to_string()));
    let flying = serde_json::json!([{
        "task": NAME,
        "ekey": "k",
        "stream": STREAM,
        "spec": {"name": ASSEMBLE, "input": serde_json::to_string(&leg_asked(&cut, ASSEMBLE)).unwrap()},
    }])
    .to_string();
    let again = |carried: &Kept, open: &str| {
        names(&turn(
            observe_answer(pooled(&["b1"])),
            carried,
            &facts("[]", open),
        ))
        .into_iter()
        .filter(|n| n == FETCH || n == ASSEMBLE)
        .collect::<Vec<_>>()
    };
    assert!(again(&cut.carry, &flying).is_empty(), "the store lists it");
    assert!(
        again(&cut.carry, "[]").is_empty(),
        "a halt holds it: the store lists nothing, the carry remembers"
    );
    let forgotten = Kept {
        asked: BTreeMap::new(),
        ..cut.carry.clone()
    };
    assert_eq!(
        again(&forgotten, "[]"),
        [FETCH, ASSEMBLE],
        "a request nothing holds is asked for again"
    );
}

#[test_id(tr7u2xe)]
#[test]
fn a_wake_asks_the_observe_with_the_pool_the_store_listed_and_reads_each_leg_in_flight() {
    let (carry, unit) = certifying_b1();
    let pool = r#"[{"bead_id":"b1"}]"#;
    let mut f = quiet();
    f.reads.insert(POOL.into(), pool.into());
    let woke = turn(Event::Woke, &carry, &f);
    assert_eq!(names(&woke), [OBSERVE, UNIT_FACTS]);
    let Effect::Probe(observe) = &woke.effects[0] else {
        panic!("{:?}", woke.effects[0])
    };
    let asked: ObserveIn = serde_json::from_str(&observe.input).unwrap();
    assert_eq!(
        (
            asked.pool.as_deref(),
            asked.now_ms,
            asked.enabled,
            asked.carry
        ),
        (Some(pool), NOW, true, carry.carry)
    );
    let Effect::Probe(reads) = &woke.effects[1] else {
        panic!("{:?}", woke.effects[1])
    };
    assert!(
        reads.input.contains(&unit) || reads.key.contains("unit.facts"),
        "{reads:?}"
    );
}

#[test_id(t0m8vkc)]
#[test]
fn a_hand_off_asks_the_observe_at_once_and_the_enabled_key_is_read_when_the_decider_is_built() {
    for tag in [WORK_SUBMITTED, CUT_WANTED] {
        let heard = turn(
            Event::Heard {
                tag: tag.into(),
                body: String::new(),
            },
            &Kept::default(),
            &quiet(),
        );
        assert_eq!(names(&heard), [OBSERVE], "{tag}");
    }
    let keys = |enable: &str| {
        Values::of(KEYS.iter().map(|k| {
            (
                *k,
                if *k == "SPIRA_BATCHER_ENABLE" {
                    enable
                } else {
                    "1"
                },
            )
        }))
    };
    assert!(Decide::configure(&keys("1")).unwrap().enabled);
    assert!(!Decide::configure(&keys(" 0 ")).unwrap().enabled);
}

#[test_id(tv5k1qz)]
#[test]
fn the_round_now_is_the_open_one_the_store_lists_with_who_ejected_each_member() {
    let ejected = serde_json::json!([
        {"bead_id": "b2", "by": "batcher"},
        {"bead_id": "b3", "by": "an-operator"},
    ]);
    let facts = facts(&listed_ejecting("CI_RUNNING", ejected), "[]");
    let round = round_now(Ok(&facts), R, "B1").expect("an open round");
    assert_eq!(
        (
            round.head.as_str(),
            round.members.clone(),
            round.tips.clone()
        ),
        ("head0", vec!["b1".to_string()], vec!["tip-b1".to_string()])
    );
    assert_eq!(round.ejected, ["b2", "b3"]);
    assert_eq!(round.ejected_by, ["batcher", "an-operator"]);
    assert!(lost_only_to_batcher(&[("b2".into(), "t".into())], &round));
    assert!(!lost_only_to_batcher(&[("b3".into(), "t".into())], &round));
    assert!(round_now(Ok(&facts), R, "B2").is_none());
    assert!(round_now(Ok(&facts), "other", "B1").is_none());
}

#[test_id(tlkag1n)]
#[test]
fn an_observe_that_fails_or_times_out_is_looked_at_again_a_cadence_later_while_work_waits() {
    let mut waiting = quiet();
    waiting
        .reads
        .insert(POOL.into(), r#"[{"bead_id":"b1"}]"#.into());
    for outcome in [
        Outcome::Failed("no".into()),
        Outcome::TimedOut {
            lost_at_restart: false,
        },
    ] {
        for (facts, wake) in [(&waiting, Some(NOW + CADENCE_MS)), (&quiet(), None)] {
            let d = turn(
                answered(OBSERVE, "", outcome.clone()),
                &Kept::default(),
                facts,
            );
            assert!(d.effects.is_empty());
            assert_eq!(d.next_wake_ms, wake);
        }
    }
}

#[test_id(turayb1)]
#[test]
fn a_leg_that_timed_out_is_looked_at_again_a_cadence_later() {
    let (carry, _) = certifying_b1();
    let none = quiet();
    let input = serde_json::to_string(&Leg {
        repo: R.into(),
        ..Leg::default()
    })
    .unwrap();
    let timed_out = turn(
        answered(
            CERTIFY,
            &input,
            Outcome::TimedOut {
                lost_at_restart: false,
            },
        ),
        &carry,
        &none,
    );
    assert_eq!(timed_out.next_wake_ms, Some(NOW + CADENCE_MS));
}
