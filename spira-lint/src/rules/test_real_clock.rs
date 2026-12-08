//! `test-real-clock` — test code does not sleep or compare `Instant::now()` / `.elapsed()` on
//! the real clock unless the line carries `clock-safe: <why>`. Contract: DESIGN.md.

use std::sync::OnceLock;

use regex::bytes::Regex;

use crate::lex::cover::{Covered, Shape};
use crate::lex::rust;
use crate::rust_test::{shape, whole_test_files};
use crate::{Entry, Finding, LintError, Rule, Tree};

pub struct TestRealClock;

const NAME: &str = "test-real-clock";
const MARKER: &str = "clock-safe:";
const SLEEP: &str = "test sleeps on the real clock: wait on a signal from the thing under test (channel, condvar, counter, marker file); else inject the clock (runtime::ports::VirtualClock or a test FakeClock); for scheduling, retries, timeouts or rounds across actors write the test in sim/. Where the clock only caps a wait for a named signal, mark `// clock-safe: <why>`";
const MARKED_SLEEP: &str = "a `clock-safe:` marker admits a sleep only inside a poll loop that waits for a named signal; this sleep sits outside one, so its span is what the test rests on: wait on a signal from the thing under test (channel, condvar, counter, marker file) or advance an injected clock (runtime::ports::VirtualClock); for scheduling, retries, timeouts or rounds across actors write the test in sim/";
const MARKED_COMPARE: &str = "a `clock-safe:` marker admits a real clock that caps a wait for a named signal, never one whose value reaches an assertion: assert on the signal, and let the cap only report; else inject the clock (runtime::ports::VirtualClock); for scheduling, retries, timeouts or rounds across actors write the test in sim/";
const COMPARE: &str = "test asserts on a real-clock read: wait on a signal from the thing under test (channel, condvar, counter, marker file); else inject the clock (runtime::ports::VirtualClock or a test FakeClock); for scheduling, retries, timeouts or rounds across actors write the test in sim/. Where the clock only caps a wait for a named signal, mark `// clock-safe: <why>`";

fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).expect("static regex"))
}

fn applies(path: &str) -> bool {
    path.ends_with(".rs")
        && !path.starts_with("target/")
        && !path.split('/').any(|c| c == "perf-checks" || c == "target")
}

type Hit = (usize, &'static str);

fn matching(code: &[u8], open: usize) -> Option<usize> {
    let o = code[open];
    let c = match o {
        b'{' => b'}',
        b'[' => b']',
        _ => b')',
    };
    let mut depth = 0usize;
    for (i, b) in code.iter().enumerate().skip(open) {
        if *b == o {
            depth += 1;
        } else if *b == c {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
    }
    None
}

/// Whether a `{` after `head` can only open a block that is an operand of the header it sits in.
fn opens_an_operand(head: &[u8]) -> bool {
    let head = head.trim_ascii_end();
    let word = head
        .rsplit(|b| !(b.is_ascii_alphanumeric() || *b == b'_'))
        .next()
        .unwrap_or_default();
    head.last().is_none_or(|b| b"!&|=<>+-*/%^:".contains(b))
        || matches!(
            word,
            b"in"
                | b"if"
                | b"match"
                | b"else"
                | b"unsafe"
                | b"async"
                | b"move"
                | b"const"
                | b"loop"
        )
}

/// The `{` opening the body of the loop whose `keyword` ends at `from`, past every brace the
/// header holds; `None` where the word heads no loop (`impl .. for`, `for<'a>`). `kept` has the
/// literals `code` blanks, so a header ending in `"="` is not read as ending in an operator.
fn loop_body(code: &[u8], kept: &[u8], keyword: &[u8], from: usize) -> Option<usize> {
    if keyword == b"loop" {
        let at = from + code[from..].iter().position(|b| !b.is_ascii_whitespace())?;
        return (code[at] == b'{').then_some(at);
    }
    let word_byte = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut in_pattern = keyword == b"for";
    let mut in_let = false;
    // `if` and `match` in the header, each still owed the brace that follows its operand.
    let mut owed = 0usize;
    let mut i = from;
    while i < code.len() {
        match code[i] {
            b'(' | b'[' => i = matching(code, i)?,
            b'{' => {
                let close = matching(code, i)?;
                if in_pattern {
                    let after = code[close + 1..].trim_ascii_start();
                    if keyword == b"for"
                        && !in_let
                        && !(after.starts_with(b"in") || after.starts_with(b"|"))
                    {
                        return None;
                    }
                } else if !opens_an_operand(&kept[from..i]) {
                    if owed == 0 {
                        return Some(i);
                    }
                    owed -= 1;
                }
                i = close;
            }
            b';' | b'}' | b')' | b']' => return None,
            // The `=` of `..=` belongs to the pattern; the other one ends it.
            b'=' if in_let && code[i - 1] != b'.' => (in_pattern, in_let) = (false, false),
            b if word_byte(b) => {
                let end = i + code[i..]
                    .iter()
                    .position(|b| !word_byte(*b))
                    .unwrap_or(code.len() - i);
                match &code[i..end] {
                    b"in" => in_pattern = false,
                    b"let" => (in_pattern, in_let) = (true, true),
                    b"if" | b"match" => owed += 1,
                    _ => {}
                }
                i = end - 1;
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// The innermost `fn` whose body holds `at`: where its attributes begin, and its body's span.
fn enclosing_fn(code: &[u8], at: usize) -> Option<(usize, usize, usize)> {
    static FN: OnceLock<Regex> = OnceLock::new();
    let fns: Vec<_> = re(&FN, r"\bfn\s+[A-Za-z_]\w*")
        .find_iter(code)
        .take_while(|m| m.start() < at)
        .collect();
    for m in fns.iter().rev() {
        let Some(open) = code[m.end()..]
            .iter()
            .position(|b| *b == b'{' || *b == b';')
            .map(|p| m.end() + p)
        else {
            continue;
        };
        if code[open] != b'{' {
            continue;
        }
        if let Some(close) = matching(code, open) {
            if close > at {
                let attrs = code[..m.start()]
                    .iter()
                    .rposition(|b| matches!(*b, b'}' | b';'))
                    .map_or(0, |p| p + 1);
                return Some((attrs, open, close));
            }
        }
    }
    None
}

fn hits(src: &[u8], regions: &[(usize, usize)], whole: bool) -> Vec<Hit> {
    static SLEEP_RE: OnceLock<Regex> = OnceLock::new();
    static CLOCK: OnceLock<Regex> = OnceLock::new();
    static CMP: OnceLock<Regex> = OnceLock::new();
    static BIND: OnceLock<Regex> = OnceLock::new();
    static ASSERT: OnceLock<Regex> = OnceLock::new();
    static PAUSED: OnceLock<Regex> = OnceLock::new();
    static PAUSE_CALL: OnceLock<Regex> = OnceLock::new();
    let sleep = re(&SLEEP_RE, r"\bsleep\s*\(");
    static NOW: OnceLock<Regex> = OnceLock::new();
    static SINCE: OnceLock<Regex> = OnceLock::new();
    static LOOP: OnceLock<Regex> = OnceLock::new();
    let clock = re(
        &CLOCK,
        r"Instant::now\(\)|SystemTime::now\(\)|\.elapsed\(\)",
    );
    let now = re(&NOW, r"Instant::now\(\)|SystemTime::now\(\)");
    let since = re(&SINCE, r"\b(?:saturating_|checked_)?duration_since\s*\(");
    let looped = re(&LOOP, r"\b(?:while|loop|for)\b");
    let cmp = re(&CMP, r"[^-=<>]\s*(?:<=?|>=?)\s*[^=<>]");
    let bind = re(
        &BIND,
        r"\blet\s+(?:mut\s+)?([A-Za-z_]\w*)\s*(?::[^=;]*)?=([^;]*);",
    );
    let assert = re(&ASSERT, r"\bassert\w*!\s*\(");
    let paused = re(&PAUSED, r"start_paused\s*=\s*true");
    let pause_call = re(&PAUSE_CALL, r"\btime::pause\s*\(\s*\)");
    let cl = rust::classify(src);
    let code = cl.code_only();
    let kept = cl.without_comments();
    let in_test = |at: usize| whole || regions.iter().any(|(a, b)| *a <= at && at < *b);
    let structure = Shape::new(&cl);
    let covered = Covered::new(&cl, |c| {
        c.windows(MARKER.len()).any(|w| w == MARKER.as_bytes())
    });
    let line_marked = |at: usize| {
        let ls = src[..at]
            .iter()
            .rposition(|b| *b == b'\n')
            .map_or(0, |p| p + 1);
        let prev = src[..ls.saturating_sub(1)]
            .iter()
            .rposition(|b| *b == b'\n')
            .map_or(0, |p| p + 1);
        let end = src[at..]
            .iter()
            .position(|b| *b == b'\n')
            .map_or(src.len(), |p| at + p);
        src[prev..end]
            .windows(MARKER.len())
            .any(|w| w == MARKER.as_bytes())
    };
    // The line rule is also read where the statement starts, so wrapping it moves nothing.
    let marked = |at: usize| {
        covered.has(at)
            || line_marked(at)
            || line_marked(structure.first_code(structure.statement(at).0))
    };
    let paused_fn = |at: usize| {
        enclosing_fn(&code, at).is_some_and(|(attrs, open, close)| {
            paused.is_match(&code[attrs..open]) || pause_call.is_match(&code[open..close])
        })
    };
    let in_poll_loop = |at: usize| {
        let Some((_, open, close)) = enclosing_fn(&code, at) else {
            return false;
        };
        looped.find_iter(&code[open..close]).any(|l| {
            loop_body(&code, &kept, l.as_bytes(), open + l.end()).is_some_and(|brace| {
                brace < at && matching(&code, brace).is_some_and(|end| end > at)
            })
        })
    };
    let asserts = |at: usize| {
        let (from, to) = structure.statement(at);
        assert.is_match(&code[from..to])
    };
    let mut out = Vec::new();
    for m in sleep.find_iter(&code) {
        let at = m.start();
        if !in_test(at) || code[..at].ends_with(b"fn ") || paused_fn(at) {
            continue;
        }
        if !marked(at) {
            out.push((cl.line_of(at), SLEEP));
        } else if !in_poll_loop(at) {
            out.push((cl.line_of(at), MARKED_SLEEP));
        }
    }
    for m in clock.find_iter(&code) {
        let at = m.start();
        let (from, to) = structure.statement(at);
        if !in_test(at) || !cmp.is_match(&code[from..to]) {
            continue;
        }
        if !marked(at) {
            out.push((cl.line_of(at), COMPARE));
        } else if asserts(at) {
            out.push((cl.line_of(at), MARKED_COMPARE));
        }
    }
    for caps in bind.captures_iter(&code) {
        let whole_m = caps.get(0).expect("match");
        if !in_test(whole_m.start()) {
            continue;
        }
        let fn_span = enclosing_fn(&code, whole_m.start());
        let end = fn_span.map_or(code.len(), |(_, _, close)| close);
        let rhs = &caps[2];
        let reads_clock = clock.is_match(rhs)
            || (since.is_match(rhs)
                && fn_span.is_some_and(|(_, open, close)| now.is_match(&code[open..close])));
        if !reads_clock {
            continue;
        }
        let ident = String::from_utf8_lossy(&caps[1]).into_owned();
        let word = Regex::new(&format!(r"\b{}\b", regex::escape(&ident))).expect("ident regex");
        for a in assert.find_iter(&code[whole_m.end()..end]) {
            let open = whole_m.end() + a.end() - 1;
            let Some(close) = matching(&code, open) else {
                continue;
            };
            let args = &code[open..close];
            if word.is_match(args) && cmp.is_match(args) {
                out.push((
                    cl.line_of(open),
                    if marked(open) {
                        MARKED_COMPARE
                    } else {
                        COMPARE
                    },
                ));
            }
        }
    }
    out.sort();
    out.dedup_by_key(|h| h.0);
    out
}

impl Rule for TestRealClock {
    fn name(&self) -> &'static str {
        NAME
    }

    fn allow_file(&self) -> Option<&'static str> {
        None
    }

    fn applies_to(&self, e: &Entry) -> bool {
        applies(&e.path)
    }

    fn check(&self, tree: &Tree) -> Result<Vec<Finding>, LintError> {
        let files = crate::scope(tree, self)?;
        let shapes: Vec<(&Entry, crate::rust_test::Shape)> = files
            .iter()
            .filter_map(|e| tree.content(e).map(|c| (*e, shape(c))))
            .collect();
        let whole = whole_test_files(tree, &shapes);
        let mut out = Vec::new();
        for (e, s) in &shapes {
            let Some(src) = tree.content(e) else { continue };
            for (line, msg) in hits(src, &s.regions, whole.contains(&e.path)) {
                out.push(Finding {
                    rule: NAME,
                    path: e.path.clone(),
                    line: Some(line),
                    message: msg.to_string(),
                });
            }
        }
        Ok(out)
    }

    fn hint(&self) -> &'static str {
        "A test that sleeps or races the real clock passes on an idle box and flips under load, \
ejecting a round member that never touched the code. First look for a signal from the thing under \
test (channel, condvar, counter, marker file) and wait on it. Else inject the clock \
(runtime::ports::VirtualClock, or a test FakeClock). For scheduling, retries, timeouts or rounds \
across actors, write the test in sim/. Only where the real clock caps a wait for a named signal, \
mark the line `// clock-safe: <why>`."
    }
}

pub fn rules() -> Vec<Box<dyn crate::Rule>> {
    vec![Box::new(TestRealClock)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    fn run(t: &TempDir, files: &[&str]) -> Result<Vec<String>, LintError> {
        let tree = Tree::from_paths(t.path(), files.iter().copied(), std::iter::empty::<&str>());
        TestRealClock
            .check(&tree)
            .map(|v| v.iter().map(|f| f.to_string()).collect())
    }

    #[test_id(tzxyo60)]
    #[test]
    fn a_test_sleep_and_a_clock_comparison_are_flagged() {
        let t = TempDir::new("trc-fail");
        t.write(
            "a/src/lib.rs",
            "pub fn f() { std::thread::sleep(D); }\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn t() {\n        std::thread::sleep(D);\n        let t0 = Instant::now();\n        if t0.elapsed() > LIMIT { panic!(); }\n    }\n}\n",
        );
        assert_eq!(
            run(&t, &["a/src/lib.rs"]).unwrap(),
            vec![
                format!("test-real-clock: a/src/lib.rs:6: {SLEEP}"),
                format!("test-real-clock: a/src/lib.rs:8: {COMPARE}")
            ]
        );
    }

    #[test_id(tuuy1lq)]
    #[test]
    fn marked_lines_production_code_and_plain_clock_reads_pass() {
        let t = TempDir::new("trc-pass");
        t.write(
            "a/src/lib.rs",
            "pub fn f() { std::thread::sleep(D); }\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn t() {\n        while !marker() {\n            // clock-safe: polls a marker file under a cap\n            std::thread::sleep(D);\n        }\n        let t0 = Instant::now();\n        use_it(t0);\n    }\n}\n",
        );
        t.write("a/perf-checks/p.rs", "fn t() { sleep(D); }\n");
        assert_eq!(
            run(&t, &["a/src/lib.rs", "a/perf-checks/p.rs"]).unwrap(),
            Vec::<String>::new()
        );
    }

    fn one(body: &str) -> Vec<String> {
        let t = TempDir::new("trc-one");
        t.write(
            "a/src/lib.rs",
            &format!("#[cfg(test)]\nmod tests {{\n{body}\n}}\n"),
        );
        run(&t, &["a/src/lib.rs"]).unwrap()
    }

    #[test_id(tdnjpd8)]
    #[test]
    fn a_system_time_bound_then_asserted_on_flags_the_sleep_and_the_assert() {
        let got = one("#[test]\nfn t() {\n    let t0 = SystemTime::now();\n    std::thread::sleep(Duration::from_millis(50));\n    let took = t0.elapsed().unwrap();\n    assert!(took >= Duration::from_millis(50));\n}");
        assert_eq!(
            got,
            vec![
                format!("test-real-clock: a/src/lib.rs:6: {SLEEP}"),
                format!("test-real-clock: a/src/lib.rs:8: {COMPARE}"),
            ]
        );
    }

    #[test_id(t7qabqs)]
    #[test]
    fn a_retry_loop_that_sleeps_between_attempts_is_flagged() {
        let got = one("#[test]\nfn t() {\n    for _ in 0..3 { attempt(); std::thread::sleep(D); }\n    assert_eq!(calls(), 2);\n}");
        assert_eq!(
            got,
            vec![format!("test-real-clock: a/src/lib.rs:5: {SLEEP}")]
        );
    }

    #[test_id(tsapy6k)]
    #[test]
    fn the_same_behaviour_on_an_injected_clock_or_a_signal_passes() {
        let got = one("#[test]\nfn t() {\n    let clock = VirtualClock::new();\n    let t0 = clock.now();\n    clock.advance(50);\n    assert!(clock.now() - t0 >= 50);\n}\n#[test]\nfn u() {\n    let (tx, rx) = channel();\n    spawn(move || tx.send(()));\n    rx.recv().unwrap();\n}");
        assert_eq!(got, Vec::<String>::new());
    }

    #[test_id(t8p7bcx)]
    #[test]
    fn a_clock_read_that_only_stamps_fixture_data_passes() {
        let got = one("#[test]\nfn t() {\n    let now = SystemTime::now();\n    set_mtime(&p, now);\n    assert!(p.exists());\n}");
        assert_eq!(got, Vec::<String>::new());
    }

    #[test_id(t43y5x8)]
    #[test]
    fn a_sleep_under_a_paused_tokio_clock_passes() {
        let got = one("#[tokio::test(start_paused = true)]\nasync fn t() {\n    tokio::time::sleep(D).await;\n}\n#[tokio::test]\nasync fn u() {\n    tokio::time::pause();\n    tokio::time::sleep(D).await;\n}");
        assert_eq!(got, Vec::<String>::new());
        let unpaused = one("#[tokio::test]\nasync fn t() {\n    tokio::time::sleep(D).await;\n}");
        assert_eq!(
            unpaused,
            vec![format!("test-real-clock: a/src/lib.rs:5: {SLEEP}")]
        );
    }

    #[test_id(tyn6n7t)]
    #[test]
    fn a_clock_safe_marker_exempts_a_poll_sleep_and_a_cap_no_assertion_reads() {
        let got = one("#[test]\nfn t() {\n    let t0 = Instant::now();\n    while !marker.exists() {\n        // clock-safe: polls the marker file the child writes\n        std::thread::sleep(D);\n        if t0.elapsed() > CAP { panic!(\"no marker\"); } // clock-safe: cap on the wait for the marker\n    }\n}");
        assert_eq!(got, Vec::<String>::new());
    }

    #[test_id(tb27d61)]
    #[test]
    fn the_message_names_the_sim_crate_and_the_virtual_clock() {
        for m in [
            SLEEP,
            COMPARE,
            MARKED_SLEEP,
            MARKED_COMPARE,
            TestRealClock.hint(),
        ] {
            assert!(m.contains("sim/") && m.contains("VirtualClock"), "{m}");
        }
    }

    #[test_id(t687gs4)]
    #[test]
    fn an_out_of_line_test_module_is_judged_as_test_code() {
        let t = TempDir::new("trc-mod");
        t.write("a/src/lib.rs", "#[cfg(test)]\nmod t;\n");
        t.write("a/src/t.rs", "fn f() {\n    std::thread::sleep(D);\n}\n");
        assert_eq!(
            run(&t, &["a/src/lib.rs", "a/src/t.rs"]).unwrap(),
            vec![format!("test-real-clock: a/src/t.rs:2: {SLEEP}")]
        );
    }

    #[test_id(tgrdijh)]
    #[test]
    fn an_assert_in_another_fn_is_not_judged_against_a_clock_bound_elsewhere() {
        let got = one("#[test]\nfn t() {\n    let took = Instant::now().elapsed();\n    use_it(took);\n}\n#[test]\nfn u() {\n    let took = 3;\n    assert!(took < 5);\n}");
        assert_eq!(got, Vec::<String>::new());
    }

    #[test_id(tz3qk8m)]
    #[test]
    fn a_clock_safe_sleep_whose_span_reaches_an_assertion_is_flagged() {
        let got = one("#[test]\nfn t() {\n    let waited = run();\n    std::thread::sleep(D); // clock-safe: held for a span the wait must cover\n    assert!(waited >= 50);\n}");
        assert_eq!(
            got,
            vec![format!("test-real-clock: a/src/lib.rs:6: {MARKED_SLEEP}")]
        );
    }

    #[test_id(t5w1nr2)]
    #[test]
    fn a_clock_safe_marker_does_not_admit_an_assert_on_a_bound_clock_read() {
        let got = one("#[test]\nfn t() {\n    let took = Instant::now().elapsed();\n    // clock-safe: cap on the wait for the marker\n    assert!(took < CAP);\n}");
        assert_eq!(
            got,
            vec![format!("test-real-clock: a/src/lib.rs:7: {MARKED_COMPARE}")]
        );
    }

    #[test_id(tq8d4hy)]
    #[test]
    fn an_instant_compared_through_saturating_duration_since_in_a_closure_is_flagged() {
        let got = one("#[test]\nfn t() {\n    let seen = Arc::new(Mutex::new(None));\n    let note = seen.clone();\n    let out = run(move || { *note.lock().unwrap() = Some(Instant::now()); });\n    let at_least = |s: Instant| out.saturating_duration_since(s).as_secs_f64();\n    assert!(gauge() >= at_least(seen.lock().unwrap().unwrap()));\n}");
        assert_eq!(
            got,
            vec![format!("test-real-clock: a/src/lib.rs:9: {COMPARE}")]
        );
    }

    #[test_id(t2m7c9v)]
    #[test]
    fn a_clock_safe_cap_on_a_channel_wait_whose_value_reaches_no_assertion_passes() {
        let got = one("#[test]\nfn t() {\n    let (tx, rx) = channel();\n    spawn(move || tx.send(()));\n    let give_up = Instant::now() + CAP; // clock-safe: caps the wait for the signal\n    rx.recv_timeout(give_up.saturating_duration_since(Instant::now())).unwrap(); // clock-safe: the cap only reports\n    assert_eq!(count(), 1);\n}");
        assert_eq!(got, Vec::<String>::new());
    }

    const POLL: &str = "\n        // clock-safe: polls the log the child writes\n        std::thread::sleep(D);\n    ";

    #[test_id(t4cirtm)]
    #[test]
    fn a_poll_sleep_is_admitted_however_the_conditions_closure_is_wrapped() {
        for header in [
            "while !lines().any(|l| l == 1 && l == 2)",
            "while !lines().any(|l| {\n        l == 1 && l == 2\n    })",
        ] {
            assert_eq!(
                one(&format!("#[test]\nfn t() {{\n    {header} {{{POLL}}}\n}}")),
                Vec::<String>::new(),
                "{header}"
            );
        }
    }

    #[test_id(t1rfmlc)]
    #[test]
    fn a_braced_closure_in_the_condition_is_not_the_loop_body() {
        let after = one("#[test]\nfn t() {\n    while !any(|l| { l }) { step(); }\n    std::thread::sleep(D); // clock-safe: polls\n}");
        assert_eq!(
            after,
            vec![format!("test-real-clock: a/src/lib.rs:6: {MARKED_SLEEP}")]
        );
        let inside = one("#[test]\nfn t() {\n    while !any(|l| {\n        std::thread::sleep(D); // clock-safe: polls\n        l\n    }) { step(); }\n}");
        assert_eq!(
            inside,
            vec![format!("test-real-clock: a/src/lib.rs:6: {MARKED_SLEEP}")]
        );
    }

    #[test_id(tczp6kw)]
    #[test]
    fn a_loop_body_follows_whatever_braces_and_brackets_its_header_holds() {
        for header in [
            "loop",
            "'wait: loop",
            "while { step(); !done() }",
            "while !unsafe { done() }",
            "while ready && { done() }",
            "while match state() { S::A { .. } => true, _ => false }",
            "while if a { b() } else if c { d() } else { e() }",
            "while let S { n } = next()",
            "while let 0..=9 = next()",
            "while a() && let Some(S { n }) = next()",
            "while read() != \"=\"",
            "while peek() != '|'",
            "for S { n } in all()",
            "for n in [a(), b()].map(|x| { x })",
            "for n in { all() }",
            "for n in 0..",
            "for n in if let Some(S { v }) = o { v } else { d() }",
            "for n in if let S { v } = o { v } else { d() }",
        ] {
            let inside = one(&format!("#[test]\nfn t() {{\n    {header} {{{POLL}}}\n}}"));
            assert_eq!(inside, Vec::<String>::new(), "{header}");
            let after = one(&format!(
                "#[test]\nfn t() {{\n    {header} {{ step(); }}\n    if x {{{POLL}}}\n}}"
            ));
            assert_eq!(after.len(), 1, "{header}: {after:?}");
            assert!(after[0].ends_with(MARKED_SLEEP), "{header}: {after:?}");
        }
    }

    #[test_id(tm6gei9)]
    #[test]
    fn the_for_of_a_trait_impl_opens_no_poll_loop() {
        let got = one("#[test]\nfn t() {\n    impl Drop for G {\n        fn drop(&mut self) {}\n    }\n    impl Run for H { const D: () = { std::thread::sleep(D) /* clock-safe: polls */ }; }\n}");
        assert_eq!(
            got,
            vec![format!("test-real-clock: a/src/lib.rs:8: {MARKED_SLEEP}")]
        );
    }

    #[test_id(t1ari26)]
    #[test]
    fn no_candidate_files_is_a_refusal() {
        let t = TempDir::new("trc-empty");
        t.write("a.txt", "x\n");
        assert_eq!(run(&t, &["a.txt"]), Err(LintError::EmptyScope));
    }
}
