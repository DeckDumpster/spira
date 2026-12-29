//! The Rust form of a bd lifecycle write (sp-3fue0j): a `close` handed to bd as an argument
//! vector — `.args(["close", id, …])`, `bdq(seam, &["close", …])`, `&["-C", db, "close", …]`,
//! `.arg("close")`. The shell half is `direct-write` (shell.rs), which parses a `bd close`
//! command line; a Rust caller never writes one, so before this rule every Rust close walked
//! past the gate: on 2026-10-06 ten production paths closed beads this way and never told
//! the lifecycle machine, leaving 237 closed beads READY on their rows.
//!
//! A bead's close is the machine's: `spira-lc close <id> --reason-file -` records the terminal
//! event (DROPPED, or SUPERSEDED when the reason names a successor) and then closes the store
//! — `spira-lc/src/bd.rs` is that door, and `spira-lc/src/content.rs` the cockpit's allowlisted
//! pass-through to it (a `close` only with `--reason --force`); the only files in scope that
//! may name a bd `close`. `spira-store/src/lifecycle_row.rs` (`close`) is the one client that
//! hands spira-lc one.
//!
//! Judged by logical line (`logical.rs`) over the masked source (`bd_status::mask_rust`) with
//! short literals restored, the same shape as `bd_status.rs`. A line that also names `"pr"`/`"issue"`/`"run"` is gh's
//! close, not bd's. Test code is out of scope (a `tests/` directory, `tests.rs`, or what
//! follows a `#[cfg(test)] mod`).
//!
//! An argument vector handed to the lifecycle machine itself is not bd's, and is not a
//! finding ([`machine_door`]): the argv of `LcClient::call_stdin` (spira-config's
//! `lc_call.rs`, the only `call_stdin` in the tree — the in-process client of lc-serve, or
//! the `spira-lc` program in direct mode), the store's content door
//! (`["content", "close", …]`, which runs bdq's write guards and writes the terminal row
//! after bd's close: `spira-lc/src/content.rs`), and a vector handed to the `spira-lc` or
//! `spira-claim` program by name (`spira-claim reopen` is `spira-lc reopen` plus its
//! bookkeeping: `spira-claim/src/reopen.rs`). Only the door's own span is passed over, so a
//! line that also hands bd a close is still a finding.

use crate::bd_status::{is_test_file, mask_rust, restore_short_literals};
use crate::finding::{Class, Finding};
use crate::logical;
use regex::Regex;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

fn close_arg() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        // "close" as an element of an argument vector, or the sole argument of `.arg(`: an
        // opening `[`/`(`, then any run of earlier elements, then the literal.
        Regex::new(r#"(?:\[|\.args?\()\s*(?:[^\[\]();]*,\s*)?"close"(?:\.into\(\)|\.to_string\(\))?\s*[,\])]"#).unwrap()
    })
}

/// The lifecycle machine's doors a `close`/`reopen` vector may be handed to (module doc):
/// `.call_stdin(&["close"…` / `["reopen"…`, `["content", "close"…`, and
/// `"spira-lc"`/`"spira-claim"` named as the program just before the vector, and the argv of a
/// decider's `store_call`/`store_call_with_body` request, which the scheduler hands the store.
pub(crate) fn machine_door() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(r#"(?:\.call_stdin\(\s*&?\s*\[\s*"(?:close|reopen)"|"spira-(?:lc|claim)"\s*,\s*&?\s*(?:vec!)?\[\s*"(?:close|reopen)"|\[\s*"content"\s*,\s*"close"|store_call(?:_with_body)?\(\s*[^,\[\]()]*,\s*&?\s*\[\s*"(?:close|reopen)")"#).unwrap()
    })
}

/// `line` with every [`machine_door`] span blanked, so what remains is judged as bd's. Offsets
/// are kept.
pub(crate) fn without_doors(line: &str) -> String {
    machine_door()
        .replace_all(line, |c: &regex::Captures<'_>| " ".repeat(c[0].len()))
        .into_owned()
}

/// Whether the argument vector that `m` (a close or reopen match in `line`) sits in is gh's. A
/// bracketed vector speaks for itself; a `.arg(` chain is judged with its whole statement.
pub(crate) fn is_gh(line: &str, m: &regex::Match<'_>) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    let names = R.get_or_init(|| Regex::new(r#""(?:pr|issue|run)""#).unwrap());
    let vector = if m.as_str().starts_with('[') {
        let end = line[m.start()..]
            .find(']')
            .map_or(line.len(), |p| m.start() + p);
        &line[m.start()..end]
    } else {
        line
    };
    names.is_match(vector)
}

/// The machine, this analyser, and the doors: `bd.rs`, and `content.rs`, the cockpit's
/// allowlisted passthrough, which names `close` only as a match pattern for its own check.
pub(crate) fn in_scope(rel: &str) -> bool {
    !(rel.starts_with("lifecycle/")
        || rel.starts_with("lifecycle-guard/")
        || rel == "spira-lc/src/bd.rs"
        || rel == "spira-lc/src/content.rs"
        || rel == "spira-store/src/lifecycle_row.rs")
}

pub fn scan_rust(files: &[PathBuf], root: &Path) -> Vec<Finding> {
    let mut findings = Vec::new();
    for path in files {
        let rel = path
            .strip_prefix(root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/");
        if is_test_file(&rel) || !in_scope(&rel) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(path) else {
            continue;
        };
        findings.extend(scan_text(&rel, &text));
    }
    findings
}

/// A const or static list in which `close` follows another name, with no flag anywhere before
/// it, is a table of verb names, not an argument vector: only flags and their values ever
/// precede a bd verb.
fn is_verb_table(line: &str) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(r#"^(?:#\[[^\]]*\] )*(?:pub(?:\([a-z]+\))? )?(?:const|static) [A-Z0-9_]+:[^=]*=[^"]*(?:"[^"-][^"]*", )*"[a-z][^"]*", "close""#).unwrap()
    })
    .is_match(line)
}

/// `line` without the slice pattern that heads a match arm (`["close", id, ..] => …`): it
/// matches a verb and hands bd nothing.
fn without_slice_pattern(line: &str) -> String {
    match line.find("=>") {
        Some(arrow) if line.starts_with('[') => format!("{}{}", " ".repeat(arrow), &line[arrow..]),
        _ => line.to_string(),
    }
}

pub fn scan_text(rel: &str, text: &str) -> Vec<Finding> {
    let mut out = Vec::new();
    for line in logical::lines(&restore_short_literals(text, &mask_rust(text))) {
        if logical::opens_test_module(&line.text) {
            break;
        }
        if is_verb_table(&line.text) {
            continue;
        }
        let judged = without_doors(&without_slice_pattern(&line.text));
        let Some(m) = close_arg()
            .find_iter(&judged)
            .find(|m| !is_gh(&line.text, m))
        else {
            continue;
        };
        out.push(Finding {
            class: Class::BdCloseRust,
            file: rel.to_string(),
            line: line.source_line(m.start() + m.as_str().rfind("\"close\"").unwrap_or(0)),
            function: None,
            callee: Some("close".into()),
            detail: "bd close from Rust bypasses the lifecycle machine; close through `spira-lc close <id> --reason-file -`".into(),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(src: &str) -> Vec<usize> {
        scan_text("x/src/a.rs", src)
            .into_iter()
            .map(|f| f.line)
            .collect()
    }

    /// A bd close is still refused in every shape; the lifecycle machine's own doors — the
    /// lc-serve client's `call_stdin`, the content door, the spira-lc program — are not bd.
    #[test_id(tdn7rtg)]
    #[test]
    fn a_bd_close_is_refused_and_the_lifecycle_machine_is_not() {
        let bd = r#"fn a() { bdq(seam, &["close", id, "--reason", r]); }
fn b() { Command::NEW("bd").args(["-C", db, "close", id]); }
fn c() { cmd.arg("close"); }
fn d(lc: &LcClient) { lc.call_stdin(&["show", id], ""); bd(&["close", id]); }
"#
        // Spelled in the raw text, this would be a start of `bd` to spira-lint's deps-lint.
        .replace("NEW", "new");
        assert_eq!(lines(&bd), vec![1, 2, 3, 4]);
        let machine = r#"fn a(lc: &LcClient) { let r = lc.call_stdin(&["close", id, "--reason-file", "-", "--actor", "sift"], &reason)?; }
fn b(e: &Effects) { let r = super::lc(e).call_stdin(&["close", j.id.as_str(), "--reason-file", "-"], &j.text); }
fn c(e: &Effects) { answer(&client(e, ms), &["content", "close", &w.id, "--reason", &w.text]) }
fn d() { run("spira-lc", &["close", id, "--reason-file", "-"]); }
fn e(b: &Bead) { Request::store_call_with_body(&b.id, &["close", &b.id, "--reason-file", "-"], &text, 5); }
fn f() { Request::store_call("k", &["reopen", id], 5); }
"#;
        assert_eq!(
            lines(machine),
            Vec::<usize>::new(),
            "{:?}",
            scan_text("x/src/a.rs", machine)
        );
        assert!(
            without_doors(r#"x.call(&["close", id])"#).contains("close"),
            "only call_stdin is the client's"
        );
    }
}
