//! A host for the program's tests: every answer from its fields, every call recorded.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use reconciler::Seams;
use reconciler_engine::core::RawStatus;
use spira_config::git_refs::Ref;

use crate::read::{Fences, Host};
use spira_otel::metrics::MetricsSink;

#[derive(Default)]
pub struct Fake {
    pub held: Option<String>,
    /// Mapped repositories, each checked out at its own name, with forge slug `o/<name>` and
    /// landing ref `local/main`.
    pub repos: Vec<String>,
    pub queued: Mutex<Vec<String>>,
    pub branches: Mutex<Option<Vec<(String, String)>>>,
    /// What each ref names, by ref; an unnamed one is unknown.
    pub shas: Mutex<BTreeMap<String, String>>,
    /// git's (exit, first line) by its arguments; anything else did not run.
    pub git: Mutex<BTreeMap<String, (i32, String)>>,
    pub stranded: Mutex<BTreeMap<String, Result<String, String>>>,
    pub fences: Mutex<Vec<(String, RawStatus)>>,
    pub ahead_since: Mutex<Option<u64>>,
    /// The run directory; with none nothing is kept between messages.
    pub run_dir: Option<PathBuf>,
    pub life: String,
    /// Called as the fences start, before they answer.
    pub on_fences: Option<Box<dyn Fn() + Send + Sync>>,
    /// Where the metrics go; none is a disabled sink.
    pub metrics_endpoint: Option<String>,
    pub retained: Mutex<BTreeMap<String, Vec<u8>>>,
    /// A program whose every run fails.
    pub failing: Option<String>,
    pub calls: Mutex<Vec<String>>,
    pub memo: Mutex<reconciler::Memo>,
}

impl Fake {
    pub fn mapped(names: &[&str]) -> Fake {
        Fake {
            repos: names.iter().map(|n| n.to_string()).collect(),
            ..Fake::default()
        }
    }

    pub fn answer(&self, args: &str, code: i32, first: &str) {
        self.git
            .lock()
            .unwrap()
            .insert(args.into(), (code, first.into()));
    }

    fn call(&self, line: String) {
        self.calls.lock().unwrap().push(line);
    }

    pub fn ran(&self) -> Vec<String> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|c| !c.starts_with("git "))
            .cloned()
            .collect()
    }

    pub fn git_calls(&self) -> usize {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.starts_with("git "))
            .count()
    }
}

impl Host for Fake {
    fn held(&self) -> Option<String> {
        self.held.clone()
    }

    fn repos(&self) -> Vec<(String, PathBuf)> {
        self.repos
            .iter()
            .map(|n| (n.clone(), PathBuf::from(n)))
            .collect()
    }

    fn landref(&self, name: &str) -> Option<String> {
        self.repos
            .iter()
            .any(|n| n == name)
            .then(|| "local/main".to_string())
    }

    fn queued(&self) -> Vec<String> {
        self.queued.lock().unwrap().clone()
    }

    fn spira_branches(&self, _repo: &Path) -> Option<Vec<(String, String)>> {
        self.branches.lock().unwrap().clone()
    }

    fn ref_sha(&self, _repo: &Path, name: &str) -> Ref {
        self.shas
            .lock()
            .unwrap()
            .get(name)
            .map_or(Ref::Unknown, |s| Ref::Sha(s.clone()))
    }

    fn git(&self, _repo: &Path, args: &[&str]) -> Option<(i32, String)> {
        let line = args.join(" ");
        self.call(format!("git {line}"));
        self.git.lock().unwrap().get(&line).cloned()
    }

    fn forge_slug(&self, repo: &Path) -> Option<String> {
        Some(format!("o/{}", repo.display()))
    }

    fn stranded_runners(&self, repo: &Path) -> Result<String, String> {
        self.stranded
            .lock()
            .unwrap()
            .get(&repo.display().to_string())
            .cloned()
            .unwrap_or_else(|| Ok(String::new()))
    }

    fn fences(&self) -> Result<Fences, String> {
        if let Some(hook) = &self.on_fences {
            hook();
        }
        Ok(Fences {
            checks: self.fences.lock().unwrap().clone(),
            ahead_since: *self.ahead_since.lock().unwrap(),
        })
    }

    fn run_dir(&self) -> Result<PathBuf, String> {
        self.run_dir.clone().ok_or_else(|| "no run dir".to_string())
    }

    fn life(&self) -> String {
        self.life.clone()
    }

    fn metrics(&self) -> MetricsSink {
        MetricsSink::new(
            self.metrics_endpoint.as_deref(),
            "fixture",
            std::time::Duration::from_secs(5),
        )
    }

    fn retained(&self) -> Result<BTreeMap<String, Vec<u8>>, String> {
        Ok(self.retained.lock().unwrap().clone())
    }

    fn run(&self, program: &str, args: &[&str]) -> Result<(), String> {
        self.call(format!("{program} {}", args.join(" ")).trim().to_string());
        match &self.failing {
            Some(p) if p == program => Err(format!("{program} failed")),
            _ => Ok(()),
        }
    }

    fn seams(&self) -> Result<Seams, String> {
        Ok(Seams::bare())
    }

    fn memo(&self) -> &Mutex<reconciler::Memo> {
        &self.memo
    }
}
