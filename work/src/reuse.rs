//! A repeat run of a `cargo clippy --fix` row. `cargo clippy --fix` rebuilds every package it is
//! given, so a repeat run judges without it, replaying cargo's cached findings, and applies
//! clippy's machine-applicable suggestions itself.

use serde_json::Value;
use std::collections::BTreeMap;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::process::Output;

const FIX_FLAGS: [&str; 3] = ["--fix", "--allow-dirty", "--allow-staged"];
/// Cargo renders the diagnostics itself and reports only what was built.
const BUILT: &str = "--message-format=json-render-diagnostics";
/// Cargo reports the diagnostics too, with their suggestions. It then renders none and denies no
/// warning, so no verdict is read from such a run.
const SUGGESTED: &str = "--message-format=json";
/// A fix can uncover another; a suggestion still there after this many passes stays a finding.
const PASSES: usize = 4;

pub fn applies(argv: &[String]) -> bool {
    let has = |w: &str| argv.iter().any(|a| a == w);
    argv.first().is_some_and(|p| p == "cargo") && has("clippy") && has("--fix")
}

fn split(argv: &[String]) -> (Vec<String>, Vec<String>) {
    let at = argv.iter().position(|a| a == "--").unwrap_or(argv.len());
    (argv[..at].to_vec(), argv[at..].to_vec())
}

/// The row as declared, also reporting what it compiled.
pub fn fixing(argv: &[String]) -> Vec<String> {
    let (mut head, tail) = split(argv);
    head.push(BUILT.into());
    head.extend(tail);
    head
}

/// The row without its fixing. `--no-deps` is what `--fix` itself passes clippy: without it every
/// unit the declared run built would be built again.
pub fn judging(argv: &[String]) -> Vec<String> {
    let (mut head, mut tail) = split(argv);
    head.retain(|a| !FIX_FLAGS.contains(&a.as_str()));
    head.extend([BUILT.into(), "--keep-going".into()]);
    if tail.is_empty() {
        tail.push("--".into());
    }
    tail.push("--no-deps".into());
    head.extend(tail);
    head
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    start: usize,
    end: usize,
    text: String,
}

impl Edit {
    fn overlaps(&self, other: &Edit) -> bool {
        (self.start < other.end && other.start < self.end) || self.start == other.start
    }
}

fn messages(stdout: &str) -> impl Iterator<Item = Value> + '_ {
    stdout
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|m| m["reason"] == "compiler-message")
}

fn failed_to_compile(stdout: &str) -> bool {
    messages(stdout).any(|m| {
        m["message"]["level"]
            .as_str()
            .is_some_and(|l| l.starts_with("error"))
    })
}

/// The machine-applicable edits cargo's messages suggest to files of the `selected` packages, by
/// file. One diagnostic's suggestion is taken whole or not at all, and never over another's.
pub fn suggestions(stdout: &str, selected: &[String]) -> BTreeMap<String, Vec<Edit>> {
    let mut out: BTreeMap<String, Vec<Edit>> = BTreeMap::new();
    for m in messages(stdout) {
        let package = gate::units::package_name(m["package_id"].as_str().unwrap_or_default());
        if !selected.iter().any(|s| s == package) {
            continue;
        }
        let message = &m["message"];
        let children = message["children"].as_array().into_iter().flatten();
        for diagnostic in std::iter::once(message).chain(children) {
            let spans = diagnostic["spans"].as_array().into_iter().flatten();
            let solution: Vec<(String, Edit)> = spans
                .filter(|s| s["suggestion_applicability"] == "MachineApplicable")
                .filter(|s| s["expansion"].is_null())
                .filter_map(|s| {
                    let file = s["file_name"].as_str()?;
                    let inside = Path::new(file)
                        .components()
                        .all(|c| matches!(c, Component::Normal(_)));
                    let edit = Edit {
                        start: usize::try_from(s["byte_start"].as_u64()?).ok()?,
                        end: usize::try_from(s["byte_end"].as_u64()?).ok()?,
                        text: s["suggested_replacement"].as_str()?.to_string(),
                    };
                    inside.then(|| (file.to_string(), edit))
                })
                .collect();
            let clashes = solution.iter().any(|(file, e)| {
                out.get(file)
                    .is_some_and(|had| had.iter().any(|h| h != e && h.overlaps(e)))
            });
            if clashes {
                continue;
            }
            for (file, edit) in solution {
                let had = out.entry(file).or_default();
                if !had.contains(&edit) {
                    had.push(edit);
                }
            }
        }
    }
    out
}

/// `text` with `edits`, which do not overlap, applied; an edit outside the text is left out.
pub fn edited(text: &[u8], edits: &[Edit]) -> Vec<u8> {
    let mut out = text.to_vec();
    let mut edits = edits.to_vec();
    edits.sort_by_key(|e| std::cmp::Reverse(e.start));
    for e in edits {
        if e.start <= e.end && e.end <= out.len() {
            out.splice(e.start..e.end, e.text.bytes());
        }
    }
    out
}

/// `judged`'s argv asked for its suggestions: every unit is fresh by then, so it builds nothing.
fn suggesting(judged: &[String]) -> Vec<String> {
    judged
        .iter()
        .map(|a| match a.as_str() {
            BUILT => SUGGESTED.to_string(),
            _ => a.clone(),
        })
        .collect()
}

/// Judges the row and applies what is suggested until nothing is, answering the last judgement.
/// `cargo` runs one argv of the row. A pass that leaves a compiling tree not compiling is undone.
pub fn repeat(
    root: &Path,
    argv: &[String],
    selected: &[String],
    mut cargo: impl FnMut(&[String]) -> io::Result<Output>,
) -> io::Result<Output> {
    let argv = judging(argv);
    let ask = suggesting(&argv);
    let mut judged = cargo(&argv)?;
    let mut fixed = Vec::new();
    let mut said = String::new();
    for pass in 0..=PASSES {
        if crate::cut_at_budget(judged.status.code()) {
            break;
        }
        let asked = cargo(&ask)?;
        if crate::cut_at_budget(asked.status.code()) {
            return Ok(asked);
        }
        let stdout = String::from_utf8_lossy(&asked.stdout).into_owned();
        let found = suggestions(&stdout, selected);
        if found.is_empty() || pass == PASSES {
            break;
        }
        let mut before: Vec<(PathBuf, Vec<u8>)> = Vec::new();
        for (file, edits) in &found {
            let at = root.join(file);
            let text = std::fs::read(&at)?;
            std::fs::write(&at, edited(&text, edits))?;
            before.push((at, text));
        }
        let next = cargo(&argv)?;
        if !failed_to_compile(&stdout) && !next.status.success() {
            let after = cargo(&ask)?;
            if failed_to_compile(&String::from_utf8_lossy(&after.stdout)) {
                for (at, text) in before {
                    std::fs::write(at, text)?;
                }
                said = format!(
                    "work checks: the suggested fixes to {} did not compile and were undone\n",
                    found.keys().cloned().collect::<Vec<_>>().join(", ")
                );
                break;
            }
        }
        fixed.extend(found.into_keys());
        judged = next;
    }
    said.extend(fixed.iter().map(|f| format!("       Fixed {f}\n")));
    judged.stderr.extend_from_slice(said.as_bytes());
    Ok(judged)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;

    fn words(s: &str) -> Vec<String> {
        s.split(' ').map(String::from).collect()
    }

    #[test_id(tjku9oy)]
    #[test]
    fn the_judging_argv_drops_the_fixing_flags_and_passes_clippy_what_fixing_passes_it() {
        let declared = words("cargo clippy -p a --fix --allow-dirty --allow-staged -- -D x");
        assert_eq!(
            judging(&declared),
            words("cargo clippy -p a --message-format=json-render-diagnostics --keep-going -- -D x --no-deps")
        );
        assert!(applies(&declared));
        assert!(!applies(&words("cargo clippy -p a")));
    }

    fn span(file: &str, start: u64, end: u64, text: &str) -> Value {
        serde_json::json!({"file_name": file, "byte_start": start, "byte_end": end,
            "suggested_replacement": text, "suggestion_applicability": "MachineApplicable", "expansion": null})
    }

    fn message(package: &str, level: &str, spans: Vec<Value>) -> String {
        serde_json::json!({"reason": "compiler-message", "package_id": format!("path+file:///w/{package}#0.1.0"),
            "message": {"level": level, "spans": [], "children": [{"spans": spans}]}})
        .to_string()
    }

    #[test_id(t8v41wz)]
    #[test]
    fn a_suggestion_is_taken_once_and_only_for_a_selected_package_inside_the_tree() {
        let stream = [
            message("a", "warning", vec![span("a/x.rs", 0, 2, "z")]),
            message("a", "warning", vec![span("a/x.rs", 0, 2, "z")]),
            message("a", "warning", vec![span("a/x.rs", 1, 3, "other")]),
            message("b", "warning", vec![span("b/x.rs", 0, 1, "z")]),
            message("a", "warning", vec![span("../out.rs", 0, 1, "z")]),
        ]
        .join("\n");
        let got = suggestions(&stream, &["a".to_string()]);
        assert_eq!(got.keys().collect::<Vec<_>>(), ["a/x.rs"]);
        assert_eq!(edited(b"abcd", &got["a/x.rs"]), b"zcd");
    }

    #[test_id(tcxdfqq)]
    #[test]
    fn a_fix_that_stops_the_tree_compiling_is_undone_and_the_finding_stands() {
        let t = testkit::TempDir::new("reuse-undo");
        std::fs::write(t.path().join("x.rs"), "abcd").unwrap();
        let mut runs = 0;
        let got = repeat(
            t.path(),
            &words("cargo clippy --fix"),
            &["a".to_string()],
            |argv| {
                runs += 1;
                // Judge, ask, then judge and ask again over the edited file.
                assert_eq!(argv.contains(&SUGGESTED.to_string()), runs % 2 == 0);
                let level = if runs <= 2 { "warning" } else { "error" };
                Ok(Output {
                    status: std::process::ExitStatus::from_raw(101 << 8),
                    stdout: message("a", level, vec![span("x.rs", 0, 2, "z")]).into_bytes(),
                    stderr: Vec::new(),
                })
            },
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(t.path().join("x.rs")).unwrap(),
            "abcd"
        );
        assert!(String::from_utf8_lossy(&got.stderr).contains("undone"));
        assert_eq!(runs, 4);
    }
}
