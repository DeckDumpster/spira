//! The shipping pass's read of the store: one `spira-lc` call each for the lifecycle rows and the
//! content of every job id, the ids on stdin because one argument holds at most 128 KiB.

use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::process::{Command, Stdio};

use crate::ship_pass::Job;

/// The lifecycle rows and the content of `ids`, each read once for all of them. `lc` makes the
/// `spira-lc` command to run.
pub fn read(
    lc: &dyn Fn() -> Result<Command, String>,
    ids: &[String],
) -> Result<BTreeMap<String, Job>, String> {
    let ids = ids.join(",");
    let rows = lc_text(lc, &["list", "--ids", "-"], &ids)? // BDQ_READ_CONSIDERED="the spira-lc lifecycle door, not a bd read"
        .ok_or("spira-lc list --ids: no answer")?;
    let content = lc_text(
        lc,
        &[
            "content", "list", "--all", "--limit", "0", "--json", "--id", "-",
        ],
        &ids,
    )?
    .ok_or("spira-lc content list: no answer")?;
    let rows: Vec<serde_json::Value> = serde_json::from_str(rows.trim())
        .map_err(|e| format!("spira-lc list --ids: not JSON: {e}"))?;
    let items: Vec<serde_json::Value> = serde_json::from_str(content.trim())
        .map_err(|e| format!("spira-lc content list: not JSON: {e}"))?;
    let mut by_id: HashMap<String, String> = items
        .into_iter()
        .filter_map(|i| Some((i["id"].as_str()?.to_string(), format!("[{i}]"))))
        .collect();
    Ok(rows
        .into_iter()
        .filter_map(|r| {
            let id = r["bead_id"].as_str()?.to_string();
            let show = serde_json::json!({"bead": r, "delivery": null}).to_string();
            let content = by_id.remove(&id);
            Some((id, Job { show, content }))
        })
        .collect())
}

fn lc_text(
    lc: &dyn Fn() -> Result<Command, String>,
    args: &[&str],
    stdin: &str,
) -> Result<Option<String>, String> {
    let mut child = lc()?
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|e| format!("spira-lc {}: {e}", args[0]))?;
    let mut pipe = child.stdin.take().expect("piped stdin");
    let body = stdin.to_string();
    let writer = std::thread::spawn(move || pipe.write_all(body.as_bytes()));
    let o = child
        .wait_with_output()
        .map_err(|e| format!("spira-lc {}: {e}", args[0]))?;
    let _ = writer.join();
    match o.status.code() {
        Some(0) => Ok(Some(String::from_utf8_lossy(&o.stdout).into_owned())),
        Some(1) => Ok(None),
        c => Err(format!("spira-lc {} exited {c:?}", args[0])),
    }
}
