// covers: strand/src/check.rs
//! An unrostered strand as one retained value on `alarm/strand/<episode>` while it stands,
//! against a real broker.
#[macro_use]
extern crate spira_test_id;

use serde_json::Value;
use spira_pub::report::{Bus, Reporter};
use strand::check::{check_into, Classified};
use strand::config::Config;
use strand::model::{Disposition, PartRow, Row};
use testkit::broker::{Broker, Subscriber};

fn on(broker: &Broker) -> Reporter {
    Reporter {
        bus: Bus::At(broker.socket().to_path_buf()),
        name: "strand".into(),
    }
}

fn escalate(d: &testkit::TempDir, writer: &Reporter) -> i32 {
    let row = Row::new(
        "unrostered",
        "sp-x",
        Disposition::Escalate,
        "no persona".into(),
        "roster it".into(),
    );
    check(
        d,
        writer,
        vec![PartRow {
            part: strand::unrostered::PART.into(),
            row,
        }],
    )
}

fn check(d: &testkit::TempDir, writer: &Reporter, rows: Vec<PartRow>) -> i32 {
    pass(
        d,
        writer,
        Classified {
            rows,
            watching: Vec::new(),
            live: Vec::new(),
            unrostered_judged: true,
            scheduler: None,
        },
    )
}

fn pass(d: &testkit::TempDir, writer: &Reporter, c: Classified) -> i32 {
    let cfg = Config {
        run: Some(d.path().to_path_buf()),
        strand_grace: 0,
        ..Config::test_fixture()
    };
    let door = Err("no store in this test".to_string());
    check_into(&cfg, &door, writer, c, false)
}

const LINE: &str = "[strand] Spira: sp-x is stranded (unrostered): no persona — roster it";
const TOPIC: &str = "alarm/strand/strand:unrostered:unrostered:sp-x";

/// When the episode was marked escalated; 0 while it is not.
fn escalated(d: &testkit::TempDir) -> i64 {
    strand::state::load(&d.path().join("strands.json"))["unrostered:unrostered:sp-x"].escalated
}

/// The one retained alarm: its payload.
fn alarm(broker: &Broker) -> Value {
    let held = broker.retained("alarm/#");
    let [(topic, value)] = held.as_slice() else {
        panic!("one retained alarm: {held:?}")
    };
    assert_eq!(topic, TOPIC);
    serde_json::from_str(value).unwrap()
}

#[test_id(tq9i1os)]
#[test]
fn an_unrostered_episode_is_one_retained_value_while_it_stands() {
    let (broker, d) = (Broker::up(), testkit::TempDir::new("strand-topic"));
    let writer = on(&broker);

    until_held(&broker, 1, || escalate(&d, &writer));
    let first = alarm(&broker);
    assert_eq!(escalate(&d, &writer), 0);

    assert_eq!(alarm(&broker), first, "a second pass says the same value");
    assert_eq!(first["text"].as_str(), Some(LINE));
    assert!(
        first["since"].as_u64().is_some_and(|at| at > 0) && first["at"].is_u64(),
        "{first}"
    );
    assert_eq!(first.as_object().unwrap().len(), 3, "{first}");
    let late = Subscriber::to_v5(broker.socket(), &["alarm/#"]).recv();
    assert_eq!((late.topic.as_str(), late.retain), (TOPIC, true));
    assert!(
        late.user_properties.iter().any(|(_, v)| v == "strand"),
        "{:?}",
        late.user_properties
    );
}

#[test_id(trv93tq)]
#[test]
fn an_episode_first_raised_with_the_broker_down_is_retained_by_the_next_pass() {
    let (mut broker, d) = (Broker::up(), testkit::TempDir::new("strand-topic-owed"));
    broker.stop();
    assert_eq!(
        escalate(&d, &on(&broker)),
        0,
        "a stopped broker costs the check nothing"
    );
    assert_eq!(
        escalated(&d),
        0,
        "a refused publish leaves the episode unmarked"
    );
    broker.restart();
    until_held(&broker, 1, || escalate(&d, &on(&broker)));
    assert!(
        escalated(&d) > 0,
        "positive control: a taken publish marks it"
    );
    assert_eq!(alarm(&broker)["text"].as_str(), Some(LINE));
    broker.restart();
    until_held(&broker, 1, || escalate(&d, &on(&broker)));
    assert_eq!(
        alarm(&broker)["text"].as_str(),
        Some(LINE),
        "a broker that kept nothing is told again"
    );
}

#[test_id(t8tb3wm)]
#[test]
fn a_pass_without_the_episode_clears_its_alarm_and_a_refused_clear_is_tried_again() {
    let (broker, d) = (Broker::up(), testkit::TempDir::new("strand-topic-clear"));
    let writer = on(&broker);
    until_held(&broker, 1, || escalate(&d, &writer));
    alarm(&broker);

    let unreachable = Reporter {
        bus: Bus::Off,
        name: "strand".into(),
    };
    assert_eq!(check(&d, &unreachable, vec![]), 0);
    alarm(&broker);

    until_held(&broker, 0, || check(&d, &writer, vec![]));
    assert_eq!(broker.retained("alarm/#"), vec![]);
}

/// Repeats `pass` until the broker holds `count` alarms. Each pass connects afresh within
/// [`spira_pub::CONNECT_DEADLINE`], which a loaded host can outlast, and the next pass retries
/// what that one was refused.
fn until_held(broker: &Broker, count: usize, mut pass: impl FnMut() -> i32) {
    let attempts = 30_000 / spira_pub::CONNECT_DEADLINE.as_millis();
    for _ in 0..attempts {
        assert_eq!(pass(), 0);
        if broker.retained("alarm/#").len() == count {
            return;
        }
    }
    panic!(
        "the broker never held {count} alarm(s) in {attempts} passes: {:?}",
        broker.retained("alarm/#")
    );
}

#[test_id(tlkpe8y)]
#[test]
fn a_pass_that_did_not_look_for_unrostered_beads_clears_nothing() {
    let (broker, d) = (Broker::up(), testkit::TempDir::new("strand-topic-unjudged"));
    let writer = on(&broker);
    until_held(&broker, 1, || escalate(&d, &writer));
    let (first, marked) = (alarm(&broker), escalated(&d));

    assert_eq!(
        pass(
            &d,
            &writer,
            Classified {
                rows: Vec::new(),
                watching: Vec::new(),
                live: Vec::new(),
                unrostered_judged: false,
                scheduler: None
            }
        ),
        0
    );

    assert_eq!(alarm(&broker), first);
    assert_eq!(escalated(&d), marked, "the episode goes on");
}

#[test_id(tw4tyu0)]
#[test]
fn a_pass_that_did_not_look_says_a_kept_alarm_again() {
    let (mut broker, d) = (
        Broker::up(),
        testkit::TempDir::new("strand-topic-unjudged-again"),
    );
    let writer = on(&broker);
    until_held(&broker, 1, || escalate(&d, &writer));
    let first = alarm(&broker);
    broker.restart();
    assert_eq!(
        broker.retained("alarm/#"),
        vec![],
        "positive control: the restarted broker kept nothing"
    );

    until_held(&broker, 1, || {
        pass(
            &d,
            &on(&broker),
            Classified {
                rows: Vec::new(),
                watching: Vec::new(),
                live: Vec::new(),
                unrostered_judged: false,
                scheduler: None,
            },
        )
    });

    assert_eq!(alarm(&broker), first);
}

#[test_id(tqux3dg)]
#[test]
fn an_alarm_list_that_cannot_be_parsed_is_left_whole_and_nothing_is_raised_over_it() {
    let (broker, d) = (Broker::up(), testkit::TempDir::new("strand-topic-corrupt"));
    let list = d.path().join("strand-alarms");
    std::fs::write(&list, "{not json").unwrap();
    let writer = on(&broker);

    assert_eq!(escalate(&d, &writer), 0);

    assert_eq!(std::fs::read_to_string(&list).unwrap(), "{not json");
    assert_eq!(broker.retained("alarm/#"), vec![]);
    assert_eq!(escalated(&d), 0);
    assert_eq!(check(&d, &writer, vec![]), 0);
    assert_eq!(std::fs::read_to_string(&list).unwrap(), "{not json");

    std::fs::remove_file(&list).unwrap();
    until_held(&broker, 1, || escalate(&d, &writer));
    alarm(&broker);
}
