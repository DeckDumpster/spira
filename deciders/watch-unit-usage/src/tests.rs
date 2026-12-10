use decider::{Asked, Facts, Outcome};

use super::*;

fn turn(event: Event, now_ms: u64) -> Decision<()> {
    Decide.decide(&Input {
        event: &event,
        now_ms,
        facts: Ok(&Facts::default()),
        delivered: &[],
        carried: &(),
        config: &(),
    })
}

#[test_id(thfx4tp)]
#[test]
fn a_wake_asks_one_sample_probe_with_no_input_and_wakes_sixty_seconds_later() {
    let d = turn(Event::Woke, 4_000);
    let [Effect::Probe(probe)] = &d.effects[..] else {
        panic!("one probe: {:?}", d.effects)
    };
    assert_eq!(
        (probe.name.as_str(), probe.input.as_str(), probe.deadline_ms),
        (SAMPLE, "", 30_000)
    );
    assert_eq!(d.next_wake_ms, Some(4_000 + 60_000));
}

#[test_id(t51v5zf)]
#[test]
fn an_answer_of_any_outcome_asks_nothing_and_leaves_the_next_wake_to_the_period() {
    assert_eq!(turn(Event::Woke, 9_000).effects.len(), 1, "a wake at the same time does ask");
    for outcome in [
        Outcome::Succeeded("3 unit(s): 12 series pushed".into()),
        Outcome::Failed("store down".into()),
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

#[test_id(tv3wdpb)]
#[test]
fn the_period_and_the_least_gap_are_sixty_seconds_whatever_the_config() {
    assert_eq!((Decide::period_ms(&()), Decide::min_gap_ms(&())), (60_000, 60_000));
    assert_eq!(Decide::configure(&Values::default()), Ok(()));
}
