use super::*;

const NOW: u64 = 100_000;
const NOW_MS: u64 = NOW * 1000;
const GRACE_S: u64 = 240;

fn cfg() -> Config {
    Config {
        period_s: 120,
        working_min: 2,
        submit_bound_s: 600,
        cut_bound_s: 900,
        pr_bound_s: 1200,
        gate_timeout_s: 300,
        certify_par: 2,
        deliver_bound_s: 1000,
        activate_bound_s: 1500,
        ask_bound_s: 700,
        release_repo: "rel".into(),
        ships_release: true,
        heartbeat_bound_s: 120,
        task_bound_s: 60,
        round_max_open: 2,
        releases: "fixture/releases".into(),
        repo_map: "fixture/map".into(),
        activation_bound_s: 90,
        run: "fixture/run".into(),
        grace_s: GRACE_S,
    }
}

fn bead(id: &str, state: &str, since: u64) -> Bead {
    Bead {
        id: id.into(),
        repo: "a".into(),
        state: state.into(),
        since,
        ..Default::default()
    }
}

/// A readable snapshot: `s1` SUBMITTED past the cut bound, and `dep` WORKING.
fn waiting() -> Snapshot {
    Snapshot {
        readable: true,
        horizon: NOW - 3_000,
        beads: vec![
            bead("s1", "SUBMITTED", NOW - 1_000),
            bead("dep", "WORKING", NOW - 100),
        ],
        ..Default::default()
    }
}

/// The facts a quiet world declares: no row blocked, no round open, no peer carry.
fn facts() -> Facts {
    Facts {
        reads: [
            (BLOCKED.to_string(), "[]".to_string()),
            (BATCHES.to_string(), "[]".to_string()),
        ]
        .into(),
        ..Facts::default()
    }
}

fn call(event: Event, facts: &Facts, carried: &Carry, now_ms: u64) -> Decision<Carry> {
    call_with(&cfg(), event, facts, carried, now_ms)
}

fn call_with(
    config: &Config,
    event: Event,
    facts: &Facts,
    carried: &Carry,
    now_ms: u64,
) -> Decision<Carry> {
    Decide::default().decide(&Input {
        event: &event,
        now_ms,
        facts: Ok(facts),
        delivered: &[],
        carried,
        config,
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

fn observed(snap: &Snapshot) -> Event {
    answered(
        OBSERVE,
        "{}",
        Outcome::Succeeded(serde_json::to_string(snap).unwrap()),
    )
}

fn published(d: &Decision<Carry>) -> Vec<String> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Publish(c) => Some(serde_json::to_string(c).unwrap()),
            _ => None,
        })
        .collect()
}

fn requested<'a>(d: &'a Decision<Carry>, name: &str) -> Vec<&'a Request> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Request(r) | Effect::Probe(r) if r.name == name => Some(r),
            _ => None,
        })
        .collect()
}

fn logged(d: &Decision<Carry>) -> String {
    requested(d, LOG_APPEND)
        .iter()
        .map(|r| r.input.clone())
        .collect()
}

#[test_id(tctl0wj)]
#[test]
fn an_unread_gate_placement_is_said_to_be_unread_and_published_and_never_shown_as_no_gate() {
    let mut snap = waiting();
    snap.gate_unread = Some("the gate back-off records".into());
    let d = call(observed(&snap), &facts(), &Carry::default(), NOW_MS);
    let (line, page) = (logged(&d), published(&d).join(" "));
    assert!(
        line.contains("gate placement not read (the gate back-off records had not answered): s1"),
        "{line}"
    );
    assert!(page.contains("oldest uncovered: s1"), "{page}");
    assert!(page.contains("(gate placement not read)"), "{page}");
    assert!(page.contains("gate placement of SUBMITTED beads not read"), "{page}");
    assert!(!page.contains("no gate queued") && !page.contains("BLIND"), "{page}");

    snap.gate_unread = None;
    let d = call(observed(&snap), &facts(), &Carry::default(), NOW_MS);
    let said = logged(&d) + &published(&d).join(" ");
    assert!(!said.contains("not read"), "{said}");
}

#[test_id(tfi9s3s)]
#[test]
fn an_unread_landed_ancestry_is_said_with_its_repo_and_beads_and_published() {
    let mut snap = waiting();
    let repo = snap.beads[0].repo.clone();
    snap.landed_unread = BTreeMap::from([(repo.clone(), format!("git on repo {repo} had not answered"))]);
    let d = call(observed(&snap), &facts(), &Carry::default(), NOW_MS);
    let (line, page) = (logged(&d), published(&d).join(" "));
    let said = format!("landed ancestry not read (git on repo {repo} had not answered): s1");
    assert!(line.contains(&said), "{line}");
    assert!(page.contains(&format!("landed ancestry of repo {repo} not read")), "{page}");
    assert!(!page.contains("BLIND"), "{page}");

    snap.landed_unread.clear();
    let d = call(observed(&snap), &facts(), &Carry::default(), NOW_MS);
    let said = logged(&d) + &published(&d).join(" ");
    assert!(!said.contains("not read"), "{said}");
}

#[test_id(tovbimh)]
#[test]
fn unread_release_landings_neither_raise_nor_clear_the_activation_stall() {
    let mut snap = Snapshot {
        readable: true,
        landed_after: BTreeMap::from([("rel".to_string(), NOW - 100_000)]),
        last: BTreeMap::from([("rel".to_string(), BTreeMap::new())]),
        ..Default::default()
    };
    let first = call(observed(&snap), &facts(), &Carry::default(), NOW_MS);
    let stall = "LANDED→ACTIVATED rel";
    assert!(first.carry.stalled.contains(stall), "{:?}", first.carry.stalled);

    snap.landed_after.clear();
    snap.landings_unread = Some("git on repo rel had not answered".into());
    let held = call(observed(&snap), &facts(), &first.carry, NOW_MS + 1_000);
    assert!(held.carry.stalled.contains(stall), "{:?}", held.carry.stalled);
    assert!(held.carry.conditions.iter().any(|c| c.line.contains("P0 STALL LANDED→ACTIVATED")));
    assert!(logged(&held).contains("release landings not read (git on repo rel had not answered)"));

    let none = call(observed(&snap), &facts(), &Carry::default(), NOW_MS);
    assert!(!none.carry.stalled.contains(stall), "{:?}", none.carry.stalled);

    snap.landings_unread = None;
    let cleared = call(observed(&snap), &facts(), &held.carry, NOW_MS + 2_000);
    assert!(!cleared.carry.stalled.contains(stall), "{:?}", cleared.carry.stalled);
}

#[test_id(t6iokql)]
#[test]
fn a_wake_asks_the_observe_for_the_audit_window_at_its_time_and_arms_no_wake_of_its_own() {
    let d = call(Event::Woke, &facts(), &Carry::default(), NOW_MS);
    let [observe] = &requested(&d, OBSERVE)[..] else {
        panic!("one observe: {:?}", d.effects);
    };
    let input: serde_json::Value = serde_json::from_str(&observe.input).unwrap();
    assert_eq!(input["window_s"], 2100);
    assert_eq!(input["release_repo"], "rel");
    assert_eq!(input["now"], NOW);
    assert_eq!(input["asked_at_ms"], NOW_MS);
    assert_eq!(d.next_wake_ms, None);
}

#[test_id(tsk0run)]
#[test]
fn a_wake_takes_the_newest_round_progress_it_was_delivered_as_the_delivery_owner() {
    let message = |beat: u64, detail: &str| {
        let payload = serde_json::json!({"progress": {"updated_at": beat, "detail": detail}});
        runtime::event::TopicChanged {
            topic: "round/a/b1".into(),
            payload: payload.to_string(),
        }
        .delivery()
    };
    let delivered = [
        message(50, "running"),
        message(70, "stalled: vm"),
        "topic:{}".into(),
    ];
    let d = Decide::default().decide(&Input {
        event: &Event::Woke,
        now_ms: NOW_MS,
        facts: Ok(&facts()),
        delivered: &delivered,
        carried: &Carry::default(),
        config: &cfg(),
    });
    assert_eq!(
        d.carry.round,
        Some(Owner {
            beat: Some(70),
            failed: Some("stalled: vm".into()),
        })
    );
}

#[test_id(towj30k)]
#[test]
fn an_observe_answer_with_a_bead_past_its_cut_bound_logs_and_publishes_the_stall_and_a_fresh_one_wakes_at_its_bound(
) {
    let d = call(observed(&waiting()), &facts(), &Carry::default(), NOW_MS);
    let page = published(&d).concat();
    assert!(
        page.contains("P0 STALL SUBMITTED→IN_DELIVERY (a)"),
        "{page}"
    );
    assert!(page.contains("oldest uncovered: s1"), "{page}");
    assert!(
        logged(&d).contains("[watch:transitions] WAIT"),
        "{}",
        logged(&d)
    );
    assert!(d.carry.stalled.contains("SUBMITTED→IN_DELIVERY a"));
    let mut fresh = waiting();
    fresh.beads[0].since = NOW - 100;
    let d = call(observed(&fresh), &facts(), &Carry::default(), NOW_MS);
    assert!(published(&d).is_empty());
    assert_eq!(d.next_wake_ms, Some((NOW - 100 + 900) * 1000));
}

#[test_id(twjxqt6)]
#[test]
fn a_peer_carry_showing_the_batcher_blocked_on_a_live_prerequisite_names_it_and_holds_no_stall() {
    let mut blocked = facts();
    blocked.carries.insert(
        BATCHER_LOCAL.into(),
        r#"{"repos":{"a":{"state":"idle","blocked":{"s1":"dep"}}}}"#.into(),
    );
    let d = call(observed(&waiting()), &blocked, &Carry::default(), NOW_MS);
    assert!(published(&d).is_empty(), "{:?}", published(&d));
    assert!(d.carry.stalled.is_empty());
    let line = logged(&d);
    assert!(line.contains("s1 waiting on dep (WORKING)"), "{line}");
}

#[test_id(t77k2hz)]
#[test]
fn a_forge_batcher_carry_naming_a_blocked_bead_holds_its_stall_too() {
    let mut blocked = facts();
    blocked.carries.insert(
        BATCHERS[1].into(),
        r#"{"repos":{"a":{"state":"idle","blocked":{"s1":"dep"}}}}"#.into(),
    );
    let d = call(observed(&waiting()), &blocked, &Carry::default(), NOW_MS);
    assert!(published(&d).is_empty(), "{:?}", published(&d));
    assert!(
        logged(&d).contains("s1 waiting on dep (WORKING)"),
        "{}",
        logged(&d)
    );
}

#[test_id(tzuxk8e)]
#[test]
fn a_declared_row_blocked_by_a_live_prerequisite_is_waiting_on_it_and_holds_no_stall() {
    let mut rows = facts();
    rows.reads.insert(
        BLOCKED.into(),
        r#"[{"bead_id":"s1","blocked_by":["dep"]}]"#.into(),
    );
    let d = call(observed(&waiting()), &rows, &Carry::default(), NOW_MS);
    assert!(published(&d).is_empty(), "{:?}", published(&d));
    assert!(logged(&d).contains("s1 waiting on dep (WORKING)"));
}

#[test_id(toz0gn4)]
#[test]
fn a_repo_with_every_round_slot_open_covers_the_cut_wait() {
    let mut rounds = facts();
    rounds.reads.insert(
        BATCHES.into(),
        r#"[{"repo":"a","state":"OPEN"},{"repo":"a","state":"CERTIFYING"},{"repo":"a","state":"LANDED"}]"#
            .into(),
    );
    let free = call(observed(&waiting()), &facts(), &Carry::default(), NOW_MS);
    assert_eq!(published(&free).len(), 1);
    let d = call(observed(&waiting()), &rounds, &Carry::default(), NOW_MS);
    assert!(published(&d).is_empty(), "{:?}", published(&d));
}

#[test_id(t1ffedz)]
#[test]
fn rows_that_cannot_be_read_are_blind_naming_the_list() {
    let d = Decide::default().decide(&Input {
        event: &observed(&waiting()),
        now_ms: NOW_MS,
        facts: Err("store down"),
        delivered: &[],
        carried: &Carry::default(),
        config: &cfg(),
    });
    let page = published(&d).concat();
    assert!(page.contains("P0 BLIND"), "{page}");
    assert!(page.contains("spira-lc list: store down"), "{page}");
}

#[test_id(tjy9fh8)]
#[test]
fn the_landing_carry_gives_a_pr_mode_bead_its_pull_request_read_and_a_red_one_pages() {
    let mut snap = waiting();
    snap.beads[0].pr = Some(PrWait::default());
    let mut landing = facts();
    landing.carries.insert(
        LANDING.into(),
        format!(
            r#"{{"prs":{{"s1":{{"number":7,"status":"red","since":{}}}}}}}"#,
            NOW - 10
        ),
    );
    let unobserved = published(&call(observed(&snap), &landing, &Carry::default(), NOW_MS)).concat();
    assert!(unobserved.contains("PR #7 red"), "{unobserved}");
    snap.landing_quiet_s = Some(5);
    let quiet = published(&call(observed(&snap), &landing, &Carry::default(), NOW_MS)).concat();
    assert!(!quiet.contains("PR #7"), "{quiet}");
    landing.carries.insert(
        LANDING.into(),
        format!(
            r#"{{"prs":{{"s1":{{"number":7,"status":"red","since":{}}}}}}}"#,
            NOW - 100_000
        ),
    );
    let page = published(&call(observed(&snap), &landing, &Carry::default(), NOW_MS)).concat();
    assert!(page.contains("PR #7 red"), "{page}");
    let unread = published(&call(observed(&snap), &facts(), &Carry::default(), NOW_MS)).concat();
    assert!(!unread.contains("PR #7"), "{unread}");
}

#[test_id(tgl8kej)]
#[test]
fn the_landing_carry_names_the_pull_request_a_pr_mode_bead_waits_behind() {
    let mut snap = waiting();
    snap.beads[0].pr = Some(PrWait::default());
    let mut landing = facts();
    landing.carries.insert(
        LANDING.into(),
        r#"{"waits":{"s1":{"number":9,"br":"spira/sp-x"}}}"#.into(),
    );
    let d = call(observed(&snap), &landing, &Carry::default(), NOW_MS);
    let said = format!("{}{}", published(&d).concat(), logged(&d));
    assert!(said.contains("PR #9"), "{said}");
    let unread = call(observed(&snap), &facts(), &Carry::default(), NOW_MS);
    let unsaid = format!("{}{}", published(&unread).concat(), logged(&unread));
    assert!(!unsaid.contains("PR #9"), "{unsaid}");
}

/// An observe that timed out, then what stood: the turn after `found` is read.
fn after_timeout(found: &Unanswered) -> Decision<Carry> {
    let asked = serde_json::json!({ "asked_at_ms": NOW_MS - 30_000 }).to_string();
    let timed_out = call(
        answered(
            OBSERVE,
            &asked,
            Outcome::TimedOut {
                lost_at_restart: false,
            },
        ),
        &facts(),
        &Carry::default(),
        NOW_MS,
    );
    let [unasked] = &requested(&timed_out, UNANSWERED)[..] else {
        panic!("the read of what stood: {:?}", timed_out.effects);
    };
    assert!(published(&timed_out).is_empty());
    let ask: Unasked = serde_json::from_str(&unasked.input).unwrap();
    assert_eq!((ask.asked_at_ms, ask.timed_out), (NOW_MS - 30_000, true));
    call(
        answered(
            UNANSWERED,
            &unasked.input,
            Outcome::Succeeded(serde_json::to_string(found).unwrap()),
        ),
        &facts(),
        &Carry::default(),
        NOW_MS + 5,
    )
}

#[test_id(td6xz2l)]
#[test]
fn a_turn_inside_an_activation_window_holds_no_stall_and_logs_the_restart() {
    let open = Some(("store read: dwell was open for 25.00 s".to_string(), true));
    let outside = after_timeout(&Unanswered {
        open: open.clone(),
        ..Default::default()
    });
    let page = published(&outside).concat();
    assert!(page.contains("P0 BLIND"), "{page}");
    assert!(
        page.contains("the observe timed out: store read: dwell"),
        "{page}"
    );
    let inside = after_timeout(&Unanswered {
        activation: Some(Activation {
            sha: "abcdef".into(),
            since: NOW - 10,
        }),
        open,
        ..Default::default()
    });
    assert!(published(&inside).is_empty(), "{:?}", published(&inside));
    assert!(inside.carry.conditions.is_empty());
    assert!(logged(&inside).contains("store restarting for activation of abcdef"));
    assert_eq!(inside.next_wake_ms, Some((NOW - 10 + 90 + 1) * 1000));
}

#[test_id(tbren8n)]
#[test]
fn a_turn_during_maintenance_holds_no_stall_and_logs_the_maintenance() {
    let maintenance = Maintenance {
        owner: "dolt-gc".into(),
        why: "compaction".into(),
        since: NOW - 60,
        pid: 7,
        owner_alive: true,
    };
    let down = Snapshot {
        maintenance: Some(maintenance.clone()),
        ..blind("spira-lc dwell: refused")
    };
    let d = call(observed(&down), &facts(), &Carry::default(), NOW_MS);
    assert!(published(&d).is_empty(), "{:?}", published(&d));
    assert!(d.carry.conditions.is_empty());
    assert!(logged(&d).contains("dolt-gc"), "{}", logged(&d));
    let orphaned = Snapshot {
        maintenance: Some(Maintenance {
            owner_alive: false,
            ..maintenance
        }),
        ..down
    };
    let d = call(observed(&orphaned), &facts(), &Carry::default(), NOW_MS);
    assert_eq!(published(&d).len(), 1);
}

#[test_id(tz38to3)]
#[test]
fn an_observe_that_failed_is_blind_without_blaming_the_store_once_what_stood_is_read() {
    let failed = call(
        answered(OBSERVE, "{}", Outcome::Failed("no runner".into())),
        &facts(),
        &Carry::default(),
        NOW_MS,
    );
    let [unasked] = &requested(&failed, UNANSWERED)[..] else {
        panic!("the read of what stood: {:?}", failed.effects);
    };
    let d = call(
        answered(UNANSWERED, &unasked.input, Outcome::Failed("gone".into())),
        &facts(),
        &Carry::default(),
        NOW_MS,
    );
    let page = published(&d).concat();
    assert!(
        page.contains("the lifecycle control store cannot be read (the observe failed: no runner)"),
        "{page}"
    );
}

#[test_id(t81vel7)]
#[test]
fn a_log_line_the_log_would_not_take_is_forgotten_so_the_next_pass_writes_it() {
    let first = call(observed(&waiting()), &facts(), &Carry::default(), NOW_MS);
    assert!(!first.carry.logged.is_empty());
    let refused = call(
        answered(LOG_APPEND, "line", Outcome::Failed("disk full".into())),
        &facts(),
        &first.carry,
        NOW_MS,
    );
    assert_eq!(refused.carry.logged, "");
    let again = call(
        observed(&waiting()),
        &facts(),
        &refused.carry,
        NOW_MS + 60_000,
    );
    assert_eq!(requested(&again, LOG_APPEND).len(), 1);
    let quiet = call(
        observed(&waiting()),
        &facts(),
        &first.carry,
        NOW_MS + 60_000,
    );
    assert!(requested(&quiet, LOG_APPEND).is_empty());
}

#[test_id(tygggpr)]
#[test]
fn it_declares_the_peer_carries_and_the_store_reads() {
    let d = Decide::default();
    let asks = d.declares();
    for task in [BATCHER_LOCAL, "batcher.forge", LANDING] {
        assert!(asks.contains(&Ask::carry(task)), "{task}");
    }
    let argv = |fact: &str| {
        asks.iter().find_map(|a| match a {
            Ask::Read { fact: f, argv } if f == fact => Some(argv.clone()),
            _ => None,
        })
    };
    let text = |words: &[&str]| {
        words
            .iter()
            .map(|w| decider::Arg::text(w))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        argv(BLOCKED),
        Some(text(&["list", "--state", "SUBMITTED,CERTIFIED"]))
    );
    assert_eq!(argv(BATCHES), Some(text(&["list", "--batches"])));
    let mut dwell = text(&["dwell", "--window"]);
    dwell.push(decider::Arg::carried("/dwell_window", "0")); // not a path: a JSON pointer into the carry
    dwell.push(decider::Arg::text("--landed-after"));
    dwell.push(decider::Arg::carried("/dwell_after", "0")); // not a path: a JSON pointer into the carry
    assert_eq!(argv(DWELL), Some(dwell));
}

#[test_id(t1d482e)]
#[test]
fn a_refused_bound_is_refused_by_its_key_and_good_values_configure() {
    let good: Vec<(&str, &str)> = KEYS
        .iter()
        .map(|k| match *k {
            "SPIRA_TRANSITIONS_TASK_BOUND" => (*k, "60"),
            "SPIRA_HOME_REPO_SHIPS_RELEASE" => (*k, "true"),
            "SPIRA_TRANSITIONS_RELEASE_REPO"
            | "SPIRA_RELEASES"
            | "SPIRA_REPO_MAP"
            | "SPIRA_RUN" => (*k, "x"),
            _ => (*k, "900"),
        })
        .collect();
    assert!(Decide::configure(&Values::of(good.clone())).is_ok());
    let bad: Vec<(&str, &str)> = good
        .into_iter()
        .map(|(k, v)| {
            (
                k,
                if k == "SPIRA_TRANSITIONS_CUT_BOUND" {
                    "soon"
                } else {
                    v
                },
            )
        })
        .collect();
    let why = Decide::configure(&Values::of(bad)).unwrap_err();
    assert!(why.contains("SPIRA_TRANSITIONS_CUT_BOUND"), "{why}");
}

#[test_id(tck490v)]
#[test]
fn a_landing_carry_reads_pull_request_status_by_its_snake_case_word() {
    let carry: LandingCarry = serde_json::from_str(
        r#"{"branches":{},"prs":{"sp-a":{"number":7,"status":"red","since":3}}}"#,
    )
    .unwrap();
    assert_eq!(carry.prs["sp-a"].status, PrStatus::Red);
    assert!(carry.waits.is_empty());
}

#[test_id(tmbad66)]
#[test]
fn a_landing_carry_reads_the_branches_that_wait_behind_another_pull_request() {
    let carry: LandingCarry =
        serde_json::from_str(r#"{"waits":{"sp-b":{"number":9,"br":"feat"}}}"#).unwrap();
    assert_eq!(
        carry.waits["sp-b"],
        Waits {
            number: 9,
            br: "feat".into()
        }
    );
    assert!(carry.prs.is_empty());
}

#[test_id(tqk9x00)]
#[test]
fn a_pull_request_status_names_each_state_in_snake_case_and_defaults_to_unread() {
    for (word, status) in [
        ("unread", PrStatus::Unread),
        ("running", PrStatus::Running),
        ("green", PrStatus::Green),
        ("red", PrStatus::Red),
        ("merged", PrStatus::Merged),
    ] {
        let back: PrStatus = serde_json::from_str(&format!("\"{word}\"")).unwrap();
        assert_eq!(back, status);
    }
    assert_eq!(PrRead::default().status, PrStatus::Unread);
}

mod decisions;

/// The dwell answer of a store holding `s1` SUBMITTED past the cut bound and `dep` WORKING.
fn dwell_answer() -> String {
    serde_json::json!({
        "beads": [
            {"id": "s1", "repo": "a", "state": "SUBMITTED", "since": NOW - 1_000},
            {"id": "dep", "repo": "a", "state": "WORKING", "since": NOW - 100},
        ],
        "horizon": NOW - 3_000,
        "last": {},
        "landed_after": {},
    })
    .to_string()
}

/// The facts a quiet world declares, with the dwell it fetched.
fn facts_with_dwell() -> Facts {
    let mut f = facts();
    f.reads.insert(DWELL.to_string(), dwell_answer());
    f
}

/// What the observe answers when it hands the decider no beads: the release records' `--landed-after` only.
fn marks_only(after: u64) -> Snapshot {
    Snapshot {
        readable: true,
        dwell_after: Some(after),
        ..Default::default()
    }
}

fn no_effect_of_judging(d: &Decision<Carry>) {
    assert!(published(d).is_empty(), "{:?}", d.effects);
    assert!(requested(d, LOG_APPEND).is_empty(), "{:?}", d.effects);
    assert!(
        d.effects.iter().all(|e| matches!(e, Effect::CarryUnjournaled)),
        "{:?}",
        d.effects
    );
}

#[test_id(tej30mz)]
#[test]
fn a_dwell_asked_with_another_landed_after_than_the_release_records_give_judges_nothing_and_the_next_rests_on_theirs(
) {
    let carried = Carry {
        dwell_window: cfg().window_s(),
        dwell_after: 5,
        ..Carry::default()
    };
    let stale = call(
        observed(&marks_only(9)),
        &facts_with_dwell(),
        &carried,
        NOW_MS,
    );
    no_effect_of_judging(&stale);
    assert_eq!(
        (stale.carry.dwell_window, stale.carry.dwell_after),
        (cfg().window_s(), 9)
    );
    assert_eq!(stale.next_wake_ms, Some(NOW_MS));
    let fresh = call(
        observed(&marks_only(9)),
        &facts_with_dwell(),
        &stale.carry,
        NOW_MS,
    );
    let page = published(&fresh).concat();
    assert!(
        page.contains("P0 STALL SUBMITTED→IN_DELIVERY (a)"),
        "{page}"
    );
}

#[test_id(tl6y3n6)]
#[test]
fn the_first_turn_after_boot_asks_a_dwell_with_no_window_so_it_judges_nothing_until_the_configured_one_is_carried(
) {
    let boot = Carry::default();
    let stale = call(
        observed(&marks_only(0)),
        &facts_with_dwell(),
        &boot,
        NOW_MS,
    );
    no_effect_of_judging(&stale);
    assert_eq!(stale.carry.dwell_window, cfg().window_s());
    assert_eq!(stale.next_wake_ms, Some(NOW_MS));
    let judged = call(
        observed(&marks_only(0)),
        &facts_with_dwell(),
        &stale.carry,
        NOW_MS,
    );
    assert!(
        published(&judged).concat().contains("P0 STALL"),
        "{:?}",
        judged.effects
    );
}

#[test_id(t4tztqz)]
#[test]
fn a_dwell_that_could_not_be_read_at_the_right_window_is_blind_naming_it() {
    let carried = Carry {
        dwell_window: cfg().window_s(),
        ..Carry::default()
    };
    let d = call(observed(&marks_only(0)), &facts(), &carried, NOW_MS);
    let page = published(&d).concat();
    assert!(page.contains("spira-lc dwell:"), "{page}");
}

#[test_id(ta6kk6x)]
#[test]
fn the_observes_marks_follow_a_bead_only_while_its_tip_is_the_one_the_dwell_names() {
    let dwell = |tip_a: &str| {
        serde_json::json!({
            "beads": [
                {"id": "a", "repo": "a", "state": "SUBMITTED", "since": NOW - 1_000, "tip": tip_a},
                {"id": "new", "repo": "a", "state": "SUBMITTED", "since": NOW - 1_000, "tip": "t9"},
            ],
            "horizon": NOW - 3_000,
            "last": {},
        })
    };
    let mut marked = marks_only(0);
    marked.beads = vec![Bead {
        id: "a".into(),
        repo: "a".into(),
        state: "SUBMITTED".into(),
        tip: Some("t1".into()),
        landed: true,
        gate: Some(Gating::Queued),
        ..Default::default()
    }];
    let same = with_dwell(marked.clone(), &dwell("t1")).unwrap();
    assert!(same.beads[0].landed && same.beads[0].gate == Some(Gating::Queued));
    let moved = with_dwell(marked.clone(), &dwell("t2")).unwrap();
    assert!(!moved.beads[0].landed && moved.beads[0].gate.is_none());
    assert!(!same.beads[1].landed && same.beads[1].gate.is_none());
    let d = call(
        observed(&marked),
        &{
            let mut f = facts();
            f.reads.insert(DWELL.into(), dwell("t1").to_string());
            f
        },
        &Carry {
            dwell_window: cfg().window_s(),
            ..Carry::default()
        },
        NOW_MS,
    );
    assert!(
        !published(&d).concat().contains("a SUBMITTED"),
        "a landed bead is not a stall: {:?}",
        d.effects
    );
}

mod marks {
    use super::*;

    fn waiting_bead(id: &str, repo: &str, state: &str) -> Bead {
        Bead { id: id.into(), repo: repo.into(), state: state.into(), since: 1, ..Default::default() }
    }

    fn snapshot(beads: Vec<Bead>) -> Snapshot {
        Snapshot { readable: true, horizon: 90_000, beads, ..Default::default() }
    }

    fn landing(at: i64, commit: &str) -> serde_json::Value {
        serde_json::json!({"at": at, "commit": commit})
    }

    #[test_id(t3e3yd6)]
    #[test]
    fn a_task_owners_beat_is_now_less_how_far_past_due_it_is() {
        assert_eq!(task_owner(Some(30), 100), Owner { beat: Some(70), failed: None });
        assert_eq!(task_owner(Some(500), 100).beat, Some(0));
        assert_eq!(task_owner(None, 100), Owner::default());
    }

    #[test_id(tqp55x7)]
    #[test]
    fn a_standing_pause_makes_the_cut_owner_fail_naming_the_reason_and_each_repo_has_its_own_owner() {
        let owner = pace_owner(Some(9), Some("  disk full \n"));
        assert_eq!(owner.failed.as_deref(), Some("paused: disk full"));
        assert_eq!(pace_owner(Some(9), None).failed, None);
        let owners =
            pace_owners_of(&[("a".into(), None), ("b".into(), Some("x".into()))], Some(4));
        assert_eq!(owners[0].0, "SUBMITTED→IN_DELIVERY a");
        assert_eq!(owners[0].1.beat, Some(4));
        assert_eq!(owners[1].1.failed.as_deref(), Some("paused: x"));
    }

    #[test_id(t7aklx2)]
    #[test]
    fn only_a_waiting_bead_whose_tip_is_on_the_landing_ref_is_marked_landed() {
        let mut s = snapshot(vec![
            waiting_bead("a", "r", "SUBMITTED"),
            waiting_bead("b", "r", "CERTIFIED"),
            waiting_bead("c", "r", "SUBMITTED"),
            waiting_bead("d", "r", "WORKING"),
        ]);
        for (b, tip) in s.beads.iter_mut().zip(["t1", "t2", "t3", "t4"]) {
            b.tip = Some(tip.into());
        }
        mark_landed(&mut s, &|_, tip| match tip {
            "t1" => Ok(true),
            "t2" => Ok(false),
            "t3" => Err("no git".into()),
            _ => Ok(true),
        });
        let landed: Vec<bool> = s.beads.iter().map(|b| b.landed).collect();
        assert_eq!(landed, [true, false, false, false]);
    }

    #[test_id(tvpsmrr)]
    #[test]
    fn a_submitted_bead_takes_its_gate_else_its_tips_backoff_and_no_other_state_takes_either() {
        let mut s = snapshot(vec![
            waiting_bead("a", "r", "SUBMITTED"),
            waiting_bead("b", "r", "SUBMITTED"),
            waiting_bead("c", "r", "SUBMITTED"),
            waiting_bead("d", "r", "CERTIFIED"),
        ]);
        s.beads[1].tip = Some("tb".into());
        let gates = BTreeMap::from([
            ("a".to_string(), Gating::Queued),
            ("d".to_string(), Gating::Queued),
        ]);
        mark_gated(&mut s, &gates, &[("tb".into(), 77)]);
        let gated: Vec<Option<Gating>> = s.beads.iter().map(|b| b.gate.clone()).collect();
        assert_eq!(gated, [Some(Gating::Queued), Some(Gating::BackingOff { until: 77 }), None, None]);
    }

    #[test_id(t4h7plu)]
    #[test]
    fn a_pull_request_repos_waiting_beads_are_marked_and_filled_with_what_the_landing_carry_read() {
        let mut s = snapshot(vec![
            waiting_bead("a", "pr", "SUBMITTED"),
            waiting_bead("b", "plain", "SUBMITTED"),
            waiting_bead("c", "pr", "WORKING"),
        ]);
        mark_prs(&mut s, &|repo| repo == "pr");
        assert!(s.beads[0].pr.is_some() && s.beads[1].pr.is_none() && s.beads[2].pr.is_none());
        let read = PrRead { number: 2, status: PrStatus::Green, since: 9 };
        fill_prs(&mut s, &BTreeMap::from([("a".to_string(), read)]), &BTreeMap::new());
        assert_eq!(s.beads[0].pr.as_ref().unwrap().read, Some(read));
        assert!(s.beads[1].pr.is_none());
    }

    #[test_id(tfjjmk2)]
    #[test]
    fn a_dwell_answer_becomes_a_snapshot_with_a_deliver_tabled_as_a_cut_and_a_part_missing_is_refused_naming_it(
    ) {
        let dwell = serde_json::json!({
            "beads": [{"id": "b", "repo": "r", "state": "READY", "since": 5}],
            "horizon": 7,
            "last": {"r": {"Deliver": 40, "Claim": -3, "Submit": null}}
        });
        let s = snapshot_of(&dwell, Some(9), BTreeMap::new()).unwrap();
        assert!(s.readable && s.horizon == 7 && s.activated_at == Some(9));
        assert_eq!(s.last["r"]["Cut"], 40);
        assert_eq!(s.last["r"]["Claim"], 0);
        assert!(!s.last["r"].contains_key("Submit"));
        for (answer, named) in [
            (serde_json::json!({"horizon": 1, "last": {}}), "no beads"),
            (serde_json::json!({"beads": [], "last": {}}), "no horizon"),
            (serde_json::json!({"beads": [], "horizon": 1}), "no last"),
            (serde_json::json!({"beads": [{"id": 3}], "horizon": 1, "last": {}}), "unparsed"),
        ] {
            let why = snapshot_of(&answer, None, BTreeMap::new()).unwrap_err();
            assert!(why.contains(named), "{why}");
        }
    }

    #[test_id(tl0yqpr)]
    #[test]
    fn activation_is_owed_from_the_oldest_landing_no_release_in_effect_contains() {
        let in_effect = vec!["rel1".to_string()];
        let landed = [landing(10, "old"), landing(20, "new")];
        let only_old: Ancestor = &|c, _| Ok(c == "old");
        assert_eq!(oldest_unreleased(&landed, &in_effect, None, only_old), Some(20));
        let newest: Ancestor = &|c, _| Ok(c == "new");
        assert_eq!(oldest_unreleased(&landed, &in_effect, None, newest), None);
        let untestable: Ancestor = &|_, _| Err("no git".into());
        assert_eq!(oldest_unreleased(&[landing(10, "c")], &in_effect, Some(99), untestable), Some(10));
    }

    #[test_id(to0k0rt)]
    #[test]
    fn with_no_release_in_effect_or_no_commit_a_landing_is_judged_by_the_recorded_activation() {
        let anc: Ancestor = &|_, _| Ok(true);
        let landed = [landing(10, ""), landing(30, "")];
        assert_eq!(oldest_unreleased(&landed, &["r".into()], Some(20), anc), Some(30));
        assert_eq!(oldest_unreleased(&landed, &[], Some(5), anc), Some(10));
        assert_eq!(oldest_unreleased(&landed, &[], None, anc), Some(10));
        assert_eq!(oldest_unreleased(&landed, &[], Some(30), anc), None);
    }

    #[test_id(t9eb6hb)]
    #[test]
    fn a_landing_with_no_commit_among_commit_bearing_ones_is_judged_by_the_recorded_activation() {
        let in_effect = vec!["rel".to_string()];
        let landed = [landing(10, "c1"), landing(20, ""), landing(30, "c3")];
        let all: Ancestor = &|_, _| Ok(true);
        assert_eq!(oldest_unreleased(&landed, &in_effect, Some(25), all), None);
        assert_eq!(oldest_unreleased(&landed, &in_effect, Some(15), all), Some(20));
        assert_eq!(oldest_unreleased(&landed, &in_effect, None, all), Some(20));
    }

    #[test_id(t0mjfui)]
    #[test]
    fn phases_name_their_part_and_only_the_store_reads_blame_the_store() {
        assert!(part_of("blocked", "").1 && part_of("open_rounds", "").1);
        assert!(!part_of("scheduler", "").1);
        assert_eq!(part_of("mark_landed", "r"), ("landed ancestry (git on repo r)".to_string(), false));
        assert_eq!(part_of("mark_landed", "").0, "landed ancestry (git)");
        assert_eq!(part_of("mark_gated.backoffs", ""), ("the gate back-off records".to_string(), false));
        assert_eq!(part_of("whatever", "").0, "the observe's own start");
    }
}

const GRACE_END_MS: u64 = NOW_MS + GRACE_S * 1000;

/// The turns of one observe that timed out at `at_ms` with `open` the phase it was in: the
/// timeout, then the read of what stood.
fn timed_out_at(carry: &Carry, at_ms: u64, open: (&str, bool)) -> [Decision<Carry>; 2] {
    let timed_out = call(
        answered(
            OBSERVE,
            "{}",
            Outcome::TimedOut {
                lost_at_restart: false,
            },
        ),
        &facts(),
        carry,
        at_ms,
    );
    let [unasked] = &requested(&timed_out, UNANSWERED)[..] else {
        panic!("the read of what stood: {:?}", timed_out.effects);
    };
    let found = Unanswered {
        open: Some((open.0.to_string(), open.1)),
        ..Default::default()
    };
    let read = call(
        answered(
            UNANSWERED,
            &unasked.input,
            Outcome::Succeeded(serde_json::to_string(&found).unwrap()),
        ),
        &facts(),
        &timed_out.carry,
        at_ms,
    );
    [timed_out, read]
}

const START_PHASE: (&str, bool) = ("the observe's own start had not answered", false);

fn pages(turns: &[Decision<Carry>]) -> String {
    turns.iter().flat_map(published).collect()
}

#[test_id(twtn4bd)]
#[test]
fn one_timed_out_observe_followed_by_a_good_one_publishes_nothing() {
    let [timed_out, read] = timed_out_at(&Carry::default(), NOW_MS, START_PHASE);
    assert!(logged(&read).contains("WAIT BLIND: the observe timed out"), "{}", logged(&read));
    let good = Snapshot {
        readable: true,
        ..Default::default()
    };
    let answered = call(observed(&good), &facts(), &read.carry, NOW_MS + 60_000);
    assert_eq!(pages(&[timed_out, read, answered]), "");
}

#[test_id(t4ktu0f)]
#[test]
fn observes_that_keep_timing_out_are_blind_once_on_the_first_turn_past_the_grace() {
    let mut carry = Carry::default();
    let mut said = vec![];
    for at_ms in [NOW_MS, NOW_MS + 100_000, GRACE_END_MS - 1, GRACE_END_MS, GRACE_END_MS + 100_000] {
        let turns = timed_out_at(&carry, at_ms, START_PHASE);
        said.extend(turns.iter().flat_map(published).map(|p| (at_ms, p)));
        if at_ms < GRACE_END_MS {
            assert_eq!(turns[1].next_wake_ms, Some(GRACE_END_MS), "at {at_ms}");
        } else {
            assert_ne!(turns[1].next_wake_ms, Some(GRACE_END_MS), "a passed deadline is not re-armed");
        }
        carry = turns[1].carry.clone();
    }
    let [(at, page)] = &said[..] else {
        panic!("BLIND once: {said:?}");
    };
    assert_eq!(*at, GRACE_END_MS);
    assert!(page.contains("P0 BLIND: the observe could not finish (the observe timed out: the observe's own start"), "{page}");
    assert!(page.contains("this is not an all-clear"), "{page}");
}

#[test_id(tmn2kdd)]
#[test]
fn the_wake_at_the_graces_end_survives_turns_that_read_nothing() {
    let [timed_out, read] = timed_out_at(&Carry::default(), NOW_MS, START_PHASE);
    assert_eq!(read.next_wake_ms, Some(GRACE_END_MS));
    let woke = call(Event::Woke, &facts(), &read.carry, NOW_MS + 1_000);
    assert_eq!(woke.next_wake_ms, Some(GRACE_END_MS));
    let again = call(
        answered(OBSERVE, "{}", Outcome::TimedOut { lost_at_restart: false }),
        &facts(),
        &woke.carry,
        NOW_MS + 30_000,
    );
    assert_eq!(again.next_wake_ms, Some(GRACE_END_MS));
    let logged_late = call(
        answered(LOG_APPEND, "{}", Outcome::Succeeded(String::new())),
        &facts(),
        &again.carry,
        NOW_MS + 31_000,
    );
    assert_eq!(logged_late.next_wake_ms, Some(GRACE_END_MS));
    assert_eq!(pages(&[timed_out, read, woke, again, logged_late]), "");
}

#[test_id(t6i8qlz)]
#[test]
fn an_observe_the_worker_cut_itself_waits_the_grace_like_a_timeout() {
    let cut = Snapshot {
        not_store: true,
        ..blind("the observe's own start had not answered in its bound of 25 s")
    };
    let one = call(observed(&cut), &facts(), &Carry::default(), NOW_MS);
    assert_eq!(published(&one), Vec::<String>::new());
    assert_eq!(one.next_wake_ms, Some(GRACE_END_MS));
    let two = call(observed(&cut), &facts(), &one.carry, GRACE_END_MS);
    assert!(published(&two).concat().contains("the observe could not finish"), "{:?}", two.effects);
}

#[test_id(t7gwmbi)]
#[test]
fn an_observe_that_answers_ends_the_run_so_the_next_cut_waits_the_whole_grace() {
    let [_, read] = timed_out_at(&Carry::default(), NOW_MS, START_PHASE);
    for dwell_after in [None, Some(7)] {
        let good = Snapshot {
            readable: true,
            dwell_after,
            ..Default::default()
        };
        let answered = call(observed(&good), &facts(), &read.carry, NOW_MS + 60_000);
        let [_, again] = timed_out_at(&answered.carry, GRACE_END_MS, START_PHASE);
        assert_eq!(published(&again), Vec::<String>::new(), "{dwell_after:?}");
        assert_eq!(again.next_wake_ms, Some(GRACE_END_MS + GRACE_S * 1000));
    }
}

#[test_id(tyjvqgq)]
#[test]
fn a_timed_out_store_read_is_blind_on_its_first_turn() {
    let [_, read] = timed_out_at(&Carry::default(), NOW_MS, ("store read: dwell was open", true));
    let page = published(&read).concat();
    assert!(page.contains("P0 BLIND: the lifecycle control store cannot be read"), "{page}");
}

#[test_id(tixezj4)]
#[test]
fn a_config_with_no_reconciler_grace_is_refused_by_name() {
    let given: Vec<(&str, &str)> = KEYS
        .iter()
        .filter(|k| **k != "SPIRA_RECONCILER_GRACE_SECS")
        .map(|k| match *k {
            "SPIRA_TRANSITIONS_TASK_BOUND" => (*k, "60"),
            "SPIRA_HOME_REPO_SHIPS_RELEASE" => (*k, "true"),
            _ => (*k, "900"),
        })
        .collect();
    assert!(KEYS.contains(&"SPIRA_RECONCILER_GRACE_SECS"));
    let why = Decide::configure(&Values::of(given)).unwrap_err();
    assert!(why.contains("SPIRA_RECONCILER_GRACE_SECS"), "{why}");
}

#[test_id(thkfsbp)]
#[test]
fn an_observe_that_answers_unreadable_ends_the_run_too() {
    let [_, read] = timed_out_at(&Carry::default(), NOW_MS, START_PHASE);
    let restarting = Snapshot {
        activation: Some(Activation {
            sha: "abcdef".into(),
            since: NOW,
        }),
        ..blind("spira-lc dwell: refused")
    };
    let answered = call(observed(&restarting), &facts(), &read.carry, NOW_MS + 60_000);
    let [_, again] = timed_out_at(&answered.carry, GRACE_END_MS, START_PHASE);
    assert_eq!(published(&again), Vec::<String>::new());
    assert_eq!(again.next_wake_ms, Some(GRACE_END_MS + GRACE_S * 1000));
}
