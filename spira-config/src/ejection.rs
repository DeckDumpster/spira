//! What an ejected bead is told: the failing tests, where each failed, the tail of its output.
//! The eject paths record it as an `eject-failure` fact beside the transition; the next dwarf's
//! brief prints it first. A test that ejects several beads on unrelated diffs is a red on the
//! base or in the gate, and the digest says so.

use std::process::Stdio;

use crate::fact_kind::{EJECT_FAILURE, SEND_BACK_LOGS};

const TIP_PREFIX: &str = "tip ";
const FILES_PREFIX: &str = "files ";
const FILES_CUT_PREFIX: &str = "files-cut ";
const FAIL_PREFIX: &str = "FAIL ";
const ALSO_PREFIX: &str = "ALSO ";
const MAX_FAILURES: usize = 8;
const TAIL_LINES: usize = 6;
const STEP_PREFIX: &str = "STEP ";
const WHY_PREFIX: &str = "why ";
const STEP_LINE_MAX: usize = 500;
const LINE_MAX: usize = 200;
const FILES_MAX: usize = 40;
const DIGEST_MAX: usize = 5500;
/// The file of a gate's send-back entry that holds its whole output.
pub const TRIAL_OUT: &str = "trial.out";
/// How far back a digest still says something about the base: older ones are another era's red.
pub const LOOKBACK_SECS: i64 = 7 * 24 * 3600;
/// How many other beads a test must have failed on, on unrelated diffs, before it is a flip.
pub const FLIP_MIN_BEADS: usize = 2;
const MORE_PREFIX: &str = "... and ";
const MORE_SUFFIX: &str = " more failing tests";
const CUT_SUFFIX: &str = " more lines cut";
const UNRECOGNISED: &str = "no recognisable failure";
const UNTOLD: &str = "cannot tell which line failed; the output ends:";
const UNTOLD_TAIL_MAX: usize = 120;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub test: String,
    pub location: Option<String>,
    pub tail: Vec<String>,
}

fn clip(l: &str) -> String {
    clip_to(l, LINE_MAX)
}

fn location_of(line: &str) -> Option<String> {
    let rest = line
        .split_once(" panicked at ")?
        .1
        .trim()
        .trim_end_matches(':');
    let mut parts = rest.rsplitn(3, ':');
    let (_col, line_no, file) = (parts.next()?, parts.next()?, parts.next()?);
    (line_no.bytes().all(|b| b.is_ascii_digit()) && !file.is_empty())
        .then(|| format!("{file}:{line_no}"))
}

fn block_name(line: &str) -> Option<&str> {
    line.strip_prefix("---- ")?.strip_suffix(" stdout ----")
}

/// Where the block of `name` opened before `lines` ends. libtest does not indent captured output,
/// so a quoted run's own `failures:` and block headers sit in it: only the list naming `name` closes
/// it, or a header of another test that list names. Output with no such list ends at the first
/// header, `failures:` or `test result:`.
fn block_len(lines: &[&str], name: &str) -> usize {
    let listed = |at: usize| lines[at + 1..].iter().map_while(|l| l.strip_prefix("    "));
    match (0..lines.len()).find(|&i| lines[i] == "failures:" && listed(i).any(|n| n == name)) {
        Some(list) => lines[..list]
            .iter()
            .position(|l| block_name(l).is_some_and(|m| listed(list).any(|n| n == m)))
            .unwrap_or(list),
        None => lines
            .iter()
            .position(|l| {
                block_name(l).is_some() || *l == "failures:" || l.starts_with("test result:")
            })
            .unwrap_or(lines.len()),
    }
}

/// `output` as its libtest `---- name stdout ----` blocks, and the lines outside every block.
pub fn libtest_blocks(output: &str) -> (Vec<(&str, Vec<&str>)>, Vec<&str>) {
    let lines: Vec<&str> = output.lines().collect();
    let (mut blocks, mut outside) = (Vec::new(), Vec::new());
    let mut i = 0;
    while i < lines.len() {
        if let Some(name) = block_name(lines[i]) {
            let body = &lines[i + 1..];
            let len = block_len(body, name);
            blocks.push((name, body[..len].to_vec()));
            i += 1 + len;
        } else {
            outside.push(lines[i]);
            i += 1;
        }
    }
    (blocks, outside)
}

/// The failing tests of a `cargo test` output: each `---- name stdout ----` block, its panic
/// location, and the last lines of its output. A test listed as FAILED with no block keeps its name.
pub fn failures(output: &str) -> Vec<Failure> {
    let (blocks, outside) = libtest_blocks(output);
    let mut out: Vec<Failure> = Vec::new();
    for (test, body) in blocks {
        let location = body.iter().find_map(|l| location_of(l));
        let kept: Vec<&str> = body
            .iter()
            .copied()
            .filter(|l| !l.trim().is_empty() && !l.starts_with("note: run with `RUST_BACKTRACE"))
            .collect();
        let tail = kept[kept.len().saturating_sub(TAIL_LINES)..]
            .iter()
            .map(|l| clip(l))
            .collect();
        out.push(Failure {
            test: test.to_string(),
            location,
            tail,
        });
    }
    nextest_failures(&outside, &mut out);
    for name in outside
        .iter()
        .filter_map(|l| l.strip_prefix("test ")?.strip_suffix(" ... FAILED"))
    {
        if !out.iter().any(|f| f.test == name) {
            out.push(Failure {
                test: name.to_string(),
                location: None,
                tail: Vec::new(),
            });
        }
    }
    out
}

fn is_rule_line(l: &str) -> bool {
    if l.starts_with("    ") {
        return false;
    }
    let l = l.trim();
    l.chars().count() >= 3 && l.chars().all(|c| c == '─' || c == '-')
}

/// Each red nextest status line opens a block ended by the next status line, a rule line or
/// `Summary [`; a name already listed, as at the end-of-run repeat, adds nothing.
fn nextest_failures(lines: &[&str], out: &mut Vec<Failure>) {
    let mut cur: Option<(&str, Vec<&str>)> = None;
    let mut close = |cur: &mut Option<(&str, Vec<&str>)>| {
        let Some((test, body)) = cur.take() else {
            return;
        };
        if out.iter().any(|f| f.test == test) {
            return;
        }
        let kept: Vec<&str> = body
            .iter()
            .map(|l| l.trim_start())
            .filter(|l| {
                !l.is_empty()
                    && !l.starts_with("running ")
                    && !l.starts_with("note: run with `RUST_BACKTRACE")
                    && !l.ends_with(" ───")
            })
            .collect();
        let from = kept
            .iter()
            .position(|l| l.contains(" panicked at "))
            .unwrap_or(kept.len().saturating_sub(TAIL_LINES));
        let tail = &kept[from..(from + TAIL_LINES).min(kept.len())];
        let location = body.iter().find_map(|l| location_of(l));
        out.push(Failure {
            test: test.to_string(),
            location,
            tail: tail.iter().map(|l| clip(l)).collect(),
        });
    };
    for &line in lines {
        let summary = line.trim_start().starts_with("Summary [") && !crate::unit_tier::quoted(line);
        if crate::unit_tier::nextest_status(line) || is_rule_line(line) || summary {
            close(&mut cur);
            cur = crate::unit_tier::nextest_red(line).map(|n| (n, Vec::new()));
        } else if let Some((_, body)) = cur.as_mut() {
            body.push(line);
        }
    }
    close(&mut cur);
}

fn clip_to(l: &str, max: usize) -> String {
    l.chars().filter(|c| !c.is_control()).take(max).collect()
}

fn failed_phase(line: &str) -> Option<String> {
    line.trim()
        .strip_prefix("gate: phase '")?
        .split_once("' failed")
        .map(|(n, _)| format!("phase:{n}"))
}

/// The red steps of a `run_all`-composed output: (unit, the step's own text) for each
/// `gate-step RED` marker, then the text after the last marker when a phase failed in it. An
/// output with no marker is one step, `gate`; markers with no RED leave the text after the last
/// one as the step, named for the phase that failed.
pub fn red_steps(output: &str) -> Vec<(String, String)> {
    let mut steps = Vec::new();
    let mut seen_marker = false;
    let mut buf: Vec<&str> = Vec::new();
    let mut after_markers = None;
    for line in output.lines() {
        if let Some(rest) = line.trim().strip_prefix("gate-step ") {
            seen_marker = true;
            if rest.starts_with("RED") {
                let unit = rest
                    .split_once(" :: ")
                    .map(|(_, u)| u.trim())
                    .unwrap_or("gate");
                steps.push((unit.to_string(), buf.join("\n")));
            }
            buf.clear();
            after_markers = None;
        } else {
            after_markers = after_markers.or_else(|| failed_phase(line));
            if !line.starts_with("gate: ") {
                buf.push(line);
            }
        }
    }
    if !seen_marker {
        return vec![("gate".to_string(), output.to_string())];
    }
    if steps.is_empty() {
        let unit = output.lines().find_map(failed_phase);
        steps.push((unit.unwrap_or_else(|| "gate".to_string()), buf.join("\n")));
    } else if let Some(unit) = after_markers {
        steps.push((unit, buf.join("\n")));
    }
    steps
}

/// The record's `why` lines and steps for a red whose base is red too: the steps the branch is
/// charged with, and one line naming the units inherited from the base. A red with nothing left
/// to charge keeps every step.
pub fn charged_steps(output: &str, inherited: &[String]) -> (Vec<String>, Vec<(String, String)>) {
    let steps = red_steps(output);
    let (kept, dropped): (Vec<_>, Vec<_>) = steps
        .iter()
        .cloned()
        .partition(|(u, _)| !inherited.contains(u));
    if dropped.is_empty() || kept.is_empty() {
        return (Vec::new(), steps);
    }
    let names: Vec<&str> = dropped.iter().map(|(u, _)| u.as_str()).collect();
    (
        vec![format!(
            "inherited from the base, not charged to this branch: {}",
            names.join(" ")
        )],
        kept,
    )
}

fn is_positive_control(l: &str) -> bool {
    (l.starts_with("fence:") && l.contains(" checked ")) || l.starts_with("spira-lint: clean")
}

fn is_finding_start(rest: &str) -> bool {
    let mut it = rest.split(' ');
    let (Some(rule), Some(loc)) = (it.next(), it.next()) else {
        return false;
    };
    let Some(rule) = rule.strip_suffix(':') else {
        return false;
    };
    let Some(loc) = loc.strip_suffix(':') else {
        return false;
    };
    let ident = !rule.is_empty()
        && rule
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    let (path, no) = loc.rsplit_once(':').unwrap_or(("", ""));
    ident && !path.is_empty() && !no.is_empty() && no.bytes().all(|b| b.is_ascii_digit())
}

/// A round's `member=<culprit> <finding>` line as spira-lint's own `<finding>`.
fn strip_member(l: &str) -> &str {
    let Some(who) = l.strip_prefix("member=") else {
        return l;
    };
    if who.starts_with("the base itself (") {
        return who.split_once(") ").map(|(_, f)| f).unwrap_or(who);
    }
    if who.starts_with("commit ") {
        let starts = who
            .char_indices()
            .filter(|(_, c)| *c == ' ')
            .map(|(i, _)| i + 1);
        return starts
            .map(|i| &who[i..])
            .find(|r| is_finding_start(r))
            .unwrap_or(who);
    }
    who.split_once(' ').map(|(_, f)| f).unwrap_or(who)
}

/// What one red step's text contributes: failing tests, else compiler errors with their
/// locations, else the text's own finding lines.
pub fn step_failure(unit: &str, text: &str) -> Vec<String> {
    let fs = failures(text);
    let mut out = Vec::new();
    if !fs.is_empty() {
        for f in fs.iter().take(MAX_FAILURES) {
            out.push(format!(
                "{FAIL_PREFIX}{}{}",
                f.test,
                f.location
                    .as_ref()
                    .map(|l| format!(" at {l}"))
                    .unwrap_or_default()
            ));
            out.extend(f.tail.iter().map(|l| format!("    {l}")));
        }
        if fs.len() > MAX_FAILURES {
            out.push(format!(
                "{MORE_PREFIX}{}{MORE_SUFFIX}",
                fs.len() - MAX_FAILURES
            ));
        }
        return out;
    }
    let lines: Vec<&str> = text.lines().collect();
    let loc_after = |i: usize| {
        lines[i + 1..]
            .iter()
            .take(3)
            .find(|n| n.trim_start().starts_with("--> "))
    };
    for (i, l) in lines.iter().enumerate() {
        let loc = loc_after(i);
        if l.starts_with("error[") || (l.starts_with("error:") && loc.is_some()) {
            out.push(clip_to(l, STEP_LINE_MAX));
            out.extend(loc.map(|n| clip_to(n, STEP_LINE_MAX)));
        }
    }
    if !out.is_empty() {
        return out;
    }
    let lines = without_noise(&lines);
    if unit == "gate" || unit.starts_with("phase:") {
        let body: Vec<&str> = lines
            .iter()
            .copied()
            .filter(|l| !l.trim().is_empty())
            .collect();
        out.push(format!(
            "{UNRECOGNISED} in {} lines; the last follow:",
            body.len()
        ));
        out.extend(body.iter().map(|l| clip_to(l, STEP_LINE_MAX)));
        return out;
    }
    for l in lines {
        let l = strip_member(l);
        if l.trim().is_empty() || is_positive_control(l) {
            continue;
        }
        let l = clip_to(l, STEP_LINE_MAX);
        if !out.contains(&l) {
            out.push(l);
        }
    }
    out
}

/// Whether a red step's output is judged by `fence_failure`: the lint, or a fence.
pub fn is_fence_red(step: &str) -> bool {
    step == "spira-lint" || crate::round_step::fence_of(step).is_some()
}

/// One line saying what a red fence or lint said was wrong: its first finding or error, with the
/// location rustc puts under it. With none, it says so and ends with the output's last lines,
/// never a passing check's.
pub fn fence_failure(output: &str) -> String {
    let lines = without_noise(&output.lines().collect::<Vec<_>>());
    if let Some(i) = lines.iter().position(|l| is_report(strip_member(l))) {
        let at = lines[i + 1..]
            .iter()
            .take(3)
            .map(|l| l.trim_start())
            .find(|l| l.starts_with("--> "))
            .filter(|_| lines[i].starts_with("error"));
        let line = clip_to(lines[i].trim(), STEP_LINE_MAX);
        return at.map_or(line.clone(), |at| format!("{at}: {line}"));
    }
    let mut tail: Vec<String> = Vec::new();
    let mut room = UNTOLD_TAIL_MAX;
    for l in lines.iter().rev().map(|l| l.trim()) {
        if l.is_empty() || is_positive_control(l) {
            continue;
        }
        if !tail.is_empty() && l.len() > room {
            break;
        }
        tail.push(clip_to(l, room));
        room = room.saturating_sub(l.len() + 3);
        if room == 0 {
            break;
        }
    }
    tail.reverse();
    format!("{UNTOLD} {}", tail.join(" | "))
}

/// Cargo's status form: a capitalised word right-aligned to column 12, then its object.
fn is_progress(l: &str) -> bool {
    let rest = l.trim_start_matches(' ');
    let indent = l.len() - rest.len();
    let Some((word, object)) = rest.split_once(' ') else {
        return false;
    };
    let mut c = word.chars();
    indent > 0
        && indent + word.len() == 12
        && c.next().is_some_and(|c| c.is_ascii_uppercase())
        && c.all(|c| c.is_ascii_lowercase() || c == '-')
        && !object.starts_with('[')
}

/// Whether a line reports an error or a finding, which a cut digest must keep.
fn is_report(l: &str) -> bool {
    let l = l.trim_start();
    let first_is_location = l.split(' ').next().is_some_and(|w| {
        let mut parts = w.trim_end_matches(':').split(':');
        let path = parts.next().is_some_and(|p| p.contains(['/', '.']));
        let no = parts.next().is_some_and(|n| n.parse::<u32>().is_ok());
        w.ends_with(':') && path && no
    });
    l.starts_with("error:")
        || l.starts_with("error[")
        || l.starts_with("--> ")
        || l.contains(" panicked at ")
        || first_is_location
        || is_finding_start(l)
}

/// `lines` without cargo's progress, and without each warning block: a `warning` line and the
/// indented lines after it.
fn without_noise<'a>(lines: &[&'a str]) -> Vec<&'a str> {
    let mut kept = Vec::new();
    let mut in_warning = false;
    for l in lines {
        if l.starts_with("warning") {
            in_warning = true;
        } else if !(in_warning && l.starts_with(char::is_whitespace)) {
            in_warning = false;
            if !is_progress(l) {
                kept.push(*l);
            }
        }
    }
    kept
}

/// The digest: the tip judged, the files its diff changes, where the full output is kept, the
/// attribution lines, then for each red step its failure lines. Over the size limit the structure
/// is kept first, then error and finding lines, then the end of the output, and the cut counted.
pub fn digest_steps(
    tip: &str,
    files: &[String],
    why: &[String],
    steps: &[(String, String)],
    full: Option<&str>,
) -> String {
    let mut lines = vec![format!("{TIP_PREFIX}{tip}")];
    lines.extend(full.map(|id| format!("full output: work logs {id} {TRIAL_OUT}")));
    lines.extend(
        why.iter()
            .map(|w| format!("{WHY_PREFIX}{}", clip_to(w, STEP_LINE_MAX))),
    );
    let head = lines.len();
    for (unit, text) in steps {
        lines.push(format!("{STEP_PREFIX}{unit}"));
        for l in step_failure(unit, text) {
            lines.push(if l.starts_with(FAIL_PREFIX) {
                l
            } else {
                format!("  {l}")
            });
        }
    }
    let keep = within(&lines, head);
    let kept = keep.iter().filter(|k| **k).count();
    let mut d: String = lines
        .iter()
        .zip(&keep)
        .filter(|(_, k)| **k)
        .map(|(l, _)| format!("{l}\n"))
        .collect();
    if kept < lines.len() {
        d += &format!("... {}{CUT_SUFFIX}\n", lines.len() - kept);
    }
    let room = DIGEST_MAX.saturating_sub(d.chars().count());
    let at = d.find('\n').map_or(d.len(), |i| i + 1);
    d.insert_str(at, &files_lines(files, room));
    d
}

/// Which of `lines` fit the digest; the first `head` are its header.
fn within(lines: &[String], head: usize) -> Vec<bool> {
    let size = |l: &String| l.chars().count() + 1;
    if lines.iter().map(size).sum::<usize>() <= DIGEST_MAX {
        return vec![true; lines.len()];
    }
    let mut room = DIGEST_MAX - format!("... {}{CUT_SUFFIX}\n", lines.len()).len();
    let mut keep = vec![false; lines.len()];
    let mut take = |i: usize| {
        let fits = size(&lines[i]) <= room;
        if fits && !keep[i] {
            room -= size(&lines[i]);
            keep[i] = true;
        }
        fits
    };
    let structure = |l: &str| {
        l.starts_with(STEP_PREFIX)
            || l.starts_with(FAIL_PREFIX)
            || l.starts_with(MORE_PREFIX)
            || l.trim_start().starts_with(UNRECOGNISED)
    };
    for (i, l) in lines.iter().enumerate() {
        if i < head || structure(l) {
            take(i);
        }
    }
    for (i, l) in lines.iter().enumerate() {
        if is_report(l) {
            take(i);
        }
    }
    for i in (0..lines.len()).rev() {
        if !take(i) {
            break;
        }
    }
    keep
}

/// The `files` line with as many leading paths as fit in `room` characters, then a `files-cut` line
/// counting the rest.
fn files_lines(files: &[String], room: usize) -> String {
    let fits = |n: usize| {
        let shown = format!("{FILES_PREFIX}{}\n", files[..n].join(" "));
        let cut = if n < files.len() {
            format!("{FILES_CUT_PREFIX}{} more\n", files.len() - n)
        } else {
            String::new()
        };
        let s = if n == 0 { cut } else { shown + &cut };
        (s.chars().count() <= room).then_some(s)
    };
    let n = files.len().min(FILES_MAX);
    (0..=n).rev().find_map(fits).unwrap_or_default()
}

pub fn digest(tip: &str, files: &[String], output: &str) -> String {
    digest_steps(tip, files, &[], &red_steps(output), None)
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Parsed {
    pub tip: String,
    pub files: Vec<String>,
    pub files_cut: bool,
    pub tests: Vec<String>,
}

pub fn parse(digest: &str) -> Parsed {
    let mut p = Parsed::default();
    for l in digest.lines() {
        if let Some(t) = l.strip_prefix(TIP_PREFIX) {
            p.tip = t.trim().to_string();
        } else if l.starts_with(FILES_CUT_PREFIX) {
            p.files_cut = true;
        } else if let Some(f) = l.strip_prefix(FILES_PREFIX) {
            p.files = f.split_whitespace().map(String::from).collect();
        } else if let Some(t) = l.strip_prefix(FAIL_PREFIX) {
            p.tests
                .push(t.split(" at ").next().unwrap_or(t).trim().to_string());
        }
    }
    p
}

/// The other beads a digest's failing tests already ejected, on a different tip and a diff that
/// shares no file with this one, with the tests they share.
pub fn shared_reds(
    bead: &str,
    this: &str,
    prior: &[(String, String)],
) -> Vec<(String, Vec<String>)> {
    let me = parse(this);
    if me.files.is_empty() || me.files_cut {
        return Vec::new();
    }
    let mut seen: Vec<(String, Vec<String>)> = Vec::new();
    for (other, text) in prior {
        let o = parse(text);
        let shared: Vec<String> = me
            .tests
            .iter()
            .filter(|t| o.tests.contains(t))
            .cloned()
            .collect();
        let disjoint = !o.files.is_empty() && !o.files.iter().any(|f| me.files.contains(f));
        if other == bead || o.files_cut || o.tip == me.tip || shared.is_empty() || !disjoint {
            continue;
        }
        match seen.iter_mut().find(|(b, _)| b == other) {
            Some((_, ts)) => {
                let new: Vec<String> = shared.into_iter().filter(|t| !ts.contains(t)).collect();
                ts.extend(new);
            }
            None => seen.push((other.clone(), shared)),
        }
    }
    seen
}

/// The failing tests of `this` when every one of them also failed on at least [`FLIP_MIN_BEADS`]
/// other beads with unrelated diffs, each with those beads. `None` for a digest with no named test or a
/// truncated list, and for any test the evidence does not cover.
pub fn flipped(
    bead: &str,
    this: &str,
    prior: &[(String, String)],
) -> Option<Vec<(String, Vec<String>)>> {
    let tests = parse(this).tests;
    if tests.is_empty()
        || this.lines().map(str::trim_start).any(|l| {
            l.starts_with(MORE_PREFIX) && l.ends_with(MORE_SUFFIX)
                || l.starts_with("... ") && l.ends_with(CUT_SUFFIX)
        })
    {
        return None;
    }
    let shared = shared_reds(bead, this, prior);
    tests
        .into_iter()
        .map(|t| {
            let beads: Vec<String> = shared
                .iter()
                .filter(|(_, ts)| ts.contains(&t))
                .map(|(b, _)| b.clone())
                .collect();
            (beads.len() >= FLIP_MIN_BEADS).then_some((t, beads))
        })
        .collect()
}

/// The digest with the shared-red verdict appended, when there is one.
pub fn with_shared(this: &str, shared: &[(String, Vec<String>)]) -> String {
    if shared.is_empty() {
        return this.to_string();
    }
    let mut d = this.trim_end_matches('\n').to_string();
    for (other, tests) in shared {
        d += &format!(
            "\n{ALSO_PREFIX}{other} was ejected on {} with a different diff",
            tests.join(", ")
        );
    }
    d += "\nthe same test failing on unrelated diffs is a red on the base or in the gate, not in this branch\n";
    d
}

/// Records the red `steps`' failure as the bead's `eject-failure` fact. `lc` runs `spira-lc <args>`
/// and answers its stdout.
#[allow(clippy::too_many_arguments)]
pub fn record(
    lc: &dyn Fn(&[String]) -> Result<String, String>,
    bead: &str,
    tip: &str,
    files: &[String],
    why: &[String],
    steps: &[(String, String)],
    actor: &str,
    full: Option<&str>,
) -> Result<(), String> {
    let d = digest_steps(tip, files, why, steps, full);
    let prior = prior(lc, now() - LOOKBACK_SECS).unwrap_or_default();
    let d = with_shared(&d, &shared_reds(bead, &d, &prior));
    lc(&[
        "fact".into(),
        "add".into(),
        bead.into(),
        "--kind".into(),
        EJECT_FAILURE.as_str().into(),
        "--actor".into(),
        actor.into(),
        "--cause".into(),
        d,
    ])
    .map(|_| ())
}

/// Keeps one entry of `files` and records it as a `send-back-logs` fact on each bead in `beads`.
/// Answers the entry id; no bead is told of an entry that was not written.
pub fn keep_and_reference(
    lc: &dyn Fn(&[String]) -> Result<String, String>,
    run: &std::path::Path,
    beads: &[&str],
    actor: &str,
    files: &[(String, Vec<u8>)],
    keep_days: u32,
) -> Result<String, String> {
    let id = crate::sendback::keep(run, actor, files, keep_days, now(), &|| {
        crate::sendback::held_by_open_items(lc)
    })?;
    reference(lc, beads, actor, &id)?;
    Ok(id)
}

/// Keeps the reason sift sends `bead` back with as `sift.txt` and references it from the bead's facts.
pub fn keep_sift(
    lc: &dyn Fn(&[String]) -> Result<String, String>,
    run: &std::path::Path,
    bead: &str,
    reason: &str,
) -> Result<String, String> {
    let days = crate::process::cfg_parse::<u32>("SPIRA_SENDBACK_KEEP_DAYS")?;
    keep_and_reference(
        lc,
        run,
        &[bead],
        "sift",
        &[("sift.txt".to_string(), reason.as_bytes().to_vec())],
        days,
    )
}

/// Writes the `send-back-logs` fact naming `id` on each bead.
pub fn reference(
    lc: &dyn Fn(&[String]) -> Result<String, String>,
    beads: &[&str],
    actor: &str,
    id: &str,
) -> Result<(), String> {
    for b in beads {
        lc(&[
            "fact".into(),
            "add".into(),
            (*b).into(),
            "--kind".into(),
            SEND_BACK_LOGS.as_str().into(),
            "--actor".into(),
            actor.into(),
            "--cause".into(),
            id.into(),
        ])?;
    }
    Ok(())
}

/// The `eject-failure` digests recorded since `since`, as (bead, digest).
pub fn prior(
    lc: &dyn Fn(&[String]) -> Result<String, String>,
    since: i64,
) -> Result<Vec<(String, String)>, String> {
    lc(&[
        "fact".into(),
        "list".into(),
        "--kinds".into(),
        EJECT_FAILURE.as_str().into(),
        "--since".into(),
        since.to_string(),
    ])
    .map(|o| prior_digests(&o))
}

fn prior_digests(facts_json: &str) -> Vec<(String, String)> {
    let Ok(serde_json::Value::Array(rows)) =
        serde_json::from_str::<serde_json::Value>(facts_json.trim())
    else {
        return Vec::new();
    };
    let s = |r: &serde_json::Value, k: &str| {
        r.get(k)
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    rows.iter()
        .map(|r| (s(r, "issue_id"), s(r, "new_value")))
        .collect()
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// `lc` for [`record`]: the installed `spira-lc`, bounded.
pub fn cli(args: &[String]) -> Result<String, String> {
    let o = crate::bounded::bounded("spira-lc")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("spira-lc: {e}"))?;
    if o.status.success() {
        Ok(String::from_utf8_lossy(&o.stdout).to_string())
    } else {
        Err(format!(
            "spira-lc exited {:?}: {}",
            o.status.code(),
            String::from_utf8_lossy(&o.stderr)
                .lines()
                .next()
                .unwrap_or("")
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    const OUT: &str = "running 2 tests\ntest ci_cut::ok ... ok\ntest ci_cut::finds_config ... FAILED\n\nfailures:\n\n---- ci_cut::finds_config stdout ----\nthread 'ci_cut::finds_config' panicked at spira/sim/tests/ci_cut.rs:70:9:\nno built spira-config beside <target>/dwarf or on PATH\nnote: run with `RUST_BACKTRACE=1` environment variable to display a backtrace\n\n\nfailures:\n    ci_cut::finds_config\n\ntest result: FAILED. 1 passed; 1 failed\n";

    #[test_id(t59they)]
    #[test]
    fn a_failing_test_is_named_with_its_panic_location_and_output_tail() {
        let f = failures(OUT);
        assert_eq!(f.len(), 1, "{f:?}");
        assert_eq!(f[0].test, "ci_cut::finds_config");
        assert_eq!(
            f[0].location.as_deref(),
            Some("spira/sim/tests/ci_cut.rs:70")
        );
        assert!(
            f[0].tail.last().unwrap().contains("no built spira-config"),
            "{:?}",
            f[0].tail
        );
        assert!(f[0].tail.iter().all(|l| !l.contains("RUST_BACKTRACE")));
    }

    #[test_id(tbb10aq)]
    #[test]
    fn a_failed_test_with_no_block_keeps_its_name_and_unnamed_output_keeps_its_own_lines() {
        assert_eq!(failures("test a::b ... FAILED\n")[0].test, "a::b");
        let d = digest("t1", &[], "one\ntwo\nlint broke\n");
        assert!(
            d.contains("STEP gate") && d.contains("  lint broke") && d.contains("  one"),
            "{d}"
        );
    }

    fn nextest_fail(name: &str, body: &str) -> String {
        format!("        FAIL [   0.300s] (3533/6077) bin/x {name}\n  stderr ───\n\n{body}\n")
    }

    const SUMMARY: &str =
        "------------\n     Summary [  81.070s] 6077 tests run: 6075 passed, 2 failed\n";

    /// A nested nextest run's log as nextest prints it back: every line four columns in.
    const QUOTED_NEXTEST: &str = "    ────────────\n         TIMEOUT [   2.0s] (1/1) tiny t::hangs\n      stderr ───\n        stall-capture: blocked\n    ────────────\n         Summary [   2.0s] 1 test run: 0 passed, 1 timed out\n         TIMEOUT [   2.0s] tiny t::hangs";

    #[test_id(td7qaiw)]
    #[test]
    fn a_nextest_log_quoted_in_a_failing_tests_output_adds_no_failure() {
        let body = format!("    thread 't::outer' panicked at src/x.rs:12:9:\n    killed too late:\n{QUOTED_NEXTEST}");
        let out = format!("{}{SUMMARY}", nextest_fail("t::outer", &body));
        let f = failures(&out);
        assert_eq!(
            f.iter().map(|f| f.test.as_str()).collect::<Vec<_>>(),
            ["t::outer"],
            "{f:?}"
        );
        assert_eq!(f[0].location.as_deref(), Some("src/x.rs:12"));
    }

    #[test_id(th3lb7o)]
    #[test]
    fn a_libtest_run_quoted_in_a_failing_tests_block_adds_no_failure() {
        let quoted = "running 1 test\ntest t::hangs ... FAILED\n\nfailures:\n\n---- t::hangs stdout ----\nboom\n\nfailures:\n    t::hangs\n\ntest result: FAILED. 0 passed; 1 failed\n        TIMEOUT [   2.0s] (1/1) tiny t::hangs";
        let out = format!("test t::outer ... FAILED\n\nfailures:\n\n---- t::outer stdout ----\nthread 't::outer' panicked at src/x.rs:12:9:\ninner run:\n{quoted}\n---- t::second stdout ----\nbad\n\nfailures:\n    t::outer\n    t::second\n\ntest result: FAILED. 0 passed; 2 failed\n");
        let f = failures(&out);
        assert_eq!(
            f.iter().map(|f| f.test.as_str()).collect::<Vec<_>>(),
            ["t::outer", "t::second"],
            "{f:?}"
        );
        assert_eq!(f[0].location.as_deref(), Some("src/x.rs:12"));
    }

    #[test_id(t9vnxdg)]
    #[test]
    fn a_nextest_fail_after_cargo_warnings_is_named_first_with_its_panic_and_no_warning() {
        let warnings: String = (0..30)
            .map(|i| format!("warning: profile package spec `p{i}` did not match any packages\n"))
            .collect();
        let out = format!("{warnings}{}        PASS [   0.1s] (1/2) bin/x a::ok\n{SUMMARY}        FAIL [   0.300s] (3533/6077) bin/x t::boom\nerror: test run failed\n", nextest_fail("t::boom", "    thread 't::boom' panicked at src/x.rs:12:9:\n    left != right\n    note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace"));
        let d = digest_steps("t1", &[], &[], &[("phase:test".to_string(), out)], None);
        let l: Vec<&str> = d.lines().collect();
        let at = l.iter().position(|l| *l == "STEP phase:test").unwrap();
        assert_eq!(l[at + 1], "FAIL t::boom at src/x.rs:12", "{d}");
        assert!(
            l[at + 2].contains("panicked at") || l[at + 2].contains("left != right"),
            "{d}"
        );
        assert!(!d.contains("warning:"), "{d}");
        assert_eq!(d.matches("FAIL t::boom").count(), 1, "{d}");
    }

    #[test_id(txntiku)]
    #[test]
    fn the_phase_test_step_of_a_nextest_red_names_the_failure_under_it() {
        let out = format!(
            "{}{SUMMARY}gate-step RED :: phase:test\n",
            nextest_fail(
                "t::boom",
                "    thread 't::boom' panicked at src/x.rs:12:9:\n    bad"
            )
        );
        let d = digest("t1", &[], &out);
        assert!(d.contains("STEP phase:test\nFAIL t::boom at src/x.rs:12\n      thread 't::boom' panicked at src/x.rs:12:9:\n      bad\n"), "{d}");
    }

    #[test_id(tblo5ar)]
    #[test]
    fn a_nextest_fail_without_a_panic_keeps_its_stderr() {
        let out = nextest_fail("t::sandbox", "    bwrap: No permissions to create a new namespace\n    (test failed with exit code 1)");
        let f = failures(&out);
        assert_eq!(f.len(), 1, "{f:?}");
        assert_eq!(f[0].location, None);
        assert_eq!(
            f[0].tail,
            [
                "bwrap: No permissions to create a new namespace",
                "(test failed with exit code 1)"
            ]
        );
    }

    #[test_id(t83kuig)]
    #[test]
    fn a_timeout_and_a_libtest_red_in_one_output_are_each_named_once() {
        let out = format!("{}{}{SUMMARY}        TIMEOUT [  60.0s] (9/9) bin/x t::slow\n        FAIL [   0.3s] (3/9) bin/x t::boom\n{OUT}", nextest_fail("t::boom", "    thread 't::boom' panicked at a.rs:1:1:\n    x"), "        TIMEOUT [  60.0s] (9/9) bin/x t::slow\n  stdout ───\n    slow\n");
        let names: Vec<String> = failures(&out).into_iter().map(|f| f.test).collect();
        assert_eq!(
            names,
            ["ci_cut::finds_config", "t::boom", "t::slow"],
            "{names:?}"
        );
    }

    #[test_id(tpulfnf)]
    #[test]
    fn unrecognised_gate_output_says_so_and_keeps_the_last_lines_within_the_digest_limit() {
        let out: String = (0..300)
            .map(|i| format!("noise line {i} {}\n", "x".repeat(60)))
            .collect();
        let d = digest("t1", &["a.rs".into()], &out);
        assert!(
            d.contains("no recognisable failure in 300 lines; the last follow:"),
            "{d}"
        );
        assert!(d.contains("noise line 299 "), "{d}");
        assert!(!d.contains("noise line 0 "), "{d}");
        assert!(d.chars().count() <= DIGEST_MAX, "{}", d.chars().count());
    }

    #[test_id(tn3k8wd)]
    #[test]
    fn a_red_after_compiler_progress_keeps_its_finding_and_names_the_full_output() {
        let noise: String = (0..80)
            .map(|i| format!("bdq-read: considered a/b{i}.rs:{i}: {}\n", "x".repeat(60)))
            .collect();
        let progress: String = (0..80)
            .map(|i| format!("    Checking crate-number-{i} v1.0.0 (/w/crate-number-{i})\n   Compiling c{i} v1\n"))
            .collect();
        let finding =
            "spira-config/src/stack_conflict.rs:78: a program started here is not counted";
        let out = format!("{noise}{progress}    Finished `dev` profile in 44.00s\ngate-compile spawn-tally secs=44 units={}\n{finding}\ngate-step RED rc=1 :: spawn-tally\n", "c,".repeat(900));
        let d = digest_steps("t1", &[], &[], &red_steps(&out), Some("gate-1-0"));
        assert!(d.contains(finding), "{d}");
        assert!(
            d.contains("full output: work logs gate-1-0 trial.out"),
            "{d}"
        );
        for gone in ["Checking", "Compiling", "Finished"] {
            assert!(!d.contains(gone), "{d}");
        }
        assert!(d.trim_end().ends_with(CUT_SUFFIX), "{d}");
        assert!(d.chars().count() <= DIGEST_MAX);
    }

    #[test_id(tq7r2hs)]
    #[test]
    fn a_cut_digest_keeps_an_error_in_the_middle_and_the_end_of_the_output() {
        let filler = |n: usize| -> String {
            (0..n)
                .map(|i| format!("step said {i} {}\n", "x".repeat(60)))
                .collect()
        };
        let out = format!(
            "{}error: it broke here\n{}the last word\n",
            filler(100),
            filler(100)
        );
        let d = digest("t1", &[], &out);
        assert!(d.contains("error: it broke here"), "{d}");
        assert!(d.contains("the last word"), "{d}");
        assert!(!d.contains("step said 0 "), "{d}");
    }

    #[test_id(trk3owz)]
    #[test]
    fn other_units_keep_the_head_of_unrecognised_output() {
        let d = digest_steps(
            "t",
            &[],
            &[],
            &[(
                "spira-lint".to_string(),
                "first\nwarning: w\n  indented\nlast\n".to_string(),
            )],
            None,
        );
        assert!(
            d.contains("  first")
                && d.contains("  last")
                && !d.contains("indented")
                && !d.contains("no recognisable"),
            "{d}"
        );
    }

    #[test_id(t9061bz)]
    #[test]
    fn a_fence_reds_reason_is_its_finding_and_never_a_passing_checks_line() {
        let out = concat!(
        "fence: fixture-config checked 594 keys\n",
        "gate spawn-tally: cargo clippy --lib over 55 crates\n",
        "    Finished `dev` profile [unoptimized] target(s) in 0.33s\n",
        "gate-compile spawn-tally secs=0 units=cargo_named_no_unit\n",
        "pilgrimage/src/tools.rs:20: a program started here is not counted — start it with .counted() (ports::Counted), ports::SysProc or spira_config::bounded, or mark a deliberate exception #[allow(clippy::disallowed_methods)] with its reason\n",
    );
        let told = fence_failure(out);
        assert!(
            told.starts_with("pilgrimage/src/tools.rs:20: a program"),
            "{told}"
        );
        let rustc = "fence: a checked 2 files\nerror[E0425]: no x\n  --> a/b.rs:3:5\n";
        assert_eq!(fence_failure(rustc), "--> a/b.rs:3:5: error[E0425]: no x");
        let untold = out.split("pilgrimage/").next().unwrap();
        let told = fence_failure(&format!(
            "{untold}something broke\nfence: b checked 1 tree\n"
        ));
        assert!(told.starts_with(UNTOLD), "{told}");
        assert!(told.ends_with("something broke"), "{told}");
        assert!(!told.contains(" checked "), "{told}");
    }

    #[test_id(tbof8ul)]
    #[test]
    fn a_signalled_or_leaking_nextest_test_is_a_red_block_of_its_own() {
        let out = "        SIGSEGV [   0.3s] (1/3) bin/x t::sig\n    segfault here\n        LEAK-FAIL [   0.3s] (2/3) bin/x t::leak\n    leaked\n        PASS [   0.1s] (3/3) bin/x t::ok\n";
        let f = failures(out);
        assert_eq!(
            f.iter().map(|f| f.test.as_str()).collect::<Vec<_>>(),
            ["t::sig", "t::leak"]
        );
        assert_eq!(
            (f[0].tail.as_slice(), f[1].tail.as_slice()),
            (
                &["segfault here".to_string()][..],
                &["leaked".to_string()][..]
            )
        );
    }

    #[test_id(t8jcs0z)]
    #[test]
    fn a_red_that_also_leaked_is_a_red_block_of_its_own() {
        let out = "        FAIL + LEAK [   0.3s] ( 1/2) bin/x t::both\n    leaked and failed\n        PASS [   0.1s] ( 2/2) bin/x t::ok\n";
        let f = failures(out);
        assert_eq!(
            f.iter().map(|f| f.test.as_str()).collect::<Vec<_>>(),
            ["t::both"]
        );
        assert_eq!(f[0].tail, ["leaked and failed".to_string()]);
    }

    #[test_id(t2rnhms)]
    #[test]
    fn a_digest_round_trips_through_parse() {
        let d = digest("abc", &["a.rs".into(), "b.rs".into()], OUT);
        let p = parse(&d);
        assert_eq!(
            (p.tip.as_str(), p.files.len(), p.tests.as_slice()),
            ("abc", 2, &["ci_cut::finds_config".to_string()][..]),
            "{d}"
        );
    }

    #[test_id(tp6u4ek)]
    #[test]
    fn the_same_test_on_a_disjoint_diff_names_the_first_bead_and_blames_the_base() {
        let first = digest("t1", &["x.rs".into()], OUT);
        let second = digest("t2", &["y.rs".into()], OUT);
        let shared = shared_reds("sp-b", &second, &[("sp-a".into(), first)]);
        assert_eq!(
            shared,
            vec![("sp-a".to_string(), vec!["ci_cut::finds_config".to_string()])]
        );
        let d = with_shared(&second, &shared);
        assert!(
            d.contains("sp-a") && d.contains("base or in the gate"),
            "{d}"
        );
    }

    #[test_id(tjur4pj)]
    #[test]
    fn overlapping_diffs_the_same_bead_or_the_same_tip_are_not_a_shared_red() {
        let mine = digest("t2", &["x.rs".into()], OUT);
        let overlap = digest("t1", &["x.rs".into(), "z.rs".into()], OUT);
        let same_tip = digest("t2", &["q.rs".into()], OUT);
        let other_test = digest("t1", &["q.rs".into()], "test other ... FAILED\n");
        for (id, theirs) in [
            ("sp-a", overlap),
            ("sp-a", same_tip),
            ("sp-b", digest("t1", &["q.rs".into()], OUT)),
            ("sp-a", other_test),
        ] {
            assert!(shared_reds("sp-b", &mine, &[(id.into(), theirs)]).is_empty());
        }
    }

    fn seen(bead: &str, tip: &str, file: &str) -> (String, String) {
        (bead.into(), digest(tip, &[file.into()], OUT))
    }

    #[test_id(tgpo9rl)]
    #[test]
    fn a_test_shared_by_two_beads_on_disjoint_diffs_is_a_flip() {
        let mine = digest("t3", &["m.rs".into()], OUT);
        let f = flipped(
            "sp-z",
            &mine,
            &[seen("sp-x", "t1", "a.rs"), seen("sp-y", "t2", "b.rs")],
        )
        .unwrap();
        assert_eq!(
            f,
            vec![(
                "ci_cut::finds_config".to_string(),
                vec!["sp-x".to_string(), "sp-y".to_string()]
            )]
        );
    }

    #[test_id(t1sxors)]
    #[test]
    fn one_bead_overlapping_diffs_or_a_partly_shared_digest_is_not_a_flip() {
        let mine = digest("t3", &["m.rs".into()], OUT);
        assert!(flipped("sp-z", &mine, &[seen("sp-x", "t1", "a.rs")]).is_none());
        assert!(flipped(
            "sp-z",
            &mine,
            &[seen("sp-x", "t1", "a.rs"), seen("sp-y", "t2", "m.rs")]
        )
        .is_none());
        assert!(flipped(
            "sp-z",
            &mine,
            &[seen("sp-x", "t1", "a.rs"), seen("sp-x", "t2", "b.rs")]
        )
        .is_none());
        let two = format!("{OUT}test other::t ... FAILED\n");
        let mine2 = digest("t3", &["m.rs".into()], &two);
        assert!(flipped(
            "sp-z",
            &mine2,
            &[seen("sp-x", "t1", "a.rs"), seen("sp-y", "t2", "b.rs")]
        )
        .is_none());
        assert!(flipped("sp-z", &digest("t3", &["m.rs".into()], "lint broke\n"), &[]).is_none());
    }

    #[test_id(tx8jx0g)]
    #[test]
    fn a_truncated_digest_is_not_a_flip() {
        let many: String = (0..9)
            .map(|i| format!("test t::n{i} ... FAILED\n"))
            .collect();
        let mine = digest("t3", &["m.rs".into()], &many);
        let prior: Vec<(String, String)> = ["sp-x", "sp-y"]
            .iter()
            .map(|b| {
                (
                    b.to_string(),
                    digest(&format!("t{b}"), &[format!("{b}.rs")], &many),
                )
            })
            .collect();
        assert!(flipped("sp-z", &mine, &prior).is_none());
    }

    #[test_id(tbxhb2l)]
    #[test]
    fn a_digest_cut_for_size_is_not_a_flip() {
        let lint: String = (0..300)
            .map(|i| {
                format!(
                    "some-rule: src/f{i}.rs:{i}: finding number {i} with padding to take room\n"
                )
            })
            .collect();
        let make = |tip: &str, file: &str| {
            digest_steps(
                tip,
                &[file.to_string()],
                &[],
                &[
                    (
                        "phase:test".to_string(),
                        "test t::a ... FAILED\n".to_string(),
                    ),
                    ("spira-lint".to_string(), lint.clone()),
                ],
                None,
            )
        };
        let mine = make("t3", "m.rs");
        assert!(mine.lines().any(|l| l.ends_with(CUT_SUFFIX)), "{mine}");
        let prior: Vec<(String, String)> = ["sp-x", "sp-y"]
            .iter()
            .map(|b| (b.to_string(), make(&format!("t{b}"), &format!("{b}.rs"))))
            .collect();
        assert!(flipped("sp-z", &mine, &prior).is_none());
    }

    #[test_id(tmgshut)]
    #[test]
    fn a_failed_prior_read_is_an_error_and_record_still_writes_the_fact() {
        let calls: RefCell<Vec<String>> = RefCell::new(Vec::new());
        let lc = |a: &[String]| {
            calls.borrow_mut().push(a[..2].join(" "));
            if a[..2] == ["fact", "list"] {
                Err("down".to_string())
            } else {
                Ok(String::new())
            }
        };
        assert!(prior(&lc, 0).is_err());
        record(
            &lc,
            "sp-b",
            "t2",
            &["y.rs".into()],
            &[],
            &red_steps(OUT),
            "gate",
            None,
        )
        .unwrap();
        assert!(calls.borrow().iter().any(|c| c == "fact add"));
    }

    #[test_id(tpzhtjo)]
    #[test]
    fn record_writes_the_fact_after_reading_prior_reds() {
        let first = digest("t1", &["x.rs".into()], OUT);
        let facts = serde_json::json!([{"issue_id": "sp-a", "event_type": EJECT_FAILURE.as_str(), "new_value": first}]).to_string();
        let calls: RefCell<Vec<Vec<String>>> = RefCell::new(Vec::new());
        let lc = |a: &[String]| {
            calls.borrow_mut().push(a.to_vec());
            Ok(if a[..2] == ["fact", "list"] {
                facts.clone()
            } else {
                String::new()
            })
        };
        record(
            &lc,
            "sp-b",
            "t2",
            &["y.rs".into()],
            &[],
            &red_steps(OUT),
            "gate",
            None,
        )
        .unwrap();
        let calls = calls.borrow();
        let fact = calls.iter().find(|c| c[..2] == ["fact", "add"]).unwrap();
        let cause = &fact[fact.iter().position(|a| a == "--cause").unwrap() + 1];
        assert!(
            cause.contains("FAIL ci_cut::finds_config at spira/sim/tests/ci_cut.rs:70")
                && cause.contains("ALSO sp-a"),
            "{cause}"
        );
    }

    const HINT: &str = "config-key-registered: A SPIRA_ name production code reads as config belongs in spira/conf.d and is read through spira_config::process::cfg (the registry lists each key; a key read in code but absent from conf.d fails here, and so does a lookup of an allow-listed name that no file reads any more, which is the case when a script stops reading a key it once did)";
    const FINDING: &str = "config-key-registered: spira-lint/config-key-registered-allow:892: lists SPIRA_TOML for spira/lib-test-install.sh, which no longer reads it";

    fn lint_gate_out() -> String {
        let mut o =
            String::from("gate-step ok rc=0 :: lifecycle-guard\ngate-step ok rc=0 :: fmt\n");
        o += &format!("{FINDING}\n{HINT}\ngate-step RED rc=1 :: spira-lint\n");
        for i in 0..16 {
            o += &format!("gate-step ok rc=0 :: unit{i}\n");
        }
        o += "build-fence: cargo check ok\ngate: the same command passes against local/main, so this is the branch's own.\n";
        o
    }

    fn phase_red_out() -> String {
        let mut o: String = [
            "spira-lint",
            "lifecycle-guard",
            "fixture-config",
            "round-image-preflight",
            "ci-spill-guard",
            "boundary",
        ]
        .iter()
        .map(|u| format!("gate-step ok rc=0 :: {u}\n"))
        .collect();
        o += "running 66 tests\n---- t::x stdout ----\nthread 't::x' panicked at state-store-sqlite/tests/conformance_sqlite.rs:626:5:\nassertion failed\n\nfailures:\n    t::x\n\ntest result: FAILED. 65 passed; 1 failed\ngate: phase 'test' failed (exit 101): cargo test\n";
        o
    }

    #[test_id(teaidit)]
    #[test]
    fn a_phase_red_after_passing_markers_records_its_failing_lines() {
        let files: Vec<String> = (0..40).map(|i| format!("crate/src/file{i}.rs")).collect();
        let d = digest("abc", &files, &phase_red_out());
        assert!(d.contains("STEP phase:test"), "{d}");
        assert!(
            d.contains("FAIL t::x at state-store-sqlite/tests/conformance_sqlite.rs:626")
                && d.contains("assertion failed"),
            "{d}"
        );
    }

    fn fence_and_phase_red_out() -> String {
        format!(
            "{FINDING}\ngate-step RED rc=1 :: spira-lint\n{}",
            phase_red_out()
        )
    }

    #[test_id(t1tz8cb)]
    #[test]
    fn a_red_fence_and_a_red_test_phase_are_both_steps_of_the_digest() {
        let out = fence_and_phase_red_out();
        let units: Vec<String> = red_steps(&out).into_iter().map(|(u, _)| u).collect();
        assert_eq!(units, ["spira-lint", "phase:test"]);
        let d = digest("abc", &[], &out);
        assert!(
            d.contains("STEP spira-lint")
                && d.contains(FINDING)
                && d.contains("STEP phase:test")
                && d.contains("FAIL t::x at state-store-sqlite/tests/conformance_sqlite.rs:626"),
            "{d}"
        );
    }

    #[test_id(t2auist)]
    #[test]
    fn tests_red_beside_a_fence_are_seen_by_a_later_beads_shared_red_check() {
        let calls: RefCell<Vec<Vec<String>>> = RefCell::new(Vec::new());
        let lc = |a: &[String]| {
            calls.borrow_mut().push(a.to_vec());
            Ok(String::new())
        };
        record(
            &lc,
            "sp-a",
            "t1",
            &["x.rs".into()],
            &[],
            &red_steps(&fence_and_phase_red_out()),
            "gate",
            None,
        )
        .unwrap();
        let calls = calls.borrow();
        let fact = calls.iter().find(|c| c[..2] == ["fact", "add"]).unwrap();
        let cause = fact[fact.iter().position(|a| a == "--cause").unwrap() + 1].clone();
        let mine = digest("t2", &["y.rs".into()], &phase_red_out());
        assert_eq!(
            shared_reds("sp-b", &mine, &[("sp-a".into(), cause)]),
            vec![("sp-a".to_string(), vec!["t::x".to_string()])]
        );
    }

    #[test_id(tthurql)]
    #[test]
    fn an_oversized_file_list_is_shortened_and_the_failure_kept() {
        let files: Vec<String> = (0..40)
            .map(|i| format!("{i:03}{}", "p".repeat(147)))
            .collect();
        let steps = vec![(
            "test".to_string(),
            "---- t::x stdout ----\nthread 't::x' panicked at a/b.rs:1:2:\nboom\n\nfailures:\n"
                .to_string(),
        )];
        let why = vec!["why kept".to_string()];
        let d = digest_steps("abc", &files, &why, &steps, None);
        assert!(
            d.lines().position(|l| l == "why why kept")
                > d.lines().position(|l| l.starts_with("files-cut ")),
            "{d}"
        );
        assert!(
            d.contains("FAIL t::x at a/b.rs:1") && d.contains("boom"),
            "{d}"
        );
        assert!(
            d.lines()
                .any(|l| l.starts_with("files-cut ") && l.ends_with(" more")),
            "{d}"
        );
        assert!(d.chars().count() <= DIGEST_MAX, "{}", d.chars().count());
        assert!(!d.contains(CUT_SUFFIX), "{d}");
    }

    #[test_id(tcke1eh)]
    #[test]
    fn a_cut_file_list_is_never_a_shared_red() {
        let cut = format!("tip t1\nfiles x.rs\n{FILES_CUT_PREFIX}3 more\nFAIL t::x\n");
        let whole = "tip t2\nfiles y.rs\nFAIL t::x\n".to_string();
        assert!(parse(&cut).files_cut);
        assert!(shared_reds("sp-b", &whole, &[("sp-a".into(), cut.clone())]).is_empty());
        assert!(shared_reds("sp-b", &cut, &[("sp-a".into(), whole.clone())]).is_empty());
        assert_eq!(
            shared_reds(
                "sp-b",
                &whole,
                &[("sp-a".into(), "tip t1\nfiles x.rs\nFAIL t::x\n".into())]
            )
            .len(),
            1
        );
    }

    #[test_id(tvnucfa)]
    #[test]
    fn a_lint_red_records_its_finding_and_no_passing_step() {
        assert!(HINT.len() > 200);
        let d = digest("d6940c05d", &[], &lint_gate_out());
        assert!(
            d.contains("config-key-registered: spira-lint/config-key-registered-allow:892:")
                && d.contains("STEP spira-lint"),
            "{d}"
        );
        assert!(
            !d.contains("gate-step ok") && !d.contains("cargo check ok"),
            "{d}"
        );
        assert!(
            d.contains(HINT),
            "hint kept whole under the line bound: {d}"
        );
    }

    #[test_id(tqojax0)]
    #[test]
    fn a_round_red_and_a_gate_red_on_the_same_lint_output_record_the_same_lines() {
        let round = format!("member=the base itself (no member's diff touches spira-lint/config-key-registered-allow or its rule config-key-registered) {FINDING}\n{HINT}\n");
        let f = vec!["a.rs".to_string()];
        let r = digest_steps("t", &f, &[], &[("spira-lint".to_string(), round)], None);
        let g = digest("t", &f, &lint_gate_out());
        let body = |d: &str| d.lines().skip(2).map(String::from).collect::<Vec<_>>();
        assert_eq!(body(&r), body(&g), "{r}\n---\n{g}");
    }

    #[test_id(tu19q7q)]
    #[test]
    fn a_commit_culprit_prefix_is_stripped_to_the_finding() {
        let round = format!("member=commit abc123def456 fix: tidy the thing {FINDING}\n");
        let d = digest_steps("t", &[], &[], &[("spira-lint".to_string(), round)], None);
        assert!(d.contains(&format!("  {FINDING}")), "{d}");
    }

    #[test_id(tca7x9x)]
    #[test]
    fn findings_over_the_size_limit_keep_the_first_and_count_the_rest() {
        let text: String = (0..300)
            .map(|i| {
                format!(
                    "some-rule: src/f{i}.rs:{i}: finding number {i} with padding to take room\n"
                )
            })
            .collect();
        let d = digest(
            "t",
            &[],
            &format!("{text}gate-step RED rc=1 :: spira-lint\n"),
        );
        assert!(d.contains("src/f0.rs:0:"), "{d}");
        assert!(d.chars().count() <= DIGEST_MAX);
        let last = d.lines().last().unwrap();
        let kept = d.lines().filter(|l| l.contains("some-rule:")).count();
        assert_eq!(last, format!("... {} more lines cut", 300 - kept), "{last}");
    }

    #[test_id(t8yuoyp)]
    #[test]
    fn a_build_red_records_the_compiler_errors_with_their_locations() {
        let mut o = String::new();
        o += "error[E0425]: cannot find value `x` in this scope\n --> gate/src/x.rs:3:5\n  |\n3 |     x\n";
        for i in 0..30 {
            o += &format!("warning: unused variable `v{i}`\n --> gate/src/y.rs:{i}:1\n");
        }
        o += "error: could not compile `gate` (lib) due to 1 previous error\ngate-step RED rc=101 :: build\n";
        let d = digest("t", &[], &o);
        assert!(
            d.contains("error[E0425]: cannot find value") && d.contains("--> gate/src/x.rs:3:5"),
            "{d}"
        );
        assert!(
            !d.contains("warning:") && !d.contains("could not compile"),
            "{d}"
        );
    }

    #[test_id(tdxja4d)]
    #[test]
    fn a_lint_text_with_an_error_line_keeps_every_finding() {
        let d = digest(
            "t",
            &[],
            &format!(
                "error: something the rule quotes\n{FINDING}\ngate-step RED rc=1 :: spira-lint\n"
            ),
        );
        assert!(
            d.contains("error: something the rule quotes") && d.contains(FINDING),
            "{d}"
        );
    }

    const TWO_RED: &str = "x\ngate-step RED rc=1 :: a\ny\ngate-step RED rc=1 :: b\n";

    #[test_id(tbw9bup)]
    #[test]
    fn charged_steps_drops_the_inherited_unit_and_names_it_in_one_line() {
        let (why, steps) = charged_steps(TWO_RED, &["a".to_string()]);
        assert_eq!(steps, vec![("b".to_string(), "y".to_string())]);
        assert_eq!(
            why,
            vec!["inherited from the base, not charged to this branch: a".to_string()]
        );
    }

    #[test_id(tdv928w)]
    #[test]
    fn charged_steps_with_nothing_inherited_or_nothing_left_keeps_every_step() {
        let all = red_steps(TWO_RED);
        assert_eq!(charged_steps(TWO_RED, &[]), (Vec::new(), all.clone()));
        let every = ["a".to_string(), "b".to_string()];
        assert_eq!(charged_steps(TWO_RED, &every), (Vec::new(), all.clone()));
        let unmarked = ["zzz".to_string()];
        assert_eq!(charged_steps(TWO_RED, &unmarked), (Vec::new(), all));
    }

    #[test_id(tpel3j6)]
    #[test]
    fn an_indented_marker_still_splits_the_steps_and_attribution_lines_are_recorded_as_why() {
        let steps = red_steps("one\n  gate-step ok rc=0 :: a\ntwo\ngate-step RED rc=1 :: b\n");
        assert_eq!(steps, vec![("b".to_string(), "two".to_string())]);
        let calls: RefCell<Vec<Vec<String>>> = RefCell::new(Vec::new());
        let lc = |a: &[String]| {
            calls.borrow_mut().push(a.to_vec());
            Ok(String::new())
        };
        record(
            &lc,
            "sp-b",
            "t",
            &[],
            &["spira-lint: red".into()],
            &steps,
            "batcher",
            None,
        )
        .unwrap();
        let calls = calls.borrow();
        let fact = calls.iter().find(|c| c[..2] == ["fact", "add"]).unwrap();
        let cause = &fact[fact.iter().position(|a| a == "--cause").unwrap() + 1];
        assert!(
            cause.contains("why spira-lint: red\nSTEP b\n  two"),
            "{cause}"
        );
    }

    #[test_id(te7zkj3)]
    #[test]
    fn one_kept_entry_is_referenced_by_a_fact_on_every_bead_it_judged() {
        let run = testkit::TempDir::new("kar");
        let calls: RefCell<Vec<Vec<String>>> = RefCell::new(Vec::new());
        let lc = |a: &[String]| {
            calls.borrow_mut().push(a.to_vec());
            Ok(String::new())
        };
        let id = keep_and_reference(
            &lc,
            run.path(),
            &["sp-a", "sp-b"],
            "round",
            &[("pass/x.out".replace('/', "_"), b"o".to_vec())],
            7,
        )
        .unwrap();
        let calls = calls.borrow();
        assert_eq!(calls.len(), 2);
        for (c, b) in calls.iter().zip(["sp-a", "sp-b"]) {
            assert_eq!(
                c[..7],
                [
                    "fact",
                    "add",
                    b,
                    "--kind",
                    SEND_BACK_LOGS.as_str(),
                    "--actor",
                    "round"
                ]
                .map(String::from)
            );
            assert_eq!(c[8], id);
        }
        assert!(crate::sendback::read(run.path(), &id, "pass_x.out").is_ok());
    }
}
