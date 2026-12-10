use decider::{Asked, Facts, Outcome};

use super::*;

const PERIOD_MS: u64 = 90_000;

fn turn(event: Event, now_ms: u64) -> Decision<()> {
    Decide.decide(&Input {
        event: &event,
        now_ms,
        facts: Ok(&Facts::default()),
        delivered: &[],
        carried: &(),
        config: &PERIOD_MS,
    })
}

#[test_id(tgnlfcg)]
#[test]
fn a_wake_asks_one_sample_probe_with_no_input_and_wakes_a_period_later() {
    let d = turn(Event::Woke, 4_000);
    let [Effect::Probe(probe)] = &d.effects[..] else {
        panic!("one probe: {:?}", d.effects)
    };
    assert_eq!(
        (probe.name.as_str(), probe.input.as_str(), probe.deadline_ms),
        (SAMPLE, "", 30_000)
    );
    assert_eq!(d.next_wake_ms, Some(4_000 + PERIOD_MS));
}

#[test_id(tp70nfz)]
#[test]
fn an_answer_of_any_outcome_asks_nothing_and_leaves_the_next_wake_to_the_period() {
    assert_eq!(turn(Event::Woke, 9_000).effects.len(), 1, "a wake at the same time does ask");
    for outcome in [
        Outcome::Succeeded("1 dwarf(s) and 0 hand scope(s): 3 series pushed".into()),
        Outcome::Failed("metrics push: refused".into()),
        Outcome::TimedOut { lost_at_restart: false },
        Outcome::TimedOut { lost_at_restart: true },
        Outcome::Shadowed,
    ] {
        let event = Event::Answered {
            asked: Asked { name: SAMPLE.into(), input: String::new() },
            outcome: outcome.clone(),
        };
        let d = turn(event, 9_000);
        assert_eq!((d.effects, d.next_wake_ms), (vec![], None), "{outcome:?}");
    }
}

#[test_id(t758j1s)]
#[test]
fn the_period_is_the_declared_key_in_seconds_and_a_value_that_is_not_positive_is_refused_by_name() {
    assert_eq!(Decide::configure(&Values::of([(PERIOD_KEY, "45")])), Ok(45_000));
    assert_eq!(Decide::period_ms(&45_000), 45_000);
    assert_eq!(Decide::min_gap_ms(&45_000), 45_000);
    for bad in ["0", "soon"] {
        let why = Decide::configure(&Values::of([(PERIOD_KEY, bad)])).unwrap_err();
        assert!(why.contains(PERIOD_KEY), "{why}");
    }
}
