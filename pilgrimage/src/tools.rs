//! The real Concierge and item verbs: the release's `mail`, `spira-lc` and `bead`.

use std::io::Write;
use std::process::Stdio;

use serde_json::Value;
use spira_config::bounded::bounded_for;
use spira_config::release_env::tool;

use crate::{Concierge, Items};

/// Runs `program` under a deadline; `stdin` is written to it, or inherited when there is none.
fn run(secs: &str, program: &str, args: &[&str], stdin: Option<&str>) -> Result<String, String> {
    let said = |e: std::io::Error| format!("{program} {}: {e}", args.join(" "));
    let mut child = bounded_for(program, secs)
        .args(args)
        .stdin(stdin.map_or_else(Stdio::inherit, |_| Stdio::piped()))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(said)?;
    if let Some(text) = stdin {
        child
            .stdin
            .take()
            .ok_or_else(|| format!("{program}: no stdin"))?
            .write_all(text.as_bytes())
            .map_err(said)?;
    }
    let out = child.wait_with_output().map_err(said)?;
    if !out.status.success() {
        return Err(format!(
            "{program} {}: exit {}: {}",
            args.join(" "),
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

pub struct Mail;

impl Concierge for Mail {
    fn title(&self, id: &str) -> Result<String, String> {
        let shown = run(
            "5",
            &tool("spira-lc")?,
            &["content", "show", id, "--json"],
            None,
        )?;
        let v: Value = serde_json::from_str(&shown).map_err(|e| format!("{id}: {e}"))?;
        v.get(0)
            .unwrap_or(&v)
            .get("title")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| format!("{id}: the content store shows no title"))
    }

    fn ask(&self, id: &str, subject: &str, body: &str, default: &str) -> Result<String, String> {
        let text = format!("## Question\n{body}\n\n## Default\n{default}\n");
        run(
            "5",
            &tool("mail")?,
            &[
                "send",
                "concierge",
                "--from",
                "Pilgrimage <pilgrimage@spira>",
                "--subject",
                subject,
                "--kind",
                "question",
                "--default",
                default,
                "--bead",
                id,
            ],
            Some(&text),
        )?;
        Ok("mail:concierge".into())
    }
}

pub struct Tools;

/// Who a report's item writes are recorded as.
const ACTOR: &str = "concierge";

impl Items for Tools {
    fn close(&self, id: &str, why: &str) -> Result<(), String> {
        spira_store::lifecycle_row::close_delivered(id, why, ACTOR)
    }

    fn release(&self, id: &str) -> Result<(), String> {
        run(
            "30",
            &tool("spira-lc")?,
            &["unhold", id, "manual", ACTOR],
            None,
        )
        .map(drop)
    }

    fn file(&self, repo: &str, title: &str, body_file: &str) -> Result<String, String> {
        let home = spira_config::resolve::locate_home_for_process()?;
        let home = home.to_string_lossy();
        run(
            "120",
            &tool("bead")?,
            &[
                "--home",
                &home,
                "file",
                title,
                "--for",
                "builder",
                "--repo",
                repo,
                "--body-file",
                body_file,
            ],
            None,
        )
    }

    fn block(&self, id: &str, on: &str) -> Result<(), String> {
        let home = spira_config::resolve::locate_home_for_process()?;
        let home = home.to_string_lossy();
        run(
            "60",
            &tool("bead")?,
            &["--home", &home, "dep", "add", id, on],
            None,
        )
        .map(drop)
    }
}
