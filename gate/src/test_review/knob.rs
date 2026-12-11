//! Duration knobs: an environment variable a changed test sets whose value, in the product code
//! that reads it, reaches a sleep, a timeout or a deadline. Recognised by use, read from source
//! within the reading function (Rust) or script (shell) through assignments and arithmetic only.
//! A value passed to another function or returned before it reaches a sink is not followed.

use super::rust_src::{self, Item, Kind};
use serde::Deserialize;
use std::collections::BTreeSet;
use std::sync::OnceLock;

#[derive(Deserialize)]
pub struct RustSinks {
    contains: Vec<String>,
    call_name_holds: Vec<String>,
    arithmetic_calls: Vec<String>,
}

#[derive(Deserialize)]
pub struct ShellSinks {
    commands: Vec<String>,
    prefixes: Vec<String>,
    inert: Vec<String>,
}

#[derive(Deserialize)]
pub struct Sinks {
    rust: RustSinks,
    shell: ShellSinks,
}

pub fn sinks() -> &'static Sinks {
    static SINKS: OnceLock<Sinks> = OnceLock::new();
    SINKS.get_or_init(|| {
        serde_json::from_str(include_str!("sinks.json")).expect("sinks.toml is part of this crate")
    })
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Line {
    pub no: usize,
    pub text: String,
}

/// One read of a knob in product code and what its value reaches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Use {
    pub knob: String,
    pub path: String,
    pub reads: Line,
    pub sinks: Vec<Line>,
    pub followed: bool,
}

/// Names of the environment variables a source text sets: an all-caps literal in a statement that
/// mentions the environment.
pub fn env_names_set(src: &str) -> BTreeSet<String> {
    let masked = rust_src::mask(src);
    let mut out = BTreeSet::new();
    let mut from = 0;
    for end in masked
        .match_indices([';', '{', '}'])
        .map(|(p, _)| p)
        .chain([masked.len()])
    {
        let stmt = &src[from..end];
        if stmt.to_ascii_lowercase().contains("env") {
            let mut rest = stmt;
            while let Some(q) = rest.find('"') {
                let after = &rest[q + 1..];
                let Some(close) = after.find('"') else { break };
                let lit = &after[..close];
                if lit.len() >= 3
                    && lit.starts_with(|c: char| c.is_ascii_uppercase())
                    && lit
                        .chars()
                        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
                {
                    out.insert(lit.to_string());
                }
                rest = &after[close + 1..];
            }
        }
        from = (end + 1).min(src.len());
    }
    out
}

fn is_ident(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn idents(s: &str) -> Vec<(usize, &str)> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, c) in s.char_indices().chain([(s.len(), ' ')]) {
        match (start, is_ident(c)) {
            (None, true) => start = Some(i),
            (Some(b), false) => {
                out.push((b, &s[b..i]));
                start = None;
            }
            _ => {}
        }
    }
    out
}

struct Segment {
    start: usize,
    text: String,
    delim: char,
    at_close: bool,
}

fn segments(masked: &str, body: (usize, usize)) -> Vec<Segment> {
    let (open, close) = body;
    let mut out = Vec::new();
    let mut from = open + 1;
    for (p, c) in masked[open + 1..close - 1].char_indices() {
        if matches!(c, ';' | '{' | '}') {
            let end = open + 1 + p;
            push_segment(&mut out, masked, from, end, c, end == close - 2);
            from = end + 1;
        }
    }
    push_segment(&mut out, masked, from, close - 1, '}', true);
    out
}

fn push_segment(
    out: &mut Vec<Segment>,
    masked: &str,
    from: usize,
    end: usize,
    delim: char,
    at_close: bool,
) {
    let text = &masked[from..end];
    if let Some(lead) = text.find(|c: char| !c.is_whitespace()) {
        out.push(Segment {
            start: from + lead,
            text: text.to_string(),
            delim,
            at_close,
        });
    }
}

/// The name a `let` or an assignment segment binds.
fn binding(seg: &str) -> Option<String> {
    let t = seg.trim_start();
    let t = t.strip_prefix("let ").unwrap_or(t).trim_start();
    let t = t.strip_prefix("mut ").unwrap_or(t);
    let name: String = t.chars().take_while(|c| is_ident(*c)).collect();
    if name.is_empty() {
        return None;
    }
    let mut rest = t[name.len()..].trim_start();
    if seg.trim_start().starts_with("let ") && rest.starts_with(':') {
        rest = rest.split_once('=').map_or("", |(_, r)| r);
        return (!rest.is_empty()).then_some(name);
    }
    let assigns = rest.starts_with('=') && !rest.starts_with("==")
        || ["+=", "-=", "*=", "/="]
            .iter()
            .any(|op| rest.starts_with(op));
    let is_let = seg.trim_start().starts_with("let ");
    (assigns || (is_let && rest.contains('='))).then_some(name)
}

fn sink_in(seg: &str, s: &RustSinks) -> bool {
    if s.contains.iter().any(|m| seg.contains(m.as_str())) {
        return true;
    }
    let b = seg.as_bytes();
    idents(seg).iter().any(|(at, w)| {
        let lw = w.to_ascii_lowercase();
        s.call_name_holds.iter().any(|h| lw.contains(h.as_str()))
            && seg[at + w.len()..].trim_start().starts_with('(')
            && b.get(at + w.len()) != Some(&b'!')
    })
}

/// Whether a tainted name is an argument of a call that is not arithmetic, a macro or a variant.
fn passes_out(seg: &str, tainted: &BTreeSet<String>, s: &RustSinks) -> bool {
    let mut stack: Vec<Option<String>> = Vec::new();
    let toks = idents(seg);
    let mut ti = 0;
    for (i, c) in seg.char_indices() {
        while ti < toks.len() && toks[ti].0 < i {
            ti += 1;
        }
        match c {
            '(' => {
                let before = seg[..i].trim_end();
                let macro_call = before.ends_with('!');
                let callee: String = before
                    .trim_end_matches('!')
                    .chars()
                    .rev()
                    .take_while(|c| is_ident(*c))
                    .collect::<String>()
                    .chars()
                    .rev()
                    .collect();
                let first = callee.chars().next();
                let neutral = macro_call
                    || callee.is_empty()
                    || first.is_some_and(|f| f.is_ascii_uppercase())
                    || s.arithmetic_calls.contains(&callee);
                stack.push((!neutral).then_some(callee));
                if macro_call {
                    stack.pop();
                    stack.push(Some(String::new()));
                }
            }
            ')' => {
                stack.pop();
            }
            _ => {
                if let Some((at, w)) = toks.get(ti) {
                    if *at == i && tainted.contains(*w) {
                        if stack.iter().any(|f| f.as_deref() == Some("")) {
                            continue;
                        }
                        if stack.iter().any(Option::is_some) {
                            return true;
                        }
                    }
                }
            }
        }
    }
    false
}

fn mentions(seg: &str, tainted: &BTreeSet<String>) -> bool {
    idents(seg).iter().any(|(_, w)| tainted.contains(*w))
}

pub fn is_test_path(path: &str) -> bool {
    path.split('/')
        .any(|c| matches!(c, "tests" | "testkit" | "testlib" | "fixtures"))
        || path.ends_with("/tests.rs")
        || path.ends_with("_test.rs")
}

/// The reads of `name` in a Rust source file's product code, and where each value goes.
pub fn analyse_rust(name: &str, path: &str, src: &str) -> Vec<Use> {
    if is_test_path(path) {
        return Vec::new();
    }
    let masked = rust_src::mask(src);
    let items = rust_src::items(src, &masked);
    let test_spans = rust_src::cfg_test_spans(&items);
    let starts: Vec<usize> = std::iter::once(0)
        .chain(src.match_indices('\n').map(|(p, _)| p + 1))
        .collect();
    let lines: Vec<&str> = src.lines().collect();
    let quoted = format!("\"{name}\"");
    let mut out = Vec::new();
    for (at, _) in src.match_indices(&quoted) {
        let line = rust_src::line_of(&starts, at);
        if test_spans.iter().any(|(a, b)| *a <= line && line <= *b) {
            continue;
        }
        let Some(func) = rust_src::enclosing_fn(&items, line) else {
            continue;
        };
        if func.test_id().is_some() {
            continue;
        }
        let body = func.body.expect("enclosing_fn has a body");
        out.push(read_in_fn(
            name, path, &masked, &lines, &starts, func, body, at,
        ));
    }
    out.into_iter().flatten().collect()
}

#[allow(clippy::too_many_arguments)]
fn read_in_fn(
    name: &str,
    path: &str,
    masked: &str,
    lines: &[&str],
    starts: &[usize],
    func: &Item,
    body: (usize, usize),
    at: usize,
) -> Option<Use> {
    let s = &sinks().rust;
    let line_at = |off: usize| rust_src::line_of(starts, off);
    let line = |off: usize| Line {
        no: line_at(off),
        text: lines[line_at(off) - 1].trim().to_string(),
    };
    let segs = segments(masked, body);
    let read_ix = segs
        .iter()
        .rposition(|g| g.start <= at)
        .filter(|i| at < segs[*i].start + segs[*i].text.len() + 1)?;
    let read = &segs[read_ix];
    let reads = line(at);
    let mk = |sinks: Vec<Line>, followed: bool| Use {
        knob: name.to_string(),
        path: path.to_string(),
        reads: reads.clone(),
        sinks,
        followed,
    };
    let mut tainted = BTreeSet::new();
    let bound = binding(&read.text);
    if read.text.trim_start().starts_with(|c: char| is_ident(c))
        && read.text.contains("!(")
        && bound.is_none()
    {
        return None;
    }
    let mut sink_lines: Vec<Line> = Vec::new();
    if sink_in(&read.text, s) {
        let off = s
            .contains
            .iter()
            .filter_map(|m| read.text.find(m.as_str()))
            .min()
            .unwrap_or(0);
        sink_lines.push(line(read.start + off));
    }
    match bound {
        Some(v) => {
            tainted.insert(v);
        }
        None if sink_lines.is_empty() => return Some(mk(Vec::new(), false)),
        None => {}
    }
    let mut passed_first = false;
    for seg in &segs[read_ix + 1..] {
        if !mentions(&seg.text, &tainted) {
            continue;
        }
        let tail = !seg.text.trim_start().starts_with("let ") && seg.delim == '}' && seg.at_close;
        if sink_in(&seg.text, s) {
            let off = s
                .contains
                .iter()
                .filter_map(|m| seg.text.find(m.as_str()))
                .min()
                .or_else(|| seg.text.find('('))
                .unwrap_or(0);
            sink_lines.push(line(seg.start + off));
        } else if seg.text.trim_start().starts_with("return")
            || tail
            || passes_out(&seg.text, &tainted, s)
        {
            if sink_lines.is_empty() {
                passed_first = true;
            }
            break;
        }
        if let Some(v) = binding(&seg.text) {
            tainted.insert(v);
        }
    }
    let _ = func;
    if passed_first {
        return Some(mk(Vec::new(), false));
    }
    if sink_lines.is_empty() {
        return None;
    }
    sink_lines.sort();
    sink_lines.dedup();
    Some(mk(sink_lines, true))
}

fn shell_token(line: &str, var: &str) -> Option<usize> {
    for pat in [format!("${{{var}"), format!("${var}")] {
        let mut from = 0;
        while let Some(p) = line[from..].find(&pat) {
            let end = from + p + pat.len();
            if !line[end..].starts_with(is_ident) {
                return Some(from + p);
            }
            from = end;
        }
    }
    None
}

fn shell_assign(line: &str) -> Option<String> {
    let mut t = line.trim_start();
    for p in ["local ", "export ", "readonly ", "declare "] {
        t = t.strip_prefix(p).unwrap_or(t);
    }
    let name: String = t.chars().take_while(|c| is_ident(*c)).collect();
    (!name.is_empty() && t[name.len()..].starts_with('=')).then_some(name)
}

fn shell_has_word(line: &str, word: &str, before: usize) -> bool {
    let mut from = 0;
    while let Some(p) = line[from..].find(word) {
        let at = from + p;
        let ok_before = at == 0 || !is_ident(line[..at].chars().next_back().unwrap_or(' '));
        let ok_after = !line[at + word.len()..].starts_with(is_ident);
        if ok_before && ok_after && at < before {
            return true;
        }
        from = at + word.len();
    }
    false
}

enum ShellEvent {
    Sink,
    Pass,
}

fn shell_event(line: &str, tainted: &BTreeSet<String>, s: &ShellSinks) -> Option<ShellEvent> {
    let at = tainted.iter().filter_map(|v| shell_token(line, v)).min()?;
    let hit = s.commands.iter().any(|c| shell_has_word(line, c, at))
        || s.prefixes
            .iter()
            .any(|p| line.find(p.as_str()).is_some_and(|i| i < at));
    if hit {
        return Some(ShellEvent::Sink);
    }
    if shell_assign(line).is_some() {
        return None;
    }
    let mut cmd = line.trim_start();
    loop {
        let word: String = cmd.chars().take_while(|c| !c.is_whitespace()).collect();
        if matches!(
            word.as_str(),
            "if" | "then" | "elif" | "while" | "until" | "do" | "else" | "!"
        ) {
            cmd = cmd[word.len()..].trim_start();
        } else {
            break;
        }
    }
    let first: String = cmd.chars().take_while(|c| !c.is_whitespace()).collect();
    (!s.inert.contains(&first) && !first.starts_with("[")).then_some(ShellEvent::Pass)
}

/// The reads of `name` in a shell script, and where each value goes.
pub fn analyse_shell(name: &str, path: &str, src: &str) -> Vec<Use> {
    let s = &sinks().shell;
    let lines: Vec<&str> = src.lines().collect();
    let code = |l: &str| !l.trim_start().starts_with('#');
    let mut out = Vec::new();
    for (i, l) in lines.iter().enumerate() {
        if !code(l) || shell_token(l, name).is_none() {
            continue;
        }
        let mut tainted = BTreeSet::from([name.to_string()]);
        tainted.extend(shell_assign(l));
        loop {
            let before = tainted.len();
            for l in lines.iter().filter(|l| code(l)) {
                if let (Some(v), true) = (
                    shell_assign(l),
                    tainted.iter().any(|t| shell_token(l, t).is_some()),
                ) {
                    tainted.insert(v);
                }
            }
            if tainted.len() == before {
                break;
            }
        }
        let mut sink_lines = Vec::new();
        let mut passed_first = false;
        for (j, l) in lines.iter().enumerate().filter(|(_, l)| code(l)) {
            match shell_event(l, &tainted, s) {
                Some(ShellEvent::Sink) => sink_lines.push(Line {
                    no: j + 1,
                    text: l.trim().to_string(),
                }),
                Some(ShellEvent::Pass) if sink_lines.is_empty() => {
                    passed_first = true;
                    break;
                }
                _ => {}
            }
        }
        let reads = Line {
            no: i + 1,
            text: l.trim().to_string(),
        };
        let make = |sinks: Vec<Line>, followed: bool| Use {
            knob: name.to_string(),
            path: path.to_string(),
            reads: reads.clone(),
            sinks,
            followed,
        };
        if passed_first {
            out.push(make(Vec::new(), false));
        } else if !sink_lines.is_empty() {
            out.push(make(sink_lines, true));
        }
    }
    out
}

pub fn is_shell(path: &str, src: &str) -> bool {
    path.ends_with(".sh")
        || src
            .lines()
            .next()
            .is_some_and(|l| l.starts_with("#!") && (l.contains("sh") && !l.contains("python")))
}

pub fn fn_items(src: &str) -> Vec<Item> {
    rust_src::items(src, &rust_src::mask(src))
        .into_iter()
        .filter(|i| i.kind == Kind::Fn)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rs(body: &str) -> Vec<Use> {
        analyse_rust("KNOB", "src/x.rs", &format!("fn reader() {{\n{body}\n}}\n"))
    }

    #[test_id(t35gqck)]
    #[test]
    fn a_value_parsed_into_a_duration_reaches_a_sink_whatever_the_name() {
        let got = rs("    let n: u64 = std::env::var(\"KNOB\").unwrap().parse().unwrap();\n    let d = std::time::Duration::from_millis(n);\n    use_it(d);");
        assert_eq!(got.len(), 1);
        assert!(got[0].followed);
        assert_eq!(got[0].reads.no, 2);
        assert_eq!(
            got[0].sinks.iter().map(|l| l.no).collect::<Vec<_>>(),
            vec![3]
        );
    }

    #[test_id(tgzg4wx)]
    #[test]
    fn a_value_only_printed_brings_nothing() {
        assert!(rs(
            "    let secs = std::env::var(\"KNOB\").unwrap();\n    println!(\"{}\", secs);"
        )
        .is_empty());
    }

    #[test_id(tj7nljy)]
    #[test]
    fn a_value_passed_to_another_function_is_marked_not_followed() {
        let got = rs("    let n = std::env::var(\"KNOB\").unwrap();\n    run(n);");
        assert_eq!(got.len(), 1);
        assert!(!got[0].followed && got[0].sinks.is_empty());
    }

    #[test_id(tjwvw3m)]
    #[test]
    fn a_value_computed_by_arithmetic_still_reaches_the_sink() {
        let got = rs("    let n: u64 = std::env::var(\"KNOB\").unwrap().parse().unwrap();\n    let m = n.max(1) * 2;\n    std::thread::sleep(std::time::Duration::from_secs(m));");
        assert!(got[0].followed);
        assert_eq!(
            got[0].sinks.iter().map(|l| l.no).collect::<Vec<_>>(),
            vec![4]
        );
    }

    #[test_id(tq8tgd7)]
    #[test]
    fn a_read_in_test_code_or_outside_a_function_is_not_product_code() {
        let src = "fn p() {}\n#[cfg(test)]\nmod tests {\n    fn t() {\n        let n = std::env::var(\"KNOB\").unwrap();\n        std::thread::sleep(n);\n    }\n}\n";
        assert!(analyse_rust("KNOB", "src/x.rs", src).is_empty());
        let one = "fn p() { let n = std::env::var(\"KNOB\").unwrap(); std::thread::sleep(n); }";
        assert!(analyse_rust("KNOB", "tests/x.rs", one).is_empty());
        assert_eq!(analyse_rust("KNOB", "src/x.rs", one).len(), 1);
    }

    #[test_id(tl8y2eu)]
    #[test]
    fn a_shell_value_assigned_and_passed_to_sleep_reaches_it() {
        let src = "#!/bin/bash\nLAUNCH_SETTLE=\"${KNOB:-3}\"\nlaunch() {\n    sleep \"$LAUNCH_SETTLE\"\n    echo \"$LAUNCH_SETTLE\"\n}\n";
        let got = analyse_shell("KNOB", "c.sh", src);
        assert_eq!(got.len(), 1);
        assert!(got[0].followed);
        assert_eq!((got[0].reads.no, got[0].sinks[0].no), (2, 4));
    }

    #[test_id(td8xl3o)]
    #[test]
    fn a_shell_value_handed_to_a_function_is_not_followed_and_a_printed_one_is_nothing() {
        let passed = "X=\"$KNOB\"\nwait_for \"$X\"\n";
        let got = analyse_shell("KNOB", "c.sh", passed);
        assert!(!got[0].followed);
        assert!(analyse_shell(
            "KNOB",
            "c.sh",
            "X=\"$KNOB\"\necho \"$X\"\n[ \"$X\" -gt 1 ]\n"
        )
        .is_empty());
    }

    #[test_id(tbdbxcq)]
    #[test]
    fn the_env_names_a_test_sets_are_the_caps_literals_in_statements_naming_the_environment() {
        let src = "fn t() {\n    let _e = testkit::env(&[(\"CONCIERGE_LAUNCH_SETTLE\", Some(\"0.15\"))]);\n    let x = \"NOT_AN_ENV_NAME\";\n    cmd.env(\"SOME_KNOB\", \"5\");\n}";
        assert_eq!(
            env_names_set(src).into_iter().collect::<Vec<_>>(),
            vec!["CONCIERGE_LAUNCH_SETTLE", "NOT_AN_ENV_NAME", "SOME_KNOB"]
        );
    }

    #[test_id(t67ekdd)]
    #[test]
    fn the_shipped_sink_list_parses() {
        assert!(sinks().rust.contains.iter().any(|m| m == "sleep("));
        assert!(sinks().shell.commands.contains(&"sleep".to_string()));
    }
}
