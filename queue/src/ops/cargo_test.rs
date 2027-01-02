//! Plain `cargo test` output parsing and defining-file resolution for forge batch verdicts.

use std::path::Path;

use spira_config::ejection::libtest_blocks;
use spira_config::unit_tier::valid_test_id;

use crate::ports::Git;

const MAX_OWN_LINES: usize = 20;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum CargoTargetKind {
    Lib,
    Test(String),
    Bin(String),
    Bins,
    Example(String),
    Doc,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct CargoTarget {
    pub package: Option<String>,
    pub kind: Option<CargoTargetKind>,
    pub running_src: Option<String>,
    pub exe_stem: Option<String>,
}

impl CargoTarget {
    pub(super) fn binary_name(&self) -> Option<String> {
        match (&self.package, &self.kind) {
            (Some(p), Some(CargoTargetKind::Lib)) => Some(p.clone()),
            (Some(p), Some(CargoTargetKind::Test(t))) => Some(format!("{p}::{t}")),
            (Some(p), Some(CargoTargetKind::Bin(b))) => Some(format!("{p}::bin/{b}")),
            (Some(p), Some(CargoTargetKind::Bins)) => Some(format!("{p}::bins")),
            (Some(p), Some(CargoTargetKind::Example(e))) => Some(format!("{p}::example/{e}")),
            (Some(p), Some(CargoTargetKind::Doc)) => Some(format!("{p}::doc")),
            (None, Some(CargoTargetKind::Lib)) => {
                Some(self.exe_stem.clone().unwrap_or_else(|| "lib".into()))
            }
            (None, Some(CargoTargetKind::Test(t))) => Some(t.clone()),
            (None, Some(CargoTargetKind::Bin(b))) => Some(format!("bin/{b}")),
            (None, Some(CargoTargetKind::Bins)) => Some("bins".into()),
            (None, Some(CargoTargetKind::Example(e))) => Some(format!("example/{e}")),
            (None, Some(CargoTargetKind::Doc)) => Some("doc".into()),
            (Some(p), None) => Some(p.clone()),
            (None, None) => self.exe_stem.clone(),
        }
    }

    fn merge_from(&mut self, other: &CargoTarget) {
        if self.package.is_none() {
            self.package = other.package.clone();
        }
        if self.kind.is_none() {
            self.kind = other.kind.clone();
        }
        if self.running_src.is_none() {
            self.running_src = other.running_src.clone();
        }
        if self.exe_stem.is_none() {
            self.exe_stem = other.exe_stem.clone();
        }
    }

    fn same_target(&self, other: &CargoTarget) -> bool {
        if let (Some(a), Some(b)) = (&self.running_src, &other.running_src) {
            if a == b {
                return true;
            }
        }
        if let (Some(a), Some(b)) = (self.binary_name(), other.binary_name()) {
            if a == b {
                return true;
            }
        }
        let kind_matches = match (&self.kind, &other.kind) {
            (Some(a), Some(b)) => a == b,
            _ => false,
        };
        let pkg_compatible = match (&self.package, &other.package) {
            (Some(a), Some(b)) => a == b,
            _ => true,
        };
        if kind_matches && pkg_compatible {
            return true;
        }
        // `Running unittests src/lib.rs (.../play-hash)` has exe_stem `play` and kind `Lib`;
        // `-p play --lib` has package `play` and kind `Lib`.
        if matches!(self.kind, Some(CargoTargetKind::Lib))
            && matches!(other.kind, Some(CargoTargetKind::Lib))
        {
            let norm = |s: &str| s.replace('-', "_");
            if let (Some(s), Some(p)) = (&self.exe_stem, &other.package) {
                if norm(s) == norm(p) {
                    return true;
                }
            }
            if let (Some(p), Some(s)) = (&self.package, &other.exe_stem) {
                if norm(p) == norm(s) {
                    return true;
                }
            }
        }
        false
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CargoFailure {
    pub test: String,
    pub target: Option<CargoTarget>,
    pub line: String,
    pub own_lines: Vec<String>,
}

impl CargoFailure {
    pub(super) fn display_name(&self) -> String {
        match self.target.as_ref().and_then(CargoTarget::binary_name) {
            Some(bin) => format!("{bin} {}", self.test),
            None => self.test.clone(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct CargoJob {
    pub failures: Vec<CargoFailure>,
    pub failed_targets: Vec<CargoTarget>,
    pub counted: usize,
    pub unnamed_target_failure: bool,
}

impl CargoJob {
    pub(super) fn has_any(&self) -> bool {
        !self.failures.is_empty() || !self.failed_targets.is_empty() || self.counted > 0
    }
}

/// Column-0 `test <name> ... FAILED` (with optional ` - should panic`), returning `<name>`.
pub(super) fn cargo_test_failed_line(raw: &str) -> Option<&str> {
    let rest = raw
        .trim_end()
        .strip_prefix("test ")?
        .strip_suffix(" ... FAILED")?;
    let name = rest.strip_suffix(" - should panic").unwrap_or(rest);
    is_rust_test_path(name).then_some(name)
}

fn is_rust_test_path(s: &str) -> bool {
    !s.is_empty()
        && !s.contains(char::is_whitespace)
        && s.split("::")
            .all(|seg| !seg.is_empty() && seg.bytes().all(|b| is_ident_char(b) || b == b'#'))
}

fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn exe_stem(exe: &str) -> Option<String> {
    let name = exe.rsplit(['/', '\\']).next()?.trim();
    let name = name.strip_suffix(".exe").unwrap_or(name);
    let stem = match name.rsplit_once('-') {
        Some((prefix, hash))
            if !prefix.is_empty()
                && hash.len() >= 8
                && hash.bytes().all(|b| b.is_ascii_hexdigit()) =>
        {
            prefix
        }
        _ => name,
    };
    (!stem.is_empty()).then(|| stem.to_string())
}

fn kind_from_running(unittests: bool, src: &str) -> Option<CargoTargetKind> {
    let src = src.trim_start_matches("./");
    if unittests {
        let ends_with_rel = |rel: &str| {
            src.strip_suffix(rel)
                .is_some_and(|p| p.is_empty() || p.ends_with('/'))
        };
        if ends_with_rel("src/lib.rs") {
            return Some(CargoTargetKind::Lib);
        }
        if ends_with_rel("src/main.rs") {
            return Some(CargoTargetKind::Bins);
        }
        if let Some(after) = src.split_once("src/bin/").map(|(_, r)| r) {
            let name = after
                .strip_suffix("/main.rs")
                .or_else(|| after.strip_suffix(".rs"))?;
            if !name.is_empty() && !name.contains('/') {
                return Some(CargoTargetKind::Bin(name.to_string()));
            }
        }
        return Some(CargoTargetKind::Lib);
    }
    if let Some(after) = src.split_once("tests/").map(|(_, r)| r) {
        let name = after
            .strip_suffix("/main.rs")
            .or_else(|| after.strip_suffix(".rs"))?;
        if !name.is_empty() && !name.contains('/') {
            return Some(CargoTargetKind::Test(name.to_string()));
        }
    }
    if let Some(after) = src.split_once("examples/").map(|(_, r)| r) {
        let name = after
            .strip_suffix("/main.rs")
            .or_else(|| after.strip_suffix(".rs"))?;
        if !name.is_empty() && !name.contains('/') {
            return Some(CargoTargetKind::Example(name.to_string()));
        }
    }
    None
}

fn parse_running_line(raw: &str) -> Option<CargoTarget> {
    let t = raw.trim();
    if let Some(crate_name) = t.strip_prefix("Doc-tests ") {
        let crate_name = crate_name.trim();
        if !crate_name.is_empty() && !crate_name.contains(char::is_whitespace) {
            return Some(CargoTarget {
                package: Some(crate_name.to_string()),
                kind: Some(CargoTargetKind::Doc),
                running_src: None,
                exe_stem: None,
            });
        }
    }
    let (unittests, rest) = if let Some(r) = t.strip_prefix("Running unittests ") {
        (true, r)
    } else {
        (false, t.strip_prefix("Running ")?)
    };
    let (src, exe) = rest.strip_suffix(')')?.rsplit_once(" (")?;
    let src = src.trim().trim_start_matches("./");
    if !src.ends_with(".rs") || src.contains(char::is_whitespace) {
        return None;
    }
    Some(CargoTarget {
        package: None,
        kind: kind_from_running(unittests, src),
        running_src: Some(src.to_string()),
        exe_stem: exe_stem(exe),
    })
}

fn parse_rerun_spec(spec: &str) -> Option<CargoTarget> {
    let mut words = spec.split_whitespace();
    let mut package = None;
    let mut kind = None;
    while let Some(w) = words.next() {
        match w {
            "-p" | "--package" => {
                package = Some(words.next()?.to_string());
            }
            "--lib" => kind = Some(CargoTargetKind::Lib),
            "--test" => kind = Some(CargoTargetKind::Test(words.next()?.to_string())),
            "--bin" => kind = Some(CargoTargetKind::Bin(words.next()?.to_string())),
            "--bins" => kind = Some(CargoTargetKind::Bins),
            "--example" => kind = Some(CargoTargetKind::Example(words.next()?.to_string())),
            "--doc" => kind = Some(CargoTargetKind::Doc),
            _ => {}
        }
    }
    if package.is_none() && kind.is_none() {
        return None;
    }
    Some(CargoTarget {
        package,
        kind,
        running_src: None,
        exe_stem: None,
    })
}

fn parse_rerun_line(raw: &str) -> Option<CargoTarget> {
    let spec = raw
        .trim()
        .strip_prefix("error: test failed, to rerun pass `")?
        .strip_suffix('`')?;
    parse_rerun_spec(spec)
}

fn parse_process_exit_exe(raw: &str) -> Option<&str> {
    let t = raw.trim();
    let rest = t
        .strip_prefix("process didn't exit successfully: `")
        .or_else(|| t.strip_prefix("error: process didn't exit successfully: `"))?;
    let cmd = rest.split_once('`')?.0;
    cmd.split_whitespace().next()
}

fn cargo_result_failed_count(raw: &str) -> Option<usize> {
    let rest = raw.trim_end().strip_prefix("test result: FAILED")?;
    let words: Vec<&str> = rest.split_whitespace().collect();
    words
        .windows(2)
        .find(|w| w[1].starts_with("failed"))
        .and_then(|w| w[0].parse::<usize>().ok())
}

fn block_own_lines(name: &str, body: &[&str]) -> Vec<String> {
    let mut lines = vec![format!("---- {name} stdout ----")];
    for l in body {
        let t = l.trim();
        if t.is_empty() || t.starts_with("note: run with `RUST_BACKTRACE") {
            continue;
        }
        lines.push(t.to_string());
        if lines.len() >= MAX_OWN_LINES {
            break;
        }
    }
    lines
}

#[derive(Default)]
struct StreamParsed {
    failures: Vec<CargoFailure>,
    failed_runs: Vec<(Option<CargoTarget>, Vec<usize>)>,
    rerun_targets: Vec<CargoTarget>,
    dying_targets: Vec<CargoTarget>,
    counted: usize,
}

fn parse_stream(raw_lines: &[&str]) -> StreamParsed {
    if raw_lines.is_empty() {
        return StreamParsed::default();
    }
    let joined = raw_lines.join("\n");
    let (blocks, outside) = libtest_blocks(&joined);
    let mut out = StreamParsed::default();
    let mut current_running: Option<CargoTarget> = None;
    let mut current_tests: Vec<usize> = Vec::new();
    let mut saw_cargo_run = false;
    let mut saw_test_failed_error = false;

    let add_test = |failures: &mut Vec<CargoFailure>,
                    current_tests: &mut Vec<usize>,
                    current_running: &Option<CargoTarget>,
                    name: &str,
                    line: Option<String>|
     -> usize {
        if let Some(idx) = failures.iter().position(|f| f.test == name) {
            if let Some(l) = line {
                if !failures[idx].line.starts_with("test ") {
                    failures[idx].line = l;
                }
            }
            if !current_tests.contains(&idx) {
                current_tests.push(idx);
            }
            return idx;
        }
        let idx = failures.len();
        let line_s = line.unwrap_or_else(|| format!("test {name} ... FAILED"));
        failures.push(CargoFailure {
            test: name.to_string(),
            target: current_running.clone(),
            line: line_s.clone(),
            own_lines: vec![line_s],
        });
        current_tests.push(idx);
        idx
    };

    let mut i = 0;
    while i < outside.len() {
        let l = outside[i];
        let trimmed = l.trim();
        if let Some(running) = parse_running_line(l) {
            if !current_tests.is_empty() {
                out.failed_runs
                    .push((current_running.take(), std::mem::take(&mut current_tests)));
            }
            current_running = Some(running);
            saw_cargo_run = true;
            i += 1;
            continue;
        }
        if let Some(name) = cargo_test_failed_line(l) {
            add_test(
                &mut out.failures,
                &mut current_tests,
                &current_running,
                name,
                Some(trimmed.to_string()),
            );
            saw_cargo_run = true;
            i += 1;
            continue;
        }
        if l.trim_end() == "failures:" {
            let mut j = i + 1;
            let mut listed = Vec::new();
            while j < outside.len() {
                if let Some(item) = outside[j].strip_prefix("    ") {
                    let item = item.trim_end();
                    if is_rust_test_path(item) {
                        listed.push(item);
                        j += 1;
                        continue;
                    }
                }
                break;
            }
            let followed_by_failed = outside
                .get(j)
                .is_some_and(|next| next.starts_with("test result: FAILED"));
            if !listed.is_empty() && (followed_by_failed || saw_cargo_run) {
                for name in listed {
                    add_test(
                        &mut out.failures,
                        &mut current_tests,
                        &current_running,
                        name,
                        None,
                    );
                }
                saw_cargo_run = true;
                i = j;
                continue;
            }
        }
        if l.starts_with("test result:") {
            saw_cargo_run = true;
            if l.starts_with("test result: ok.") {
                if current_tests.is_empty() {
                    current_running = None;
                }
            } else if l.starts_with("test result: FAILED") {
                if let Some(n) = cargo_result_failed_count(l) {
                    out.counted += n;
                }
                out.failed_runs
                    .push((current_running.take(), std::mem::take(&mut current_tests)));
            }
            i += 1;
            continue;
        }
        if let Some(rt) = parse_rerun_line(l) {
            out.rerun_targets.push(rt);
            saw_cargo_run = true;
            saw_test_failed_error = true;
            i += 1;
            continue;
        }
        if trimmed.starts_with("error: ") && trimmed.ends_with(" targets failed:") {
            let mut j = i + 1;
            let mut found = false;
            while j < outside.len() {
                let t = outside[j].trim();
                if let Some(spec) = t.strip_prefix('`').and_then(|r| r.strip_suffix('`')) {
                    if let Some(rt) = parse_rerun_spec(spec) {
                        out.rerun_targets.push(rt);
                        found = true;
                        j += 1;
                        continue;
                    }
                }
                break;
            }
            if found {
                saw_cargo_run = true;
                saw_test_failed_error = true;
                i = j;
                continue;
            }
        }
        if let Some(exe) = parse_process_exit_exe(l) {
            let is_deps_test = exe.contains("/deps/") && !exe.contains("build-script-");
            let matches_running = current_running
                .as_ref()
                .and_then(|r| r.exe_stem.as_deref())
                .is_some_and(|s| exe_stem(exe).as_deref() == Some(s));
            if saw_test_failed_error || matches_running || (is_deps_test && saw_cargo_run) {
                let mut target = if matches_running {
                    current_running.clone().unwrap_or_default()
                } else {
                    CargoTarget::default()
                };
                if target.exe_stem.is_none() {
                    target.exe_stem = exe_stem(exe);
                }
                if target.binary_name().is_some() {
                    out.dying_targets.push(target);
                }
                saw_cargo_run = true;
            }
            i += 1;
            continue;
        }
        if l.starts_with("running ") && (trimmed.ends_with(" test") || trimmed.ends_with(" tests"))
        {
            saw_cargo_run = true;
        }
        i += 1;
    }

    for (name, body) in blocks {
        if !is_rust_test_path(name) {
            continue;
        }
        let idx = add_test(
            &mut out.failures,
            &mut current_tests,
            &current_running,
            name,
            None,
        );
        let extra = block_own_lines(name, &body);
        let existing = &mut out.failures[idx].own_lines;
        for l in extra {
            if !existing.contains(&l) {
                existing.push(l);
            }
        }
    }

    if !current_tests.is_empty() {
        out.failed_runs
            .push((current_running.take(), current_tests));
    }

    // Reconcile rerun targets onto failed runs in this stream.
    if out.rerun_targets.len() == 1 && out.failed_runs.len() == 1 {
        let rt = &out.rerun_targets[0];
        let (run_target, tests) = &mut out.failed_runs[0];
        let mut merged = rt.clone();
        if let Some(existing) = run_target {
            merged.merge_from(existing);
        }
        *run_target = Some(merged.clone());
        for &idx in tests.iter() {
            out.failures[idx].target = Some(merged.clone());
        }
    } else if !out.rerun_targets.is_empty() {
        let mut used = vec![false; out.failed_runs.len()];
        for (ti, rt) in out.rerun_targets.iter().enumerate() {
            let matched = out
                .failed_runs
                .iter()
                .enumerate()
                .find(|(ri, (t, _))| !used[*ri] && t.as_ref().is_some_and(|t| t.same_target(rt)))
                .map(|(ri, _)| ri)
                .or_else(|| {
                    (out.rerun_targets.len() == out.failed_runs.len() && !used[ti]).then_some(ti)
                });
            if let Some(ri) = matched {
                used[ri] = true;
                let (run_target, tests) = &mut out.failed_runs[ri];
                let mut merged = rt.clone();
                if let Some(existing) = run_target {
                    merged.merge_from(existing);
                }
                *run_target = Some(merged.clone());
                for &idx in tests.iter() {
                    out.failures[idx].target = Some(merged.clone());
                }
            }
        }
    }

    out
}

fn push_target(targets: &mut Vec<CargoTarget>, incoming: CargoTarget) {
    if let Some(existing) = targets.iter_mut().find(|t| t.same_target(&incoming)) {
        // Prefer package/kind from incoming (e.g. rerun spec) while keeping running_src/exe_stem.
        if existing.package.is_none() {
            existing.package = incoming.package;
        }
        if existing.kind.is_none() {
            existing.kind = incoming.kind;
        }
        if existing.running_src.is_none() {
            existing.running_src = incoming.running_src;
        }
        if existing.exe_stem.is_none() {
            existing.exe_stem = incoming.exe_stem;
        }
    } else if incoming.binary_name().is_some() {
        targets.push(incoming);
    }
}

/// Parses one failed job's `step-log:` and `fail-evidence:` lines together, deduplicating overlap.
pub(super) fn parse_cargo_job(step_log: &[&str], fail_evidence: &[&str]) -> CargoJob {
    let a = parse_stream(step_log);
    let b = parse_stream(fail_evidence);

    let mut job = CargoJob {
        counted: a.counted.max(b.counted),
        ..CargoJob::default()
    };

    // Prefer rerun targets first so package+kind win over Running-only stem.
    for rt in a.rerun_targets.into_iter().chain(b.rerun_targets) {
        push_target(&mut job.failed_targets, rt);
    }
    for (t, _) in a.failed_runs.iter().chain(&b.failed_runs) {
        if let Some(t) = t {
            push_target(&mut job.failed_targets, t.clone());
        }
    }
    for dt in a.dying_targets.into_iter().chain(b.dying_targets) {
        if let Some(existing) = job.failed_targets.iter_mut().find(|t| t.same_target(&dt)) {
            existing.merge_from(&dt);
        } else if job.failed_targets.is_empty() {
            push_target(&mut job.failed_targets, dt);
        }
    }

    // Merge failures from both streams.
    for f in a.failures.into_iter().chain(b.failures) {
        if let Some(existing) = job.failures.iter_mut().find(|e| e.test == f.test) {
            if !existing.line.starts_with("test ") && f.line.starts_with("test ") {
                existing.line = f.line;
            }
            match (&mut existing.target, f.target) {
                (Some(et), Some(ft)) => {
                    let mut merged = ft.clone();
                    merged.merge_from(et);
                    if et.package.is_some() {
                        merged.package = et.package.clone();
                    }
                    *et = merged;
                }
                (None, Some(ft)) => existing.target = Some(ft),
                _ => {}
            }
            for l in f.own_lines {
                if !existing.own_lines.contains(&l) {
                    existing.own_lines.push(l);
                }
            }
        } else {
            job.failures.push(f);
        }
    }

    // Reconcile failure targets with the merged failed_targets list.
    for f in &mut job.failures {
        if let Some(ft) = &mut f.target {
            if let Some(full) = job.failed_targets.iter().find(|t| t.same_target(ft)) {
                let mut merged = full.clone();
                merged.merge_from(ft);
                *ft = merged;
            }
        } else if job.failed_targets.len() == 1 {
            f.target = Some(job.failed_targets[0].clone());
        }
    }

    // Every failed target must have at least one named failure; otherwise a binary died or had
    // its failure list cut off.
    let targets_without_tests = job.failed_targets.iter().any(|t| {
        !job.failures
            .iter()
            .any(|f| f.target.as_ref().is_some_and(|ft| ft.same_target(t)))
    });
    let empty_run = a
        .failed_runs
        .iter()
        .chain(&b.failed_runs)
        .any(|(t, tests)| {
            tests.is_empty()
                && !job.failures.iter().any(|f| match (t, &f.target) {
                    (Some(rt), Some(ft)) => rt.same_target(ft),
                    (None, _) => true,
                    _ => false,
                })
        });
    job.unnamed_target_failure = targets_without_tests
        || empty_run
        || (!job.failed_targets.is_empty() && job.failures.is_empty());

    job
}

/// Lines of `raw_lines` that sit outside cargo `---- <name> stdout ----` blocks, so a panicking
/// test's own output never feeds summary counters or foreign-runner matchers.
pub(super) fn outside_libtest_blocks(raw_lines: &[&str]) -> Vec<String> {
    if raw_lines.is_empty() {
        return Vec::new();
    }
    let joined = raw_lines.join("\n");
    let (_, outside) = libtest_blocks(&joined);
    outside.into_iter().map(str::to_string).collect()
}

// ------------------------------------------------------------------ defining-file resolution

fn strip_line_comment(l: &str) -> &str {
    l.split_once("//").map_or(l, |(code, _)| code)
}

fn declares_fn(line: &str, func: &str) -> Option<usize> {
    let code = strip_line_comment(line);
    let bytes = code.as_bytes();
    let mut i = 0;
    while let Some(off) = code[i..].find("fn") {
        let at = i + off;
        let before = &code[..at];
        let before_ok = at == 0 || !is_ident_char(bytes[at - 1]);
        let prefix_clean = !before.contains('"') && !before.contains('\'');
        let after_fn = &code[at + 2..];
        if before_ok && prefix_clean && after_fn.starts_with(char::is_whitespace) {
            let rest = after_fn.trim_start();
            if let Some(after_name) = rest.strip_prefix(func) {
                let end_ok = after_name
                    .as_bytes()
                    .first()
                    .is_none_or(|b| !is_ident_char(*b));
                if end_ok && after_name.trim_start().starts_with('(') {
                    return Some(at);
                }
            }
        }
        i = at + 2;
    }
    None
}

fn has_test_attr(lines: &[&str], fn_line: usize, fn_at: usize) -> bool {
    let same_line_prefix = &strip_line_comment(lines[fn_line])[..fn_at];
    if same_line_prefix.contains("#[") && same_line_prefix.contains("test") {
        return true;
    }
    let mut depth: i32 = 0;
    let mut i = fn_line;
    while i > 0 {
        i -= 1;
        let t = lines[i].trim();
        if t.is_empty() || t.starts_with("//") {
            continue;
        }
        if t.starts_with("#[") {
            if t.contains("test") {
                return true;
            }
            depth = 0;
            continue;
        }
        if depth > 0 || t.ends_with(")]") || t.ends_with(']') {
            let opens = t.chars().filter(|&c| c == '[').count() as i32;
            let closes = t.chars().filter(|&c| c == ']').count() as i32;
            depth += closes - opens;
            if t.contains("test") && depth >= 0 {
                return true;
            }
            if depth <= 0 && !t.starts_with("#[") {
                break;
            }
            continue;
        }
        break;
    }
    false
}

fn defines_test_fn(content: &str, func: &str) -> bool {
    let lines: Vec<&str> = content.lines().collect();
    for (idx, l) in lines.iter().enumerate() {
        if let Some(at) = declares_fn(l, func) {
            if has_test_attr(&lines, idx, at) {
                return true;
            }
        }
    }
    false
}

fn has_inline_mod(content: &str, module: &str) -> bool {
    let cleaned: String = content
        .lines()
        .map(|l| format!("{}\n", strip_line_comment(l)))
        .collect();
    let bytes = cleaned.as_bytes();
    let mut i = 0;
    while let Some(off) = cleaned[i..].find("mod") {
        let at = i + off;
        let before_ok = at == 0 || !is_ident_char(bytes[at - 1]);
        let after_mod = &cleaned[at + 3..];
        if before_ok && after_mod.starts_with(char::is_whitespace) {
            let rest = after_mod.trim_start();
            if let Some(after_name) = rest.strip_prefix(module) {
                let end_ok = after_name
                    .as_bytes()
                    .first()
                    .is_none_or(|b| !is_ident_char(*b));
                if end_ok && after_name.trim_start().starts_with('{') {
                    return true;
                }
            }
        }
        i = at + 3;
    }
    false
}

fn package_name_from_cargo_toml(content: &str) -> Option<String> {
    let mut in_package = false;
    for raw in content.lines() {
        let l = raw.split('#').next().unwrap_or("").trim();
        if l.starts_with('[') {
            in_package = l == "[package]";
            continue;
        }
        if in_package {
            if let Some((k, v)) = l.split_once('=') {
                if k.trim() == "name" {
                    let v = v.trim();
                    if let Some(s) = v.strip_prefix('"').and_then(|r| r.strip_suffix('"')) {
                        return Some(s.to_string());
                    }
                    if let Some(s) = v.strip_prefix('\'').and_then(|r| r.strip_suffix('\'')) {
                        return Some(s.to_string());
                    }
                }
            }
        }
    }
    None
}

/// Walks parent directories of `file` to find its enclosing package (`Cargo.toml` with `[package]`).
/// Returns `(package_dir, package_name)` where `package_dir` is `""` for the repo root.
fn enclosing_package(
    git: &dyn Git,
    repo: &Path,
    rev: &str,
    file: &str,
) -> Option<(String, String)> {
    let mut dir = file.rsplit_once('/').map_or("", |(d, _)| d);
    loop {
        let manifest = if dir.is_empty() {
            "Cargo.toml".to_string()
        } else {
            format!("{dir}/Cargo.toml")
        };
        if let Some(toml) = git.file_at(repo, rev, &manifest) {
            if let Some(name) = package_name_from_cargo_toml(&toml) {
                return Some((dir.to_string(), name));
            }
        }
        if dir.is_empty() {
            return None;
        }
        dir = dir.rsplit_once('/').map_or("", |(d, _)| d);
    }
}

fn rel_to_package<'a>(file: &'a str, pkg_dir: Option<&str>) -> &'a str {
    if let Some(dir) = pkg_dir {
        if dir.is_empty() {
            return file;
        }
        if let Some(rest) = file.strip_prefix(dir).and_then(|r| r.strip_prefix('/')) {
            return rest;
        }
    }
    for root in ["src/", "tests/", "examples/"] {
        if file.starts_with(root) {
            return file;
        }
        if let Some(at) = file.find(&format!("/{root}")) {
            return &file[at + 1..];
        }
    }
    file
}

fn path_module_segs(rel_under_root: &str) -> Vec<String> {
    let stripped = rel_under_root.strip_suffix(".rs").unwrap_or(rel_under_root);
    let mut segs: Vec<String> = stripped
        .split('/')
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    if segs.last().map(String::as_str) == Some("mod") {
        segs.pop();
    }
    segs
}

/// Candidate path-module prefixes for `rel` (relative to its package root).
/// `known_root_test`: integration test target name when known, so another `tests/<other>.rs` is
/// only treated as a submodule (`[<other>]`) and never as a crate root (`[]`).
fn file_mod_options(
    file: &str,
    rel: &str,
    running_src: Option<&str>,
    known_test: Option<&str>,
) -> Vec<Vec<String>> {
    if let Some(rsrc) = running_src {
        if file == rsrc {
            return vec![vec![]];
        }
    }
    if rel == "src/lib.rs" || rel == "src/main.rs" {
        return vec![vec![]];
    }
    if let Some(after) = rel.strip_prefix("src/bin/") {
        if !after.contains('/') || after.ends_with("/main.rs") && after.matches('/').count() == 1 {
            return vec![vec![]];
        }
        if let Some((_, rest)) = after.split_once('/') {
            return vec![path_module_segs(rest)];
        }
    }
    if let Some(after) = rel.strip_prefix("src/") {
        return vec![path_module_segs(after)];
    }
    if let Some(after) = rel.strip_prefix("tests/") {
        if let Some(name) = after.strip_suffix("/main.rs") {
            if !name.contains('/') {
                return if known_test.is_none_or(|t| t == name) && running_src.is_none() {
                    vec![vec![]]
                } else {
                    vec![]
                };
            }
        }
        if let Some(name) = after.strip_suffix(".rs") {
            if !name.contains('/') {
                let is_root = running_src.is_none() && known_test.is_none_or(|t| t == name);
                return if is_root {
                    vec![vec![], vec![name.to_string()]]
                } else {
                    vec![vec![name.to_string()]]
                };
            }
        }
        let segs = path_module_segs(after);
        if segs.len() >= 2 {
            // `tests/<a>/<b>.rs` is `mod a::b` from `tests/page.rs`, or `mod b` from `tests/a/main.rs`.
            let subdir_main = known_test.is_none_or(|t| t == segs[0])
                && running_src.is_none_or(|r| r.ends_with(&format!("tests/{}/main.rs", segs[0])));
            return if subdir_main {
                vec![segs.clone(), segs[1..].to_vec()]
            } else {
                vec![segs]
            };
        }
        return vec![segs];
    }
    if let Some(after) = rel.strip_prefix("examples/") {
        if !after.contains('/') || after.ends_with("/main.rs") && after.matches('/').count() == 1 {
            return vec![vec![]];
        }
        return vec![path_module_segs(after)];
    }
    vec![vec![]]
}

fn matches_module_path(
    file: &str,
    rel: &str,
    content: &str,
    mods: &[&str],
    target: Option<&CargoTarget>,
) -> bool {
    let running_src = target.and_then(|t| t.running_src.as_deref());
    let known_test = target.and_then(|t| match &t.kind {
        Some(CargoTargetKind::Test(name)) => Some(name.as_str()),
        _ => None,
    });
    for prefix in file_mod_options(file, rel, running_src, known_test) {
        if prefix.len() > mods.len() {
            continue;
        }
        if prefix.iter().zip(mods).all(|(a, b)| a == b)
            && mods[prefix.len()..]
                .iter()
                .all(|m| has_inline_mod(content, m))
        {
            return true;
        }
    }
    false
}

fn matches_target_location(file: &str, rel: &str, mods: &[&str], target: &CargoTarget) -> bool {
    if let Some(rsrc) = &target.running_src {
        if mods.is_empty() {
            if file != rsrc {
                return false;
            }
        } else {
            let root_dir = rsrc.rsplit_once('/').map_or("", |(d, _)| d);
            let inside = if root_dir.is_empty() {
                true
            } else {
                file == rsrc || file.starts_with(&format!("{root_dir}/"))
            };
            if !inside {
                return false;
            }
        }
    }
    match &target.kind {
        Some(CargoTargetKind::Lib) => {
            if !rel.starts_with("src/") || rel.starts_with("src/bin/") {
                return false;
            }
            if mods.is_empty() && rel != "src/lib.rs" {
                return false;
            }
        }
        Some(CargoTargetKind::Test(name)) => {
            if !rel.starts_with("tests/") {
                return false;
            }
            if mods.is_empty()
                && rel != format!("tests/{name}.rs")
                && rel != format!("tests/{name}/main.rs")
            {
                return false;
            }
        }
        Some(CargoTargetKind::Bin(name)) => {
            if !rel.starts_with("src/") {
                return false;
            }
            if mods.is_empty()
                && rel != "src/main.rs"
                && rel != format!("src/bin/{name}.rs")
                && rel != format!("src/bin/{name}/main.rs")
            {
                return false;
            }
        }
        Some(CargoTargetKind::Bins) => {
            if !rel.starts_with("src/") {
                return false;
            }
        }
        Some(CargoTargetKind::Example(name)) => {
            if !rel.starts_with("examples/") {
                return false;
            }
            if mods.is_empty()
                && rel != format!("examples/{name}.rs")
                && rel != format!("examples/{name}/main.rs")
            {
                return false;
            }
        }
        Some(CargoTargetKind::Doc) => return false,
        None => {}
    }
    true
}

fn find_unique_file(
    git: &dyn Git,
    repo: &Path,
    rev: &str,
    mods: &[&str],
    func: &str,
    target: Option<&CargoTarget>,
    required_marker: Option<&str>,
) -> Option<String> {
    let mut raw_hits = git
        .grep_files(repo, rev, &format!("fn {func}"), "**/*.rs")
        .ok()?;
    raw_hits.sort();
    raw_hits.dedup();
    if raw_hits.is_empty() {
        return None;
    }

    struct Candidate {
        file: String,
        pkg: Option<(String, String)>,
    }

    let mut candidates: Vec<Candidate> = Vec::new();
    for file in raw_hits {
        let Some(content) = git.file_at(repo, rev, &file) else {
            continue;
        };
        if let Some(marker) = required_marker {
            if !content.contains(marker) {
                continue;
            }
        }
        if !defines_test_fn(&content, func) {
            continue;
        }
        let pkg = enclosing_package(git, repo, rev, &file);
        let rel = rel_to_package(&file, pkg.as_ref().map(|(d, _)| d.as_str()));
        if !matches_module_path(&file, rel, &content, mods, target) {
            continue;
        }
        if let Some(t) = target {
            if !matches_target_location(&file, rel, mods, t) {
                continue;
            }
        }
        candidates.push(Candidate { file, pkg });
    }

    if let Some(want_pkg) = target.and_then(|t| t.package.as_deref()) {
        let any_manifest = candidates.iter().any(|c| c.pkg.is_some());
        if any_manifest {
            candidates.retain(|c| c.pkg.as_ref().is_some_and(|(_, name)| name == want_pkg));
        } else {
            let norm = |s: &str| s.replace('-', "_");
            let want = norm(want_pkg);
            let dir_matched: Vec<Candidate> = candidates
                .iter()
                .filter(|c| c.file.split('/').any(|seg| norm(seg) == want))
                .map(|c| Candidate {
                    file: c.file.clone(),
                    pkg: c.pkg.clone(),
                })
                .collect();
            if !dir_matched.is_empty() {
                candidates = dir_matched;
            }
        }
    }

    (candidates.len() == 1).then(|| candidates.into_iter().next().unwrap().file)
}

/// The unique `.rs` file at `rev` that defines the failing cargo test `test_name` (and, where the
/// log gave it, `target`). `None` when none matches, git cannot say, or more than one file could.
pub(super) fn resolve_cargo_test_file(
    git: &dyn Git,
    repo: &Path,
    rev: &str,
    test_name: &str,
    target: Option<&CargoTarget>,
) -> Option<String> {
    let segs: Vec<&str> = test_name.split("::").collect();
    if segs.is_empty() || segs.iter().any(|s| s.is_empty()) {
        return None;
    }
    let (&func, mods) = segs.split_last()?;
    if let Some(file) = find_unique_file(git, repo, rev, mods, func, target, None) {
        return Some(file);
    }
    // `#[test_id(<id>)] fn <name>()` expands to `mod <name> { fn <id>() {} }`.
    if valid_test_id(func) && !mods.is_empty() {
        let (&real_func, real_mods) = mods.split_last()?;
        let marker = format!("test_id({func})");
        return find_unique_file(git, repo, rev, real_mods, real_func, target, Some(&marker));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::real::RealGit;

    #[test_id(tbjci66)]
    #[test]
    fn resolve_cargo_test_file_against_real_git_finds_submodule_unit_and_binary_disambiguated_files(
    ) {
        let dir = testkit::TempDir::new("queue-cargo-test-resolve");
        let repo = dir.path();
        testkit::git(repo, &["init", "-q", "-b", "main"]);
        let write = |rel: &str, body: &str| {
            let p = repo.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, body).unwrap();
        };
        write("crates/play/Cargo.toml", "[package]\nname = \"play\"\n");
        write(
            "crates/play/tests/page.rs",
            "mod draft_page;\nfn until() {}\n#[test]\nfn shared_name() {}\n",
        );
        write(
            "crates/play/tests/draft_page/mod.rs",
            "#[test]\nfn a_pick2_draft_queues_boosters_peeks_both_faces_and_finishes_open() {}\n",
        );
        write(
            "crates/play/src/ops/verdict.rs",
            "#[cfg(test)]\nmod tests {\n    #[test]\n    fn a_check() {}\n}\n",
        );
        write("crates/other/Cargo.toml", "[package]\nname = \"other\"\n");
        write(
            "crates/other/tests/page.rs",
            "#[test]\nfn shared_name() {}\n",
        );
        testkit::git(repo, &["add", "."]);
        testkit::git(repo, &["commit", "-q", "-m", "base"]);
        let head = testkit::git(repo, &["rev-parse", "HEAD"]);

        let play_page = CargoTarget {
            package: Some("play".into()),
            kind: Some(CargoTargetKind::Test("page".into())),
            ..CargoTarget::default()
        };
        let play_lib = CargoTarget {
            package: Some("play".into()),
            kind: Some(CargoTargetKind::Lib),
            ..CargoTarget::default()
        };

        assert_eq!(
            resolve_cargo_test_file(
                &RealGit,
                repo,
                &head,
                "draft_page::a_pick2_draft_queues_boosters_peeks_both_faces_and_finishes_open",
                Some(&play_page),
            )
            .as_deref(),
            Some("crates/play/tests/draft_page/mod.rs")
        );
        assert_eq!(
            resolve_cargo_test_file(
                &RealGit,
                repo,
                &head,
                "ops::verdict::tests::a_check",
                Some(&play_lib),
            )
            .as_deref(),
            Some("crates/play/src/ops/verdict.rs")
        );
        assert_eq!(
            resolve_cargo_test_file(&RealGit, repo, &head, "until", Some(&play_page)),
            None,
            "a plain helper function is not a test"
        );
        assert_eq!(
            resolve_cargo_test_file(&RealGit, repo, &head, "shared_name", None),
            None,
            "two matching files without a binary are ambiguous"
        );
        assert_eq!(
            resolve_cargo_test_file(&RealGit, repo, &head, "shared_name", Some(&play_page))
                .as_deref(),
            Some("crates/play/tests/page.rs")
        );
    }

    #[test_id(tqb4hvd)]
    #[test]
    fn quoted_nested_cargo_test_output_inside_a_stdout_block_names_no_extra_test_or_count() {
        let log = [
            "test t::outer ... FAILED",
            "failures:",
            "---- t::outer stdout ----",
            "running 1 test",
            "test t::inner ... FAILED",
            "failures:",
            "---- t::inner stdout ----",
            "inner boom",
            "failures:",
            "    t::inner",
            "test result: FAILED. 0 passed; 9 failed; 0 ignored",
            "failures:",
            "    t::outer",
            "test result: FAILED. 0 passed; 1 failed; 0 ignored",
        ];
        let job = parse_cargo_job(&log, &[]);
        assert_eq!(
            job.failures
                .iter()
                .map(|f| f.test.as_str())
                .collect::<Vec<_>>(),
            ["t::outer"]
        );
        assert_eq!(job.counted, 1);
    }
}
