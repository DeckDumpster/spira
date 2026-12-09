//! The handoff: what a fresh Concierge session needs to pick up where the last one left off.
//! The repositories it lists come from the configuration; the promises list is the one thing
//! the system cannot reconstruct, so it is read from `spira-sub`.

use std::fmt::Write as _;
use std::path::Path;

use super::conf::Conf;
use super::ports::{Cmd, Ctx};
use super::record::utc;

const OPENING: &str = include_str!("../../opening-prompt.md");
const ROUND_KEYS: [&str; 4] = ["round=", "phase=", "batch_id=", "members="];

/// The opening prompt with this installation's paths filled in.
pub fn opening_prompt(conf: &Conf) -> String {
    OPENING
        .replace("{toml}", &conf.toml)
        .replace("{handoff}", &conf.handoff().display().to_string())
        .replace("{notes}", &conf.notes().display().to_string())
}

fn section(out: &mut String, title: &str) {
    let _ = write!(out, "\n## {title}\n");
}

fn fenced(out: &mut String, body: &str) {
    let _ = write!(out, "```\n{}\n```\n", body.trim_end());
}

fn count_files(dir: &Path) -> usize {
    std::fs::read_dir(dir).map(|d| d.count()).unwrap_or(0)
}

fn newest_subjects(dir: &Path, n: usize) -> Vec<String> {
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    files.sort_by_key(|f| std::cmp::Reverse(f.0));
    files
        .into_iter()
        .take(n)
        .filter_map(|(_, p)| {
            let text = std::fs::read_to_string(p).ok()?;
            let line = text.lines().find_map(|l| l.strip_prefix("Subject:"))?;
            Some(line.trim().chars().take(150).collect())
        })
        .collect()
}

fn manual_holds(json: &str) -> Vec<String> {
    let rows: Vec<serde_json::Value> = serde_json::from_str(json).unwrap_or_default();
    rows.iter()
        .filter(|r| {
            r.get("holds")
                .and_then(|h| h.as_array())
                .is_some_and(|h| h.iter().any(|v| v.as_str() == Some("manual")))
        })
        .map(|r| {
            let s = |k: &str| r.get(k).and_then(|v| v.as_str()).unwrap_or("");
            let reason: String = s("reason").chars().take(140).collect();
            format!("- {} {} — {reason}", s("bead_id"), s("state"))
        })
        .collect()
}

fn overrides(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "override"))
        .collect();
    names.sort();
    names
        .iter()
        .map(|p| {
            let text = std::fs::read_to_string(p).unwrap_or_default();
            let bead = text
                .lines()
                .find_map(|l| l.strip_prefix("BEAD=\""))
                .map(|b| b.trim_end_matches('"'))
                .unwrap_or("");
            let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            format!("- {stem} (bead {bead})")
        })
        .collect()
}

fn tail(path: &Path, n: usize) -> String {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

fn probe(x: &Ctx, program: &str, args: &[&str]) -> super::ports::Out {
    x.host
        .cmds
        .run(&Cmd::new(x.conf.bin(program), args, x.deadlines.program))
}

/// The handoff text, read from the system now.
pub fn render(x: &Ctx) -> String {
    let conf = x.conf;
    let mut out = format!("# Concierge handoff — {}\n\n", utc((x.host.now_unix)()));
    out.push_str("Read this, then MEMORY.md, then check `spira-sub list`. Promises are the rows below: run every one that is due before reporting.\n");

    section(
        &mut out,
        "Promises (things the previous session said it would do)",
    );
    let p = probe(x, "spira-sub", &["list"]); // not-a-lifecycle-list: a subscription list. BDQ_READ_CONSIDERED="the subscription list, no bead"
    if p.ok() {
        fenced(&mut out, &p.stdout);
    } else {
        let _ = writeln!(
            out,
            "_spira-sub list failed ({:?}): {}_",
            p.code,
            p.text().trim()
        );
    }

    section(&mut out, "Rounds");
    let mut rounds = String::new();
    for repo in &conf.queued_repos {
        let _ = writeln!(rounds, "--- {repo}");
        let r = probe(x, "queue", &["round", "status", repo]);
        for l in r
            .text()
            .lines()
            .filter(|l| ROUND_KEYS.iter().any(|k| l.starts_with(k)))
        {
            let _ = writeln!(rounds, "{l}");
        }
    }
    fenced(&mut out, &rounds);

    if !conf.forge_repo.is_empty() {
        section(&mut out, "Forge repository — open pull requests");
        let gh = x.host.cmds.run(&Cmd::new(
            "gh",
            &[
                "pr",
                "list",
                "-R",
                &conf.forge_repo,
                "--state",
                "open",
                "--json",
                "number,title",
            ],
            x.deadlines.program,
        ));
        let rows: Vec<serde_json::Value> = serde_json::from_str(&gh.stdout).unwrap_or_default();
        for r in rows {
            let _ = writeln!(
                out,
                "- {} PR {} {}",
                conf.forge_repo,
                r["number"],
                r["title"].as_str().unwrap_or("")
            );
        }
    }

    section(&mut out, "Concierge's manual holds");
    let holds = probe(x, "spira-lc", &["list", "--live"]); // BDQ_READ_CONSIDERED="the spira-lc lifecycle door, not a bd read"
    for l in manual_holds(&holds.stdout) {
        let _ = writeln!(out, "{l}");
    }

    section(
        &mut out,
        "Active overrides (each retires when its bead lands)",
    );
    for l in overrides(&conf.overrides) {
        let _ = writeln!(out, "{l}");
    }

    section(&mut out, "Mail");
    let _ = writeln!(
        out,
        "- concierge unread: {}",
        count_files(&conf.mail_dir.join("concierge/new"))
    );
    let operator = conf.mail_dir.join("operator/new");
    let _ = writeln!(
        out,
        "- operator inbox (open asks): {} unread",
        count_files(&operator)
    );
    for s in newest_subjects(&operator, 8) {
        let _ = writeln!(out, "  - {s}");
    }

    section(&mut out, "Last 15 inbox lines");
    fenced(
        &mut out,
        &tail(&conf.run.join("watchd/concierge-inbox.log"), 15),
    );
    out
}

/// Writes the handoff where the new session is told to read it.
pub fn write(x: &Ctx) -> Result<std::path::PathBuf, String> {
    let path = x.conf.handoff();
    let tmp = path.with_extension("md.tmp");
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    std::fs::write(&tmp, render(x)).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(path)
}
