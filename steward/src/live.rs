//! The running system: the lifecycle store's topic record, the runtime's task table and the
//! subscribers' saved sets, each read through the owner's own socket or directory.

use std::path::{Path, PathBuf};
use std::time::Duration;

/// A store read answers within this (`law-a-store-call-answers-in-100ms`).
const STORE_READ: Duration = Duration::from_millis(100);
const RUNTIME_READ: Duration = Duration::from_secs(3);
/// The whole of a paged record is read within this, each page within [`STORE_READ`].
const RECORD_READ: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq)]
pub struct Family {
    pub family: String,
    pub resident: Vec<String>,
}

pub trait Running {
    fn topic_record(&self) -> Result<Vec<Family>, String>;
    /// Each (subscriber, filter) the subscribers hold.
    fn subscriptions(&self) -> Result<Vec<(String, String)>, String>;
    /// The names of the tasks the scheduler hosts.
    fn tasks(&self) -> Result<Vec<String>, String>;
}

/// Where each part of the running system answers; a part left unset is unreachable.
#[derive(Debug, Clone, Default)]
pub struct Sockets {
    pub lc: Option<PathBuf>,
    pub runtime: Option<PathBuf>,
    pub sub_dir: Option<PathBuf>,
}

fn unset(what: &str) -> String {
    format!("{what} is not configured")
}

impl Running for Sockets {
    fn topic_record(&self) -> Result<Vec<Family>, String> {
        let socket = self
            .lc
            .as_deref()
            .ok_or_else(|| unset("the lifecycle store's socket"))?;
        let mut families = Vec::new();
        let mut after: Option<String> = None;
        let began = std::time::Instant::now();
        loop {
            if began.elapsed() > RECORD_READ {
                return Err(format!(
                    "`spira-lc topics` was still paging after {RECORD_READ:?}"
                ));
            }
            let mut argv = vec!["topics"];
            if let Some(a) = after.as_deref() {
                argv.extend(["--after", a]);
            }
            let body = spira_store::lc_call::LcClient::socket(socket)
                .at_most(RECORD_READ.saturating_sub(began.elapsed()))
                .within(STORE_READ)
                .answer(&argv)
                .map_err(|e| e.to_string())?;
            let page: serde_json::Value = serde_json::from_str(&body)
                .map_err(|e| format!("`spira-lc topics` answered {:?}: {e}", body.trim()))?;
            for row in page["topics"]
                .as_array()
                .ok_or("`spira-lc topics` carried no topics")?
            {
                let family = row["family"]
                    .as_str()
                    .ok_or("a topic row carried no family")?
                    .to_string();
                let resident = row["resident"]
                    .as_array()
                    .map(|r| {
                        r.iter()
                            .filter_map(|n| n.as_str().map(String::from))
                            .collect()
                    })
                    .unwrap_or_default();
                families.push(Family { family, resident });
            }
            match page["next"].as_str() {
                Some(next) => after = Some(next.to_string()),
                None => return Ok(families),
            }
        }
    }

    fn subscriptions(&self) -> Result<Vec<(String, String)>, String> {
        let dir = self
            .sub_dir
            .as_deref()
            .ok_or_else(|| unset("the subscribers' control directory"))?;
        subscriptions_in(dir)
    }

    fn tasks(&self) -> Result<Vec<String>, String> {
        let socket = self
            .runtime
            .as_deref()
            .ok_or_else(|| unset("the runtime's control socket"))?;
        let body = runtime::socket::lc_call_within(socket, &["scheduler", "status"], RUNTIME_READ)
            .map_err(|e| e.to_string())?;
        let status: serde_json::Value = serde_json::from_str(&body)
            .map_err(|e| format!("scheduler status is not JSON: {e}"))?;
        let tasks = status["tasks"]
            .as_array()
            .ok_or("scheduler status carries no tasks")?;
        Ok(tasks
            .iter()
            .filter_map(|t| t["name"].as_str().map(String::from))
            .collect())
    }
}

fn subscriptions_in(dir: &Path) -> Result<Vec<(String, String)>, String> {
    let mut held = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))? {
        let path = entry.map_err(|e| e.to_string())?.path();
        if path.extension().and_then(|e| e.to_str()) != Some("subs") {
            continue;
        }
        let name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_string();
        let text =
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let saved: serde_json::Value =
            serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        for sub in saved["subs"].as_array().into_iter().flatten() {
            if let Some(filter) = sub["filter"].as_str() {
                held.push((name.clone(), filter.to_string()));
            }
        }
    }
    Ok(held)
}

/// Nothing is running: every part is unreachable, for a caller that asks no socket.
pub struct Absent(pub String);

impl Running for Absent {
    fn topic_record(&self) -> Result<Vec<Family>, String> {
        Err(self.0.clone())
    }
    fn subscriptions(&self) -> Result<Vec<(String, String)>, String> {
        Err(self.0.clone())
    }
    fn tasks(&self) -> Result<Vec<String>, String> {
        Err(self.0.clone())
    }
}
