// The bead-sweep engine path: its row, composed from its directory's declaration, asks the running
// host program for what lies in files, which reads the queue's integration records and the scoped
// stops under the run directory; a program that is not running fails the read by name while
// another task still runs.

use std::sync::Arc;

use deciders::bead_sweep as bs;

use crate::{hour_of, other_task_ran_after, PROGRAM};

/// The store's side of the sweep: no rows, no beads, nothing terminal.
struct Empty;

impl runtime::facts::FactSource for Empty {
    fn fetch(&self, _: &str, asks: &[decider::Ask]) -> Result<decider::Facts, String> {
        let mut facts = decider::Facts::default();
        for ask in asks {
            if let decider::Ask::Read { fact, .. } = ask {
                facts.reads.insert(fact.clone(), "[]".to_string());
            }
        }
        Ok(facts)
    }
}

fn hour(up: bool) -> crate::Said {
    let root = testkit::TempDir::new("host-bead-sweep");
    let run = root.path().join("run");
    let queue = root.path().join("queue");
    std::fs::create_dir_all(run.join("scoped-stops")).unwrap();
    std::fs::create_dir_all(queue.join("app")).unwrap();
    std::fs::write(queue.join("app/integrations"), "int-1 sp-a sp-b\n").unwrap();
    std::fs::write(
        run.join("scoped-stops/reserve-sp-a.json"),
        r#"{"bead":"sp-a","owner":"o","reason":"r","until":"u","since":3}"#,
    )
    .unwrap();
    let queue = queue.to_string_lossy().into_owned();
    hour_of(
        bs::NAME,
        up,
        &run,
        &[(bs::INTERVAL_KEY, "61"), ("SPIRA_QUEUE_DIR", &queue)],
        Arc::new(Empty),
        Box::new(|_| None),
    )
}

#[test_id(t45vmr7)]
#[test]
fn the_running_program_reads_the_integrations_and_reservations_that_lie_in_files() {
    let said = hour(true);
    let read = said
        .iter()
        .find(|(n, _)| n == bs::OBSERVE)
        .unwrap_or_else(|| panic!("the read was asked: {said:#?}"));
    let body = read.1.as_ref().unwrap_or_else(|e| panic!("{e}: {said:#?}"));
    let files: bs::Files = serde_json::from_str(body).expect("the answer is the files");
    assert_eq!(
        files.carried,
        [(
            "int-1".to_string(),
            vec!["sp-a".to_string(), "sp-b".to_string()]
        )]
    );
    assert_eq!(
        files
            .reserved
            .iter()
            .map(|r| r.bead.as_str())
            .collect::<Vec<_>>(),
        ["sp-a"]
    );
}

#[test_id(tt465g6)]
#[test]
fn with_the_program_not_running_the_read_fails_naming_it_and_another_task_runs() {
    let said = hour(false);
    let at = said
        .iter()
        .position(|(n, _)| n == bs::OBSERVE)
        .expect("the read was asked");
    let why = said[at].1.as_ref().unwrap_err();
    assert!(why.contains(PROGRAM), "{why}");
    assert!(said.iter().all(|(n, _)| n != bs::REPAIR), "{said:#?}");
    assert!(other_task_ran_after(&said, at), "{said:#?}");
}
