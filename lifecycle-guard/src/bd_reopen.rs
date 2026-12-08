//! The Rust form of a bd reopen (sp-swh8b8): a `reopen` handed to bd as an argument vector,
//! or the claim-clearing `assign <id> ""`. A bead's return to rework is the machine's —
//! `spira-lc reopen <id> [cause] [actor]` records the event the row's own state implies — so
//! a reopen that only touches bd leaves the row where it was and the bead invisible to every
//! builder's ready set.
//!
//! The shell half is `direct-write` (shell.rs). Same shape as `bd_close.rs`: by logical line over
//! the masked source with short literals restored, a gh vector excluded, test code and the
//! machine's own door out of scope. A vector handed to the machine itself — `LcClient::call_stdin`,
//! or the `spira-lc`/`spira-claim` program by name — is not bd's (`bd_close::machine_door`).

use crate::bd_close::{in_scope, is_gh, without_doors};
use crate::bd_status::{is_test_file, mask_rust, restore_short_literals};
use crate::finding::{Class, Finding};
use crate::logical;
use regex::Regex;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

fn reopen_arg() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r#"(?:\[|\.args?\()\s*(?:[^\[\]();]*,\s*)?"reopen"(?:\.into\(\)|\.to_string\(\))?\s*[,\])]"#).unwrap())
}

fn clearing_assign() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r#""assign"\s*,[^;]*,\s*""\s*[,\])]"#).unwrap())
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

pub fn scan_text(rel: &str, text: &str) -> Vec<Finding> {
    let mut out = Vec::new();
    for line in logical::lines(&restore_short_literals(text, &mask_rust(text))) {
        let n = line.text.as_str();
        if logical::opens_test_module(n) {
            break;
        }
        // A const/static table is data, not a call: a list of fact kinds naming "reopen" hands
        // nothing to bd (law-a-matcher-reads-code-not-prose).
        let mut decl = n;
        while let Some((_, rest)) = decl.strip_prefix("#[").and_then(|a| a.split_once("] ")) {
            decl = rest;
        }
        if ["const ", "pub const ", "static ", "pub static "]
            .iter()
            .any(|p| decl.starts_with(p))
        {
            continue;
        }
        let judged = without_doors(n);
        let (callee, at) = if let Some(m) = reopen_arg().find_iter(&judged).find(|m| !is_gh(n, m)) {
            (
                "reopen",
                m.start() + m.as_str().rfind("\"reopen\"").unwrap_or(0),
            )
        } else if let Some(m) = clearing_assign().find(n) {
            ("assign", m.start())
        } else {
            continue;
        };
        out.push(Finding {
            class: Class::BdReopenRust,
            file: rel.to_string(),
            line: line.source_line(at),
            function: None,
            callee: Some(callee.into()),
            detail: "a bd reopen from Rust bypasses the lifecycle machine; reopen through `spira-lc reopen <id> [cause] [actor]`".into(),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(rel: &str, src: &str) -> Vec<usize> {
        scan_text(rel, src).into_iter().map(|f| f.line).collect()
    }

    #[test_id(t46remq)]
    #[test]
    fn gh_prose_a_claim_assign_the_door_and_tests_are_not_findings() {
        let src = r#"fn a() { gh.call(Some(repo), &["issue", "reopen", n]); }
fn b() { eprintln!("never run bd reopen by hand"); }
fn c() { match verb { "reopen" => 1, _ => 0 } }
fn d() { bd(&["assign", id, actor]); }
fn e() { Some(("reopen", "rebase-conflict")) }
pub const KINDS: &[&str] = &["claimed", "requeued", "reopen", "reclaimed"];
#[cfg(test)]
mod tests {
    fn t() { bd(&["reopen", "sp-1"]); }
}
"#;
        assert!(
            lines("x/src/a.rs", src).is_empty(),
            "{:?}",
            scan_text("x/src/a.rs", src)
        );
        let door = r#"fn r(id: &str) { run(&["reopen", id, cause]) }"#;
        assert!(!in_scope("spira-store/src/lifecycle_row.rs"));
        assert_eq!(lines("spira-claim/src/store.rs", door), vec![1]);
    }

    /// `spira-claim reopen` and the lc-serve client are the machine's reopen; bd's is refused.
    #[test_id(tzvcjdb)]
    #[test]
    fn a_bd_reopen_is_refused_and_the_machines_reopen_is_not() {
        let machine = r#"fn a() { match tool(REOPEN, "spira-claim", &["reopen", &leg.id, cause, &note], 5)? { _ => 0 } }
fn b(lc: &LcClient) { lc.call_stdin(&["reopen", id, cause], ""); }
"#;
        assert!(
            lines("x/src/a.rs", machine).is_empty(),
            "{:?}",
            scan_text("x/src/a.rs", machine)
        );
        let bd = r#"fn a() { tool(REOPEN, "bd", &["reopen", &leg.id], 5); }
fn b() { bdq(seam, &["reopen", id]); }
"#;
        assert_eq!(lines("x/src/a.rs", bd), vec![1, 2]);
    }
}
