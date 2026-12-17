//! The key prefixes each runtime task has read, kept at `task-reads/<task>` so the runtime can hold
//! a task's declared store reads to what it reads. The stored sets hold only what the serving process
//! recorded: its first note deletes every set an earlier process wrote, and a pair is written the
//! first time it is seen since; a repeat writes nothing.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use serde_json::{json, Value};
use state_store::{Backend, Compare, Object, Request, Txn};

use crate::control::keys;
use crate::control::store::Store;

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
    cleared: Mutex<bool>,
}

impl TaskReads {
    /// Writes the prefixes of `task` not yet seen into its set; a failed write is tried again by the next request.
    pub(crate) fn note<B: Backend>(
        &self,
        store: &Store<B>,
        task: &str,
        prefixes: &[String],
    ) -> Result<(), String> {
        let fresh: Vec<&String> = {
            let seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
            prefixes
                .iter()
                .filter(|p| !seen.contains(&(task.to_string(), (*p).clone())))
                .collect()
        };
        if fresh.is_empty() {
            return Ok(());
        }
        let key = keys::task_reads(task);
        let contract = store.contract();
        let mut cleared = self.cleared.lock().unwrap_or_else(|e| e.into_inner());
        if !*cleared {
            Self::clear_others(store, &key)?;
            *cleared = true;
        }
        drop(cleared);
        for attempt in 0..8 {
            let held = contract.get(&key).map_err(|e| e.to_string())?;
            let first = !self
                .started
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(task);
            let mut set: BTreeSet<String> = if first {
                BTreeSet::new()
            } else {
                held.as_ref()
                    .map(|i| prefixes_of(&i.value.data))
                    .unwrap_or_default()
            };
            let before = held.as_ref().map(|i| prefixes_of(&i.value.data));
            set.extend(fresh.iter().map(|p| (*p).clone()));
            if before.as_ref() != Some(&set) {
                let txn = Txn::new()
                    .when(Compare::ModRev(
                        key.clone(),
                        held.as_ref().map(|i| i.mod_rev),
                    ))
                    .put(&key, Object::new(json!({ "prefixes": set })));
                let head = contract.head().map_err(|e| e.to_string())?;
                let req = Request::new(
                    &format!(
                        "task-reads/{task}/{}/{head}/{attempt}",
                        set.iter().cloned().collect::<Vec<_>>().join(",")
                    ),
                    "spira-lc",
                    "lc.task-reads",
                );
                if !contract
                    .txn(&txn, &req)
                    .map_err(|e| e.to_string())?
                    .succeeded
                {
                    continue;
                }
            }
            let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
            seen.extend(fresh.iter().map(|p| (task.to_string(), (*p).clone())));
            self.started
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(task.to_string());
            return Ok(());
        }
        Err(format!("{key} kept moving under 8 attempts"))
    }

    fn clear_others<B: Backend>(store: &Store<B>, keep: &str) -> Result<(), String> {
        let contract = store.contract();
        let mut stale: Vec<String> = Vec::new();
        let mut after: Option<String> = None;
        loop {
            let head = contract.head().map_err(|e| e.to_string())?;
            let page = contract
                .range_at(keys::TASK_READS, after.as_deref(), 200, head)
                .map_err(|e| e.to_string())?;
            stale.extend(page.iter().map(|i| i.key.clone()).filter(|k| k != keep));
            if page.len() < 200 {
                break;
            }
            after = page.last().map(|i| i.key.clone());
        }
        let head = contract.head().map_err(|e| e.to_string())?;
        for (n, chunk) in stale.chunks(100).enumerate() {
            let txn = chunk.iter().fold(Txn::new(), |t, k| t.delete(k));
            let req = Request::new(
                &format!("task-reads/clear/{head}/{n}"),
                "spira-lc",
                "lc.task-reads",
            );
            contract.txn(&txn, &req).map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}

fn prefixes_of(data: &Value) -> BTreeSet<String> {
    data["prefixes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| p.as_str().map(str::to_string))
        .collect()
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
        let page = match store
            .contract()
            .range_at(keys::TASK_READS, after.as_deref(), 200, head)
        {
            Ok(p) => p,
            Err(e) => return (2, format!("task-reads: cannot tell: {e}")),
        };
        for item in &page {
            let task = item
                .key
                .trim_start_matches(keys::TASK_READS)
                .replace("%2F", "/")
                .replace("%25", "%");
            all.insert(task, prefixes_of(&item.value.data).into_iter().collect());
        }
        if page.len() < 200 {
            return (0, json!(all).to_string());
        }
        after = page.last().map(|i| i.key.clone());
    }
}

pub(crate) fn run(host: &crate::control::served::Host) -> (i32, String) {
    match host.store() {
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
        Store::new(
            Contract::open(
                MemBackend::new(),
                Ports::virtual_clock(&clock),
                Config {
                    min_lock_ttl_ms: 1_000,
                },
            )
            .unwrap(),
            1_000,
        )
    }

    fn p(s: &[&str]) -> Vec<String> {
        s.iter().map(|s| s.to_string()).collect()
    }

    #[test_id(tp5ye1u)]
    #[test]
    fn a_later_prefix_joins_the_tasks_set_and_the_whole_answer_pages_with_names_that_need_escaping()
    {
        let (store, reads) = (store(), TaskReads::default());
        reads.note(&store, "a/b%c", &p(&["lifecycle/"])).unwrap();
        reads.note(&store, "a/b%c", &p(&["planning/"])).unwrap();
        for n in 0..230 {
            reads
                .note(&store, &format!("t{n:03}"), &p(&["asks/"]))
                .unwrap();
        }
        let (code, out) = answer(&store);
        assert_eq!(code, 0, "{out}");
        let all: BTreeMap<String, Vec<String>> = serde_json::from_str(&out).unwrap();
        assert_eq!(all.len(), 231);
        assert_eq!(
            all["a/b%c"],
            ["lifecycle/", "planning/"],
            "the second prefix joined the first"
        );
    }

    #[test_id(tlhednn)]
    #[test]
    fn a_new_process_replaces_the_stored_set_with_its_first_note_and_merges_after() {
        let store = store();
        TaskReads::default()
            .note(&store, "t", &p(&["requests/call:1-2-3/", "lifecycle/"]))
            .unwrap();
        let reads = TaskReads::default();
        let held = |s: &Store<MemBackend>| -> Vec<String> {
            serde_json::from_str::<BTreeMap<String, Vec<String>>>(&answer(s).1)
                .unwrap()
                .remove("t")
                .unwrap()
        };
        reads.note(&store, "t", &p(&["planning/"])).unwrap();
        assert_eq!(held(&store), ["planning/"]);
        reads.note(&store, "t", &p(&["asks/"])).unwrap();
        assert_eq!(held(&store), ["asks/", "planning/"]);
    }

    #[test_id(t4o9xzc)]
    #[test]
    fn an_earlier_processs_set_for_a_task_that_has_not_read_since_leaves_at_the_first_note() {
        let store = store();
        let earlier = TaskReads::default();
        earlier
            .note(&store, "a", &p(&["requests/call:1-2-3/"]))
            .unwrap();
        earlier.note(&store, "b", &p(&["lifecycle/"])).unwrap();
        TaskReads::default()
            .note(&store, "b", &p(&["planning/"]))
            .unwrap();
        let (code, out) = answer(&store);
        assert_eq!(code, 0, "{out}");
        let all: BTreeMap<String, Vec<String>> = serde_json::from_str(&out).unwrap();
        assert_eq!(
            all,
            BTreeMap::from([("b".to_string(), vec!["planning/".to_string()])])
        );
    }

    #[test_id(t7m06f0)]
    #[test]
    fn a_second_clear_with_the_same_stale_shape_still_deletes_it_and_so_does_a_clear_past_one_page()
    {
        let store = store();
        for round in 0..2 {
            let earlier = TaskReads::default();
            for n in 0..201 {
                earlier
                    .note(&store, &format!("t{n:03}"), &p(&["asks/"]))
                    .unwrap();
            }
            TaskReads::default()
                .note(&store, "only", &p(&["lifecycle/"]))
                .unwrap();
            let all: BTreeMap<String, Vec<String>> =
                serde_json::from_str(&answer(&store).1).unwrap();
            assert_eq!(all.keys().collect::<Vec<_>>(), ["only"], "round {round}");
        }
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
