//! `gate lint-run --tree <dir> --base <ref> [--bead <id>] [--lint <program>]`: the tree's own
//! spira-lint step, as written in its [`crate::def::PATH`], run before a submit with the inputs
//! the gate hands it and judged on the branch's diff from `--base`. The step is never restated
//! here, so a flag added to it reaches every caller.
//!
//! Without `--lint` the tree's spira-lint is built, as the gate builds it. The bead defaults to
//! the one the session is bound to.
//!
//! Exit: the step's own, 1 also when it passed with a fence silent, 2 usage, [`NOT_LINTED`]
//! when an input could not be had, 75 when the tree's spira-lint did not build.

use spira_config::bounded::Counted as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

/// spira-lint's own "the tool failed, nothing was linted".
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
        None => match build(&tree, env) {
            Ok(l) => l,
            Err(e) => return (crate::engine::NOVERDICT, format!("gate lint-run: {e}\n")),
        },
    };

    static RUNS: AtomicUsize = AtomicUsize::new(0);
    let file = std::env::temp_dir().join(format!(
        "gate-lint-deny-{}-{}",
        std::process::id(),
        RUNS.fetch_add(1, Ordering::Relaxed)
    ));
    if let Err(e) = std::fs::write(&file, deny) {
        return refuse(
            "the deny list (--deny-list)",
            format!("{}: {e}", file.display()),
        );
    }
    let bead = bead
        .filter(|b| !b.is_empty())
        .or_else(|| var(env, "SPIRA_WORK_BEAD_ID").map(str::to_string))
        .or_else(|| var(env, crate::engine::BEAD_ENV).map(str::to_string))
        .unwrap_or_default();
    // `-u`: a step that comes to read a variable not given here fails, never lints without it.
    // batch-job: the lint step itself, bounded by the caller
    let out = std::process::Command::new("bash")
        .args([
            "-u",
            "-c",
            &format!("{step} --diff \"$1\""),
            "lint-run",
            &base,
        ])
        .current_dir(&tree)
        .env_clear()
        .envs(env.iter().map(|(k, v)| (k, v)))
        .envs(crate::engine::fence_env("HEAD", &base))
        .env(&bin.var, &lint)
        .env(spira_config::unit_tier::DENY_LIST_ENV, &file)
        .env(crate::engine::BEAD_ENV, &bead)
        .stdin(std::process::Stdio::null())
        .counted()
        .output();
    let _ = std::fs::remove_file(&file);
    let out = match out {
        Ok(o) => o,
        Err(e) => return refuse("a shell for the lint step", e.to_string()),
    };
    let mut text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let code = out.status.code().unwrap_or(NOT_LINTED);
    if code != 0 {
        return (code, text);
    }
    let silent = crate::fence::silent(&crate::fence::expected(step), &text);
    if silent.is_empty() {
        return (0, text);
    }
    text.push_str(&format!(
        "gate lint-run: fence-silent — these printed no `fence: <name> checked <n> <unit>` line, or checked 0: {}\n",
        silent.join(" ")
    ));
    (1, text)
}

fn deny_list(env: &Env) -> Result<String, String> {
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_secs();
    let o = spira_config::bounded::bounded("test-registry")
        .args(["deny-list", "--at", &at.to_string()])
        .env_clear()
        .envs(env.iter().map(|(k, v)| (k, v)))
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("test-registry: {e}"))?;
    let text = String::from_utf8_lossy(&o.stdout).into_owned();
    if !o.status.success() {
        return Err(format!(
            "test-registry deny-list exited {}: {}{}",
            o.status.code().unwrap_or(-1),
            text,
            String::from_utf8_lossy(&o.stderr).trim()
        ));
    }
    spira_config::unit_tier::DenyList::parse(&text)
        .map_err(|e| format!("test-registry deny-list: {e}"))?;
    Ok(text)
}

fn build(tree: &Path, env: &Env) -> Result<String, String> {
    // batch-job: a cargo build, bounded by the caller
    let status = std::process::Command::new("cargo")
        .args(["build", "-q"])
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
    if !status.status.success() {
        return Err(format!(
            "this tree's {} did not build: {}",
            crate::fences::LINT_PACKAGE,
            String::from_utf8_lossy(&status.stderr).trim()
        ));
    }
    let target = var(env, "CARGO_TARGET_DIR").map_or_else(|| tree.join("target"), |t| tree.join(t));
    Ok(target
        .join("debug")
        .join(crate::fences::LINT_PACKAGE)
        .display()
        .to_string())
}
