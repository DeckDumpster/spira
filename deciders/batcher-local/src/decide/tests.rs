use super::super::*;
use super::*;
use decider::Facts;
use unit_model::Exit;

mod assemble;
mod cut;
mod kit;
mod landing;
mod leg_end;

const R: &str = "repo-a";
const NOW: u64 = 1_000_000_000;

fn config() -> Config {
    let pinned: BTreeMap<String, String> = KEYS
        .iter()
        .map(|k| (k.to_string(), "1".to_string()))
        .collect();
    Config {
        policy: Policy::pinned(&pinned),
        enabled: true,
        pinned,
    }
}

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

fn turn(event: Event, carried: &Kept, facts: &Facts) -> Decision<Kept> {
    Decide::default().decide(&Input {
        event: &event,
        now_ms: NOW,
        facts: Ok(facts),
        delivered: &[],
        carried,
        config: &config(),
    })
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

fn snapshot() -> String {
    let repo = Repo {
        pool: vec![member("b1")],
        base_sha: "base0".into(),
        ..Repo::default()
    };
    let snap = Snapshot {
        repos: [(R.to_string(), repo)].into(),
        now_ms: NOW,
        ..Snapshot::default()
    };
    serde_json::to_string(&snap).unwrap()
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

/// A round of `b1` whose certify leg is running, as the machine carries it.
fn certifying() -> (Kept, String) {
    let none = facts("[]", "[]");
    let cut = turn(
        answered(OBSERVE, "", Outcome::Succeeded(snapshot())),
        &Kept::default(),
        &none,
    );
    let assemble = leg_asked(&cut, ASSEMBLE);
    let assembled = Assembled {
        merged: vec![("b1".into(), "tip-b1".into())],
        wt: "wt0".into(),
        base: "base0".into(),
        ..Assembled::default()
    };
    let input = serde_json::to_string(&assemble).unwrap();
    let merged = turn(
        answered(
            ASSEMBLE,
            &input,
            Outcome::Succeeded(serde_json::to_string(&assembled).unwrap()),
        ),
        &cut.carry,
        &none,
    );
    let open = leg_asked(&merged, ROUND_OPEN);
    let opened = Opened {
        batch: "B1".into(),
        ..Opened::default()
    };
    let started = turn(
        answered(
            ROUND_OPEN,
            &serde_json::to_string(&open).unwrap(),
            Outcome::Succeeded(serde_json::to_string(&opened).unwrap()),
        ),
        &merged.carry,
        &none,
    );
    let unit = leg_asked(&started, CERTIFY).unit;
    (started.carry, unit)
}

fn ran_body(unit: &str) -> String {
    let ran = UnitRan {
        handle: UnitHandle::of(NAME, unit).unwrap(),
        exit: Exit::Code(0),
        duration_ms: 1,
    };
    serde_json::to_string(&ran).unwrap()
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
    let (carry, unit) = certifying();
    let heard = || Event::Heard {
        tag: UNIT_RAN.into(),
        body: ran_body(&unit),
    };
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
    let none = facts("[]", "[]");
    let cut = turn(
        answered(OBSERVE, "", Outcome::Succeeded(snapshot())),
        &Kept::default(),
        &none,
    );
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
            answered(OBSERVE, "", Outcome::Succeeded(snapshot())),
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
    let (carry, unit) = certifying();
    let pool = r#"[{"bead_id":"b1"}]"#;
    let mut f = facts("[]", "[]");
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
            &facts("[]", "[]"),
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

#[test_id(turayb1)]
#[test]
fn a_leg_that_timed_out_is_looked_at_again_a_cadence_later() {
    let (carry, _) = certifying();
    let none = facts("[]", "[]");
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
