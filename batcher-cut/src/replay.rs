//! `batcher save-round`: a kept round written as a replay fixture that carries no secret, host,
//! user or path. Inputs are the round's results folder, its lifecycle row and git; the lifecycle
//! answer and the git answers are handed in, so the fixture is built without a spawned process.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::vm::{LINT_FINDINGS_FILE, ROUND_COMMITS_FILE};

/// A red test tier keeps its evidence under the stage that ran, which the lifecycle's red name need not be.
const TIERS: [&str; 2] = ["unit-tests", "integration-tests"];

const FIXED_FILES: &[&str] = &[
    "deny-list",
    ROUND_COMMITS_FILE,
    "runner.place",
    "run.events",
    "unit.json",
    "integration.json",
    "workspace-build.out",
    LINT_FINDINGS_FILE,
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub id: String,
    pub tip: String,
    pub changed: Vec<String>,
    /// The member's `+` lines as [`crate::io::added_lines`] prints them.
    #[serde(default)]
    pub added: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoundFixture {
    pub batch: String,
    pub base: String,
    pub cut_head: String,
    pub head: String,
    pub members: Vec<Member>,
    /// The members the round's record held when it was saved, when that differs from `members`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current: Option<Vec<String>>,
    pub red_suites: Vec<String>,
    pub place: Option<String>,
    pub round_commit_paths: Vec<String>,
    /// Suite names a round saved from a tree that listed them; a new save lists none.
    #[serde(default)]
    pub tree_suites: Vec<String>,
}

/// What git answers about the round's repository.
pub trait Git {
    fn has_commit(&self, sha: &str) -> bool;
    fn changed_paths(&self, base: &str, tip: &str) -> Result<Vec<String>, String>;
    fn added_lines(&self, base: &str, tip: &str) -> String;
    fn commit_paths(&self, shas: &[String]) -> Vec<String>;
}

/// What names this host, this user and this run; each is replaced by a placeholder.
#[derive(Debug, Clone, Default)]
pub struct Names {
    pub run: String,
    pub home: String,
    pub host: String,
    pub user: String,
}

/// A fixture ready to write: every file's scrubbed text, nothing yet on disk.
#[derive(Debug)]
pub struct Built {
    pub round: RoundFixture,
    pub files: Vec<(String, String)>,
}

fn re(p: &str) -> Regex {
    Regex::new(p).expect("static regex")
}

pub fn scrub_line(line: &str, n: &Names) -> String {
    let mut s = forge::cmds::redact_line(line);
    for (needle, to) in [(&n.run, "<run>"), (&n.home, "<home>")] {
        if !needle.is_empty() {
            s = s.replace(needle.as_str(), to);
        }
    }
    s = re(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}")
        .replace_all(&s, "<mail>")
        .into_owned();
    s = re(r"\b[0-9]{1,3}(\.[0-9]{1,3}){3}\b")
        .replace_all(&s, "<ip>")
        .into_owned();
    s = re(r"[A-Za-z0-9_.@:-]+\.(service|timer|socket|target|path|mount|slice|scope)\b")
        .replace_all(&s, "<unit>")
        .into_owned();
    for (needle, to) in [(&n.host, "<host>"), (&n.user, "<user>")] {
        if !needle.is_empty() {
            s = s.replace(needle.as_str(), to);
        }
    }
    s
}

fn scrub_text(
    file: &str,
    text: &str,
    n: &Names,
    surviving: &regex::bytes::Regex,
) -> Result<String, String> {
    let mut out = String::with_capacity(text.len());
    for (i, line) in text.lines().enumerate() {
        let clean = scrub_line(line, n);
        if surviving.is_match(clean.as_bytes()) {
            return Err(format!(
                "{file}:{}: a pattern the inventory fence refuses survives scrubbing",
                i + 1
            ));
        }
        out.push_str(&clean);
        out.push('\n');
    }
    Ok(out)
}

/// Each line scrubbed without its `+`, which the mail pattern would take as an address's start
/// and attribution reads as the mark of an added line.
fn scrub_added(
    id: &str,
    added: &str,
    n: &Names,
    surviving: &regex::bytes::Regex,
) -> Result<String, String> {
    let bodies: String = added
        .lines()
        .map(|l| format!("{}\n", l.strip_prefix('+').unwrap_or(l)))
        .collect();
    let clean = scrub_text(&format!("added lines of {id}"), &bodies, n, surviving)?;
    Ok(clean.lines().map(|l| format!("+{l}\n")).collect())
}

fn field(v: &serde_json::Value, k: &str) -> Result<String, String> {
    v[k].as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .ok_or_else(|| format!("the lifecycle row has no {k}"))
}

fn red_suites_of(passes: &[serde_json::Value]) -> Vec<String> {
    passes
        .iter()
        .rev()
        .find(|p| p["verdict"] == "red")
        .and_then(|p| p["red_suites"].as_array())
        .map(|a| {
            a.iter()
                .filter_map(|s| s.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn place_of(text: &str) -> Option<String> {
    text.lines()
        .find_map(|l| l.strip_prefix("place="))
        .map(|v| v.trim().to_string())
        .filter(|p| !p.is_empty() && p != "unrecorded")
}

/// `batches`: the answer to `spira-lc list --batches --batch <batch>`.
pub fn build(
    batches: &str,
    batch: &str,
    results: &Path,
    git: &dyn Git,
    names: &Names,
    deny: &[String],
) -> Result<Built, String> {
    if names.host.is_empty() || names.user.is_empty() {
        return Err(
            "this host's name or user cannot be determined, so it cannot be scrubbed".into(),
        );
    }
    if !results.is_dir() {
        return Err(format!(
            "{}: no results folder for round {batch}",
            results.display()
        ));
    }
    let rows: Vec<serde_json::Value> = serde_json::from_str(batches)
        .map_err(|e| format!("the lifecycle answer is not a batch list: {e}"))?;
    let row = rows
        .iter()
        .find(|b| b["batch_id"] == batch)
        .ok_or_else(|| format!("{batch}: the lifecycle lists no such batch"))?;
    let base = field(row, "base")?;
    let head = field(row, "head")?;
    let passes = row["passes"].as_array().cloned().unwrap_or_default();
    let cut_head = passes
        .first()
        .and_then(|p| p["head"].as_str())
        .map(str::to_string)
        .unwrap_or_else(|| head.clone());
    if !git.has_commit(&base) {
        return Err(format!("base {base} is unreadable in the repository"));
    }
    let mut members = vec![];
    for m in row["members"].as_array().into_iter().flatten() {
        let (id, tip) = (field(m, "bead_id")?, field(m, "tip")?);
        if !git.has_commit(&tip) {
            return Err(format!("tip {tip} of {id} is unreadable in the repository"));
        }
        let changed = git.changed_paths(&base, &tip)?;
        let added = git.added_lines(&base, &tip);
        members.push(Member {
            id,
            tip,
            changed,
            added,
        });
    }
    let deny_file = results.join("deny-list");
    if !deny_file.is_file() {
        return Err(format!(
            "{}: the round kept no deny list",
            deny_file.display()
        ));
    }
    let commits: Vec<String> = fs::read_to_string(results.join(ROUND_COMMITS_FILE))
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect();
    let place = place_of(&fs::read_to_string(results.join("runner.place")).unwrap_or_default());
    let red_suites = red_suites_of(&passes);

    let mut names_to_copy: BTreeSet<String> = FIXED_FILES.iter().map(|s| s.to_string()).collect();
    for e in fs::read_dir(results)
        .map_err(|e| format!("{}: {e}", results.display()))?
        .flatten()
    {
        let f = e.file_name().to_string_lossy().into_owned();
        if f.ends_with(".result") {
            names_to_copy.insert(f);
        }
    }
    for red in red_suites.iter().map(String::as_str).chain(TIERS) {
        names_to_copy.insert(format!("{red}.out"));
        names_to_copy.insert(format!("{red}.tap.json"));
    }
    let surviving = spira_lint::rules::inventory::pattern_re(deny)?;
    let mut files = vec![];
    for f in names_to_copy {
        let Ok(text) = fs::read_to_string(results.join(&f)) else {
            if f.ends_with(".out")
                && red_suites
                    .iter()
                    .any(|r| f == format!("{r}.out") && !TIERS.contains(&r.as_str()))
            {
                return Err(format!("{f}: the round kept no output for a red suite"));
            }
            continue;
        };
        files.push((
            format!("results/{f}"),
            scrub_text(&f, &text, names, &surviving)?,
        ));
    }
    let mut round = RoundFixture {
        batch: batch.to_string(),
        base,
        cut_head,
        head: head.clone(),
        members,
        current: None,
        red_suites,
        place,
        round_commit_paths: git.commit_paths(&commits),
        tree_suites: vec![],
    };
    // Added lines are scrubbed apart from the JSON: there they are one escaped string, which a
    // replacement can leave unparseable.
    let mut added = vec![];
    for m in &mut round.members {
        added.push(scrub_added(
            &m.id,
            &std::mem::take(&mut m.added),
            names,
            &surviving,
        )?);
    }
    let json = serde_json::to_string_pretty(&round).map_err(|e| e.to_string())?;
    let json = scrub_text("round.json", &json, names, &surviving)?;
    round = serde_json::from_str(&json).map_err(|e| format!("round.json after scrubbing: {e}"))?;
    for (m, a) in round.members.iter_mut().zip(added) {
        m.added = a;
    }
    // Escaped, an added line starting with an at-sign has the newline's `n` and its `+` before
    // it, which the fence takes for an address. Every real one is gone by now.
    let json = serde_json::to_string_pretty(&round)
        .map_err(|e| e.to_string())?
        .replace("+@", "+\\u0040")
        + "\n";
    if !spira_lint::rules::inventory::scan(json.as_bytes(), &surviving).is_empty() {
        return Err("round.json: a pattern the inventory fence refuses survives scrubbing".into());
    }
    files.push(("round.json".into(), json));
    Ok(Built { round, files })
}

/// Write `built` under `dir`, which must be absent or empty; a refusal leaves no `dir`.
pub fn write(built: &Built, dir: &Path) -> Result<(), String> {
    if dir.is_dir()
        && fs::read_dir(dir)
            .map_err(|e| format!("{}: {e}", dir.display()))?
            .next()
            .is_some()
    {
        return Err(format!("{}: not empty", dir.display()));
    }
    let put = || -> std::io::Result<()> {
        for (name, text) in &built.files {
            let p: PathBuf = dir.join(name);
            fs::create_dir_all(p.parent().unwrap_or(dir))?;
            fs::write(p, text)?;
        }
        Ok(())
    };
    put().map_err(|e| {
        let _ = fs::remove_dir_all(dir);
        format!("{}: {e}", dir.display())
    })
}

/// A refused save leaves no `dir`: an empty one the caller made is removed with it.
pub fn refuse(dir: &Path, err: String) -> String {
    let _ = fs::remove_dir(dir);
    err
}

pub struct RepoGit<'a>(pub &'a crate::io::Repo);

impl Git for RepoGit<'_> {
    fn has_commit(&self, sha: &str) -> bool {
        crate::gitport::output(
            spira_config::bounded::bounded("git")
                .arg("-C")
                .arg(&self.0.path)
                .args(["cat-file", "-e", &format!("{sha}^{{commit}}")]),
        )
        .is_ok_and(|o| o.status.success())
    }
    fn changed_paths(&self, base: &str, tip: &str) -> Result<Vec<String>, String> {
        crate::io::changed_paths_checked(self.0, base, tip)
    }
    fn added_lines(&self, base: &str, tip: &str) -> String {
        crate::io::added_lines(self.0, base, tip)
    }
    fn commit_paths(&self, shas: &[String]) -> Vec<String> {
        crate::vm::own_commit_paths(&self.0.path, shas)
    }
}

pub const USAGE: &str = "batcher save-round --repo R --batch ID --out DIR [--run DIR] [--db DIR] [--home DIR]\n  writes the kept round as a replay fixture (DIR/round.json, DIR/results/) with credentials, this host's name, user, addresses and paths replaced by placeholders\n  exit: 0 written; 1 refused (no results folder, batch not listed, unreadable base or tip, no deny list, DIR not empty, a pattern the inventory fence refuses survives: file:line named, DIR removed); 2 usage";

pub fn names_here(run: &Path) -> Names {
    let home = std::env::var("HOME").unwrap_or_default();
    let user = Path::new(&home)
        .file_name()
        .map(|u| u.to_string_lossy().into_owned())
        .unwrap_or_default();
    Names {
        run: run.to_string_lossy().into_owned(),
        home,
        user,
        host: std::fs::read_to_string(Path::new(system_paths::PROC_SYS).join("kernel/hostname"))
            .map(|s| s.trim().to_string())
            .unwrap_or_default(),
    }
}

