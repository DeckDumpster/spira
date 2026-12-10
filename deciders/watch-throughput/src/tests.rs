use std::collections::BTreeMap;

use super::*;

const NOW: u64 = 10_000_000;

fn cfg() -> Config {
    Config {
        stall_s: 600,
        abandon_count: 3,
        abandon_window_s: 1800,
        ratio_min_pct: 50,
        ratio_min_runs: 4,
        passed_grace_s: 300,
        activation_bound_s: 120,
    }
}

fn waiting_landing(repo: &str, since: u64, last_landing: u64) -> RepoLanding {
    RepoLanding {
        repo: repo.into(),
        last_landing,
        waiting: 1,
        oldest: Some(Waiting {
            bead: "b1".into(),
            since: Some(since),
        }),
        beads: vec!["b1".into()],
        ..Default::default()
    }
}

fn readable(landings: Vec<RepoLanding>) -> Snapshot {
    Snapshot {
        readable: true,
        landings,
        ..Default::default()
    }
}

fn unreadable() -> Snapshot {
    Snapshot {
        why: "refused".into(),
        ..Default::default()
    }
}

/// What a turn answered: the carry, the effects and the wake.
struct Turn {
    carry: Carry,
    acts: Vec<Effect>,
    wake: Option<u64>,
}

fn call(event: Event, facts: &Facts, carried: &Carry, now_ms: u64, config: &Config) -> Turn {
    let d = Decide::default().decide(&Input {
        event: &event,
        now_ms,
        facts: Ok(facts),
        delivered: &[],
        carried,
        config,
    });
    Turn {
        carry: d.carry,
        acts: d.effects,
        wake: d.next_wake_ms,
    }
}

fn answered(name: &str, input: String, outcome: Outcome) -> Event {
    Event::Answered {
        asked: Asked {
            name: name.into(),
            input,
        },
        outcome,
    }
}

/// The turn on the observe's answer `snap`.
fn turn(carried: &Carry, snap: &Snapshot, now_ms: u64, config: &Config) -> Turn {
    let body = serde_json::to_string(snap).unwrap();
    call(
        answered(OBSERVE, String::new(), Outcome::Succeeded(body)),
        &Facts::default(),
        carried,
        now_ms,
        config,
    )
}

/// A request or publish asked for, with its key and input.
struct Act {
    key: String,
    input: String,
}

fn named(v: &Turn, name: &str) -> Vec<Act> {
    v.acts
        .iter()
        .filter_map(|e| match e {
            Effect::Request(r) if r.name == name => Some(Act {
                key: r.key.clone(),
                input: r.input.clone(),
            }),
            Effect::Publish(c) if name == PUBLISH => Some(Act {
                key: c.prefix.clone(),
                input: serde_json::to_string(c).unwrap(),
            }),
            _ => None,
        })
        .collect()
}

fn ids(c: &Carry) -> Vec<String> {
    c.conditions.iter().map(|s| s.id.clone()).collect()
}

fn filed(repo: &str, last: u64) -> Carry {
    Carry {
        stalled: BTreeMap::from([(repo.to_string(), last)]),
        ..Default::default()
    }
}

fn unlanded(age_s: u64) -> Unlanded {
    Unlanded {
        repo: "r".into(),
        batch: "bt".into(),
        state: "CERTIFIED".into(),
        age_s,
    }
}

#[test_id(tfy9oe0)]
#[test]
fn waiting_counts_from_the_later_of_entry_and_last_landing() {
    let at_bound = turn(
        &Carry::default(),
        &readable(vec![waiting_landing("r", 100, 400)]),
        1_000_000,
        &cfg(),
    );
    assert_eq!(named(&at_bound, FILE).len(), 1);
    let landed_later = turn(
        &Carry::default(),
        &readable(vec![waiting_landing("r", 100, 401)]),
        1_000_000,
        &cfg(),
    );
    assert!(named(&landed_later, FILE).is_empty());
    assert_eq!(
        waited_s(&waiting_landing("r", 100, 400), 1_000_000),
        Some(600)
    );
    assert_eq!(waited_s(&RepoLanding::default(), 1_000_000), None);
}

#[test_id(tgteuvu)]
#[test]
fn a_stalled_landing_files_one_keyed_incident() {
    let snap = readable(vec![waiting_landing("r", 8000, 0)]);
    let v = turn(&Carry::default(), &snap, NOW, &cfg());
    let f = named(&v, FILE);
    assert_eq!(f.len(), 1);
    assert_eq!(f[0].key, format!("{NAME}:file:r:0"));
    let filing: Filing = serde_json::from_str(&f[0].input).unwrap();
    assert!(filing.title.contains("landing stalled on r"));
    assert_eq!(filing.reference(), "incident:throughput-stall:r:0");
}

#[test_id(tz1fjiq)]
#[test]
fn a_landing_not_yet_waiting_the_stall_bound_files_nothing() {
    let snap = readable(vec![waiting_landing("r", 9500, 0)]);
    let v = turn(&Carry::default(), &snap, NOW, &cfg());
    assert!(named(&v, FILE).is_empty());
    assert!(v.carry.conditions.is_empty());
    let past = turn(&Carry::default(), &snap, NOW + 100_000, &cfg());
    assert_eq!(named(&past, FILE).len(), 1);
}

#[test_id(tlzxlkb)]
#[test]
fn an_episode_already_filed_is_not_filed_again() {
    let snap = readable(vec![waiting_landing("r", 8000, 0)]);
    let v = turn(&filed("r", 0), &snap, NOW, &cfg());
    assert!(named(&v, FILE).is_empty());
    assert!(named(&v, CLOSE).is_empty());
    assert_eq!(
        named(&turn(&Carry::default(), &snap, NOW, &cfg()), FILE).len(),
        1
    );
}

#[test_id(tncrsmr)]
#[test]
fn a_filed_episode_stands_as_a_condition_and_publishes_once() {
    let snap = readable(vec![waiting_landing("r", 8000, 0)]);
    let first = turn(&filed("r", 0), &snap, NOW, &cfg());
    assert_eq!(ids(&first.carry), vec!["stall/r"]);
    assert_eq!(named(&first, PUBLISH).len(), 1);
    let second = turn(&first.carry, &snap, NOW + 60_000, &cfg());
    assert!(second.acts.is_empty());
    assert_eq!(second.carry, first.carry);
}

#[test_id(th2d0k6)]
#[test]
fn a_new_landing_ends_the_episode_and_queues_one_close() {
    let mut after = waiting_landing("r", 8000, 9000);
    after.oldest = None;
    let v = turn(&filed("r", 0), &readable(vec![after]), NOW, &cfg());
    assert!(v.carry.stalled.is_empty());
    let close = named(&v, CLOSE);
    assert_eq!(close.len(), 1);
    assert_eq!(
        close[0].key,
        format!("{NAME}:close:incident:throughput-stall:r:0")
    );
    assert!(v
        .carry
        .closing
        .contains_key("incident:throughput-stall:r:0"));
    assert!(close[0].input.contains("the landing stall on r ended"));
}

#[test_id(tkfrd8x)]
#[test]
fn a_close_is_asked_again_until_it_is_answered() {
    let mut after = waiting_landing("r", 8000, 9000);
    after.oldest = None;
    let v = turn(&filed("r", 0), &readable(vec![after.clone()]), NOW, &cfg());
    let again = turn(&v.carry, &readable(vec![after]), NOW + 60_000, &cfg());
    assert_eq!(named(&again, CLOSE).len(), 1);
    assert_eq!(again.carry.closing, v.carry.closing);
}

#[test_id(tj5j2qe)]
#[test]
fn a_stall_within_the_grace_after_a_halt_files_nothing() {
    let carry = Carry {
        resumed_at: NOW / 1000 - 100,
        ..Default::default()
    };
    let snap = readable(vec![waiting_landing("r", 8000, 0)]);
    let v = turn(&carry, &snap, NOW, &cfg());
    assert!(named(&v, FILE).is_empty());
    let past_grace = Carry {
        resumed_at: NOW / 1000 - 600,
        ..Default::default()
    };
    assert_eq!(named(&turn(&past_grace, &snap, NOW, &cfg()), FILE).len(), 1);
}

#[test_id(twhh8yk)]
#[test]
fn a_halted_world_asks_nothing_and_remembers_when_it_was_seen() {
    let mut snap = readable(vec![waiting_landing("r", 8000, 0)]);
    snap.halt = Some(Halt {
        since: 9000,
        why: "maint".into(),
    });
    let v = turn(&Carry::default(), &snap, NOW, &cfg());
    assert!(v.acts.is_empty());
    assert!(v.carry.halted.contains("maint"));
    assert_eq!(v.carry.resumed_at, NOW / 1000);
    assert_eq!(turn(&v.carry, &snap, NOW, &cfg()).wake, None);
}

#[test_id(t2rvrnz)]
#[test]
fn leaving_the_halt_clears_the_held_text() {
    let carry = Carry {
        halted: "held".into(),
        ..Default::default()
    };
    let v = turn(&carry, &readable(vec![]), NOW, &cfg());
    assert!(v.carry.halted.is_empty());
}

#[test_id(tagv3up)]
#[test]
fn a_stall_whose_beads_all_wait_on_live_prerequisites_is_reported_once_and_files_nothing() {
    let mut snap = readable(vec![waiting_landing("r", 8000, 0)]);
    snap.blocked.insert("b1".into(), "dep".into());
    snap.states.insert("dep".into(), "WORKING".into());
    let first = turn(&Carry::default(), &snap, NOW, &cfg());
    assert!(named(&first, FILE).is_empty());
    let report = named(&first, PUBLISH);
    assert_eq!(report.len(), 1);
    assert!(report[0].input.contains("landing waits on a dependency"));
    assert!(first.carry.waiting_on.contains_key("r"));
    let second = turn(&first.carry, &snap, NOW + 60_000, &cfg());
    assert!(second.acts.is_empty());
    assert!(second.carry.waiting_on.contains_key("r"));
}

#[test_id(tgkvh7a)]
#[test]
fn a_waiting_bead_with_an_idle_prerequisite_files_as_any_stall() {
    let mut snap = readable(vec![waiting_landing("r", 8000, 0)]);
    snap.blocked.insert("b1".into(), "dep".into());
    snap.states.insert("dep".into(), "MERGED".into());
    let v = turn(&Carry::default(), &snap, NOW, &cfg());
    assert_eq!(named(&v, FILE).len(), 1);
    assert!(v.carry.waiting_on.is_empty());
}

#[test_id(t6vys6c)]
#[test]
fn the_filing_names_the_prerequisite_holding_the_oldest_bead() {
    let mut snap = readable(vec![waiting_landing("r", 8000, 0)]);
    snap.blocked.insert("b1".into(), "dep".into());
    let v = turn(&Carry::default(), &snap, NOW, &cfg());
    let f: Filing = serde_json::from_str(&named(&v, FILE)[0].input).unwrap();
    assert!(f.title.contains("blocked by dep (unknown)"));
    assert!(f.title.contains("waiting 2000s"));
}

#[test_id(t4cvsi5)]
#[test]
fn record_files_nothing_live_names_are_cleared_in_one_keyed_act() {
    let mut snap = readable(vec![]);
    snap.records.clear = vec!["q/r/old".into()];
    let v = turn(&Carry::default(), &snap, NOW, &cfg());
    let clear = named(&v, CLEAR);
    assert_eq!(clear.len(), 1);
    assert_eq!(clear[0].key, format!("{NAME}:clear:{NOW}"));
    assert!(clear[0].input.contains("q/r/old"));
    let none = turn(&Carry::default(), &readable(vec![]), NOW, &cfg());
    assert!(named(&none, CLEAR).is_empty());
}

#[test_id(t2t4j8i)]
#[test]
fn a_record_refused_clearing_is_held_and_published() {
    let mut snap = readable(vec![]);
    snap.records.held = vec!["q/r/open: round open".into()];
    let v = turn(&Carry::default(), &snap, NOW, &cfg());
    assert_eq!(v.carry.conditions.len(), 1);
    assert!(v.carry.conditions[0].line.contains("refused clearing"));
    assert_eq!(named(&v, PUBLISH).len(), 1);
}

#[test_id(tt6m0i2)]
#[test]
fn abandoned_rounds_with_no_landing_page_at_the_count() {
    let round = |abandoned_recent, landed_recent| RepoRounds {
        repo: "r".into(),
        abandoned_recent,
        landed_recent,
        ..Default::default()
    };
    let held = |r| {
        let mut snap = readable(vec![]);
        snap.repos = vec![r];
        ids(&turn(&Carry::default(), &snap, NOW, &cfg()).carry)
    };
    assert_eq!(held(round(3, 0)), vec!["starved/r"]);
    assert!(held(round(2, 0)).is_empty());
    assert!(held(round(9, 1)).is_empty());
}

#[test_id(ti4e7nm)]
#[test]
fn a_low_landed_ratio_pages_only_once_there_are_enough_runs() {
    let round = |landed, green_runs| RepoRounds {
        repo: "r".into(),
        landed,
        green_runs,
        ..Default::default()
    };
    let held = |r| {
        let mut snap = readable(vec![]);
        snap.repos = vec![r];
        ids(&turn(&Carry::default(), &snap, NOW, &cfg()).carry)
    };
    assert_eq!(held(round(1, 4)), vec!["diluted/r"]);
    assert!(held(round(2, 4)).is_empty());
    assert!(held(round(0, 3)).is_empty());
}

#[test_id(tetoqsp)]
#[test]
fn a_passed_round_unlanded_past_the_grace_pages_and_a_fresh_one_does_not() {
    let mut snap = readable(vec![]);
    snap.unlanded = vec![unlanded(300)];
    let v = turn(&Carry::default(), &snap, NOW, &cfg());
    assert_eq!(ids(&v.carry), vec!["unlanded/bt"]);
    assert!(v.carry.conditions[0].line.contains("still CERTIFIED"));
    snap.unlanded = vec![unlanded(299)];
    let fresh = turn(&Carry::default(), &snap, NOW, &cfg());
    assert!(fresh.carry.conditions.is_empty());
}

#[test_id(tbjkbve)]
#[test]
fn the_grace_after_a_halt_holds_back_a_new_unlanded_page_but_not_a_standing_one() {
    let mut snap = readable(vec![]);
    snap.unlanded = vec![unlanded(900)];
    let fresh = Carry {
        resumed_at: NOW / 1000 - 10,
        ..Default::default()
    };
    assert!(turn(&fresh, &snap, NOW, &cfg()).carry.conditions.is_empty());
    let standing = Carry {
        conditions: vec![Standing {
            id: "unlanded/bt".into(),
            subject: "r".into(),
            line: "old".into(),
        }],
        ..fresh
    };
    let v = turn(&standing, &snap, NOW, &cfg());
    assert_eq!(v.carry.conditions[0].line, "old");
    let no_halt = turn(&Carry::default(), &snap, NOW, &cfg());
    assert_eq!(ids(&no_halt.carry), ["unlanded/bt"]);
}

#[test_id(t98inrf)]
#[test]
fn an_undated_waiting_bead_holds_a_data_defect_and_is_not_judged_stalled() {
    let mut l = waiting_landing("r", 0, 0);
    l.oldest = Some(Waiting {
        bead: "b1".into(),
        since: None,
    });
    l.undated = Some("b1".into());
    let v = turn(&Carry::default(), &readable(vec![l]), NOW, &cfg());
    assert!(named(&v, FILE).is_empty());
    assert_eq!(ids(&v.carry), vec!["undated/r"]);
}

#[test_id(tenlsa2)]
#[test]
fn an_unreadable_landing_is_blind_only_after_the_stall_bound() {
    let first = turn(&Carry::default(), &unreadable(), NOW, &cfg());
    assert!(!first.carry.blind);
    assert_eq!(first.carry.blind_since_ms, Some(NOW));
    assert!(first.carry.conditions.is_empty());
    let at_bound = turn(&first.carry, &unreadable(), NOW + 600_000, &cfg());
    assert!(!at_bound.carry.blind);
    let past = turn(&first.carry, &unreadable(), NOW + 600_001, &cfg());
    assert!(past.carry.blind);
    assert_eq!(ids(&past.carry), vec!["blind"]);
    assert!(past.carry.conditions[0].line.contains("(refused)"));
    assert_eq!(named(&past, PUBLISH).len(), 1);
}

#[test_id(ti2bevk)]
#[test]
fn blind_held_is_silent_while_it_goes_on_and_ends_on_the_next_good_read() {
    let first = turn(&Carry::default(), &unreadable(), NOW, &cfg());
    let blind = turn(&first.carry, &unreadable(), NOW + 700_000, &cfg());
    let still = turn(&blind.carry, &unreadable(), NOW + 760_000, &cfg());
    assert!(still.acts.is_empty());
    assert_eq!(still.carry.conditions, blind.carry.conditions);
    let good = turn(&still.carry, &readable(vec![]), NOW + 820_000, &cfg());
    assert!(!good.carry.blind);
    assert_eq!(good.carry.blind_since_ms, None);
    assert!(good.carry.conditions.is_empty());
    assert_eq!(named(&good, PUBLISH).len(), 1);
}

#[test_id(tmfd76k)]
#[test]
fn a_store_down_inside_an_activation_restart_says_nothing_then_pages_past_the_bound() {
    let activation = Activation {
        sha: "abc".into(),
        since: 9990,
    };
    let mut snap = unreadable();
    snap.store_down = true;
    snap.activation = Some(activation.clone());
    let during = turn(&Carry::default(), &snap, NOW, &cfg());
    assert_eq!(during.carry.restarting, Some(activation));
    assert!(during.carry.conditions.is_empty());
    assert!(!during.carry.blind);
    let mut later = unreadable();
    later.store_down = true;
    let after = turn(&during.carry, &later, NOW + 200_000, &cfg());
    assert!(after.carry.blind);
    assert!(after.carry.conditions[0]
        .line
        .contains("outran its bound 120s"));
    let again = turn(&after.carry, &later, NOW + 260_000, &cfg());
    assert!(again.acts.is_empty());
}

#[test_id(tnyp0kr)]
#[test]
fn a_good_read_forgets_the_restart() {
    let carry = Carry {
        restarting: Some(Activation {
            sha: "abc".into(),
            since: 1,
        }),
        ..Default::default()
    };
    let v = turn(&carry, &readable(vec![]), NOW, &cfg());
    assert_eq!(v.carry.restarting, None);
}

#[test_id(tn6yfu2)]
#[test]
fn due_wakes_when_the_oldest_waiting_bead_reaches_the_stall_bound() {
    let snap = readable(vec![waiting_landing("r", 9500, 0)]);
    assert_eq!(
        turn(&Carry::default(), &snap, NOW, &cfg()).wake,
        Some(10_100_000)
    );
}

#[test_id(tuewbmy)]
#[test]
fn due_is_none_when_nothing_is_waiting_on_a_lapse() {
    assert_eq!(
        turn(&Carry::default(), &readable(vec![]), NOW, &cfg()).wake,
        None
    );
    let waiting = readable(vec![waiting_landing("r", 9500, 0)]);
    assert!(turn(&Carry::default(), &waiting, NOW, &cfg())
        .wake
        .is_some());
}

#[test_id(tehayu2)]
#[test]
fn due_never_asks_for_a_moment_already_past() {
    let snap = readable(vec![waiting_landing("r", 8000, 0)]);
    assert_eq!(turn(&Carry::default(), &snap, NOW, &cfg()).wake, None);
    let ahead = readable(vec![waiting_landing("r", 9500, 0)]);
    assert_eq!(
        turn(&Carry::default(), &ahead, NOW, &cfg()).wake,
        Some(10_100_000)
    );
}

#[test_id(t2d5lt6)]
#[test]
fn due_takes_the_earliest_of_the_stall_round_windows_and_the_passed_grace() {
    let mut snap = readable(vec![waiting_landing("r", 9500, 0)]);
    snap.oldest_recent_round = Some(9000);
    snap.oldest_round = Some(9000);
    snap.unlanded = vec![unlanded(100)];
    assert_eq!(
        turn(&Carry::default(), &snap, NOW, &cfg()).wake,
        Some(10_100_000)
    );
    snap.landings.clear();
    assert_eq!(
        turn(&Carry::default(), &snap, NOW, &cfg()).wake,
        Some(10_200_000)
    );
    snap.unlanded.clear();
    assert_eq!(
        turn(&Carry::default(), &snap, NOW, &cfg()).wake,
        Some(10_801_000)
    );
}

#[test_id(tr9d3ab)]
#[test]
fn due_after_a_halt_waits_out_the_grace_for_a_stalled_landing() {
    let snap = readable(vec![waiting_landing("r", 8000, 0)]);
    let carry = Carry {
        resumed_at: NOW / 1000 - 100,
        ..Default::default()
    };
    assert_eq!(
        turn(&carry, &snap, NOW, &cfg()).wake,
        Some((NOW / 1000 - 100 + 600) * 1000)
    );
}

#[test_id(tsggnhi)]
#[test]
fn due_while_unreadable_is_the_blind_bound_and_the_activation_bound() {
    let carry = Carry {
        blind_since_ms: Some(NOW),
        ..Default::default()
    };
    assert_eq!(
        turn(&carry, &unreadable(), NOW, &cfg()).wake,
        Some(NOW + 600_001)
    );
    let mut snap = unreadable();
    snap.store_down = true;
    snap.activation = Some(Activation {
        sha: "a".into(),
        since: 9990,
    });
    assert_eq!(turn(&carry, &snap, NOW, &cfg()).wake, Some(10_111_000));
    let blind = Carry {
        blind: true,
        ..carry
    };
    assert_eq!(turn(&blind, &unreadable(), NOW, &cfg()).wake, None);
}

#[test_id(tof39hg)]
#[test]
fn a_wake_asks_the_observe_with_the_configured_bounds_and_what_is_published_and_arms_no_wake() {
    let held = turn(
        &filed("r", 0),
        &readable(vec![waiting_landing("r", 8000, 0)]),
        NOW,
        &cfg(),
    )
    .carry;
    let v = call(Event::Woke, &Facts::default(), &held, 1_000_000, &cfg());
    let [Effect::Probe(r)] = &v.acts[..] else {
        panic!("one observe: {:?}", v.acts);
    };
    assert_eq!((r.name.as_str(), r.deadline_ms), (OBSERVE, DEADLINE_MS));
    let input: serde_json::Value = serde_json::from_str(&r.input).unwrap();
    assert_eq!(
        (&input["now"], &input["stall_s"], &input["abandon_window_s"]),
        (
            &serde_json::json!(1000),
            &serde_json::json!(600),
            &serde_json::json!(1800)
        )
    );
    assert_eq!(input["prefix"], "watch/throughput");
    assert!(input["published"]["r"]["text"]
        .as_str()
        .unwrap()
        .contains("landing stalled"));
    assert_eq!(v.carry, held);
    assert_eq!(
        v.wake, None,
        "a sweeping scheduler wakes it on its causes, never an interval"
    );
}

#[test_id(tmativd)]
#[test]
fn a_stalled_landing_is_filed_as_one_keyed_incident_held_once_its_filing_is_answered_and_closed_when_it_lands(
) {
    let snap = readable(vec![waiting_landing("r", 100, 0)]);
    let first = turn(&Carry::default(), &snap, 1_000_000, &cfg());
    let [file] = &named(&first, FILE)[..] else {
        panic!("one filing: {:?}", first.acts);
    };
    assert_eq!(file.key, "watch.throughput:file:r:0");
    assert!(
        first.carry.conditions.is_empty(),
        "held only once the filing is answered"
    );
    let answered_filing = call(
        answered(FILE, file.input.clone(), Outcome::Succeeded("filed".into())),
        &Facts::default(),
        &first.carry,
        1_001_000,
        &cfg(),
    );
    assert_eq!(answered_filing.carry.stalled.get("r"), Some(&0));
    assert_eq!(ids(&answered_filing.carry), ["stall/r"]);
    assert_eq!(named(&answered_filing, PUBLISH).len(), 1);
    let refused = call(
        answered(FILE, file.input.clone(), Outcome::Failed("bd down".into())),
        &Facts::default(),
        &first.carry,
        1_001_000,
        &cfg(),
    );
    assert!(
        refused.carry.stalled.is_empty(),
        "a refused filing holds nothing"
    );

    let mut landed = waiting_landing("r", 100, 1_500);
    landed.oldest = None;
    let ended = turn(
        &answered_filing.carry,
        &readable(vec![landed]),
        2_000_000,
        &cfg(),
    );
    let [close] = &named(&ended, CLOSE)[..] else {
        panic!("one close: {:?}", ended.acts);
    };
    assert_eq!(
        close.key,
        "watch.throughput:close:incident:throughput-stall:r:0"
    );
    assert!(ended.carry.conditions.is_empty());
    let closed = call(
        answered(
            CLOSE,
            close.input.clone(),
            Outcome::Succeeded("closed".into()),
        ),
        &Facts::default(),
        &ended.carry,
        2_001_000,
        &cfg(),
    );
    assert!(closed.carry.closing.is_empty());
    assert!(closed.acts.is_empty());
}

#[test_id(tqrwuyq)]
#[test]
fn a_member_a_batcher_refused_for_a_live_prerequisite_waits_on_it_instead_of_filing() {
    let snap = Snapshot {
        states: BTreeMap::from([("dep".to_string(), "SUBMITTED".to_string())]),
        ..readable(vec![waiting_landing("r", 8000, 0)])
    };
    let body = serde_json::to_string(&snap).unwrap();
    let facts = Facts {
        carries: BTreeMap::from([(
            "batcher.forge".to_string(),
            r#"{"repos":{"r":{"blocked":{"b1":"dep"}}},"asked":{}}"#.to_string(),
        )]),
        ..Facts::default()
    };
    let v = call(
        answered(OBSERVE, String::new(), Outcome::Succeeded(body)),
        &facts,
        &Carry::default(),
        NOW,
        &cfg(),
    );
    assert!(named(&v, FILE).is_empty(), "{:?}", v.acts);
    assert!(v.carry.waiting_on["r"].contains("b1 waiting on dep (SUBMITTED)"));
    assert!(turn(&Carry::default(), &snap, NOW, &cfg())
        .carry
        .waiting_on
        .is_empty());
    assert_eq!(
        Decide::default().declares(),
        [Ask::carry("batcher.local"), Ask::carry("batcher.forge")]
    );
}

#[test_id(t473fjz)]
#[test]
fn a_publish_lost_at_a_restart_is_said_again_and_an_observe_that_fails_or_is_unreadable_changes_nothing(
) {
    let snap = readable(vec![waiting_landing("r", 8000, 0)]);
    let held = turn(&filed("r", 0), &snap, NOW, &cfg());
    let [publish] = &held.acts[..] else {
        panic!("{:?}", held.acts);
    };
    let Effect::Publish(lost) = publish else {
        panic!("{publish:?}");
    };
    let again = call(
        answered(
            PUBLISH,
            serde_json::to_string(lost).unwrap(),
            Outcome::TimedOut {
                lost_at_restart: true,
            },
        ),
        &Facts::default(),
        &held.carry,
        NOW + 1_000,
        &cfg(),
    );
    assert_eq!(again.acts, [Effect::Publish(lost.clone())]);
    for event in [
        answered(OBSERVE, String::new(), Outcome::Failed("down".into())),
        answered(
            OBSERVE,
            String::new(),
            Outcome::TimedOut {
                lost_at_restart: false,
            },
        ),
        answered(
            OBSERVE,
            String::new(),
            Outcome::Succeeded("not a snapshot".into()),
        ),
    ] {
        let v = call(
            event.clone(),
            &Facts::default(),
            &held.carry,
            NOW + 2_000,
            &cfg(),
        );
        assert!(v.acts.is_empty() && v.wake.is_none(), "{event:?}");
        assert_eq!(v.carry, held.carry, "{event:?}");
    }
}

#[test_id(tvc03j8)]
#[test]
fn the_config_reads_each_bound_and_refuses_one_that_is_not_a_number_by_name() {
    let values = |stall: &str| {
        Values::of(KEYS.iter().map(|k| {
            (
                *k,
                if *k == "SPIRA_THROUGHPUT_STALL_SECS" {
                    stall
                } else {
                    "7"
                },
            )
        }))
    };
    let config = Decide::configure(&values("600")).unwrap();
    assert_eq!((config.stall_s, config.passed_grace_s), (600, 7));
    let why = Decide::configure(&values("soon")).unwrap_err();
    assert!(why.contains("SPIRA_THROUGHPUT_STALL_SECS"), "{why}");
    let stalled = turn(
        &Carry::default(),
        &readable(vec![waiting_landing("r", 8000, 0)]),
        NOW,
        &config,
    );
    assert_eq!(
        named(&stalled, FILE).len(),
        1,
        "the decider judges with the bound it was built with"
    );
}
