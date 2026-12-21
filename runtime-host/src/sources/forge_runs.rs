//! Each finished run, read from the forge after its delivery: its tier times pushed to the metrics
//! store ([`forge_timings`](super::forge_timings)), and a workflow's latest `workflow_dispatch`
//! run retained on `run/<repo>/<workflow>`. Nothing is woken by it.

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use base64::Engine as _;
use runtime::sources::on_pool;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use spira_otel::metrics::MetricsSink;
use tokio::sync::Notify;
use tokio::time::timeout;

use super::forge_hook::{Counts, Reason, NAME};
use super::forge_release;
use super::forge_timings;
use crate::dial::Dial;
use crate::resident_topics::ResidentTopics;

/// The GitHub event announcing a run, and the run's own triggering event that is published.
pub const DELIVERY: &str = "workflow_run";
pub const DISPATCH: &str = "workflow_dispatch";
pub const PUSH: &str = "push";

/// Finished runs owed to the broker that are kept; the oldest goes first.
const OWED_CAP: usize = 128;
const DEADLINE: Duration = Duration::from_secs(5);

/// What the forge answers about one run of a repository. Blocking.
pub trait RunReader: Send + Sync {
    fn run(&self, slug: &str, run: u64) -> Result<Value, String>;
    /// The run's jobs, as `{jobs: [...]}`.
    fn jobs(&self, slug: &str, run: u64) -> Result<Value, String>;
    /// The annotations of one job, an array.
    fn annotations(&self, slug: &str, job: u64) -> Result<Value, String>;
    /// The printed log of one job.
    fn log(&self, slug: &str, job: u64) -> Result<String, String>;
    /// Whether `name` is a tag of the repository.
    fn is_tag(&self, slug: &str, name: &str) -> Result<bool, String>;
    /// The run's artifacts called `name`, as `{artifacts: [...]}`.
    fn artifacts(&self, slug: &str, run: u64, name: &str) -> Result<Value, String>;
    /// The zip of one artifact.
    fn download(&self, slug: &str, artifact: u64) -> Result<Vec<u8>, String>;
    /// The text of the file at `path` as of `sha`; `None` when there is no such file.
    fn file(&self, slug: &str, path: &str, sha: &str) -> Result<Option<String>, String>;
}

/// The forge's REST API under the App installation token.
pub struct GithubRuns {
    pub api: String,
}

impl GithubRuns {
    fn get(&self, route: &str) -> Result<(u16, Vec<u8>), String> {
        use gh_intake::ports::Http;
        let url = format!("{}/{route}", self.api.trim_end_matches('/'));
        gh_intake::real::RealHttp::from_broker()
            .get(&url, DEADLINE.as_secs())
            .map_err(|e| format!("{url}: {e}"))
    }

    fn json(&self, route: &str) -> Result<Value, String> {
        let (status, body) = self.get(route)?;
        if status != 200 {
            return Err(format!("{route}: status code {status}"));
        }
        serde_json::from_slice(&body).map_err(|e| format!("{route}: {e}"))
    }
}

impl RunReader for GithubRuns {
    fn run(&self, slug: &str, run: u64) -> Result<Value, String> {
        self.json(&format!("repos/{slug}/actions/runs/{run}")) // not a path: a GitHub API route
    }

    fn jobs(&self, slug: &str, run: u64) -> Result<Value, String> {
        self.json(&format!(
            // not a path: a GitHub API route
            "repos/{slug}/actions/runs/{run}/jobs?filter=latest&per_page=100"
        ))
    }

    fn annotations(&self, slug: &str, job: u64) -> Result<Value, String> {
        self.json(&format!(
            "repos/{slug}/check-runs/{job}/annotations?per_page=100"
        )) // not a path: a GitHub API route
    }

    fn log(&self, slug: &str, job: u64) -> Result<String, String> {
        let route = format!("repos/{slug}/actions/jobs/{job}/logs"); // not a path: a GitHub API route
        let (status, body) = self.get(&route)?;
        if status != 200 {
            return Err(format!("{route}: status code {status}"));
        }
        Ok(String::from_utf8_lossy(&body).into_owned())
    }

    fn is_tag(&self, slug: &str, name: &str) -> Result<bool, String> {
        let route = format!("repos/{slug}/git/ref/tags/{name}"); // not a path: a GitHub API route
        match self.get(&route)?.0 {
            200 => Ok(true),
            404 => Ok(false),
            other => Err(format!("{route}: status code {other}")),
        }
    }

    fn artifacts(&self, slug: &str, run: u64, name: &str) -> Result<Value, String> {
        self.json(&format!(
            // not a path: a GitHub API route
            "repos/{slug}/actions/runs/{run}/artifacts?name={name}&per_page=100"
        ))
    }

    fn download(&self, slug: &str, artifact: u64) -> Result<Vec<u8>, String> {
        let route = format!("repos/{slug}/actions/artifacts/{artifact}/zip"); // not a path: a GitHub API route
        let (status, body) = self.get(&route)?;
        if status != 200 {
            return Err(format!("{route}: status code {status}"));
        }
        Ok(body)
    }

    fn file(&self, slug: &str, path: &str, sha: &str) -> Result<Option<String>, String> {
        let route = format!("repos/{slug}/contents/{path}?ref={sha}"); // not a path: a GitHub API route
        let (status, body) = self.get(&route)?;
        match status {
            200 => {}
            404 => return Ok(None),
            other => return Err(format!("{route}: status code {other}")),
        }
        let answer: Value = serde_json::from_slice(&body).map_err(|e| format!("{route}: {e}"))?;
        let packed: String = answer["content"]
            .as_str()
            .ok_or_else(|| format!("{route}: no content"))?
            .split_whitespace()
            .collect();
        let text = base64::engine::general_purpose::STANDARD
            .decode(packed)
            .map_err(|e| format!("{route}: {e}"))?;
        Ok(Some(String::from_utf8_lossy(&text).into_owned()))
    }
}

/// A finished run a delivery announced and the broker has not yet been given.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Owed {
    pub repository: String,
    pub run: u64,
    pub delivery: String,
}

/// The value a topic holds, ordered by when its run finished.
#[derive(Serialize, Deserialize)]
struct Kept {
    at: u64,
    run: u64,
    value: Value,
}

/// What survives a restart: the runs still owed, and what each topic holds.
#[derive(Default, Serialize, Deserialize)]
struct Ledger {
    owed: VecDeque<Owed>,
    latest: BTreeMap<String, Kept>,
}

struct Finish {
    workflow: String,
    at: u64,
    run: u64,
    value: Value,
    dispatched: bool,
    branch: String,
}

/// `run`'s finish, `None` when it was neither dispatched nor pushed, and an error when the answer
/// does not show a finished run whole.
fn finish(run: &Value) -> Result<Option<Finish>, String> {
    let text = |v: &Value, what: &str| {
        v.as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .ok_or_else(|| format!("the run has no {what}"))
    };
    let event = text(&run["event"], "event")?;
    if event != DISPATCH && event != PUSH {
        return Ok(None);
    }
    if run["status"] != "completed" {
        return Err("the run is not completed".into());
    }
    let id = run["id"].as_u64().ok_or("the run has no id")?;
    let path = text(&run["path"], "workflow path")?;
    let file = path.split('@').next().unwrap_or_default();
    let workflow = file.rsplit('/').next().unwrap_or_default().to_string();
    let at = text(&run["updated_at"], "finish time")?;
    let at = reconciler_pure::clock::epoch_of_iso(&at).ok_or("the run's time does not parse")?;
    let value = json!({
        "run": id,
        "workflow": workflow,
        "conclusion": text(&run["conclusion"], "conclusion")?,
        "url": text(&run["html_url"], "url")?,
        "branch": run["head_branch"],
        "sha": text(&run["head_sha"], "sha")?,
        "actor": text(&run["actor"]["login"], "actor")?,
        "at": at,
    });
    Ok(Some(Finish {
        workflow,
        at,
        run: id,
        value,
        dispatched: event == DISPATCH,
        branch: run["head_branch"].as_str().unwrap_or_default().to_string(),
    }))
}

pub struct Runs {
    pub reader: Arc<dyn RunReader>,
    /// `None`: nothing is published.
    pub dial: Option<Dial>,
    /// Lowercase forge slug to the registered repository's name.
    pub names: BTreeMap<String, String>,
    /// `None`: no artifact is read.
    metrics: Option<MetricsSink>,
    run_dir: PathBuf,
    writing: Mutex<()>,
    publisher: Mutex<Option<ResidentTopics>>,
    kick: Notify,
}

impl Runs {
    pub fn new(
        reader: Arc<dyn RunReader>,
        dial: Option<Dial>,
        names: BTreeMap<String, String>,
        metrics_endpoint: Option<&str>,
        run_dir: PathBuf,
    ) -> Self {
        Runs {
            reader,
            dial,
            names,
            metrics: metrics_endpoint
                .filter(|e| !e.trim().is_empty())
                .map(|e| MetricsSink::for_component(Some(e), "spira-runtime")),
            run_dir,
            writing: Mutex::new(()),
            publisher: Mutex::new(None),
            kick: Notify::new(),
        }
    }

    /// A cause to try what is owed again.
    pub(crate) fn kick(&self) {
        self.kick.notify_one();
    }

    fn held(&self) -> MutexGuard<'_, ()> {
        self.writing.lock().unwrap_or_else(|e| e.into_inner()) // loop-safe: taken only on the pool
    }

    fn read_ledger(&self) -> std::io::Result<Ledger> {
        match std::fs::read(self.run_dir.join("forge-hook").join("runs.json")) {
            Ok(b) => Ok(serde_json::from_slice(&b).unwrap_or_default()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Ledger::default()),
            Err(e) => Err(e),
        }
    }

    fn edit_ledger(&self, edit: impl FnOnce(&mut Ledger)) -> std::io::Result<()> {
        let _held = self.held();
        let mut ledger = self.read_ledger()?;
        edit(&mut ledger);
        let dir = self.run_dir.join("forge-hook");
        std::fs::create_dir_all(&dir)?;
        let staged = dir.join("runs.tmp");
        std::fs::write(&staged, serde_json::to_vec(&ledger)?)?;
        std::fs::rename(staged, dir.join("runs.json"))
    }

    /// Keeps `owed` until the broker has it. Blocking.
    pub(crate) fn owe(&self, owed: Owed) -> std::io::Result<()> {
        self.edit_ledger(|l| {
            l.owed
                .retain(|o| (&o.repository, o.run) != (&owed.repository, owed.run));
            l.owed.push_back(owed);
            while l.owed.len() > OWED_CAP {
                l.owed.pop_front();
            }
        })
    }

    fn settle(&self, done: &Owed) -> std::io::Result<()> {
        self.edit_ledger(|l| l.owed.retain(|o| o != done))
    }

    /// Runs `with` on the publisher, built at first use holding every kept value, which each
    /// connect then says again. Blocking.
    fn on_publisher<T>(
        &self,
        dial: &Dial,
        with: impl FnOnce(&ResidentTopics) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut publisher = self.publisher.lock().unwrap_or_else(|e| e.into_inner()); // loop-safe: taken only on the pool
        let topics = match publisher.take() {
            Some(t) => t,
            None => {
                let source = crate::pr_topics::source_publisher(dial).map_err(|e| e.to_string())?;
                let topics = ResidentTopics::new(source);
                let kept = {
                    let _held = self.held();
                    self.read_ledger().map_err(|e| e.to_string())?.latest
                };
                topics.hold(kept.into_iter().map(|(t, k)| (t, k.value)).collect());
                topics.connect();
                topics
            }
        };
        with(publisher.insert(topics))
    }

    /// Says what the last process kept, to a broker that may have lost it. Blocking.
    fn restore(&self) -> Result<(), String> {
        let Some(dial) = &self.dial else {
            return Ok(());
        };
        let any = {
            let _held = self.held();
            !self
                .read_ledger()
                .map_err(|e| e.to_string())?
                .latest
                .is_empty()
        };
        if any {
            self.on_publisher(dial, |_| Ok(()))?;
        }
        Ok(())
    }

    /// Retains `value` on `topic` unless that topic already holds a finish as late. Blocking.
    fn publish(&self, topic: String, finish: &Finish, value: &Value) -> Result<(), String> {
        let Some(dial) = &self.dial else {
            return Ok(());
        };
        let later = {
            let _held = self.held();
            let ledger = self.read_ledger().map_err(|e| e.to_string())?;
            ledger
                .latest
                .get(&topic)
                .is_some_and(|k| (k.at, k.run) >= (finish.at, finish.run))
        };
        if later {
            return Ok(());
        }
        self.on_publisher(dial, |t| t.publish_one(&topic, value))?;
        let kept = Kept {
            at: finish.at,
            run: finish.run,
            value: value.clone(),
        };
        self.edit_ledger(|l| {
            l.latest.insert(topic, kept);
        })
        .map_err(|e| e.to_string())
    }

    /// Publishes what `run`, read from the forge, finished as: its latest value when it was
    /// dispatched, and its release event when it is a release run. The reason it was dropped,
    /// when it was neither. Blocking.
    fn publish_finish(
        &self,
        slug: &str,
        name: &str,
        finish: &Finish,
        run: &Value,
    ) -> Result<Option<Reason>, String> {
        let topic = |family: &str| {
            format!(
                "{family}/{}/{}",
                spira_pub::segment(name),
                spira_pub::segment(&finish.workflow)
            )
        };
        let mut dropped = Some(Reason::Kind);
        if finish.dispatched {
            self.publish(topic("run"), finish, &finish.value)?;
            dropped = None;
        }
        let tag = if finish.dispatched {
            None
        } else {
            self.reader
                .is_tag(slug, &finish.branch)?
                .then_some(finish.branch.as_str())
        };
        if !finish.dispatched && tag.is_none() {
            return Ok(dropped);
        }
        if let Some(mut event) = forge_release::evaluate(self.reader.as_ref(), slug, run, tag)? {
            event["repository"] = json!(name);
            event["workflow"] = json!(finish.workflow);
            event["at"] = json!(finish.at);
            event["summary"] = json!(forge_release::summary(&event, name, &finish.workflow));
            self.publish(topic("release-run"), finish, &event)?;
            dropped = None;
        }
        Ok(dropped)
    }

    /// Pushes the run's tier times, and says whether it had anything to push. Blocking.
    fn push_timings(&self, slug: &str, name: &str, run: &Value) -> Result<bool, String> {
        let Some(sink) = &self.metrics else {
            return Ok(false);
        };
        let samples = forge_timings::samples(self.reader.as_ref(), slug, name, run)?;
        if samples.is_empty() {
            return Ok(false);
        }
        sink.try_push_series(&samples)
            .map_err(|e| format!("tier times not pushed: {e}"))?;
        Ok(true)
    }

    /// Tries each owed run once. What cannot be read or published stays owed and is counted.
    async fn pass(self: &Arc<Self>, counts: &Counts) {
        let runs = self.clone();
        let owed = on_pool(
            "forge runs owed",
            Arc::new(move || {
                let _held = runs.held();
                runs.read_ledger().map(|l| l.owed)
            }),
        )
        .await;
        let owed = match owed {
            Ok(Ok(o)) => o,
            Ok(Err(e)) => return say(format!("owed runs not read: {e}")).await,
            Err(e) => return say(format!("owed runs not read: {e}")).await,
        };
        for o in owed {
            if let Err(why) = self.one(&o, counts).await {
                counts.note(Reason::RunUnread).await;
                say(format!("run {} of {}: {why}", o.run, o.repository)).await;
            }
        }
    }

    async fn published(
        self: &Arc<Self>,
        slug: &str,
        name: &str,
        run: &Arc<Value>,
    ) -> Result<Option<Reason>, String> {
        let Some(f) = finish(run)?.map(Arc::new) else {
            return Ok(Some(Reason::Kind));
        };
        let (runs, slug, name, run) = (
            self.clone(),
            slug.to_string(),
            name.to_string(),
            run.clone(),
        );
        on_pool(
            "forge run publish",
            Arc::new(move || runs.publish_finish(&slug, &name, &f, &run)),
        )
        .await
        .map_err(|e| e.to_string())?
    }

    async fn one(self: &Arc<Self>, owed: &Owed, counts: &Counts) -> Result<(), String> {
        let finished = match self.names.get(&owed.repository) {
            None => Some(Reason::Repository),
            Some(name) => {
                let (runs, slug, id) = (self.clone(), owed.repository.clone(), owed.run);
                let read = on_pool("forge run", Arc::new(move || runs.reader.run(&slug, id)));
                let run = timeout(DEADLINE, read)
                    .await
                    .map_err(|_| "the forge did not answer within its deadline".to_string())?
                    .map_err(|e| e.to_string())??;
                let run = Arc::new(run);
                // Neither waits on the other: the run stays owed until both are done.
                let published = self.published(&owed.repository, name, &run).await;
                let (runs, name, slug) = (self.clone(), name.clone(), owed.repository.clone());
                let timed = on_pool(
                    "forge run timings",
                    Arc::new(move || runs.push_timings(&slug, &name, &run)),
                )
                .await
                .map_err(|e| e.to_string())?;
                let (published, timed) = (published?, timed?);
                published.filter(|_| !timed)
            }
        };
        if let Some(dropped) = finished {
            counts.note(dropped).await;
        }
        let (runs, done) = (self.clone(), owed.clone());
        on_pool("forge run settled", Arc::new(move || runs.settle(&done)))
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())
    }

    /// Restores what was kept, then one pass at the start and one after each kick.
    pub(crate) async fn serve(self: Arc<Self>, counts: Arc<Counts>) {
        let runs = self.clone();
        match on_pool("forge runs restored", Arc::new(move || runs.restore())).await {
            Ok(Ok(())) => {}
            Ok(Err(why)) => say(format!("kept runs not restored: {why}")).await,
            Err(e) => say(format!("kept runs not restored: {e}")).await,
        }
        loop {
            self.pass(&counts).await;
            self.kick.notified().await;
        }
    }
}

async fn say(what: String) {
    let line = crate::stamped(&format!("spira-runtime: source {NAME}: {what}"));
    let _ = on_pool("source", Arc::new(move || eprintln!("{line}"))).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(edit: impl FnOnce(&mut Value)) -> Value {
        let mut v = json!({
            "id": 7, "event": "workflow_dispatch", "status": "completed", "conclusion": "failure",
            "html_url": "https://forge.test/o/r/actions/runs/7", "head_branch": "main",
            "head_sha": "abc", "actor": {"login": "someone"},
            "path": ".github/workflows/deploy.yml@refs/heads/main",
            "updated_at": "1970-01-01T00:01:00Z",
        });
        edit(&mut v);
        v
    }

    #[test_id(tnx5iia)]
    #[test]
    fn a_finish_is_named_by_its_workflows_file_and_carries_the_forges_own_words() {
        let f = finish(&run(|_| {})).unwrap().unwrap();
        assert_eq!(f.workflow, "deploy.yml");
        assert_eq!((f.at, f.run), (60, 7));
        assert_eq!(f.value["conclusion"], "failure");
    }

    #[test_id(tvv4tia)]
    #[test]
    fn a_run_neither_dispatched_nor_pushed_is_not_a_finish_and_one_read_in_part_is_an_error() {
        let pushed = finish(&run(|v| v["event"] = json!("push")))
            .unwrap()
            .unwrap();
        assert!(!pushed.dispatched);
        assert_eq!(pushed.branch, "main");
        for event in ["pull_request", "schedule"] {
            assert!(finish(&run(|v| v["event"] = json!(event)))
                .unwrap()
                .is_none());
        }
        assert!(finish(&run(|v| v["conclusion"] = Value::Null)).is_err());
        assert!(finish(&run(|v| v["status"] = json!("in_progress"))).is_err());
        assert!(finish(&json!({"message": "Not Found"})).is_err());
    }
}
