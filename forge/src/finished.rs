//! A completed run's jobs, annotations and artifacts do not change, so the answer derived from
//! them is held and given again. A rerun keeps the run id and raises the attempt.

use crate::cmds::Out;
use crate::ports::{Gh, GhOut, Proc};
use serde_json::Value;
use std::cell::Cell;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

/// Answers held at once; the oldest goes first.
pub const MAX_HELD: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Key {
    verb: &'static str,
    repo: PathBuf,
    workflow: String,
    branch: String,
    run_id: u64,
    attempt: u64,
}

impl Key {
    /// The key of one `gh run list` row; None unless the row says which attempt of which run
    /// it is and that the attempt is over.
    pub fn of(
        verb: &'static str,
        repo: &Path,
        workflow: &str,
        branch: &str,
        run: &Value,
    ) -> Option<Key> {
        if run.get("status")?.as_str()? != "completed" {
            return None;
        }
        Some(Key {
            verb,
            repo: repo.to_path_buf(),
            workflow: workflow.to_string(),
            branch: branch.to_string(),
            run_id: run.get("databaseId")?.as_u64()?,
            attempt: run.get("attempt")?.as_u64()?,
        })
    }
}

#[derive(Default)]
pub struct Finished {
    held: Mutex<VecDeque<(Key, Out)>>,
}

impl Finished {
    pub const fn new() -> Self {
        Finished {
            held: Mutex::new(VecDeque::new()),
        }
    }

    fn held(&self) -> MutexGuard<'_, VecDeque<(Key, Out)>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn get(&self, key: &Key) -> Option<Out> {
        self.held()
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, out)| out.clone())
    }

    pub fn keep(&self, key: Key, out: &Out) {
        let mut held = self.held();
        held.retain(|(k, _)| *k != key);
        while held.len() >= MAX_HELD {
            held.pop_front();
        }
        held.push_back((key, out.clone()));
    }
}

/// The reads behind one answer: an answer with a failed read among them is derived again next
/// time, never held.
pub struct Witness<'a> {
    gh: &'a dyn Gh,
    proc: &'a dyn Proc,
    failed: Cell<bool>,
}

impl<'a> Witness<'a> {
    pub fn new(gh: &'a dyn Gh, proc: &'a dyn Proc) -> Self {
        Witness {
            gh,
            proc,
            failed: Cell::new(false),
        }
    }

    pub fn all_answered(&self) -> bool {
        !self.failed.get()
    }

    /// A read that failed other than by a program's exit code.
    pub fn missed(&self) {
        self.failed.set(true);
    }

    fn saw(&self, out: GhOut) -> GhOut {
        if !out.ok() {
            self.missed();
        }
        out
    }
}

impl Gh for Witness<'_> {
    fn call(&self, repo: Option<&Path>, args: &[&str]) -> GhOut {
        self.saw(self.gh.call(repo, args))
    }
    fn call_merged(&self, repo: Option<&Path>, args: &[&str], input: Option<&[u8]>) -> GhOut {
        self.saw(self.gh.call_merged(repo, args, input))
    }
    fn change(&self, repo: Option<&Path>, args: &[&str]) -> GhOut {
        self.saw(self.gh.change(repo, args))
    }
    fn change_merged(&self, repo: Option<&Path>, args: &[&str], input: Option<&[u8]>) -> GhOut {
        self.saw(self.gh.change_merged(repo, args, input))
    }
}

impl Proc for Witness<'_> {
    fn run(&self, program: &str, args: &[&str], input: Option<&[u8]>) -> (i32, Vec<u8>) {
        let (code, out) = self.proc.run(program, args, input);
        if code != 0 {
            self.missed();
        }
        (code, out)
    }
}
