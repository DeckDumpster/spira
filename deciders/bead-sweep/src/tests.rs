use super::*;
use crate::hold_sweep::delivered::Question;
use decider::Asked;
use serde_json::json;

const NOW: f64 = 1_000_000.0;
const NOW_MS: u64 = 1_000_000_000;

fn sweep() -> Config {
    Config {
        interval_ms: 60_000,
        ask_label: "ask".into(),
        home_repo: "home".into(),
        hold_min: 60,
        rework_min: 30,
        cert_min: 30,
        wait_min: 30,
        batch_min: 20,
        stop_review_secs: 3600,
        repair_labels: vec!["incident-x".into()],
    }
}

fn ago(minutes: f64) -> Option<f64> {
    Some(NOW - minutes * 60.0)
}

fn row(id: &str, state: &str, age_min: f64) -> Row {
    Row {
        id: id.into(),
        state: state.into(),
        since: ago(age_min),
        ..Default::default()
    }
}

fn bead(id: &str, labels: &[&str]) -> Bead {
    Bead {
        id: id.into(),
        labels: labels.iter().map(|l| l.to_string()).collect(),
        open: true,
        priority: 2,
        title: format!("title of {id}"),
        ..Default::default()
    }
}

fn snap(rows: Vec<Row>, content: Vec<Bead>) -> Snapshot {
    Snapshot {
        rows,
        content,
        ..Default::default()
    }
}

/// A row as the lifecycle `list` prints it.
fn listed_row(r: &Row) -> Value {
    let mut view = json!({});
    if let Some(v) = &r.claim {
        view["verdict"] = json!(v);
    }
    if let Some(why) = &r.claim_why {
        match why.strip_prefix("no ") {
            Some(m) => view["missing"] = json!([m]),
            None => view["error"] = json!(why),
        }
    }
    let mut out = json!({
        "bead_id": r.id, "state": r.state, "holds": r.holds, "since": r.since,
        "blocked_by": r.blocked_by, "reason": r.reason, "lease_until": r.lease_until,
        "holder": r.holder, "claim_view": view, "express": r.express,
        "unheld_at": r.unheld_at, "ask_since": r.ask_since,
        "claimable_since": r.claimable_at.map(|t| iso(t as u64)),
        "claim": if r.claim_unset { Value::Null } else { json!({}) },
    });
    if r.holds.iter().any(|h| h == "manual") {
        let mut hold = json!({});
        if let Some(at) = r.held_at {
            hold["at"] = json!(at);
        }
        if let Some(d) = &r.hold_review {
            hold["detail"] = json!(d);
        }
        out["manual_hold"] = hold;
    }
    out
}

/// A content bead as `content list` prints it.
fn listed_bead(b: &Bead) -> Value {
    json!({
        "id": b.id, "labels": b.labels, "issue_type": b.issue_type,
        "status": if b.open { "open" } else { "blocked" },
        "priority": b.priority, "title": b.title,
    })
}

/// The facts the store would give for `s`, with the sentinel call's carry `called`.
fn facts_of(s: &Snapshot, called: Option<Value>) -> Facts {
    let rows: Vec<Value> = s.rows.iter().map(listed_row).collect();
    let terminal: Vec<Value> = s
        .terminal
        .iter()
        .map(|(i, st)| json!({"bead_id": i, "state": st}))
        .collect();
    let content: Vec<Value> = s.content.iter().map(listed_bead).collect();
    Facts {
        reads: [
            (ROWS.to_string(), Value::from(rows).to_string()),
            (ASKS.to_string(), "[]".to_string()),
            (CONTENT.to_string(), Value::from(content).to_string()),
            (TERMINAL.to_string(), Value::from(terminal).to_string()),
            (
                BIAS.to_string(),
                if s.bias.is_empty() {
                    "null".to_string()
                } else {
                    json!({"rules": s.bias, "set_by": "t", "set_at": 1}).to_string()
                },
            ),
        ]
        .into(),
        carries: called
            .map(|c| (CALL.to_string(), c.to_string()))
            .into_iter()
            .collect(),
        ..Facts::default()
    }
}

fn files_of(s: &Snapshot) -> String {
    serde_json::to_string(&Files {
        stops: s.stops.clone(),
        reserved: s.reserved.clone(),
        carried: s.carried.clone(),
        pr_repos: s.pr_repos.clone(),
        waits: s.waits.clone(),
        concierge: Looked::default(),
    })
    .unwrap()
}

fn turn(event: Event, carry: &Carry, facts: Result<&Facts, &str>, now_ms: u64) -> Decision<Carry> {
    Decide::default().decide(&Input {
        event: &event,
        now_ms,
        facts,
        delivered: &[],
        carried: carry,
        config: &sweep(),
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

/// The carry of a turn that has already asked by id every bead `s` names without a live row.
fn asked_for(s: &Snapshot) -> Carry {
    Carry {
        asking: asking_of(&unrowed(&s.rows, &s.content)),
        ..Carry::default()
    }
}

/// The turn that hears the observe answer for `s`, asked with `input`.
fn look(s: &Snapshot, called: Option<Value>, input: &str, carry: &Carry) -> Decision<Carry> {
    let facts = facts_of(s, called);
    turn(
        answered(OBSERVE, input, Outcome::Succeeded(files_of(s))),
        carry,
        Ok(&facts),
        NOW_MS,
    )
}

/// The world `s` judged after a repair that gave rows to `repaired`.
fn judged(s: &Snapshot, called: Option<Value>, repaired: &Repaired) -> Decision<Carry> {
    look(
        s,
        called,
        &serde_json::to_string(repaired).unwrap(),
        &asked_for(s),
    )
}

fn changes(d: &Decision<Carry>) -> Vec<Change> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Publish(c) => Some(c.clone()),
            _ => None,
        })
        .collect()
}

/// What each subject a pass holds is said with, in subject order.
fn held(d: &Decision<Carry>) -> Vec<String> {
    d.carry.published.values().map(|c| c.text.clone()).collect()
}

fn lines_with(s: &Snapshot, called: Option<Value>) -> Vec<String> {
    held(&judged(s, called, &Repaired::default()))
}

fn lines(s: &Snapshot) -> Vec<String> {
    lines_with(s, None)
}

fn only(s: &Snapshot) -> String {
    let all = lines(s);
    assert_eq!(all.len(), 1, "{all:?}");
    all[0].clone()
}

fn room(since_ms: Option<u64>) -> Value {
    json!({"room_since_ms": since_ms, "room_at_ms": NOW_MS, "state": "x"})
}

fn requests(d: &Decision<Carry>, name: &str) -> Vec<Request> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Request(r) | Effect::Probe(r) if r.name == name => Some(r.clone()),
            _ => None,
        })
        .collect()
}

#[test_id(t0tm5fp)]
#[test]
fn an_open_bead_with_no_row_is_rowless_unless_it_is_an_ask_epic_or_terminal() {
    let mut epic = bead("sp-e", &[]);
    epic.issue_type = Some("epic".into());
    let mut s = snap(
        vec![],
        vec![
            bead("sp-a", &[]),
            bead("sp-b", &["ask"]),
            epic,
            bead("sp-t", &[]),
        ],
    );
    s.terminal = vec![("sp-t".into(), "DONE".into())];
    assert_eq!(
        lines(&s),
        vec!["SUSPECT sp-a ROWLESS open bead with no lifecycle row"]
    );
}

#[test_id(t1p9xo7)]
#[test]
fn a_poisoned_or_ask_held_row_is_named_with_its_reason() {
    let mut p = row("sp-p", "READY", 1.0);
    p.holds = vec!["poison".into()];
    p.reason = "bad".into();
    assert_eq!(
        only(&snap(vec![p], vec![])),
        "SUSPECT sp-p READY POISONED (bad)"
    );
    let mut a = row("sp-q", "READY", 1.0);
    a.holds = vec!["ask".into()];
    a.reason = "waiting".into();
    assert_eq!(
        only(&snap(vec![a], vec![])),
        "SUSPECT sp-q READY ASK HOLD unanswered (waiting)"
    );
}

#[test_id(tv2y6r0)]
#[test]
fn a_row_labelled_with_the_ask_label_is_never_a_suspect() {
    let mut p = row("sp-p", "READY", 1.0);
    p.holds = vec!["poison".into()];
    assert!(!lines(&snap(vec![p.clone()], vec![bead("sp-p", &[])])).is_empty());
    assert!(lines(&snap(vec![p], vec![bead("sp-p", &["ask"])])).is_empty());
}

#[test_id(tavnb3a)]
#[test]
fn a_manual_hold_with_no_hold_event_in_history_is_a_suspect() {
    let mut r = row("sp-h", "READY", 1.0);
    r.holds = vec!["manual".into()];
    assert!(only(&snap(vec![r], vec![])).contains("MANUAL HOLD with no Hold event"));
}

#[test_id(tkf6wb2)]
#[test]
fn a_manual_hold_is_stale_only_past_the_hold_limit() {
    let mut r = row("sp-h", "READY", 1.0);
    r.holds = vec!["manual".into()];
    r.held_at = ago(125.0);
    assert!(only(&snap(vec![r.clone()], vec![])).contains("STALE HOLD manual, held 2h05m"));
    r.held_at = ago(60.0);
    assert!(lines(&snap(vec![r], vec![])).is_empty());
}

#[test_id(t0km6mn)]
#[test]
fn a_manual_hold_whose_record_lacks_the_raise_decides_nothing() {
    let mut r = row("sp-h", "READY", 1.0);
    r.holds = vec!["manual".into()];
    let s = snap(vec![r], vec![]);
    let mut facts = facts_of(&s, None);
    let whole = turn(
        answered(OBSERVE, "{\"ids\":[]}", Outcome::Succeeded(files_of(&s))),
        &Carry::default(),
        Ok(&facts),
        NOW_MS,
    );
    assert!(
        whole.next_wake_ms.is_some(),
        "with the raise recorded, the world is judged"
    );
    let rows: Vec<Value> = s
        .rows
        .iter()
        .map(|r| {
            let mut v = listed_row(r);
            v.as_object_mut().unwrap().remove("manual_hold");
            v
        })
        .collect();
    facts
        .reads
        .insert(ROWS.into(), Value::from(rows).to_string());
    let d = turn(
        answered(OBSERVE, "{\"ids\":[]}", Outcome::Succeeded(files_of(&s))),
        &Carry::default(),
        Ok(&facts),
        NOW_MS,
    );
    assert!(d.effects.is_empty() && d.carry == Carry::default());
}

#[test_id(tsxcyvz)]
#[test]
fn a_blocked_by_edge_whose_blockers_are_all_done_is_stale() {
    let mut r = row("sp-b", "READY", 1.0);
    r.blocked_by = vec!["sp-x".into(), "sp-y".into()];
    let mut s = snap(vec![r], vec![]);
    s.terminal = vec![
        ("sp-x".into(), "LANDED".into()),
        ("sp-y".into(), "DROPPED".into()),
    ];
    assert!(only(&s).ends_with("STALE EDGE blocked_by ['sp-x', 'sp-y'] all terminal"));
}

#[test_id(tdtqxmc)]
#[test]
fn a_row_with_a_live_blocker_is_explained() {
    let mut r = row("sp-b", "SUBMITTED", 600.0);
    assert!(
        !lines(&snap(vec![r.clone()], vec![])).is_empty(),
        "unblocked, it waits"
    );
    r.blocked_by = vec!["sp-x".into()];
    assert!(lines(&snap(vec![r], vec![])).is_empty());
}

#[test_id(t0l0szh)]
#[test]
fn a_submitted_row_waits_over_the_limit_for_a_round_unless_its_repo_has_a_pr() {
    let r = row("sp-s", "SUBMITTED", 31.0);
    let content = vec![bead("sp-s", &["repo:other"])];
    let mut s = snap(vec![r.clone()], content.clone());
    assert!(only(&s).ends_with("WAITING over 30m for a round"));
    s.pr_repos = ["other".to_string()].into();
    assert!(lines(&s).is_empty());
    assert!(lines(&snap(vec![row("sp-s", "SUBMITTED", 30.0)], content)).is_empty());
}

#[test_id(tdyz5p5)]
#[test]
fn a_certified_bead_outside_the_home_repo_is_flagged_unless_a_batch_is_open_there() {
    let content = vec![bead("sp-c", &["repo:other"]), bead("sp-d", &["repo:other"])];
    let alone = snap(vec![row("sp-c", "CERTIFIED", 31.0)], content[..1].to_vec());
    assert!(only(&alone).ends_with("CERTIFIED outside repo:home, no batch opened"));
    let batched = snap(
        vec![
            row("sp-c", "CERTIFIED", 31.0),
            row("sp-d", "IN_DELIVERY", 5.0),
        ],
        content,
    );
    assert!(lines(&batched).is_empty(), "{:?}", lines(&batched));
}

#[test_id(t3swe3r)]
#[test]
fn a_stalled_integration_names_its_members() {
    let mut s = snap(vec![row("sp-i", "SUBMITTED", 31.0)], vec![]);
    s.carried = vec![("sp-i".into(), vec!["sp-m".into(), "sp-n".into()])];
    assert!(only(&s).ends_with("INTEGRATION STALLED over 30m in SUBMITTED; members sp-m sp-n"));
}

#[test_id(txy8nn6)]
#[test]
fn a_member_of_a_live_integration_is_not_waiting() {
    let mut s = snap(
        vec![
            row("sp-i", "SUBMITTED", 1.0),
            row("sp-m", "SUBMITTED", 90.0),
        ],
        vec![],
    );
    assert!(!lines(&s).is_empty(), "outside an integration, it waits");
    s.carried = vec![("sp-i".into(), vec!["sp-m".into()])];
    assert!(lines(&s).is_empty());
}

#[test_id(thndc7o)]
#[test]
fn a_working_row_past_its_lease_names_its_holder_cut_to_28_chars() {
    let mut r = row("sp-w", "WORKING", 5.0);
    r.lease_until = NOW - 1.0;
    r.holder = Some("h".repeat(40));
    assert!(only(&snap(vec![r.clone()], vec![]))
        .ends_with(&format!("LEASE EXPIRED holder {}", "h".repeat(28))));
    r.lease_until = 0.0;
    assert!(lines(&snap(vec![r], vec![])).is_empty());
}

#[test_id(td034ca)]
#[test]
fn a_ready_row_the_claim_view_cannot_judge_is_unjudged_until_the_repair_wrote_its_claim() {
    let mut r = row("sp-r", "READY", 1.0);
    r.claim = Some("cannot-tell".into());
    r.claim_why = Some("no inputs".into());
    let s = snap(vec![r], vec![]);
    assert_eq!(
        only(&s),
        "SUSPECT sp-r READY CLAIM UNJUDGED (claim view cannot tell: no inputs)"
    );
    let repaired = Repaired {
        claimed: vec!["sp-r".into()],
        ..Default::default()
    };
    assert!(held(&judged(&s, None, &repaired)).is_empty());
}

#[test_id(t7g1qml)]
#[test]
fn rework_with_no_claim_verdict_is_unclaimed_after_the_limit() {
    let s = snap(vec![row("sp-w", "REWORK", 31.0)], vec![]);
    assert!(only(&s).contains("UNCLAIMED REWORK over 30m"));
    assert!(only(&s).contains("claimability unknown"));
    assert!(lines(&snap(vec![row("sp-w", "REWORK", 29.0)], vec![])).is_empty());
}

#[test_id(tzfhtit)]
#[test]
fn rework_stopped_on_the_claims_lane_is_explained() {
    let mut s = snap(
        vec![row("sp-w", "REWORK", 99.0)],
        vec![bead("sp-w", &["repo:home"])],
    );
    assert!(!lines(&s).is_empty(), "unstopped, it is a suspect");
    s.stops = vec![Stop {
        repo: "home".into(),
        lanes: vec!["claims".into()],
        owner: "o".into(),
        until: String::new(),
        since: NOW,
    }];
    assert!(lines(&s).is_empty());
}

#[test_id(tqudlx9)]
#[test]
fn claimable_rework_with_no_fresh_room_judgement_says_the_slot_is_unknown() {
    let mut r = row("sp-w", "REWORK", 31.0);
    r.claim = Some("claimable".into());
    assert!(only(&snap(vec![r], vec![])).contains("slot unknown: the scheduler has not judged"));
}

#[test_id(t63ck73)]
#[test]
fn claimable_rework_with_an_open_slot_since_before_its_wait_is_unclaimed() {
    let mut r = row("sp-w", "REWORK", 40.0);
    r.claim = Some("claimable".into());
    let s = snap(vec![r], vec![]);
    let open_since = |mins: f64| Some(((NOW - mins * 60.0) * 1000.0) as u64);
    let found = lines_with(&s, Some(room(open_since(35.0))));
    assert_eq!(found, ["SUSPECT sp-w REWORK UNCLAIMED REWORK over 30m ()"]);
    assert!(lines_with(&s, Some(room(open_since(5.0)))).is_empty());
}

#[test_id(too8lpw)]
#[test]
fn a_claimable_p0_waiting_on_a_full_pool_names_the_limit_and_its_holders() {
    let mut r = row("sp-p", "READY", 45.0);
    r.claim = Some("claimable".into());
    let mut b = bead("sp-p", &[]);
    b.priority = 0;
    let mut w = row("sp-w", "WORKING", 5.0);
    w.lease_until = 0.0;
    let s = snap(vec![r, w], vec![b, bead("sp-w", &[])]);
    let d = judged(&s, Some(room(None)), &Repaired::default());
    let found = held(&d);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0]
        .contains("sp-p READY P0 WAITING over 45m for a builder slot: pool full (limit unknown"));
    assert!(found[0].ends_with("working: sp-w P2"), "{}", found[0]);
    assert_eq!(d.carry.published["sp-p"].level, "P0");
    assert_eq!(
        d.carry.seen.iter().collect::<Vec<_>>(),
        ["SUSPECT sp-p READY P0 WAITING for a builder slot: pool full"]
    );
}

#[test_id(tbg9ohq)]
#[test]
fn a_wait_for_a_slot_names_the_items_group_under_a_bias_and_keeps_its_key() {
    let (r, mut b) = p0_waiting(45.0);
    b.labels = vec!["b".into()];
    let mut s = pool_of((r, b), vec![holder("sp-h", 2, 5.0)]);
    let called = || Some(full_pool(&["sp-h"], 1));
    let today = lines_with(&s, called());
    s.bias = vec!["label:a".into(), "label:b".into()];
    let d = judged(&s, called(), &Repaired::default());
    let found = held(&d);
    assert_eq!(found[0], format!("{}; group label:b (2 of 2)", today[0]));
    s.content[0].labels.clear();
    let d = judged(&s, called(), &Repaired::default());
    assert_eq!(held(&d)[0], format!("{}; group rest", today[0]));
    assert_eq!(
        d.carry.seen.iter().collect::<Vec<_>>(),
        ["SUSPECT sp-p READY P0 WAITING for a builder slot: pool full"]
    );
}

#[test_id(tgjsl3p)]
#[test]
fn a_bias_that_cannot_be_read_leaves_the_wait_page_as_it_is_today() {
    let (r, b) = p0_waiting(45.0);
    let mut s = pool_of((r, b), vec![holder("sp-h", 2, 5.0)]);
    let called = || Some(full_pool(&["sp-h"], 1));
    let today = lines_with(&s, called());
    s.bias = vec!["label:a".into()];
    let mut facts = facts_of(&s, called());
    facts.reads.insert(BIAS.to_string(), "not json".to_string());
    let d = turn(
        answered(
            OBSERVE,
            &serde_json::to_string(&Repaired::default()).unwrap(),
            Outcome::Succeeded(files_of(&s)),
        ),
        &asked_for(&s),
        Ok(&facts),
        NOW_MS,
    );
    assert_eq!(held(&d), today);
}

#[test_id(tlz7dga)]
#[test]
fn an_epic_and_a_request_rule_read_the_content_beads_parent_dependency_and_drafting_metadata() {
    let printed = json!([
        {"id": "sp-p", "status": "open", "priority": 0, "title": "t", "labels": [],
         "dependencies": [{"depends_on_id": "sp-e", "type": "parent-child"}]},
        {"id": "sp-q", "status": "open", "priority": 0, "title": "t", "labels": [],
         "metadata": {drafts::DRAFTED_BY_KEY: "sp-r"}},
    ])
    .to_string();
    let beads = live_beads(&printed).unwrap();
    assert_eq!(beads[0].parent.as_deref(), Some("sp-e"));
    assert_eq!(beads[1].drafted_by.as_deref(), Some("sp-r"));
    let rules = ["request:sp-r".to_string(), "epic:sp-e".to_string()];
    assert_eq!(group_note(&rules, &[], &beads, "sp-p"), "; group epic:sp-e (2 of 2)");
    assert_eq!(group_note(&rules, &[], &beads, "sp-q"), "; group request:sp-r (1 of 2)");
    assert_eq!(group_note(&rules, &["incident-x".into()], &beads[..], "sp-p"), "; group epic:sp-e (2 of 2)");
    let mut fix = beads[0].clone();
    fix.labels = vec!["incident-x".into()];
    assert_eq!(group_note(&rules, &["incident-x".into()], &[fix], "sp-p"), "; repair");
    assert_eq!(group_note(&[], &[], &beads, "sp-p"), "");
}

#[test_id(tj0hg8h)]
#[test]
fn a_full_pool_names_the_limit_the_scheduler_judged_and_the_beads_holding_it() {
    let mut r = row("sp-p", "READY", 45.0);
    r.claim = Some("claimable".into());
    r.express = true;
    let s = snap(
        vec![r, row("sp-h", "WORKING", 5.0)],
        vec![bead("sp-p", &[]), bead("sp-h", &[])],
    );
    let mut called = room(None);
    called["task_limit"] = json!({"name": "pool", "limit": 2, "held": 2, "holders": ["sp-h"]});
    let found = lines_with(&s, Some(called));
    assert!(
        found[0].contains("P2 express WAITING") && found[0].contains("(pool 2 of 2 held, judged"),
        "{found:?}"
    );
    assert!(found[0].ends_with("working: sp-h P2"), "{found:?}");
}

fn full_pool(holders: &[&str], held: i64) -> Value {
    let mut called = room(None);
    called["task_limit"] = json!({"name": "pool", "limit": 5, "held": held, "holders": holders});
    called
}

fn p0_waiting(age: f64) -> (Row, Bead) {
    let mut r = row("sp-p", "READY", age);
    r.claim = Some("claimable".into());
    let mut b = bead("sp-p", &[]);
    b.priority = 0;
    (r, b)
}

fn holder(id: &str, priority: i64, took_min_ago: f64) -> (Row, Bead) {
    let mut b = bead(id, &[]);
    b.priority = priority;
    (row(id, "WORKING", took_min_ago), b)
}

fn pool_of(item: (Row, Bead), holders: Vec<(Row, Bead)>) -> Snapshot {
    let (mut rows, mut beads) = (vec![item.0], vec![item.1]);
    for (r, b) in holders {
        rows.push(r);
        beads.push(b);
    }
    snap(rows, beads)
}

#[test_id(t0k3ndp)]
#[test]
fn a_pool_wait_counts_from_when_the_item_turned_claimable_not_from_the_row_entering_ready() {
    let (mut r, b) = p0_waiting(300.0);
    r.claimable_at = ago(1.0);
    let called = full_pool(&["sp-h"], 1);
    let s = pool_of((r.clone(), b.clone()), vec![holder("sp-h", 2, 0.5)]);
    assert!(lines_with(&s, Some(called.clone())).is_empty());
    r.claimable_at = ago(45.0);
    let s = pool_of((r, b), vec![holder("sp-h", 2, 0.5)]);
    let found = lines_with(&s, Some(called));
    assert!(found[0].contains("WAITING over 45m for a builder slot"), "{found:?}");
}

#[test_id(t3rv7qa)]
#[test]
fn a_pool_wait_counts_from_the_last_hold_lifted() {
    let (mut r, b) = p0_waiting(300.0);
    r.unheld_at = ago(2.0);
    let s = pool_of((r.clone(), b.clone()), vec![holder("sp-h", 2, 1.0)]);
    assert_eq!(lines_with(&s, Some(full_pool(&["sp-h"], 1))), Vec::<String>::new());
    r.unheld_at = ago(40.0);
    let s = pool_of((r, b), vec![holder("sp-h", 2, 1.0)]);
    let found = lines_with(&s, Some(full_pool(&["sp-h"], 1)));
    assert!(found[0].contains("WAITING over 40m"), "{found:?}");
}

#[test_id(tq8d2mz)]
#[test]
fn a_full_pool_held_by_work_ranking_at_or_above_the_item_is_not_a_wait_to_report() {
    let hs: Vec<_> = (0..5).map(|i| holder(&format!("sp-h{i}"), 0, 5.0)).collect();
    let ids: Vec<String> = (0..5).map(|i| format!("sp-h{i}")).collect();
    let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
    let s = pool_of(p0_waiting(60.0), hs);
    assert!(lines_with(&s, Some(full_pool(&ids, 5))).is_empty());
}

#[test_id(tz5n1hc)]
#[test]
fn a_lower_ranked_holder_that_took_its_slot_after_the_item_was_claimable_is_reported() {
    let s = pool_of(
        p0_waiting(60.0),
        vec![holder("sp-h", 0, 5.0), holder("sp-l", 2, 5.0)],
    );
    let found = lines_with(&s, Some(full_pool(&["sp-h", "sp-l"], 2)));
    assert!(found[0].contains("(pool 2 of 5 held"), "{found:?}");
    assert!(found[0].ends_with("sp-h P0, sp-l P2"), "{found:?}");
}

#[test_id(ts9w4ue)]
#[test]
fn a_lower_ranked_holder_that_took_its_slot_before_the_item_was_claimable_is_not_reported() {
    let s = pool_of(p0_waiting(60.0), vec![holder("sp-l", 2, 120.0)]);
    assert!(lines_with(&s, Some(full_pool(&["sp-l"], 1))).is_empty());
}

#[test_id(tb6y0xr)]
#[test]
fn a_leaked_slot_with_fewer_named_holders_than_held_is_reported() {
    let hs: Vec<_> = (0..4).map(|i| holder(&format!("sp-h{i}"), 0, 5.0)).collect();
    let s = pool_of(p0_waiting(60.0), hs);
    let found = lines_with(&s, Some(full_pool(&["sp-h0", "sp-h1", "sp-h2", "sp-h3"], 5)));
    assert_eq!(found.len(), 1, "{found:?}");
}

#[test_id(tc2m8gj)]
#[test]
fn a_holder_whose_row_the_sweep_cannot_read_is_reported() {
    let s = pool_of(p0_waiting(60.0), vec![]);
    assert_eq!(lines_with(&s, Some(full_pool(&["sp-gone"], 1))).len(), 1);
}

#[test_id(tf7h3sv)]
#[test]
fn a_claimable_rework_with_an_open_slot_is_still_unclaimed() {
    let mut r = row("sp-w", "REWORK", 300.0);
    r.claim = Some("claimable".into());
    let s = snap(vec![r], vec![bead("sp-w", &[])]);
    let found = lines_with(&s, Some(room(Some(NOW_MS - 3_000_000))));
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("UNCLAIMED REWORK"), "{found:?}");
}

#[test_id(tg1p6ke)]
#[test]
fn a_rework_pool_wait_counts_from_the_last_hold_lifted_not_from_rework_entry() {
    let mut r = row("sp-p", "REWORK", 300.0);
    r.claim = Some("claimable".into());
    r.unheld_at = ago(2.0);
    let s = pool_of((r.clone(), bead("sp-p", &[])), vec![holder("sp-h", 2, 1.0)]);
    assert_eq!(lines_with(&s, Some(full_pool(&["sp-h"], 1))), Vec::<String>::new());
    r.unheld_at = ago(40.0);
    let s = pool_of((r, bead("sp-p", &[])), vec![holder("sp-h", 2, 1.0)]);
    let found = lines_with(&s, Some(full_pool(&["sp-h"], 1)));
    assert!(found[0].contains("REWORK P2 WAITING over 40m"), "{found:?}");
}

#[test_id(tk8r2ye)]
#[test]
fn a_listed_row_carries_when_it_turned_claimable_and_when_its_hold_was_lifted() {
    let listed = r#"[{"bead_id":"sp-a","state":"READY","since":100,"unheld_at":250,"claimable_since":"1970-01-01T00:05:00Z"},{"bead_id":"sp-b","state":"READY","unheld_at":null,"claimable_since":null}]"#;
    let rows = store_part("ask", listed, &[]).unwrap();
    assert_eq!((rows[0].unheld_at, rows[0].claimable_at), (Some(250.0), Some(300.0)));
    assert_eq!((rows[1].unheld_at, rows[1].claimable_at), (None, None));
}

#[test_id(tm3d9wz)]
#[test]
fn a_ready_p0_with_an_open_slot_is_not_reported_as_a_pool_wait() {
    let s = pool_of(p0_waiting(60.0), vec![holder("sp-h", 2, 5.0)]);
    let found = lines_with(&s, Some(room(Some(NOW_MS - 3_000_000))));
    assert!(found.is_empty(), "{found:?}");
}

#[test_id(tn6q1vb)]
#[test]
fn a_rework_item_is_reported_when_a_holder_that_took_its_slot_later_is_not_known_to_be_rework() {
    let mut r = row("sp-p", "REWORK", 60.0);
    r.claim = Some("claimable".into());
    let mut b = bead("sp-p", &[]);
    b.priority = 0;
    let s = pool_of((r, b), vec![holder("sp-h", 0, 5.0)]);
    assert_eq!(lines_with(&s, Some(full_pool(&["sp-h"], 1))).len(), 1);
}

#[test_id(tlpuukv)]
#[test]
fn a_ready_p2_is_not_a_pool_wait() {
    let mut r = row("sp-p", "READY", 45.0);
    r.claim = Some("claimable".into());
    let mut p0 = bead("sp-p", &[]);
    p0.priority = 0;
    let urgent = snap(vec![r.clone()], vec![p0]);
    assert!(!lines_with(&urgent, Some(room(None))).is_empty(), "a P0 is");
    let s = snap(vec![r], vec![bead("sp-p", &[])]);
    assert!(lines_with(&s, Some(room(None))).is_empty());
}

#[test_id(tjmvrbe)]
#[test]
fn a_stop_or_reservation_past_its_review_age_is_overdue_with_its_release_condition() {
    let mut s = snap(vec![], vec![]);
    s.stops = vec![Stop {
        repo: "r".into(),
        lanes: vec!["claims".into(), "rounds".into()],
        owner: "me".into(),
        until: String::new(),
        since: NOW - 3600.0,
    }];
    s.reserved = vec![Reservation {
        bead: "sp-z".into(),
        owner: "you".into(),
        reason: String::new(),
        until: "ship".into(),
        since: NOW - 3599.0,
    }];
    assert_eq!(
        lines(&s),
        vec!["SUSPECT - SCOPED stop r claims,rounds OVERDUE: owner me, release condition: the bead lands"]
    );
    s.reserved[0].since = NOW - 3600.0;
    let both = lines(&s);
    assert_eq!(both.len(), 2);
    assert!(both[1].contains("reservation sp-z OVERDUE: owner you, release condition: ship"));
}

#[test_id(t31xffz)]
#[test]
fn the_next_wake_is_the_earliest_threshold_crossing_after_now_and_a_quiet_world_arms_none() {
    let s = snap(vec![row("sp-s", "SUBMITTED", 19.5)], vec![]);
    let since = NOW - 19.5 * 60.0;
    let batch = ((since + 20.0 * 60.0) * 1000.0) as u64 + 1;
    let d = judged(&s, None, &Repaired::default());
    assert_eq!(d.next_wake_ms, Some(batch));
    let quiet = judged(&snap(vec![], vec![]), None, &Repaired::default());
    assert_eq!(quiet.next_wake_ms, None);
}

#[test_id(tzw2oey)]
#[test]
fn a_working_lease_and_an_unreviewed_manual_hold_each_set_a_wake() {
    let mut w = row("sp-w", "WORKING", 0.0);
    w.since = None;
    w.lease_until = NOW + 20.0;
    let d = judged(&snap(vec![w], vec![]), None, &Repaired::default());
    assert_eq!(d.next_wake_ms, Some(((NOW + 20.0) * 1000.0) as u64 + 1));
    let mut h = row("sp-h", "READY", 0.0);
    h.since = None;
    h.holds = vec!["manual".into()];
    h.held_at = Some(NOW - 61.0 * 60.0 + 30.0);
    let d = judged(&snap(vec![h], vec![]), None, &Repaired::default());
    assert_eq!(d.next_wake_ms, Some(((NOW + 30.0) * 1000.0) as u64 + 1));
}

#[test_id(tkkgtsn)]
#[test]
fn a_manual_hold_past_its_review_date_is_overdue_and_one_before_it_is_parked() {
    let mut r = row("sp-h", "READY", 1.0);
    r.holds = vec!["manual".into()];
    r.reason = "review-by:1970-01-01T00:10:00Z look again".into();
    let line = only(&snap(vec![r.clone()], vec![]));
    assert!(
        line.contains("HOLD REVIEW OVERDUE since 1970-01-01T00:10:00Z (look again)"),
        "{line}"
    );
    r.reason = "review-by:2999-01-01 later".into();
    assert!(lines(&snap(vec![r], vec![])).is_empty());
}

#[test_id(tmbnpfd)]
#[test]
fn a_rowless_bead_and_an_unwritten_claim_are_sent_for_repair_ids_first() {
    let mut c = row("sp-c", "READY", 1.0);
    c.claim_unset = true;
    let mut w = row("sp-w", "WORKING", 1.0);
    w.claim_unset = true;
    let s = snap(
        vec![c, w],
        vec![
            bead("sp-n", &["repo:home"]),
            bead("sp-c", &[]),
            bead("sp-w", &[]),
        ],
    );
    let d = look(&s, None, "", &asked_for(&s));
    let asked = requests(&d, REPAIR);
    assert_eq!(asked.len(), 1, "{:?}", d.effects);
    assert_eq!(asked[0].input, r#"{"ids":["sp-n"],"claims":["sp-c"]}"#);
    assert_eq!(asked[0].key, format!("bead-sweep:repair:{NOW_MS}"));
    assert!(changes(&d).is_empty() && d.carry == asked_for(&s));
}

#[test_id(tt4ppy3)]
#[test]
fn a_world_with_nothing_to_repair_is_judged_in_the_turn_that_hears_the_observe() {
    let mut p = row("sp-p", "READY", 1.0);
    p.holds = vec!["poison".into()];
    let s = snap(vec![p], vec![]);
    let d = look(&s, None, "", &asked_for(&s));
    assert!(requests(&d, REPAIR).is_empty());
    assert!(changes(&d)[0].set["sp-p"].text.contains("POISONED"));
    assert_eq!(d.carry.seen.len(), 1);
}

#[test_id(twcuvea)]
#[test]
fn a_bead_whose_row_is_still_open_is_repaired_with_the_rowless() {
    let s = snap(
        vec![row("sp-o", "OPEN", 1.0), row("sp-k", "READY", 1.0)],
        vec![
            bead("sp-n", &["repo:home"]),
            bead("sp-o", &[]),
            bead("sp-k", &[]),
        ],
    );
    let asked = requests(&look(&s, None, "", &asked_for(&s)), REPAIR);
    assert_eq!(asked[0].input, r#"{"ids":["sp-n","sp-o"],"claims":[]}"#);
}

#[test_id(tgnno9z)]
#[test]
fn one_repair_is_asked_for_at_most_a_batch_of_beads() {
    let content: Vec<Bead> = (0..REPAIR_BATCH + 50)
        .map(|n| bead(&format!("sp-{n:04}"), &[]))
        .collect();
    let s = snap(vec![], content);
    let asked = requests(&look(&s, None, "", &asked_for(&s)), REPAIR);
    let repair: Repair = serde_json::from_str(&asked[0].input).unwrap();
    assert_eq!(repair.ids.len(), REPAIR_BATCH);
}

#[test_id(taip7st)]
#[test]
fn a_repair_answered_asks_the_observe_again_with_what_it_repaired() {
    let repaired = Repaired {
        ids: vec!["sp-n".into()],
        ..Default::default()
    };
    let body = serde_json::to_string(&repaired).unwrap();
    let facts = Facts::default();
    let d = turn(
        answered(REPAIR, "{}", Outcome::Succeeded(body.clone())),
        &Carry::default(),
        Ok(&facts),
        NOW_MS,
    );
    let again = requests(&d, OBSERVE);
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].input, body);
    let failed = turn(
        answered(REPAIR, "{}", Outcome::Failed("store down".into())),
        &Carry::default(),
        Ok(&facts),
        NOW_MS,
    );
    assert!(failed.effects.is_empty() && failed.next_wake_ms.is_none());
}

#[test_id(tny2egw)]
#[test]
fn a_repair_is_reported_once_per_bead_with_its_mirrored_edges_and_its_rowless_finding_left_out() {
    let mut b = bead("sp-n", &["repo:home"]);
    b.priority = 1;
    let s = snap(vec![row("sp-c", "READY", 1.0)], vec![b]);
    let repaired = Repaired {
        ids: vec!["sp-n".into(), "sp-gone".into()],
        edges: [("sp-n".to_string(), vec!["sp-x".to_string()])].into(),
        claimed: vec!["sp-c".into()],
    };
    let d = judged(&s, None, &repaired);
    let said: Vec<String> = changes(&d)
        .iter()
        .filter_map(|c| c.event.as_ref().map(|e| e.text.clone()))
        .collect();
    assert_eq!(
        said,
        [
            "REPAIRED sp-c READY bead had no claim inputs; wrote them",
            "REPAIRED sp-n open bead had no lifecycle row; created it (priority 1, repo home); mirrored blocks edges sp-x",
        ]
    );
    assert!(held(&d).is_empty(), "{:?}", held(&d));
    let unrepaired = judged(&s, None, &Repaired::default());
    assert_eq!(unrepaired.carry.seen.len(), 1);
}

#[test_id(tedmkhk)]
#[test]
fn a_finding_is_held_under_the_item_it_names_and_a_stop_under_all() {
    let mut p = row("sp-a", "READY", 1.0);
    p.holds = vec!["poison".into()];
    let mut s = snap(vec![p], vec![]);
    s.stops = vec![Stop {
        repo: "r".into(),
        lanes: vec!["claims".into()],
        owner: "me".into(),
        until: String::new(),
        since: NOW - 7200.0,
    }];
    let d = judged(&s, None, &Repaired::default());
    assert_eq!(
        d.carry.published.keys().collect::<Vec<_>>(),
        ["all", "sp-a"]
    );
    assert_eq!(d.carry.published["sp-a"].level, "P2");
}

#[test_id(tddbusg)]
#[test]
fn a_finding_keeps_its_first_text_while_its_keys_are_unchanged_and_is_cleared_when_gone() {
    let mut h = row("sp-h", "READY", 1.0);
    h.holds = vec!["manual".into()];
    h.held_at = ago(125.0);
    let s = snap(vec![h.clone()], vec![]);
    let first = judged(&s, None, &Repaired::default());
    assert_eq!(changes(&first).len(), 1);
    h.held_at = ago(185.0);
    let later = snap(vec![h], vec![]);
    let again = look(&later, None, "{\"ids\":[]}", &first.carry);
    assert!(
        changes(&again).is_empty(),
        "an age moving republishes nothing"
    );
    assert!(again.carry.published["sp-h"].text.contains("2h05m"));
    let gone = look(&snap(vec![], vec![]), None, "{\"ids\":[]}", &first.carry);
    assert_eq!(changes(&gone)[0].clear, ["sp-h"]);
}

#[test_id(t6z11bm)]
#[test]
fn a_wake_asks_the_observe_with_what_the_row_holds_and_wakes_a_sweep_later() {
    let mut carry = Carry {
        asking: "sp-n".into(),
        ..Carry::default()
    };
    carry.published.insert(
        "sp-a".into(),
        decider::Condition {
            level: "P2".into(),
            text: "SUSPECT sp-a".into(),
            since: 1,
            at: 2,
        },
    );
    for facts in [Ok(&Facts::default()), Err("store down")] {
        let d = turn(Event::Woke, &carry, facts, NOW_MS);
        let observe = requests(&d, OBSERVE);
        assert_eq!(d.effects.len(), 1);
        assert_eq!(
            observe[0].input,
            conditions::carried(NAME, &carry.published)
        );
        assert_eq!(d.carry, carry, "the ids asked last stay carried");
        assert_eq!(d.next_wake_ms, None);
    }
}

#[test_id(tuxy5y5)]
#[test]
fn an_answer_naming_a_bead_the_ids_read_did_not_cover_asks_again_before_judging() {
    let s = snap(
        vec![{
            let mut r = row("sp-r", "READY", 1.0);
            r.blocked_by = vec!["sp-x".into()];
            r
        }],
        vec![bead("sp-n", &[]), bead("sp-r", &[])],
    );
    let d = look(&s, None, "held", &Carry::default());
    assert_eq!(d.carry.asking, "sp-n,sp-x");
    assert!(d.effects.contains(&Effect::CarryUnjournaled));
    let again = requests(&d, OBSERVE);
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].input, "held");
    assert!(requests(&d, REPAIR).is_empty() && changes(&d).is_empty());
}

#[test_id(ton3z05)]
#[test]
fn a_malformed_or_failed_observe_answer_decides_nothing() {
    let s = snap(vec![row("sp-s", "SUBMITTED", 19.5)], vec![]);
    let facts = facts_of(&s, None);
    let whole = turn(
        answered(OBSERVE, "", Outcome::Succeeded(files_of(&s))),
        &Carry::default(),
        Ok(&facts),
        NOW_MS,
    );
    assert!(whole.next_wake_ms.is_some(), "a well-formed answer is judged");
    for outcome in [
        Outcome::Succeeded("{".into()),
        Outcome::Failed("x".into()),
        Outcome::TimedOut {
            lost_at_restart: false,
        },
    ] {
        let d = turn(
            answered(OBSERVE, "", outcome),
            &Carry::default(),
            Ok(&facts),
            NOW_MS,
        );
        assert!(d.effects.is_empty() && d.carry == Carry::default());
    }
}

#[test_id(t1m0v4l)]
#[test]
fn a_publish_lost_at_a_restart_is_said_again() {
    let mut p = row("sp-a", "READY", 1.0);
    p.holds = vec!["poison".into()];
    let d = judged(&snap(vec![p], vec![]), None, &Repaired::default());
    let change = changes(&d).pop().unwrap();
    let facts = Facts::default();
    let again = turn(
        answered(
            decider::PUBLISH,
            &serde_json::to_string(&change).unwrap(),
            Outcome::TimedOut {
                lost_at_restart: true,
            },
        ),
        &d.carry,
        Ok(&facts),
        NOW_MS,
    );
    assert_eq!(changes(&again), [change]);
}

#[test_id(t64joww)]
#[test]
fn the_turn_after_a_repair_reports_it_from_the_declared_content_read() {
    let mut b = bead("sp-new", &["repo:spira"]);
    b.priority = 1;
    let s = snap(vec![], vec![b]);
    let repaired = Repaired {
        ids: vec!["sp-new".into()],
        ..Repaired::default()
    };
    let said: Vec<String> = changes(&judged(&s, None, &repaired))
        .iter()
        .flat_map(|c| c.event.iter().map(|e| e.text.clone()))
        .collect();
    assert!(
        said.iter()
            .any(|l| l.contains("REPAIRED sp-new") && l.contains("priority 1, repo spira")),
        "{said:?}"
    );
}

#[test_id(tc11nog)]
#[test]
fn a_content_read_that_cannot_be_parsed_decides_nothing() {
    let s = snap(vec![row("sp-a", "READY", 1.0)], vec![bead("sp-a", &[])]);
    for printed in ["{", "{}", ""] {
        let mut facts = facts_of(&s, None);
        facts.reads.insert(CONTENT.into(), printed.into());
        let d = turn(
            answered(OBSERVE, "", Outcome::Succeeded(files_of(&s))),
            &Carry::default(),
            Ok(&facts),
            NOW_MS,
        );
        assert!(d.effects.is_empty() && d.carry == Carry::default(), "{printed:?}");
    }
    let mut facts = facts_of(&s, None);
    facts.reads.remove(CONTENT);
    let d = turn(
        answered(OBSERVE, "", Outcome::Succeeded(files_of(&s))),
        &Carry::default(),
        Ok(&facts),
        NOW_MS,
    );
    assert!(d.effects.is_empty() && d.carry == Carry::default());
}

#[test_id(tykcbhe)]
#[test]
fn the_declared_content_read_is_every_live_status_with_no_limit() {
    let asked = Decide::default().asks;
    let Some(Ask::Read { argv, .. }) = asked
        .iter()
        .find(|a| matches!(a, Ask::Read { fact, .. } if fact == CONTENT))
    else {
        panic!("no content read declared");
    };
    let words: Vec<String> = argv
        .iter()
        .map(|a| match a {
            Arg::Text(t) => t.clone(),
            Arg::Carried { .. } | Arg::Ids(_) => panic!("carried"),
        })
        .collect();
    assert_eq!(
        words,
        ["content", "list", "--status", "open,in_progress,blocked,deferred", "--lineage", "--json", "--limit", "0"]
    );
}

/// A WORKING row held on an ask placed an hour ago.
fn ask_held() -> Snapshot {
    let mut r = row("sp-a", "WORKING", 1.0);
    r.holds = vec!["ask".into()];
    r.reason = "which way?".into();
    r.ask_since = Some(NOW as u64 - 3600);
    snap(vec![r], vec![])
}

/// [`lines`] with the open asks and the Concierge's mail the sweep read.
fn lines_asked(s: &Snapshot, asks: Result<&str, ()>, concierge: Looked) -> Vec<String> {
    let mut facts = facts_of(s, None);
    match asks {
        Ok(a) => facts.reads.insert(ASKS.to_string(), a.to_string()),
        Err(()) => facts.reads.remove(ASKS),
    };
    let files = Files {
        concierge,
        ..serde_json::from_str(&files_of(s)).unwrap()
    };
    let repaired = serde_json::to_string(&Repaired::default()).unwrap();
    let body = serde_json::to_string(&files).unwrap();
    held(&turn(
        answered(OBSERVE, &repaired, Outcome::Succeeded(body)),
        &asked_for(s),
        Ok(&facts),
        NOW_MS,
    ))
}

fn mail_of(questions: Vec<Question>) -> Looked {
    Looked {
        questions,
        unreadable: None,
        at: Some(NOW as u64),
    }
}

fn asked_at(at: u64) -> Question {
    Question {
        bead: "sp-a".into(),
        at,
        answered_at: None,
    }
}

const UNANSWERED: &str = "SUSPECT sp-a WORKING ASK HOLD unanswered (which way?)";

#[test_id(tvuya7o)]
#[test]
fn an_ask_hold_whose_question_was_delivered_to_either_mailbox_is_no_suspect() {
    let at = NOW as u64 - 3600;
    let concierge = mail_of(vec![asked_at(at)]);
    assert_eq!(lines_asked(&ask_held(), Ok("[]"), concierge), Vec::<String>::new());
    let operator = json!([{"ask_id": "a1", "work_bead": "sp-a", "opened_at": at.to_string()}]).to_string();
    assert_eq!(lines_asked(&ask_held(), Ok(&operator), mail_of(vec![])), Vec::<String>::new());
}

#[test_id(tlua1s7)]
#[test]
fn an_older_question_on_the_item_does_not_make_a_later_ask_look_delivered() {
    let old = NOW as u64 - 3 * 86_400;
    let older = Question {
        answered_at: Some(old + 60),
        ..asked_at(old)
    };
    assert_eq!(lines_asked(&ask_held(), Ok("[]"), mail_of(vec![older])), [UNANSWERED]);
}

#[test_id(tui44b4)]
#[test]
fn delivery_that_cannot_be_read_is_said_once_and_no_hold_is_called_unanswered() {
    let unreadable = Looked {
        unreadable: Some("no mail root".into()),
        ..mail_of(vec![])
    };
    assert_eq!(
        lines_asked(&ask_held(), Ok("[]"), unreadable),
        ["SUSPECT - ASK HOLDS cannot tell whether their questions were delivered: concierge questions: no mail root"]
    );
    let got = lines_asked(&ask_held(), Err(()), mail_of(vec![]));
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(got[0].starts_with("SUSPECT - ASK HOLDS cannot tell"), "{got:?}");
}

#[test_id(tm1rofa)]
#[test]
fn an_ask_line_already_said_stands_while_delivery_cannot_be_read() {
    let s = ask_held();
    let mut carry = Carry::default();
    let readable = Known::new(Ok(BTreeMap::new()), &mail_of(vec![]), Some(NOW as u64));
    let unreadable = Known::new(Err("gone".into()), &mail_of(vec![]), Some(NOW as u64));
    let mut seen = vec![];
    for asks in [readable, unreadable] {
        let snap = Snapshot { asks, ..s.clone() };
        carry = pass(&sweep(), &carry, &snap, None, &Repaired::default(), NOW).0;
        seen.push(carry.seen.contains(UNANSWERED));
    }
    assert_eq!(seen, [true, true], "{:?}", carry.seen);
}

/// The turn that hears the observe answer and cannot read its facts.
fn lost(carry: &Carry) -> Decision<Carry> {
    turn(
        answered(OBSERVE, "", Outcome::Succeeded(files_of(&Snapshot::default()))),
        carry,
        Err("content list finished past its deadline"),
        NOW_MS,
    )
}

#[test_id(tppherc)]
#[test]
fn an_answered_observe_with_no_facts_arms_a_retry_a_minute_on_and_does_nothing_else() {
    let d = lost(&Carry::default());
    assert!(d.effects.is_empty(), "{:?}", d.effects);
    assert_eq!(d.next_wake_ms, Some(NOW_MS + 60_000));
    assert!(d.carry.seen.is_empty() && d.carry.published.is_empty());
}

#[test_id(t0mnwrr)]
#[test]
fn a_run_of_lost_passes_outlives_an_unfinished_turn_and_ends_at_a_judged_pass() {
    let first = lost(&Carry::default());
    let woke = turn(Event::Woke, &first.carry, Ok(&Facts::default()), NOW_MS);
    let unread = snap(vec![], vec![bead("sp-n", &[])]);
    let asked_again = look(&unread, None, "", &woke.carry);
    assert!(!requests(&asked_again, OBSERVE).is_empty());
    let second = lost(&asked_again.carry);
    assert_eq!(second.next_wake_ms, Some(NOW_MS + 120_000));
    let pass = look(&snap(vec![], vec![]), None, "{\"ids\":[]}", &second.carry);
    assert_eq!(lost(&pass.carry).next_wake_ms, Some(NOW_MS + 60_000));
}

#[test_id(t6uv5vf)]
#[test]
fn an_item_waiting_on_an_unbuildable_stack_is_listed_with_what_ends_the_wait() {
    let mut pre = row("sp-pre", "CERTIFIED", 1.0);
    pre.tip = Some("t1".into());
    let mut item = row("sp-a", "READY", 1.0);
    item.blocked_by = vec!["sp-pre".into()];
    let mut s = snap(vec![pre, item], vec![]);
    assert_eq!(lines(&s), Vec::<String>::new());
    s.waits = vec![spira_config::stack_conflict::Wait {
        parties: [("sp-pre".to_string(), "t1".to_string())].into(),
        repo: "r".into(),
        cause: spira_config::stack_conflict::Cause::Missing,
    }];
    assert_eq!(
        only(&s),
        format!("SUSPECT sp-a READY {}", s.waits[0].describe())
    );
    s.rows[0].tip = Some("t2".into());
    assert_eq!(lines(&s), Vec::<String>::new());
}
