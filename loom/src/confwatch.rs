//! Loom's own config watch: a metadata check per tick, a re-resolve only when the file moved.

use crate::Config;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

/// Why Loom should exit for restart, or `None` to stay: `now` is the pinned text re-rendered, or why it cannot be.
pub fn restart_reason(old: &str, now: &Result<String, String>) -> Option<String> {
    let now = match now {
        Err(e) => return Some(format!("config no longer resolves: {e}")),
        Ok(n) if n == old => return None,
        Ok(n) => n,
    };
    let only = |a: &str, b: &str| {
        a.lines()
            .filter(|l| !b.lines().any(|m| m == *l))
            .collect::<Vec<_>>()
            .join(" ")
    };
    Some(format!(
        "config changed ({} → {})",
        only(old, now),
        only(now, old)
    ))
}

/// The pinned config as the files declare it now.
pub fn render_fresh() -> Result<String, String> {
    spira_config::process::with_fresh(Config::from_env)?.map(|c| c.render_pinned())
}

type Stamp = Option<(SystemTime, u64)>;

fn stamp(path: &PathBuf) -> Stamp {
    let m = std::fs::metadata(path).ok()?;
    Some((m.modified().ok()?, m.len()))
}

/// How often [`changed`] looks at the file; a declared 0 would spin, so it counts as 1.
pub fn tick() -> Result<Duration, String> {
    spira_config::process::cfg_parse::<u64>("SPIRA_LOOM_TICK")
        .map(|s| Duration::from_secs(s.max(1)))
}

/// The file Loom's config is edited in: the last layer of `SPIRA_TOML`.
pub fn conf_file() -> Option<PathBuf> {
    let spec = spira_config::process::spec().ok()?;
    spec.rsplit(':').next().map(PathBuf::from)
}

/// Resolves when the pinned config differs from `pinned0` (or stops resolving), with the reason.
pub async fn changed(path: PathBuf, tick: Duration, pinned0: String) -> String {
    changed_with(path, tick, pinned0, render_fresh).await
}

pub async fn changed_with(
    path: PathBuf,
    tick: Duration,
    pinned0: String,
    render: impl Fn() -> Result<String, String>,
) -> String {
    let mut seen = stamp(&path);
    loop {
        tokio::time::sleep(tick).await;
        let now = stamp(&path);
        if now == seen {
            continue;
        }
        seen = now;
        if let Some(why) = restart_reason(&pinned0, &render()) {
            return why;
        }
    }
}
