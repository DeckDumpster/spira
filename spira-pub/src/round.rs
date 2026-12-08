//! The retained `round/<repo>/<batch>` value: the round's latest event (`kind`, `by`, `at`,
//! `fields`, said by the queue) with, beside it, the running pass's `progress` (said by the
//! runner). Two processes say one value, so each takes [`lock`] and composes it from the two
//! kept halves: the event under `<run>/rounds/`, the progress under `<run>/round-topic/`, apart so
//! that a pass's progress wakes nothing that watches the rounds.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{json, Value};

use crate::{Class, Publisher, Retained, Values, CONNECT_DEADLINE};

/// Every round's topic.
pub const FILTER: &str = "round/+/+";

/// The field of the value that holds the pass's progress.
pub const PROGRESS: &str = "progress";

/// The longest a say waits for the broker to take it before the lock is let go.
pub const FLUSH: Duration = Duration::from_secs(1);

pub fn topic(repo: &str, batch: &str) -> String {
    format!("round/{repo}/{batch}")
}

/// One open round's kept value.
#[derive(Debug, Clone, PartialEq)]
pub struct Kept {
    pub repo: String,
    pub batch: String,
    pub event: Value,
}

impl Kept {
    pub fn topic(&self) -> String {
        topic(&self.repo, &self.batch)
    }
}

pub fn kept_path(run: &Path, batch: &str) -> PathBuf {
    run.join("rounds").join(format!("{batch}.event"))
}

pub fn read(path: &Path) -> Option<Kept> {
    let v: Value = serde_json::from_str(&fs::read_to_string(path).ok()?).ok()?;
    Some(Kept {
        repo: v["repo"].as_str()?.into(),
        batch: v["batch"].as_str()?.into(),
        event: v["event"].clone(),
    })
}

pub fn kept(run: &Path) -> Vec<Kept> {
    let mut paths: Vec<PathBuf> = fs::read_dir(run.join("rounds"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "event"))
        .collect();
    paths.sort();
    paths.iter().filter_map(|p| read(p)).collect()
}

fn replace(path: &Path, text: &str) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let staged = path.with_extension(format!("tmp.{}", std::process::id()));
    fs::write(&staged, text)?;
    fs::rename(&staged, path)
}

pub fn keep(run: &Path, k: &Kept) -> io::Result<()> {
    replace(
        &kept_path(run, &k.batch),
        &json!({"repo": k.repo, "batch": k.batch, "event": k.event}).to_string(),
    )
}

fn progress_path(run: &Path, batch: &str) -> PathBuf {
    run.join("round-topic").join(format!("{batch}.progress"))
}

/// Forgets the progress of a round that is no longer open.
pub fn forget_progress(run: &Path, batch: &str) {
    let _ = fs::remove_file(progress_path(run, batch));
}

/// The value of `event`'s round: the event, with the pass's kept progress beside it.
pub fn value(run: &Path, batch: &str, event: &Value) -> Value {
    let mut value = event.clone();
    let progress = fs::read_to_string(progress_path(run, batch))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok());
    if let (Value::Object(map), Some(progress)) = (&mut value, progress) {
        map.insert(PROGRESS.into(), progress);
    }
    value
}

/// Held while a round's value is read, said and kept; dropping it lets go.
pub struct Lock(#[allow(dead_code)] File);

pub fn lock(run: &Path) -> io::Result<Lock> {
    fs::create_dir_all(run.join("round-topic"))?;
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(run.join("round-topic/.lock"))?;
    file.lock()?;
    Ok(Lock(file))
}

/// Says `progress` beside round `batch`'s standing event. A round with no kept event is not
/// open: nothing is said, so an ending's clear is never undone. Answers whether it was said.
pub fn say_progress(
    publisher: &Publisher,
    run: &Path,
    repo: &str,
    batch: &str,
    progress: &Value,
) -> Result<bool, String> {
    let _held = lock(run).map_err(|e| format!("the round lock: {e}"))?;
    let Some(now) = read(&kept_path(run, batch)).filter(|k| k.repo == repo) else {
        return Ok(false);
    };
    replace(&progress_path(run, batch), &progress.to_string())
        .map_err(|e| format!("round {batch}'s progress was not kept: {e}"))?;
    publisher
        .publish(Class::State, &now.topic(), &value(run, batch, &now.event))
        .map_err(|e| e.to_string())?;
    publisher.flush(FLUSH).map_err(|e| e.to_string())?;
    Ok(true)
}

/// One open round's pass, from its retained value.
#[derive(Debug, Clone, PartialEq)]
pub struct Pass {
    pub repo: String,
    pub batch: String,
    pub progress: Value,
}

/// The progress each retained round value carries.
pub fn passes(values: &Values) -> Vec<Pass> {
    values
        .iter()
        .filter_map(|(topic, payload)| pass_of(topic, payload))
        .collect()
}

/// The progress one message on a round's topic carries.
pub fn pass_of(topic: &str, payload: &[u8]) -> Option<Pass> {
    let (repo, batch) = topic.strip_prefix("round/")?.split_once('/')?;
    let mut v: Value = serde_json::from_slice(payload).ok()?;
    let progress = v.get_mut(PROGRESS)?.take();
    progress.is_object().then(|| Pass {
        repo: repo.into(),
        batch: batch.into(),
        progress,
    })
}

/// The progress written last of all of them.
pub fn newest(passes: &[Pass]) -> Option<&Value> {
    passes
        .iter()
        .map(|p| &p.progress)
        .max_by_key(|p| p["updated_at"].as_u64())
}

/// The retained round values on the broker `cfg` names, mirrored from the first read on. Only
/// that read waits for them, so a lost broker is answered at once.
pub fn mirror<C>(name: &'static str, cfg: C) -> impl Fn() -> Result<Values, String> + Send + Sync
where
    C: Fn(&str) -> Result<String, String> + Send + Sync,
{
    let held: std::sync::OnceLock<Result<Retained, String>> = std::sync::OnceLock::new();
    move || {
        let mut wait = Duration::ZERO;
        let open = || {
            wait = CONNECT_DEADLINE;
            Retained::configured(FILTER, name, &cfg)
        };
        held.get_or_init(open)
            .as_ref()
            .map_err(String::clone)?
            .values(wait)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(entries: &[(&str, Value)]) -> Values {
        entries
            .iter()
            .map(|(t, v)| (t.to_string(), v.to_string().into_bytes()))
            .collect()
    }

    #[test_id(tun7yww)]
    #[test]
    fn the_passes_are_the_round_values_that_carry_progress_and_the_newest_was_written_last() {
        let values = values(&[
            (
                "round/r/a",
                json!({"kind": "open", "progress": {"updated_at": 9, "phase": "build"}}),
            ),
            (
                "round/r/b",
                json!({"kind": "open", "progress": {"updated_at": 12, "phase": "suites"}}),
            ),
            ("round/r/c", json!({"kind": "open"})),
            ("gate/r/sp-a", json!({"progress": {"updated_at": 99}})),
        ]);
        let found = passes(&values);
        assert_eq!(
            found
                .iter()
                .map(|p| (p.repo.as_str(), p.batch.as_str()))
                .collect::<Vec<_>>(),
            [("r", "a"), ("r", "b")]
        );
        assert_eq!(newest(&found).unwrap()["phase"], "suites");
    }

    #[test_id(tiixink)]
    #[test]
    fn a_kept_value_is_read_back_and_one_of_another_extension_is_not_kept() {
        let dir = testkit::TempDir::new("round-kept");
        let k = Kept {
            repo: "r".into(),
            batch: "b".into(),
            event: json!({"kind": "open"}),
        };
        keep(&dir, &k).unwrap();
        fs::write(dir.join("rounds/other.txt"), "x").unwrap();
        assert_eq!(kept(&dir), [k]);
    }
}
