//! `dwarf lake-classes`: sorts the session lake's sessions into classes and prints the classes and
//! the three counts. Reads the lake through `lake-query.sh`; writes only the recorded splits.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use regex::Regex;
use serde_json::Value;
use sha2::{Digest, Sha256};

const USAGE: &str = "usage: dwarf lake-classes --query <lake-query.sh> --lake <url> --splits <file> [--fakes <dir>] [--split-cmd <command>]";

const HELP: &str = "\
Sorts every session in the lake that has a saga into a class: persona (a review-N attempt is a
reviewer, any other a builder), tool, the shape of its moves, how its last turn ended, and what
became of its job: its state, with the reason only for DROPPED (`not settled` when the job has no
record yet). The shape is the order of its moves, a run of one move counting once even with quiet
between the repeats; no text is in it.

With --split-cmd, a model (the command reads a prompt on stdin and prints JSON) reads each
multi-session class's thinking and may split it. A proposal splits only when every group quotes
thinking that its own session said. Accepted splits are recorded in --splits and applied by
every later run, so the same sessions get the same class names.

Prints the classes, largest first, each proposed split with its evidence, and: classes seen,
classes with a test (named by a file under --fakes), and sessions in no class with a test (an
attempt shipped as a trimmed log has no saga and is in no class). Exit 0.";

const THINKING_PER_SESSION: usize = 12_000;
const THINKING_PER_ENTRY: usize = 1_500;

pub struct Args {
    pub query: PathBuf,
    pub lake: String,
    pub splits: PathBuf,
    pub fakes: Option<PathBuf>,
    pub split_cmd: String,
}

#[derive(Debug, Clone)]
pub struct Session {
    pub job: String,
    pub attempt: String,
    pub tool: String,
    pub moves: Vec<(i64, String)>,
    pub ending: String,
    pub job_outcome: String,
}

impl Session {
    pub fn id(&self) -> String {
        format!("{}/{}", self.job, self.attempt)
    }

    pub fn persona(&self) -> &'static str {
        if self.attempt.starts_with("review-") {
            "reviewer"
        } else {
            "builder"
        }
    }

    pub fn shape(&self) -> Vec<&str> {
        let mut shape: Vec<&str> = Vec::new();
        let mut quiet = false;
        for (_, m) in &self.moves {
            if m == "quiet" {
                quiet = true;
                continue;
            }
            if shape.last() != Some(&m.as_str()) {
                if quiet {
                    shape.push("quiet");
                }
                shape.push(m);
            }
            quiet = false;
        }
        if quiet {
            shape.push("quiet");
        }
        shape
    }

    fn key(&self) -> String {
        format!(
            "{}|{}|{}|{}|{}",
            self.persona(),
            self.tool,
            self.shape().join(","),
            self.ending,
            self.job_outcome
        )
    }

    /// Stable from run to run: the same values give the same name.
    pub fn class_name(&self) -> String {
        let hash = Sha256::digest(self.key());
        let tool: String = self
            .tool
            .to_lowercase()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        format!(
            "{}-{}-{}",
            self.persona(),
            tool,
            hash[..4]
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        )
    }
}

pub fn job_outcome(state: &str, reason: &str) -> String {
    if state == "DROPPED" {
        format!("{state}/{reason}")
    } else {
        state.to_string()
    }
}

fn work_verbs(command: &str) -> Vec<String> {
    let re = Regex::new(r"(?:^|[;&|(]|\n)\s*(?:[A-Za-z_]+=\S*\s+)*(?:\S*/)?work\s+([a-z][a-z-]*)")
        .expect("the work-verb pattern compiles");
    re.captures_iter(command)
        .map(|c| c[1].to_string())
        .collect()
}

pub fn word(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Object(o) => o.keys().next().cloned().unwrap_or_default(),
        _ => String::new(),
    }
}

/// The moves one saga entry makes, from the lake's row for it.
pub fn moves_of(row: &Value) -> Vec<String> {
    let s = |k: &str| row[k].as_str().unwrap_or("");
    match s("entry") {
        "call_started" => {
            let verbs = work_verbs(s("command"));
            if verbs.is_empty() {
                vec![format!("call:{}", s("kind"))]
            } else {
                verbs.into_iter().map(|v| format!("work:{v}")).collect()
            }
        }
        "from_spira" => vec![s("kind").to_string()],
        "still_working" if s("busy") == "model" => vec!["quiet".to_string()],
        "turn_ended" => vec![format!("end:{}:{}", s("outcome"), word(&row["why"]))],
        _ => vec![],
    }
}

fn json_rows(text: &str) -> Result<Vec<Value>, String> {
    if text.trim().is_empty() {
        return Ok(vec![]);
    }
    match serde_json::from_str(text) {
        Ok(Value::Array(a)) => Ok(a),
        _ => Err("the lake query answered something other than rows".into()),
    }
}

fn sqlstr(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

fn bash(args: &[&str]) -> Result<Command, String> {
    let mut c = Command::new("bash");
    c.args(args)
        .envs(spira_config::release_env::child_path_env_for_process()?);
    Ok(c)
}

fn lake_sql(args: &Args, query: &str) -> Result<Vec<Value>, String> {
    let o = bash(&[&args.query.display().to_string(), "sql", query])?
        .output()
        .map_err(|e| format!("{}: {e}", args.query.display()))?;
    if !o.status.success() {
        return Err(String::from_utf8_lossy(&o.stderr).trim().to_string());
    }
    json_rows(&String::from_utf8_lossy(&o.stdout))
}

pub struct Lake {
    pub sessions: Vec<Session>,
    pub trimmed_only: usize,
}

fn read_lake(args: &Args) -> Result<Lake, String> {
    let rows = lake_sql(
        args,
        "SELECT job, attempt, seq, entry, call_kind AS kind, body->>'$.input.command' AS command, \
         body->>'$.busy' AS busy, outcome, body->'$.why' AS why, body->>'$.tool' AS tool \
         FROM entries WHERE entry IN ('session_opened','call_started','from_spira','still_working','turn_ended') \
         ORDER BY job, attempt, seq",
    )?;
    // A lake with no job record yet answers a sessions query but fails a jobs one.
    let jobs: BTreeMap<String, String> =
        match lake_sql(args, "SELECT job, state, reason FROM jobs") {
            Err(why) if !why.contains("No files found") => return Err(why),
            rows => rows.unwrap_or_default(),
        }
        .iter()
        .map(|r| {
            let s = |k: &str| r[k].as_str().unwrap_or("").to_string();
            (s("job"), job_outcome(&s("state"), &s("reason")))
        })
        .collect();
    let mut by: BTreeMap<(String, String), Session> = BTreeMap::new();
    for r in &rows {
        let s = |k: &str| r[k].as_str().unwrap_or("").to_string();
        let (job, attempt) = (s("job"), s("attempt"));
        let session = by
            .entry((job.clone(), attempt.clone()))
            .or_insert_with(|| Session {
                job_outcome: jobs
                    .get(&job)
                    .cloned()
                    .unwrap_or_else(|| "not settled".into()),
                job,
                attempt,
                tool: String::new(),
                moves: vec![],
                ending: "none".into(),
            });
        let seq = r["seq"].as_i64().unwrap_or(0);
        if s("entry") == "session_opened" {
            session.tool = s("tool");
        }
        if s("entry") == "turn_ended" {
            session.ending = format!("{}/{}", s("outcome"), word(&r["why"]));
        }
        session
            .moves
            .extend(moves_of(r).into_iter().map(|m| (seq, m)));
    }
    let base = args.lake.trim_end_matches('/');
    let base = base.strip_prefix("file://").unwrap_or(base);
    let files = lake_sql(
        args,
        &format!(
            "SELECT file FROM glob({})",
            sqlstr(&format!("{base}/sessions/repo=*/date=*/*/*.zst"))
        ),
    )?;
    let mut sagas = BTreeSet::new();
    let mut raws = BTreeSet::new();
    for f in files.iter().filter_map(|f| f["file"].as_str()) {
        let mut parts = f.rsplit('/');
        let (Some(file), Some(job)) = (parts.next(), parts.next()) else {
            continue;
        };
        if let Some(a) = file.strip_suffix(".saga.zst") {
            sagas.insert((job.to_string(), a.to_string()));
        } else if let Some(a) = file.strip_suffix(".raw.zst") {
            raws.insert((job.to_string(), a.to_string()));
        }
    }
    Ok(Lake {
        trimmed_only: raws.difference(&sagas).count(),
        sessions: by.into_values().collect(),
    })
}

/// A recorded split: the groups a class's sessions were divided into.
type Splits = BTreeMap<String, Vec<Vec<String>>>;

fn load_splits(path: &Path) -> Result<Splits, String> {
    match std::fs::read_to_string(path) {
        Ok(t) => serde_json::from_str(&t).map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Splits::new()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

fn save_splits(path: &Path, splits: &Splits) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let text = serde_json::to_string_pretty(splits).expect("splits are plain data");
    std::fs::write(path, text + "\n").map_err(|e| format!("{}: {e}", path.display()))
}

pub struct Class {
    pub name: String,
    pub sample: Session,
    pub members: Vec<String>,
}

/// The deterministic classes, then the recorded splits applied.
pub fn classify(sessions: &[Session], splits: &Splits) -> Vec<Class> {
    let mut base: BTreeMap<String, Class> = BTreeMap::new();
    for s in sessions {
        base.entry(s.class_name())
            .or_insert_with(|| Class {
                name: s.class_name(),
                sample: s.clone(),
                members: vec![],
            })
            .members
            .push(s.id());
    }
    let mut out = vec![];
    for (name, class) in base {
        let Some(groups) = splits.get(&name) else {
            out.push(class);
            continue;
        };
        let mut rest = class.members.clone();
        for (i, g) in groups.iter().enumerate() {
            let members: Vec<String> = class
                .members
                .iter()
                .filter(|m| g.contains(m))
                .cloned()
                .collect();
            rest.retain(|m| !g.contains(m));
            if !members.is_empty() {
                out.push(Class {
                    name: format!("{name}~{}", i + 1),
                    sample: class.sample.clone(),
                    members,
                });
            }
        }
        if !rest.is_empty() {
            out.push(Class {
                members: rest,
                ..class
            });
        }
    }
    out.sort_by(|a, b| {
        b.members
            .len()
            .cmp(&a.members.len())
            .then_with(|| a.name.cmp(&b.name))
    });
    out
}

/// Whether some file under `dir` names the class.
pub fn has_test(dir: Option<&Path>, name: &str) -> bool {
    let Some(dir) = dir else { return false };
    let re = Regex::new(&format!(r"{}(?:[^A-Za-z0-9~_-]|$)", regex::escape(name)))
        .expect("an escaped name compiles");
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(d) = dirs.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                dirs.push(p);
            } else if std::fs::read_to_string(&p).is_ok_and(|t| re.is_match(&t)) {
                return true;
            }
        }
    }
    false
}

pub struct Proposal {
    pub groups: Vec<Vec<String>>,
    pub evidence: Vec<(String, String)>,
    pub reason: String,
}

/// A proposal is a split only if its groups divide the class and each group quotes thinking
/// its own session said.
pub fn judge(
    reply: &str,
    members: &[String],
    thinking: &BTreeMap<String, String>,
) -> Result<Proposal, String> {
    let (Some(a), Some(b)) = (reply.find('{'), reply.rfind('}')) else {
        return Err("no proposal".into());
    };
    let v: Value = serde_json::from_str(&reply[a..=b]).map_err(|e| format!("unreadable: {e}"))?;
    let groups = v["groups"].as_array().cloned().unwrap_or_default();
    if groups.len() < 2 {
        return Err("no split proposed".into());
    }
    let (mut parsed, mut evidence, mut seen) = (vec![], vec![], BTreeSet::new());
    for g in &groups {
        let sessions: Vec<String> = g["sessions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| s.as_str().map(str::to_string))
            .collect();
        let quotes: Vec<(String, String)> = g["quotes"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|q| {
                (
                    q["session"].as_str().unwrap_or("").to_string(),
                    q["quote"].as_str().unwrap_or("").trim().to_string(),
                )
            })
            .collect();
        if sessions.is_empty() || quotes.is_empty() {
            return Err("a group has no quoted thinking".into());
        }
        for s in &sessions {
            if !members.contains(s) || !seen.insert(s.clone()) {
                return Err(format!("{s} is not in the class once"));
            }
        }
        for (s, q) in &quotes {
            let said = thinking.get(s).is_some_and(|t| t.contains(q.as_str()));
            if q.is_empty() || !sessions.contains(s) || !said {
                return Err(format!("a quote is not {s}'s thinking"));
            }
        }
        parsed.push(sessions);
        evidence.extend(quotes);
    }
    if seen.len() != members.len() {
        return Err("the groups leave a session out".into());
    }
    Ok(Proposal {
        groups: parsed,
        evidence,
        reason: v["reason"].as_str().unwrap_or("").to_string(),
    })
}

fn read_thinking(
    args: &Args,
    class: &Class,
    sessions: &[Session],
) -> Result<BTreeMap<String, Vec<(usize, String)>>, String> {
    let pairs = class
        .members
        .iter()
        .filter_map(|m| m.split_once('/'))
        .map(|(j, a)| format!("({}, {})", sqlstr(j), sqlstr(a)))
        .collect::<Vec<_>>()
        .join(", ");
    let rows = lake_sql(
        args,
        &format!(
            "SELECT job, attempt, seq, text FROM thinking WHERE (job, attempt) IN ({pairs}) ORDER BY job, attempt, seq"
        ),
    )?;
    let mut out: BTreeMap<String, Vec<(usize, String)>> = BTreeMap::new();
    for r in &rows {
        let id = format!(
            "{}/{}",
            r["job"].as_str().unwrap_or(""),
            r["attempt"].as_str().unwrap_or("")
        );
        let seq = r["seq"].as_i64().unwrap_or(0);
        let before = sessions
            .iter()
            .find(|s| s.id() == id)
            .map_or(0, |s| s.moves.iter().filter(|(at, _)| *at < seq).count());
        out.entry(id)
            .or_default()
            .push((before, r["text"].as_str().unwrap_or("").to_string()));
    }
    Ok(out)
}

fn prompt(class: &Class, thinking: &BTreeMap<String, Vec<(usize, String)>>) -> String {
    let mut p = format!(
        "These sessions made the same moves in the same order: {}.\n\
         Say whether any of them did so for a different reason than the others, judged only from \
         their thinking below. Reply with JSON only: {{\"groups\":[{{\"sessions\":[\"job/attempt\"],\
         \"quotes\":[{{\"session\":\"job/attempt\",\"quote\":\"exact words from that session's thinking\"}}],\
         \"reason\":\"why this group differs\"}}]}}. Every session is in exactly one group, every group \
         quotes its own sessions' thinking, and no groups (or one) means they did not differ.\n",
        class.sample.shape().join(", ")
    );
    for (id, entries) in thinking {
        p += &format!("\n== {id}\n");
        let mut used = 0;
        for (before, text) in entries {
            let text: String = text.chars().take(THINKING_PER_ENTRY).collect();
            used += text.len();
            if used > THINKING_PER_SESSION {
                break;
            }
            p += &format!("[before move {before}] {text}\n");
        }
    }
    p
}

fn ask_model(cmd: &str, prompt: &str) -> Result<String, String> {
    let mut child = bash(&["-c", cmd])?
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let mut stdin = child.stdin.take().expect("stdin was piped");
    let text = prompt.to_string();
    let feeder = std::thread::spawn(move || stdin.write_all(text.as_bytes()));
    let o = child.wait_with_output().map_err(|e| e.to_string())?;
    let _ = feeder.join();
    if !o.status.success() {
        return Err("the model command failed".into());
    }
    Ok(String::from_utf8_lossy(&o.stdout).to_string())
}

pub fn run(args: &[String], out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        let _ = writeln!(out, "{USAGE}\n\n{HELP}");
        return 0;
    }
    let mut opts: BTreeMap<&str, String> = BTreeMap::new();
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        let name = ["--query", "--lake", "--splits", "--fakes", "--split-cmd"]
            .into_iter()
            .find(|n| n == flag);
        match (name, it.next()) {
            (Some(n), Some(v)) => {
                opts.insert(n, v.clone());
            }
            _ => {
                let _ = writeln!(err, "dwarf lake-classes: {flag}?\n{USAGE}");
                return 2;
            }
        }
    }
    let (Some(query), Some(lake), Some(splits)) = (
        opts.get("--query"),
        opts.get("--lake"),
        opts.get("--splits"),
    ) else {
        let _ = writeln!(err, "{USAGE}");
        return 2;
    };
    let args = Args {
        query: query.into(),
        lake: lake.clone(),
        splits: splits.into(),
        fakes: opts.get("--fakes").map(PathBuf::from),
        split_cmd: opts.get("--split-cmd").cloned().unwrap_or_default(),
    };
    match report(&args, out) {
        Ok(()) => 0,
        Err(why) => {
            let _ = writeln!(err, "dwarf lake-classes: {why}");
            1
        }
    }
}

fn propose(args: &Args, lake: &Lake, splits: &mut Splits) -> Result<Vec<String>, String> {
    let mut notes = vec![];
    let before = splits.len();
    for class in classify(&lake.sessions, splits) {
        let base = class.sample.class_name();
        if class.members.len() < 2 || class.name != base || splits.contains_key(&base) {
            continue;
        }
        let thinking = read_thinking(args, &class, &lake.sessions)?;
        let said: BTreeMap<String, String> = thinking
            .iter()
            .map(|(id, e)| {
                let all: Vec<&str> = e.iter().map(|(_, t)| t.as_str()).collect();
                (id.clone(), all.join("\n"))
            })
            .collect();
        let reply = ask_model(&args.split_cmd, &prompt(&class, &thinking));
        match reply.and_then(|r| judge(&r, &class.members, &said)) {
            Ok(p) => {
                notes.push(describe(&base, &p));
                splits.insert(base, p.groups);
            }
            Err(why) if why != "no split proposed" => {
                notes.push(format!("{base} not split: {why}"));
            }
            Err(_) => {}
        }
    }
    if splits.len() != before {
        save_splits(&args.splits, splits)?;
    }
    Ok(notes)
}

fn describe(base: &str, p: &Proposal) -> String {
    let mut text = format!("{base} split: {}", p.reason);
    for (i, g) in p.groups.iter().enumerate() {
        text += &format!("\n  {base}~{}: {}", i + 1, g.join(", "));
    }
    for (s, q) in &p.evidence {
        text += &format!("\n    {s}: \"{q}\"");
    }
    text
}

fn report(args: &Args, out: &mut dyn Write) -> Result<(), String> {
    let lake = read_lake(args)?;
    let mut splits = load_splits(&args.splits)?;
    let notes = if args.split_cmd.is_empty() {
        vec![]
    } else {
        propose(args, &lake, &mut splits)?
    };
    let classes = classify(&lake.sessions, &splits);
    let tested: Vec<bool> = classes
        .iter()
        .map(|c| has_test(args.fakes.as_deref(), &c.name))
        .collect();
    let in_tested: usize = classes
        .iter()
        .zip(&tested)
        .filter(|(_, t)| **t)
        .map(|(c, _)| c.members.len())
        .sum();
    let mut lines = vec![
        format!("classes seen = {}", classes.len()),
        format!(
            "classes with a test = {}",
            tested.iter().filter(|t| **t).count()
        ),
        format!(
            "sessions in no class with a test = {}",
            lake.sessions.len() + lake.trimmed_only - in_tested
        ),
        format!(
            "(of those, {} in no class: a trimmed log only)",
            lake.trimmed_only
        ),
    ];
    for (c, t) in classes.iter().zip(&tested) {
        let s = &c.sample;
        lines.push(format!(
            "\n{}  sessions={}  test={}",
            c.name,
            c.members.len(),
            if *t { "yes" } else { "no" }
        ));
        lines.push(format!(
            "  persona={} tool={} ending={} job={}",
            s.persona(),
            s.tool,
            s.ending,
            s.job_outcome
        ));
        lines.push(format!("  shape={}", s.shape().join(" ")));
        lines.push(format!("  sessions: {}", c.members.join(", ")));
    }
    if !notes.is_empty() {
        lines.push("\nsplits:".to_string());
        lines.extend(notes);
    }
    writeln!(out, "{}", lines.join("\n")).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(moves: &[&str], job_outcome: &str) -> Session {
        Session {
            job: "j".into(),
            attempt: "attempt-1".into(),
            tool: "tool-a".into(),
            moves: moves
                .iter()
                .enumerate()
                .map(|(i, m)| (i as i64, m.to_string()))
                .collect(),
            ending: "done/finished".into(),
            job_outcome: job_outcome.into(),
        }
    }

    fn name(moves: &[&str], state: &str, reason: &str) -> String {
        session(moves, &job_outcome(state, reason)).class_name()
    }

    #[test_id(t66o96t)]
    #[test]
    fn the_job_part_of_the_key_is_its_kind_and_only_dropped_keeps_its_reason() {
        for state in ["LANDED", "SUPERSEDED", "DONE"] {
            let a = name(&["call:execute"], state, "merge-tree:abc123");
            assert_eq!(a, name(&["call:execute"], state, "sp-q2g1d"), "{state}");
            assert_eq!(a, name(&["call:execute"], state, "unsure: why"), "{state}");
        }
        assert_ne!(
            name(&["call:execute"], "LANDED", "x"),
            name(&["call:execute"], "DONE", "x")
        );
        assert_ne!(
            name(&["call:execute"], "DROPPED", "unwanted"),
            name(&["call:execute"], "DROPPED", "mender")
        );
        assert_eq!(
            name(&["call:execute"], "DROPPED", "unwanted"),
            name(&["call:execute"], "DROPPED", "unwanted")
        );
    }

    #[test_id(t42vedq)]
    #[test]
    fn quiet_between_repeats_of_a_move_does_not_make_the_shape_longer() {
        let repeat = |n: usize| {
            let mut m = vec!["quiet"];
            for _ in 0..n {
                m.extend(["call:execute", "quiet"]);
            }
            m.push("end:done:finished");
            session(&m, "LANDED").class_name()
        };
        assert_eq!(repeat(2), repeat(40));
        let shape = |m: &[&str]| session(m, "LANDED").shape().join(" ");
        assert_eq!(
            shape(&[
                "quiet",
                "call:execute",
                "quiet",
                "call:execute",
                "quiet",
                "end:done:finished"
            ]),
            "quiet call:execute quiet end:done:finished"
        );
        assert_ne!(
            shape(&["call:execute", "quiet", "call:read", "call:execute"]),
            shape(&["call:execute", "call:read", "call:execute"])
        );
    }
}
