//! Trace / heartbeat (family P), groom claims and bead-named paths (family Q's live pair)
//! and the dwarf-session tsd row (family AC's dwarf half) — wave 4.34. These were lib.sh
//! functions reached through the bash seam by dwarf itself, and (for the trace readers)
//! by cockpit-collect and sentinel as well, which now call this module in-process instead.
//!
//! Every port here keeps its string contract byte for byte: a `?`, a `-`, or a
//! `KEY=value` line means exactly what the bash version meant, because the other side of
//! each of these (a cockpit pane, a heartbeat decision) was never touched.
//!
//! `dwarf_fuse_minutes` takes its git-derived input already
//! resolved by the caller (a commit timestamp) rather than a
//! `Git` port, so this module has no process-spawning dependency and the same function
//! serves dwarf, cockpit-collect and sentinel without each reimplementing a git adapter.

use std::collections::{BTreeSet, VecDeque};
use std::io::{self, BufRead, Write};
use std::path::Path;

use spira_config::redact::redact_line;

use crate::ledger::{self, SessionFields};
use crate::ports::Exec;

// ---- shared trace rendering -------------------------------------------------------------

fn allow_char(c: char) -> bool {
    c == ' ' || c.is_ascii_alphanumeric() || "._/:,()#+-".contains(c)
}

/// SAFE FOR A KEY=value FILE, AT THE SOURCE. `s` is arbitrary text an agent produced — a
/// shell command, a code fragment, a sentence — and the cockpit snapshot is a KEY=value
/// file sourced by the pane. A newline would inject extra lines and an `=` would make a
/// bogus key. An allowlist, not a blocklist, the same one trace_last/trace_stats always
/// applied in bash.
fn clean(s: &str, n: usize) -> String {
    let scrubbed: String = s
        .chars()
        .map(|c| if allow_char(c) { c } else { ' ' })
        .collect();
    let collapsed = scrubbed.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(n).collect()
}

const EDITS: [&str; 3] = ["Edit", "Write", "NotebookEdit"];

fn obj_str<'a>(v: &'a serde_json::Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(|x| x.as_str())
}

/// `trace_tail` renders from at most this many trailing bytes of a segment.
const TAIL_WINDOW: u64 = 200_000;

enum Moment {
    Line(String),
    /// A `result` event, by its index among all the segment's; rendered relative to the window.
    TurnEnd(u64, String),
}

/// A trace segment folded a line at a time: everything trace_last, trace_stats and trace_tail
/// render. Fed a segment whole or as it grows, it renders the same.
#[derive(Default)]
pub struct Scan {
    model: Option<String>,
    seen_assistant: bool,
    turn_ids: BTreeSet<String>,
    ctx: Option<i64>,
    tools: i64,
    files: BTreeSet<String>,
    /// The last thing the session did: a tool call (name + arg) or a non-empty text block,
    /// whichever came later in the stream — trace_last's own "last" variable.
    act: String,
    /// The last non-empty assistant TEXT block specifically (trace_stats' SAID).
    said: String,
    /// Bytes of the segment fed so far.
    bytes: u64,
    /// The last `tail_len` tail moments, each with the offset of its line.
    tail: VecDeque<(u64, Moment)>,
    tail_len: usize,
    last_moment_at: Option<u64>,
    /// Offsets of the `result` events still inside the tail window, and how many have left it.
    results: VecDeque<u64>,
    results_before_window: u64,
    /// Blank credentials in every tail moment, before it is clipped.
    redact: bool,
    /// Keep every moment, not only those within [`TAIL_WINDOW`] of the end.
    unwindowed: bool,
}

impl Scan {
    /// An empty fold whose [`Scan::render_tail`] shows the last `tail_len` moments.
    pub fn new(tail_len: usize) -> Scan {
        Scan {
            tail_len,
            ..Scan::default()
        }
    }

    /// A fold for `dwarf transcript`: redacted, and reaching as far back as it is fed.
    fn for_transcript(tail_len: usize) -> Scan {
        Scan {
            redact: true,
            unwindowed: true,
            ..Scan::new(tail_len)
        }
    }

    /// `text` as a tail moment shows it. Redaction comes first: a clipped credential is no
    /// longer recognisable as one.
    fn shown(&self, text: &str, n: usize) -> String {
        if self.redact {
            redact_line(text).chars().take(n).collect()
        } else {
            text.chars().take(n).collect()
        }
    }

    fn of_segment(seg: &[u8], tail_len: usize) -> Scan {
        let mut s = Scan::new(tail_len);
        for line in seg.split_inclusive(|&b| b == b'\n') {
            s.feed_bytes(line);
        }
        s
    }

    /// Takes in the segment's next line, newline included.
    pub fn feed(&mut self, line: &str) {
        self.take(line, line.len());
    }

    /// [`Scan::feed`] for a line as it lies in the file, which need not be UTF-8.
    pub fn feed_bytes(&mut self, line: &[u8]) {
        self.take(&String::from_utf8_lossy(line), line.len());
    }

    fn take(&mut self, line: &str, len: usize) {
        let at = self.bytes;
        self.bytes += len as u64;
        let window = self.window_start();
        while self.results.front().is_some_and(|&r| r < window) {
            self.results.pop_front();
            self.results_before_window += 1;
        }
        let line = line.trim();
        if !line.starts_with('{') {
            return;
        }
        let Ok(e) = serde_json::from_str::<serde_json::Value>(line) else {
            return;
        };
        let content = || {
            e.get("message")
                .and_then(|m| m.get("content"))
                .and_then(|c| c.as_array())
                .map(Vec::as_slice)
                .unwrap_or_default()
        };
        match e.get("type").and_then(|t| t.as_str()) {
            // The init event carries the model once, at the top of the attempt.
            Some("system") if obj_str(&e, "subtype") == Some("init") => {
                let m = obj_str(&e, "model")
                    .or_else(|| e.get("message").and_then(|m| obj_str(m, "model")));
                if let Some(m) = m {
                    self.model = Some(m.to_string());
                }
            }
            Some("assistant") => {
                self.seen_assistant = true;
                let msg = e.get("message");
                if let Some(id) = msg.and_then(|m| obj_str(m, "id")) {
                    if !id.is_empty() {
                        self.turn_ids.insert(id.to_string());
                    }
                }
                if let Some(u) = msg.and_then(|m| m.get("usage")).filter(|u| u.is_object()) {
                    let n = |k: &str| u.get(k).and_then(|v| v.as_f64()).unwrap_or(0.0);
                    self.ctx = Some(
                        (n("input_tokens")
                            + n("cache_creation_input_tokens")
                            + n("cache_read_input_tokens")) as i64,
                    );
                }
                for c in content() {
                    match obj_str(c, "type") {
                        Some("tool_use") => self.tool_use(at, c),
                        Some("text") => self.text(at, c),
                        _ => {}
                    }
                }
            }
            Some("user") => {
                for c in content() {
                    if obj_str(c, "type") == Some("tool_result") {
                        self.tool_result(at, c);
                    }
                }
            }
            Some("result") => {
                self.results.push_back(at);
                let index = self.results_before_window + self.results.len() as u64;
                let subtype = self.shown(obj_str(&e, "subtype").unwrap_or("?"), usize::MAX);
                self.moment(at, Moment::TurnEnd(index, subtype));
            }
            _ => {}
        }
    }

    fn tool_use(&mut self, at: u64, c: &serde_json::Value) {
        self.tools += 1;
        let input = c.get("input").unwrap_or(&serde_json::Value::Null);
        let name = obj_str(c, "name").unwrap_or("?");
        if EDITS.contains(&name) {
            if let Some(fp) =
                obj_str(input, "file_path").or_else(|| obj_str(input, "notebook_path"))
            {
                self.files.insert(fp.to_string());
            }
        }
        let arg = obj_str(input, "command").or_else(|| obj_str(input, "file_path"));
        let short: String = arg.unwrap_or("").chars().take(200).collect();
        self.act = format!("{name} {short}");
        let shown = self.shown(arg.or_else(|| obj_str(input, "pattern")).unwrap_or(""), 150);
        let name = self.shown(name, usize::MAX);
        self.moment(at, Moment::Line(format!("  $ {name} {shown}")));
    }

    fn text(&mut self, at: u64, c: &serde_json::Value) {
        let Some(t) = obj_str(c, "text").map(str::trim).filter(|t| !t.is_empty()) else {
            return;
        };
        let t = self.shown(&t.replace('\n', " "), 200);
        self.said = t.clone();
        self.moment(at, Moment::Line(format!("  {t}")));
        self.act = t;
    }

    fn tool_result(&mut self, at: u64, c: &serde_json::Value) {
        let body = match c.get("content") {
            Some(serde_json::Value::String(s)) => s.clone(),
            Some(serde_json::Value::Array(a)) => a
                .iter()
                .filter_map(|x| obj_str(x, "text"))
                .collect::<Vec<_>>()
                .join(" "),
            Some(v) => v.to_string(),
            None => String::new(),
        };
        let body = body.trim().replace('\n', " ");
        if !body.is_empty() {
            let body = self.shown(&body, 160);
            self.moment(at, Moment::Line(format!("    -> {body}")));
        }
    }

    fn moment(&mut self, at: u64, m: Moment) {
        self.last_moment_at = Some(at);
        self.tail.push_back((at, m));
        if self.tail.len() > self.tail_len {
            self.tail.pop_front();
        }
    }

    fn window_start(&self) -> u64 {
        if self.unwindowed {
            return 0;
        }
        self.bytes.saturating_sub(TAIL_WINDOW)
    }

    /// [`trace_stats`]' text for a readable log last written at `mtime`.
    pub fn render_stats(&self, mtime: i64, now: i64) -> String {
        let mut out = String::new();
        out.push_str(&format!("QUIET={}\n", now - mtime));
        out.push_str(&format!(
            "MODEL={}\n",
            self.model
                .as_deref()
                .map(|m| clean(m, 32))
                .filter(|m| !m.is_empty())
                .unwrap_or_else(|| "-".to_string())
        ));
        if !self.seen_assistant {
            for k in ["TURNS", "CTX", "TOOLS", "FILES", "ACT", "SAID"] {
                out.push_str(&format!("{k}=-\n"));
            }
        } else {
            out.push_str(&format!("TURNS={}\n", self.turn_ids.len()));
            out.push_str(&format!(
                "CTX={}\n",
                self.ctx
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "-".to_string())
            ));
            out.push_str(&format!("TOOLS={}\n", self.tools));
            out.push_str(&format!("FILES={}\n", self.files.len()));
            let act = clean(&self.act, 96);
            out.push_str(&format!(
                "ACT={}\n",
                if act.is_empty() { "-".to_string() } else { act }
            ));
            let said = clean(&self.said, 96);
            out.push_str(&format!(
                "SAID={}\n",
                if said.is_empty() {
                    "-".to_string()
                } else {
                    said
                }
            ));
        }
        out
    }

    /// [`trace_tail`]'s text for a readable log.
    pub fn render_tail(&self) -> String {
        let window = self.window_start();
        if self.last_moment_at.is_none_or(|at| at < window) {
            return "(trace had no readable events)".to_string();
        }
        let shown: Vec<String> = self
            .tail
            .iter()
            .filter(|(at, _)| *at >= window)
            .map(|(_, m)| self.render(m))
            .collect();
        shown.join("\n")
    }

    fn render(&self, m: &Moment) -> String {
        match m {
            Moment::Line(l) => l.clone(),
            Moment::TurnEnd(index, subtype) => {
                format!("  [turn {}: {subtype}]", index - self.results_before_window)
            }
        }
    }
}

/// `trace_last <logfile>` -> the last tool call or text the session produced, sanitized
/// and clamped to 96 chars, the same allowlist/length `trace_stats`' ACT applies.
pub fn trace_last(path: &Path, mark: &str) -> String {
    clean(
        &Scan::of_segment(&ledger::attempt_trace(path, 100_000, mark), 0).act,
        96,
    )
}

/// `trace_stats <logfile>` -> `KEY=value` lines describing the session writing it (TURNS,
/// CTX, TOOLS, FILES, QUIET, ACT, SAID, MODEL). An unreadable file renders every field `?`;
/// a readable file with no assistant event yet renders the event fields `-`; a real reading
/// renders a number or string (law-absence-needs-a-positive-control: `?` and `-` must never
/// collapse into each other or into 0).
pub fn trace_stats(path: &Path, mark: &str, now: i64) -> String {
    let Ok(meta) = std::fs::metadata(path) else {
        return unreadable_stats();
    };
    if std::fs::File::open(path).is_err() {
        return unreadable_stats();
    }
    let mtime = {
        use std::os::unix::fs::MetadataExt;
        meta.mtime()
    };
    Scan::of_segment(&ledger::attempt_trace(path, 0, mark), 0).render_stats(mtime, now)
}

/// [`trace_stats`]' text for a log that cannot be read.
pub fn unreadable_stats() -> String {
    "TURNS=?\nCTX=?\nTOOLS=?\nFILES=?\nQUIET=?\nACT=?\nSAID=?\nMODEL=?\n".to_string()
}

/// [`trace_tail`]'s text for a log that cannot be opened.
pub const NO_SESSION_LOG: &str = "(no session log)";

/// `trace_tail <logfile> [n]` -> the last `n` human-readable moments of a session: what
/// the agent said, ran, and got back, plus a turn boundary on every `result` event (never
/// rendered as "session ended" — the session continues on the same session_id).
pub fn trace_tail(path: &Path, mark: &str, n: usize) -> String {
    if std::fs::File::open(path).is_err() {
        return NO_SESSION_LOG.to_string();
    }
    Scan::of_segment(&ledger::attempt_trace(path, TAIL_WINDOW, mark), n).render_tail()
}

/// How far back [`transcript`] reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    /// The last `n` moments of the current attempt.
    Last(usize),
    /// Every moment of every attempt, each attempt led by its mark line.
    All,
}

/// Writes the session in `path` to `out`, moments as [`trace_tail`] renders them, redacted.
pub fn transcript(path: &Path, mark: &str, reach: Reach, out: &mut dyn Write) -> io::Result<()> {
    let file = std::fs::File::open(path)?;
    match reach {
        Reach::Last(n) => {
            let mut scan = Scan::for_transcript(n);
            for line in ledger::attempt_trace(path, 0, mark).split_inclusive(|&b| b == b'\n') {
                scan.feed_bytes(line);
            }
            writeln!(out, "{}", scan.render_tail())
        }
        Reach::All => whole_transcript(io::BufReader::new(file), mark, out),
    }
}

fn whole_transcript(mut log: impl BufRead, mark: &str, out: &mut dyn Write) -> io::Result<()> {
    let mut scan = Scan::for_transcript(usize::MAX);
    let (mut line, mut wrote) = (Vec::new(), false);
    while log.read_until(b'\n', &mut line)? > 0 {
        if line.starts_with(mark.as_bytes()) {
            scan = Scan::for_transcript(usize::MAX);
            let head = String::from_utf8_lossy(&line);
            writeln!(out, "{}", redact_line(head.trim_end()))?;
            wrote = true;
        } else {
            scan.feed_bytes(&line);
            while let Some((_, m)) = scan.tail.pop_front() {
                writeln!(out, "{}", scan.render(&m))?;
                wrote = true;
            }
        }
        line.clear();
    }
    if !wrote {
        writeln!(out, "{}", scan.render_tail())?;
    }
    Ok(())
}

/// `wiki_write_paths <logfile> <wiki-dir>` -> paths under `wiki` (one per line in the
/// caller's output, here a sorted, deduplicated list), named by Edit/Write/NotebookEdit
/// tool calls in the CURRENT attempt of `logfile`. THE TRANSCRIPT, NOT A DIRTY SNAPSHOT: a
/// snapshot taken at session start cannot tell this session's own write from a concurrent
/// actor's — both are just "dirty now, clean at the watermark" (sp-4fl2e).
pub fn wiki_write_paths(path: &Path, wiki: &Path, mark: &str) -> Vec<String> {
    if wiki.as_os_str().is_empty() {
        return Vec::new();
    }
    let seg = ledger::attempt_trace(path, 0, mark);
    let seg = String::from_utf8_lossy(&seg);
    let wiki_real = realish(wiki);
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for line in seg.lines() {
        let line = line.trim();
        if !line.starts_with('{') {
            continue;
        }
        let Ok(e) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if e.get("type").and_then(|t| t.as_str()) != Some("assistant") {
            continue;
        }
        let content: Vec<serde_json::Value> = e
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(|c| c.as_array())
            .cloned()
            .unwrap_or_default();
        for c in &content {
            if c.get("type").and_then(|t| t.as_str()) != Some("tool_use") {
                continue;
            }
            let name = c.get("name").and_then(|v| v.as_str()).unwrap_or("");
            if !EDITS.contains(&name) {
                continue;
            }
            let input = c.get("input").cloned().unwrap_or_default();
            let Some(fp) =
                obj_str(&input, "file_path").or_else(|| obj_str(&input, "notebook_path"))
            else {
                continue;
            };
            if fp.is_empty() {
                continue;
            }
            let rp = realish(Path::new(fp));
            if rp == wiki_real {
                continue;
            }
            if let Ok(rel) = rp.strip_prefix(&wiki_real) {
                seen.insert(rel.to_string_lossy().into_owned());
            }
        }
    }
    seen.into_iter().collect()
}

fn realish(p: &Path) -> std::path::PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

/// `wiki_commit_paths <write-paths> <dirty-paths>` -> the subset of `writes` (in `writes`
/// order) that is also in `dirty` and never `wiki/tasks.md` — the generated view regenerated
/// by brain's own SessionStart hook and never authored by a dwarf.
pub fn wiki_commit_paths(writes: &[String], dirty: &[String]) -> Vec<String> {
    let dirty: BTreeSet<&str> = dirty.iter().map(String::as_str).collect();
    writes
        .iter()
        .filter(|w| !w.is_empty() && w.as_str() != "wiki/tasks.md" && dirty.contains(w.as_str()))
        .cloned()
        .collect()
}

// ---- groom claims (family Q) -------------------------------------------------------------

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = (if m > 2 { m - 3 } else { m + 9 }) as i64;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// A minimal ISO-8601 timestamp parser — `YYYY-MM-DDTHH:MM:SS[.ffffff](Z|+HH:MM|-HH:MM)` —
/// matching what `datetime.fromisoformat(ts.replace("Z", "+00:00"))` accepted in bash.
pub(crate) fn parse_iso(s: &str) -> Option<i64> {
    let b = s.trim().as_bytes();
    if b.len() < 19 {
        return None;
    }
    let y: i64 = s.get(0..4)?.parse().ok()?;
    let mo: u32 = s.get(5..7)?.parse().ok()?;
    let d: u32 = s.get(8..10)?.parse().ok()?;
    let h: i64 = s.get(11..13)?.parse().ok()?;
    let mi: i64 = s.get(14..16)?.parse().ok()?;
    let se: i64 = s.get(17..19)?.parse().ok()?;
    let mut epoch = days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + se;
    let mut rest = s[19..].trim();
    if let Some(r) = rest.strip_prefix('.') {
        rest = r.trim_start_matches(|c: char| c.is_ascii_digit());
    }
    if rest == "Z" || rest.is_empty() {
        return Some(epoch);
    }
    if let Some(off) = rest.strip_prefix('+').or_else(|| rest.strip_prefix('-')) {
        let sign = if rest.starts_with('-') { -1 } else { 1 };
        let oh: i64 = off.get(0..2)?.parse().ok()?;
        let om: i64 = off.get(3..5)?.parse().ok()?;
        epoch -= sign * (oh * 3600 + om * 60);
        return Some(epoch);
    }
    Some(epoch)
}

/// `groom_claims_verified <new-log-lines> <ask-json> <epoch>` -> "" (nothing claimed, or
/// every claim verified) | comma-space-separated ids claimed but unproven. A groom pass
/// that writes ESCALATED, inquiry or flagged for bead X without a matching ask bead (type
/// decision, created at or after `epoch`, naming X in its title or description) has not
/// escalated — it has claimed to.
pub fn groom_claims_verified(log: &str, ask_json: &str, epoch: i64) -> String {
    let claim_re = regex::Regex::new(r"(?i)ESCALATED|inquiry|flagged").unwrap();
    let id_re = regex::Regex::new(r"sp-[a-z0-9-]+").unwrap();
    let mut ids: Vec<String> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for line in log.lines() {
        if !claim_re.is_match(line) {
            continue;
        }
        for m in id_re.find_iter(line) {
            let id = m.as_str().to_string();
            if seen.insert(id.clone()) {
                ids.push(id);
            }
        }
    }
    if ids.is_empty() {
        return String::new();
    }
    let parsed: serde_json::Value =
        serde_json::from_str(ask_json).unwrap_or(serde_json::Value::Array(vec![]));
    let asks: Vec<serde_json::Value> = match parsed {
        serde_json::Value::Array(a) => a,
        other => vec![other],
    };
    let mut found: BTreeSet<String> = BTreeSet::new();
    for a in &asks {
        let Some(ca) = a.get("created_at").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(ts) = parse_iso(ca) else { continue };
        if ts < epoch {
            continue;
        }
        let title = a.get("title").and_then(|v| v.as_str()).unwrap_or("");
        let desc = a.get("description").and_then(|v| v.as_str()).unwrap_or("");
        for id in ids.iter() {
            if title.contains(id.as_str()) || desc.contains(id.as_str()) {
                found.insert(id.clone());
            }
        }
    }
    ids.into_iter()
        .filter(|id| !found.contains(id))
        .collect::<Vec<_>>()
        .join(", ")
}

// ---- heartbeat / fuse (family P's other half) --------------------------------------------

/// The newest mtime (lstat, matching `find`'s default of not following symlinks) of `root`
/// itself or anything under it, excluding any path containing `/.git` as a substring — the
/// same broad exclusion `find -not -path '*/.git*'` applies (it also drops `.github`,
/// `.gitignore`, `.gitmodules`; harmless, since none of those is the deliverable either).
pub fn newest_mtime(root: &Path) -> Option<i64> {
    use std::os::unix::fs::MetadataExt;
    let mut best: Option<i64> = None;
    let mut stack = vec![root.to_path_buf()];
    while let Some(p) = stack.pop() {
        if p.to_string_lossy().contains("/.git") {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&p) else {
            continue;
        };
        let mt = meta.mtime();
        if best.is_none_or(|b| mt > b) {
            best = Some(mt);
        }
        if meta.is_dir() {
            if let Ok(entries) = std::fs::read_dir(&p) {
                for e in entries.flatten() {
                    stack.push(e.path());
                }
            }
        }
    }
    best
}

/// `dwarf_fuse_minutes <worktree>` -> minutes since the deliverable (a commit ahead of the
/// base ref, or a file write in the worktree) last moved, `"?"` when the worktree is absent
/// or nothing has moved yet. `commit_ahead_ts` is the caller's own
/// `git log --format=%ct -1 base..HEAD` reading (family W — base refs — is not yet ported, so
/// resolving `base` itself still goes through a seam or an `io::lib_call`, outside this
/// function).
pub fn dwarf_fuse_minutes(wt: &Path, commit_ahead_ts: Option<i64>, now: i64) -> String {
    let since = dwarf_fuse_since_walking(wt, commit_ahead_ts, newest_mtime);
    since
        .parse::<i64>()
        .map_or(since, |t| ((now - t) / 60).to_string())
}

/// The time [`dwarf_fuse_minutes`] counts from, in epoch seconds, or `"?"`. The worktree
/// reading is supplied by `newest`, so a caller may hold a [`newest_mtime`] result.
pub fn dwarf_fuse_since_walking(
    wt: &Path,
    commit_ahead_ts: Option<i64>,
    newest: impl FnOnce(&Path) -> Option<i64>,
) -> String {
    if !wt.is_dir() {
        return "?".to_string();
    }
    let mut last_t = commit_ahead_ts.unwrap_or(0);
    if let Some(mt) = newest(wt) {
        if mt > last_t {
            last_t = mt;
        }
    }
    if last_t > 0 {
        last_t.to_string()
    } else {
        "?".to_string()
    }
}

/// `dwarf_lease_minutes <bead>` -> minutes left in the liveness lease file, or `"?"` if it
/// cannot be read — never 0 for "unreadable", which would read as an all-clear.
pub fn dwarf_lease_minutes(bead: &str, run: &Path, now: i64) -> String {
    dwarf_lease_deadline(bead, run).map_or("?".to_string(), |deadline| {
        ((deadline - now) / 60).to_string()
    })
}

/// The deadline, in epoch seconds, in `bead`'s liveness lease file.
pub fn dwarf_lease_deadline(bead: &str, run: &Path) -> Option<i64> {
    if bead.is_empty() {
        return None;
    }
    std::fs::read_to_string(run.join("dwarf").join(format!("{bead}.lease")))
        .ok()?
        .trim()
        .parse()
        .ok()
}

// ---- the dwarf-session tsd row (family AC's dwarf half) -------------------------------------

/// `_tsd_dwarf_session <bead> <rune> <rc> <status> <fields>` — appends this session's
/// dwarf-session row (run/tsd/), reusing the `SessionFields` `ledger_done` already computed
/// for its own ledger line rather than re-deriving them from a rendered string. Best-effort,
/// like every tsd producer: never affects the caller's exit status.
pub fn tsd_dwarf_session(
    exec: &dyn Exec,
    run_root: &str,
    bead: &str,
    rune: &str,
    rc: i32,
    status: &str,
    fields: &SessionFields,
) {
    let q = |v: Option<i64>| v.map(|n| n.to_string()).unwrap_or_else(|| "?".to_string());
    let args = vec![
        "--family".to_string(),
        "dwarf-session".to_string(),
        "--root".to_string(),
        run_root.to_string(),
        "--field-str".to_string(),
        format!("bead={bead}"),
        "--field-str".to_string(),
        format!("rune={rune}"),
        "--field".to_string(),
        format!("rc={rc}"),
        "--field-str".to_string(),
        format!("status={status}"),
        "--field".to_string(),
        format!("wall_s={}", q(fields.wall_s)),
        "--field".to_string(),
        format!("api_s={}", q(fields.api_s)),
        "--field".to_string(),
        format!("turns={}", q(fields.turns)),
        "--field".to_string(),
        format!(
            "cost_usd={}",
            fields
                .cost_usd
                .map(|c| format!("{c:.4}"))
                .unwrap_or_else(|| "?".to_string())
        ),
    ];
    let _ = exec.exec("tsd-write", &args, None, None);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> testkit::TempDir {
        testkit::TempDir::new(&format!("dwarf-trace-{name}"))
    }

    const MARK: &str = "=== spira attempt";

    // ---- trace_last / trace_stats (test-cockpit-*.sh had no dedicated bash suite for
    // these two; this is their first direct test) ----

    #[test_id(tlmolzr)]
    #[test]
    fn trace_last_reports_the_last_tool_call_or_text() {
        let d = tmp("last");
        let p = d.join("sp-a.log");
        std::fs::write(
            &p,
            "{\"type\":\"assistant\",\"message\":{\"id\":\"m1\",\"content\":[{\"type\":\"tool_use\",\"name\":\"Bash\",\"input\":{\"command\":\"ls -la\"}}]}}\n\
             {\"type\":\"assistant\",\"message\":{\"id\":\"m2\",\"content\":[{\"type\":\"text\",\"text\":\"done\\nwith it\"}]}}\n",
        )
        .unwrap();
        assert_eq!(trace_last(&p, MARK), "done with it");
        assert_eq!(trace_last(&d.join("missing"), MARK), "");
    }

    #[test_id(tmcw4ck)]
    #[test]
    fn trace_last_strips_unsafe_characters() {
        let d = tmp("last-clean");
        let p = d.join("sp-a.log");
        std::fs::write(&p, "{\"type\":\"assistant\",\"message\":{\"id\":\"m\",\"content\":[{\"type\":\"text\",\"text\":\"a=b\\nKEY=inject\"}]}}\n").unwrap();
        let last = trace_last(&p, MARK);
        assert!(!last.contains('='), "got [{last}]");
    }

    #[test_id(ttmdzni)]
    #[test]
    fn trace_stats_unreadable_file_is_all_question_marks() {
        let d = tmp("stats-missing");
        let out = trace_stats(&d.join("missing.log"), MARK, 1000);
        assert_eq!(
            out,
            "TURNS=?\nCTX=?\nTOOLS=?\nFILES=?\nQUIET=?\nACT=?\nSAID=?\nMODEL=?\n"
        );
    }

    #[test_id(txx1qpv)]
    #[test]
    fn trace_stats_readable_with_no_assistant_event_is_dashes_not_zero() {
        let d = tmp("stats-empty");
        let p = d.join("sp-a.log");
        std::fs::write(&p, "not json at all\n").unwrap();
        let out = trace_stats(&p, MARK, 1000);
        assert!(out.contains("TURNS=-\n"), "{out}");
        assert!(out.contains("CTX=-\n"), "{out}");
        assert!(out.contains("MODEL=-\n"), "{out}");
        assert!(out.contains("QUIET="), "{out}");
        assert!(
            !out.contains('?'),
            "a readable, event-free trace must not render ?: {out}"
        );
    }

    #[test_id(ts6f3pq)]
    #[test]
    fn trace_stats_counts_turns_tools_files_and_last_usage_wins() {
        let d = tmp("stats-full");
        let p = d.join("sp-a.log");
        std::fs::write(
            &p,
            "{\"type\":\"system\",\"subtype\":\"init\",\"model\":\"claude-x\"}\n\
             {\"type\":\"assistant\",\"message\":{\"id\":\"m1\",\"usage\":{\"input_tokens\":10,\"cache_read_input_tokens\":5},\"content\":[{\"type\":\"tool_use\",\"name\":\"Edit\",\"input\":{\"file_path\":\"/a\"}}]}}\n\
             {\"type\":\"assistant\",\"message\":{\"id\":\"m1\",\"usage\":{\"input_tokens\":20},\"content\":[{\"type\":\"tool_use\",\"name\":\"Write\",\"input\":{\"file_path\":\"/b\"}},{\"type\":\"text\",\"text\":\"said this\"}]}}\n",
        )
        .unwrap();
        let out = trace_stats(&p, MARK, 1000);
        assert!(out.contains("TURNS=1\n"), "dedup by message id: {out}");
        assert!(out.contains("CTX=20\n"), "last usage wins: {out}");
        assert!(out.contains("TOOLS=2\n"), "{out}");
        assert!(out.contains("FILES=2\n"), "{out}");
        assert!(out.contains("MODEL=claude-x\n"), "{out}");
        assert!(out.contains("SAID=said this\n"), "{out}");
    }

    // ---- trace_tail (test-cockpit-fuse.sh Part 4) ----

    #[test_id(t81yprp)]
    #[test]
    fn trace_tail_renders_result_as_a_turn_index_not_session_ended() {
        let d = tmp("tail");
        let p = d.join("sp-turn.log");
        std::fs::write(
            &p,
            "{\"type\":\"assistant\",\"message\":{\"id\":\"m1\",\"content\":[{\"type\":\"tool_use\",\"name\":\"Bash\",\"input\":{\"command\":\"ls\"}}]}}\n\
             {\"type\":\"result\",\"subtype\":\"success\",\"session_id\":\"s1\",\"is_error\":false}\n\
             {\"type\":\"assistant\",\"message\":{\"id\":\"m2\",\"content\":[{\"type\":\"tool_use\",\"name\":\"Read\",\"input\":{\"file_path\":\"/tmp/x\"}}]}}\n\
             {\"type\":\"result\",\"subtype\":\"success\",\"session_id\":\"s1\",\"is_error\":false}\n",
        )
        .unwrap();
        let out = trace_tail(&p, MARK, 10);
        assert!(!out.contains("session ended"), "{out}");
        assert!(out.contains("turn 1"), "{out}");
        assert!(out.contains("turn 2"), "{out}");
    }

    #[test_id(tdrmcs7)]
    #[test]
    fn trace_tail_missing_file_renders_no_session_log() {
        let d = tmp("tail-missing");
        assert_eq!(trace_tail(&d.join("missing"), MARK, 10), "(no session log)");
    }

    #[test_id(t860u6h)]
    #[test]
    fn a_fold_fed_chunk_by_chunk_renders_what_a_whole_read_of_the_log_renders() {
        let d = tmp("fold");
        let p = d.join("sp-a.log");
        let said = |id: &str, text: &str, input: i64| {
            format!("{{\"type\":\"assistant\",\"message\":{{\"id\":\"{id}\",\"usage\":{{\"input_tokens\":{input}}},\"content\":[{{\"type\":\"text\",\"text\":\"{text}\"}}]}}}}\n")
        };
        let ran = |id: &str, name: &str, path: &str| {
            format!("{{\"type\":\"assistant\",\"message\":{{\"id\":\"{id}\",\"content\":[{{\"type\":\"tool_use\",\"name\":\"{name}\",\"input\":{{\"file_path\":\"{path}\"}}}}]}}}}\n")
        };
        let got = |body: &str| {
            format!("{{\"type\":\"user\",\"message\":{{\"content\":[{{\"type\":\"tool_result\",\"content\":\"{body}\"}}]}}}}\n")
        };
        let turn_end = "{\"type\":\"result\",\"subtype\":\"success\"}\n";
        // Wider than trace_tail's window, so what precedes it no longer counts toward a turn index.
        let wide = got(&"w".repeat(150)).repeat(1500);
        let chunks = [
            format!("{MARK} 1\n{{\"type\":\"system\",\"subtype\":\"init\",\"model\":\"claude-one\"}}\n{}", said("a1", "first attempt", 5)),
            format!("{}{turn_end}", ran("a2", "Edit", "old.rs")),
            format!("{MARK} 2\n"),
            format!("{}{}{}{turn_end}", said("b1", "second attempt", 7), ran("b2", "Write", "new.rs"), got("ok")),
            format!("{wide}{turn_end}{}{turn_end}", said("b3", "after the wide part", 9)),
        ];
        let (n, now) = (6, 5_000);
        let mut fold = Scan::new(n);
        let mut log = String::new();
        for (i, chunk) in chunks.iter().enumerate() {
            log.push_str(chunk);
            std::fs::write(&p, &log).unwrap();
            for line in chunk.split_inclusive('\n') {
                if line.starts_with(MARK) {
                    fold = Scan::new(n);
                }
                fold.feed(line);
            }
            use std::os::unix::fs::MetadataExt;
            let mtime = std::fs::metadata(&p).unwrap().mtime();
            assert_eq!(
                fold.render_stats(mtime, now),
                trace_stats(&p, MARK, now),
                "stats after chunk {i}"
            );
            assert_eq!(
                fold.render_tail(),
                trace_tail(&p, MARK, n),
                "tail after chunk {i}"
            );
        }
        assert!(
            fold.render_tail().ends_with("[turn 2: success]"),
            "{}",
            fold.render_tail()
        );
    }

    #[test_id(t665mgw)]
    #[test]
    fn trace_tail_renders_tool_results_and_a_pattern_argument() {
        let d = tmp("tail-results");
        let p = d.join("sp-a.log");
        let long = "r".repeat(200);
        std::fs::write(
            &p,
            format!(
                "{{\"type\":\"assistant\",\"message\":{{\"content\":[{{\"type\":\"tool_use\",\"name\":\"Grep\",\"input\":{{\"pattern\":\"needle\"}}}}]}}}}\n\
                 {{\"type\":\"user\",\"message\":{{\"content\":[{{\"type\":\"tool_result\",\"content\":\" two\\nlines \"}}]}}}}\n\
                 {{\"type\":\"user\",\"message\":{{\"content\":[{{\"type\":\"tool_result\",\"content\":[{{\"text\":\"a\"}},{{\"text\":\"b\"}}]}}]}}}}\n\
                 {{\"type\":\"user\",\"message\":{{\"content\":[{{\"type\":\"tool_result\",\"content\":\"{long}\"}}]}}}}\n"
            ),
        )
        .unwrap();
        let want = format!(
            "  $ Grep needle\n    -> two lines\n    -> a b\n    -> {}",
            "r".repeat(160)
        );
        assert_eq!(trace_tail(&p, MARK, 10), want);
    }

    // ---- transcript (`dwarf transcript`) ----

    fn said(text: &str) -> String {
        serde_json::json!({"type":"assistant","message":{"content":[{"type":"text","text":text}]}})
            .to_string()
            + "\n"
    }

    fn ran(command: &str) -> String {
        serde_json::json!({"type":"assistant","message":{"content":[
            {"type":"tool_use","name":"Bash","input":{"command":command}}]}})
        .to_string()
            + "\n"
    }

    fn got(body: &str) -> String {
        serde_json::json!({"type":"user","message":{"content":[
            {"type":"tool_result","content":body}]}})
        .to_string()
            + "\n"
    }

    fn read_back(path: &Path, reach: Reach) -> String {
        let mut out = Vec::new();
        transcript(path, MARK, reach, &mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    // covers: UC-dwarf-execution-28
    #[test_id(t2mcg9z)]
    #[test]
    fn a_transcript_blanks_every_credential_in_both_reaches() {
        let d = tmp("tr-redact");
        let p = d.join("sp-a.log");
        let gh = format!("ghp_{}", "g".repeat(36));
        let bearer = "b".repeat(40);
        let sk = format!("sk-ant-{}", "s".repeat(40));
        std::fs::write(
            &p,
            format!(
                "{MARK} 1 token={gh}\n{}{}{}",
                ran(&format!("GH_TOKEN={gh} gh pr list")),
                got(&format!("Authorization: Bearer {bearer}")),
                said(&format!("the key is {sk} then")),
            ),
        )
        .unwrap();
        let body = "  $ Bash GH_TOKEN=*** gh pr list\n    -> Authorization: Bearer ***\n  the key is *** then\n";
        assert_eq!(read_back(&p, Reach::Last(20)), body);
        assert_eq!(
            read_back(&p, Reach::All),
            format!("{MARK} 1 token=***\n{body}")
        );
    }

    #[test_id(ts6cbn1)]
    #[test]
    fn a_credential_crossing_the_clip_leaves_no_fragment() {
        let d = tmp("tr-clip");
        let p = d.join("sp-a.log");
        let command = format!("{} ghp_{}", "x".repeat(139), "g".repeat(36));
        assert_eq!(command.find("ghp_"), Some(140));
        std::fs::write(&p, ran(&command)).unwrap();
        for reach in [Reach::Last(20), Reach::All] {
            let out = read_back(&p, reach);
            assert!(!out.contains("ghp_"), "{out}");
            assert!(out.ends_with("x ***\n"), "{out}");
        }
    }

    #[test_id(t12v4yn)]
    #[test]
    fn a_transcript_reaches_the_last_moments_of_the_attempt_or_the_whole_log() {
        let d = tmp("tr-reach");
        let p = d.join("sp-a.log");
        let turn_end = "{\"type\":\"result\",\"subtype\":\"success\"}\n";
        let first = format!("{MARK} 1\n{}{turn_end}", said("first one"));
        // More than the tail window after the earliest moments of the second attempt.
        let wide = got(&"w".repeat(1_000));
        let second: String = (0..25)
            .map(|i| said(&format!("s{i}")))
            .chain(std::iter::repeat_n(wide, 250))
            .chain((25..50).map(|i| said(&format!("s{i}"))))
            .collect();
        std::fs::write(&p, format!("{first}{MARK} 2\n{second}{turn_end}")).unwrap();

        let want = |from: usize| -> String {
            (from..50).map(|i| format!("  s{i}\n")).collect::<String>() + "  [turn 1: success]\n"
        };
        assert_eq!(read_back(&p, Reach::Last(20)), want(31));
        assert_eq!(read_back(&p, Reach::Last(3)), want(48));

        let w = format!("    -> {}\n", "w".repeat(160));
        let all = format!(
            "{MARK} 1\n  first one\n  [turn 1: success]\n{MARK} 2\n{}{}{}",
            (0..25).map(|i| format!("  s{i}\n")).collect::<String>(),
            w.repeat(250),
            want(25),
        );
        assert_eq!(read_back(&p, Reach::All), all);
    }

    #[test_id(tzb27h1)]
    #[test]
    fn a_transcript_of_a_log_with_no_moments_says_so() {
        let d = tmp("tr-empty");
        let p = d.join("sp-a.log");
        std::fs::write(&p, "not json\n").unwrap();
        for reach in [Reach::Last(20), Reach::All] {
            assert_eq!(read_back(&p, reach), "(trace had no readable events)\n");
        }
    }

    // ---- wiki_write_paths / wiki_commit_paths ----

    // covers: UC-dwarf-execution-17
    #[test_id(to9lycl)]
    #[test]
    fn wiki_commit_paths_selects_own_dirty_writes_never_tasks_md() {
        let writes = vec!["wiki/notes/new.md".to_string()];
        let dirty = vec!["wiki/notes/new.md".to_string()];
        assert_eq!(
            wiki_commit_paths(&writes, &dirty),
            vec!["wiki/notes/new.md".to_string()]
        );

        // a pre-existing dirty file never named by this session's writes is not selected.
        let writes = vec!["wiki/notes/new.md".to_string()];
        let dirty = vec![
            "wiki/notes/preexist.md".to_string(),
            "wiki/notes/new.md".to_string(),
        ];
        assert_eq!(
            wiki_commit_paths(&writes, &dirty),
            vec!["wiki/notes/new.md".to_string()]
        );

        // an own write that is no longer dirty has nothing left to stage.
        let writes = vec!["wiki/notes/reverted.md".to_string()];
        let dirty = vec!["wiki/notes/other.md".to_string()];
        assert_eq!(wiki_commit_paths(&writes, &dirty), Vec::<String>::new());

        // wiki/tasks.md is excluded even as an own dirty write, alone or mixed.
        let writes = vec!["wiki/tasks.md".to_string()];
        let dirty = vec!["wiki/tasks.md".to_string()];
        assert_eq!(wiki_commit_paths(&writes, &dirty), Vec::<String>::new());
        let writes = vec!["wiki/tasks.md".to_string(), "wiki/notes/new.md".to_string()];
        let dirty = writes.clone();
        assert_eq!(
            wiki_commit_paths(&writes, &dirty),
            vec!["wiki/notes/new.md".to_string()]
        );

        // a concurrent actor's write is never selected.
        let writes = vec!["wiki/notes/mine.md".to_string()];
        let dirty = vec![
            "wiki/notes/concurrent-other.md".to_string(),
            "wiki/notes/mine.md".to_string(),
        ];
        assert_eq!(
            wiki_commit_paths(&writes, &dirty),
            vec!["wiki/notes/mine.md".to_string()]
        );

        // multiple own writes, all dirty: every one, in writes order.
        let writes = vec![
            "wiki/a.md".to_string(),
            "wiki/b.md".to_string(),
            "wiki/c.md".to_string(),
        ];
        let dirty = vec![
            "wiki/c.md".to_string(),
            "wiki/a.md".to_string(),
            "wiki/b.md".to_string(),
        ];
        assert_eq!(wiki_commit_paths(&writes, &dirty), writes);

        // no writes at all: nothing selected.
        assert_eq!(
            wiki_commit_paths(&[], &["wiki/notes/concurrent-other.md".to_string()]),
            Vec::<String>::new()
        );
    }

    #[test_id(tci8joy)]
    #[test]
    fn wiki_write_paths_reads_edit_write_notebookedit_under_the_wiki_dir() {
        let d = tmp("wiki-write");
        let wiki = d.join("wiki");
        std::fs::create_dir_all(wiki.join("notes")).unwrap();
        let target = wiki.join("notes").join("sop.md");
        std::fs::write(&target, "x").unwrap();
        let outside = d.join("elsewhere.md");
        std::fs::write(&outside, "x").unwrap();
        let log = d.join("sp-a.log");
        std::fs::write(
            &log,
            format!(
                "{{\"type\":\"assistant\",\"message\":{{\"id\":\"m1\",\"content\":[{{\"type\":\"tool_use\",\"name\":\"Write\",\"input\":{{\"file_path\":\"{}\"}}}},{{\"type\":\"tool_use\",\"name\":\"Edit\",\"input\":{{\"file_path\":\"{}\"}}}},{{\"type\":\"tool_use\",\"name\":\"Bash\",\"input\":{{\"command\":\"ls\"}}}}]}}}}\n",
                target.display(),
                outside.display()
            ),
        )
        .unwrap();
        let got = wiki_write_paths(&log, &wiki, MARK);
        assert_eq!(got, vec!["notes/sop.md".to_string()]);
    }

    // ---- groom_claims_verified (test-groom-escalation-check.sh T1) ----

    #[test_id(t825ehc)]
    #[test]
    fn groom_claims_verified_table() {
        let epoch = 1_900_000_000i64;
        let new_ts = "2030-03-17T17:47:40Z"; // epoch + 60
        let old_ts = "2030-03-17T16:46:40Z"; // epoch - 3600
        let claim = "2026-09-20T00:00:00Z groom: pass complete. Actions: ESCALATED sp-gc1.";
        let noclaim =
            "2026-09-20T00:00:00Z groom: pass complete. Actions: CLOSED sp-xx premise-gone.";
        let multi = "2026-09-20T00:00:00Z groom: Actions: ESCALATED sp-gc1. Also flagged sp-gc2 for review.";
        let ask_for = |id: &str, ts: &str, field: &str| -> String {
            let (title, desc) = if field == "description" {
                ("unrelated".to_string(), id.to_string())
            } else {
                (id.to_string(), String::new())
            };
            serde_json::json!([{"title": title, "description": desc, "created_at": ts}]).to_string()
        };

        assert_eq!(
            groom_claims_verified(noclaim, "[]", epoch),
            "",
            "no escalation keyword at all"
        );
        assert_eq!(
            groom_claims_verified(claim, "[]", epoch),
            "sp-gc1",
            "a claim with no ask bead at all is unproven"
        );
        assert_eq!(
            groom_claims_verified(claim, &ask_for("sp-gc1", new_ts, "title"), epoch),
            "",
            "a fresh matching ask verifies the claim"
        );
        assert_eq!(
            groom_claims_verified(claim, &ask_for("sp-gc1", old_ts, "title"), epoch),
            "sp-gc1",
            "an ask created before the session epoch does not excuse the claim"
        );
        assert_eq!(
            groom_claims_verified(claim, &ask_for("sp-gc1", new_ts, "description"), epoch),
            "",
            "the id may be named in the description"
        );
        assert_eq!(
            groom_claims_verified(multi, &ask_for("sp-gc1", new_ts, "title"), epoch),
            "sp-gc2",
            "two claims, only one backed"
        );
        assert_eq!(
            groom_claims_verified(multi, "[]", epoch),
            "sp-gc1, sp-gc2",
            "'flagged' is recognised as a claim keyword"
        );
        assert_eq!(groom_claims_verified("", "[]", epoch), "", "an empty log");
    }

    // ---- dwarf_fuse_minutes ----

    // covers: UC-cockpit-observability-15
    #[test_id(ttsje29)]
    #[test]
    fn dwarf_fuse_minutes_no_worktree_is_question_mark() {
        let d = tmp("fuse-nowt");
        assert_eq!(
            dwarf_fuse_minutes(&d.join("worktree/sp-x"), None, 1000),
            "?"
        );
    }

    // covers: UC-cockpit-observability-15
    #[test_id(t08iyov)]
    #[test]
    fn dwarf_fuse_minutes_stale_worktree_is_a_positive_number() {
        let d = tmp("fuse-stale");
        let wt = d.join("worktree/sp-x");
        std::fs::create_dir_all(&wt).unwrap();
        let old = crate::util::now_epoch() - 90 * 60;
        std::fs::write(wt.join("stale.txt"), "x").unwrap();
        set_mtime(&wt.join("stale.txt"), old);
        set_mtime(&wt, old);
        let fuse = dwarf_fuse_minutes(&wt, None, crate::util::now_epoch());
        let n: i64 = fuse.parse().unwrap();
        assert!((85..=95).contains(&n), "got {n}");
    }

    fn set_mtime(p: &Path, epoch: i64) {
        let t = filetime_like(epoch);
        let times = (t, t);
        unsafe {
            let cpath = std::ffi::CString::new(p.to_str().unwrap()).unwrap();
            let utimbuf = libc::utimbuf {
                actime: times.0,
                modtime: times.1,
            };
            libc::utime(cpath.as_ptr(), &utimbuf);
        }
    }
    fn filetime_like(epoch: i64) -> libc::time_t {
        epoch as libc::time_t
    }

    // ---- dwarf_lease_minutes (test-dwarf-lease.sh) ----

    #[test_id(tnafcys)]
    #[test]
    fn dwarf_lease_minutes_table() {
        let d = tmp("lease");
        let run = d.join("run");
        std::fs::create_dir_all(run.join("dwarf")).unwrap();
        let bead = "sp-test01";

        assert_eq!(dwarf_lease_minutes(bead, &run, 1000), "?", "no lease file");

        let now = 1_000_000i64;
        std::fs::write(
            run.join("dwarf").join(format!("{bead}.lease")),
            (now + 600).to_string(),
        )
        .unwrap();
        assert_eq!(
            dwarf_lease_minutes(bead, &run, now),
            "10",
            "a 600s future deadline renders ~10m"
        );

        std::fs::write(
            run.join("dwarf").join(format!("{bead}.lease")),
            (now - 120).to_string(),
        )
        .unwrap();
        assert_eq!(
            dwarf_lease_minutes(bead, &run, now),
            "-2",
            "a past deadline renders negative minutes"
        );

        std::fs::write(run.join("dwarf").join(format!("{bead}.lease")), "").unwrap();
        assert_eq!(
            dwarf_lease_minutes(bead, &run, now),
            "?",
            "an empty lease file"
        );

        std::fs::write(
            run.join("dwarf").join(format!("{bead}.lease")),
            "not-a-number",
        )
        .unwrap();
        assert_eq!(
            dwarf_lease_minutes(bead, &run, now),
            "?",
            "a non-numeric lease file"
        );

        assert_eq!(dwarf_lease_minutes("", &run, now), "?", "an empty bead id");
    }

    // ---- _tsd_dwarf_session ----

    #[test_id(tuef3kc)]
    #[test]
    fn tsd_dwarf_session_is_best_effort_and_never_panics_without_tsd_write() {
        struct NoExec;
        impl Exec for NoExec {
            fn exec(
                &self,
                _prog: &str,
                _args: &[String],
                _stdin: Option<Vec<u8>>,
                _cwd: Option<&Path>,
            ) -> crate::util::Out {
                crate::util::Out::fail(127, "no such program")
            }
        }
        let fields = SessionFields {
            wall_s: Some(12),
            api_s: Some(9),
            turns: Some(3),
            cost_usd: Some(0.12345),
            ..Default::default()
        };
        tsd_dwarf_session(&NoExec, "run", "sp-a", "builder", 0, "closed", &fields);
        // reaching here without panicking is the whole assertion: best-effort, exit status ignored.
    }
}
