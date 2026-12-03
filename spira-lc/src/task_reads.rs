//! The key prefixes each runtime task has read, kept at `task-reads/<task>` so the runtime can hold
//! a task's declared store reads to what it reads. A pair is written the first time it is seen since
//! this process started; a repeat writes nothing.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use serde_json::{json, Value};
use state_store::{Backend, Compare, Object, Request, Txn};

use crate::control::store::Store;
use crate::control::keys;

/// A name the runtime sends that is not a row of its task table.
const NOT_A_ROW: &[&str] = &["store-watch"];

/// Whether a request of `verb` under `task` is a task's read to record.
pub(crate) fn recorded(task: &str, verb: &str) -> bool {
    !task.is_empty() && verb != "journal" && !NOT_A_ROW.contains(&task)
}

#[derive(Default)]
pub(crate) struct TaskReads {
    seen: Mutex<BTreeSet<(String, String)>>,
    started: Mutex<BTreeSet<String>>,
}

impl TaskReads {
    /// Writes the prefixes of `task` not yet seen into its set; a failed write is tried again by the next request.
    pub(crate) fn note<B: Backend>(&self, store: &Store<B>, task: &str, prefixes: &[String]) -> Result<(), String> {
        let fresh: Vec<&String> = {
            let seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
            prefixes.iter().filter(|p| !seen.contains(&(task.to_string(), (*p).clone()))).collect()
        };
        if fresh.is_empty() {
            return Ok(());
        }
        let key = keys::task_reads(task);
        let contract = store.contract();
        for attempt in 0..8 {
            let held = contract.get(&key).map_err(|e| e.to_string())?;
            let first = !self.started.lock().unwrap_or_else(|e| e.into_inner()).contains(task);
            let mut set: BTreeSet<String> = if first { BTreeSet::new() } else { held.as_ref().map(|i| prefixes_of(&i.value.data)).unwrap_or_default() };
            let before = held.as_ref().map(|i| prefixes_of(&i.value.data));
            set.extend(fresh.iter().map(|p| (*p).clone()));
            if before.as_ref() != Some(&set) {
                let txn = Txn::new().when(Compare::ModRev(key.clone(), held.as_ref().map(|i| i.mod_rev))).put(&key, Object::new(json!({ "prefixes": set })));
                let req = Request::new(&format!("task-reads/{task}/{}/{attempt}", set.iter().cloned().collect::<Vec<_>>().join(",")), "spira-lc", "lc.task-reads");
                if !contract.txn(&txn, &req).map_err(|e| e.to_string())?.succeeded {
                    continue;
                }
            }
            let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
            seen.extend(fresh.iter().map(|p| (task.to_string(), (*p).clone())));
            self.started.lock().unwrap_or_else(|e| e.into_inner()).insert(task.to_string());
            return Ok(());
        }
        Err(format!("{key} kept moving under 8 attempts"))
    }
}

fn prefixes_of(data: &Value) -> BTreeSet<String> {
    data["prefixes"].as_array().into_iter().flatten().filter_map(|p| p.as_str().map(str::to_string)).collect()
}

/// `task-reads`: every task's recorded prefixes as `{"<task>": ["<prefix>", ...]}`.
pub(crate) fn answer<B: Backend>(store: &Store<B>) -> (i32, String) {
    let mut all: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut after: Option<String> = None;
    loop {
        let head = match store.contract().head() {
            Ok(h) => h,
            Err(e) => return (2, format!("task-reads: cannot tell: {e}")),
        };
        let page = match store.contract().range_at(keys::TASK_READS, after.as_deref(), 200, head) {
            Ok(p) => p,
            Err(e) => return (2, format!("task-reads: cannot tell: {e}")),
        };
        for item in &page {
            let task = item.key.trim_start_matches(keys::TASK_READS).replace("%2F", "/").replace("%25", "%");
            all.insert(task, prefixes_of(&item.value.data).into_iter().collect());
        }
        if page.len() < 200 {
            return (0, json!(all).to_string());
        }
        after = page.last().map(|i| i.key.clone());
    }
}

pub(crate) fn run() -> (i32, String) {
    match crate::control::served::store() {
        Ok(store) => answer(&store),
        Err(e) => (2, format!("task-reads: cannot tell: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use state_store::{Config, Contract, MemBackend, Ports};

    fn store() -> Store<MemBackend> {
        let clock = runtime::ports::VirtualClock::new(1_000);
        Store::new(Contract::open(MemBackend::new(), Ports::virtual_clock(&clock), Config { min_lock_ttl_ms: 1_000 }).unwrap(), 1_000)
    }

    fn p(s: &[&str]) -> Vec<String> {
        s.iter().map(|s| s.to_string()).collect()
    }

    #[test_id(tp5ye1u)]
    #[test]
    fn a_later_prefix_joins_the_tasks_set_and_the_whole_answer_pages_with_names_that_need_escaping() {
        let (store, reads) = (store(), TaskReads::default());
        reads.note(&store, "a/b%c", &p(&["lifecycle/"])).unwrap();
        reads.note(&store, "a/b%c", &p(&["planning/"])).unwrap();
        for n in 0..230 {
            reads.note(&store, &format!("t{n:03}"), &p(&["asks/"])).unwrap();
        }
        let (code, out) = answer(&store);
        assert_eq!(code, 0, "{out}");
        let all: BTreeMap<String, Vec<String>> = serde_json::from_str(&out).unwrap();
        assert_eq!(all.len(), 231);
        assert_eq!(all["a/b%c"], ["lifecycle/", "planning/"], "the second prefix joined the first");
    }

    #[test_id(tlhednn)]
    #[test]
    fn a_new_process_replaces_the_stored_set_with_its_first_note_and_merges_after() {
        let store = store();
        TaskReads::default().note(&store, "t", &p(&["requests/call:1-2-3/", "lifecycle/"])).unwrap();
        let reads = TaskReads::default();
        let held = |s: &Store<MemBackend>| -> Vec<String> { serde_json::from_str::<BTreeMap<String, Vec<String>>>(&answer(s).1).unwrap().remove("t").unwrap() };
        reads.note(&store, "t", &p(&["planning/"])).unwrap();
        assert_eq!(held(&store), ["planning/"]);
        reads.note(&store, "t", &p(&["asks/"])).unwrap();
        assert_eq!(held(&store), ["asks/", "planning/"]);
    }

    #[test_id(t2nfa9j)]
    #[test]
    fn a_name_the_runtime_sends_that_is_no_row_and_the_journal_are_not_recorded() {
        assert!(recorded("claim-count", "list"));
        assert!(!recorded("claim-count", "journal"));
        assert!(!recorded("store-watch", "list"));
        assert!(!recorded("", "list"));
    }
}

