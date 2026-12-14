//! `steward-departure` through the scheduler's own call path: the decider composed as the
//! scheduler composes one, its observe and act answered by doubles.

use deciders::steward_departure as sd;
use runtime::taskrig::TaskRig;

use super::registration;

const DECLARATION: &str = include_str!("../task.toml");

#[test_id(ts6rss4)]
#[test]
fn a_failed_act_reaches_the_row_and_is_published_as_a_condition() {
    let (declared, reg) = registration::<sd::Decide>(DECLARATION, &[]);
    let owed = serde_json::to_string(&sd::Snapshot {
        owed: vec![sd::Owed {
            id: "sp-one".into(),
            inputs: "h1 -".into(),
            sent_back: None,
        }],
        ..sd::Snapshot::default()
    })
    .unwrap();
    let (_, stream, tick) = task_kernel::decide::boot(&declared.name);
    let mut rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .double(sd::OBSERVE, move |_| Ok(owed.clone()))
        .double(sd::ACT, |_| Err("refused: Exit: mend the brief".into()))
        .double("watch.publish", |_| Ok(String::new()));
    rig.tick(stream, tick).expect("a turn observes");
    rig.run_until_idle().expect("the answers land");

    let said: Vec<&str> = rig
        .requested()
        .iter()
        .filter(|q| q.name == "watch.publish")
        .map(|q| q.input.as_str())
        .collect();
    assert!(
        said.iter()
            .any(|s| s.contains("sp-one") && s.contains("mend the brief")),
        "{said:?}"
    );
}
