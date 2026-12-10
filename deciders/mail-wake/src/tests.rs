use decider::{Asked, Decider, Effect, Event, Facts, Input, Outcome};

use super::*;

fn config() -> Config {
    Config {
        readers: readers("operator=concierge.sh wake\nbuilder=reader --now\n"),
        mail_root: "mail".into(),
        settle_ms: 5_000,
        settle_event_ms: 20_000,
        backoff_ms: vec![15_000, 60_000, 300_000],
    }
}

fn turn(carry: &Carry, event: &Event, now_ms: u64) -> decider::Decision<Carry> {
    let facts = Facts::default();
    Decide.decide(&Input {
        event,
        now_ms,
        facts: Ok(&facts),
        delivered: &[],
        carried: carry,
        config: &config(),
    })
}

fn arrived(mailbox: &str, kind_event: bool) -> Event {
    Event::Heard {
        tag: ARRIVED.into(),
        body: serde_json::to_string(&Arrived {
            mailbox: mailbox.into(),
            kind_event,
        })
        .unwrap(),
    }
}

fn looked(mailbox: &str, attempt: usize, count: usize) -> Event {
    let look = Look {
        mailbox: mailbox.into(),
        attempt,
        mailbox_dir: format!("mail/{mailbox}"),
    };
    Event::Answered {
        asked: Asked {
            name: OBSERVE.into(),
            input: serde_json::to_string(&look).unwrap(),
        },
        outcome: Outcome::Succeeded(
            serde_json::to_string(&Unread {
                count,
                oldest_age_s: 7,
            })
            .unwrap(),
        ),
    }
}

fn woke_ended(mailbox: &str, attempt: usize, outcome: Outcome) -> Event {
    let wake = Wake {
        mailbox: mailbox.into(),
        attempt,
        argv: vec![],
    };
    Event::Answered {
        asked: Asked {
            name: WAKE.into(),
            input: serde_json::to_string(&wake).unwrap(),
        },
        outcome,
    }
}

fn requests<'a>(d: &'a decider::Decision<Carry>, name: &str) -> Vec<&'a Request> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Request(r) | Effect::Probe(r) if r.name == name => Some(r),
            _ => None,
        })
        .collect()
}

#[test_id(t2g3iu4)]
#[test]
fn a_mailbox_with_unread_mail_wakes_its_reader_once_with_the_script_line() {
    let d = turn(&Carry::default(), &looked("operator", 0, 2), 10_000);
    let wake = requests(&d, WAKE);
    assert_eq!(wake.len(), 1);
    assert_eq!(wake[0].key, "mail.wake/operator/0");
    assert_eq!(wake[0].deadline_ms, WAKE_DEADLINE_MS);
    let w: Wake = serde_json::from_str(&wake[0].input).unwrap();
    assert_eq!(&w.argv[..2], ["concierge.sh", "wake"]);
    assert_eq!(
        w.argv[2],
        "You have 2 unread messages in operator, oldest 7s old — mail list operator --unread"
    );
    assert_eq!(d.carry.flying.get("operator"), Some(&0));
}

#[test_id(tb8ggyt)]
#[test]
fn a_mailbox_with_a_wake_in_flight_is_not_woken_again_by_a_look_or_a_wake_of_the_task() {
    let flying = turn(&Carry::default(), &looked("operator", 0, 2), 10_000).carry;
    let again = turn(&flying, &looked("operator", 0, 2), 11_000);
    assert!(requests(&again, WAKE).is_empty());
    assert_eq!(again.carry, flying);
    let woke = turn(&flying, &Event::Woke, 12_000);
    let asked: Vec<String> = requests(&woke, OBSERVE)
        .iter()
        .map(|r| serde_json::from_str::<Look>(&r.input).unwrap().mailbox)
        .collect();
    assert_eq!(asked, ["builder"], "operator's wake has not ended");
}

#[test_id(tdx8wdo)]
#[test]
fn a_mailbox_with_nothing_unread_or_no_reader_asks_nothing() {
    assert!(turn(&Carry::default(), &looked("operator", 0, 0), 1).effects.is_empty());
    assert!(turn(&Carry::default(), &looked("stranger", 0, 3), 1).effects.is_empty());
}

#[test_id(tum5yyk)]
#[test]
fn a_wakes_outcome_whatever_it_was_arms_the_next_look_after_its_backoff_step_the_last_repeating() {
    let flying = turn(&Carry::default(), &looked("operator", 0, 2), 10_000).carry;
    for outcome in [
        Outcome::Succeeded(String::new()),
        Outcome::Failed("reader not running".into()),
        Outcome::TimedOut {
            lost_at_restart: false,
        },
    ] {
        let d = turn(&flying, &woke_ended("operator", 0, outcome), 40_000);
        assert!(d.carry.flying.is_empty());
        assert_eq!(d.carry.due["operator"], Pending { at_ms: 55_000, attempt: 1 });
        assert_eq!(d.next_wake_ms, Some(55_000));
    }
    let d = turn(&flying, &woke_ended("operator", 2, Outcome::Succeeded(String::new())), 0);
    assert_eq!(d.next_wake_ms, Some(300_000));
    let d = turn(&flying, &woke_ended("operator", 9, Outcome::Succeeded(String::new())), 0);
    assert_eq!(d.next_wake_ms, Some(300_000), "the last step repeats");
}

#[test_id(tgc9o09)]
#[test]
fn an_arrival_for_a_registered_mailbox_arms_one_look_after_the_settle_window_and_a_burst_replaces_it() {
    let d = turn(&Carry::default(), &arrived("operator", false), 1_000);
    assert_eq!(d.next_wake_ms, Some(6_000));
    assert!(d.effects.is_empty());
    let burst = turn(&d.carry, &arrived("operator", false), 3_000);
    assert_eq!(burst.carry.due.len(), 1);
    assert_eq!(burst.next_wake_ms, Some(8_000));
}

#[test_id(t1ndxho)]
#[test]
fn an_event_kind_arrival_settles_for_the_event_window_and_an_unregistered_mailbox_is_ignored() {
    let d = turn(&Carry::default(), &arrived("builder", true), 1_000);
    assert_eq!(d.next_wake_ms, Some(21_000));
    let stranger = turn(&Carry::default(), &arrived("stranger", false), 1_000);
    assert_eq!(stranger.carry, Carry::default());
    assert_eq!(stranger.next_wake_ms, None);
}

#[test_id(tussu00)]
#[test]
fn the_wake_that_finds_a_look_due_looks_at_that_mailbox_at_its_attempt_and_arms_the_next_due() {
    let carry = Carry {
        due: [
            ("operator".to_string(), Pending { at_ms: 5_000, attempt: 2 }),
            ("builder".to_string(), Pending { at_ms: 9_000, attempt: 1 }),
        ]
        .into(),
        ..Carry::default()
    };
    let d = turn(&carry, &Event::Woke, 5_000);
    let looks = requests(&d, OBSERVE);
    assert_eq!(looks.len(), 1);
    let look: Look = serde_json::from_str(&looks[0].input).unwrap();
    assert_eq!((look.mailbox.as_str(), look.attempt), ("operator", 2));
    assert_eq!(look.mailbox_dir, "mail/operator");
    assert_eq!(d.next_wake_ms, Some(9_000));
}

#[test_id(ty2qjin)]
#[test]
fn a_wake_with_no_look_due_looks_at_every_registered_mailbox_as_a_first_attempt_and_keeps_the_waiting_ones() {
    let waiting = Carry {
        due: [("builder".to_string(), Pending { at_ms: 90_000, attempt: 1 })].into(),
        ..Carry::default()
    };
    let d = turn(&waiting, &Event::Woke, 5_000);
    let asked: Vec<(String, usize)> = requests(&d, OBSERVE)
        .iter()
        .map(|r| {
            let l: Look = serde_json::from_str(&r.input).unwrap();
            (l.mailbox, l.attempt)
        })
        .collect();
    assert_eq!(asked, [("builder".to_string(), 0), ("operator".to_string(), 0)]);
    assert_eq!(d.carry, waiting);
    assert_eq!(d.next_wake_ms, Some(90_000));
}

#[test_id(tzv6ntk)]
#[test]
fn a_look_that_fell_due_while_a_wake_was_in_flight_is_dropped_for_the_wakes_outcome_to_re_arm() {
    let carry = Carry {
        due: [("operator".to_string(), Pending { at_ms: 5_000, attempt: 1 })].into(),
        flying: [("operator".to_string(), 0)].into(),
    };
    let d = turn(&carry, &Event::Woke, 5_000);
    assert!(d.effects.is_empty());
    assert!(d.carry.due.is_empty());
    assert_eq!(d.next_wake_ms, None);
}

#[test_id(tap2plf)]
#[test]
fn an_observe_that_failed_changes_nothing() {
    let asked = Asked {
        name: OBSERVE.into(),
        input: String::new(),
    };
    let d = turn(
        &Carry::default(),
        &Event::Answered {
            asked,
            outcome: Outcome::Failed("no mailbox".into()),
        },
        1,
    );
    assert!(d.effects.is_empty());
    assert_eq!(d.carry, Carry::default());
}

#[test_id(tba858l)]
#[test]
fn a_reader_line_registers_a_wake_only_with_a_command_and_the_first_line_for_a_mailbox_wins() {
    let r = readers("# c\n\na = x y\na = z\nb =\nc\n = q\nd=w\n");
    assert_eq!(
        r.into_iter().collect::<Vec<_>>(),
        [("a".to_string(), "x y".to_string()), ("d".to_string(), "w".to_string())]
    );
}

#[test_id(tbxv4xq)]
#[test]
fn the_config_is_read_from_its_keys_and_a_backoff_that_is_empty_or_not_seconds_is_refused() {
    let get = |backoff: &str| {
        Decide::configure(&Values::of([
            (READERS_KEY, "operator=wake"),
            (MAIL_KEY, "mail"),
            (SETTLE_KEY, "5"),
            (SETTLE_EVENT_KEY, "20"),
            (BACKOFF_KEY, backoff),
        ]))
    };
    let c = get("15 60").unwrap();
    assert_eq!((c.settle_ms, c.settle_event_ms), (5_000, 20_000));
    assert_eq!(c.backoff_ms, [15_000, 60_000]);
    assert_eq!(c.gap_ms(), 5_000);
    assert!(get("").unwrap_err().contains(BACKOFF_KEY));
    assert!(get("15 soon").unwrap_err().contains(BACKOFF_KEY));
}
