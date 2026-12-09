use super::*;

const H: u64 = 3600;
const NOW: u64 = 10_000_000;

fn hold(kind: Kind, since: Option<u64>, detail: Option<&str>) -> Hold {
    Hold {
        bead: "sp-x".into(),
        kind,
        since,
        detail: detail.map(String::from),
        actor: Some("concierge".into()),
    }
}

fn mail(delivered_at: u64) -> AskMail {
    AskMail {
        delivered_at: Some(delivered_at),
        mailbox: "operator".into(),
    }
}

#[test_id(t943dzj)]
#[test]
fn a_wait_is_lifted_past_its_expiry_and_not_at_or_before_it() {
    let until = NOW - 10;
    let h = hold(
        Kind::Wait,
        Some(NOW - 5 * H),
        Some(&format!("snooze-until:{until}")),
    );
    assert_eq!(
        decide(NOW, &h, None, None),
        Some(Action::LiftWait { until })
    );
    let h = hold(
        Kind::Wait,
        Some(NOW - 5 * H),
        Some(&format!("snooze-until:{NOW}")),
    );
    assert_eq!(
        decide(NOW, &h, None, None),
        None,
        "expiry == now is not yet past"
    );
    let h = hold(
        Kind::Wait,
        Some(NOW - 5 * H),
        Some(&format!("snooze-until:{}", NOW + 1)),
    );
    assert_eq!(decide(NOW, &h, None, None), None);
}

#[test_id(t225zzh)]
#[test]
fn a_wait_with_no_timed_expiry_is_a_blocker_not_a_snooze() {
    assert_eq!(
        decide(
            NOW,
            &hold(Kind::Wait, Some(0), Some("blocked on sp-y")),
            None,
            None
        ),
        None
    );
    assert_eq!(
        decide(NOW, &hold(Kind::Wait, Some(0), None), None, None),
        None
    );
}

#[test_id(th2n5nh)]
#[test]
fn a_silent_ask_is_re_raised() {
    let h = hold(Kind::Ask, Some(NOW - 4 * 24 * H), Some("May I?"));
    assert_eq!(
        decide(NOW, &h, None, None),
        Some(Action::RaiseAsk),
        "no delivered question exists"
    );
}

#[test_id(tq6euj0)]
#[test]
fn a_re_raise_is_not_repeated_inside_the_resurface_window() {
    let h = hold(Kind::Ask, Some(0), Some("q"));
    assert_eq!(decide(NOW, &h, None, Some(NOW - H)), None);
    assert_eq!(
        decide(NOW, &h, None, Some(NOW - ASK_RESURFACE_SECS)),
        Some(Action::RaiseAsk)
    );
}

#[test_id(tauxehp)]
#[test]
fn a_delivered_ask_is_resurfaced_once_after_24h_and_not_before() {
    let h = hold(Kind::Ask, Some(0), Some("q"));
    let fresh = mail(NOW - ASK_RESURFACE_SECS + 1);
    assert_eq!(decide(NOW, &h, Some(&fresh), None), None);
    let stale = mail(NOW - ASK_RESURFACE_SECS);
    assert_eq!(
        decide(NOW, &h, Some(&stale), None),
        Some(Action::ResurfaceAsk {
            delivered_at: stale.delivered_at,
            mailbox: "operator".into()
        })
    );
    assert_eq!(
        decide(NOW, &h, Some(&stale), Some(NOW - H)),
        None,
        "already resurfaced for this delivery"
    );
}

#[test_id(tntqnhb)]
#[test]
fn an_undated_ask_is_resurfaced_at_once_and_once_per_hold() {
    let undated = AskMail {
        delivered_at: None,
        mailbox: "operator".into(),
    };
    let h = hold(Kind::Ask, Some(NOW - H), Some("q"));
    let wanted = Some(Action::ResurfaceAsk {
        delivered_at: None,
        mailbox: "operator".into(),
    });
    assert_eq!(decide(NOW, &h, Some(&undated), None), wanted);
    assert_eq!(decide(NOW, &h, Some(&undated), Some(NOW - H)), None);
    assert_eq!(
        decide(NOW, &h, Some(&undated), Some(NOW - 2 * H)),
        wanted,
        "a hold placed again is a new one"
    );
    assert_eq!(
        decide(NOW, &hold(Kind::Ask, None, None), Some(&undated), Some(NOW)),
        None
    );
}

#[test_id(trnvx1q)]
#[test]
fn a_poison_is_diagnosed_at_its_first_sighting_and_once_per_hold() {
    let at = |age: u64| hold(Kind::Poison, Some(NOW - age), None);
    let wanted = Some(Action::DiagnosePoison { no_verdict: None });
    assert_eq!(decide(NOW, &at(0), None, None), wanted);
    assert_eq!(decide(NOW, &at(24 * H), None, None), wanted);
    assert_eq!(
        decide(NOW, &at(24 * H), None, Some(NOW - H)),
        None,
        "once per hold"
    );
    assert_eq!(
        decide(NOW, &at(24 * H), None, Some(NOW - 25 * H)),
        wanted,
        "a hold placed again is a new one"
    );
    assert_eq!(
        decide(NOW, &hold(Kind::Poison, None, None), None, None),
        wanted
    );
    assert_eq!(
        decide(NOW, &hold(Kind::Poison, None, None), None, Some(NOW)),
        None
    );
}

#[test_id(t46s3z6)]
#[test]
fn a_manual_hold_is_reminded_past_72h_and_again_every_72h() {
    let at = |age: u64| {
        hold(
            Kind::Operator,
            Some(NOW - age),
            Some("until publishing resumes"),
        )
    };
    assert_eq!(decide(NOW, &at(MANUAL_REMIND_SECS - 1), None, None), None);
    assert_eq!(
        decide(NOW, &at(MANUAL_REMIND_SECS), None, None),
        Some(Action::RemindManual)
    );
    assert_eq!(
        decide(NOW, &at(10 * MANUAL_REMIND_SECS), None, Some(NOW - H)),
        None
    );
    assert_eq!(
        decide(
            NOW,
            &at(10 * MANUAL_REMIND_SECS),
            None,
            Some(NOW - MANUAL_REMIND_SECS)
        ),
        Some(Action::RemindManual)
    );
    assert_eq!(
        decide(NOW, &hold(Kind::Operator, None, None), None, None),
        None
    );
}

struct Fake {
    holds: Result<Vec<Hold>, String>,
    asks: Result<BTreeMap<String, AskMail>, String>,
    acts: Vec<(String, &'static str)>,
    fail: bool,
    exits: Vec<Exit>,
    diagnosis: Diagnosis,
    fallback: bool,
    asked: Vec<(String, Subject)>,
}

impl Fake {
    fn new(holds: Vec<Hold>) -> Fake {
        Fake {
            holds: Ok(holds),
            asks: Ok(BTreeMap::new()),
            acts: Vec::new(),
            fail: false,
            exits: Vec::new(),
            diagnosis: Diagnosis::Missing(NoVerdict {
                reason: "no session".into(),
                session: None,
            }),
            fallback: true,
            asked: Vec::new(),
        }
    }
}

impl Env for Fake {
    fn holds(&mut self) -> Result<Vec<Hold>, String> {
        self.holds.clone()
    }
    fn asks(&mut self) -> Result<BTreeMap<String, AskMail>, String> {
        self.asks.clone()
    }
    fn exits(&mut self, _bead: &str) -> Result<Vec<Exit>, String> {
        Ok(self.exits.clone())
    }
    fn act(&mut self, hold: &Hold, action: &Action) -> Result<(), String> {
        if self.fail {
            return Err("mail down".into());
        }
        self.acts.push((hold.bead.clone(), action.name()));
        Ok(())
    }
    fn diagnosis(&mut self, hold: &Hold, subject: &Subject) -> Diagnosis {
        self.asked.push((hold.bead.clone(), subject.clone()));
        self.diagnosis.clone()
    }
    fn fallback_allowed(&self) -> bool {
        self.fallback
    }
}

fn named(bead: &str, mut h: Hold) -> Hold {
    h.bead = bead.into();
    h
}

#[test_id(tq9mkz0)]
#[test]
fn the_sweep_visits_every_kind_and_acts_on_the_ones_at_threshold() {
    let mut env = Fake::new(vec![
        named(
            "w-due",
            hold(
                Kind::Wait,
                Some(0),
                Some(&format!("snooze-until:{}", NOW - 1)),
            ),
        ),
        named(
            "w-early",
            hold(
                Kind::Wait,
                Some(0),
                Some(&format!("snooze-until:{}", NOW + 60)),
            ),
        ),
        named("a-silent", hold(Kind::Ask, Some(0), Some("q"))),
        named("p-old", hold(Kind::Poison, Some(NOW - 2 * 24 * H), None)),
        named("p-new", hold(Kind::Poison, Some(NOW - H), None)),
        named(
            "m-old",
            hold(Kind::Operator, Some(NOW - 4 * 24 * H), Some("why")),
        ),
    ]);
    let mut state = SweepState::default();
    let report = sweep(NOW, &mut env, &mut state, false, Some(breaker())).unwrap();
    assert_eq!(report.visited, 6);
    let mut acts = env.acts.clone();
    acts.sort();
    assert_eq!(
        acts,
        vec![
            ("a-silent".to_string(), "raise-ask"),
            ("m-old".to_string(), "remind-manual"),
            ("p-new".to_string(), "diagnose-poison"),
            ("p-old".to_string(), "diagnose-poison"),
        ]
    );
    assert_eq!(state.last_pass, NOW);
}

#[test_id(t6p7xoe)]
#[test]
fn a_second_pass_does_not_repeat_what_the_first_did() {
    let mut env = Fake::new(vec![
        named("a-silent", hold(Kind::Ask, Some(0), Some("q"))),
        named("p-old", hold(Kind::Poison, Some(NOW - 2 * 24 * H), None)),
    ]);
    let mut state = SweepState::default();
    sweep(NOW, &mut env, &mut state, false, Some(breaker())).unwrap();
    env.acts.clear();
    let again = sweep(NOW + 600, &mut env, &mut state, false, Some(breaker())).unwrap();
    assert!(env.acts.is_empty(), "{:?}", env.acts);
    assert!(again.wanted.is_empty());
}

#[test_id(tm9bxtc)]
#[test]
fn a_failed_action_is_retried_and_stays_wanted() {
    let mut env = Fake::new(vec![named("a-silent", hold(Kind::Ask, Some(0), Some("q")))]);
    env.fail = true;
    let mut state = SweepState::default();
    let report = sweep(NOW, &mut env, &mut state, false, Some(breaker())).unwrap();
    assert!(matches!(report.taken[0].outcome, Outcome::Failed(_)));
    assert!(
        state.acted.is_empty(),
        "a failed step is not recorded as taken"
    );
    env.fail = false;
    sweep(NOW + 600, &mut env, &mut state, false, Some(breaker())).unwrap();
    assert_eq!(env.acts, vec![("a-silent".to_string(), "raise-ask")]);
}

#[test_id(t6oizo1)]
#[test]
fn unreadable_mailboxes_skip_asks_instead_of_raising_every_one() {
    let mut env = Fake::new(vec![
        named("a-1", hold(Kind::Ask, Some(0), Some("q"))),
        named("p-old", hold(Kind::Poison, Some(NOW - 2 * 24 * H), None)),
    ]);
    env.asks = Err("no mailbox".into());
    let mut state = SweepState::default();
    let report = sweep(NOW, &mut env, &mut state, false, Some(breaker())).unwrap();
    assert_eq!(report.skipped.len(), 1);
    assert_eq!(env.acts, vec![("p-old".to_string(), "diagnose-poison")]);
}

#[test_id(tzx8ama)]
#[test]
fn an_unreadable_store_fails_the_sweep_and_acts_on_nothing() {
    let mut env = Fake::new(vec![]);
    env.holds = Err("store down".into());
    assert!(sweep(
        NOW,
        &mut env,
        &mut SweepState::default(),
        false,
        Some(breaker())
    )
    .is_err());
    assert!(env.acts.is_empty());
}

#[test_id(t6tszas)]
#[test]
fn shadow_records_the_step_and_does_none_of_it() {
    let mut env = Fake::new(vec![named("a-silent", hold(Kind::Ask, Some(0), Some("q")))]);
    let mut state = SweepState::default();
    let report = sweep(NOW, &mut env, &mut state, true, Some(breaker())).unwrap();
    assert_eq!(report.taken[0].outcome, Outcome::Shadowed);
    assert!(env.acts.is_empty() && state.acted.is_empty());
}

#[test_id(tx0j1s5)]
#[test]
fn state_for_a_hold_that_is_gone_is_forgotten() {
    let mut state = SweepState::default();
    state.acted.insert("holds:sp-gone:poison".into(), 5);
    sweep(
        NOW,
        &mut Fake::new(vec![]),
        &mut state,
        false,
        Some(breaker()),
    )
    .unwrap();
    assert!(state.acted.is_empty());
}

#[test_id(t434e84)]
#[test]
fn state_round_trips_and_a_corrupt_file_is_empty() {
    let dir = testkit::TempDir::new("reconciler-engine-holds-state");
    let path = dir.join("holds.json");
    assert_eq!(load_state(&path), SweepState::default());
    let mut s = SweepState::default();
    s.acted.insert("holds:sp-x:ask".into(), 7);
    s.last_pass = 9;
    save_state(&path, &s).unwrap();
    assert_eq!(load_state(&path), s);
    std::fs::write(&path, "not json").unwrap();
    assert_eq!(load_state(&path), SweepState::default());
}

fn breaker() -> Breaker {
    Breaker::new(4, 180).unwrap()
}

fn exits_at(mins: &[u64]) -> Vec<Exit> {
    mins.iter()
        .map(|m| Exit {
            ended_at: NOW + m * 60,
            note: format!("exit at {m}"),
        })
        .collect()
}

#[test_id(t4sco9o)]
#[test]
fn the_breaker_trips_on_the_fourth_exit_and_not_the_third() {
    assert_eq!(breaker().tripped(&exits_at(&[0, 2, 4])), None);
    let four = exits_at(&[0, 2, 4, 6]);
    assert_eq!(breaker().tripped(&four), Some(four));
}

#[test_id(tcoabas)]
#[test]
fn four_exits_spread_over_more_than_the_window_do_not_trip() {
    assert_eq!(breaker().tripped(&exits_at(&[0, 60, 120, 181])), None);
    assert!(breaker().tripped(&exits_at(&[0, 60, 120, 180])).is_some());
}

#[test_id(t6uyp8g)]
#[test]
fn a_dense_run_inside_a_long_history_trips() {
    assert!(breaker()
        .tripped(&exits_at(&[0, 500, 1000, 1001, 1002, 1003]))
        .is_some());
}

#[test_id(tiob1v2)]
#[test]
fn a_breaker_with_no_claims_or_no_window_is_refused() {
    assert!(Breaker::new(0, 180).is_err() && Breaker::new(4, 0).is_err());
}

#[test_id(tzbtiv4)]
#[test]
fn a_tripped_wait_is_asked_about_even_when_its_snooze_has_expired() {
    let mut env = Fake::new(vec![hold(
        Kind::Wait,
        Some(NOW - 7200),
        Some("snooze-until:100 no-progress: stuck"),
    )]);
    env.exits = exits_at(&[0, 1, 2, 3]);
    let report = sweep(
        NOW,
        &mut env,
        &mut SweepState::default(),
        false,
        Some(breaker()),
    )
    .unwrap();
    assert_eq!(
        env.acts,
        vec![("sp-x".to_string(), "trip-breaker")],
        "{report:?}"
    );
}

#[test_id(t62rs8u)]
#[test]
fn an_untripped_wait_whose_snooze_has_expired_is_left_to_the_lift_row() {
    let mut env = Fake::new(vec![hold(
        Kind::Wait,
        Some(NOW - 7200),
        Some("snooze-until:100"),
    )]);
    env.exits = exits_at(&[0, 1, 2]);
    let report = sweep(
        NOW,
        &mut env,
        &mut SweepState::default(),
        false,
        Some(breaker()),
    )
    .unwrap();
    assert!(env.acts.is_empty(), "{:?}", env.acts);
    assert!(
        report.wanted.is_empty() && report.taken.is_empty(),
        "{report:?}"
    );
}

#[test_id(t7gcjt3)]
#[test]
fn an_unconfigured_breaker_refuses_to_lift_a_wait_but_still_sweeps_other_holds() {
    let mut env = Fake::new(vec![
        named(
            "w-due",
            hold(
                Kind::Wait,
                Some(0),
                Some(&format!("snooze-until:{}", NOW - 1)),
            ),
        ),
        named(
            "a-silent",
            hold(Kind::Ask, Some(NOW - 4 * 24 * H), Some("q")),
        ),
    ]);
    let report = sweep(NOW, &mut env, &mut SweepState::default(), false, None).unwrap();
    assert_eq!(
        env.acts,
        vec![("a-silent".to_string(), "raise-ask")],
        "{report:?}"
    );
    assert!(
        report
            .skipped
            .iter()
            .any(|n| n.contains("w-due") && n.contains("unconfigured")),
        "{report:?}"
    );
}

fn answer(kind: spira_config::hold_diagnosis::Kind) -> Answer {
    Answer {
        kind,
        detail: "the detail".into(),
        default: String::new(),
        diagnosis: "why".into(),
        evidence: "notes".into(),
    }
}

fn tripped_wait() -> Fake {
    let mut env = Fake::new(vec![hold(
        Kind::Wait,
        Some(NOW - 7200),
        Some("snooze-until:100 no-progress: stuck"),
    )]);
    env.exits = exits_at(&[0, 1, 2, 3]);
    env
}

#[test_id(tjfqbij)]
#[test]
fn a_trip_whose_session_has_not_answered_acts_on_nothing_and_a_session_just_started_is_reported() {
    let mut env = tripped_wait();
    env.diagnosis = Diagnosis::Started("sp-diag".into());
    let mut state = SweepState::default();
    let report = sweep(NOW, &mut env, &mut state, false, Some(breaker())).unwrap();
    assert!(
        env.acts.is_empty() && report.taken.is_empty() && state.acted.is_empty(),
        "{report:?}"
    );
    assert_eq!(
        report.started,
        vec![Started {
            key: "holds:sp-x:wait".into(),
            bead: "sp-x".into(),
            session: "sp-diag".into()
        }]
    );
    env.diagnosis = Diagnosis::Pending;
    let report = sweep(NOW + 600, &mut env, &mut state, false, Some(breaker())).unwrap();
    assert!(env.acts.is_empty() && report.started.is_empty() && state.acted.is_empty());
}

#[test_id(tvl9qv7)]
#[test]
fn an_answered_trip_executes_the_verdict_and_is_not_tripped_or_lifted_again() {
    let mut env = tripped_wait();
    env.diagnosis = Diagnosis::Answered(answer(spira_config::hold_diagnosis::Kind::Split));
    let mut state = SweepState::default();
    sweep(NOW + 1000, &mut env, &mut state, false, Some(breaker())).unwrap();
    assert_eq!(env.acts, vec![("sp-x".to_string(), "execute-split")]);
    env.acts.clear();
    env.asked.clear();
    sweep(NOW + 1600, &mut env, &mut state, false, Some(breaker())).unwrap();
    assert!(
        env.acts.is_empty() && env.asked.is_empty(),
        "{:?} {:?}",
        env.acts,
        env.asked
    );
    env.exits = exits_at(&[0, 1, 2, 3, 4, 5, 6, 7]);
    for e in &mut env.exits[4..] {
        e.ended_at += 10_000_000;
    }
    sweep(
        NOW + 20_000_000,
        &mut env,
        &mut state,
        false,
        Some(breaker()),
    )
    .unwrap();
    assert_eq!(
        env.asked.len(),
        1,
        "exits after the handled trip trip it anew"
    );
}

#[test_id(tped4nj)]
#[test]
fn a_poison_hold_is_given_to_the_agent_at_its_first_sighting() {
    let mut env = Fake::new(vec![hold(Kind::Poison, Some(NOW - 10), None)]);
    env.diagnosis = Diagnosis::Answered(answer(spira_config::hold_diagnosis::Kind::Harness));
    sweep(
        NOW,
        &mut env,
        &mut SweepState::default(),
        false,
        Some(breaker()),
    )
    .unwrap();
    assert_eq!(
        (env.asked[0].1.clone(), env.acts),
        (
            Subject::Poison,
            vec![("sp-x".to_string(), "execute-harness")]
        )
    );
}

#[test_id(t085c3n)]
#[test]
fn no_verdict_sends_todays_message_with_the_reason_and_records_the_fallback() {
    let mut env = Fake::new(vec![hold(Kind::Poison, Some(NOW - 10), None)]);
    let report = sweep(
        NOW,
        &mut env,
        &mut SweepState::default(),
        false,
        Some(breaker()),
    )
    .unwrap();
    assert_eq!(env.acts, vec![("sp-x".to_string(), "diagnose-poison")]);
    assert_eq!(
        report.fallbacks,
        vec![(
            "holds:sp-x:poison".to_string(),
            NoVerdict {
                reason: "no session".into(),
                session: None
            }
        )]
    );
}

#[test_id(t3bma5i)]
#[test]
fn with_the_fallback_off_no_verdict_is_a_fault_and_nothing_is_sent() {
    let mut env = tripped_wait();
    env.fallback = false;
    let mut state = SweepState::default();
    let report = sweep(NOW, &mut env, &mut state, false, Some(breaker())).unwrap();
    assert!(env.acts.is_empty() && state.acted.is_empty() && report.fallbacks.is_empty());
    assert_eq!(report.taken.len(), 1);
    assert!(
        matches!(&report.taken[0].outcome, Outcome::Failed(why) if why.contains("no session")),
        "{report:?}"
    );
    assert_eq!(report.taken[0].action.name(), "no-verdict-fault");
}

#[test_id(tqv7eh4)]
#[test]
fn a_shadowed_sweep_starts_no_session() {
    let mut env = tripped_wait();
    sweep(
        NOW,
        &mut env,
        &mut SweepState::default(),
        true,
        Some(breaker()),
    )
    .unwrap();
    assert!(env.asked.is_empty());
}

#[test_id(t4qd3zn)]
#[test]
fn the_next_act_time_is_the_first_second_decide_would_act() {
    let held = |kind, since| Hold {
        bead: "sp-a".into(),
        kind,
        since,
        detail: None,
        actor: None,
    };
    let ask = |delivered_at| AskMail {
        delivered_at,
        mailbox: "operator".into(),
    };
    let (h, now) = (3600, NOW);
    let cases = [
        (Kind::Ask, None, None, Some(now - h), Some(now + 23 * h)),
        (
            Kind::Ask,
            None,
            Some(ask(Some(now - h))),
            None,
            Some(now + 23 * h),
        ),
        (Kind::Ask, None, Some(ask(Some(now - h))), Some(now), None),
        (Kind::Ask, None, Some(ask(None)), Some(now), None),
        (
            Kind::Operator,
            Some(now - h),
            None,
            None,
            Some(now + 71 * h),
        ),
        (
            Kind::Operator,
            Some(now - 100 * h),
            None,
            Some(now - h),
            Some(now + 71 * h),
        ),
        (Kind::Operator, None, None, None, None),
        (Kind::Poison, Some(now - h), None, None, None),
        (Kind::Wait, Some(now - h), None, None, None),
    ];
    for (kind, since, mail, last, want) in cases {
        let hold = held(kind, since);
        let got = next_act_at(now, &hold, mail.as_ref(), last);
        assert_eq!(got, want, "{kind:?} since {since:?} {mail:?} last {last:?}");
        if let Some(at) = got {
            assert!(decide(at, &hold, mail.as_ref(), last).is_some());
            assert!(decide(at - 1, &hold, mail.as_ref(), last).is_none());
        }
    }
}
