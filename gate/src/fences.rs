//! `gate fences --tree <dir> [--bin-dir <dir>]`: the fences a round runs on its merged tree,
//! one `name<TAB>command` line per step of the tree's [`crate::def::PATH`] that a suites-off
//! gate runs ([`crate::compose::without_suites`]), less the two steps the round runs as its own:
//! the spira-lint step, and the build fence, whose compile check is the round's workspace build
//! and unit tier (as in a unit composition, [`crate::compose::gate_string`]). A second
//! whole-workspace build on the VM, just before the unit tier, only competes with it. A runner takes this list (law-a-runner-takes-a-list); nothing else decides
//! which fences a round runs.

use crate::def::{Bin, Def};
use spira_config::bounded::Counted as _;
use std::fs::File;
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// The package whose step the round runs as its own lint, never as a listed fence.
pub const LINT_PACKAGE: &str = "spira-lint";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fence {
    /// What the round names the fence's result after: `fence-<name>`.
    pub name: String,
    pub command: String,
}

pub(crate) fn reads(step: &str, b: &Bin) -> bool {
    let plain = format!("${}", b.var);
    let braced = format!("${{{}}}", b.var);
    step.contains(&braced)
        || step.match_indices(&plain).any(|(at, _)| {
            !step[at + plain.len()..].starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
        })
}

fn file_name_ok(n: &str) -> bool {
    !n.is_empty()
        && !n.starts_with('.')
        && n.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}

/// The step's name: the bin package of a `$VAR` step, else its script's basename without the
/// extension, else its first word's.
fn name_of(d: &Def, step: &str) -> Result<String, String> {
    let stem = |w: &str| {
        let base = w.rsplit('/').next().unwrap_or(w);
        base.rsplit_once('.').map_or(base, |(s, _)| s).to_string()
    };
    let name = match d.bins.iter().find(|b| reads(step, b)) {
        Some(b) => b.package.clone(),
        None => match crate::parse::bash_paths(step).first() {
            Some(p) => stem(p),
            None => stem(
                step.split_whitespace()
                    .next()
                    .unwrap_or("")
                    .trim_matches('"'),
            ),
        },
    };
    if file_name_ok(&name) {
        Ok(name)
    } else {
        Err(format!(
            "step `{step}` names no fence a result file can carry (got {name:?})"
        ))
    }
}

/// The round's fences, in gate order. With `bin_dir`, each command first exports every bin it
/// reads as `<bin_dir>/<package>`, the tree's own build of it.
pub fn list(d: &Def, bin_dir: Option<&str>) -> Result<Vec<Fence>, String> {
    if let Some(dir) = bin_dir {
        if dir.is_empty()
            || !dir
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_./".contains(c))
        {
            return Err(format!("--bin-dir {dir:?} is not a plain path"));
        }
    }
    let mut out: Vec<Fence> = Vec::new();
    for step in d.steps.iter().filter(|s| {
        !crate::compose::is_suites_step(s) && s.as_str() != crate::compose::BUILD_FENCE_STEP
    }) {
        let bins: Vec<&Bin> = d.bins.iter().filter(|b| reads(step, b)).collect();
        if bins.iter().any(|b| b.package == LINT_PACKAGE) {
            continue;
        }
        let name = name_of(d, step)?;
        if out.iter().any(|f| f.name == name) {
            return Err(format!(
                "two steps are both the fence {name:?}; their results would collide"
            ));
        }
        let command = match bin_dir {
            Some(dir) => {
                bins.iter().fold(String::new(), |acc, b| {
                    acc + &format!("export {}={dir}/{}; ", b.var, b.package)
                }) + step
            }
            None => step.clone(),
        };
        out.push(Fence { name, command });
    }
    Ok(out)
}

/// `name<TAB>command` lines, one per fence.
pub fn render(fences: &[Fence]) -> String {
    fences
        .iter()
        .map(|f| format!("{}\t{}\n", f.name, f.command))
        .collect()
}

/// The subcommand: reads `<tree>/gate.steps` and prints its fences. A tree whose definition is
/// missing or unreadable is refused, never read as one with no fences.
pub fn main(args: &[String]) -> i32 {
    let (mut tree, mut bin_dir) = (None, None);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--tree" => tree = it.next().cloned(),
            "--bin-dir" => bin_dir = it.next().cloned(),
            _ => {
                eprintln!("usage: gate fences --tree <dir> [--bin-dir <dir>]");
                return 2;
            }
        }
    }
    let Some(tree) = tree else {
        eprintln!("usage: gate fences --tree <dir> [--bin-dir <dir>]");
        return 2;
    };
    let path = std::path::Path::new(&tree).join(crate::def::PATH);
    let listed = std::fs::read_to_string(&path)
        .map_err(|e| format!("{}: {e}", path.display()))
        .and_then(|t| crate::def::parse(&t))
        .and_then(|d| list(&d, bin_dir.as_deref()));
    match listed {
        Ok(f) => {
            print!("{}", render(&f));
            0
        }
        Err(e) => {
            eprintln!("gate fences: {e}");
            1
        }
    }
}

/// Where a caller with a build directory of its own keeps checkouts between runs: a compiling
/// fence reuses its build only from the same path, with the unchanged files' times as they were.
/// A relative directory is none, being read from inside the checkout.
pub(crate) fn kept_trees(build_dir: Option<&str>) -> Option<PathBuf> {
    let dir = Path::new(build_dir?);
    dir.is_absolute().then(|| dir.join("fence-tree"))
}

/// `gate fence-run <name> --repo <root> --tip <sha> --base <ref>`: one fence of the tip's own
/// `gate.steps`, run in a clone at the tip, thrown away unless `CARGO_TARGET_DIR` keeps it ([`kept_trees`]). A bin the fence reads is the installed
/// one by bare name, except the gate itself; the round, which builds the tree's own, is what
/// finally judges. Exit 0 the
/// fence passed, 1 it failed, 2 it could not be run (unknown name, no checkout, or the fence
/// itself refusing with 75).
pub fn run_main(args: &[String]) -> i32 {
    let trees = kept_trees(std::env::var("CARGO_TARGET_DIR").ok().as_deref());
    match spira_config::release_env::child_path_env_for_process() {
        Ok(envs) => run_with(args, &envs, trees.as_deref()),
        Err(e) => {
            eprintln!("gate fence-run: {e}");
            2
        }
    }
}

fn run_with(args: &[String], envs: &[(String, String)], trees: Option<&Path>) -> i32 {
    const USAGE: &str = "usage: gate fence-run <name> --repo <root> --tip <sha> --base <ref>";
    let (mut name, mut repo, mut tip, mut base) = (None, None, None, None);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--repo" => repo = it.next().cloned(),
            "--tip" => tip = it.next().cloned(),
            "--base" => base = it.next().cloned(),
            n if !n.starts_with('-') && name.is_none() => name = Some(n.to_string()),
            _ => {
                eprintln!("{USAGE}");
                return 2;
            }
        }
    }
    let (Some(name), Some(repo), Some(tip), Some(base)) = (name, repo, tip, base) else {
        eprintln!("{USAGE}");
        return 2;
    };
    let checkout = match Checkout::of(&repo, &tip, &name, trees) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("gate fence-run: cannot check out {tip} in {repo}: {e}");
            return 2;
        }
    };
    run_in(&checkout.tree, &name, &base, envs)
}

const TREE_PREFIX: &str = "gate-fence-clone-";

/// The tip checked out in a clone, removed on drop unless kept. Never a worktree: that registers
/// itself in the repository, and a run killed mid-checkout leaves a locked registration nothing
/// prunes.
pub(crate) struct Checkout {
    pub(crate) tree: PathBuf,
    kept: bool,
    /// An `flock` on the tree for as long as this run lives, so no other run takes or sweeps it.
    _held: File,
}

impl Checkout {
    pub(crate) fn of(
        repo: &str,
        tip: &str,
        name: &str,
        trees: Option<&Path>,
    ) -> Result<Checkout, String> {
        let tree = match trees {
            Some(dir) => dir.join(name),
            None => {
                let root = std::env::temp_dir();
                sweep(&root);
                root.join(format!("{TREE_PREFIX}{}-{name}", std::process::id()))
            }
        };
        let held = claim(&tree).map_err(|e| format!("{}: {e}", tree.display()))?;
        let kept = trees.is_some();
        let checkout = Checkout {
            tree,
            kept,
            _held: held,
        };
        let tree = checkout.tree.display().to_string();
        let git_dir = format!("{tree}/.git");
        let git = |args: &[&str]| {
            // batch-job: one local clone or checkout
            let out = spira_config::bounded::bounded_for("git", "60")
                .args(args)
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .env_remove("GIT_INDEX_FILE")
                .output()
                .map_err(|e| format!("git: {e}"))?;
            if out.status.success() {
                Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
            } else {
                Err(format!(
                    "git {}: {} {}",
                    args.join(" "),
                    out.status,
                    String::from_utf8_lossy(&out.stderr).trim()
                ))
            }
        };
        // Resolved in the caller's repository: `HEAD` names something else in the clone.
        let sha = git(&[
            "-C",
            repo,
            "rev-parse",
            "--verify",
            &format!("{tip}^{{commit}}"),
        ])?;
        // The clone is always new, so its refs are the repository's. A kept tree's index alone
        // survives, so checkout rewrites only what differs and the rest keeps its times.
        let index = checkout.tree.join(".git/index");
        let aside = checkout.tree.with_extension("index");
        let _ = std::fs::rename(&index, &aside);
        if kept {
            match std::fs::remove_dir_all(&git_dir) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    return Err(format!("{git_dir}: {e}"))
                }
                _ => {}
            }
        }
        // A mirror, so a fence finds every ref under the name the repository gives it.
        git(&["clone", "-q", "--shared", "--mirror", repo, &git_dir])?;
        let _ = std::fs::rename(&aside, &index);
        git(&["--git-dir", &git_dir, "config", "core.bare", "false"])?;
        git(&[
            "--git-dir",
            &git_dir,
            "--work-tree",
            &tree,
            "checkout",
            "-q",
            "-f",
            "--detach",
            &sha,
        ])?;
        // What an earlier run left untracked is not part of this tip.
        git(&[
            "--git-dir",
            &git_dir,
            "--work-tree",
            &tree,
            "clean",
            "-q",
            "-ffdx",
        ])?;
        Ok(checkout)
    }
}

impl Drop for Checkout {
    fn drop(&mut self) {
        if self.kept {
            return;
        }
        if let Err(e) = std::fs::remove_dir_all(&self.tree) {
            eprintln!("gate fence-run: cannot remove {}: {e}", self.tree.display());
        }
    }
}

fn flock(f: &File, how: libc::c_int) -> std::io::Result<()> {
    // SAFETY: flock on a descriptor we own; closing it releases the lock.
    match unsafe { libc::flock(f.as_raw_fd(), how) } {
        0 => Ok(()),
        _ => Err(std::io::Error::last_os_error()),
    }
}

/// Makes `tree` and locks it. A sweep may remove the directory between the two, so the lock
/// counts only once the path still names the locked directory.
fn claim(tree: &Path) -> std::io::Result<File> {
    loop {
        std::fs::create_dir_all(tree)?;
        let held = File::open(tree)?;
        flock(&held, libc::LOCK_EX)?;
        if std::fs::metadata(tree).is_ok_and(|m| held.metadata().is_ok_and(|h| h.ino() == m.ino()))
        {
            return Ok(held);
        }
    }
}

/// Removes the trees of runs that were killed before they could: those nobody holds locked.
fn sweep(root: &Path) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(TREE_PREFIX))
    {
        let Ok(held) = File::open(entry.path()) else {
            continue;
        };
        if flock(&held, libc::LOCK_EX | libc::LOCK_NB).is_ok() {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

fn run_in(tree: &std::path::Path, name: &str, base: &str, envs: &[(String, String)]) -> i32 {
    let path = tree.join(crate::def::PATH);
    // The gate's own subcommands are the running binary's: the installed one may predate one
    // this tree adds, and would read its name as a branch to judge.
    let own = match std::env::current_exe() {
        Ok(exe) => format!("'{}'", exe.display().to_string().replace('\'', r"'\''")),
        Err(e) => {
            eprintln!("gate fence-run: cannot name the running gate: {e}");
            return 2;
        }
    };
    let fences = std::fs::read_to_string(&path)
        .map_err(|e| format!("{}: {e}", path.display()))
        .and_then(|t| crate::def::parse(&t))
        .and_then(|d| {
            let prefix = |f: &Fence| {
                d.bins.iter().filter(|b| f.command.contains(&b.var)).fold(
                    String::new(),
                    |acc, b| {
                        let bin = if b.package == env!("CARGO_PKG_NAME") {
                            &own
                        } else {
                            &b.package
                        };
                        acc + &format!("export {}={bin}; ", b.var)
                    },
                )
            };
            list(&d, None).map(|l| {
                l.into_iter()
                    .map(|f| Fence {
                        command: prefix(&f) + &f.command,
                        name: f.name,
                    })
                    .collect::<Vec<_>>()
            })
        });
    let fences = match fences {
        Ok(f) => f,
        Err(e) => {
            eprintln!("gate fence-run: {e}");
            return 2;
        }
    };
    let Some(fence) = fences.iter().find(|f| f.name == name) else {
        let known: Vec<&str> = fences.iter().map(|f| f.name.as_str()).collect();
        eprintln!(
            "gate fence-run: {name} is not a fence of this tree; its fences: {}",
            known.join(" ")
        );
        return 2;
    };
    // batch-job: the fence's own command, bounded by the caller's timeout
    let status = std::process::Command::new("bash")
        .args(["-c", &fence.command])
        .current_dir(tree)
        .envs(crate::engine::fence_env("HEAD", base))
        .envs(envs.iter().map(|(k, v)| (k, v)))
        .env_remove("RUSTC_WRAPPER")
        .stdin(std::process::Stdio::null())
        .counted()
        .status();
    match status {
        Ok(s) if s.success() => 0,
        Ok(s) if s.code() == Some(crate::engine::NOVERDICT) => {
            eprintln!(
                "gate fence-run: {name} refused (exit {}); no verdict",
                crate::engine::NOVERDICT
            );
            2
        }
        Ok(_) => 1,
        Err(e) => {
            eprintln!("gate fence-run: cannot run {name}: {e}");
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> std::path::PathBuf {
        spira_config::resolve::checkout_root_for_process().unwrap()
    }

    #[test_id(t7o6qb1)]
    #[test]
    fn this_trees_fences_are_its_suites_off_steps_less_the_lint() {
        let text = std::fs::read_to_string(root().join(crate::def::PATH)).unwrap();
        let d = crate::def::parse(&text).unwrap();
        let got = list(&d, None).unwrap();
        let elements =
            |cmd: &str| crate::compose::chain_steps(cmd).unwrap_or_else(|| vec![cmd.to_string()]);
        let kept: Vec<String> = elements(&crate::compose::without_suites(&d.command()))
            .into_iter()
            .filter(|s| !s.contains("SPIRA_LINT_BIN") && s != crate::compose::BUILD_FENCE_STEP)
            .collect();
        assert_eq!(
            got.iter()
                .flat_map(|f| elements(&f.command))
                .collect::<Vec<_>>(),
            kept
        );
        let names: Vec<&str> = got.iter().map(|f| f.name.as_str()).collect();
        assert!(
            names.contains(&"lifecycle-guard") && names.contains(&"boundary"),
            "{names:?}"
        );
        assert!(
            !names.contains(&LINT_PACKAGE) && !names.contains(&"build-fence"),
            "{names:?}"
        );
        for f in &got {
            assert!(
                !f.command.starts_with("bin ") && !f.command.contains("SPIRA_TESTENV_BIN"),
                "{f:?}"
            );
        }
    }

    #[test_id(t1ktzk5)]
    #[test]
    fn names_are_the_bin_package_or_the_script_stem() {
        let d = crate::def::parse(
            "bin SPIRA_LINT_BIN spira-lint\nbin SPIRA_GUARD_BIN lifecycle-guard\nbin SPIRA_TESTENV_BIN testenv\n\
             step \"$SPIRA_LINT_BIN\"\nstep \"${SPIRA_GUARD_BIN}\" --gate .\nstep bash spira/boundary.sh check\nstep true\n\
             step { \"$SPIRA_TESTENV_BIN\" gate; }\n",
        )
        .unwrap();
        let got = list(&d, Some("target/release")).unwrap();
        assert_eq!(
            render(&got),
            "lifecycle-guard\texport SPIRA_GUARD_BIN=target/release/lifecycle-guard; \"${SPIRA_GUARD_BIN}\" --gate .\n\
             boundary\tbash spira/boundary.sh check\ntrue\ttrue\n"
        );
        assert!(list(&d, Some("a b")).is_err());
        let dup = crate::def::parse("step bash a/x.sh\nstep bash b/x.sh\n").unwrap();
        assert!(
            list(&dup, None).is_err(),
            "two fences named x would overwrite one result"
        );
    }

    #[test_id(ty0ji61)]
    #[test]
    fn a_tree_without_a_readable_definition_is_refused() {
        let t = testkit::TempDir::new("gate-fences");
        let d = t.path();
        let tree = d.display().to_string();
        assert_eq!(main(&["--tree".into(), tree.clone()]), 1);
        std::fs::write(d.join(crate::def::PATH), "nonsense\n").unwrap();
        assert_eq!(main(&["--tree".into(), tree.clone()]), 1);
        std::fs::write(d.join(crate::def::PATH), "step bash spira/x.sh\n").unwrap();
        assert_eq!(main(&["--tree".into(), tree]), 0);
        assert_eq!(main(&[]), 2);
    }

    fn repo_with_fences(tag: &str, steps: &str) -> (testkit::TempDir, String, String) {
        let t = testkit::TempDir::new(tag);
        let r = t.path();
        testkit::git(r, &["init", "-q", "-b", "main"]);
        std::fs::write(r.join(crate::def::PATH), steps).unwrap();
        std::fs::create_dir_all(r.join("spira")).unwrap();
        std::fs::write(
            r.join("spira/ok.sh"),
            "echo \"on $SPIRA_GATE_BRANCH vs $SPIRA_GATE_BASE\"\n",
        )
        .unwrap();
        std::fs::write(r.join("spira/bad.sh"), "exit 7\n").unwrap();
        std::fs::write(r.join("spira/refuse.sh"), "exit 75\n").unwrap();
        testkit::git(r, &["add", "."]);
        testkit::git(r, &["commit", "-q", "-m", "x"]);
        let tip = testkit::git(r, &["rev-parse", "HEAD"]);
        let root = r.display().to_string();
        (t, root, tip)
    }

    fn fence_run(root: &str, tip: &str, name: &str) -> i32 {
        run_with(
            &[
                name.into(),
                "--repo".into(),
                root.into(),
                "--tip".into(),
                tip.into(),
                "--base".into(),
                "main".into(),
            ],
            &[(
                "PATH".to_string(),
                std::env::var("PATH").unwrap_or_default(),
            )],
            None,
        )
    }

    // Real bash: the shipped step against a gate that predates the subcommand, and one that lists it.
    #[test_id(t395y4d)]
    #[test]
    fn the_shipped_spawn_tally_half_skips_a_gate_that_predates_it_and_runs_one_that_lists_it() {
        let d = crate::def::parse(&std::fs::read_to_string(root().join(crate::def::PATH)).unwrap())
            .unwrap();
        let half = crate::compose::chain_steps(&d.command())
            .unwrap()
            .into_iter()
            .find(|s| s.contains(" spawn-tally "))
            .unwrap();
        let t = testkit::TempDir::new("gate-old-release");
        let old = crate::USAGE
            .lines()
            .filter(|l| !l.contains("spawn-tally"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            crate::USAGE.contains("gate spawn-tally "),
            "the running gate lists it"
        );
        for (name, usage, rc) in [("old", old.as_str(), 0), ("new", crate::USAGE, 1)] {
            let bin = t.path().join(name);
            std::fs::write(bin.with_extension("usage"), usage).unwrap();
            testkit::write_exe(
                &bin,
                &format!(
                    "#!{}\n[ \"$1\" = -h ] || exit 1\ncat \"$0.usage\"\n",
                    system_paths::BIN_SH
                ),
            );
            let got = std::process::Command::new(system_paths::BIN_BASH)
                .args(["-c", &half])
                .env_clear()
                .env("PATH", system_paths::SYSTEM_PATH_MIN)
                .env("SPIRA_FIXTURE_BIN", &bin)
                .env("SPIRA_GATE_BASE", "main")
                .status()
                .unwrap();
            assert_eq!(got.code(), Some(rc), "{name}: {half}");
        }
    }

    // Real bash and git: which binary a fence process is handed.
    #[test_id(tern35q)]
    #[test]
    fn a_fence_of_the_gates_own_bin_runs_the_gate_that_is_running_it() {
        let own = std::env::current_exe().unwrap().display().to_string();
        let steps = format!("bin SPIRA_FIXTURE_BIN gate\nbin SPIRA_GUARD_BIN lifecycle-guard\nstep test \"$SPIRA_FIXTURE_BIN\" = '{own}'\nstep : \"$SPIRA_GUARD_BIN\" && test \"$SPIRA_GUARD_BIN\" = lifecycle-guard\n");
        let (_t, root, tip) = repo_with_fences("fence-own-bin", &steps);
        assert_eq!(
            fence_run(&root, &tip, "gate"),
            0,
            "the installed gate does not know a subcommand this tree adds"
        );
        assert_eq!(
            fence_run(&root, &tip, "lifecycle-guard"),
            0,
            "any other bin is the installed one by bare name"
        );
    }

    // Real bash and git: the contract is how a fence process's own exit status is read.
    #[test_id(tfysag0)]
    #[test]
    fn one_named_fence_runs_at_the_tip_and_its_exit_is_the_answer() {
        let (_t, root, tip) = repo_with_fences(
            "fence-run",
            "step bash spira/ok.sh\nstep bash spira/bad.sh\nstep bash spira/refuse.sh\n",
        );
        assert_eq!(fence_run(&root, &tip, "ok"), 0);
        assert_eq!(
            fence_run(&root, &tip, "bad"),
            1,
            "any red exit of the fence is a red"
        );
        assert_eq!(
            fence_run(&root, &tip, "refuse"),
            2,
            "a fence's refusal (75) is no verdict, not a red"
        );
        assert_eq!(
            fence_run(&root, &tip, "fence-ok"),
            2,
            "the round's `fence-` prefix is not part of the fence's name"
        );
        assert_eq!(
            fence_run(&root, &tip, "nonesuch"),
            2,
            "an unknown fence cannot be run, which is not a pass"
        );
        assert_eq!(
            fence_run(&root, "0000000000000000000000000000000000000000", "ok"),
            2,
            "a tip the repository lacks cannot be run"
        );
        let trees = testkit::git(std::path::Path::new(&root), &["worktree", "list"]);
        assert_eq!(
            trees.lines().count(),
            1,
            "the throwaway checkout is removed: {trees}"
        );
    }
}
