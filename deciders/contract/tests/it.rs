//! A decider declaring control-store reads in this file alone is handed what the store printed,
//! through the scheduler's own fact source: no contract crate names the reads.

use std::collections::BTreeMap;
use std::sync::Arc;

use decider::{Arg, Ask, Decider, Decision, Effect, Facts, Input, Values};
use runtime::taskrig::TaskRig;
use runtime_host::facts::StoreFacts;
use serde::{Deserialize, Serialize};
use testkit::lc_store::LcStore;

#[derive(Default, PartialEq, Serialize, Deserialize)]
struct Carry {
    id: String,
    head: String,
    after: String,
}

struct Counts {
    asks: Vec<Ask>,
}

impl Default for Counts {
    fn default() -> Self {
        Counts {
            asks: vec![
                Ask::read("head", vec![Arg::text("event-seq"), Arg::text("--head")]),
                Ask::read(
                    "after",
                    vec![
                        Arg::text("list"),
                        Arg::text("--ids"),
                        Arg::carried("/id", "sp-first"), // not a path: a JSON pointer into the carry
                    ],
                ),
            ],
        }
    }
}

fn printed(facts: &Facts, fact: &str) -> String {
    facts.read(fact).expect("the read was made").to_string()
}

impl Decider for Counts {
    type State = Carry;
    type Config = ();

    fn configure(_: &Values) -> Result<(), String> {
        Ok(())
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, ()>) -> Decision<Carry> {
        let facts = input.facts.expect("the store answered");
        Decision {
            effects: Vec::<Effect>::new(),
            carry: Carry {
                id: "sp-second".to_string(),
                head: printed(facts, "head"),
                after: printed(facts, "after"),
            },
            next_wake_ms: None,
        }
    }
}

fn carry_of(rig: &TaskRig) -> Carry {
    let tag = "counts.state";
    let body = rig
        .journaled()
        .iter()
        .rev()
        .find(|e| e.kind.tag == tag)
        .map(|e| e.kind.body.clone())
        .expect("the task carried");
    serde_json::from_str(&body).expect("the carry is json")
}

#[test_id(tk2n7rx)]
#[test]
fn a_decider_declaring_reads_no_contract_crate_names_is_handed_what_the_store_printed_with_the_carry_in_the_argument(
) {
    let store = LcStore::serving("contract-reads");
    store.claimed("sp-first", 1);
    store.claimed("sp-second", 1);
    let reg = task_kernel::decide::registration::<Counts>("counts", &[], &[], &BTreeMap::new());
    let (_, stream, tick) = task_kernel::decide::boot("counts");
    let mut rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .with_facts(Arc::new(StoreFacts {
            lc_socket: store.socket().to_path_buf(),
            bound: runtime_host::facts::FETCH_BOUND,
        }));
    rig.tick(stream, tick.clone()).expect("the tick runs");
    let first = carry_of(&rig);
    let head: serde_json::Value = serde_json::from_str(&first.head).expect("the store printed json");
    assert!(head["seq"].as_u64() > Some(0), "{head}");
    assert_eq!(first.after, store.ok(&["list", "--ids", "sp-first"]).trim());
    rig.boot_again().expect("the second tick runs");
    let second = carry_of(&rig);
    assert_eq!(second.after, store.ok(&["list", "--ids", "sp-second"]).trim());
    assert_ne!(first.after, second.after, "the argument followed the carry");
    let read: serde_json::Value =
        serde_json::from_str(&store.ok(&["task-reads"])).expect("task-reads is json");
    assert!(
        read.get("counts").is_some(),
        "the scheduler made the reads under the task's name: {read}"
    );
}
