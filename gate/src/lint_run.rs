//! `gate lint-run --tree <dir> --base <ref> [--bead <id>] [--lint <program>]`: the tree's own
//! spira-lint step, as written in its [`crate::def::PATH`], run before a submit with the inputs
//! the gate hands it. The step is never restated here, so a flag added to it reaches every caller.
//!
//! A red run is run again on the commit the branch forked from `--base`, and a finding reported
//! there too is inherited, not the branch's. A finding the branch causes fails wherever it is,
//! in a file the branch never touched included.
//!
//! Without `--lint` the tree's spira-lint is built, as the gate builds it. Without `--bead` the
//! item is the gate's own variable, which `work checks` sets on every row.
//!
//! Exit: the step's own (0 when every finding is inherited), 1 also when it passed with a fence silent, 2 usage, [`NOT_LINTED`]
//! when an input could not be had, 75 when the tree's spira-lint did not build or the step could
//! not judge the tree.

use spira_config::bounded::Counted as _;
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

    let built = lint.is_none();
    let lint = match lint {
        Some(l) => l,
        None => match build(&tree, env, &target(&tree, env)) {
            Ok(l) => l,
            Err(e) => return (crate::engine::NOVERDICT, format!("gate lint-run: {e}\n")),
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
    let out = judge(&step, &tree, &base, &lint, built, &scratch);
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

fn judge(
    step: &Step,
    tree: &Path,
    base: &str,
    lint: &str,
    built: bool,
    scratch: &Path,
) -> (i32, String) {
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
    let inherited = match on_base(step, tree, base, lint, built, scratch) {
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
    for (rule, path, message) in &own {
        text.push_str(&format!("{rule}: {path}: {message}\n"));
    }
    if !zero.is_empty() {
        return fence_silent(text, &zero);
    }
    (i32::from(!own.is_empty()), text)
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

/// What the step reports on the commit the branch forked from `base`, with that commit's own
/// linter when the tip's was built, as the gate's base trial does.
fn on_base(
    step: &Step,
    tree: &Path,
    base: &str,
    lint: &str,
    built: bool,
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
        git(&["worktree", "add", "-q", "--detach", &at, &fork])?;
    }
    let ran = (|| {
        let lint = if built {
            // Its own directory: in the tip's, cargo would take the base's newer artefacts for the
            // tip's on the next run and lint the branch with the base's rules.
            let mut env = step.env.clone();
            env.push((
                "CARGO_TARGET_DIR".to_string(),
                target(tree, step.env)
                    .join("lint-run-base")
                    .display()
                    .to_string(),
            ));
            build(&dir, &env, &target(tree, step.env))?
        } else {
            lint.to_string()
        };
        let file = scratch.join("base.jsonl");
        match step.run(&dir, &fork, &lint, &file)? {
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

fn target(tree: &Path, env: &Env) -> PathBuf {
    var(env, "CARGO_TARGET_DIR").map_or_else(|| tree.join("target"), |t| tree.join(t))
}

fn build(tree: &Path, env: &Env, ledger: &Path) -> Result<String, String> {
    // batch-job: a cargo build, bounded by the caller
    let status = std::process::Command::new("cargo")
        .args(["build", "-q", "--message-format=json-render-diagnostics"])
        .args(spira_config::build::one_shot("dev"))
        .args([
            "-p",
            crate::fences::LINT_PACKAGE,
            "--bin",
            crate::fences::LINT_PACKAGE,
        ])
        .current_dir(tree)
        .env_clear()
        .envs(env.iter().map(|(k, v)| (k, v)))
        .stdin(std::process::Stdio::null())
        .counted()
        .output()
        .map_err(|e| format!("cannot run cargo: {e}"))?;
    crate::units::record(ledger, &String::from_utf8_lossy(&status.stdout));
    if !status.status.success() {
        return Err(format!(
            "this tree's {} did not build: {}",
            crate::fences::LINT_PACKAGE,
            String::from_utf8_lossy(&status.stderr).trim()
        ));
    }
    Ok(target(tree, env)
        .join("debug")
        .join(crate::fences::LINT_PACKAGE)
        .display()
        .to_string())
}
