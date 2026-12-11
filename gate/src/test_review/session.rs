//! The real [`Deps`]: spira-lc for the item, the log store for times, one headless agent session.

use super::{Deps, ItemInfo};
use spira_config::bounded::{bounded, bounded_for, EXIT_DEADLINE};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

pub struct Real;

fn lc(args: &[&str]) -> Result<String, String> {
    let o = bounded("spira-lc")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("spira-lc: {e}"))?;
    if o.status.success() {
        Ok(String::from_utf8_lossy(&o.stdout).into_owned())
    } else {
        Err(format!(
            "spira-lc {} exited {}: {}",
            args.join(" "),
            o.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&o.stderr).trim()
        ))
    }
}

/// The agent's argv: no tool of any kind, the rune as the system prompt.
pub fn argv(model: &str, prompt: &str) -> Vec<String> {
    [
        "-p",
        "--output-format",
        "json",
        "--model",
        model,
        "--system-prompt",
        prompt,
        "--tools",
        "",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

impl Deps for Real {
    fn cfg(&self, key: &str) -> Result<String, String> {
        spira_config::process::cfg(key)
    }

    fn item(&self, id: &str) -> Result<ItemInfo, String> {
        let state = lc(&["state", id])?.trim().to_string();
        let shown = lc(&["content", "show", id, "--json"])?;
        let v: serde_json::Value =
            serde_json::from_str(&shown).map_err(|e| format!("spira-lc content show {id}: {e}"))?;
        let description = v[0]["description"]
            .as_str()
            .ok_or_else(|| format!("{id} has no description in spira-lc"))?
            .to_string();
        Ok(ItemInfo { state, description })
    }

    fn landing_times(&self) -> Result<BTreeMap<String, u64>, String> {
        let url = spira_config::process::cfg("SPIRA_VICTORIALOGS_URL")?;
        let days = spira_config::process::cfg("SPIRA_OTEL_KEEP_DAYS")?;
        let secs = days
            .trim()
            .parse::<u64>()
            .ok()
            .and_then(|d| d.checked_mul(24 * 3600))
            .filter(|s| *s > 0)
            .ok_or_else(|| {
                format!("SPIRA_OTEL_KEEP_DAYS is not a positive number of days: {days:?}")
            })?;
        spira_otel::vlogs::Logs::new(&url)
            .and_then(|l| l.landing_times(secs))
            .map_err(|e| format!("the log store at {url:?}: {e}"))
    }

    fn run_dir(&self) -> Result<PathBuf, String> {
        spira_config::process::cfg("SPIRA_RUN").map(PathBuf::from)
    }

    fn session(
        &self,
        model: &str,
        prompt: &str,
        input: &str,
        cutoff: Duration,
    ) -> Result<String, String> {
        let agent = spira_config::process::cfg("SPIRA_AGENT")?;
        ask(&agent, model, prompt, input, cutoff)
    }
}

/// One session in `agent` under `cutoff`; the final text of its answer.
pub fn ask(
    agent: &str,
    model: &str,
    prompt: &str,
    input: &str,
    cutoff: Duration,
) -> Result<String, String> {
    let secs = cutoff.as_secs_f64();
    let mut child = bounded_for(agent, &secs.to_string())
        .kill_tree()
        .args(argv(model, prompt))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot launch {agent}: {e}"))?;
    let mut sin = child.stdin.take().expect("piped");
    let body = input.to_string();
    let feeder = std::thread::spawn(move || {
        let _ = sin.write_all(body.as_bytes());
    });
    let (mut so, mut se) = (
        child.stdout.take().expect("piped"),
        child.stderr.take().expect("piped"),
    );
    let out = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = so.read_to_string(&mut s);
        s
    });
    let err = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = se.read_to_string(&mut s);
        s
    });
    let status = child.wait();
    let _ = feeder.join();
    let (out, err) = (
        out.join().unwrap_or_default(),
        err.join().unwrap_or_default(),
    );
    let st = status.map_err(|e| format!("the session could not be waited for: {e}"))?;
    if st.code() == Some(EXIT_DEADLINE) {
        return Err(format!("the session ran past its {secs}s cutoff"));
    }
    if !st.success() {
        return Err(format!("the session failed ({st}): {}", err.trim()));
    }
    crate::judge::result_text(&out).ok_or_else(|| "the session's output has no result".to_string())
}
