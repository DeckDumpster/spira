use super::*;
use decider::{Facts, STORE_CALL};

const NOW: u64 = 9_000;

fn config() -> Config {
    Config {
        pinned: [("SPIRA_RUN".to_string(), "run-pinned".to_string())].into(),
    }
}

fn facts() -> Facts {
    Facts {
        reads: [(POOL.to_string(), "[]".to_string())].into(),
        ..Facts::default()
    }
}

fn turn_with(event: Event, carried: &Carry, facts: Result<&Facts, &str>) -> Decision<Carry> {
    Decide::default().decide(&Input {
        event: &event,
        now_ms: NOW,
        facts,
        delivered: &[],
        carried,
        config: &config(),
    })
}

fn turn(event: Event, carried: &Carry) -> Decision<Carry> {
    turn_with(event, carried, Ok(&facts()))
}

fn answered(name: &str, input: &str, outcome: Answer) -> Event {
    Event::Answered {
        asked: Asked {
            name: name.into(),
            input: input.into(),
        },
        outcome,
    }
}

fn pool_row(id: &str, tip: &str) -> PoolRow {
    PoolRow {
        id: id.into(),
        state: "SUBMITTED".into(),
        version: 2,
        tip: tip.into(),
        ..PoolRow::default()
    }
}

fn repo(ids: &[(&str, &str)]) -> Repo {
    Repo {
        rows: ids.iter().map(|(id, tip)| pool_row(id, tip)).collect(),
        branch_tips: ids
            .iter()
            .map(|(id, tip)| (id.to_string(), tip.to_string()))
            .collect(),
        items: ids
            .iter()
            .map(|(id, _)| (id.to_string(), "plain".to_string()))
            .collect(),
        candidates: ids
            .iter()
            .enumerate()
            .map(|(n, (id, _))| {
                (
                    id.to_string(),
                    Candidate {
                        base: "base1".into(),
                        patch_id: Some(format!("patch{n}")),
                        ..Candidate::default()
                    },
                )
            })
            .collect(),
        identity_pages: Some(vec![]),
        fetched: true,
        read_at_ms: 5_000,
        ..Repo::default()
    }
}

fn snap(repo: Repo) -> Snapshot {
    Snapshot {
        repos: BTreeMap::from([("repo".to_string(), repo)]),
    }
}

/// The turn on an observe that read `snap`.
fn observed(snap: &Snapshot, carried: &Carry) -> Decision<Carry> {
    let body = serde_json::to_string(snap).unwrap();
    turn(answered(OBSERVE, "", Answer::Succeeded(body)), carried)
}

fn asked(d: &Decision<Carry>) -> Vec<(&str, &str)> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Request(r) | Effect::Probe(r) => Some((r.name.as_str(), r.key.as_str())),
            _ => None,
        })
        .collect()
}

/// The store call of the note a send-back waits on, as the scheduler hands it back in an answer.
fn note_call(id: &str) -> String {
    serde_json::json!({ "argv": ["work", id, "note", "-", "--writer", "sift"], "body": "evidence" }).to_string()
}

/// The id and text of the one note the decider asked the store for.
fn note_write(d: &Decision<Carry>) -> Write {
    let input = input_of(d, STORE_CALL);
    Write {
        id: decider::store_argv(input).unwrap()[1].clone(),
        text: decider::store_body(input).unwrap(),
        ..Write::default()
    }
}

fn names(d: &Decision<Carry>) -> Vec<&str> {
    asked(d).into_iter().map(|(n, _)| n).collect()
}

fn input_of<'a>(d: &'a Decision<Carry>, name: &str) -> &'a str {
    d.effects
        .iter()
        .find_map(|e| match e {
            Effect::Request(r) | Effect::Probe(r) if r.name == name => Some(r.input.as_str()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no {name} asked for in {:?}", d.effects))
}

/// `repo` with one clean candidate `z` beside its own: what the screen still passes while it
/// leaves the others out.
fn beside_z(mut repo: Repo) -> Repo {
    let z = self::repo(&[("z", "tz")]);
    repo.rows.extend(z.rows);
    repo.branch_tips.extend(z.branch_tips);
    repo.items.extend(z.items);
    repo.candidates.insert(
        "z".into(),
        Candidate {
            base: "base1".into(),
            patch_id: Some("patch-z".into()),
            ..Candidate::default()
        },
    );
    repo
}

const Z_PASSED: [(&str, &str); 1] = [(RECORD_PASS, "z:tz:Sifted")];

fn conflicting() -> Repo {
    let mut repo = repo(&[("a", "t1")]);
    repo.candidates.get_mut("a").unwrap().stacked_on = vec!["pre".into()];
    repo.prereq_state.insert("pre".into(), "REWORK".into());
    repo
}

#[test_id(tpd1w7f)]
#[test]
fn a_wake_asks_for_the_observe_with_the_pool_the_store_listed_and_the_time_it_was_called_at() {
    let facts = Facts {
        reads: [(POOL.to_string(), "[{\"bead_id\":\"a\"}]".to_string())].into(),
        ..Facts::default()
    };
    let d = turn_with(Event::Woke, &Carry::default(), Ok(&facts));
    assert_eq!(names(&d), [OBSERVE]);
    let ask: ObserveIn = serde_json::from_str(input_of(&d, OBSERVE)).unwrap();
    assert_eq!(ask.pool.as_deref(), Some("[{\"bead_id\":\"a\"}]"));
    assert_eq!(
        (ask.now_ms, ask.pinned["SPIRA_RUN"].as_str()),
        (NOW, "run-pinned")
    );
    assert!(matches!(&d.effects[0], Effect::Probe(r) if r.deadline_ms == OBSERVE_DEADLINE_MS));
    assert_eq!(d.next_wake_ms, None);
}

#[test_id(ts4kc5k)]
#[test]
fn a_pool_that_could_not_be_read_is_handed_to_the_observe_as_the_reason_so_its_refusal_is_journaled(
) {
    let d = turn_with(Event::Woke, &Carry::default(), Err("store down"));
    assert_eq!(names(&d), [OBSERVE]);
    let ask: ObserveIn = serde_json::from_str(input_of(&d, OBSERVE)).unwrap();
    assert_eq!(
        (ask.pool, ask.unread.as_deref()),
        (None, Some("store down"))
    );
    assert_eq!(d.carry, Carry::default());
}

#[test_id(tq6zv0e)]
#[test]
fn an_observe_that_failed_or_timed_out_looks_again_a_cadence_later_and_one_lost_at_a_restart_does_not(
) {
    for outcome in [
        Answer::Failed("no git".into()),
        Answer::TimedOut {
            lost_at_restart: false,
        },
    ] {
        let waiting = Facts {
            reads: [(POOL.to_string(), r#"[{"id":"a"}]"#.to_string())].into(),
            ..Facts::default()
        };
        let d = turn_with(
            answered(OBSERVE, "", outcome.clone()),
            &Carry::default(),
            Ok(&waiting),
        );
        assert!(d.effects.is_empty());
        assert_eq!(d.next_wake_ms, Some(NOW + CADENCE_MS));
        let idle = turn(answered(OBSERVE, "", outcome), &Carry::default());
        assert_eq!(idle.next_wake_ms, None);
    }
    let garbled = turn(
        answered(OBSERVE, "", Answer::Succeeded("not a snapshot".into())),
        &Carry::default(),
    );
    assert_eq!(garbled.next_wake_ms, None);
    let lost = turn(
        answered(
            OBSERVE,
            "",
            Answer::TimedOut {
                lost_at_restart: true,
            },
        ),
        &Carry::default(),
    );
    assert_eq!(lost.next_wake_ms, None);
}

#[test_id(tz3k8ya)]
#[test]
fn a_quiet_pass_over_an_empty_pool_asks_for_nothing_and_carries_nothing() {
    let d = observed(&snap(repo(&[])), &Carry::default());
    assert!(d.effects.is_empty());
    assert_eq!(d.carry, Carry::default());
    assert_eq!(
        asked(&observed(&snap(repo(&[("a", "t1")])), &Carry::default())).len(),
        1
    );
}

#[test_id(t0vd9ra)]
#[test]
fn a_repo_with_an_empty_pool_does_nothing_even_when_its_base_was_not_fetched() {
    let mut empty = repo(&[]);
    empty.fetched = false;
    let d = observed(&snap(empty), &Carry::default());
    assert!(d.effects.is_empty());
    assert_eq!(d.carry, Carry::default());
    let mut unfetched = repo(&[("a", "t1")]);
    unfetched.fetched = false;
    assert_eq!(
        names(&observed(&snap(unfetched), &Carry::default())),
        [FETCH_BASE]
    );
}

#[test_id(tx5hb1n)]
#[test]
fn a_repo_whose_base_was_not_fetched_asks_for_the_fetch_and_screens_nothing() {
    let mut unfetched = repo(&[("a", "t1")]);
    unfetched.fetched = false;
    let d = observed(&snap(unfetched), &Carry::default());
    assert_eq!(asked(&d), [(FETCH_BASE, "repo:5000")]);
    assert_eq!(input_of(&d, FETCH_BASE), "repo");
    assert!(d.carry.beads.is_empty());
}

#[test_id(tj7cg4s)]
#[test]
fn a_fetched_base_wakes_the_decider_to_ask_for_the_observe_again() {
    let d = turn(
        answered(FETCH_BASE, "repo", Answer::Succeeded("fetched".into())),
        &Carry::default(),
    );
    assert_eq!(names(&d), [OBSERVE]);
    let refused = turn(
        answered(FETCH_BASE, "repo", Answer::Failed("no remote".into())),
        &Carry::default(),
    );
    assert!(refused.effects.is_empty());
}

#[test_id(tn2yr6u)]
#[test]
fn a_clean_candidate_is_passed_at_its_tip_and_its_pass_is_asked_for_once_and_screened() {
    let d = observed(&snap(repo(&[("a", "t1")])), &Carry::default());
    assert_eq!(asked(&d), [(RECORD_PASS, "a:t1:Sifted")]);
    let w: Write = serde_json::from_str(input_of(&d, RECORD_PASS)).unwrap();
    assert_eq!((w.id.as_str(), w.tip.as_str()), ("a", "t1"));
    assert_eq!(d.carry.beads["a"], (Sifted::Screened, "t1".to_string()));
    assert!(matches!(&d.effects[0], Effect::Request(r) if r.deadline_ms == 10_000));
}

#[test_id(tg4hu8k)]
#[test]
fn a_recorded_pass_hands_work_submitted_to_both_batchers_at_the_tip_it_passed() {
    let input = serde_json::to_string(&Write {
        id: "a".into(),
        tip: "t1".into(),
        ..Write::default()
    })
    .unwrap();
    let d = turn(
        answered(RECORD_PASS, &input, Answer::Succeeded("sifted a".into())),
        &Carry::default(),
    );
    let handed: Vec<(&str, &str, &str)> = d
        .effects
        .iter()
        .filter_map(|e| match e {
            Effect::Emit { stream, tag, body } => {
                Some((stream.as_str(), tag.as_str(), body.as_str()))
            }
            _ => None,
        })
        .collect();
    let body = r#"{"id":"a","tip":"t1"}"#;
    assert_eq!(
        handed,
        [
            ("task.batcher.local", "work.submitted", body),
            ("task.batcher.forge", "work.submitted", body)
        ]
    );
    for refused in [
        Answer::Failed("moved".into()),
        Answer::TimedOut {
            lost_at_restart: false,
        },
    ] {
        let d = turn(answered(RECORD_PASS, &input, refused), &Carry::default());
        assert!(d.effects.is_empty());
        assert_eq!(d.next_wake_ms, Some(NOW + CADENCE_MS));
    }
}

#[test_id(t1a6pw3)]
#[test]
fn a_pass_already_recorded_at_the_tip_is_not_recorded_again() {
    let mut recorded = repo(&[("a", "t1")]);
    recorded.rows[0].sifted_tip = Some("t1".into());
    assert_eq!(
        asked(&observed(&snap(beside_z(recorded)), &Carry::default())),
        Z_PASSED
    );
}

#[test_id(tr8ew5q)]
#[test]
fn a_candidate_whose_row_is_held_or_ejected_at_its_tip_is_not_screened() {
    let mut held = repo(&[("a", "t1")]);
    held.rows[0].holds = vec!["ask".into()];
    assert_eq!(
        asked(&observed(&snap(beside_z(held)), &Carry::default())),
        Z_PASSED
    );
    let mut ejected = repo(&[("a", "t1")]);
    ejected.rows[0].ejected_red_tip = Some("t1".into());
    assert_eq!(
        asked(&observed(&snap(beside_z(ejected)), &Carry::default())),
        Z_PASSED
    );
}

#[test_id(tm9xk2d)]
#[test]
fn a_candidate_whose_branch_moved_past_its_recorded_tip_is_not_screened() {
    let mut moved = repo(&[("a", "t1")]);
    moved.branch_tips.insert("a".into(), "t2".into());
    assert_eq!(
        asked(&observed(&snap(beside_z(moved)), &Carry::default())),
        Z_PASSED
    );
}

#[test_id(tc3ns7j)]
#[test]
fn two_candidates_with_one_patch_supersede_the_later_by_id_under_the_earlier() {
    let mut twins = repo(&[("a", "t1"), ("b", "t2")]);
    twins.candidates.get_mut("b").unwrap().patch_id = Some("patch0".into());
    let d = observed(&snap(twins), &Carry::default());
    assert!(
        asked(&d).contains(&(STORE_CALL, "b:superseded-by:a")),
        "{:?}",
        d.effects
    );
    let argv = decider::store_argv(input_of(&d, STORE_CALL)).unwrap();
    assert_eq!(
        argv,
        ["close", "b", "--reason-file", "-", "--actor", "sift", "--superseded-by", "a"]
    );
    assert_eq!(
        decider::store_body(input_of(&d, STORE_CALL)).as_deref(),
        Some("Sift: identical patch (patch-id) to a.")
    );
    assert!(!asked(&d)
        .iter()
        .any(|(n, k)| *n == RECORD_PASS && k.starts_with("b:")));
}

#[test_id(tw0fq4h)]
#[test]
fn a_duplicate_of_an_open_round_member_is_superseded_under_that_member() {
    let mut round = repo(&[("a", "t1"), ("z", "t9")]);
    round.open_round = vec!["a0:t0".into()];
    round.candidates.insert(
        "a0".into(),
        Candidate {
            base: "base1".into(),
            patch_id: Some("patch1".into()),
            ..Candidate::default()
        },
    );
    let d = observed(&snap(round), &Carry::default());
    assert!(
        asked(&d).contains(&(STORE_CALL, "z:superseded-by:a0")),
        "{:?}",
        d.effects
    );
    let close = input_of(&d, STORE_CALL);
    let unanswered = turn(
        answered(STORE_CALL, close, Answer::Failed("no answer".into())),
        &d.carry,
    );
    assert_eq!(unanswered.next_wake_ms, Some(NOW + CADENCE_MS));
}

#[test_id(ty7bd1m)]
#[test]
fn a_member_stacked_on_a_held_item_is_dropped_and_so_is_one_stacked_on_that_member() {
    let mut stacked = repo(&[("a", "t1"), ("b", "t2"), ("c", "t3")]);
    stacked.rows.push(PoolRow {
        holds: vec!["ask".into()],
        ..pool_row("held", "t0")
    });
    stacked.stack = BTreeMap::from([
        ("a".to_string(), vec!["held".to_string()]),
        ("b".to_string(), vec!["a".to_string()]),
    ]);
    let ids: Vec<String> = stacked.pool().into_iter().map(|c| c.id).collect();
    assert_eq!(ids, ["c"]);
    let d = observed(&snap(stacked), &Carry::default());
    assert_eq!(asked(&d), [(RECORD_PASS, "c:t3:Sifted")]);
}

#[test_id(tk5vz9e)]
#[test]
fn a_member_stacked_on_an_item_outside_the_pool_that_is_held_or_whose_tip_moved_is_dropped() {
    let mut outside = repo(&[("a", "t1"), ("b", "t2")]);
    outside.outside = vec![PoolRow {
        holds: vec!["wait".into()],
        ..pool_row("o", "x")
    }];
    outside.stack = BTreeMap::from([("a".to_string(), vec!["o".to_string()])]);
    assert_eq!(
        outside
            .pool()
            .iter()
            .map(|c| c.id.as_str())
            .collect::<Vec<_>>(),
        ["b"]
    );
    let mut moved = repo(&[("a", "t1"), ("b", "t2")]);
    moved.branch_tips.insert("a".into(), "other".into());
    moved.stack = BTreeMap::from([("b".to_string(), vec!["a".to_string()])]);
    assert!(moved.pool().is_empty());
}

#[test_id(ta2gh6r)]
#[test]
fn the_pool_reads_submitted_and_certified_rows_at_their_live_tip_with_a_content_row_and_no_other() {
    let mut mixed = repo(&[
        ("a", "t1"),
        ("b", "t2"),
        ("c", "t3"),
        ("d", "t4"),
        ("e", "t5"),
    ]);
    mixed.rows[1].state = "REWORK".into();
    mixed.rows[0].state = "CERTIFIED".into();
    mixed.rows[3].ejected_red_tip = Some("t4".into());
    mixed.rows[4].holds = vec!["manual".into()];
    mixed.items.remove("c");
    let ids: Vec<String> = mixed.pool().into_iter().map(|c| c.id).collect();
    assert_eq!(ids, ["a", "e"]);
}

#[test_id(tf6pn3c)]
#[test]
fn only_a_manual_or_operator_hold_leaves_a_bead_in_the_screen() {
    for (hold, screened) in [
        ("manual", true),
        ("operator", true),
        ("ask", false),
        ("wait", false),
        ("", false),
    ] {
        let mut one = repo(&[("a", "t1")]);
        one.rows[0].holds = vec![hold.into()];
        assert_eq!(!one.pool().is_empty(), screened, "{hold:?}");
    }
}

#[test_id(tu1dy8w)]
#[test]
fn a_candidate_stacked_on_a_prerequisite_in_rework_is_noted_and_its_send_back_waits_for_the_note() {
    let d = observed(&snap(conflicting()), &Carry::default());
    assert_eq!(asked(&d), [(STORE_CALL, "a:t1:note")]);
    let w: Write = note_write(&d);
    assert!(w.text.contains("pre"), "{}", w.text);
    let held = &d.carry.pending["a:t1:note"];
    assert_eq!(
        (held.effect.as_str(), held.key.as_str()),
        (SEND_BACK, "a:t1:GateRed")
    );
    let back: Write = serde_json::from_str(&held.input).unwrap();
    assert_eq!(
        (back.text.as_str(), back.brief.as_str()),
        ("suites-failed", w.text.as_str())
    );
    assert_eq!(d.carry.sent["a"].outcome, Outcome::Pending);
    assert_eq!(
        (
            d.carry.sent["a"].tip.as_str(),
            d.carry.sent["a"].base.as_str()
        ),
        ("t1", "base1")
    );
    assert_eq!(d.carry.beads["a"], (Sifted::SentBack(1), "t1".to_string()));
}

#[test_id(tb4sm0x)]
#[test]
fn the_send_back_is_made_only_after_its_note_succeeded() {
    let waiting = observed(&snap(conflicting()), &Carry::default()).carry;
    let note = note_call("a");
    let d = turn(
        answered(STORE_CALL, &note, Answer::Succeeded("noted a".into())),
        &waiting,
    );
    assert_eq!(asked(&d), [(SEND_BACK, "a:t1:GateRed")]);
    assert!(d.carry.pending.is_empty());
    assert!(matches!(&d.effects[0], Effect::Request(r) if r.deadline_ms == 10_000));
}

#[test_id(tl9ju5v)]
#[test]
fn a_note_that_failed_holds_the_send_back_back_and_records_the_failure() {
    let waiting = observed(&snap(conflicting()), &Carry::default()).carry;
    let note = note_call("a");
    let failed = turn(
        answered(STORE_CALL, &note, Answer::Failed("store down".into())),
        &waiting,
    );
    assert!(failed.effects.is_empty());
    assert!(failed.carry.pending.is_empty());
    assert_eq!(
        failed.carry.sent["a"].outcome,
        Outcome::Failed("store down".into())
    );
    let slow = turn(
        answered(
            STORE_CALL,
            &note,
            Answer::TimedOut {
                lost_at_restart: false,
            },
        ),
        &waiting,
    );
    assert_eq!(
        slow.carry.sent["a"].outcome,
        Outcome::Failed("timed out after 10000 ms".into())
    );
    let lost = turn(
        answered(
            STORE_CALL,
            &note,
            Answer::TimedOut {
                lost_at_restart: true,
            },
        ),
        &waiting,
    );
    assert_eq!(
        lost.carry.sent["a"].outcome,
        Outcome::Failed("lost at a restart".into())
    );
    for d in [failed, slow, lost] {
        assert_eq!(d.next_wake_ms, Some(NOW + CADENCE_MS));
        let again = observed(&snap(conflicting()), &d.carry);
        assert_eq!(asked(&again), [(STORE_CALL, "a:t1:note")]);
        assert_eq!(again.carry.beads["a"], (Sifted::SentBack(1), "t1".to_string()));
    }
}

#[test_id(tt1flxu)]
#[test]
fn a_send_back_that_never_landed_is_asked_for_again_without_a_second_note() {
    let mut carry = observed(&snap(conflicting()), &Carry::default()).carry;
    carry = turn(
        answered(STORE_CALL, &note_call("a"), Answer::Succeeded("noted".into())),
        &carry,
    )
    .carry;
    let sent = serde_json::to_string(&Write {
        id: "a".into(),
        tip: "t1".into(),
        ..Write::default()
    })
    .unwrap();
    for _ in 0..=SEND_BACK_CAP {
        let failed = turn(
            answered(SEND_BACK, &sent, Answer::Failed("no answer".into())),
            &carry,
        );
        assert_eq!(failed.next_wake_ms, Some(NOW + CADENCE_MS));
        let again = observed(&snap(conflicting()), &failed.carry);
        assert_eq!(asked(&again), [(SEND_BACK, "a:t1:GateRed")]);
        assert_eq!(again.carry.beads["a"], (Sifted::SentBack(1), "t1".to_string()));
        carry = again.carry;
    }
}

#[test_id(tz8rq2g)]
#[test]
fn a_send_back_that_ended_settles_its_attempt_as_applied_or_failed() {
    let waiting = observed(&snap(conflicting()), &Carry::default()).carry;
    let sent = serde_json::to_string(&Write {
        id: "a".into(),
        tip: "t1".into(),
        ..Write::default()
    })
    .unwrap();
    let ok = turn(
        answered(SEND_BACK, &sent, Answer::Succeeded("sent a back".into())),
        &waiting,
    );
    assert_eq!(ok.carry.sent["a"].outcome, Outcome::Applied);
    let moved = turn(
        answered(
            SEND_BACK,
            &sent,
            Answer::Failed("a moved since screening".into()),
        ),
        &waiting,
    );
    assert_eq!(
        moved.carry.sent["a"].outcome,
        Outcome::Failed("a moved since screening".into())
    );
    let other = serde_json::to_string(&Write {
        id: "a".into(),
        tip: "t0".into(),
        ..Write::default()
    })
    .unwrap();
    let old = turn(
        answered(SEND_BACK, &other, Answer::Succeeded("x".into())),
        &waiting,
    );
    assert_eq!(old.carry.sent["a"].outcome, Outcome::Pending);
}

#[test_id(te3wc7l)]
#[test]
fn a_send_back_already_attempted_at_the_same_tip_and_base_is_not_made_again() {
    let first = observed(&snap(conflicting()), &Carry::default()).carry;
    let first_effects = observed(&snap(conflicting()), &Carry::default());
    assert_eq!(names(&first_effects), [STORE_CALL]);
    let again = observed(&snap(conflicting()), &first);
    assert!(again.effects.is_empty(), "{:?}", again.effects);
    assert_eq!(again.carry.sent, first.sent);
    assert_eq!(again.carry.beads, first.beads);
}

#[test_id(th5kt1b)]
#[test]
fn a_new_base_makes_the_send_back_attemptable_again() {
    let first = observed(&snap(conflicting()), &Carry::default()).carry;
    let mut moved = conflicting();
    moved.candidates.get_mut("a").unwrap().base = "base2".into();
    let d = observed(&snap(moved), &first);
    assert!(names(&d).contains(&STORE_CALL), "{:?}", d.effects);
}

#[test_id(tp7zd4n)]
#[test]
fn a_record_of_a_send_back_for_a_bead_no_longer_in_its_repo_is_forgotten() {
    let mut carry = observed(&snap(conflicting()), &Carry::default()).carry;
    let gone = snap(repo(&[("b", "t2")]));
    assert!(!observed(&gone, &carry).carry.sent.contains_key("a"));
    carry.sent.get_mut("a").unwrap().repo = "unread".into();
    assert!(observed(&gone, &carry).carry.sent.contains_key("a"));
}

#[test_id(tv2mg9y)]
#[test]
fn an_identity_check_that_could_not_run_holds_the_candidate_out_with_no_request() {
    let mut unread = repo(&[("a", "t1")]);
    unread.identity_pages = None;
    assert!(observed(&snap(unread), &Carry::default())
        .effects
        .is_empty());
    let mut other = repo(&[("a", "t1")]);
    other.identity_pages = None;
    let held_out = observed(&snap(beside_z(other)), &Carry::default());
    assert!(
        held_out.effects.is_empty(),
        "no page could be read, so no candidate is judged"
    );
    let ok = observed(&snap(beside_z(repo(&[("a", "t1")]))), &Carry::default());
    assert_eq!(asked(&ok), [(RECORD_PASS, "a:t1:Sifted"), Z_PASSED[0]]);
    let mut fault = repo(&[("a", "t1")]);
    fault.candidates.get_mut("a").unwrap().identity_error = Some(format!("{INFRA_FAULT}no pages"));
    assert_eq!(
        asked(&observed(&snap(beside_z(fault)), &Carry::default())),
        Z_PASSED
    );
}

#[test_id(ts6bx3o)]
#[test]
fn an_identity_gap_or_a_refused_identity_check_is_sent_back_like_any_other_finding() {
    let mut gap = repo(&[("a", "t1")]);
    gap.candidates.get_mut("a").unwrap().identity_gap = Some("names a person".into());
    let d = observed(&snap(gap), &Carry::default());
    assert_eq!(names(&d), [STORE_CALL]);
    let w: Write = note_write(&d);
    assert!(
        w.text.contains("[policy-violation] names a person"),
        "{}",
        w.text
    );
    let mut refused = repo(&[("a", "t1")]);
    refused.candidates.get_mut("a").unwrap().identity_error = Some("a page is unreadable".into());
    let d = observed(&snap(refused), &Carry::default());
    let w: Write = note_write(&d);
    assert!(
        w.text
            .contains("identity check refused: a page is unreadable"),
        "{}",
        w.text
    );
}

#[test_id(ti0ap8z)]
#[test]
fn a_bead_that_declares_a_target_with_no_verdict_is_sent_back_for_it() {
    let mut targeted = repo(&[("a", "t1")]);
    targeted
        .items
        .insert("a".into(), "Target: wall < 10 s\nnothing else".into());
    let d = observed(&snap(targeted), &Carry::default());
    let w: Write = note_write(&d);
    assert!(
        w.text.contains("declares target [wall < 10 s]"),
        "{}",
        w.text
    );
}

#[test_id(tj3qe6f)]
#[test]
fn a_target_is_read_as_met_when_a_verdict_names_it_and_a_short_needs_a_follow_on_or_escalation() {
    let with = |verdict: &str| format!("Target: x < 1\n{verdict}");
    assert_eq!(target_gap("no target at all"), None);
    assert_eq!(target_gap(&with("TARGET VERDICT: MET [x < 1] 0.5")), None);
    assert_eq!(
        target_gap(&with("TARGET VERDICT: SHORT [x < 1] 2 follow-on: sp-f")),
        None
    );
    assert_eq!(
        target_gap(&with("TARGET VERDICT: SHORT [x < 1] 2 escalation: sp-e")),
        None
    );
    assert!(target_gap(&with("TARGET VERDICT: SHORT [x < 1] 2"))
        .unwrap()
        .contains("SHORT"));
    assert!(target_gap("Target: x < 1").unwrap().contains("no verdict"));
}

#[test_id(tr4uk0c)]
#[test]
fn a_candidate_whose_trial_merge_or_git_read_failed_passes_unscreened_with_no_request() {
    let mut failed = repo(&[("a", "t1")]);
    failed.candidates.get_mut("a").unwrap().error = Some("merge-tree: bad object".into());
    let d = observed(&snap(beside_z(failed)), &Carry::default());
    assert_eq!(asked(&d), Z_PASSED, "{:?}", d.effects);
    assert!(!d.carry.beads.contains_key("a"));
    let mut unread = repo(&[("a", "t1")]);
    unread.candidates.get_mut("a").unwrap().patch_id = None;
    assert_eq!(
        asked(&observed(&snap(beside_z(unread)), &Carry::default())),
        Z_PASSED
    );
}

#[test_id(tq1ys5t)]
#[test]
fn a_branch_that_conflicts_with_the_base_is_passed_for_the_cut_to_resolve_and_not_sent_back() {
    let mut clash = repo(&[("a", "t1")]);
    clash.candidates.get_mut("a").unwrap().conflicts = vec!["src/x.rs".into()];
    assert_eq!(
        asked(&observed(&snap(clash), &Carry::default())),
        [(RECORD_PASS, "a:t1:Sifted")]
    );
}

#[test_id(tx9dn2h)]
#[test]
fn a_bead_with_no_base_read_for_any_candidate_is_left_unscreened() {
    let mut baseless = repo(&[("a", "t1")]);
    baseless.candidates.get_mut("a").unwrap().base = String::new();
    assert!(observed(&snap(baseless), &Carry::default())
        .effects
        .is_empty());
    assert_eq!(
        asked(&observed(&snap(repo(&[("a", "t1")])), &Carry::default())).len(),
        1
    );
}

#[test_id(tb7lv3a)]
#[test]
fn a_bead_sent_back_the_cap_of_times_is_held_out_as_capped_and_not_noted_again() {
    let mut carry = Carry::default();
    carry
        .beads
        .insert("a".into(), (Sifted::SentBack(SEND_BACK_CAP), "old".into()));
    let d = observed(&snap(conflicting()), &carry);
    assert!(d.effects.is_empty(), "{:?}", d.effects);
    assert_eq!(d.carry.beads["a"], (Sifted::Capped, "t1".to_string()));
    assert!(d.carry.pending.is_empty());
    let again = observed(&snap(conflicting()), &d.carry);
    assert_eq!(again.carry.beads, d.carry.beads);
}

#[test_id(tw5ro8i)]
#[test]
fn a_bead_sent_back_below_the_cap_counts_up_one_step_to_the_next_send_back() {
    let mut carry = Carry::default();
    carry
        .beads
        .insert("a".into(), (Sifted::SentBack(1), "old".into()));
    let d = observed(&snap(conflicting()), &carry);
    assert_eq!(d.carry.beads["a"], (Sifted::SentBack(2), "t1".to_string()));
}

#[test_id(tg8hc6p)]
#[test]
fn the_wake_for_a_timed_wait_is_its_end_measured_from_the_observe_s_read() {
    let mut waiting = repo(&[]);
    waiting.wait_ends_s = Some(20);
    waiting.read_at_ms = 12_000;
    assert_eq!(
        observed(&snap(waiting), &Carry::default()).next_wake_ms,
        Some(NOW + 8_000)
    );
    assert_eq!(
        observed(&snap(repo(&[])), &Carry::default()).next_wake_ms,
        None
    );
}

#[test_id(tk2ez7m)]
#[test]
fn a_send_back_waits_on_the_key_of_its_own_note() {
    assert_eq!(note_key("a:t1:GateRed"), "a:t1:note");
    assert_eq!(note_key("odd"), "odd:note");
}

fn states() -> Vec<Sifted> {
    vec![
        Sifted::Unrecorded,
        Sifted::Screened,
        Sifted::SentBack(1),
        Sifted::SentBack(2),
        Sifted::SentBack(3),
        Sifted::Capped,
        Sifted::Mending,
    ]
}

#[test_id(tn6wa1d)]
#[test]
fn every_move_of_the_table_is_made_and_every_other_is_refused_naming_the_state() {
    for from in states() {
        for to in states() {
            let legal = MOVES.contains(&(from, to));
            match record("b", from, to) {
                Ok(at) => assert!(legal && at == to, "{from:?} -> {to:?}"),
                Err(why) => {
                    assert!(!legal, "{from:?} -> {to:?}: {why}");
                    assert!(why.starts_with(&format!("b is {from:?}")), "{why}");
                }
            }
        }
    }
    assert_eq!(MOVES.len(), 21);
    assert!(record("b", Sifted::Screened, Sifted::SentBack(2)).is_err());
    assert!(record("b", Sifted::Capped, Sifted::SentBack(1)).is_err());
    assert!(record("b", Sifted::Screened, Sifted::Unrecorded)
        .unwrap_err()
        .contains("unrecorded"));
}

/// The decider's turn on a bead standing at `from` for `tip`, whose candidate has a finding when
/// `broken`; the state it leaves the bead in.
fn left_by_a_turn(from: Sifted, broken: bool) -> Sifted {
    let mut carry = Carry::default();
    carry.beads.insert("a".into(), (from, "old".into()));
    let mut one = repo(&[("a", "t1")]);
    if broken {
        one.candidates.get_mut("a").unwrap().stacked_on = vec!["pre".into()];
        one.prereq_state.insert("pre".into(), "REWORK".into());
    }
    observed(&snap(one), &carry).carry.beads["a"].0
}

#[test_id(t3g57ot)]
#[test]
fn the_decider_makes_each_move_of_the_table_that_a_screen_can_make_and_none_to_mending() {
    let mut made = vec![];
    for (from, to) in MOVES.iter().copied() {
        if to == Sifted::Mending {
            continue;
        }
        let broken = !matches!(to, Sifted::Screened);
        assert_eq!(left_by_a_turn(from, broken), to, "{from:?} -> {to:?}");
        made.push((from, to));
    }
    assert_eq!(
        made.len(),
        MOVES.len() - 7,
        "every state moves to mending, which only a mender asks"
    );
    for from in states() {
        let after = left_by_a_turn(from, true);
        assert!(
            MOVES.contains(&(from, after)),
            "{from:?} left a bead {after:?}, which the table does not allow"
        );
    }
}

#[test_id(tt3gb5u)]
#[test]
fn an_event_heard_from_another_stream_changes_nothing_and_asks_for_nothing() {
    let d = turn(
        Event::Heard {
            tag: "x".into(),
            body: String::new(),
        },
        &Carry::default(),
    );
    assert_eq!(
        (d.effects.len(), d.next_wake_ms, d.carry),
        (0, None, Carry::default())
    );
}
