use super::*;

const S: u64 = 1_000;

fn cfg() -> Config {
    Config {
        max_age_s: 600,
        snapshot_s: 300,
        cycle_s: 100,
    }
}

/// The store's head, and its oldest unshipped revision with when it began waiting.
fn status(head: u64, waiting: Option<(u64, u64)>) -> Facts {
    let oldest = waiting.map_or(
        serde_json::Value::Null,
        |(rev, since_ms)| serde_json::json!({"rev": rev, "since_ms": since_ms}),
    );
    Facts {
        reads: [(
            SHIP_STATUS.to_string(),
            serde_json::json!({"head": head, "oldest_unshipped": oldest}).to_string(),
        )]
        .into(),
        ..Facts::default()
    }
}

fn dir(shipped: u64, last_error: Option<&str>, snapshot_ms: Option<u64>) -> Shipped {
    Shipped::Seen {
        shipped,
        shipped_at_ms: 7_000_000,
        last_error: last_error.map(String::from),
        oldest_snapshot_ms: snapshot_ms,
    }
}

fn answered(name: &str, outcome: Outcome) -> Event {
    Event::Answered {
        asked: Asked {
            name: name.into(),
            input: String::new(),
        },
        outcome,
    }
}

fn turn(
    event: Event,
    facts: Result<&Facts, &str>,
    carried: &Carry,
    now_ms: u64,
) -> Decision<Carry> {
    Decide::default().decide(&Input {
        event: &event,
        now_ms,
        facts,
        delivered: &[],
        carried,
        config: &cfg(),
    })
}

fn observed(shipped: &Shipped, facts: &Facts, carried: &Carry, now_ms: u64) -> Decision<Carry> {
    let body = serde_json::to_string(shipped).unwrap();
    turn(
        answered(OBSERVE, Outcome::Succeeded(body)),
        Ok(facts),
        carried,
        now_ms,
    )
}

fn failed(why: &str, carried: &Carry, now_ms: u64) -> Decision<Carry> {
    turn(
        answered(OBSERVE, Outcome::Failed(why.into())),
        Ok(&Facts::default()),
        carried,
        now_ms,
    )
}

/// Revision 5 waiting since `since_ms`, 4 shipped.
fn waiting(since_ms: u64, carried: &Carry, now_ms: u64) -> Decision<Carry> {
    observed(
        &dir(4, None, None),
        &status(5, Some((5, since_ms))),
        carried,
        now_ms,
    )
}

fn held(d: &Decision<Carry>) -> Vec<(String, String)> {
    d.carry
        .watch
        .held
        .iter()
        .map(|c| (c.id.clone(), c.line.clone()))
        .collect()
}

fn ids(d: &Decision<Carry>) -> Vec<String> {
    held(d).into_iter().map(|(id, _)| id).collect()
}

fn changes(d: &Decision<Carry>) -> Vec<&Change> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Publish(c) => Some(c),
            _ => None,
        })
        .collect()
}

#[test_id(tkp5q95)]
#[test]
fn a_wake_asks_the_observe_carrying_what_is_published_and_declares_the_ship_status_read() {
    let red = waiting(0, &Carry::default(), 101 * S).carry;
    let d = turn(Event::Woke, Ok(&Facts::default()), &red, 200 * S);
    let [Effect::Probe(r)] = &d.effects[..] else {
        panic!("{:?}", d.effects);
    };
    assert_eq!(
        (r.name.as_str(), r.deadline_ms),
        (OBSERVE, OBSERVE_DEADLINE_MS)
    );
    assert_eq!(r.input, carried(ROW, &red.watch.published));
    assert!(r.input.contains("watch/off-box"), "{}", r.input);
    assert_eq!((d.carry, d.next_wake_ms), (red, None));
    assert_eq!(
        Decide::default().declares(),
        [Ask::read(SHIP_STATUS, vec![Arg::text("ship-status")])]
    );
}

#[test_id(tfran3w)]
#[test]
fn a_wait_inside_the_healthy_cycle_is_silent_and_wakes_the_moment_it_could_first_be_red() {
    let d = waiting(0, &Carry::default(), 100 * S);
    assert!(d.effects.is_empty(), "{:?}", d.effects);
    assert_eq!(d.carry, Carry::default());
    assert_eq!(d.next_wake_ms, Some(100 * S + 1));
}

#[test_id(t1m9933)]
#[test]
fn a_lagging_shipped_revision_is_held_red_once_naming_the_wait_and_revisions_and_released_when_shipped(
) {
    let lag = waiting(0, &Carry::default(), 100 * S + 1);
    assert_eq!(ids(&lag), ["red"]);
    let line = &held(&lag)[0].1;
    assert!(
        line.starts_with("RED: control-store revisions up to 5 have waited 100s"),
        "{line}"
    );
    assert!(line.contains("past 100s"), "{line}");
    assert!(
        line.contains(
            "the newest uploaded revision is 4, which left the box at 1970-01-01T01:56:40Z"
        ),
        "{line}"
    );
    assert!(line.ends_with("the last upload's error: none"), "{line}");
    let [set] = &changes(&lag)[..] else {
        panic!("{:?}", lag.effects);
    };
    assert_eq!(set.prefix, "watch/off-box");
    assert_eq!(set.set["all"].text, *line);
    assert!(lag.carry.red);
    assert_eq!(
        lag.next_wake_ms, None,
        "a standing RED arms nothing for its revision"
    );

    let still = waiting(0, &lag.carry, 500 * S);
    assert!(still.effects.is_empty(), "{:?}", still.effects);
    assert_eq!(held(&still), held(&lag));

    let shipped = observed(&dir(5, None, None), &status(5, None), &still.carry, 600 * S);
    let [cleared] = &changes(&shipped)[..] else {
        panic!("{:?}", shipped.effects);
    };
    assert_eq!(cleared.clear, ["all"]);
    assert!(!shipped.carry.red);
    assert!(shipped.carry.watch.held.is_empty());
    assert_eq!(shipped.next_wake_ms, None);
}

#[test_id(tnja6gk)]
#[test]
fn a_refused_drain_widens_the_bound_to_the_freshness_limit_and_names_the_error() {
    let refused = |now| {
        observed(
            &dir(4, Some("403 Forbidden"), None),
            &status(5, Some((5, 0))),
            &Carry::default(),
            now,
        )
    };
    let inside = refused(600 * S);
    assert!(inside.carry.watch.held.is_empty());
    assert_eq!(inside.next_wake_ms, Some(600 * S + 1));
    let past = refused(600 * S + 1);
    assert_eq!(ids(&past), ["red"]);
    let line = &held(&past)[0].1;
    assert!(
        line.contains("past 600s") && line.ends_with("the last upload's error: 403 Forbidden"),
        "{line}"
    );
}

#[test_id(t8wr226)]
#[test]
fn a_long_upload_error_is_cut_to_two_hundred_characters() {
    let long = "x".repeat(500);
    let d = observed(
        &dir(4, Some(&long), None),
        &status(5, Some((5, 0))),
        &Carry::default(),
        700 * S,
    );
    let line = &held(&d)[0].1;
    assert!(
        line.ends_with(&format!("error: {}", "x".repeat(200))),
        "{line}"
    );
}

#[test_id(tn7efeh)]
#[test]
fn an_idle_store_or_a_revision_already_shipped_is_never_red_and_arms_nothing() {
    for (head, waiting) in [(4, None), (5, Some((4, 0)))] {
        let d = observed(
            &dir(4, None, None),
            &status(head, waiting),
            &Carry::default(),
            1_000_000 * S,
        );
        assert!(d.carry.watch.held.is_empty(), "{head} {waiting:?}");
        assert_eq!(d.next_wake_ms, None, "{head} {waiting:?}");
    }
    let lag = waiting(0, &Carry::default(), 101 * S);
    assert!(
        lag.carry.red,
        "the same store with revision 5 unshipped is red"
    );
}

#[test_id(thysvxt)]
#[test]
fn a_staged_snapshot_past_its_bound_is_held_red_once_and_its_drain_leaves_the_revision_red_alone() {
    let staged = observed(
        &dir(5, None, Some(10 * S)),
        &status(5, None),
        &Carry::default(),
        200 * S,
    );
    assert!(staged.carry.watch.held.is_empty());
    assert_eq!(staged.next_wake_ms, Some(310 * S + 1));
    let red = observed(
        &dir(4, None, Some(10 * S)),
        &status(5, Some((5, 0))),
        &Carry::default(),
        310 * S + 1,
    );
    assert_eq!(ids(&red), ["red", "snapshot"]);
    assert!(held(&red)[1].1.starts_with(
        "RED: the oldest staged control-store snapshot has waited 300s without upload, past 300s"
    ));
    assert_eq!(red.next_wake_ms, None);
    let drained = waiting(0, &red.carry, 400 * S);
    assert_eq!(ids(&drained), ["red"]);
    assert!(drained.carry.red && !drained.carry.snapshot_red);
}

#[test_id(t5by99k)]
#[test]
fn the_earlier_deadline_wins_and_one_already_past_is_moved_to_the_next_millisecond() {
    let both = observed(
        &dir(4, None, Some(0)),
        &status(5, Some((5, 50 * S))),
        &Carry::default(),
        10 * S,
    );
    assert_eq!(both.next_wake_ms, Some(150 * S + 1));
    let red = Carry {
        red: true,
        ..Carry::default()
    };
    let past = observed(&dir(5, None, Some(0)), &status(5, None), &red, 300 * S);
    assert_eq!(past.next_wake_ms, Some(300 * S + 1));
}

#[test_id(ts13zuh)]
#[test]
fn no_destination_releases_every_standing_red_wants_no_ship_status_and_arms_nothing() {
    let red = observed(
        &dir(4, None, Some(0)),
        &status(5, Some((5, 0))),
        &Carry::default(),
        400 * S,
    );
    assert_eq!(ids(&red), ["red", "snapshot"]);
    let none = turn(
        answered(
            OBSERVE,
            Outcome::Succeeded(serde_json::to_string(&Shipped::NoDestination).unwrap()),
        ),
        Err("the store is down"),
        &red.carry,
        500 * S,
    );
    assert_eq!(changes(&none)[0].clear, ["all"]);
    assert_eq!(
        (
            none.carry.red,
            none.carry.snapshot_red,
            none.carry.blind_red
        ),
        (false, false, false)
    );
    assert_eq!(none.next_wake_ms, None);
}

#[test_id(t6btfu3)]
#[test]
fn a_failed_observe_starts_the_blind_clock_and_says_cannot_tell_once_past_the_bound() {
    let first = failed("lc-serve unreachable", &Carry::default(), 10 * S);
    assert_eq!(first.carry.blind_since_ms, Some(10 * S));
    assert!(first.effects.is_empty());
    assert_eq!(first.next_wake_ms, Some(610 * S + 1));
    let inside = failed("lc-serve unreachable", &first.carry, 610 * S);
    assert!(inside.carry.watch.held.is_empty());
    let past = failed("lc-serve unreachable", &inside.carry, 610 * S + 1);
    assert_eq!(ids(&past), ["blind"]);
    let line = &held(&past)[0].1;
    assert!(line.starts_with("CANNOT TELL: the off-box copy cannot be measured, for 600s, past 600s: lc-serve unreachable"), "{line}");
    assert_eq!(changes(&past).len(), 1);
    assert_eq!(past.next_wake_ms, None);
    let again = failed("lc-serve unreachable", &past.carry, 2_000 * S);
    assert!(again.effects.is_empty());
    assert_eq!(held(&again), held(&past));
}

#[test_id(t0r27ow)]
#[test]
fn blind_with_a_red_standing_says_the_red_stands_and_neither_makes_nor_clears_it() {
    let red = waiting(0, &Carry::default(), 101 * S).carry;
    let blind = failed("gone", &red, 200 * S);
    assert!(blind.carry.red);
    assert_eq!(ids(&blind), ["red"]);
    let past = failed("gone", &blind.carry, 801 * S);
    assert_eq!(ids(&past), ["red", "blind"]);
    assert!(held(&past)[1].1.ends_with("; the RED already open stands"));
    let quiet = failed("gone", &Carry::default(), 200 * S);
    assert!(!quiet.carry.red);
    assert!(
        waiting(0, &quiet.carry, 300 * S).carry.red,
        "a good answer decides afresh"
    );
}

#[test_id(to15hjv)]
#[test]
fn a_good_answer_ends_the_blindness_and_releases_the_cannot_tell() {
    let first = failed("gone", &Carry::default(), 0);
    let said = failed("gone", &first.carry, 601 * S);
    assert!(said.carry.blind_red);
    let back = observed(&dir(5, None, None), &status(5, None), &said.carry, 700 * S);
    assert_eq!(changes(&back)[0].clear, ["all"]);
    assert_eq!(
        (back.carry.blind_since_ms, back.carry.blind_red),
        (None, false)
    );
}

#[test_id(tpjrz23)]
#[test]
fn a_ship_status_the_store_did_not_give_or_could_not_say_and_an_observe_timed_out_or_unparsable_are_blind(
) {
    let unparsable = turn(
        answered(OBSERVE, Outcome::Succeeded("not json".into())),
        Ok(&Facts::default()),
        &Carry::default(),
        5 * S,
    );
    let timed_out = turn(
        answered(
            OBSERVE,
            Outcome::TimedOut {
                lost_at_restart: false,
            },
        ),
        Ok(&Facts::default()),
        &Carry::default(),
        5 * S,
    );
    let store_down = turn(
        answered(
            OBSERVE,
            Outcome::Succeeded(serde_json::to_string(&dir(4, None, None)).unwrap()),
        ),
        Err("the store is down"),
        &Carry::default(),
        5 * S,
    );
    let no_shipper = observed(
        &dir(4, None, None),
        &Facts {
            reads: [(SHIP_STATUS.to_string(), r#"{"head":5}"#.to_string())].into(),
            ..Facts::default()
        },
        &Carry::default(),
        5 * S,
    );
    for d in [unparsable, timed_out, store_down, no_shipper] {
        assert_eq!(d.carry.blind_since_ms, Some(5 * S), "{d:?}");
        assert!(d.effects.is_empty(), "{d:?}");
    }
    let reason = turn(
        answered(
            OBSERVE,
            Outcome::Succeeded(serde_json::to_string(&dir(4, None, None)).unwrap()),
        ),
        Ok(&Facts::default()),
        &Carry {
            blind_since_ms: Some(0),
            ..Carry::default()
        },
        700 * S,
    );
    assert!(
        held(&reason)[0]
            .1
            .ends_with("ship-status is not among the reads the decider declared"),
        "{:?}",
        held(&reason)
    );
}

#[test_id(t90kjrq)]
#[test]
fn the_line_a_red_was_first_held_with_is_kept_while_it_stands() {
    let lag = waiting(0, &Carry::default(), 101 * S);
    assert_eq!(ids(&lag), ["red"]);
    let later = observed(
        &dir(4, Some("refused"), None),
        &status(9, Some((5, 0))),
        &lag.carry,
        900 * S,
    );
    assert_eq!(held(&later), held(&lag));
}

#[test_id(t0y2ffm)]
#[test]
fn a_publish_lost_at_a_restart_is_said_again_less_what_has_moved_on() {
    let lag = waiting(0, &Carry::default(), 101 * S);
    let lost = changes(&lag)[0].clone();
    let event = Event::Answered {
        asked: Asked {
            name: PUBLISH.into(),
            input: serde_json::to_string(&lost).unwrap(),
        },
        outcome: Outcome::TimedOut {
            lost_at_restart: true,
        },
    };
    let again = turn(event.clone(), Ok(&Facts::default()), &lag.carry, 200 * S);
    assert_eq!(again.effects, [Effect::Publish(lost)]);
    let moved_on = observed(&dir(5, None, None), &status(5, None), &lag.carry, 300 * S).carry;
    assert!(turn(event, Ok(&Facts::default()), &moved_on, 400 * S)
        .effects
        .is_empty());
}

#[test_id(tus08pp)]
#[test]
fn the_config_derives_the_shippers_cycle_and_refuses_a_bound_that_is_not_a_number_by_name() {
    let values = |max_age: &str| {
        Values::of([
            (MAX_AGE_KEY, max_age),
            (SNAPSHOT_KEY, "900"),
            (SHIP_KEY, "30"),
        ])
    };
    assert_eq!(
        Decide::configure(&values("3600")),
        Ok(Config {
            max_age_s: 3_600,
            snapshot_s: 900,
            cycle_s: 300 + 900 + 60,
        })
    );
    assert_eq!(
        Decide::configure(&values("60")).unwrap().cycle_s,
        300 + 30 + 60
    );
    let why = Decide::configure(&values("soon")).unwrap_err();
    assert!(why.contains(MAX_AGE_KEY), "{why}");
    let d = waiting(0, &Carry::default(), 101 * S);
    assert!(
        d.carry.red,
        "the decider reads the cycle it was configured with"
    );
}
