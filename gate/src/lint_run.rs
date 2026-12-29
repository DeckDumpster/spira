//! `gate lint-run --tree <dir> --base <ref> [--bead <id>] [--lint <program>]`: the tree's own
//! spira-lint step, as written in its [`crate::def::PATH`], run before a submit with the inputs
//! the gate hands it. The step is never restated here, so a flag added to it reaches every caller.
//!
//! A red run is run again on the commit the branch forked from `--base`, and a finding reported
//! there too is inherited, not the branch's. A finding the branch causes fails wherever it is,
//! in a file the branch never touched included.
//!
//! Without `--lint` the release's spira-lint is run; nothing is compiled, whatever the branch
//! changes. A finding from a rule whose defining file the branch changes is printed but not
//! charged: the branch's own rule judges it at the gate. Without `--bead` the item is the gate's
//! own variable, which `work checks` sets on every row.
//!
//! Exit: the step's own (0 when every finding is inherited), 1 also when it passed with a fence silent, 2 usage, [`NOT_LINTED`]
//! when an input (the release's spira-lint included) could not be had, 75 when the step could not
//! judge the tree.

use spira_config::bounded::Counted as _;
use spira_config::scratch_tree;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

/// "An input could not be had, nothing was linted."
pub const NOT_LINTED: i32 = 4;
const USAGE: &str =
    "usage: gate lint-run --tree <dir> --base <ref> [--bead <id>] [--lint <program>]";

pub type Env = Vec<(String, String)>;

fn var<'a>(env: &'a Env, key: &str) -> Option<&'a str> {
    env.iter()
        .rev()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
        .filter(|v| !v.is_empty())
}

pub fn main(args: &[String]) -> i32 {
    let mut env: Env = std::env::vars().collect();
    let release = match spira_config::release_env::child_path_env_for_process() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("gate lint-run: {e}");
            return NOT_LINTED;
        }
    };
    // After the caller's own PATH, so its toolchain still wins.
    for (k, v) in release {
        let v = match var(&env, &k) {
            Some(mine) if k == "PATH" => format!("{mine}:{v}"),
            _ => v,
        };
        env.retain(|(have, _)| have != &k);
        env.push((k, v));
    }
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let (code, out) = run(args, &cwd, &env);
    print!("{out}");
    code
}

/// [`main`] with the working directory and the whole environment given; answers the exit and
/// everything printed.
pub fn run(args: &[String], cwd: &Path, env: &Env) -> (i32, String) {
    let (mut tree, mut base, mut bead, mut lint) = (None, None, None, None);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let slot = match a.as_str() {
            "--tree" => &mut tree,
            "--base" => &mut base,
            "--bead" => &mut bead,
            "--lint" => &mut lint,
            _ => return (2, format!("{USAGE}\n")),
        };
        *slot = it.next().cloned();
    }
    let (Some(tree), Some(base)) = (tree, base) else {
        return (2, format!("{USAGE}\n"));
    };
    let tree = cwd.join(tree);
    let refuse = |input: &str, why: String| {
        (
            NOT_LINTED,
            format!("gate lint-run: refusing, cannot get {input}: {why}\n"),
        )
    };

    let path = tree.join(crate::def::PATH);
    let def = match std::fs::read_to_string(&path)
        .map_err(|e| e.to_string())
        .and_then(|t| crate::def::parse(&t))
    {
        Ok(d) => d,
        Err(e) => return refuse("the gate's lint step", format!("{}: {e}", path.display())),
    };
    let Some(bin) = def
        .bins
        .iter()
        .find(|b| b.package == crate::fences::LINT_PACKAGE)
    else {
        return refuse(
            "the gate's lint step",
            format!(
                "{} builds no {}",
                crate::def::PATH,
                crate::fences::LINT_PACKAGE
            ),
        );
    };
    let steps: Vec<&String> = def
        .steps
        .iter()
        .filter(|s| crate::fences::reads(s, bin))
        .collect();
    let [step] = steps.as_slice() else {
        return refuse(
            "the gate's lint step",
            format!(
                "{} has {} steps reading ${}, not one",
                crate::def::PATH,
                steps.len(),
                bin.var
            ),
        );
    };

    let deny = match deny_list(env) {
        Ok(d) => d,
        Err(e) => return refuse("the deny list (--deny-list)", e),
    };

    let lint = match lint {
        Some(l) => l,
        None => match spira_config::release_env::resolve_tool(
            crate::fences::LINT_PACKAGE,
            var(env, spira_config::RELEASE_ENV),
        ) {
            Ok(l) => l,
            Err(e) => return refuse("the released spira-lint", e),
        },
    };

    static RUNS: AtomicUsize = AtomicUsize::new(0);
    let scratch = std::env::temp_dir().join(format!(
        "gate-lint-run-{}-{}",
        std::process::id(),
        RUNS.fetch_add(1, Ordering::Relaxed)
    ));
    let deny_file = scratch.join("deny-list");
    if let Err(e) =
        std::fs::create_dir_all(&scratch).and_then(|()| std::fs::write(&deny_file, deny))
    {
        return refuse(
            "the deny list (--deny-list)",
            format!("{}: {e}", deny_file.display()),
        );
    }
    let bead = bead
        .filter(|b| !b.is_empty())
        .or_else(|| var(env, crate::engine::BEAD_ENV).map(str::to_string))
        .unwrap_or_default();
    let step = Step {
        command: step,
        bin_var: &bin.var,
        deny_file: &deny_file,
        bead: &bead,
        env,
    };
    let out = judge(&step, &tree, &base, &lint, &scratch);
    let _ = std::fs::remove_dir_all(&scratch);
    out
}

struct Step<'a> {
    command: &'a str,
    bin_var: &'a str,
    deny_file: &'a Path,
    bead: &'a str,
    env: &'a Env,
}

impl Step<'_> {
    fn run(
        &self,
        tree: &Path,
        base: &str,
        lint: &str,
        findings: &Path,
    ) -> Result<(i32, String), String> {
        // `-u`: a step that comes to read a variable not given here fails, never lints without it.
        // batch-job: the lint step itself, bounded by the caller
        let out = std::process::Command::new("bash")
            .args([
                "-u",
                "-c",
                &format!("{} --findings \"$1\"", self.command),
                "lint-run",
            ])
            .arg(findings)
            .current_dir(tree)
            .env_clear()
            .envs(self.env.iter().map(|(k, v)| (k, v)))
            .envs(crate::engine::fence_env("HEAD", base))
            .env(self.bin_var, lint)
            .env(spira_config::unit_tier::DENY_LIST_ENV, self.deny_file)
            .env(crate::engine::BEAD_ENV, self.bead)
            .stdin(std::process::Stdio::null())
            .counted()
            .output()
            .map_err(|e| e.to_string())?;
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        Ok((out.status.code().unwrap_or(NOT_LINTED), text))
    }
}

fn judge(step: &Step, tree: &Path, base: &str, lint: &str, scratch: &Path) -> (i32, String) {
    let tip_findings = scratch.join("tip.jsonl");
    let (code, mut text) = match step.run(tree, base, lint, &tip_findings) {
        Ok(r) => r,
        Err(e) => {
            return (
                NOT_LINTED,
                format!("gate lint-run: refusing, cannot get a shell for the lint step: {e}\n"),
            )
        }
    };
    if code == 0 {
        let silent = crate::fence::silent(&crate::fence::expected(step.command), &text);
        if silent.is_empty() {
            return (0, text);
        }
        return fence_silent(text, &silent);
    }
    let found = findings(&tip_findings);
    if code != 1 || found.is_empty() {
        return (code, text);
    }
    let inherited = match on_base(step, tree, base, lint, scratch) {
        Ok(i) => i,
        Err(e) => {
            text.push_str(&format!(
                "gate lint-run: cannot tell which findings are inherited, so none is: {e}\n"
            ));
            return (1, text);
        }
    };
    // Each finding of the base excuses one of the tip's, so a second copy of an offence is charged.
    let mut spare = inherited;
    let own: Vec<&Finding> = found
        .iter()
        .filter(|f| match spare.iter().position(|b| b == *f) {
            Some(i) => {
                spare.swap_remove(i);
                false
            }
            None => true,
        })
        .collect();
    let zero = crate::fence::zeroed(&crate::fence::expected(step.command), &text);
    text.push_str(&format!(
        "gate lint-run: {} finding(s) are on the base too, so inherited; {} are this branch's\n",
        found.len() - own.len(),
        own.len()
    ));
    let changed = changed_rule_sources(tree, base, &tip_findings);
    let mut charged = 0;
    for f in &own {
        let (rule, path, message) = f;
        match changed.get(rule) {
            Some(source) => text.push_str(&format!(
                "{rule}: {path}: {message}\n  not charged: this branch changes {source}, so its own rule judges this at the gate\n"
            )),
            None => {
                charged += 1;
                text.push_str(&format!("{rule}: {path}: {message}\n"));
            }
        }
    }
    if !zero.is_empty() {
        return fence_silent(text, &zero);
    }
    (i32::from(charged > 0), text)
}

fn fence_silent(mut text: String, fences: &[String]) -> (i32, String) {
    text.push_str(&format!(
        "gate lint-run: fence-silent — these printed no `fence: <name> checked <n> <unit>` line, or checked 0: {}\n",
        fences.join(" ")
    ));
    (1, text)
}

/// A finding without its line, which an unrelated edit above it moves.
type Finding = (String, String, String);

fn findings(file: &Path) -> Vec<Finding> {
    let text = std::fs::read_to_string(file).unwrap_or_default();
    text.lines()
        .filter_map(|l| {
            let v: serde_json::Value = serde_json::from_str(l).ok()?;
            let field = |k: &str| v.get(k)?.as_str().map(str::to_string);
            Some((field("rule")?, field("path")?, field("message")?))
        })
        .collect()
}

/// Each rule of the tip's findings whose defining file the branch changes, with that file. A diff
/// that cannot be read names none, so every finding is charged.
fn changed_rule_sources(
    tree: &Path,
    base: &str,
    file: &Path,
) -> std::collections::HashMap<String, String> {
    // batch-job: one git diff
    let diff = spira_config::bounded::bounded_for("git", "60")
        .arg("-C")
        .arg(tree)
        .args(["diff", "--name-only", &format!("{base}...HEAD")])
        .output();
    let Ok(diff) = diff
        .map_err(|_| ())
        .and_then(|o| o.status.success().then_some(o).ok_or(()))
    else {
        return Default::default();
    };
    let diff = String::from_utf8_lossy(&diff.stdout).into_owned();
    let changed: std::collections::HashSet<&str> = diff.lines().collect();
    let text = std::fs::read_to_string(file).unwrap_or_default();
    text.lines()
        .filter_map(|l| {
            let v: serde_json::Value = serde_json::from_str(l).ok()?;
            let field = |k: &str| v.get(k)?.as_str();
            let source = field("rule_source")?;
            changed.contains(source).then(|| {
                (
                    field("rule").unwrap_or_default().to_string(),
                    source.to_string(),
                )
            })
        })
        .collect()
}

/// What the step reports on the commit the branch forked from `base`, by the same linter.
fn on_base(
    step: &Step,
    tree: &Path,
    base: &str,
    lint: &str,
    scratch: &Path,
) -> Result<Vec<Finding>, String> {
    let git = |args: &[&str]| -> Result<String, String> {
        // batch-job: one merge-base, worktree add or remove
        let o = spira_config::bounded::bounded_for("git", "60")
            .arg("-C")
            .arg(tree)
            .args(args)
            .output()
            .map_err(|e| format!("git {}: {e}", args.join(" ")))?;
        if o.status.success() {
            Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
        } else {
            Err(format!(
                "git {}: {}",
                args.join(" "),
                String::from_utf8_lossy(&o.stderr).trim()
            ))
        }
    };
    let fork = git(&["merge-base", base, "HEAD"])?;
    // A kept checkout, so the base's linter is not rebuilt for the same sources at a new path.
    let kept = crate::fences::kept_trees(var(step.env, "CARGO_TARGET_DIR"))
        .map(|trees| {
            crate::fences::Checkout::of(
                &tree.display().to_string(),
                &fork,
                "lint-base",
                Some(&trees),
            )
        })
        .transpose()?;
    let dir = kept
        .as_ref()
        .map_or_else(|| scratch.join("base"), |c| c.tree.clone());
    let at = dir.display().to_string();
    if kept.is_none() {
        let mut add = |args: &[&OsStr]| {
            // batch-job: one worktree add, or clearing what a killed one left
            scratch_tree::answer(
                spira_config::bounded::bounded_for("git", "60")
                    .arg("-C")
                    .arg(tree)
                    .args(args)
                    .output(),
            )
        };
        scratch_tree::add(&mut add, &["-q", "--detach"], &dir, &fork)
            .map_err(|why| format!("git worktree add {at}: {why}"))?;
    }
    let ran = (|| {
        let file = scratch.join("base.jsonl");
        match step.run(&dir, &fork, lint, &file)? {
            (0 | 1, _) => Ok(findings(&file)),
            (code, text) => Err(format!("the lint of {fork} exited {code}: {text}")),
        }
    })();
    if kept.is_none() {
        let _ = git(&["worktree", "remove", "--force", &at]);
    }
    ran
}

fn deny_list(env: &Env) -> Result<String, String> {
    let bin = spira_config::release_env::resolve_tool(
        "test-registry",
        var(env, spira_config::RELEASE_ENV),
    )?;
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_secs();
    let text = crate::real::deny_list_at(&bin, at, Some(env))?;
    spira_config::unit_tier::DenyList::parse(&text)
        .map_err(|e| format!("test-registry deny-list: {e}"))?;
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RULE_FILE: &str = "spira-lint/src/rules/x.rs";

    fn script(path: &Path, body: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        testkit::write_exe(path, &format!("#!/bin/bash\n{body}\n"));
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        // batch-job: a fixture git call
        let o = std::process::Command::new("git")
            .current_dir(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .output()
            .unwrap();
        assert!(o.status.success(), "git {args:?}: {o:?}");
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    }

    struct Fixture {
        _dir: testkit::TempDir,
        root: PathBuf,
        env: Env,
    }

    /// A tree whose branch changes `RULE_FILE`, a release holding a fake spira-lint that reports
    /// the lines kept for the commit it runs on, and a `cargo` that records being started.
    fn fixture(name: &str, tip_findings: &[(&str, &str)]) -> Fixture {
        let dir = testkit::TempDir::new(name);
        let root = dir.path().to_path_buf();
        let (tree, release, fix) = (root.join("tree"), root.join("release"), root.join("fix"));
        std::fs::create_dir_all(&tree).unwrap();
        std::fs::create_dir_all(&fix).unwrap();
        script(&release.join("bin/test-registry"), "exit 0");
        script(
            &release.join("bin/spira-lint"),
            &format!(
                "echo \"$0 $(git rev-parse HEAD)\" >> {fix}/ran.log\n\
                 while [ \"$1\" != --findings ]; do shift; done\n\
                 [ -f {fix}/$(git rev-parse HEAD) ] && cp {fix}/$(git rev-parse HEAD) \"$2\"\n\
                 echo 'fence: spira-lint checked 1 files' >&2\n\
                 [ -s \"$2\" ] && exit 1\nexit 0",
                fix = fix.display()
            ),
        );
        script(
            &root.join("fakebin/cargo"),
            &format!("echo \"$@\" >> {}/cargo.log", fix.display()),
        );
        git(&tree, &["init", "-q", "-b", "main"]);
        std::fs::write(
            tree.join(crate::def::PATH),
            "bin SPIRA_LINT_BIN spira-lint\nstep \"$SPIRA_LINT_BIN\"\n",
        )
        .unwrap();
        git(&tree, &["add", "."]);
        git(&tree, &["commit", "-q", "-m", "base"]);
        git(&tree, &["branch", "base"]);
        std::fs::create_dir_all(tree.join("spira-lint/src/rules")).unwrap();
        std::fs::write(tree.join(RULE_FILE), "// x\n").unwrap();
        git(&tree, &["add", "."]);
        git(&tree, &["commit", "-q", "-m", "branch"]);
        let lines: String = tip_findings
            .iter()
            .map(|(rule, source)| {
                format!(
                    "{{\"schema\":1,\"rule\":\"{rule}\",\"path\":\"a.rs\",\"line\":1,\"message\":\"m\",\"rule_source\":\"{source}\",\"allow_file\":null}}\n"
                )
            })
            .collect();
        std::fs::write(fix.join(git(&tree, &["rev-parse", "HEAD"])), lines).unwrap();
        let env = vec![
            (
                "PATH".to_string(),
                format!("{}:/usr/bin:/bin", root.join("fakebin").display()),
            ),
            (
                spira_config::RELEASE_ENV.to_string(),
                release.display().to_string(),
            ),
            ("HOME".to_string(), root.display().to_string()),
        ];
        Fixture {
            _dir: dir,
            root,
            env,
        }
    }

    fn lint(f: &Fixture) -> (i32, String) {
        let args = ["--tree", "tree", "--base", "refs/heads/base"].map(String::from);
        run(&args, &f.root, &f.env)
    }

    fn ran(f: &Fixture, log: &str) -> Vec<String> {
        std::fs::read_to_string(f.root.join("fix").join(log))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    #[test_id(tlc4mlv)]
    #[test]
    fn a_red_tip_is_re_judged_on_the_fork_by_the_released_spira_lint_and_compiles_nothing() {
        let f = fixture("released", &[("other-rule", "spira-lint/src/rules/y.rs")]);
        let (code, text) = lint(&f);
        assert_eq!(code, 1, "{text}");
        assert!(ran(&f, "cargo.log").is_empty(), "cargo was started");
        let runs = ran(&f, "ran.log");
        let released = f.root.join("release/bin/spira-lint").display().to_string();
        assert_eq!(runs.len(), 2, "tip and fork point: {runs:?}");
        assert!(runs.iter().all(|r| r.starts_with(&released)), "{runs:?}");
    }

    #[test_id(t1hruxs)]
    #[test]
    fn a_finding_from_a_rule_the_branch_changes_is_printed_and_left_to_the_gate() {
        let f = fixture("own-rule", &[("x-rule", RULE_FILE)]);
        let (code, text) = lint(&f);
        assert_eq!(code, 0, "{text}");
        assert!(text.contains("x-rule: a.rs: m"), "{text}");
        assert!(
            text.contains("its own rule judges this at the gate"),
            "{text}"
        );
    }

    #[test_id(tl706pb)]
    #[test]
    fn a_finding_from_a_rule_the_branch_leaves_alone_still_fails_the_row_beside_an_excused_one() {
        let f = fixture(
            "mixed",
            &[
                ("x-rule", RULE_FILE),
                ("other-rule", "spira-lint/src/rules/y.rs"),
            ],
        );
        let (code, text) = lint(&f);
        assert_eq!(code, 1, "{text}");
    }

    #[test_id(ttlph77)]
    #[test]
    fn an_unresolvable_released_spira_lint_refuses_and_builds_nothing() {
        let mut f = fixture("missing", &[]);
        std::fs::remove_file(f.root.join("release/bin/spira-lint")).unwrap();
        f.env.retain(|(k, _)| k != "HOME");
        let (code, text) = lint(&f);
        assert_eq!(code, NOT_LINTED, "{text}");
        assert!(text.contains("spira-lint is not in"), "{text}");
        assert!(ran(&f, "cargo.log").is_empty());
    }

    #[test_id(tquswuy)]
    #[test]
    fn a_diff_that_cannot_be_read_excuses_no_finding() {
        let f = fixture("unreadable-diff", &[("x-rule", RULE_FILE)]);
        let findings = f
            .root
            .join("fix")
            .join(git(&f.root.join("tree"), &["rev-parse", "HEAD"]));
        assert!(
            !changed_rule_sources(&f.root.join("tree"), "refs/heads/base", &findings).is_empty()
        );
        assert!(
            changed_rule_sources(&f.root.join("tree"), "refs/heads/no-such", &findings).is_empty()
        );
    }
}
