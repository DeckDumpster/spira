use std::collections::BTreeMap;

use super::*;
use batcher_pure::landing::LandWait;
use lifecycle::mending::MendingState;
use crate::batcher_local::{LandAttempt, LandVerdict};

const NOW: u64 = 10_000_000;

fn cfg() -> Config {
    Config {
        stall_s: 600,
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
    call_with(event, Ok(facts), carried, now_ms, config)
}

fn call_with(
    event: Event,
    facts: Result<&Facts, &str>,
    carried: &Carry,
    now_ms: u64,
    config: &Config,
) -> Turn {
    let d = Decide::default().decide(&Input {
        event: &event,
        now_ms,
        facts,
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

/// The decision on a whole snapshot `snap`, whatever the declared reads made of it.
fn turn(carried: &Carry, snap: &Snapshot, now_ms: u64, config: &Config) -> Turn {
    let d = judged(carried, snap, now_ms, config);
    Turn {
        carry: d.carry,
        acts: d.effects,
        wake: d.next_wake_ms,
    }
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
        head: String::new(),
        age_s,
        refusal: None,
        landing: None,
    }
}

fn landing_at(at: u64) -> LandProgress {
    LandProgress {
        step: "landing".into(),
        at,
        due_s: 30,
        ..Default::default()
    }
}

fn green_with(landing: Option<LandProgress>) -> Snapshot {
    let mut snap = readable(vec![]);
    snap.unlanded = vec![Unlanded {
        landing,
        ..unlanded(900)
    }];
    snap
}

fn page(snap: &Snapshot) -> Option<String> {
    let v = turn(&Carry::default(), snap, NOW, &cfg());
    condition(&v.carry, "unlanded/bt").map(str::to_string)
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

#[test_id(tvsahm8)]
#[test]
fn abandoned_rounds_and_a_low_landed_ratio_hold_nothing_and_drop_what_was_held() {
    let mut snap = readable(vec![]);
    snap.repos = vec![RepoRounds {
        repo: "r".into(),
        cut: 40,
        abandoned: 39,
        landed: 0,
    }];
    let held = |id: &str| Standing {
        id: id.into(),
        subject: "r".into(),
        line: "held by the earlier release".into(),
    };
    let carry = Carry {
        conditions: vec![held("starved/r"), held("diluted/r")],
        ..Carry::default()
    };
    let v = turn(&carry, &snap, NOW, &cfg());
    assert!(v.carry.conditions.is_empty(), "{:?}", v.carry.conditions);
    snap.unlanded = vec![unlanded(300)];
    let control = turn(&carry, &snap, NOW, &cfg());
    assert_eq!(ids(&control.carry), vec!["unlanded/bt"]);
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

#[test_id(t3ejeo9)]
#[test]
fn a_landing_that_runs_past_the_grace_raises_no_page_and_wakes_when_it_goes_silent() {
    let moving = green_with(Some(landing_at(9_990)));
    assert_eq!(page(&moving), None);
    let wake = due(&Carry::default(), &moving, NOW, &cfg());
    assert_eq!(wake, Some((9_990 + 30 + 1) * 1000));
    assert!(page(&green_with(Some(landing_at(9_969)))).is_some());
}

#[test_id(tzcn78v)]
#[test]
fn a_landing_waiting_on_a_named_holder_is_quiet_and_a_page_after_it_names_the_holder() {
    let mut waiting = landing_at(9_995);
    waiting.step = "waiting for the queue lock".into();
    waiting.wait = Some(LandWait {
        on: "the queue lock".into(),
        holder: "pid=7 verb=publish".into(),
        since: 9_900,
    });
    assert_eq!(page(&green_with(Some(waiting.clone()))), None);
    waiting.at = 9_000;
    let line = page(&green_with(Some(waiting))).expect("silent past its deadline");
    assert!(line.contains("pid=7 verb=publish since 9900"), "{line}");
}

#[test_id(twz168g)]
#[test]
fn a_green_round_whose_land_is_gone_or_ended_pages_naming_what_it_last_did() {
    let none = page(&green_with(None)).expect("no land effect is running");
    assert!(none.contains("no land effect is running"), "{none}");
    let mut ended = landing_at(9_999);
    ended.ended = true;
    let line = page(&green_with(Some(ended))).expect("ended without landing");
    assert!(line.contains("ended without landing (last step landing)"), "{line}");
    let silent = page(&green_with(Some(landing_at(9_000)))).expect("silent");
    assert!(silent.contains("went silent") && silent.contains("step landing"), "{silent}");
}

#[test_id(tcgbrdt)]
#[test]
fn a_batch_rows_progress_land_record_is_read_as_the_rounds_landing() {
    let row = serde_json::json!({
        "repo": "r", "batch_id": "g1", "state": "GREEN", "last_at": "9000",
        "progress": {"land": {"step": "landing", "at": 9990, "due_s": 30}},
    });
    let got = rows::unlanded_rounds(&[row], 10_000);
    assert_eq!(got[0].landing, Some(landing_at(9_990)));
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
fn due_takes_the_earliest_of_the_stall_the_day_window_and_the_passed_grace() {
    let mut snap = readable(vec![waiting_landing("r", 9500, 0)]);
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
        Some(95_401_000)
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
fn a_wake_asks_the_observe_with_the_time_and_what_is_published_and_arms_no_wake() {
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
        (&input["now"], &input["history"]),
        (&serde_json::json!(1000), &serde_json::json!([]))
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

#[test_id(tzrmjg6)]
#[test]
fn a_stalled_landing_is_held_at_once_even_when_its_filing_fails_and_closed_when_it_lands() {
    let snap = readable(vec![waiting_landing("r", 100, 0)]);
    let first = turn(&Carry::default(), &snap, 1_000_000, &cfg());
    let [file] = &named(&first, FILE)[..] else {
        panic!("one filing: {:?}", first.acts);
    };
    assert_eq!(file.key, "watch.throughput:file:r:0");
    assert_eq!(first.carry.stalled.get("r"), Some(&0));
    assert_eq!(ids(&first.carry), ["stall/r"]);
    assert_eq!(named(&first, PUBLISH).len(), 1);
    let refused = call(
        answered(FILE, file.input.clone(), Outcome::Failed("bd down".into())),
        &Facts::default(),
        &first.carry,
        1_001_000,
        &cfg(),
    );
    assert_eq!(refused.carry, first.carry, "the stall stays held");
    let again = turn(&refused.carry, &snap, 1_002_000, &cfg());
    assert!(named(&again, FILE).is_empty(), "once per episode");
    assert!(named(&again, PUBLISH).is_empty(), "{:?}", again.acts);

    let mut landed = waiting_landing("r", 100, 1_500);
    landed.oldest = None;
    let ended = turn(
        &first.carry,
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
        released: BTreeMap::from([("b1".to_string(), None)]),
        ..readable(vec![RepoLanding {
            repo: "r".into(),
            ..Default::default()
        }])
    };
    let facts = Facts {
        carries: BTreeMap::from([(
            "batcher.forge".to_string(),
            r#"{"repos":{"r":{"blocked":{"b1":"dep"}}},"asked":{}}"#.to_string(),
        )]),
        reads: reads(
            vec![
                row("b1", "SUBMITTED", "r", 8000),
                row("dep", "SUBMITTED", "q", 9000),
            ],
            vec![],
            vec![],
        ),
        ..Facts::default()
    };
    let v = observed(&Carry::default(), &snap, &facts);
    assert!(named(&v, FILE).is_empty(), "{:?}", v.acts);
    assert!(v.carry.waiting_on["r"].contains("b1 waiting on dep (SUBMITTED)"));
    let alone = Facts {
        carries: BTreeMap::new(),
        ..facts
    };
    assert!(observed(&Carry::default(), &snap, &alone)
        .carry
        .waiting_on
        .is_empty());
    assert_eq!(
        &Decide::default().declares()[..2],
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

fn row(bead: &str, state: &str, repo: &str, since: u64) -> serde_json::Value {
    serde_json::json!({"bead_id": bead, "state": state, "repo": repo, "since": since.to_string(), "holds": "[]", "blocked_by": []})
}

fn blocked_by(mut r: serde_json::Value, dep: &str) -> serde_json::Value {
    r["blocked_by"] = serde_json::json!([dep]);
    r
}

fn round(id: &str, repo: &str, state: &str, last_at: u64, greens: usize) -> serde_json::Value {
    serde_json::json!({"batch_id": id, "repo": repo, "state": state, "head": format!("{id}-head"),
        "last_at": last_at.to_string(),
        "passes": (0..greens).map(|_| serde_json::json!({"verdict": "green"})).collect::<Vec<_>>()})
}

fn reads(
    live: Vec<serde_json::Value>,
    prerequisites: Vec<serde_json::Value>,
    rounds: Vec<serde_json::Value>,
) -> BTreeMap<String, String> {
    [
        (LIVE_ROWS, live),
        (PREREQUISITES, prerequisites),
        (ROUNDS, rounds),
    ]
    .into_iter()
    .map(|(fact, rows)| (fact.to_string(), serde_json::Value::Array(rows).to_string()))
    .collect()
}

/// The turn on the observe's answer `snap`, given `facts`.
fn observed(carried: &Carry, snap: &Snapshot, facts: &Facts) -> Turn {
    let body = serde_json::to_string(snap).unwrap();
    call(
        answered(OBSERVE, String::new(), Outcome::Succeeded(body)),
        facts,
        carried,
        NOW,
        &cfg(),
    )
}

fn whole(snap: Snapshot, facts: &Facts) -> Snapshot {
    match complete(snap, Ok(facts), &Carry::default(), NOW, &cfg()) {
        Completion::Whole(s) => *s,
        _ => panic!("the declared reads make a whole snapshot"),
    }
}

#[test_id(tc50bya)]
#[test]
fn the_counts_are_made_from_the_declared_reads_with_held_rework_and_parked_rows_not_waiting() {
    let mut held = row("held", "SUBMITTED", "r", 7000);
    held["holds"] = serde_json::json!(r#"["ask"]"#);
    let mut rework = row("rework", "CERTIFIED", "r", 7000);
    rework["delivery"] = serde_json::json!("EXITED");
    let mut parked = row("parked", "IN_DELIVERY", "r", 7000);
    parked["reason"] = serde_json::json!(rows::PARKED_PROVISIONAL);
    let live = vec![
        row("b1", "SUBMITTED", "r", 9500),
        row("b2", "CERTIFIED", "r", 9000),
        row("building", "WORKING", "r", 100),
        held,
        rework,
        parked,
    ];
    let rounds = vec![
        round("l1", "r", "LANDED", 9000, 2),
        round("l2", "r", "LANDED", 9900, 1),
        round("a1", "r", "ABANDONED", 9990, 0),
        round("a2", "r", "ABANDONED", 100, 0),
        round("g1", "r", "GREEN", 9700, 1),
        round("o1", "q", "ABANDONED", 9999, 0),
    ];
    let facts = Facts {
        reads: reads(live, vec![], rounds),
        ..Facts::default()
    };
    let observe = readable(vec![RepoLanding {
        repo: "r".into(),
        last_landing: 5,
        ..Default::default()
    }]);
    let snap = whole(observe, &facts);
    let l = &snap.landings[0];
    assert_eq!(
        (l.waiting, l.beads.clone()),
        (2, vec!["b1".to_string(), "b2".into()])
    );
    assert_eq!(l.oldest.as_ref().map(|o| o.bead.as_str()), Some("b2"));
    assert_eq!(l.last_landing, 9900, "stamped from the newest LANDED round");
    let r = snap.repos.iter().find(|r| r.repo == "r").unwrap();
    assert_eq!((r.cut, r.abandoned, r.landed), (5, 2, 2));
    assert_eq!(snap.repos.len(), 2);
    assert_eq!(
        snap.unlanded,
        [Unlanded {
            repo: "r".into(),
            batch: "g1".into(),
            state: "GREEN".into(),
            head: "g1-head".into(),
            age_s: 10_000 - 9700,
            refusal: None,
            landing: None,
        }]
    );
    assert_eq!(snap.oldest_round, Some(100));
    assert_eq!(
        snap.states["held"], "held",
        "a held row stays a held prerequisite"
    );
    assert_eq!(snap.states["building"], "WORKING");
}

#[test_id(t2qtvd7)]
#[test]
fn a_landing_on_the_ref_newer_than_the_newest_landed_round_is_kept() {
    let facts = Facts {
        reads: reads(vec![], vec![], vec![round("l", "r", "LANDED", 9000, 1)]),
        ..Facts::default()
    };
    let observe = readable(vec![RepoLanding {
        repo: "r".into(),
        last_landing: 9500,
        ..Default::default()
    }]);
    assert_eq!(whole(observe, &facts).landings[0].last_landing, 9500);
}

#[test_id(tl7plr8)]
#[test]
fn no_dependency_wait_is_reported_on_a_prerequisite_the_read_has_not_covered_until_it_is_asked_for()
{
    let snap = Snapshot {
        released: BTreeMap::from([("b1".to_string(), None)]),
        ..readable(vec![RepoLanding {
            repo: "r".into(),
            ..Default::default()
        }])
    };
    let live = vec![blocked_by(row("b1", "SUBMITTED", "r", 8000), "dep")];
    let uncovered = Facts {
        reads: reads(live.clone(), vec![], vec![]),
        ..Facts::default()
    };
    let first = observed(&Carry::default(), &snap, &uncovered);
    assert_eq!(first.carry.asking, "dep");
    assert!(first.carry.waiting_on.is_empty());
    let [Effect::CarryUnjournaled, Effect::Probe(again)] = &first.acts[..] else {
        panic!(
            "the carry is handed on and the observe asked again: {:?}",
            first.acts
        );
    };
    assert_eq!(
        (again.name.as_str(), again.key.as_str()),
        (OBSERVE, OBSERVE)
    );

    let carried = serde_json::to_string(&first.carry).unwrap();
    let settled = runtime::facts::settle(Decide::default().declares(), Some(&carried), |_| None)
        .expect("the carry resolves every argument");
    let argv = settled.fetch.iter().find_map(|a| match a {
        Ask::Read { fact, argv } if fact == PREREQUISITES => Some(argv.clone()),
        _ => None,
    });
    assert_eq!(
        argv,
        Some(
            ["list", "--ids", "dep"]
                .iter()
                .map(|w| Arg::text(w))
                .collect()
        )
    );

    let covered = Facts {
        reads: reads(live, vec![row("dep", "SUBMITTED", "q", 9000)], vec![]),
        ..Facts::default()
    };
    let second = observed(&first.carry, &snap, &covered);
    assert!(named(&second, FILE).is_empty(), "{:?}", second.acts);
    assert!(second.carry.waiting_on["r"].contains("b1 waiting on dep (SUBMITTED)"));
}

#[test_id(tpuy7ub)]
#[test]
fn a_bead_that_would_stall_its_repo_has_its_hold_release_asked_of_the_observe_by_name() {
    let observe = readable(vec![RepoLanding {
        repo: "r".into(),
        ..Default::default()
    }]);
    let facts = Facts {
        reads: reads(vec![row("b1", "SUBMITTED", "r", 8000)], vec![], vec![]),
        ..Facts::default()
    };
    let asked = observe_input(NOW, &[], &Published::default());
    let body = serde_json::to_string(&observe).unwrap();
    let first = call(
        answered(OBSERVE, asked, Outcome::Succeeded(body)),
        &facts,
        &Carry::default(),
        NOW,
        &cfg(),
    );
    let [Effect::Probe(again)] = &first.acts[..] else {
        panic!("the observe is asked again: {:?}", first.acts);
    };
    let input: serde_json::Value = serde_json::from_str(&again.input).unwrap();
    assert_eq!(
        (&input["history"], &input["now"]),
        (&serde_json::json!(["b1"]), &serde_json::json!(10_000))
    );
    let released = Snapshot {
        released: BTreeMap::from([("b1".to_string(), Some(9_900))]),
        ..observe
    };
    let second = observed(&Carry::default(), &released, &facts);
    assert!(
        named(&second, FILE).is_empty(),
        "a hold lifted at 9900 puts the wait inside the bound: {:?}",
        second.acts
    );
}

#[test_id(tpn2jks)]
#[test]
fn a_declared_read_that_fails_is_a_store_down_inside_the_restart_window_and_blind_past_the_bound() {
    let activation = Activation {
        sha: "abc".into(),
        since: 9990,
    };
    let observe = readable(vec![waiting_landing("r", 8000, 0)]);
    let down = |snap: &Snapshot, carried: &Carry, now_ms: u64| {
        call_with(
            answered(
                OBSERVE,
                String::new(),
                Outcome::Succeeded(serde_json::to_string(snap).unwrap()),
            ),
            Err("the store refused list"),
            carried,
            now_ms,
            &cfg(),
        )
    };
    let restarting = Snapshot {
        activation: Some(activation.clone()),
        ..observe.clone()
    };
    let during = down(&restarting, &Carry::default(), NOW);
    assert_eq!(during.carry.restarting, Some(activation));
    assert!(during.carry.conditions.is_empty() && !during.carry.blind);
    assert!(named(&during, FILE).is_empty() && named(&during, CLEAR).is_empty());
    let after = down(&observe, &during.carry, NOW + 200_000);
    assert!(after.carry.blind);
    assert!(after.carry.conditions[0]
        .line
        .contains("outran its bound 120s"));

    let first = down(&observe, &Carry::default(), NOW);
    assert!(!first.carry.blind && first.carry.blind_since_ms.is_some());
    let late = down(&observe, &first.carry, NOW + 601_000);
    assert!(late.carry.blind);
    assert!(late.carry.conditions[0]
        .line
        .contains("the store refused list"));
}

#[test_id(t6uwh4y)]
#[test]
fn the_hold_releases_of_every_stalled_repos_oldest_bead_are_asked_in_turn_until_each_is_dated() {
    let observe = readable(vec![
        RepoLanding {
            repo: "r".into(),
            ..Default::default()
        },
        RepoLanding {
            repo: "q".into(),
            ..Default::default()
        },
    ]);
    let facts = Facts {
        reads: reads(
            vec![
                row("b1", "SUBMITTED", "r", 8000),
                row("b2", "SUBMITTED", "q", 8000),
            ],
            vec![],
            vec![],
        ),
        ..Facts::default()
    };
    let asked_after = |snap: &Snapshot, input: String| {
        let body = serde_json::to_string(snap).unwrap();
        let v = call(
            answered(OBSERVE, input, Outcome::Succeeded(body)),
            &facts,
            &Carry::default(),
            NOW,
            &cfg(),
        );
        match &v.acts[..] {
            [Effect::Probe(again)] => Some(again.input.clone()),
            _ => None,
        }
    };
    let first = asked_after(&observe, observe_input(NOW, &[], &Published::default())).unwrap();
    let one = Snapshot {
        released: BTreeMap::from([("b1".to_string(), None)]),
        ..observe.clone()
    };
    let second = asked_after(&one, first).unwrap();
    let asked: serde_json::Value = serde_json::from_str(&second).unwrap();
    assert_eq!(asked["history"], serde_json::json!(["b1", "b2"]));
    let both = Snapshot {
        released: BTreeMap::from([("b1".to_string(), None), ("b2".to_string(), None)]),
        ..observe
    };
    assert_eq!(asked_after(&both, second), None);
}

const REFUSAL: &str = "queue land-local: release abc failed to build or verify: release verify exited 1: | programs: worker-host: no answer within 5s; refused, local/main left at def";

/// One open round as the store lists it; a forge round names its pull request and branch.
fn open_round(batch: &str, state: &str, phase: &str, forge: bool) -> serde_json::Value {
    let mut r = serde_json::json!({
        "batch_id": batch, "repo": "r", "state": state, "phase": phase, "pass": "1",
        "version": "3", "last_at": "9000", "progress": null,
    });
    if forge {
        r["pr"] = 7.into();
        r["round"] = serde_json::json!({"branch": "queue/b"});
    }
    r
}

/// A look at `now_s` over a reserved bead submitted long ago, a bead waiting since the last
/// landing at `landed`, and `rounds`, whose rows record the progress `pass`.
fn replay(
    carried: &Carry,
    now_s: u64,
    landed: u64,
    rounds: Vec<serde_json::Value>,
    pass: Option<serde_json::Value>,
) -> Turn {
    let mut rounds = rounds;
    if let (Some(r), Some(p)) = (rounds.first_mut(), pass) {
        r["progress"] = p;
    }
    let facts = Facts {
        reads: reads(
            vec![
                row("held-by-op", "SUBMITTED", "r", 100),
                row("b1", "SUBMITTED", "r", landed),
            ],
            vec![],
            rounds,
        ),
        ..Facts::default()
    };
    let snap = Snapshot {
        reserved: ["held-by-op".to_string()].into(),
        released: BTreeMap::from([("b1".to_string(), None)]),
        ..readable(vec![RepoLanding {
            repo: "r".into(),
            last_landing: landed,
            ..Default::default()
        }])
    };
    let body = serde_json::to_string(&snap).unwrap();
    call(
        answered(OBSERVE, String::new(), Outcome::Succeeded(body)),
        &facts,
        carried,
        now_s * 1000,
        &cfg(),
    )
}

fn pass(phase: &str, step: &str, done: u64, updated_at: u64) -> serde_json::Value {
    serde_json::json!({"pass": "p", "phase": phase, "step": step, "done": done, "updated_at": updated_at})
}

fn filing(t: &Turn) -> Filing {
    serde_json::from_str(&named(t, FILE)[0].input).unwrap()
}

#[test_id(t50acxf)]
#[test]
fn a_local_round_in_its_seeded_runs_or_certifying_is_not_a_stall() {
    let mut carry = Carry::default();
    // Each look is past the bound after the one before, with the pass moved on between them.
    for (now, phase, step, done) in [
        (10_000, "vm", "", 0),
        (10_700, "suites", "suites", 40),
        (11_400, "suites", "suites", 90),
        (12_100, "build", "unit-build", 0),
    ] {
        let t = replay(
            &carry,
            now,
            now - 600,
            vec![open_round("bt", "CI_RUNNING", "suites", false)],
            Some(pass(phase, step, done, now)),
        );
        assert!(named(&t, FILE).is_empty(), "{now}: {:?}", t.acts);
        assert!(t.carry.conditions.is_empty());
        assert_eq!(t.wake, Some((now + 600) * 1000), "looked at again");
        carry = t.carry;
    }
}

#[test_id(tq8d4rm)]
#[test]
fn rounds_replaced_without_advancing_do_not_hold_the_page_back() {
    let cut = |id| vec![open_round(id, "CI_RUNNING", "build", false)];
    let first = replay(&Carry::default(), 10_000, 9_400, cut("one"), None);
    let second = replay(&first.carry, 10_500, 9_400, cut("two"), None);
    assert!(named(&second, FILE).is_empty());
    let third = replay(&second.carry, 10_600, 9_400, cut("three"), None);
    assert!(filing(&third).title.contains("round three stuck"));
    let after_a_landing = replay(&second.carry, 10_600, 10_000, cut("three"), None);
    assert!(named(&after_a_landing, FILE).is_empty());
}

#[test_id(tf11k1v)]
#[test]
fn a_local_round_stays_quiet_while_it_advances_and_pages_naming_the_phase_it_stops_in() {
    let rounds = || vec![open_round("bt", "CI_RUNNING", "build", false)];
    let mut carry = Carry::default();
    for (now, step) in [(10_000, "build"), (10_500, "unit-build"), (11_000, "lint")] {
        let t = replay(&carry, now, 9_400, rounds(), Some(pass("build", step, 0, now)));
        assert!(named(&t, FILE).is_empty(), "{step}");
        carry = t.carry;
    }
    // A heartbeat that only restamps the body is no progress.
    let quiet = replay(&carry, 11_599, 9_400, rounds(), Some(pass("build", "lint", 0, 11_599)));
    assert!(named(&quiet, FILE).is_empty());
    let stuck = replay(&quiet.carry, 11_600, 9_400, rounds(), Some(pass("build", "lint", 0, 11_600)));
    let f = filing(&stuck);
    assert!(
        f.title.contains("1 beads waiting, oldest b1"),
        "the reserved bead is neither counted nor the oldest: {}",
        f.title
    );
    for said in [&f.title, &f.body, &f.line] {
        assert!(said.contains("round bt stuck in build (lint), no progress for 600s"), "{said}");
    }
    let resumed = replay(&stuck.carry, 11_700, 9_400, rounds(), Some(pass("unit-tests", "unit-tests", 1, 11_700)));
    assert!(named(&resumed, CLOSE).is_empty(), "the episode lasts until a landing");
    assert!(named(&resumed, FILE).is_empty());
}

#[test_id(tzp9hys)]
#[test]
fn a_forge_round_waiting_on_its_ci_run_is_stuck_only_past_the_limit_untaken_or_never_started() {
    let rounds = || vec![open_round("bt", "OPEN", "", true)];
    let seen = replay(&Carry::default(), 10_000, 9_500, rounds(), None);
    let asking = replay(&seen.carry, 10_961, 9_500, rounds(), None);
    let [Effect::Probe(probe)] = asking.acts.as_slice() else {
        panic!("the runs are asked for: {:?}", asking.acts);
    };
    let probe: serde_json::Value = serde_json::from_str(&probe.input).unwrap();
    assert_eq!(
        probe["runs"],
        serde_json::json!([{"batch": "bt", "repo": "r", "branch": "queue/b"}])
    );
    // 961 s after the round's last event.
    let look = |run: Option<CiRun>| {
        let facts = Facts {
            reads: reads(vec![row("b1", "SUBMITTED", "r", 9_500)], vec![], rounds()),
            ..Facts::default()
        };
        let snap = Snapshot {
            runs: BTreeMap::from([("bt".to_string(), run)]),
            released: BTreeMap::from([("b1".to_string(), None)]),
            ..readable(vec![RepoLanding {
                repo: "r".into(),
                ..Default::default()
            }])
        };
        let body = serde_json::to_string(&snap).unwrap();
        call(
            answered(OBSERVE, String::new(), Outcome::Succeeded(body)),
            &facts,
            &seen.carry,
            10_961_000,
            &cfg(),
        )
    };
    let run = |last_activity, due| Some(CiRun { last_activity, due });
    for waiting in [run(Some(10_000), Some(13_600)), run(None, Some(13_600))] {
        let t = look(waiting);
        assert!(named(&t, FILE).is_empty(), "{:?}", t.acts);
        assert!(t.carry.conditions.is_empty());
        assert_eq!(t.wake, Some(11_561_000), "an ended run wakes nothing");
    }
    assert_eq!(look(run(None, Some(11_000))).wake, Some(11_000_000));
    for stuck in [
        run(Some(10_000), Some(10_900)), // past its limit and quiet
        run(Some(10_000), None),         // ended, its result not taken up
        None,                            // no run was ever started
    ] {
        let title = filing(&look(stuck)).title;
        assert!(
            title.contains("round bt stuck in OPEN/, no progress for 961s"),
            "{title}"
        );
    }
    let just_ended = look(run(Some(10_900), None));
    assert!(named(&just_ended, FILE).is_empty(), "{:?}", just_ended.acts);
}

#[test_id(tm3c9qa)]
#[test]
fn a_green_round_whose_land_is_retried_and_refused_is_not_progressing() {
    let green = |ended: bool| {
        let mut r = open_round("bt", "GREEN", "", false);
        r["progress"] = serde_json::json!({"land": {"step": "landing", "at": 1, "due_s": 30, "ended": ended}});
        vec![r]
    };
    let first = replay(&Carry::default(), 10_000, 9_400, green(false), None);
    let ended = replay(&first.carry, 10_300, 9_400, green(true), None);
    let again = replay(&ended.carry, 10_400, 9_400, green(false), None);
    let retried = replay(&again.carry, 10_600, 9_400, green(true), None);
    let f = filing(&retried);
    assert!(f.title.contains("stuck in land (landing)"), "{}", f.title);
}

#[test_id(tb6w2hn)]
#[test]
fn a_land_that_reaches_new_steps_is_progressing() {
    let at_step = |step: &str| {
        let mut r = open_round("bt", "GREEN", "", false);
        r["progress"] = serde_json::json!({"land": {"step": step, "at": 1, "due_s": 30}});
        vec![r]
    };
    let mut carry = Carry::default();
    for (now, step) in [(10_000, "seeds"), (10_500, "release"), (11_000, "landing")] {
        let t = replay(&carry, now, 9_400, at_step(step), None);
        assert!(named(&t, FILE).is_empty(), "{step}");
        carry = t.carry;
    }
}

#[test_id(tzr72xb)]
#[test]
fn a_repo_that_cuts_no_round_pages_as_before_on_its_unreserved_beads() {
    // pr and push: nothing but the landing ref says they move.
    let t = replay(&Carry::default(), 10_000, 9_400, vec![], None);
    let f = filing(&t);
    assert!(f.title.ends_with("1 beads waiting, oldest b1 waiting 600s"), "{}", f.title);
    let over = replay(&Carry::default(), 10_000, 9_400, vec![open_round("bt", "LANDED", "", false)], None);
    assert_eq!(named(&over, FILE).len(), 1, "a landed round holds nothing back");
}

#[test_id(t82a1d8)]
#[test]
fn a_stopped_repos_beads_are_not_waiting() {
    let facts = Facts {
        reads: reads(vec![row("b1", "SUBMITTED", "r", 100)], vec![], vec![]),
        ..Facts::default()
    };
    let observe = Snapshot {
        released: BTreeMap::from([("b1".to_string(), None)]),
        ..readable(vec![RepoLanding {
            repo: "r".into(),
            ..Default::default()
        }])
    };
    let stopped = Snapshot {
        stopped: ["r".to_string()].into(),
        ..observe.clone()
    };
    let t = observed(&Carry::default(), &stopped, &facts);
    assert!(t.acts.is_empty(), "{:?}", t.acts);
    let running = whole(observe, &facts);
    assert_eq!(running.landings[0].waiting, 1);
}

fn attempt(batch: &str, head: &str, at_ms: u64, verdict: LandVerdict) -> LandAttempt {
    LandAttempt {
        batch: batch.into(),
        head: head.into(),
        at_ms,
        verdict,
        cause: REFUSAL.into(),
    }
}

/// The reads of `rounds` beside a `batcher.local` carry holding `attempts`.
fn attempted_facts(rounds: Vec<serde_json::Value>, attempts: &[LandAttempt]) -> Facts {
    let carry = serde_json::json!({"repos": {"spira": {"land_attempts": attempts}}});
    Facts {
        reads: reads(vec![], vec![], rounds),
        carries: BTreeMap::from([("batcher.local".to_string(), carry.to_string())]),
        ..Facts::default()
    }
}

fn condition<'a>(c: &'a Carry, id: &str) -> Option<&'a str> {
    c.conditions
        .iter()
        .find(|s| s.id == id)
        .map(|s| s.line.as_str())
}

fn turned(carried: &Carry, facts: &Facts, now: u64) -> Turn {
    let body = serde_json::to_string(&readable(vec![])).unwrap();
    call(
        answered(OBSERVE, String::new(), Outcome::Succeeded(body)),
        facts,
        carried,
        now * 1000,
        &cfg(),
    )
}

fn landing_facts(rounds: Vec<serde_json::Value>, refused: &[(&str, &str)]) -> Facts {
    let attempts: Vec<LandAttempt> = refused
        .iter()
        .map(|(b, cause)| LandAttempt {
            cause: cause.to_string(),
            ..attempt(b, &format!("{b}-head"), 1, LandVerdict::Unanswered)
        })
        .collect();
    attempted_facts(rounds, &attempts)
}

#[test_id(trh7yce)]
#[test]
fn a_green_round_whose_land_was_refused_is_named_at_once_with_the_refusals_line() {
    let now = NOW / 1000;
    let facts = landing_facts(
        vec![round("b", "spira", "GREEN", now - 10, 1)],
        &[("b", REFUSAL)],
    );
    let v = turned(&Carry::default(), &facts, now);
    let line = condition(&v.carry, "unlanded/b").expect("it stands 10 s after the refusal");
    assert!(line.contains(REFUSAL), "{line}");
    assert!(line.contains("spira") && line.contains("round b"), "{line}");
    assert_eq!(named(&v, PUBLISH).len(), 1);
}

#[test_id(tlbvjnx)]
#[test]
fn a_refusal_replaces_the_words_of_a_page_already_standing_on_the_grace() {
    let now = NOW / 1000;
    let rounds = vec![round("b", "spira", "GREEN", now - 400, 1)];
    let aged = turned(&Carry::default(), &landing_facts(rounds.clone(), &[]), now);
    assert!(condition(&aged.carry, "unlanded/b").is_some_and(|l| !l.contains(REFUSAL)));
    let refused = turned(
        &aged.carry,
        &landing_facts(rounds, &[("b", REFUSAL)]),
        now + 60,
    );
    assert!(condition(&refused.carry, "unlanded/b").is_some_and(|l| l.contains(REFUSAL)));
}

#[test_id(t4lejeb)]
#[test]
fn only_the_newest_known_outcome_of_the_rounds_own_head_says_it_was_refused() {
    let now = NOW / 1000;
    let refused = |attempts: &[LandAttempt]| {
        let rounds = vec![round("b", "spira", "GREEN", now - 10, 1)];
        let v = turned(&Carry::default(), &attempted_facts(rounds, attempts), now);
        condition(&v.carry, "unlanded/b").is_some()
    };
    let ours = |at, verdict| attempt("b", "b-head", at, verdict);
    assert!(refused(&[ours(1, LandVerdict::Refused)]));
    assert!(refused(&[ours(1, LandVerdict::ReleaseRefused), ours(2, LandVerdict::Lost)]));
    assert!(!refused(&[ours(1, LandVerdict::Refused), ours(2, LandVerdict::BaseMoved)]));
    assert!(!refused(&[attempt("b", "an-earlier-head", 1, LandVerdict::Refused)]));
}

#[test_id(tp6p7aa)]
#[test]
fn a_refused_round_is_named_within_the_grace_after_a_halt() {
    let now = NOW / 1000;
    let halted = Carry {
        resumed_at: now - 10,
        ..Default::default()
    };
    let facts = landing_facts(
        vec![round("b", "spira", "GREEN", now - 10, 1)],
        &[("b", REFUSAL)],
    );
    assert!(condition(&turned(&halted, &facts, now).carry, "unlanded/b").is_some());
}

#[test_id(ts4h1j6)]
#[test]
fn the_rows_of_a_green_round_refused_and_not_abandoned_keep_it_named() {
    let batch = "spira-20261214T234550Z";
    let green_at = 1_797_292_916;
    let rows = vec![round(batch, "spira", "GREEN", green_at, 1)];
    let id = format!("unlanded/{batch}");
    for now in [1_797_293_220, 1_797_295_380] {
        for refused in [&[][..], &[(batch, REFUSAL)][..]] {
            let v = turned(&Carry::default(), &landing_facts(rows.clone(), refused), now);
            assert!(condition(&v.carry, &id).is_some(), "{now} {refused:?}");
        }
    }
}

#[test_id(tfnj5oc)]
#[test]
fn a_refused_rounds_condition_clears_once_it_lands_or_is_abandoned() {
    let now = NOW / 1000;
    let at = |state: &str| {
        landing_facts(
            vec![round("b", "spira", state, now - 400, 1)],
            &[("b", REFUSAL)],
        )
    };
    let green = turned(&Carry::default(), &at("GREEN"), now);
    assert!(condition(&green.carry, "unlanded/b").is_some());
    for ended in ["LANDED", "ABANDONED"] {
        let v = turned(&green.carry, &at(ended), now + 60);
        assert_eq!(condition(&v.carry, "unlanded/b"), None, "{ended}");
    }
}

#[test_id(ti0bpo2)]
#[test]
fn a_heard_land_refusal_looks_at_once() {
    let heard = Event::Heard {
        tag: task_names::ROUND_LAND_REFUSED.into(),
        body: "{}".into(),
    };
    let v = call(
        heard,
        &Facts::default(),
        &Carry::default(),
        NOW,
        &cfg(),
    );
    assert!(
        matches!(&v.acts[..], [Effect::Probe(r)] if r.name == OBSERVE),
        "{:?}",
        v.acts
    );
    assert!(<Decide as Decider>::HEARS.contains(&task_names::ROUND_LAND_REFUSED));
}

mod halt {
    use super::*;

    #[test_id(tf2f3n8)]
    #[test]
    fn the_held_text_names_the_halt_time_its_age_in_seconds_and_its_reason() {
        let halt = Halt { since: 86_400, why: "disk full".into() };
        assert_eq!(
            halt.held_text(86_400 + 3_600),
            "held by world halt since 1970-01-02T00:00:00Z (3600s), why: disk full"
        );
    }

    #[test_id(tmzvcmt)]
    #[test]
    fn the_held_text_never_counts_a_negative_age_when_the_stamp_is_ahead_of_now() {
        let halt = Halt { since: 100, why: "y".into() };
        assert!(halt.held_text(40).contains("(0s)"));
    }
}

/// One mending row of round `bt`'s first pass, picked up unless WAITING.
fn mending(state: MendingState, deadline: u64, version: u64) -> MendingRow {
    let mut row = MendingRow::failed("bt", 1, "unit-tests");
    row.state = state;
    if state != MendingState::Waiting {
        row.picked_at = Some(10_053);
        row.deadline = Some(deadline as i64);
    }
    row.version = version;
    row
}

/// A look at `now_s` over a bead waiting since long before round `bt`, standing in `state` with its
/// red pass recorded, the live mending rows `rows`, and the certify leg `leg` the batcher carries.
fn repair_look(
    carried: &Carry,
    now_s: u64,
    state: &str,
    rows: &[MendingRow],
    leg: Option<(&str, &str)>,
) -> Turn {
    let mut r = open_round("bt", state, "", false);
    r["progress"] = serde_json::json!({"phase": "done", "step": "end"});
    let reads = reads(vec![row("b1", "SUBMITTED", "r", 9_000)], vec![], vec![r]);
    let carries = leg
        .map(|(unit, head)| {
            let carry = serde_json::json!({"repos": {"r": {"batch": "bt", "leg": unit, "leg_head": head}}});
            ("batcher.local".to_string(), carry.to_string())
        })
        .into_iter()
        .collect();
    let facts = Facts {
        reads,
        carries,
        ..Facts::default()
    };
    let snap = Snapshot {
        released: BTreeMap::from([("b1".to_string(), None)]),
        mendings: rows.to_vec(),
        ..readable(vec![RepoLanding {
            repo: "r".into(),
            last_landing: 9_000,
            ..Default::default()
        }])
    };
    let body = serde_json::to_string(&snap).unwrap();
    call(
        answered(OBSERVE, String::new(), Outcome::Succeeded(body)),
        &facts,
        carried,
        now_s * 1000,
        &cfg(),
    )
}

#[test_id(tq3m7pd)]
#[test]
fn a_red_being_repaired_and_the_certify_leg_after_it_are_not_a_stall() {
    use MendingState::{Mending, Waiting as Unpicked};
    // The red is at 10_000; the mender picks it up, commits, and its mend is taken at 10_575;
    // the certify leg of the next pass starts at 10_581.
    type Look = (u64, Vec<MendingRow>, Option<(&'static str, &'static str)>);
    let looks: [Look; 6] = [
        (10_000, vec![mending(Unpicked, 0, 1)], None),
        (10_060, vec![mending(Mending, 10_353, 2)], None),
        (10_180, vec![mending(Mending, 10_700, 3)], None),
        (10_600, vec![mending(Mending, 10_700, 3)], None),
        (10_640, vec![], None),
        (10_651, vec![], Some(("r.bt.certify1", "mended"))),
    ];
    let mut carry = Carry::default();
    for (now, rows, leg) in looks {
        let t = repair_look(&carry, now, "ATTRIBUTING", &rows, leg);
        assert!(named(&t, FILE).is_empty(), "{now}: {:?}", t.acts);
        carry = t.carry;
    }
}

#[test_id(th8v2kc)]
#[test]
fn the_start_of_the_next_certify_leg_is_progress_at_once_and_only_once() {
    let first = repair_look(&Carry::default(), 10_000, "ATTRIBUTING", &[], None);
    let leg = Some(("r.bt.certify1", "mended"));
    let started = repair_look(&first.carry, 10_700, "ATTRIBUTING", &[], leg);
    assert!(named(&started, FILE).is_empty(), "{:?}", started.acts);
    let still = repair_look(&started.carry, 11_300, "ATTRIBUTING", &[], leg);
    assert_eq!(named(&still, FILE).len(), 1, "a leg already seen is no progress");
}

#[test_id(tz5n9wr)]
#[test]
fn a_red_nobody_picks_up_or_whose_mender_is_overdue_pages_naming_the_repair() {
    use MendingState::{Mending, Waiting as Unpicked};
    let paged = |rows: Vec<MendingRow>, later: Vec<MendingRow>, at: u64| {
        let first = repair_look(&Carry::default(), 10_000, "ATTRIBUTING", &rows, None);
        let stuck = repair_look(&first.carry, at, "ATTRIBUTING", &later, None);
        filing(&stuck).title
    };
    let waiting = vec![mending(Unpicked, 0, 1)];
    let title = paged(waiting.clone(), waiting, 10_600);
    assert!(title.contains("repair of its red (unit-tests: no mender has picked it up)"), "{title}");
    let held = vec![mending(Mending, 10_300, 2)];
    let title = paged(held.clone(), held.clone(), 10_600);
    assert!(title.contains("repair of its red (unit-tests: its mender is overdue)"), "{title}");
    let title = paged(held, vec![], 10_600);
    assert!(title.contains("repair of its red (attributing)"), "expiry is no progress: {title}");
}

#[test_id(tm6c4xb)]
#[test]
fn a_look_is_armed_for_the_moment_a_mender_runs_out() {
    let held = [mending(MendingState::Mending, 10_300, 2)];
    let t = repair_look(&Carry::default(), 10_000, "ATTRIBUTING", &held, None);
    assert_eq!(t.wake, Some(10_300 * 1000));
}

#[test_id(tw9j3fs)]
#[test]
fn a_round_waiting_for_the_host_slot_progresses_with_the_round_that_holds_it() {
    let look = |carried: &Carry, now: u64, holder_done: u64| {
        let waiting = open_round("bt", "CI_RUNNING", "build", false);
        let mut holder = open_round("held", "CI_RUNNING", "suites", false);
        holder["repo"] = "q".into();
        holder["progress"] = pass("suites", "suites", holder_done, now);
        let facts = Facts {
            reads: reads(vec![row("b1", "SUBMITTED", "r", 9_000)], vec![], vec![waiting, holder]),
            ..Facts::default()
        };
        let snap = Snapshot {
            released: BTreeMap::from([("b1".to_string(), None)]),
            slot_waiting: ["bt".to_string()].into(),
            ..readable(vec![RepoLanding {
                repo: "r".into(),
                last_landing: 9_000,
                ..Default::default()
            }])
        };
        let body = serde_json::to_string(&snap).unwrap();
        call(
            answered(OBSERVE, String::new(), Outcome::Succeeded(body)),
            &facts,
            carried,
            now * 1000,
            &cfg(),
        )
    };
    let first = look(&Carry::default(), 10_000, 1);
    let moving = look(&first.carry, 10_700, 2);
    assert!(named(&moving, FILE).is_empty(), "{:?}", moving.acts);
    let holder_stuck = look(&moving.carry, 11_300, 2);
    assert!(filing(&holder_stuck).title.contains("waiting for the host round slot"));
}

#[test_id(tk2p8gy)]
#[test]
fn a_build_whose_logs_grow_is_progressing_and_one_whose_logs_stop_is_not() {
    let rounds = || vec![open_round("bt", "CI_RUNNING", "build", false)];
    let build = |bytes: u64| {
        Some(serde_json::json!({"phase": "unit-build", "step": "unit-build", "build_log": bytes}))
    };
    let first = replay(&Carry::default(), 10_000, 9_400, rounds(), build(10));
    let grown = replay(&first.carry, 10_600, 9_400, rounds(), build(20));
    assert!(named(&grown, FILE).is_empty(), "{:?}", grown.acts);
    let stopped = replay(&grown.carry, 11_200, 9_400, rounds(), build(20));
    assert_eq!(named(&stopped, FILE).len(), 1);
}
