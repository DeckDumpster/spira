//! The in-session fast tier: the checks the landing gate runs that need no host-wide
//! admission. The teardown runs it before a handoff; `dwarf fast-tier` runs the same code so
//! acceptance can exercise it on a release without a model session.

use std::path::Path;

use spira_config::rebase_check::{merge_onto, Merge};

use crate::ports::{Exec, Git};

fn run_git(git: &dyn Git, repo: &Path, args: &[&str]) -> (i32, String) {
    let o = git.git(repo, args);
    (o.code, o.text())
}

/// The fast tier's commands, in order. The lint is the gate's own step with the gate's inputs
/// (`gate lint-run`), which charges the branch only what the base does not already carry. The build fence gets the base through
/// SPIRA_GATE_BASE, and the caller's `handed` numbers (`spira_config::shares`).
pub fn steps(
    base_fq: &str,
    bead: &str,
    handed: &[(String, String)],
) -> Vec<(&'static str, Vec<String>)> {
    let base = format!("SPIRA_GATE_BASE={base_fq}");
    let mut lint_args = git_env_unset();
    lint_args.push(base.clone());
    lint_args.extend(
        [
            "gate", "lint-run", "--tree", ".", "--base", base_fq, "--bead", bead,
        ]
        .map(String::from),
    );
    lint_args.extend(["--lint", "spira-lint"].map(String::from));
    vec![
        ("env", lint_args),
        (
            "env",
            git_env_unset()
                .into_iter()
                .chain(handed.iter().map(|(k, v)| format!("{k}={v}")))
                .chain([base, "bash".to_string(), "spira/build-fence.sh".to_string()])
                .collect(),
        ),
    ]
}

/// Both steps resolve git from the work tree's cwd, as the build does, never from a git
/// location the dwarf's own environment carries.
fn git_env_unset() -> Vec<String> {
    [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_PREFIX",
    ]
    .iter()
    .flat_map(|k| ["-u".to_string(), k.to_string()])
    .collect()
}

/// The lint step's exit for an input it could not get, or a root git says is no repository: not a
/// finding.
pub const LINT_PROBE_FAILED: i32 = 4;

/// A fast-tier red. `harness` marks a tool failure that says nothing about the work.
#[derive(Debug, PartialEq)]
pub struct Red {
    pub harness: bool,
    /// The signal that killed the step before it judged the branch.
    pub killed_by: Option<i32>,
    /// The fence ran and declared it could not judge the branch.
    pub could_not_run: bool,
    pub text: String,
}

/// Either step's exit for "this did not judge the tree"; `gate::engine::NOVERDICT` is the same
/// value (dwarf does not depend on gate).
pub const FENCE_COULD_NOT_RUN: i32 = 75;

/// The signal behind a `128+sig` exit, for the signals a stopped unit delivers.
fn killing_signal(rc: i32) -> Option<i32> {
    (129..=159).contains(&rc).then(|| rc - 128)
}

fn signal_name(sig: i32) -> String {
    match sig {
        1 => "SIGHUP".into(),
        2 => "SIGINT".into(),
        9 => "SIGKILL".into(),
        15 => "SIGTERM".into(),
        n => format!("signal {n}"),
    }
}

/// A step killed by a signal never judged the branch: certification builds the tree in full.
pub fn certify_anyway(red: &Red) -> bool {
    red.killed_by.is_some() || red.could_not_run
}

/// The first red, with its text: a rebase conflict of `branch` against `base_fq`, then (where
/// the tree carries the build fence) spira-lint and the fence. `strict` makes an absent tool
/// (127) red; otherwise it is skipped.
#[allow(clippy::too_many_arguments)]
pub fn red(
    git: &dyn Git,
    exec: &dyn Exec,
    repo: &Path,
    work: &Path,
    branch: &str,
    base_fq: &str,
    bead: &str,
    strict: bool,
    handed: &[(String, String)],
) -> Option<Red> {
    let head = git.git(work, &["rev-parse", "HEAD"]);
    let tip = if head.success() && !head.stdout.trim().is_empty() {
        head.stdout.trim().to_string()
    } else {
        branch.to_string()
    };
    if let Merge::Conflict { text, .. } = merge_onto(&|a| run_git(git, repo, a), base_fq, &tip) {
        return Some(Red {
            harness: false,
            killed_by: None,
            could_not_run: false,
            text: format!("{branch} does not rebase onto {base_fq} cleanly:\n{text}"),
        });
    }
    if !work.join("spira/build-fence.sh").is_file() {
        return strict.then(|| Red {
            harness: false,
            killed_by: None,
            could_not_run: false,
            text: format!(
                "{} carries no spira/build-fence.sh — there is no fast tier to run",
                work.display()
            ),
        });
    }
    for (prog, args) in steps(base_fq, bead, handed) {
        let o = exec.exec(prog, &args, None, Some(work));
        if o.code != 0 && (o.code != 127 || strict) {
            let name = if args.iter().any(|a| a == "spira/build-fence.sh") {
                "spira/build-fence.sh"
            } else {
                "spira-lint"
            };
            if let Some(sig) = killing_signal(o.code) {
                return Some(Red {
                    harness: true,
                    killed_by: Some(sig),
                    could_not_run: false,
                    text: format!(
                        "{name} killed by {} (rc={}) before it judged the branch:\n{}{}",
                        signal_name(sig),
                        o.code,
                        o.stdout,
                        o.stderr
                    ),
                });
            }
            if o.code == FENCE_COULD_NOT_RUN {
                let why = o
                    .stderr
                    .lines()
                    .rev()
                    .find_map(|l| l.strip_prefix("build-fence: "))
                    .map_or(String::new(), |l| format!(" {l}"));
                return Some(Red {
                    harness: true,
                    killed_by: None,
                    could_not_run: true,
                    text: format!(
                        "{name} could not run (rc={}):{why}\n{}{}",
                        o.code, o.stdout, o.stderr
                    ),
                });
            }
            let harness = name == "spira-lint" && o.code == LINT_PROBE_FAILED;
            return Some(Red {
                harness,
                killed_by: None,
                could_not_run: false,
                text: format!("{name} failed (rc={}):\n{}{}", o.code, o.stdout, o.stderr),
            });
        }
    }
    None
}

/// The recorded digest if it still describes this branch, else empty: a red judged a tip that
/// is no longer HEAD, or carries no tip, is dropped; a rebase conflict is re-checked against
/// the base as it stands, by tip sha so no other ref can answer for the branch.
pub fn current_digest(
    git: &dyn Git,
    repo: &Path,
    work: &Path,
    base_fq: &str,
    recorded: &str,
) -> String {
    let (digest, judged) = split_tip(recorded);
    let head = git.git(work, &["rev-parse", "HEAD"]);
    let tip = head.stdout.trim();
    if !head.success() || tip.is_empty() || judged != Some(tip) {
        return String::new();
    }
    if digest.contains(" does not rebase onto ")
        && !matches!(
            merge_onto(&|a| run_git(git, repo, a), base_fq, tip),
            Merge::Conflict { .. }
        )
    {
        return String::new();
    }
    digest.to_string()
}

/// The paths a rebase-conflict red names; empty for any other red.
pub fn conflict_paths(red: &str) -> Vec<String> {
    if !red.contains(" does not rebase onto ") {
        return Vec::new();
    }
    spira_config::rebase_check::conflict_paths(red)
}

/// The reopen cause of a handoff refused for a conflict with an unlanded blocker; its name
/// carries "conflict", which the attempt census reads as a rebase return, never charged.
pub const BLOCKER_CONFLICT_CAUSE: &str = "blocker-conflict";
pub const DIGEST_MAX_LINES: usize = 60;

/// The lines of a red that say what to fix: the failing step, compiler errors with their
/// `-->` locations, and a rebase conflict's paths. Warnings and the rest are dropped.
pub fn digest(red: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    let mut in_error = false;
    let mut in_cause = false;
    for (i, line) in red.lines().enumerate() {
        let t = line.trim_start();
        let cause_line = i > 0
            && (line.trim() == "Caused by:" || (in_cause && !t.is_empty() && t.len() < line.len()));
        in_cause = cause_line;
        let keep = if cause_line {
            true
        } else if i == 0 {
            in_error = false;
            true
        } else if t.starts_with("error") || t.contains("CONFLICT") {
            in_error = true;
            true
        } else if t.starts_with("warning") {
            in_error = false;
            false
        } else if t.starts_with("-->") {
            in_error
        } else {
            false
        };
        if keep {
            out.push(line);
        }
    }
    if out.len() <= 1 {
        out = red.lines().collect();
    }
    out.truncate(DIGEST_MAX_LINES);
    out.join("\n")
}

const TIP_PREFIX: &str = "\ntip: ";

/// A digest as recorded on the bead: the tip it judged, so a resubmit of that tip is recognised.
pub fn with_tip(digest: &str, tip: &str) -> String {
    format!("{digest}{TIP_PREFIX}{tip}")
}

/// The tip a recorded digest judged, and the digest without it.
pub fn split_tip(recorded: &str) -> (&str, Option<&str>) {
    match recorded.rsplit_once(TIP_PREFIX) {
        Some((d, t)) if !t.contains('\n') && !t.is_empty() => (d, Some(t.trim())),
        _ => (recorded, None),
    }
}

/// Whether a digest is a spira-lint red, which `cargo check` does not reproduce.
pub fn names_lint(digest: &str) -> bool {
    digest.starts_with("spira-lint failed")
}

/// Whether a digest names a compile error, which `cargo check` would reproduce.
pub fn names_compile_error(digest: &str) -> bool {
    digest.lines().any(|l| {
        l.trim_start().starts_with("error[E")
            || l.trim_start().starts_with("error:")
                && !l.contains("aborting")
                && !l.contains("could not compile")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::Out;
    use std::path::PathBuf;
    use std::sync::Mutex;

    struct G(i32);
    impl Git for G {
        fn git(&self, _: &Path, _: &[&str]) -> Out {
            Out {
                code: self.0,
                stdout: "CONFLICT".into(),
                stderr: String::new(),
            }
        }
    }

    struct E(i32, Mutex<Vec<Vec<String>>>);
    impl Exec for E {
        fn exec(&self, _: &str, args: &[String], _: Option<Vec<u8>>, _: Option<&Path>) -> Out {
            self.1.lock().unwrap().push(args.to_vec());
            Out {
                code: self.0,
                stdout: String::new(),
                stderr: "boom".into(),
            }
        }
    }

    struct Steps(i32, i32, &'static str);
    impl Exec for Steps {
        fn exec(&self, _: &str, args: &[String], _: Option<Vec<u8>>, _: Option<&Path>) -> Out {
            if args.iter().any(|a| a == "spira/build-fence.sh") {
                Out {
                    code: self.1,
                    stdout: String::new(),
                    stderr: self.2.into(),
                }
            } else {
                Out {
                    code: self.0,
                    stdout: String::new(),
                    stderr: String::new(),
                }
            }
        }
    }

    fn fence_red(lint: i32, fence: i32, stderr: &'static str) -> Red {
        let w = tree("steps", true);
        red(
            &G(0),
            &Steps(lint, fence, stderr),
            &w.join("."),
            &w.join("."),
            "b",
            "base",
            "sp-a",
            false,
            &[],
        )
        .unwrap()
    }

    #[test_id(twxisdv)]
    #[test]
    fn a_fence_killed_by_sigterm_with_no_output_is_a_harness_red_naming_the_signal() {
        let r = fence_red(0, 143, "build-fence: cargo check -p dwarf\n");
        assert!(
            r.harness && r.killed_by == Some(15) && certify_anyway(&r),
            "{r:?}"
        );
        assert!(
            r.text
                .starts_with("spira/build-fence.sh killed by SIGTERM (rc=143)"),
            "{r:?}"
        );
    }

    #[test_id(t9unhgp)]
    #[test]
    fn a_fence_that_could_not_run_is_a_harness_red_handed_to_certification() {
        let r = fence_red(0, 75, "error: could not compile `sift` (lib)\n\nCaused by:\n  process didn't exit successfully: `sccache rustc --crate-name sift …` (signal: 9, SIGKILL: kill)\n");
        assert!(certify_anyway(&r) && r.harness, "{r:?}");
        assert!(
            r.text
                .starts_with("spira/build-fence.sh could not run (rc=75)"),
            "{r:?}"
        );
    }

    #[test_id(triph3i)]
    #[test]
    fn a_fence_compile_failure_is_a_branch_red() {
        for rc in [1, 101] {
            let r = fence_red(
                0,
                rc,
                "error[E0432]: unresolved import\n  --> src/a.rs:3:5\n",
            );
            assert!(
                !r.harness && r.killed_by.is_none() && !certify_anyway(&r),
                "{r:?}"
            );
            assert!(names_compile_error(&digest(&r.text)));
        }
    }

    /// Runs the real build fence with a cargo that fails on one compiler error.
    struct RealFence(PathBuf);
    impl Exec for RealFence {
        fn exec(
            &self,
            prog: &str,
            args: &[String],
            _: Option<Vec<u8>>,
            work: Option<&Path>,
        ) -> Out {
            if !args.iter().any(|a| a == "spira/build-fence.sh") {
                return Out::ok("");
            }
            let o = std::process::Command::new(prog)
                .args(args)
                .current_dir(work.unwrap())
                .env_clear()
                .env("PATH", system_paths::SYSTEM_PATH_MIN)
                .env("CARGO", self.0.join("cargo"))
                .env("CARGO_TARGET_DIR", self.0.join("target"))
                .env("SPIRA_GATE_FILES", self.0.join("files"))
                .output()
                .unwrap();
            Out {
                code: o.status.code().unwrap_or(-1),
                stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
            }
        }
    }

    #[test_id(tjpokze)]
    #[test]
    fn a_compile_that_lost_a_file_of_its_build_folder_is_no_red_and_the_branchs_own_error_is() {
        let w = tree("lost-file", false);
        let root = spira_config::resolve::checkout_root_for_process().unwrap();
        std::fs::copy(
            root.join("spira/build-fence.sh"),
            w.join("spira/build-fence.sh"),
        )
        .unwrap();
        std::fs::write(w.join("files"), "c/src/lib.rs\n").unwrap();
        let lib = w.join("target/debug/deps/libx-00000000000000bb.rmeta");
        let judged = |message: String| {
            let line = serde_json::json!({
                "reason": "compiler-message",
                "message": {"level": "error", "message": message, "rendered": message, "children": []},
            });
            let script = serde_json::json!({
                "reason": "build-script-executed",
                "out_dir": w.join("target/debug/build/c-00000000000000aa/out"),
            });
            testkit::write_exe(
                w.join("cargo"),
                &format!("#!/bin/sh\ncat <<'EOF'\n{script}\n{line}\nEOF\nexit 101\n"),
            );
            red(
                &G(0),
                &RealFence(w.to_path_buf()),
                &w.join("."),
                &w.join("."),
                "b",
                "base",
                "sp-a",
                false,
                &[("CARGO_BUILD_JOBS".to_string(), "1".to_string())],
            )
            .unwrap()
        };
        let missing = format!("extern location for x does not exist: {}", lib.display());
        let lost = judged(missing.clone());
        assert!(certify_anyway(&lost), "{lost:?}");
        assert!(
            lost.text.lines().next().unwrap().contains(&format!(
                "{} is missing from the build folder",
                lib.display()
            )),
            "{lost:?}"
        );
        let never_generated = w.join("target/debug/build/c-00000000000000aa/out/gen.rs");
        for message in [
            "unresolved import `nope`".to_string(),
            format!(
                "couldn't read `{}`: No such file or directory",
                never_generated.display()
            ),
        ] {
            let own = judged(message);
            assert!(!certify_anyway(&own) && !own.harness, "{own:?}");
        }
        std::fs::create_dir_all(lib.parent().unwrap()).unwrap();
        std::fs::write(&lib, "").unwrap();
        let there = judged(missing);
        assert!(!certify_anyway(&there), "{there:?}");
    }

    #[test_id(t90s6ng)]
    #[test]
    fn a_lint_killed_by_a_signal_is_harness_too() {
        let r = fence_red(137, 0, "");
        assert_eq!(r.killed_by, Some(9));
        assert!(r.harness && r.text.contains("SIGKILL"), "{r:?}");
    }

    fn tree(name: &str, with_fence: bool) -> testkit::TempDir {
        let d = testkit::TempDir::new(name);
        std::fs::create_dir_all(d.join("spira")).unwrap();
        if with_fence {
            std::fs::write(d.join("spira/build-fence.sh"), "").unwrap();
        }
        d
    }

    #[test_id(t955k19)]
    #[test]
    fn spira_lint_and_the_build_fence_both_run_against_the_branch_base() {
        let handed = [("CARGO_BUILD_JOBS".to_string(), "5".to_string())];
        let steps = steps("refs/heads/local/main", "sp-a", &handed);
        assert!(steps[1].1.contains(&"CARGO_BUILD_JOBS=5".to_string()));
        assert_eq!(steps.len(), 2);
        for (prog, args) in &steps {
            assert_eq!(*prog, "env");
            assert!(
                args.contains(&"SPIRA_GATE_BASE=refs/heads/local/main".to_string()),
                "{args:?}"
            );
            assert!(args.windows(2).any(|w| w == ["-u", "GIT_DIR"]), "{args:?}");
        }
        assert_eq!(
            steps[0].1[steps[0].1.len() - 10..],
            [
                "gate",
                "lint-run",
                "--tree",
                ".",
                "--base",
                "refs/heads/local/main",
                "--bead",
                "sp-a",
                "--lint",
                "spira-lint"
            ]
            .map(String::from)
        );
        assert_eq!(
            steps[1].1[steps[1].1.len() - 2..],
            ["bash".to_string(), "spira/build-fence.sh".to_string()]
        );
    }

    #[test_id(t84biog)]
    #[test]
    fn a_branch_changing_a_lint_rule_and_a_registry_key_lints_with_the_released_spira_lint() {
        let w = tree("registry", true);
        let e = E(0, Mutex::new(vec![]));
        assert_eq!(
            red(
                &G(0),
                &e,
                &w.join("."),
                &w.join("."),
                "b",
                "base",
                "sp-a",
                true,
                &[],
            ),
            None
        );
        let lint = e.1.lock().unwrap()[0].clone();
        assert_eq!(
            lint[lint.len() - 2..],
            ["--lint", "spira-lint"].map(String::from)
        );
    }

    #[test_id(t73oa5l)]
    #[test]
    fn a_green_tier_runs_both_steps_and_is_not_red() {
        let w = tree("green", true);
        let e = E(0, Mutex::new(vec![]));
        assert_eq!(
            red(
                &G(0),
                &e,
                &w.join("."),
                &w.join("."),
                "b",
                "base",
                "sp-a",
                true,
                &[],
            ),
            None
        );
        assert_eq!(e.1.lock().unwrap().len(), 2);
    }

    #[test_id(tkskqbp)]
    #[test]
    fn a_failing_step_is_red_and_names_itself() {
        let w = tree("failing", true);
        let r = red(
            &G(0),
            &E(3, Mutex::new(vec![])),
            &w.join("."),
            &w.join("."),
            "b",
            "base",
            "sp-a",
            false,
            &[],
        )
        .unwrap();
        assert!(r.text.starts_with("spira-lint failed (rc=3)"), "{r:?}");
        assert!(!r.harness);
    }

    #[test_id(t1sgeuz)]
    #[test]
    fn a_lint_that_could_not_judge_the_tree_is_not_charged_to_the_branch() {
        let w = tree("nojudge", true);
        let r = red(
            &G(0),
            &E(FENCE_COULD_NOT_RUN, Mutex::new(vec![])),
            &w.join("."),
            &w.join("."),
            "b",
            "base",
            "sp-a",
            false,
            &[],
        )
        .unwrap();
        assert!(r.harness && r.could_not_run && certify_anyway(&r), "{r:?}");
        assert!(r.text.starts_with("spira-lint could not run"), "{r:?}");
    }

    #[test_id(trx8god)]
    #[test]
    fn a_lint_probe_failure_is_harness_and_a_finding_is_not() {
        let w = tree("probe", true);
        let r = red(
            &G(0),
            &E(LINT_PROBE_FAILED, Mutex::new(vec![])),
            &w.join("."),
            &w.join("."),
            "b",
            "base",
            "sp-a",
            false,
            &[],
        )
        .unwrap();
        assert!(r.harness, "{r:?}");
        assert!(
            r.text.contains("boom"),
            "stderr is recorded verbatim: {r:?}"
        );
        let r = red(
            &G(0),
            &E(1, Mutex::new(vec![])),
            &w.join("."),
            &w.join("."),
            "b",
            "base",
            "sp-a",
            false,
            &[],
        )
        .unwrap();
        assert!(!r.harness, "{r:?}");
    }

    #[test_id(tayxhgz)]
    #[test]
    fn a_rebase_conflict_is_red() {
        let w = tree("rebase", true);
        let r = red(
            &G(1),
            &E(0, Mutex::new(vec![])),
            &w.join("."),
            &w.join("."),
            "b",
            "base",
            "sp-a",
            false,
            &[],
        )
        .unwrap();
        assert!(
            r.text.contains("does not rebase onto base cleanly"),
            "{r:?}"
        );
    }

    #[test_id(teeqti8)]
    #[test]
    fn conflict_paths_are_read_from_conflict_lines_only() {
        let red = "b does not rebase onto base cleanly:\nAuto-merging x\nCONFLICT (content): Merge conflict in deploy/ci.sh\nCONFLICT (add/add): Merge conflict in a/__init__.py\nCONFLICT (modify/delete): gone.rs deleted in HEAD and modified in b.\n";
        assert_eq!(
            conflict_paths(red),
            ["deploy/ci.sh", "a/__init__.py", "gone.rs"]
        );
        assert!(
            conflict_paths("spira-lint failed (rc=1):\nCONFLICT (content): Merge conflict in x\n")
                .is_empty(),
            "a lint red is not a rebase conflict"
        );
    }

    #[test_id(tywc6jo)]
    #[test]
    fn an_absent_tool_is_skipped_unless_strict() {
        let w = tree("absent", true);
        assert_eq!(
            red(
                &G(0),
                &E(127, Mutex::new(vec![])),
                &w.join("."),
                &w.join("."),
                "b",
                "base",
                "sp-a",
                false,
                &[],
            ),
            None
        );
        assert!(red(
            &G(0),
            &E(127, Mutex::new(vec![])),
            &w.join("."),
            &w.join("."),
            "b",
            "base",
            "sp-a",
            true,
            &[],
        )
        .is_some());
    }

    #[test_id(tl5ep0a)]
    #[test]
    fn a_tree_without_the_fence_is_skipped_unless_strict() {
        let w = tree("nofence", false);
        let e = E(0, Mutex::new(vec![]));
        assert_eq!(
            red(
                &G(0),
                &e,
                &w.join("."),
                &w.join("."),
                "b",
                "base",
                "sp-a",
                false,
                &[],
            ),
            None
        );
        assert!(red(
            &G(0),
            &e,
            &w.join("."),
            &w.join("."),
            "b",
            "base",
            "sp-a",
            true,
            &[],
        )
        .unwrap()
        .text
        .contains("no fast tier"));
        assert!(e.1.lock().unwrap().is_empty());
    }

    #[test_id(tkq7k2w)]
    #[test]
    fn the_digest_keeps_two_errors_and_their_locations_out_of_fifty_warnings() {
        let mut red = String::from("spira/build-fence.sh failed (rc=101):\n");
        for i in 0..50 {
            red.push_str(&format!(
                "warning: unused variable `v{i}`\n  --> src/w{i}.rs:1:1\n   |\n1  | let v = 1;\n\n"
            ));
        }
        red.push_str("error[E0432]: unresolved import `crate::nope`\n  --> src/a.rs:3:5\n   |\n3  | use crate::nope;\n\nerror[E0063]: missing field `x`\n  --> src/b.rs:9:1\n");
        let d = digest(&red);
        assert!(!d.contains("warning") && !d.contains("src/w"), "{d}");
        assert_eq!(
            d.lines().collect::<Vec<_>>(),
            [
                "spira/build-fence.sh failed (rc=101):",
                "error[E0432]: unresolved import `crate::nope`",
                "  --> src/a.rs:3:5",
                "error[E0063]: missing field `x`",
                "  --> src/b.rs:9:1",
            ]
        );
        assert!(names_compile_error(&d));
    }

    #[test_id(tfjoyyj)]
    #[test]
    fn the_digest_keeps_cargos_caused_by_block_when_no_compiler_error_was_printed() {
        let red = "spira/build-fence.sh failed (rc=1):\nbuild-fence: cargo check FAILED (rc=101) — RED certification, not a suite failure\n   Compiling sift v0.1.0 (/w/sift)\nerror: could not compile `sift` (lib)\n\nCaused by:\n  process didn't exit successfully: `sccache rustc --crate-name sift …` (signal: 9, SIGKILL: kill)\n";
        let d = digest(red);
        assert!(
            d.contains("could not compile")
                && d.contains("(signal: 9, SIGKILL: kill)")
                && d.contains("Caused by:"),
            "{d}"
        );
        assert!(!d.contains("Compiling"), "{d}");
    }

    #[test_id(tgip07z)]
    #[test]
    fn a_rebase_conflict_digest_keeps_its_paths_and_is_capped() {
        let red = format!(
            "b does not rebase onto base cleanly:\n{}",
            (0..200)
                .map(|i| format!("CONFLICT (content): Merge conflict in f{i}.rs\n"))
                .collect::<String>()
        );
        let d = digest(&red);
        assert_eq!(d.lines().count(), DIGEST_MAX_LINES);
        assert!(d.contains("in f1.rs") && !names_compile_error(&d));
    }

    #[test_id(t0du1cj)]
    #[test]
    fn a_multi_line_lint_red_is_recorded_whole_and_the_tip_round_trips() {
        let red = "spira-lint failed (rc=1):\nrule-a: f.rs:3: bad thing\nrule-b: g.rs:9: other\n";
        let d = digest(red);
        assert_eq!(d.lines().count(), 3, "{d}");
        assert!(d.contains("g.rs:9") && names_lint(&d));
        let rec = with_tip(&d, "abc123");
        assert_eq!(split_tip(&rec), (d.as_str(), Some("abc123")));
        assert_eq!(split_tip(&d).1, None);
    }

    struct T(Vec<(&'static str, i32, &'static str)>);
    impl Git for T {
        fn git(&self, _: &Path, a: &[&str]) -> Out {
            let (_, code, out) = self
                .0
                .iter()
                .find(|(k, _, _)| a.contains(k))
                .copied()
                .unwrap_or(("", 0, ""));
            Out {
                code,
                stdout: out.into(),
                stderr: String::new(),
            }
        }
    }

    #[test_id(tby638t)]
    #[test]
    fn a_red_is_shown_only_for_the_tip_it_judged_and_a_conflict_only_while_it_holds() {
        let w = Path::new(".");
        let rec = with_tip(
            "b does not rebase onto base cleanly:\nCONFLICT (content): Merge conflict in x",
            "aaa",
        );
        let conflicting = T(vec![("rev-parse", 0, "aaa\n"), ("merge-tree", 1, "")]);
        assert!(current_digest(&conflicting, w, w, "base", &rec).contains("CONFLICT"));
        let clean = T(vec![("rev-parse", 0, "aaa\n"), ("merge-tree", 0, "")]);
        assert_eq!(
            current_digest(&clean, w, w, "base", &rec),
            "",
            "another branch's conflict does not stand for this one"
        );
        let moved = T(vec![("rev-parse", 0, "bbb\n"), ("merge-tree", 1, "")]);
        assert_eq!(current_digest(&moved, w, w, "base", &rec), "");
        assert_eq!(
            current_digest(&conflicting, w, w, "base", "no tip recorded"),
            ""
        );
    }

    #[test_id(twiwgyy)]
    #[test]
    fn the_rebase_check_judges_the_tip_sha_not_a_ref_name() {
        struct S(Mutex<Vec<Vec<String>>>);
        impl Git for S {
            fn git(&self, _: &Path, a: &[&str]) -> Out {
                self.0
                    .lock()
                    .unwrap()
                    .push(a.iter().map(|s| s.to_string()).collect());
                Out {
                    code: 0,
                    stdout: "abc123\n".into(),
                    stderr: String::new(),
                }
            }
        }
        let w = tree("sha", false);
        let g = S(Mutex::new(vec![]));
        red(
            &g,
            &E(0, Mutex::new(vec![])),
            &w.join("."),
            &w.join("."),
            "spira/b",
            "base",
            "sp-a",
            false,
            &[],
        );
        assert!(g
            .0
            .lock()
            .unwrap()
            .iter()
            .any(|c| c.contains(&"merge-tree".to_string()) && c.last().unwrap() == "abc123"));
    }
}
