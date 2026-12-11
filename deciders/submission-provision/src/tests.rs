use super::*;
use decider::{Asked, Facts};

const NOW: u64 = 1_800_000_000_000;

fn full_plan() -> Plan {
    Plan {
        port: "587".into(),
        addr: "100.64.0.9".into(),
        cert: "c.pem".into(),
        key: "k.pem".into(),
        password_file: "pw".into(),
        from: "f@x".into(),
        user: "u".into(),
        rcpt_domain: "x".into(),
        users_file: "users".into(),
        unit: "submission".into(),
    }
}

fn snap() -> Snapshot {
    Snapshot {
        plan: full_plan(),
        tailnet_ip: Some("100.64.0.9".into()),
        dns_name: Some("host.ts.net".into()),
        cert_days: Some(60),
        iface: Some("tailscale0".into()),
        day: "2026-12-09".into(),
        ..Snapshot::default()
    }
}

fn turn(carry: &Carry, event: Event) -> Decision<Carry> {
    let facts = Facts::default();
    Decide::default().decide(&Input {
        event: &event,
        now_ms: NOW,
        facts: Ok(&facts),
        delivered: &[],
        carried: carry,
        config: &true,
    })
}

fn answer(carry: &Carry, name: &str, input: &str, outcome: Outcome) -> Decision<Carry> {
    turn(
        carry,
        Event::Answered {
            asked: Asked {
                name: name.into(),
                input: input.into(),
            },
            outcome,
        },
    )
}

fn observed(carry: &Carry, s: &Snapshot) -> Decision<Carry> {
    answer(carry, OBSERVE, "", Outcome::Succeeded(json(s)))
}

fn requests(d: &Decision<Carry>) -> Vec<&Request> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Request(r) => Some(r),
            _ => None,
        })
        .collect()
}

fn names(d: &Decision<Carry>) -> Vec<&str> {
    requests(d).iter().map(|r| r.name.as_str()).collect()
}

fn published(d: &Decision<Carry>) -> Vec<&Change> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Publish(c) => Some(c),
            _ => None,
        })
        .collect()
}

fn state(state: State) -> Carry {
    Carry {
        state,
        ..Carry::default()
    }
}

fn failures() -> [Outcome; 2] {
    [
        Outcome::Failed("no".into()),
        Outcome::TimedOut {
            lost_at_restart: false,
        },
    ]
}

#[test_id(t5tyxpd)]
#[test]
fn a_wake_asks_the_observe_and_carries_what_was_published_when_anything_was() {
    let d = turn(&Carry::default(), Event::Woke);
    let [Effect::Probe(p)] = d.effects.as_slice() else {
        panic!("{:?}", d.effects)
    };
    assert_eq!((p.name.as_str(), p.deadline_ms), (OBSERVE, 30_000));
    assert!(!p.input.contains("prefix"), "{}", p.input);
    let mut held = Carry::default();
    held.watch.pass(
        NAME,
        vec![Standing {
            id: "x".into(),
            subject: "all".into(),
            line: "P1 down".into(),
        }],
        1,
    );
    let d = turn(&held, Event::Woke);
    let [Effect::Probe(p)] = d.effects.as_slice() else {
        panic!("{:?}", d.effects)
    };
    assert!(
        p.input.contains("watch/submission-provision"),
        "{}",
        p.input
    );
}

#[test_id(td94yu9)]
#[test]
fn with_the_tailnet_down_nothing_is_provisioned_and_the_condition_is_held_in_place_of_the_rest() {
    let s = Snapshot {
        tailnet_ip: None,
        ..snap()
    };
    let d = observed(&Carry::default(), &s);
    assert!(requests(&d).is_empty());
    assert_eq!(d.carry.state, State::Idle);
    let held = observed_standing(&Watching::default(), &s);
    assert_eq!(held.len(), 1);
    assert!(held[0].id.starts_with(TAILSCALE));
    assert_eq!(published(&d).len(), 1);
}

#[test_id(t3i56it)]
#[test]
fn a_missing_certificate_is_renewed_first_under_a_key_naming_the_host_and_day() {
    let s = Snapshot {
        cert_days: None,
        ..snap()
    };
    let d = observed(&Carry::default(), &s);
    assert_eq!(names(&d), [CERT_RENEW]);
    assert_eq!(requests(&d)[0].key, "cert/host.ts.net/2026-12-09");
    assert_eq!(requests(&d)[0].deadline_ms, 120_000);
    assert_eq!(d.carry.state, State::Renewing);
}

#[test_id(t3xe3b7)]
#[test]
fn a_certificate_under_the_renew_window_is_renewed_and_one_at_the_window_is_not() {
    let near = Snapshot {
        cert_days: Some(RENEW_DAYS - 1),
        ..snap()
    };
    assert_eq!(names(&observed(&Carry::default(), &near)), [CERT_RENEW]);
    let ok = Snapshot {
        cert_days: Some(RENEW_DAYS),
        ..snap()
    };
    assert!(requests(&observed(&Carry::default(), &ok)).is_empty());
    assert!(renew_due(false, Some(90)) && renew_due(true, None) && !renew_due(true, Some(30)));
}

#[test_id(td3nogy)]
#[test]
fn a_certificate_cannot_be_renewed_without_a_dns_name_so_the_pass_goes_on_to_the_rest() {
    let s = Snapshot {
        cert_days: Some(1),
        dns_name: None,
        ..snap()
    };
    assert!(requests(&observed(&Carry::default(), &s)).is_empty());
}

#[test_id(tuyz2j1)]
#[test]
fn each_empty_config_value_is_set_to_its_default_and_a_set_one_is_left() {
    let mut s = snap();
    s.plan.cert = String::new();
    s.plan.from = String::new();
    let d = observed(&Carry::default(), &s);
    assert_eq!(names(&d), [CONFIG_SET, CONFIG_SET]);
    let sent: Vec<ConfigSet> = requests(&d)
        .iter()
        .map(|r| serde_json::from_str(&r.input).unwrap())
        .collect();
    assert_eq!(
        sent.iter().map(|c| c.key.as_str()).collect::<Vec<_>>(),
        ["spira.submission_cert", "spira.submission_from"]
    );
    assert_eq!(requests(&d)[1].key, "spira.submission_from=u@x");
    assert_eq!(sent[0].value, "~/.config/spira/submission/cert.pem");
    assert_eq!(requests(&d)[0].deadline_ms, 10_000);
    assert_eq!(d.carry.state, State::Setting);
    assert_eq!(d.carry.pending.len(), 2);
}

#[test_id(t34etdv)]
#[test]
fn an_empty_addr_is_set_to_the_tailnet_address() {
    let mut s = snap();
    s.plan.addr = String::new();
    let d = observed(&Carry::default(), &s);
    assert_eq!(requests(&d)[0].key, "spira.submission_addr=100.64.0.9");
}

#[test_id(t4smndt)]
#[test]
fn values_are_not_set_before_a_certificate_exists() {
    let mut s = snap();
    s.plan.cert = String::new();
    s.dns_name = None;
    s.cert_days = None;
    assert!(requests(&observed(&Carry::default(), &s)).is_empty());
}

#[test_id(teqrps3)]
#[test]
fn a_drifted_missing_or_wrong_mode_password_is_written_and_an_ok_or_sourceless_one_is_not() {
    for (password, writes) in [
        (Password::Drifted, true),
        (Password::Missing, true),
        (Password::Mode, true),
        (Password::Ok, false),
        (Password::NoSource, false),
    ] {
        let s = Snapshot { password, ..snap() };
        let d = observed(&Carry::default(), &s);
        assert_eq!(names(&d).contains(&PASSWORD_WRITE), writes, "{password:?}");
    }
}

#[test_id(tjjm34n)]
#[test]
fn the_password_is_written_from_the_users_file_to_the_configured_file() {
    let s = Snapshot {
        password: Password::Drifted,
        ..snap()
    };
    let d = observed(&Carry::default(), &s);
    let w: PasswordWrite = serde_json::from_str(&requests(&d)[0].input).unwrap();
    assert_eq!(
        (
            w.users_file.as_str(),
            w.user.as_str(),
            w.password_file.as_str()
        ),
        ("users", "u", "pw")
    );
    assert_eq!(requests(&d)[0].key, "password/pw");
    assert_eq!(requests(&d)[0].deadline_ms, 5_000);
}

#[test_id(txhroxf)]
#[test]
fn a_closed_firewall_is_opened_on_the_interface_and_port_and_an_open_or_absent_one_is_not() {
    let closed = Snapshot {
        firewall: Firewall::Closed,
        ..snap()
    };
    let d = observed(&Carry::default(), &closed);
    assert_eq!(names(&d), [FIREWALL_OPEN]);
    assert_eq!(requests(&d)[0].key, "tailscale0/587");
    for firewall in [Firewall::Open, Firewall::Absent] {
        let s = Snapshot { firewall, ..snap() };
        assert!(
            requests(&observed(&Carry::default(), &s)).is_empty(),
            "{firewall:?}"
        );
    }
    let no_iface = Snapshot {
        iface: None,
        ..closed
    };
    assert!(requests(&observed(&Carry::default(), &no_iface)).is_empty());
}

fn renewing(s: &Snapshot) -> Decision<Carry> {
    answer(
        &state(State::Renewing),
        CERT_RENEW,
        &json(s),
        Outcome::Succeeded("renewed".into()),
    )
}

#[test_id(tfjy53z)]
#[test]
fn after_a_renewal_with_nothing_to_set_the_source_is_restarted_at_once() {
    let d = renewing(&snap());
    assert_eq!(names(&d), [UNIT_RESTART]);
    assert_eq!(requests(&d)[0].key, "restart/2026-12-09");
    assert_eq!(requests(&d)[0].input, SUBMISSION_SOURCE);
    assert_eq!(requests(&d)[0].deadline_ms, 30_000);
    assert_eq!(d.carry.state, State::Restarting);
}

#[test_id(tib9cdw)]
#[test]
fn a_renewal_that_changed_nothing_restarts_nothing_and_goes_idle() {
    let d = answer(
        &state(State::Renewing),
        CERT_RENEW,
        &json(&snap()),
        Outcome::Succeeded(r#"{"renewed":false,"note":null}"#.into()),
    );
    assert!(requests(&d).is_empty());
    assert_eq!(d.carry.state, State::Idle);
}

#[test_id(td70ic4)]
#[test]
fn a_renewal_that_obtained_no_certificate_and_changed_nothing_goes_idle_with_nothing_to_set() {
    let mut s = snap();
    s.cert_days = None;
    s.plan.key = String::new();
    let d = answer(
        &state(State::Renewing),
        CERT_RENEW,
        &json(&s),
        Outcome::Succeeded(r#"{"renewed":false,"note":"run sudo"}"#.into()),
    );
    assert!(requests(&d).is_empty());
    assert_eq!(d.carry.state, State::Idle);
    assert_eq!(d.carry.watch.held.len(), 1, "the operator note is held");
}

#[test_id(toltk57)]
#[test]
fn after_a_renewal_the_empty_values_are_set_and_the_restart_waits_for_the_sets() {
    let mut s = snap();
    s.plan.key = String::new();
    s.cert_days = None;
    let d = renewing(&s);
    assert_eq!(names(&d), [CONFIG_SET]);
    assert_eq!(d.carry.state, State::Setting);
}

#[test_id(tmqq8kw)]
#[test]
fn a_renewal_answer_is_read_as_renewed_a_structured_reply_or_an_operator_note() {
    assert_eq!(
        renewal_of(" renewed\n"),
        Renewal {
            renewed: true,
            note: None
        }
    );
    assert_eq!(
        renewal_of(r#"{"renewed":false,"note":"run sudo"}"#),
        Renewal {
            renewed: false,
            note: Some("run sudo".into())
        }
    );
    assert_eq!(renewal_of("odd text").note.as_deref(), Some("odd text"));
}

#[test_id(thoqxot)]
#[test]
fn a_renewal_that_needs_the_operator_holds_that_note_and_a_later_clean_one_drops_it() {
    let held = renewed_standing(&Watching::default(), Some("run sudo"));
    assert_eq!(held.len(), 1);
    assert!(held[0].id.starts_with(OPERATOR));
    assert!(renewed_standing(&Watching::default(), None).is_empty());
}

#[test_id(ts6yhi4)]
#[test]
fn a_password_with_no_entry_in_the_users_file_is_held_only_with_an_address_to_serve() {
    let s = Snapshot {
        password: Password::NoSource,
        ..snap()
    };
    let held = observed_standing(&Watching::default(), &s);
    assert!(held.iter().any(|h| h.id.starts_with(PASSWORD)), "{held:?}");
    let quiet = Snapshot {
        plan: Plan {
            users_file: String::new(),
            ..s.plan.clone()
        },
        ..s
    };
    assert!(observed_standing(&Watching::default(), &quiet).is_empty());
}

#[test_id(tn6kw7r)]
#[test]
fn the_restart_waits_until_every_set_has_an_answer_whatever_it_was() {
    let mut s = snap();
    s.plan.cert = String::new();
    s.plan.key = String::new();
    let d = observed(&Carry::default(), &s);
    let asked = requests(&d);
    let first = answer(
        &d.carry,
        CONFIG_SET,
        &asked[0].input,
        Outcome::Succeeded("set".into()),
    );
    assert!(requests(&first).is_empty());
    assert_eq!(first.carry.state, State::Setting);
    let second = answer(
        &first.carry,
        CONFIG_SET,
        &asked[1].input,
        Outcome::Failed("no".into()),
    );
    assert_eq!(names(&second), [UNIT_RESTART]);
    assert_eq!(second.carry.state, State::Restarting);
    assert_eq!(requests(&second)[0].key, "restart/2027-01-15");
    assert!(second.carry.pending.is_empty());
}

#[test_id(tl1uadx)]
#[test]
fn a_set_lost_at_a_restart_returns_the_task_to_idle_and_restarts_nothing() {
    let mut s = snap();
    s.plan.cert = String::new();
    let d = observed(&Carry::default(), &s);
    let lost = answer(
        &d.carry,
        CONFIG_SET,
        &requests(&d)[0].input,
        Outcome::TimedOut {
            lost_at_restart: true,
        },
    );
    assert!(requests(&lost).is_empty());
    assert_eq!(lost.carry, Carry::default());
    assert_eq!(lost.next_wake_ms, None);
}

#[test_id(tv80jlf)]
#[test]
fn a_set_answered_for_a_carry_journaled_before_the_pending_sets_were_kept_restarts_the_source() {
    let carried: Carry = serde_json::from_str(r#"{"state":"setting","watch":{}}"#).unwrap();
    let d = answer(
        &carried,
        CONFIG_SET,
        &json(&ConfigSet {
            key: "spira.submission_cert".into(),
            value: "v".into(),
        }),
        Outcome::Succeeded("set".into()),
    );
    assert_eq!(names(&d), [UNIT_RESTART]);
}

#[test_id(tysky8x)]
#[test]
fn the_restart_answered_in_any_way_returns_the_task_to_idle() {
    for outcome in [
        Outcome::Succeeded("reloaded".into()),
        Outcome::Failed("no".into()),
        Outcome::TimedOut {
            lost_at_restart: true,
        },
    ] {
        let d = answer(
            &state(State::Restarting),
            UNIT_RESTART,
            "submission",
            outcome,
        );
        assert_eq!(d.carry.state, State::Idle);
        assert!(d.effects.is_empty());
    }
}

#[test_id(tt9as4w)]
#[test]
fn a_failed_or_timed_out_request_changes_nothing_but_looks_again_two_minutes_on() {
    for outcome in failures() {
        for name in [OBSERVE, PASSWORD_WRITE, FIREWALL_OPEN, PUBLISH] {
            let d = answer(&state(State::Setting), name, "", outcome.clone());
            assert_eq!(
                (d.carry.state, d.effects.len(), d.next_wake_ms),
                (State::Setting, 0, Some(NOW + MIN_GAP_MS)),
                "{name}"
            );
        }
        let renewing = answer(&state(State::Renewing), CERT_RENEW, &json(&snap()), outcome);
        assert_eq!(renewing.carry.state, State::Idle);
        assert_eq!(renewing.next_wake_ms, Some(NOW + MIN_GAP_MS));
    }
}

#[test_id(teprez5)]
#[test]
fn a_request_lost_at_a_restart_or_shadowed_asks_for_no_new_look() {
    for outcome in [
        Outcome::TimedOut {
            lost_at_restart: true,
        },
        Outcome::Shadowed,
    ] {
        for name in [OBSERVE, PASSWORD_WRITE, FIREWALL_OPEN, UNIT_RESTART] {
            let d = answer(&state(State::Setting), name, "", outcome.clone());
            assert_eq!(
                (d.carry.state, d.effects.len(), d.next_wake_ms),
                (State::Setting, 0, None),
                "{name}"
            );
        }
    }
    let shadowed = answer(
        &state(State::Renewing),
        CERT_RENEW,
        &json(&snap()),
        Outcome::Shadowed,
    );
    assert_eq!(shadowed.carry.state, State::Renewing);
}

#[test_id(t2peryi)]
#[test]
fn a_publish_lost_at_a_restart_is_said_again_and_one_that_arrived_is_not() {
    let s = Snapshot {
        tailnet_ip: None,
        ..snap()
    };
    let d = observed(&Carry::default(), &s);
    let change = published(&d)[0].clone();
    let lost = answer(
        &d.carry,
        PUBLISH,
        &json(&change),
        Outcome::TimedOut {
            lost_at_restart: true,
        },
    );
    assert_eq!(published(&lost).len(), 1, "{:?}", lost.effects);
    let fine = answer(
        &d.carry,
        PUBLISH,
        &json(&change),
        Outcome::Succeeded(String::new()),
    );
    assert!(fine.effects.is_empty());
}

#[test_id(tc1rkzy)]
#[test]
fn the_next_look_is_the_day_the_certificate_falls_due_or_two_minutes_on_without_a_tailnet_name() {
    let at = |days| Snapshot {
        cert_days: days,
        ..snap()
    };
    assert_eq!(days_until_renewal(&at(Some(RENEW_DAYS))), Some(1));
    assert_eq!(days_until_renewal(&at(Some(RENEW_DAYS - 1))), None);
    assert_eq!(days_until_renewal(&at(Some(RENEW_DAYS + 10))), Some(11));
    assert_eq!(days_until_renewal(&at(None)), None);
    assert_eq!(
        observed(&Carry::default(), &at(Some(40))).next_wake_ms,
        Some(NOW + 11 * DAY_MS)
    );
    let nameless = Snapshot {
        dns_name: None,
        cert_days: None,
        ..snap()
    };
    assert_eq!(
        observed(&Carry::default(), &nameless).next_wake_ms,
        Some(NOW + MIN_GAP_MS)
    );
    let down = Snapshot {
        tailnet_ip: None,
        cert_days: None,
        ..snap()
    };
    assert_eq!(
        observed(&Carry::default(), &down).next_wake_ms,
        Some(NOW + MIN_GAP_MS)
    );
}

#[test_id(tbxqoau)]
#[test]
fn a_snapshot_that_is_not_one_changes_nothing_and_looks_again_for_nothing() {
    let d = answer(
        &Carry::default(),
        OBSERVE,
        "",
        Outcome::Succeeded("garbled".into()),
    );
    assert!(d.effects.is_empty() && d.next_wake_ms.is_none());
}

#[test_id(tfn1rxk)]
#[test]
fn the_day_names_are_civil_dates_of_the_epoch_second() {
    assert_eq!(the_day(0), "1970-01-01");
    assert_eq!(the_day(86_400 * 365 + 5), "1971-01-01");
    for days in [-1i64, 0, 59, 11_016, 20_000, 40_000] {
        assert_eq!(civil(days), task_kernel::civil::civil(days), "{days}");
    }
}

#[test_id(tbcikfe)]
#[test]
fn the_submission_directory_the_decider_watches_is_the_one_the_runners_expand() {
    assert_eq!(DIR, format!("~/{DIR_UNDER_HOME}"));
    assert!(Decide::WATCHES.contains(&Watch::Home(DIR_UNDER_HOME)));
}

#[test_id(toa3my0)]
#[test]
fn the_keys_the_task_declares_must_all_be_in_the_settings() {
    let full: Vec<(&str, &str)> = KEYS
        .iter()
        .map(|k| (*k, if *k == "SPIRA_TAILSCALE" { "true" } else { "" }))
        .collect();
    assert_eq!(Decide::configure(&Values::of(full.clone())), Ok(true));
    let why = Decide::configure(&Values::of(full[1..].to_vec())).unwrap_err();
    assert!(why.contains(KEYS[0]), "{why}");
    assert_eq!(Decide::min_gap_ms(&true), MIN_GAP_MS);
}

#[test_id(tv8culw)]
#[test]
fn a_carry_the_earlier_release_wrote_is_read_and_a_carry_with_nothing_pending_writes_no_pending() {
    let old = r#"{"state":"restarting","watch":{"held":[],"published":{}}}"#;
    let read: Carry = serde_json::from_str(old).unwrap();
    assert_eq!(read.state, State::Restarting);
    assert!(!json(&read).contains("pending"));
    let observing: Carry = serde_json::from_str(r#"{"state":"observing"}"#).unwrap();
    assert_eq!(observing.state, State::Observing);
}

#[test_id(tjlge73)]
#[test]
fn the_tailscale_switch_is_read_as_true_or_false_and_anything_else_is_refused_by_name() {
    let with = |v: &'static str| {
        Decide::configure(&Values::of(KEYS.iter().map(|k| (*k, if *k == "SPIRA_TAILSCALE" { v } else { "" }))))
    };
    assert_eq!(with("false"), Ok(false));
    assert_eq!(with("true"), Ok(true));
    assert!(with("").unwrap_err().contains("SPIRA_TAILSCALE"));
}

fn off_turn(carry: &Carry, event: Event) -> Decision<Carry> {
    let facts = Facts::default();
    Decide::default().decide(&Input {
        event: &event,
        now_ms: NOW,
        facts: Ok(&facts),
        delivered: &[],
        carried: carry,
        config: &false,
    })
}

#[test_id(t5d87he)]
#[test]
fn with_tailscale_off_a_wake_asks_nothing_and_publishes_nothing() {
    let d = off_turn(&Carry::default(), Event::Woke);
    assert!(d.effects.is_empty(), "{:?}", d.effects);
    assert_eq!(d.next_wake_ms, None);
}

#[test_id(tuc5g4h)]
#[test]
fn with_tailscale_off_a_tailnet_condition_held_while_it_was_on_is_released_once() {
    let down = observed(&Carry::default(), &Snapshot::default());
    let mut carry = down.carry.clone();
    assert!(!published(&down).is_empty());
    let d = off_turn(&carry, Event::Woke);
    assert_eq!(published(&d).len(), 1);
    carry = d.carry;
    assert!(off_turn(&carry, Event::Woke).effects.is_empty());
}
