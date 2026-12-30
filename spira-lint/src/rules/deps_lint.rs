//! `deps-lint` — every program the tree starts is really there: in the release, in the tree's own
//! spira-env, or in the test image.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::OnceLock;

use regex::Regex;

use spira_config::toolbox::kept_lint_answers;
use system_paths::boxed::KEPT_ANSWERS_ENV;

use crate::deps_sources::{Real, Run, Sources};
use crate::{direct_child, Entry, Finding, LintError, Rule, Tree};

pub struct DepsLint {
    run: Box<Run>,
    kept: Option<PathBuf>,
    kept_only: bool,
}

const NAME: &str = "deps-lint";

fn cv_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"command\s+-v\s+([a-z][a-z0-9_.-]*[a-z0-9_-])").expect("static regex")
    })
}

fn rust_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"Command::new\("([a-z][a-z0-9_-]+)"\)"#).expect("static regex"))
}

/// Programs probed with `command -v` in shell text: (line, program). Comment lines are
/// skipped, and so is a probe that sits inside an open quote on its line (odd count of `"`
/// or `'` before it) — a message naming the idiom, not a probe.
pub fn shell_probes(text: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        if line.trim_start().starts_with('#') {
            continue;
        }
        for c in cv_re().captures_iter(line) {
            let before = &line[..c.get(0).unwrap().start()];
            if before.matches('"').count() % 2 == 1 || before.matches('\'').count() % 2 == 1 {
                continue;
            }
            // A spira/ script (`<x>.sh`, `<x>.py`) is the release's own, found on the
            // launcher's PATH (sp-gypjk) — not an external program to declare.
            if c[1].ends_with(".sh") || c[1].ends_with(".py") {
                continue;
            }
            out.push((i + 1, c[1].to_string()));
        }
    }
    out
}

/// Programs spawned by a literal `Command::new("…")` in Rust text: (line, program).
pub fn rust_spawns(text: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        for c in rust_re().captures_iter(line) {
            out.push((i + 1, c[1].to_string()));
        }
    }
    out
}

impl Rule for DepsLint {
    fn name(&self) -> &'static str {
        NAME
    }

    /// `spira/*.sh` directly in spira/, and every `*.rs`.
    fn applies_to(&self, e: &Entry) -> bool {
        e.path.ends_with(".rs")
            || direct_child(&e.path, "spira").is_some_and(|b| b.ends_with(".sh"))
    }

    fn check(&self, tree: &Tree) -> Result<Vec<Finding>, LintError> {
        let mut hits = Vec::new();
        for e in crate::scope(tree, self)? {
            let Some(c) = tree.content(e) else { continue };
            let text = String::from_utf8_lossy(c);
            let (kind, found) = if e.path.ends_with(".rs") {
                ("Command::new", rust_spawns(&text))
            } else {
                ("command -v", shell_probes(&text))
            };
            hits.extend(
                found
                    .into_iter()
                    .map(|(line, prog)| (e.path.clone(), line, kind, prog)),
            );
        }
        let wanted: BTreeSet<String> = hits.iter().map(|h| h.3.clone()).collect();
        let sources = Sources::new(tree, &*self.run, self.kept.as_deref(), self.kept_only);
        let missing = sources.missing(wanted)?;
        Ok(hits
            .into_iter()
            .filter(|h| missing.contains(&h.3))
            .map(|(path, line, kind, prog)| Finding {
                rule: NAME,
                path,
                line: Some(line),
                message: format!(
                    "{prog}: {kind} of a program that is not in the release, spira-env or the test image"
                ),
            })
            .collect())
    }

    fn hint(&self) -> &'static str {
        "Add the program's package to spira-env in flake.nix, or, if it is the system's to supply, to the apt packages of spira/testenv/Containerfile."
    }
}

pub fn rules() -> Vec<Box<dyn crate::Rule>> {
    let handed = std::env::var_os(KEPT_ANSWERS_ENV).filter(|v| !v.is_empty());
    vec![Box::new(DepsLint {
        run: Box::new(Real::run),
        kept_only: handed.is_some(),
        kept: handed.map(PathBuf::from).or_else(kept_lint_answers),
    })]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deps_sources::Tool;
    use crate::testutil::TempDir;
    use std::sync::{Arc, Mutex};

    // Assembled so this source carries no literal spawn of a missing program.
    const PLANT: &str = concat!("spira-no-such", "-prog-xyz");
    const TREE: [(&str, &str); 7] = [
        ("Cargo.toml", "[workspace]\nmembers = [\"own\"]\n"),
        ("own/Cargo.toml", "[package]\nname = \"ours\"\n"),
        ("own/src/main.rs", ""),
        ("flake.nix", "{ }\n"),
        ("flake.lock", "{}\n"),
        ("rust-toolchain.toml", "[toolchain]\nchannel = \"9.9.9\"\n"),
        (crate::deps_sources::CONTAINERFILE, "FROM x AS system\n"),
    ];

    /// A host of one system whose spira-env holds `envtool`, whose image holds `imgtool` and whose
    /// other system adds `fartool`. A call naming `broken` fails.
    fn fake(t: &TempDir, broken: &'static str, calls: Arc<Mutex<Vec<String>>>) -> Box<Run> {
        t.write("env/bin/envtool", "");
        let env = t.path().join("env").display().to_string();
        let here = crate::deps_sources::system();
        Box::new(move |tool: Tool, args: &[String]| {
            let line = args.join(" ");
            calls.lock().unwrap().push(format!("{tool:?} {line}"));
            if !broken.is_empty() && line.contains(broken) {
                return Err("boom".into());
            }
            Ok(match tool {
                Tool::Engine if line.starts_with("build") => "sha256:abc\n".into(),
                Tool::Engine => "imgtool\nsh\n".into(),
                Tool::Nix if line.contains("attrNames") => format!("[\"{here}\",\"other\"]"),
                Tool::Nix if line.contains(" build ") => format!("{env}\n"),
                Tool::Nix if line.contains("#packages.other.") => {
                    r#"[{"name":"a","out":"s/a"},{"name":"far","out":"s/far"}]"#.into()
                }
                Tool::Nix if line.contains(".paths") => r#"[{"name":"a","out":"s/a"}]"#.into(),
                Tool::Nix if line.contains("substituters") => "https://cache.invalid\n".into(),
                Tool::Nix if line.ends_with("s/far/bin") => {
                    r#"{"entries":{"fartool":{}},"type":"directory"}"#.into()
                }
                _ => return Err(format!("unexpected call: {line}")),
            })
        })
    }

    fn check(t: &TempDir, run: Box<Run>, file: &str, text: &str) -> Result<Vec<String>, LintError> {
        judge(t, run, None, &[], file, text)
    }

    /// `check`, keeping answers in `kept` and with `changed` written over the fixture.
    fn judge(
        t: &TempDir,
        run: Box<Run>,
        kept: Option<PathBuf>,
        changed: &[(&str, &str)],
        file: &str,
        text: &str,
    ) -> Result<Vec<String>, LintError> {
        for (p, body) in TREE.iter().chain(changed) {
            t.write(p, body);
        }
        t.write(file, text);
        t.write("spira/in-scope.sh", "true\n");
        let paths = TREE.iter().map(|f| f.0).chain(["spira/in-scope.sh", file]);
        let tree = Tree::from_paths(t.path(), paths, std::iter::empty::<&str>());
        DepsLint {
            run,
            kept,
            kept_only: false,
        }
        .check(&tree)
        .map(|v| v.iter().map(|f| f.to_string()).collect())
    }

    fn spawns(progs: &[&str]) -> String {
        progs
            .iter()
            .map(|p| format!("std::process::Command::new(\"{p}\");\n"))
            .collect()
    }

    #[test_id(tiawsuf)]
    #[test]
    fn a_program_in_none_of_the_three_is_refused_by_name() {
        let t = TempDir::new("deps-rs");
        let text = spawns(&["ours", "envtool", "imgtool", "fartool", PLANT]);
        let run = fake(&t, "", Arc::default());
        let got = check(&t, run, "src/main.rs", &text).unwrap();
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(
            got[0].starts_with(&format!("deps-lint: src/main.rs:5: {PLANT}:")),
            "{got:?}"
        );
    }

    #[test_id(tqb9x3z)]
    #[test]
    fn a_shell_probe_is_judged_the_same_way() {
        let t = TempDir::new("deps-sh");
        let text = format!("command -v {PLANT}\ncommand -v imgtool\n");
        let run = fake(&t, "", Arc::default());
        let got = check(&t, run, "spira/planted.sh", &text).unwrap();
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(
            got[0].starts_with(&format!("deps-lint: spira/planted.sh:1: {PLANT}:")),
            "{got:?}"
        );
    }

    #[test_id(tqrkq1d)]
    #[test]
    fn the_other_systems_are_read_only_for_what_is_still_missing() {
        let t = TempDir::new("deps-far");
        let calls = Arc::new(Mutex::new(Vec::new()));
        let run = fake(&t, "", calls.clone());
        let text = spawns(&["envtool", "imgtool"]);
        assert!(check(&t, run, "src/main.rs", &text).unwrap().is_empty());
        let calls = calls.lock().unwrap();
        assert!(
            !calls.iter().any(|c| c.contains("#packages.other.")),
            "{calls:?}"
        );
        assert!(
            calls
                .iter()
                .any(|c| c.contains("--build-arg RUST_VERSION=9.9.9")),
            "{calls:?}"
        );
    }

    #[test_id(tj1ig7l)]
    #[test]
    fn an_environment_or_image_that_cannot_be_read_is_never_clean() {
        let t = TempDir::new("deps-none");
        for (broken, said) in [
            (" build --no-link", "spira-env"),
            ("build -q", "the test image"),
            ("run --rm", "the test image"),
            ("attrNames", "the flake's other systems"),
            ("s/far/bin", "the flake's other systems"),
        ] {
            let run = fake(&t, broken, Arc::default());
            let got = check(&t, run, "src/main.rs", &spawns(&[PLANT]));
            let Err(LintError::Refused(why)) = got else {
                panic!("{broken}: {got:?}");
            };
            assert!(why.contains(&format!("cannot read {said}")), "{why}");
        }
    }

    #[test_id(tgqmyxl)]
    #[test]
    fn a_source_is_read_again_only_when_its_inputs_or_its_kept_answer_change() {
        let t = TempDir::new("deps-kept");
        let kept = t.path().join("kept");
        let text = spawns(&["envtool", "imgtool", "fartool", PLANT]);
        let read = |changed: &[(&str, &str)], broken: &'static str| {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let run = fake(&t, broken, calls.clone());
            let kept = Some(kept.clone());
            let got = judge(&t, run, kept, changed, "src/main.rs", &text);
            let calls = calls.lock().unwrap().clone();
            (got, calls)
        };
        let (first, calls) = read(&[], "");
        assert_eq!(first.as_ref().unwrap().len(), 1, "{first:?}");
        assert!(!calls.is_empty());

        let (again, calls) = read(&[], "");
        assert_eq!(again.unwrap(), first.unwrap());
        assert!(calls.is_empty(), "{calls:?}");

        let (_, calls) = read(&[(crate::deps_sources::CONTAINERFILE, "FROM y\n")], "");
        assert!(!calls.is_empty());
        assert!(calls.iter().all(|c| c.starts_with("Engine")), "{calls:?}");

        for answer in std::fs::read_dir(&kept).unwrap() {
            std::fs::write(answer.unwrap().path(), "[\"cut").unwrap();
        }
        let (got, calls) = read(&[], "build -q");
        assert!(matches!(got, Err(LintError::Refused(_))), "{got:?}");
        assert!(calls.iter().any(|c| c.contains(" build ")), "{calls:?}");
    }

    #[test_id(tkw3n8d)]
    #[test]
    fn from_kept_answers_alone_a_rule_is_judged_or_not_run_and_reads_no_source() {
        let t = TempDir::new("deps-only");
        let kept = t.path().join("kept");
        let text = spawns(&["envtool", "imgtool", "fartool", PLANT]);
        let run = fake(&t, "", Arc::default());
        judge(&t, run, Some(kept.clone()), &[], "src/main.rs", &text).unwrap();

        let calls = Arc::new(Mutex::new(Vec::new()));
        let only = |changed: &[(&str, &str)]| {
            for (p, body) in TREE.iter().chain(changed) {
                t.write(p, body);
            }
            let paths = TREE.iter().map(|f| f.0).chain(["src/main.rs"]);
            let tree = Tree::from_paths(t.path(), paths, std::iter::empty::<&str>());
            DepsLint {
                run: fake(&t, "", calls.clone()),
                kept: Some(kept.clone()),
                kept_only: true,
            }
            .check(&tree)
        };
        let judged = only(&[]).unwrap();
        assert_eq!(judged.len(), 1, "{judged:?}");
        assert!(judged[0].message.starts_with(PLANT), "{judged:?}");
        for input in [
            "flake.nix",
            "flake.lock",
            crate::deps_sources::CONTAINERFILE,
            "rust-toolchain.toml",
        ] {
            let Err(LintError::NotHere(why)) = only(&[(input, "\n")]) else {
                panic!("{input}");
            };
            assert!(why.contains("no answer is kept"), "{why}");
        }
        assert!(calls.lock().unwrap().is_empty());
    }

    #[test_id(twvnly7)]
    #[test]
    fn nested_shell_is_out_of_scope() {
        let t = TempDir::new("deps-nest");
        let run = fake(&t, "", Arc::default());
        let text = format!("command -v {PLANT}\n");
        assert!(check(&t, run, "spira/hooks/x.sh", &text)
            .unwrap()
            .is_empty());
    }

    #[test_id(tvnw1lq)]
    #[test]
    fn a_spira_script_probe_is_not_an_external_program() {
        assert!(shell_probes(
            "if command -v land-build-ensure.sh >/dev/null; then :; fi\ncommand -v x.py\n"
        )
        .is_empty());
        assert_eq!(
            shell_probes("command -v spira-config >/dev/null\n"),
            vec![(1, "spira-config".to_string())]
        );
    }

    #[test_id(tqt1cqr)]
    #[test]
    fn comments_and_quoted_probes_are_not_probes() {
        let text = format!("# command -v {PLANT}\necho \"try command -v {PLANT}\"\n");
        assert!(shell_probes(&text).is_empty());
        assert_eq!(
            shell_probes(&format!("x && command -v {PLANT}\n")),
            vec![(1, PLANT.to_string())]
        );
    }
}
