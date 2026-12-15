use super::*;

const HORIZON: u64 = 90_000;

fn bead_in(id: &str, repo: &str, state: &str, since: u64) -> Bead {
    Bead {
        id: id.into(),
        repo: repo.into(),
        state: state.into(),
        since,
        ..Default::default()
    }
}

fn readable(beads: Vec<Bead>) -> Snapshot {
    Snapshot {
        readable: true,
        horizon: HORIZON,
        beads,
        ..Default::default()
    }
}

fn working_pair(since: u64) -> Snapshot {
    readable(vec![
        bead_in("w1", "a", "WORKING", since),
        bead_in("w2", "a", "WORKING", since),
    ])
}

fn submitted(since: u64) -> Snapshot {
    readable(vec![bead_in("s1", "a", "SUBMITTED", since)])
}

fn beating(at: u64) -> Owner {
    Owner {
        beat: Some(at),
        failed: None,
    }
}

fn pass(snap: &Snapshot, carry: &Carry, at_s: u64) -> Decision<Carry> {
    call(observed(snap), &facts(), carry, at_s * 1000)
}

fn pass_on(facts: &Facts, snap: &Snapshot, carry: &Carry, at_s: u64) -> Decision<Carry> {
    call(observed(snap), facts, carry, at_s * 1000)
}

fn first(snap: &Snapshot) -> Decision<Carry> {
    pass(snap, &Carry::default(), NOW)
}

fn page(d: &Decision<Carry>) -> String {
    published(d).concat()
}

fn stalled(d: &Decision<Carry>) -> Vec<&str> {
    d.carry.stalled.iter().map(String::as_str).collect()
}

fn standing<'a>(d: &'a Decision<Carry>, id: &str) -> Option<&'a conditions::Standing> {
    d.carry.conditions.iter().find(|c| c.id == id)
}

fn condition_ids(d: &Decision<Carry>) -> Vec<&str> {
    d.carry.conditions.iter().map(|c| c.id.as_str()).collect()
}

fn blocked_by(rows: &[(&str, &str)]) -> Facts {
    let mut f = facts();
    let rows: Vec<serde_json::Value> = rows
        .iter()
        .map(|(b, p)| serde_json::json!({"bead_id": b, "blocked_by": [p]}))
        .collect();
    f.reads
        .insert(BLOCKED.into(), serde_json::to_string(&rows).unwrap());
    f
}

fn landing_carry(carry: serde_json::Value) -> Facts {
    let mut f = facts();
    f.carries.insert(LANDING.into(), carry.to_string());
    f
}

fn pr_bead(id: &str, since: u64) -> Bead {
    Bead {
        pr: Some(PrWait::default()),
        ..bead_in(id, "a", "SUBMITTED", since)
    }
}

fn wake(d: &Decision<Carry>) -> Option<u64> {
    d.next_wake_ms.map(|ms| ms / 1000)
}

fn table_line_of(d: &Decision<Carry>) -> String {
    logged(d)
}

// ---- the table and its rendering ----

#[test_id(tzs9q36)]
#[test]
fn the_table_line_ranks_ages_by_nearest_rank_and_an_empty_row_is_zero() {
    let ready: Vec<Bead> = (1..=10)
        .map(|n| bead_in(&format!("r{n}"), "a", "READY", NOW - n * 10))
        .collect();
    let line = table_line_of(&first(&readable(ready)));
    assert!(line.contains("READY 10 oldest 1m p50 50s p90 1m"), "{line}");
    assert!(line.contains("WORKING 0 |"), "{line}");
}

#[test_id(t0ywagx)]
#[test]
fn the_table_line_writes_each_age_in_the_unit_its_size_calls_for() {
    let at = NOW + 100_000;
    let aged = |id: &str, state: &str, age: u64| bead_in(id, "a", state, at - age);
    let snap = readable(vec![
        aged("a", "READY", 59),
        aged("b", "WORKING", 60),
        aged("c", "REWORK", 3_599),
        aged("d", "CERTIFIED", 3_600 + 5 * 60),
        aged("e", "IN_DELIVERY", 86_400 + 4 * 3_600),
    ]);
    let snap = Snapshot { horizon: 0, ..snap };
    let line = table_line_of(&pass(&snap, &Carry::default(), at));
    for part in [
        "READY 1 oldest 59s",
        "WORKING 1 oldest 1m",
        "REWORK 1 oldest 59m",
        "CERTIFIED 1 oldest 1h05m",
        "IN_DELIVERY 1 oldest 1d04h",
    ] {
        assert!(line.contains(part), "{part} in {line}");
    }
}

#[test_id(tush89k)]
#[test]
fn a_held_or_landed_submission_is_in_no_waiting_row_and_an_undated_ask_is_in_no_ask_row() {
    let mut held = bead_in("h", "a", "SUBMITTED", NOW - 50);
    held.held = true;
    let mut landed = bead_in("l", "a", "CERTIFIED", NOW - 50);
    landed.landed = true;
    let mut asked = bead_in("k", "a", "READY", NOW - 50);
    asked.ask_held = true;
    asked.ask_since = Some(NOW - 30);
    let mut undated = bead_in("u", "a", "READY", NOW - 50);
    undated.ask_held = true;
    undated.cannot_tell = Some("no clock".into());
    let d = first(&readable(vec![
        bead_in("ok", "a", "SUBMITTED", NOW - 50),
        held,
        landed,
        asked,
        undated,
    ]));
    let line = table_line_of(&d);
    assert!(line.contains("SUBMITTED 1 oldest 50s"), "{line}");
    assert!(line.contains("CERTIFIED 0"), "{line}");
    assert!(line.contains("ASK 1 oldest 30s"), "{line}");
    assert!(line.contains("READY 2 "), "{line}");
    assert_eq!(standing(&d, "ask/u").unwrap().line, "P0 BLIND: no clock");
    assert!(standing(&d, "ask/k").is_none());
}

#[test_id(thzkf2j)]
#[test]
fn the_evidence_of_a_repos_stall_counts_that_repo_only() {
    let snap = readable(vec![
        bead_in("d1", "a", "IN_DELIVERY", NOW - 1100),
        bead_in("d2", "b", "IN_DELIVERY", NOW - 1500),
        bead_in("d3", "b", "IN_DELIVERY", NOW - 1200),
    ]);
    let d = first(&snap);
    assert_eq!(
        stalled(&d),
        vec!["IN_DELIVERY→LANDED a", "IN_DELIVERY→LANDED b"]
    );
    let line = |repo: &str| {
        standing(&d, &format!("stall/IN_DELIVERY→LANDED {repo}"))
            .unwrap()
            .line
            .clone()
    };
    assert!(
        line("a").contains("IN_DELIVERY 1 oldest 18m"),
        "{}",
        line("a")
    );
    assert!(
        line("b").contains("IN_DELIVERY 2 oldest 25m"),
        "{}",
        line("b")
    );
}

// ---- the config's bounds ----

fn asks_observe_with(config: &Config) -> bool {
    let d = Decide::default().decide(&Input {
        event: &Event::Woke,
        now_ms: NOW_MS,
        facts: Ok(&facts()),
        delivered: &[],
        carried: &Carry::default(),
        config,
    });
    !requested(&d, OBSERVE).is_empty()
}

fn values(change: &[(&str, &str)]) -> Values {
    let mut set: Vec<(&str, &str)> = KEYS
        .iter()
        .map(|k| match *k {
            "SPIRA_TRANSITIONS_TASK_BOUND" => (*k, "60"),
            "SPIRA_TRANSITIONS_PERIOD" => (*k, "120"),
            "SPIRA_TRANSITIONS_HEARTBEAT_BOUND" => (*k, "120"),
            "SPIRA_HOME_REPO_SHIPS_RELEASE" => (*k, "true"),
            "SPIRA_TRANSITIONS_RELEASE_REPO"
            | "SPIRA_RELEASES"
            | "SPIRA_REPO_MAP"
            | "SPIRA_RUN" => (*k, "x"),
            _ => (*k, "900"),
        })
        .collect();
    for (k, v) in change {
        set.retain(|(key, _)| key != k);
        set.push((k, v));
    }
    Values::of(set)
}

#[test_id(tlmzpf7)]
#[test]
fn bounds_that_fit_their_owners_configure_with_the_period_in_milliseconds() {
    let config = Decide::configure(&values(&[])).unwrap();
    assert_eq!(config.period_ms(), 120_000);
    assert_eq!(config.bound(ASK_EDGE), Some(900));
    assert_eq!(config.bound("nonsense"), None);
    assert!(asks_observe_with(&config));
}

#[test_id(t2tgihj)]
#[test]
fn a_bound_past_the_ceiling_is_refused_naming_its_edge() {
    let too_long = (MAX_BOUND_S + 1).to_string();
    let why =
        Decide::configure(&values(&[("SPIRA_TRANSITIONS_DELIVER_BOUND", &too_long)])).unwrap_err();
    assert!(why.contains(DELIVERY_EDGE), "{why}");
    assert!(asks_observe_with(&Decide::configure(&values(&[])).unwrap()));
}

#[test_id(ttrh60p)]
#[test]
fn a_task_owned_bound_not_past_the_task_window_is_refused_and_a_heartbeat_owned_one_is_not() {
    let why = Decide::configure(&values(&[("SPIRA_TRANSITIONS_CUT_BOUND", "60")])).unwrap_err();
    assert!(why.contains(CUT_EDGE), "{why}");
    assert!(Decide::configure(&values(&[("SPIRA_TRANSITIONS_DELIVER_BOUND", "1")])).is_ok());
    assert!(asks_observe_with(&Decide::configure(&values(&[])).unwrap()));
}

#[test_id(tdubo45)]
#[test]
fn the_audit_window_the_observe_is_asked_is_the_longest_bound_but_the_ask_one_and_ten_minutes() {
    let window = |ask: &str| {
        let config = Decide::configure(&values(&[
            ("SPIRA_TRANSITIONS_ACTIVATE_BOUND", "1500"),
            ("SPIRA_TRANSITIONS_ASK_BOUND", ask),
        ]))
        .unwrap();
        let d = Decide::default().decide(&Input {
            event: &Event::Woke,
            now_ms: NOW_MS,
            facts: Ok(&facts()),
            delivered: &[],
            carried: &Carry::default(),
            config: &config,
        });
        let input: serde_json::Value =
            serde_json::from_str(&requested(&d, OBSERVE)[0].input).unwrap();
        input["window_s"].as_u64().unwrap()
    };
    assert_eq!(window("700"), 1500 + 600);
    assert_eq!(window("7000"), 1500 + 600);
}

// ---- stall judgement: the gate a bead waits on ----

#[test_id(tdss0ez)]
#[test]
fn a_gate_in_hand_is_not_waited_on_and_one_past_its_slot_or_cap_or_backoff_is() {
    let with = |gate: Option<Gating>, slots_free: u64| {
        let mut s = submitted(NOW - 1000);
        s.beads[0].gate = gate;
        s.gate_slots_free = slots_free;
        first(&s)
    };
    assert_eq!(stalled(&with(None, 5)).len(), 1);
    assert!(stalled(&with(Some(Gating::Queued), 0)).is_empty());
    assert_eq!(stalled(&with(Some(Gating::Queued), 1)).len(), 1);
    assert!(stalled(&with(Some(Gating::HeldByHostRound), 9)).is_empty());
    assert!(stalled(&with(Some(Gating::BackingOff { until: NOW + 1 }), 9)).is_empty());
    assert_eq!(
        stalled(&with(Some(Gating::BackingOff { until: NOW }), 9)).len(),
        1
    );
    assert!(stalled(&with(Some(Gating::Running { since: NOW - 299 }), 9)).is_empty());
    assert_eq!(
        stalled(&with(Some(Gating::Running { since: NOW - 300 }), 9)).len(),
        1
    );
}

#[test_id(t9rt982)]
#[test]
fn a_gate_running_past_its_cap_is_named_and_a_queued_one_with_a_free_slot_is_named() {
    let mut s = submitted(NOW - 1000);
    s.beads[0].gate = Some(Gating::Running { since: NOW - 400 });
    assert!(page(&first(&s)).contains("gate running 6m, past SPIRA_GATE_TIMEOUT 5m"));
    s.beads[0].gate = Some(Gating::Queued);
    s.gate_slots_free = 1;
    assert!(page(&first(&s)).contains("(queued, a gate slot free)"));
}

// ---- stall judgement: working work ----

#[test_id(tnfjwbu)]
#[test]
fn working_work_with_no_submit_for_the_bound_is_a_stall_of_its_repo_only() {
    let d = first(&working_pair(NOW - 700));
    assert_eq!(stalled(&d), vec!["WORKING→SUBMITTED a"]);
    assert!(
        page(&d).contains("no Submit while WORKING for 11m"),
        "{}",
        page(&d)
    );
}

#[test_id(tiylx1k)]
#[test]
fn working_work_inside_its_bound_or_below_the_minimum_is_not_a_stall() {
    assert!(stalled(&first(&working_pair(NOW - 599))).is_empty());
    let one = readable(vec![bead_in("w1", "a", "WORKING", NOW - 5000)]);
    assert!(stalled(&first(&one)).is_empty());
    assert_eq!(stalled(&first(&working_pair(NOW - 700))).len(), 1);
}

#[test_id(trh0iwa)]
#[test]
fn a_recent_submit_restarts_the_working_wait() {
    let mut s = working_pair(NOW - 700);
    s.last
        .insert("a".into(), BTreeMap::from([("Submit".into(), NOW - 100)]));
    assert!(stalled(&first(&s)).is_empty());
    assert_eq!(stalled(&first(&working_pair(NOW - 700))).len(), 1);
}

#[test_id(tnx0qa1)]
#[test]
fn the_working_wait_counts_from_the_spell_not_from_a_reclaimed_beads_entry() {
    let carry = Carry {
        working_from: BTreeMap::from([("a".to_string(), NOW - 700)]),
        ..Default::default()
    };
    let d = pass(&working_pair(NOW - 10), &carry, NOW);
    assert_eq!(stalled(&d), vec!["WORKING→SUBMITTED a"]);
}

#[test_id(tm4ezu1)]
#[test]
fn work_spread_over_repos_stalls_as_a_whole_only_where_no_repo_stalls_alone() {
    let s = readable(vec![
        bead_in("w1", "a", "WORKING", NOW - 700),
        bead_in("w2", "b", "WORKING", NOW - 700),
    ]);
    assert_eq!(stalled(&first(&s)), vec!["WORKING→SUBMITTED *"]);
}

// ---- stall judgement: the cut ----

#[test_id(teab56z)]
#[test]
fn a_submission_unmoved_for_the_cut_bound_is_a_cut_stall_naming_its_oldest() {
    let d = first(&submitted(NOW - 1000));
    assert_eq!(stalled(&d), vec!["SUBMITTED→IN_DELIVERY a"]);
    assert!(
        page(&d).contains("oldest uncovered: s1 SUBMITTED 16m (no gate queued or running)"),
        "{}",
        page(&d)
    );
    assert!(stalled(&first(&submitted(NOW - 899))).is_empty());
}

#[test_id(trraxar)]
#[test]
fn a_recent_delivered_in_the_repo_holds_the_cut_stall_back() {
    let mut s = submitted(NOW - 1000);
    s.last.insert(
        "a".into(),
        BTreeMap::from([("Delivered".into(), NOW - 100)]),
    );
    assert!(stalled(&first(&s)).is_empty());
    assert_eq!(stalled(&first(&submitted(NOW - 1000))).len(), 1);
}

#[test_id(t426588)]
#[test]
fn a_full_set_of_open_rounds_covers_the_cut_wait() {
    let rounds = |batches: &str| {
        let mut f = facts();
        f.reads.insert(BATCHES.into(), batches.into());
        f
    };
    let s = submitted(NOW - 1000);
    let full = r#"[{"repo":"a","state":"OPEN"},{"repo":"a","state":"CERTIFYING"},{"repo":"a","state":"LANDED"}]"#;
    assert!(stalled(&pass_on(&rounds(full), &s, &Carry::default(), NOW)).is_empty());
    let one = r#"[{"repo":"a","state":"OPEN"},{"repo":"a","state":"LANDED"}]"#;
    assert_eq!(
        stalled(&pass_on(&rounds(one), &s, &Carry::default(), NOW)).len(),
        1
    );
    let mut unread = facts();
    unread.reads.remove(BATCHES);
    assert_eq!(
        stalled(&pass_on(&unread, &s, &Carry::default(), NOW)).len(),
        1
    );
}

#[test_id(tlwypbp)]
#[test]
fn a_bead_with_no_repo_waits_behind_any_repos_full_rounds() {
    let s = readable(vec![bead_in("s1", UNATTRIBUTED, "SUBMITTED", NOW - 1000)]);
    let mut f = facts();
    f.reads.insert(
        BATCHES.into(),
        r#"[{"repo":"elsewhere","state":"OPEN"},{"repo":"elsewhere","state":"OPEN"}]"#.into(),
    );
    assert!(stalled(&pass_on(&f, &s, &Carry::default(), NOW)).is_empty());
    let open = pass(&s, &Carry::default(), NOW);
    assert_eq!(stalled(&open), vec!["SUBMITTED→IN_DELIVERY -"]);
}

#[test_id(t2q1535)]
#[test]
fn a_held_bead_a_landed_one_and_one_behind_a_live_prerequisite_are_not_waiting_for_a_cut() {
    let mut held = submitted(NOW - 1000);
    held.beads[0].held = true;
    let mut landed = submitted(NOW - 1000);
    landed.beads[0].landed = true;
    for s in [held, landed] {
        assert!(stalled(&first(&s)).is_empty());
    }
    let mut dep = submitted(NOW - 1000);
    dep.beads.push(bead_in("p", "a", "WORKING", NOW - 1000));
    let d = pass_on(&blocked_by(&[("s1", "p")]), &dep, &Carry::default(), NOW);
    assert!(stalled(&d).iter().all(|s| !s.starts_with("SUBMITTED→")));
    assert_eq!(stalled(&first(&submitted(NOW - 1000))).len(), 1);
}

#[test_id(tmbtmw4)]
#[test]
fn an_idle_prerequisite_does_not_excuse_the_cut_wait_and_the_page_names_it() {
    let s = readable(vec![
        bead_in("s1", "a", "SUBMITTED", NOW - 1000),
        bead_in("p", "a", "REWORK", NOW - 1000),
    ]);
    let d = pass_on(&blocked_by(&[("s1", "p")]), &s, &Carry::default(), NOW);
    assert_eq!(stalled(&d), vec!["SUBMITTED→IN_DELIVERY a"]);
    assert!(page(&d).contains("blocked by p (REWORK)"), "{}", page(&d));
}

#[test_id(t3vzgbe)]
#[test]
fn only_a_live_prerequisite_marks_a_waiting_bead_as_waiting_on_it() {
    let snap = readable(vec![
        bead_in("a", "r", "SUBMITTED", NOW - 50),
        bead_in("live", "r", "WORKING", NOW - 50),
        bead_in("b", "r", "CERTIFIED", NOW - 50),
        bead_in("idle", "r", "REWORK", NOW - 50),
        Bead {
            held: true,
            ..bead_in("held", "r", "WORKING", NOW - 50)
        },
        bead_in("c", "r", "SUBMITTED", NOW - 50),
    ]);
    let f = blocked_by(&[("a", "live"), ("b", "idle"), ("c", "held")]);
    let line = table_line_of(&pass_on(&f, &snap, &Carry::default(), NOW));
    assert!(line.contains("a waiting on live (WORKING)"), "{line}");
    assert!(!line.contains("b waiting on"), "{line}");
    assert!(!line.contains("c waiting on"), "{line}");
}

// ---- stall judgement: the pull request ----

#[test_id(tlgka38)]
#[test]
fn a_pull_request_with_red_checks_pages_at_once() {
    let s = readable(vec![pr_bead("s1", NOW - 10)]);
    let f = landing_carry(
        serde_json::json!({"prs": {"s1": {"number": 7, "status": "red", "since": NOW - 5}}}),
    );
    let d = pass_on(&f, &s, &Carry::default(), NOW);
    assert_eq!(stalled(&d), vec!["SUBMITTED→LANDED a"]);
    assert!(page(&d).contains("s1: PR #7 red for 5s"), "{}", page(&d));
}

#[test_id(t3031lk)]
#[test]
fn a_running_pull_request_waits_for_the_landing_task_to_go_quiet_past_its_bound() {
    let f = landing_carry(
        serde_json::json!({"prs": {"s1": {"number": 7, "status": "running", "since": NOW - 5000}}}),
    );
    let mut s = readable(vec![pr_bead("s1", NOW - 5000)]);
    s.landing_quiet_s = Some(10);
    assert!(stalled(&pass_on(&f, &s, &Carry::default(), NOW)).is_empty());
    s.landing_quiet_s = Some(61);
    assert_eq!(
        stalled(&pass_on(&f, &s, &Carry::default(), NOW)),
        vec!["SUBMITTED→LANDED a"]
    );
}

#[test_id(t3lz3jm)]
#[test]
fn a_green_pull_request_not_landed_pages_only_after_its_bound_from_the_read() {
    let green = |since: u64| {
        landing_carry(
            serde_json::json!({"prs": {"s1": {"number": 3, "status": "green", "since": since}}}),
        )
    };
    let s = readable(vec![pr_bead("s1", NOW - 9000)]);
    assert!(stalled(&pass_on(&green(NOW - 1199), &s, &Carry::default(), NOW)).is_empty());
    assert_eq!(
        stalled(&pass_on(&green(NOW - 1200), &s, &Carry::default(), NOW)),
        vec!["SUBMITTED→LANDED a"]
    );
}

#[test_id(tol6jiu)]
#[test]
fn a_bead_behind_another_branchs_live_pull_request_waits_while_the_landing_task_observes() {
    let s = readable(vec![
        pr_bead("s1", NOW - 5000),
        bead_in("head", "a", "WORKING", NOW - 5000),
    ]);
    let f = landing_carry(serde_json::json!({"waits": {"s1": {"number": 9, "br": "spira/head"}}}));
    let mut quiet = s.clone();
    quiet.landing_quiet_s = Some(5);
    assert!(stalled(&pass_on(&f, &quiet, &Carry::default(), NOW)).is_empty());
    let d = pass_on(&f, &s, &Carry::default(), NOW);
    assert!(
        page(&d).contains("waits behind PR #9 (spira/head)"),
        "{}",
        page(&d)
    );
}

// ---- stall judgement: delivery, asks, activation ----

#[test_id(t1y68no)]
#[test]
fn delivery_unmoved_past_its_bound_with_no_delivered_is_a_stall() {
    let d = first(&readable(vec![bead_in(
        "d1",
        "a",
        "IN_DELIVERY",
        NOW - 1100,
    )]));
    assert_eq!(stalled(&d), vec!["IN_DELIVERY→LANDED a"]);
    assert!(
        page(&d).contains("IN_DELIVERY 1 oldest 18m"),
        "{}",
        page(&d)
    );
    let young = readable(vec![bead_in("d1", "a", "IN_DELIVERY", NOW - 999)]);
    assert!(stalled(&first(&young)).is_empty());
}

#[test_id(tbi5h4c)]
#[test]
fn a_delivered_inside_the_bound_clears_the_delivery_stall() {
    let mut s = readable(vec![bead_in("d1", "a", "IN_DELIVERY", NOW - 1100)]);
    s.last
        .insert("a".into(), BTreeMap::from([("Delivered".into(), NOW - 10)]));
    assert!(stalled(&first(&s)).is_empty());
    let no_delivered = readable(vec![bead_in("d1", "a", "IN_DELIVERY", NOW - 1100)]);
    assert_eq!(stalled(&first(&no_delivered)).len(), 1);
}

#[test_id(ts9ry53)]
#[test]
fn an_ask_unanswered_past_its_bound_is_a_stall_naming_the_beads() {
    let mut b = bead_in("k1", "a", "READY", NOW - 9000);
    b.ask_held = true;
    b.ask_since = Some(NOW - 800);
    let d = first(&readable(vec![b.clone()]));
    assert_eq!(stalled(&d), vec!["ASK→ANSWERED a"]);
    assert!(
        page(&d).contains("1 held past 11m unanswered: k1"),
        "{}",
        page(&d)
    );
    b.ask_since = Some(NOW - 699);
    assert!(stalled(&first(&readable(vec![b]))).is_empty());
}

#[test_id(t2mbanp)]
#[test]
fn an_unactivated_landing_pages_for_the_release_repo_alone() {
    let mut s = readable(vec![]);
    s.last.insert("rel".into(), BTreeMap::new());
    s.last.insert("other".into(), BTreeMap::new());
    s.landed_after.insert("rel".into(), NOW - 1600);
    s.landed_after.insert("other".into(), NOW - 1600);
    let d = first(&s);
    assert_eq!(stalled(&d), vec!["LANDED→ACTIVATED rel"]);
    assert!(page(&d).contains("last activation never"), "{}", page(&d));
    s.landed_after.insert("rel".into(), NOW - 1499);
    assert!(stalled(&first(&s)).is_empty());
}

#[test_id(tjrwt01)]
#[test]
fn a_home_repository_that_ships_no_release_owes_no_activation_and_wakes_for_none() {
    let mut s = readable(vec![]);
    s.last.insert("rel".into(), BTreeMap::new());
    s.landed_after.insert("rel".into(), NOW - 1600);
    let config = Config {
        ships_release: false,
        ..cfg()
    };
    let d = call_with(&config, observed(&s), &facts(), &Carry::default(), NOW_MS);
    assert!(stalled(&d).is_empty(), "{:?}", stalled(&d));
    assert!(!page(&d).contains("not yet active"), "{}", page(&d));
    s.landed_after.insert("rel".into(), NOW - 100);
    let d = call_with(&config, observed(&s), &facts(), &Carry::default(), NOW_MS);
    assert_eq!(wake(&d), None);
}

// ---- stall judgement: owners ----

#[test_id(trllhv7)]
#[test]
fn an_owner_beating_inside_its_window_with_nothing_failed_quiets_the_page() {
    let mut s = working_pair(NOW - 700);
    s.owners
        .insert("WORKING→SUBMITTED".into(), beating(NOW - 59));
    assert!(stalled(&first(&s)).is_empty());
    s.owners
        .insert("WORKING→SUBMITTED".into(), beating(NOW - 60));
    assert_eq!(stalled(&first(&s)).len(), 1);
}

#[test_id(t53cck0)]
#[test]
fn a_failed_action_or_a_silent_owner_does_not_quiet_the_page() {
    let mut s = working_pair(NOW - 700);
    s.owners.insert(
        "WORKING→SUBMITTED".into(),
        Owner {
            beat: Some(NOW - 1),
            failed: Some("x".into()),
        },
    );
    assert_eq!(stalled(&first(&s)).len(), 1);
    s.owners.clear();
    assert_eq!(stalled(&first(&s)).len(), 1);
}

#[test_id(t8ddyy0)]
#[test]
fn the_delivery_owner_is_judged_by_the_heartbeat_window_not_the_task_window() {
    let mut s = readable(vec![bead_in("d1", "a", "IN_DELIVERY", NOW - 1100)]);
    s.owners.insert(DELIVERY_EDGE.into(), beating(NOW - 100));
    assert!(stalled(&first(&s)).is_empty());
    s.owners.insert(DELIVERY_EDGE.into(), beating(NOW - 120));
    assert_eq!(stalled(&first(&s)).len(), 1);
}

#[test_id(t3c0ji1)]
#[test]
fn a_repos_own_owner_record_wins_over_the_edges() {
    let mut s = working_pair(NOW - 700);
    s.owners
        .insert("WORKING→SUBMITTED".into(), beating(NOW - 1));
    s.owners
        .insert("WORKING→SUBMITTED a".into(), beating(NOW - 500));
    assert_eq!(stalled(&first(&s)).len(), 1);
}

#[test_id(te3bgs2)]
#[test]
fn the_cut_of_all_repos_is_owned_only_when_every_waiting_repo_has_a_beating_batcher() {
    let mut s = readable(vec![
        bead_in("s1", "a", "SUBMITTED", NOW - 1000),
        bead_in("s2", "b", "SUBMITTED", NOW - 1000),
    ]);
    s.owners.insert(cut_owner_key("a"), beating(NOW - 1));
    assert_eq!(stalled(&first(&s)).len(), 1);
    s.owners.insert(cut_owner_key("b"), beating(NOW - 1));
    assert!(stalled(&first(&s)).is_empty());
    s.owners
        .insert(cut_owner_key("b"), pace_owner(Some(NOW - 1), Some("stop")));
    assert_eq!(stalled(&first(&s)), vec!["SUBMITTED→IN_DELIVERY b"]);
}

#[test_id(tmn2gk2)]
#[test]
fn a_round_progress_is_a_beat_and_a_stalled_detail_is_a_failed_action() {
    let heard_payload = |payload: String| {
        let message = runtime::event::TopicChanged {
            topic: "round/a/b1".into(),
            payload,
        }
        .delivery();
        Decide::default()
            .decide(&Input {
                event: &Event::Woke,
                now_ms: NOW_MS,
                facts: Ok(&facts()),
                delivered: &[message],
                carried: &Carry::default(),
                config: &cfg(),
            })
            .carry
            .round
    };
    let heard = |progress: serde_json::Value| {
        heard_payload(serde_json::json!({ "progress": progress }).to_string())
    };
    assert_eq!(
        heard(serde_json::json!({"updated_at": 55, "detail": "cutting"})),
        Some(beating(55))
    );
    let failed = heard(serde_json::json!({"updated_at": 55, "detail": "stalled: gate"})).unwrap();
    assert_eq!(failed.failed.as_deref(), Some("stalled: gate"));
    assert_eq!(heard(serde_json::json!({"detail": "x"})), None);
    assert_eq!(heard(serde_json::json!("not an object")), None);
    assert_eq!(heard_payload("not json".into()), None);
}

// ---- rows over their bound ----

#[test_id(ttwz9ql)]
#[test]
fn rows_over_their_bound_are_named_and_unbounded_rows_never_are() {
    let s = readable(vec![
        bead_in("w", "a", "WORKING", NOW - 600),
        bead_in("r", "a", "READY", NOW - 99_000),
        bead_in("d", "a", "IN_DELIVERY", NOW - 999),
        bead_in("s", "a", "SUBMITTED", NOW - 901),
    ]);
    let d = first(&s);
    let over: Vec<&str> = condition_ids(&d)
        .into_iter()
        .filter(|c| c.starts_with("over/"))
        .collect();
    assert_eq!(over, vec!["over/WORKING", "over/SUBMITTED"]);
}

#[test_id(tff23v5)]
#[test]
fn a_covered_submission_is_not_an_over_row() {
    let mut s = submitted(NOW - 5000);
    s.beads.push(bead_in("p", "a", "WORKING", NOW - 50));
    let d = pass_on(&blocked_by(&[("s1", "p")]), &s, &Carry::default(), NOW);
    assert!(standing(&d, "over/SUBMITTED").is_none());
    let uncovered = first(&submitted(NOW - 5000));
    assert!(standing(&uncovered, "over/SUBMITTED").is_some());
}

#[test_id(t61uc94)]
#[test]
fn a_row_over_its_bound_is_held_as_its_own_condition() {
    let d = first(&working_pair(NOW - 650));
    let over = standing(&d, "over/WORKING").unwrap();
    assert_eq!(over.subject, "all");
    assert!(
        over.line.starts_with("OVER WORKING 10m (bound 10m)"),
        "{}",
        over.line
    );
}

#[test_id(t4kja91)]
#[test]
fn an_over_submitted_row_names_what_holds_its_oldest() {
    let d = first(&submitted(NOW - 1000));
    let over = standing(&d, "over/SUBMITTED").unwrap();
    assert!(
        over.line.contains("oldest uncovered: s1 SUBMITTED 16m"),
        "{}",
        over.line
    );
}

// ---- the table line ----

#[test_id(t7nt5n5)]
#[test]
fn the_table_line_names_every_state_and_each_repos_last_events() {
    let mut s = submitted(NOW - 100);
    s.last.insert(
        "a".into(),
        BTreeMap::from([("Claim".into(), NOW - 120), ("Cut".into(), NOW - 7200)]),
    );
    s.last.insert("rel".into(), BTreeMap::new());
    s.activated_at = Some(NOW - 3600);
    let line = table_line_of(&first(&s));
    assert!(
        line.contains("WAIT READY 0 | WORKING 0 | SUBMITTED 1 oldest 1m"),
        "{line}"
    );
    assert!(
        line.contains("a: claim 2m submit >2h46m cut 2h00m delivered >2h46m"),
        "{line}"
    );
    assert!(line.contains("rel: claim >2h46m"), "{line}");
    assert!(line.contains("activated 1h00m"), "{line}");
    assert!(table_line_of(&first(&readable(vec![]))).contains("no repo has work or events"));
}

#[test_id(t46swsq)]
#[test]
fn the_table_line_carries_dependency_pr_host_and_blind_ask_clauses() {
    let mut behind = pr_bead("s2", NOW - 10);
    behind.state = "SUBMITTED".into();
    let mut held = bead_in("s3", "a", "SUBMITTED", NOW - 10);
    held.gate = Some(Gating::HeldByHostRound);
    let mut ask = bead_in("k", "a", "READY", NOW - 10);
    ask.cannot_tell = Some("no date".into());
    let s = readable(vec![
        bead_in("s1", "a", "SUBMITTED", NOW - 10),
        bead_in("p", "a", "WORKING", NOW - 10),
        behind,
        held,
        ask,
    ]);
    let mut f = blocked_by(&[("s1", "p")]);
    f.carries.insert(
        LANDING.into(),
        r#"{"waits":{"s2":{"number":4,"br":"spira/x"}}}"#.into(),
    );
    let line = table_line_of(&pass_on(&f, &s, &Carry::default(), NOW));
    assert!(line.contains("s1 waiting on p (WORKING)"), "{line}");
    assert!(line.contains("waits behind PR #4: s2"), "{line}");
    assert!(line.contains("gate held behind host round: s3"), "{line}");
    assert!(line.contains("BLIND ASK: no date"), "{line}");
}

#[test_id(tn1h4ld)]
#[test]
fn a_held_gate_job_carries_its_wait_on_the_table_line_without_making_a_line_due() {
    let mut held = bead_in("s3", "a", "SUBMITTED", NOW - (3 * 3600 + 5 * 60));
    held.gate = Some(Gating::HeldByHostRound);
    let s = readable(vec![held]);
    let one = first(&s);
    let line = table_line_of(&one);
    assert!(
        line.contains("gate held behind host round: s3 3h05m"),
        "{line}"
    );
    let two = pass(&s, &one.carry, NOW + 60);
    assert_eq!(table_line_of(&two), "");
}

#[test_id(tqi7m0n)]
#[test]
fn the_newest_event_is_kept_when_a_later_snapshot_forgets_it_or_names_an_older_one() {
    let mut s = readable(vec![]);
    s.last.insert(
        "a".into(),
        BTreeMap::from([("Cut".into(), 50), ("Claim".into(), 10)]),
    );
    let one = first(&s);
    s.last
        .insert("a".into(), BTreeMap::from([("Claim".into(), 30)]));
    let two = pass(&s, &one.carry, NOW + 60);
    assert_eq!(two.carry.events["a"]["Cut"], 50);
    assert_eq!(two.carry.events["a"]["Claim"], 30);
    s.last
        .insert("a".into(), BTreeMap::from([("Claim".into(), 5)]));
    let three = pass(&s, &two.carry, NOW + 120);
    assert_eq!(three.carry.events["a"]["Claim"], 30);
}

#[test_id(twho19s)]
#[test]
fn a_delivered_seen_by_the_carry_is_never_older_than_the_audit_read() {
    let mut s = readable(vec![]);
    s.last
        .insert("a".into(), BTreeMap::from([("Delivered".into(), NOW - 50)]));
    let carry = Carry {
        delivered: BTreeMap::from([("a".to_string(), NOW - 400), ("b".to_string(), NOW - 20)]),
        ..Default::default()
    };
    let line = table_line_of(&pass(&s, &carry, NOW));
    assert!(
        line.contains("a: claim >2h46m submit >2h46m cut >2h46m delivered 50s"),
        "{line}"
    );
    assert!(
        line.contains("b: claim >2h46m submit >2h46m cut >2h46m delivered 20s"),
        "{line}"
    );
}

// ---- what the observe's answer and the facts turn into ----

#[test_id(tdkv3jh)]
#[test]
fn a_pr_mode_beads_pull_request_read_comes_from_the_landing_task_and_other_beads_have_none() {
    let s = readable(vec![
        pr_bead("a", NOW - 10),
        bead_in("b", "plain", "SUBMITTED", NOW - 10),
    ]);
    let f = landing_carry(serde_json::json!({"prs": {
        "a": {"number": 2, "status": "red", "since": NOW - 5},
        "b": {"number": 3, "status": "red", "since": NOW - 5},
    }}));
    let d = pass_on(&f, &s, &Carry::default(), NOW);
    let said = page(&d);
    assert!(said.contains("PR #2 red"), "{said}");
    assert!(!said.contains("PR #3"), "{said}");
}

// ---- the run: halts, lines and conditions ----

#[test_id(tuyyya3)]
#[test]
fn a_halted_world_holds_every_edge_and_writes_nothing() {
    let mut s = working_pair(NOW - 700);
    s.halt = Some(Halt {
        since: NOW - 5,
        why: "stop".into(),
    });
    let d = first(&s);
    assert!(d.effects.is_empty());
    assert!(d.carry.halted.contains("stop"));
    assert_eq!(d.carry.resumed_at, NOW);
    assert!(d.carry.conditions.is_empty());
    assert_eq!(d.next_wake_ms, None);
}

#[test_id(tw9geav)]
#[test]
fn the_first_good_pass_writes_the_table_line_once_and_ages_alone_never_rewrite_it() {
    let s = readable(vec![bead_in("r", "a", "READY", NOW - 10)]);
    let one = first(&s);
    let lines = requested(&one, LOG_APPEND);
    assert_eq!(lines.len(), 1);
    assert!(lines[0].input.contains("WAIT READY 1 oldest 10s"));
    assert!(lines[0].key.starts_with(&format!("{NAME}:log:{NOW_MS}:")));
    let two = pass(&s, &one.carry, NOW + 60);
    assert!(two.effects.is_empty());
    assert_eq!(two.carry.logged, one.carry.logged);
}

#[test_id(t5fjes8)]
#[test]
fn a_new_bead_in_a_row_writes_a_new_line() {
    let one = first(&readable(vec![bead_in("r", "a", "READY", NOW - 10)]));
    let two = readable(vec![
        bead_in("r", "a", "READY", NOW - 10),
        bead_in("r2", "a", "READY", NOW - 5),
    ]);
    assert_eq!(
        requested(&pass(&two, &one.carry, NOW + 60), LOG_APPEND).len(),
        1
    );
}

#[test_id(tv9fk5p)]
#[test]
fn crossing_into_a_stall_publishes_one_condition_and_the_next_pass_is_silent() {
    let s = working_pair(NOW - 700);
    let one = first(&s);
    assert!(condition_ids(&one).contains(&"stall/WORKING→SUBMITTED a"));
    assert_eq!(stalled(&one), vec!["WORKING→SUBMITTED a"]);
    let said = published(&one);
    assert_eq!(said.len(), 1);
    assert!(said[0].contains("P0 STALL WORKING→SUBMITTED (a)"));
    let two = pass(&s, &one.carry, NOW + 60);
    assert!(two.effects.is_empty(), "{:?}", two.effects);
    assert_eq!(two.carry.conditions, one.carry.conditions);
}

#[test_id(towpxap)]
#[test]
fn a_stall_that_drains_clears_its_condition_and_publishes_the_clearing_once() {
    let one = first(&working_pair(NOW - 700));
    let drained = readable(vec![]);
    let two = pass(&drained, &one.carry, NOW + 60);
    assert!(two.carry.stalled.is_empty());
    assert!(two.carry.conditions.is_empty());
    assert_eq!(published(&two).len(), 1);
    assert!(published(&pass(&drained, &two.carry, NOW + 120)).is_empty());
}

#[test_id(ttzecc0)]
#[test]
fn a_standing_stall_keeps_the_words_it_was_first_said_with() {
    let key = "stall/WORKING→SUBMITTED a";
    let carry = Carry {
        stalled: BTreeSet::from(["WORKING→SUBMITTED a".to_string()]),
        conditions: vec![conditions::Standing {
            id: key.into(),
            subject: "a".into(),
            line: "first words".into(),
        }],
        ..Default::default()
    };
    let d = pass(&working_pair(NOW - 700), &carry, NOW);
    assert_eq!(standing(&d, key).unwrap().line, "first words");
    assert!(standing(&d, "over/WORKING").is_some());
}

#[test_id(tc8q1w2)]
#[test]
fn the_grace_after_a_halt_holds_back_a_new_stall_page_but_not_a_standing_one() {
    let s = working_pair(NOW - 700);
    let fresh = Carry {
        resumed_at: NOW - 100,
        ..Default::default()
    };
    assert!(pass(&s, &fresh, NOW).carry.stalled.is_empty());
    let standing_stall = Carry {
        stalled: BTreeSet::from(["WORKING→SUBMITTED a".to_string()]),
        ..fresh.clone()
    };
    assert_eq!(pass(&s, &standing_stall, NOW).carry.stalled.len(), 1);
    assert_eq!(pass(&s, &fresh, NOW + 500).carry.stalled.len(), 1);
}

#[test_id(tgvc14r)]
#[test]
fn an_ask_the_store_cannot_date_is_a_blind_condition_on_its_repo() {
    let mut b = bead_in("k", "a", "READY", NOW - 10);
    b.cannot_tell = Some("no date".into());
    let d = first(&readable(vec![b]));
    let ask = standing(&d, "ask/k").unwrap();
    assert_eq!(ask.subject, "a");
    assert_eq!(ask.line, "P0 BLIND: no date");
}

#[test_id(tmve3fp)]
#[test]
fn an_unreadable_store_is_blind_logged_and_held_once() {
    let s = blind("boom");
    let one = first(&s);
    assert_eq!(condition_ids(&one), vec!["blind"]);
    assert!(one.carry.conditions[0]
        .line
        .contains("the lifecycle control store cannot be read (boom)"));
    assert!(logged(&one).contains("WAIT BLIND: boom"));
    assert_eq!(requested(&one, LOG_APPEND).len(), 1);
    assert_eq!(published(&one).len(), 1);
    let two = pass(&s, &one.carry, NOW + 60);
    assert!(two.effects.is_empty());
    assert_eq!(two.carry.conditions, one.carry.conditions);
}

#[test_id(tsems8p)]
#[test]
fn a_failed_observe_is_blind_without_blaming_the_store() {
    let s = Snapshot {
        not_store: true,
        ..blind("timed out")
    };
    let one = first(&s);
    let line = pass(&s, &one.carry, NOW + GRACE_S).carry.conditions[0].line.clone();
    assert!(
        line.contains("the observe could not finish (timed out)"),
        "{line}"
    );
    assert!(!line.contains("control store"), "{line}");
}

#[test_id(tg3s2cf)]
#[test]
fn a_blind_that_reads_again_is_cleared_and_the_table_line_returns() {
    let one = first(&blind("boom"));
    let two = pass(&readable(vec![]), &one.carry, NOW + 60);
    assert!(two.carry.conditions.is_empty());
    assert_eq!(published(&two).len(), 1);
    assert_eq!(requested(&two, LOG_APPEND).len(), 1);
}

#[test_id(t7ocwm9)]
#[test]
fn a_blind_pass_keeps_what_it_held_and_adds_blind() {
    let one = first(&working_pair(NOW - 700));
    let two = pass(&blind("boom"), &one.carry, NOW + 60);
    assert!(condition_ids(&two).contains(&"stall/WORKING→SUBMITTED a"));
    assert_eq!(condition_ids(&two)[0], "blind");
    assert_eq!(two.carry.stalled, one.carry.stalled);
}

#[test_id(tnw0pik)]
#[test]
fn an_unreadable_store_inside_an_activation_restart_is_a_log_line_only() {
    let s = Snapshot {
        activation: Some(Activation {
            sha: "abcdef".into(),
            since: NOW - 10,
        }),
        ..blind("down")
    };
    let one = first(&s);
    assert!(one.carry.conditions.is_empty());
    assert!(published(&one).is_empty());
    assert_eq!(requested(&one, LOG_APPEND).len(), 1);
    assert!(logged(&one).contains("store restarting for activation of abcdef"));
    assert!(pass(&s, &one.carry, NOW + 30).effects.is_empty());
}

#[test_id(tfd8y8s)]
#[test]
fn a_bead_seen_to_leave_delivery_counts_as_delivered_for_its_repo() {
    let carry = Carry {
        in_delivery: BTreeMap::from([("gone".to_string(), "a".to_string())]),
        ..Default::default()
    };
    let s = readable(vec![bead_in("still", "b", "IN_DELIVERY", NOW - 10)]);
    let d = pass(&s, &carry, NOW);
    assert_eq!(d.carry.delivered["a"], NOW);
    assert_eq!(
        d.carry.in_delivery,
        BTreeMap::from([("still".to_string(), "b".to_string())])
    );
}

#[test_id(tmmopkb)]
#[test]
fn a_delivered_older_than_the_audit_horizon_is_forgotten() {
    let carry = Carry {
        delivered: BTreeMap::from([
            ("old".to_string(), HORIZON - 1),
            ("kept".to_string(), HORIZON),
        ]),
        ..Default::default()
    };
    let d = pass(&readable(vec![]), &carry, NOW);
    assert_eq!(d.carry.delivered.keys().collect::<Vec<_>>(), vec!["kept"]);
}

#[test_id(tgwpep9)]
#[test]
fn a_delivery_the_audit_missed_still_holds_back_the_cut_stall() {
    let carry = Carry {
        in_delivery: BTreeMap::from([("gone".to_string(), "a".to_string())]),
        ..Default::default()
    };
    assert!(stalled(&pass(&submitted(NOW - 1000), &carry, NOW)).is_empty());
    assert_eq!(stalled(&first(&submitted(NOW - 1000))).len(), 1);
}

#[test_id(tpxmkxk)]
#[test]
fn a_waiting_beads_wait_is_unexplained_from_zero_then_from_when_an_explanation_ended() {
    let s = submitted(NOW - 1000);
    let one = first(&s);
    assert_eq!(one.carry.unexplained["s1"], Some(0));
    let two = pass(&s, &one.carry, NOW + 60);
    assert_eq!(two.carry.unexplained["s1"], Some(0));
    let mut explained = s.clone();
    explained
        .beads
        .push(bead_in("p", "a", "WORKING", NOW - 1000));
    let covered = pass_on(
        &blocked_by(&[("s1", "p")]),
        &explained,
        &one.carry,
        NOW + 60,
    );
    assert_eq!(covered.carry.unexplained["s1"], None);
    let resumed = pass(&s, &covered.carry, NOW + 120);
    assert_eq!(resumed.carry.unexplained["s1"], Some(NOW + 120));
}

#[test_id(tymmwbz)]
#[test]
fn a_wait_an_explanation_just_ended_restarts_its_count_so_no_cut_stall_yet() {
    let s = submitted(NOW - 5000);
    let covered = Carry {
        unexplained: BTreeMap::from([("s1".to_string(), None)]),
        ..Default::default()
    };
    let one = pass(&s, &covered, NOW);
    assert!(one.carry.stalled.is_empty());
    let later = pass(&s, &one.carry, NOW + 901);
    assert_eq!(later.carry.stalled.len(), 1);
}

#[test_id(tj2ydig)]
#[test]
fn a_working_spell_survives_a_reclaim_and_ends_with_the_work() {
    let carry = Carry {
        working_from: BTreeMap::from([("a".to_string(), NOW - 5000), ("b".to_string(), NOW - 9)]),
        ..Default::default()
    };
    let d = pass(&working_pair(NOW - 10), &carry, NOW);
    assert_eq!(d.carry.working_from["a"], NOW - 5000);
    assert_eq!(d.carry.working_from[ALL], NOW - 10);
    assert!(!d.carry.working_from.contains_key("b"));
}

// ---- when it wakes next ----

#[test_id(tj7scba)]
#[test]
fn it_arms_no_wake_while_halted_or_when_unreadable_with_no_restart() {
    let mut halted = working_pair(NOW - 100);
    halted.halt = Some(Halt {
        since: 1,
        why: "x".into(),
    });
    assert_eq!(first(&halted).next_wake_ms, None);
    assert_eq!(first(&blind("x")).next_wake_ms, None);
    assert_eq!(wake(&first(&working_pair(NOW - 100))), Some(NOW + 500));
}

#[test_id(twwhdgt)]
#[test]
fn it_wakes_unreadable_when_the_activation_window_closes() {
    let restarting = |since: u64| Snapshot {
        activation: Some(Activation {
            sha: "a".into(),
            since,
        }),
        ..blind("down")
    };
    assert_eq!(wake(&first(&restarting(NOW - 10))), Some(NOW - 10 + 90 + 1));
    assert_eq!(wake(&first(&restarting(NOW - 100))), None);
}

#[test_id(tj5kb6h)]
#[test]
fn it_wakes_working_work_when_its_submit_bound_lapses() {
    assert_eq!(wake(&first(&working_pair(NOW - 100))), Some(NOW + 500));
}

#[test_id(tl839hu)]
#[test]
fn it_counts_the_working_wait_from_the_later_submit() {
    let mut s = working_pair(NOW - 100);
    s.last
        .insert("a".into(), BTreeMap::from([("Submit".into(), NOW - 50)]));
    assert_eq!(wake(&first(&s)), Some(NOW + 550));
}

#[test_id(tn1fjiy)]
#[test]
fn it_wakes_a_waiting_submission_when_its_cut_bound_lapses_and_never_for_a_past_moment() {
    assert_eq!(wake(&first(&submitted(NOW - 100))), Some(NOW + 800));
    assert_eq!(wake(&first(&submitted(NOW - 5000))), None);
}

#[test_id(td0hy38)]
#[test]
fn it_has_no_cut_wake_for_a_covered_submission() {
    let mut s = submitted(NOW - 100);
    s.beads.push(bead_in("p", "a", "WORKING", NOW - 5000));
    let d = pass_on(&blocked_by(&[("s1", "p")]), &s, &Carry::default(), NOW);
    assert_eq!(wake(&d), None);
    assert_eq!(wake(&first(&submitted(NOW - 100))), Some(NOW + 800));
}

#[test_id(tc0sh91)]
#[test]
fn it_wakes_delivery_and_ask_and_activation_at_their_bounds() {
    let delivery = readable(vec![bead_in("d", "a", "IN_DELIVERY", NOW - 100)]);
    assert_eq!(wake(&first(&delivery)), Some(NOW + 900));
    let mut ask = bead_in("k", "a", "READY", NOW - 500);
    ask.ask_held = true;
    ask.ask_since = Some(NOW - 100);
    assert_eq!(wake(&first(&readable(vec![ask]))), Some(NOW + 600));
    let mut landed = readable(vec![]);
    landed.last.insert("rel".into(), BTreeMap::new());
    landed.landed_after.insert("rel".into(), NOW - 100);
    assert_eq!(wake(&first(&landed)), Some(NOW + 1400));
}

#[test_id(tg5z3hn)]
#[test]
fn it_wakes_a_pull_request_wait_from_its_read_else_from_submission() {
    let s = readable(vec![pr_bead("s1", NOW - 100)]);
    assert_eq!(wake(&first(&s)), Some(NOW + 1100));
    let f = landing_carry(
        serde_json::json!({"prs": {"s1": {"number": 1, "status": "green", "since": NOW - 20}}}),
    );
    assert_eq!(
        wake(&pass_on(&f, &s, &Carry::default(), NOW)),
        Some(NOW + 1180)
    );
}

#[test_id(td1dglo)]
#[test]
fn it_wakes_when_a_running_gate_passes_its_cap_or_a_backoff_ends() {
    let mut running = submitted(NOW - 100);
    running.beads[0].gate = Some(Gating::Running { since: NOW - 100 });
    assert_eq!(wake(&first(&running)), Some(NOW + 200));
    let mut backoff = submitted(NOW - 100);
    backoff.beads[0].gate = Some(Gating::BackingOff { until: NOW + 30 });
    assert_eq!(wake(&first(&backoff)), Some(NOW + 30));
}

#[test_id(ttbadjo)]
#[test]
fn it_wakes_when_an_owner_goes_silent_by_its_kind_of_window() {
    let mut s = readable(vec![]);
    s.owners.insert(DELIVERY_EDGE.into(), beating(NOW - 10));
    assert_eq!(wake(&first(&s)), Some(NOW + 110));
    let mut task = readable(vec![]);
    task.owners.insert("WORKING→SUBMITTED".into(), beating(NOW));
    assert_eq!(wake(&first(&task)), None);
    task.owed.insert("WORKING→SUBMITTED".into(), NOW + 5);
    assert_eq!(wake(&first(&task)), Some(NOW + 65));
}

#[test_id(thdjlje)]
#[test]
fn it_ignores_an_owner_whose_action_failed() {
    let mut s = readable(vec![]);
    s.owners.insert(
        DELIVERY_EDGE.into(),
        Owner {
            beat: Some(NOW - 10),
            failed: Some("x".into()),
        },
    );
    assert_eq!(wake(&first(&s)), None);
    s.owners.insert(DELIVERY_EDGE.into(), beating(NOW - 10));
    assert_eq!(wake(&first(&s)), Some(NOW + 110));
}

#[test_id(ta97uaa)]
#[test]
fn after_a_halt_it_waits_out_the_grace_of_each_stalled_edge() {
    let carry = Carry {
        resumed_at: NOW - 100,
        ..Default::default()
    };
    assert_eq!(
        wake(&pass(&working_pair(NOW - 700), &carry, NOW)),
        Some(NOW - 100 + 600)
    );
}

#[test_id(tlimokf)]
#[test]
fn it_takes_the_earliest_of_the_moments_that_lapse() {
    let mut s = working_pair(NOW - 100);
    s.beads.push(bead_in("d", "a", "IN_DELIVERY", NOW - 100));
    assert_eq!(wake(&first(&s)), Some(NOW + 500));
}
