//! A decider's store reads stay inside what its `task.toml` declares: each decider's reads are
//! made through the scheduler against a served store, and every prefix the store recorded for it
//! must start with one its declaration names as a wake or a read. As the wake audit does, a
//! declaration that names no prefix is not held to a list.

use std::collections::BTreeMap;
use std::sync::Arc;

use runtime::taskrig::TaskRig;
use runtime_host::facts::{StoreFacts, FETCH_BOUND};
use spira_runtime::groups;
use testkit::lc_store::LcStore;

/// The prefixes each task read, as the store recorded them.
fn read_by_task(store: &LcStore) -> BTreeMap<String, Vec<String>> {
    serde_json::from_str(&store.ok(&["task-reads"])).expect("task-reads is json")
}

fn declared(task: &str) -> Option<Vec<&'static str>> {
    let d = groups::DECLARED.iter().find(|d| d.name == task)?;
    let prefixes: Vec<&str> = d.wakes.iter().chain(d.reads).copied().collect();
    (!prefixes.is_empty()).then_some(prefixes)
}

fn undeclared(read: &BTreeMap<String, Vec<String>>) -> Vec<String> {
    let mut out = vec![];
    for (task, prefixes) in read {
        let Some(d) = declared(task) else {
            continue;
        };
        out.extend(
            prefixes
                .iter()
                .filter(|p| !d.iter().any(|w| p.starts_with(w)))
                .map(|p| format!("{task} {p}")),
        );
    }
    out
}

#[test_id(tm688r1)]
#[test]
fn every_store_read_a_decider_declares_falls_under_a_prefix_its_declaration_names() {
    let store = LcStore::serving("decider-reads");
    let settings = crate::settings();
    let mut made = vec![];
    for row in groups::all() {
        let reg = (row.build)(&settings);
        let reads = reg
            .facts
            .iter()
            .any(|a| matches!(a, decider::Ask::Read { .. }));
        if !reads || declared(row.name).is_none() {
            continue;
        }
        let (_, stream, tick) = (row.boot)();
        let mut rig = TaskRig::new(1, reg)
            .expect("the row boots")
            .with_facts(Arc::new(StoreFacts {
                lc_socket: store.socket().to_path_buf(),
                bound: FETCH_BOUND,
            }));
        rig.tick(stream, tick).expect("the tick runs");
        made.push(row.name);
    }
    let read = read_by_task(&store);
    let unrecorded: Vec<_> = made.iter().filter(|n| !read.contains_key(**n)).collect();
    assert!(
        !made.is_empty() && unrecorded.is_empty(),
        "every decider that declares a read is recorded reading, or silence proves nothing: \
         made {made:?}, unrecorded {unrecorded:?}"
    );
    assert_eq!(
        undeclared(&read),
        Vec::<String>::new(),
        "(task prefix) read and not declared in the decider's task.toml wakes or reads"
    );
}
