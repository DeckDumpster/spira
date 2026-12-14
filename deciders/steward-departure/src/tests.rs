use super::*;
use decider::{Asked as Answered, Facts};

fn turn(carry: &Carry, event: Event) -> Decision<Carry> {
    let facts = Facts::default();
    Decide::default().decide(&Input {
        event: &event,
        now_ms: 5_000,
        facts: Ok(&facts),
        delivered: &[],
        carried: carry,
        config: &Config,
    })
}

fn answered(carry: &Carry, name: &str, input: &str, outcome: Outcome) -> Decision<Carry> {
    let asked = Answered {
        name: name.into(),
        input: input.into(),
    };
    turn(carry, Event::Answered { asked, outcome })
}

fn owed(carry: &Carry, inputs: &str) -> Decision<Carry> {
    let snap = Snapshot {
        owed: vec![Owed {
            id: "sp-a".into(),
            inputs: inputs.into(),
            sent_back: None,
        }],
        ..Snapshot::default()
    };
    let body = serde_json::to_string(&snap).unwrap();
    answered(carry, OBSERVE, "", Outcome::Succeeded(body))
}

fn acts(d: &Decision<Carry>) -> Vec<&Request> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Request(r) if r.name == ACT => Some(r),
            _ => None,
        })
        .collect()
}

fn publication(d: &Decision<Carry>) -> Option<&Change> {
    d.effects.iter().find_map(|e| match e {
        Effect::Publish(c) => Some(c),
        _ => None,
    })
}

#[test_id(tv6yxyd)]
#[test]
fn a_failed_entry_is_retained_and_tried_again_only_on_new_inputs() {
    let first = owed(&Carry::default(), "h1 -");
    assert_eq!(acts(&first).len(), 1);
    let input = acts(&first)[0].input.clone();

    let failed = answered(
        &first.carry,
        ACT,
        &input,
        Outcome::Failed("refused: the brief fails.\nExit: mend it".into()),
    );
    let change = publication(&failed).expect("a condition is published");
    let line = &change.set["sp-a"].text;
    assert!(line.contains("sp-a") && line.contains("Exit: mend it"), "{line}");
    assert!(acts(&failed).is_empty(), "no ask and no retry on the same inputs");

    let same = owed(&failed.carry, "h1 -");
    assert!(acts(&same).is_empty() && publication(&same).is_none());

    let moved = owed(&same.carry, "h2 -");
    assert_eq!(acts(&moved).len(), 1);
    let done = answered(&moved.carry, ACT, &input, Outcome::Succeeded("done".into()));
    assert_eq!(publication(&done).expect("it clears").clear, ["sp-a"]);
}

#[test_id(tefd9kp)]
#[test]
fn an_entry_no_longer_owed_clears_what_was_retained() {
    let first = owed(&Carry::default(), "h1 -");
    let input = acts(&first)[0].input.clone();
    let failed = answered(&first.carry, ACT, &input, Outcome::Failed("x".into()));
    let body = serde_json::to_string(&Snapshot::default()).unwrap();
    let gone = answered(&failed.carry, OBSERVE, "", Outcome::Succeeded(body));
    assert_eq!(publication(&gone).expect("it clears").clear, ["sp-a"]);
    assert!(gone.carry.tried.is_empty() && gone.carry.failed.is_empty());
}

#[test_id(twyka27)]
#[test]
fn a_carrier_sent_back_is_published_as_a_condition() {
    let snap = Snapshot {
        owed: vec![Owed {
            id: "sp-a".into(),
            inputs: "h1 REWORK".into(),
            sent_back: Some("sp-c, which carried it, is REWORK".into()),
        }],
        ..Snapshot::default()
    };
    let body = serde_json::to_string(&snap).unwrap();
    let said = answered(&Carry::default(), OBSERVE, "", Outcome::Succeeded(body));
    let line = &publication(&said).expect("published").set["sp-a"].text;
    assert!(line.contains("sp-c"), "{line}");
}
