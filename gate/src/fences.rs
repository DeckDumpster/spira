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

#[cfg(test)]
thread_local!(static SAID: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) });

/// A line fence-run prints for its caller; tests read it back to explain an exit.
macro_rules! said {
    ($($a:tt)*) => {{
        let line = format!($($a)*);
        eprintln!("{line}");
        #[cfg(test)]
        SAID.with(|s| s.borrow_mut().push(line));
    }};
}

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

/// `gate fence-run <name> --repo <root> --tip <sha> --base <ref> [--left-to-gate]`: one fence of the tip's own
/// `gate.steps`, run in a clone at the tip, thrown away unless `CARGO_TARGET_DIR` keeps it ([`kept_trees`]). A bin the fence reads is the installed
/// one by bare name, except the gate itself; the round, which builds the tree's own, is what
/// finally judges. Exit 0 the
/// fence passed, 1 it failed, 2 it could not be run (unknown name, no checkout, a program the
/// fence reads that the release lacks, or the fence itself refusing with 75).
///
/// `--left-to-gate` is `work checks`' alone: a finding of a check whose own source the branch
/// changes, and a step calling a `gate` subcommand this gate does not list, pass with a line
/// saying the gate judges them with the branch's own program, and a step is told of it, so the
/// testenv image step defers a cold build to the round. Without it each is what it is.
pub fn run_main(args: &[String]) -> i32 {
    let trees = kept_trees(std::env::var("CARGO_TARGET_DIR").ok().as_deref());
    match spira_config::release_env::child_path_env_for_process() {
        Ok(envs) => run_with(args, &envs, trees.as_deref()),
        Err(e) => {
            said!("gate fence-run: {e}");
            2
        }
    }
}

fn run_with(args: &[String], envs: &[(String, String)], trees: Option<&Path>) -> i32 {
    const USAGE: &str =
        "usage: gate fence-run <name> --repo <root> --tip <sha> --base <ref> [--left-to-gate]";
    let (mut name, mut repo, mut tip, mut base) = (None, None, None, None);
    let mut left_to_gate = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--left-to-gate" => left_to_gate = true,
            "--repo" => repo = it.next().cloned(),
            "--tip" => tip = it.next().cloned(),
            "--base" => base = it.next().cloned(),
            n if !n.starts_with('-') && name.is_none() => name = Some(n.to_string()),
            _ => {
                said!("{USAGE}");
                return 2;
            }
        }
    }
    let (Some(name), Some(repo), Some(tip), Some(base)) = (name, repo, tip, base) else {
        said!("{USAGE}");
        return 2;
    };
    let checkout = match Checkout::of(&repo, &tip, &name, trees) {
        Ok(c) => c,
        Err(e) => {
            said!("gate fence-run: cannot check out {tip} in {repo}: {e}");
            return 2;
        }
    };
    let judge = left_to_gate.then_some(Judge {
        repo: &repo,
        tip: &tip,
    });
    run_in(&checkout.tree, &name, &base, envs, judge.as_ref())
}

/// What `--left-to-gate` needs to read the branch's diff.
struct Judge<'a> {
    repo: &'a str,
    tip: &'a str,
}

/// A fence's program sources: a finding from the released program is the branch's own to judge
/// when the branch changes one of them. With a subcommand, only that step of the fence is the
/// program; a finding from any other step of it is never excused.
struct OwnSources {
    fence: &'static str,
    subcommand: Option<&'static str>,
    sources: &'static [&'static str],
}

const OWN_SOURCES: &[OwnSources] = &[
    OwnSources {
        fence: "lifecycle-guard",
        subcommand: None,
        sources: &["lifecycle-guard/src/"],
    },
    OwnSources {
        fence: "gate",
        subcommand: Some("fixture-config"),
        sources: &["gate/src/fixture.rs", "spira-config/src/"],
    },
];

fn own_sources(fence: &str) -> Option<&'static OwnSources> {
    OWN_SOURCES.iter().find(|o| o.fence == fence)
}

fn changed_paths(repo: &str, base: &str, tip: &str) -> Result<Vec<String>, String> {
    // batch-job: one local diff
    let out = spira_config::bounded::bounded_for("git", "60")
        .args(["-C", repo, "diff", "--name-only", "-z"])
        .arg(format!("{base}...{tip}"))
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .map_err(|e| format!("git: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git diff {base}...{tip}: {} {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .split('\0')
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .collect())
}

/// The changed file that is the source of fence `name`'s program, if the diff can be read and
/// holds one. An unreadable diff excuses nothing.
fn changed_own_source(name: &str, paths: Result<Vec<String>, String>) -> Option<String> {
    let sources = own_sources(name)?.sources;
    paths
        .ok()?
        .into_iter()
        .find(|p| sources.iter().any(|s| p.starts_with(s)))
}

fn elements(step: &str) -> Vec<String> {
    crate::compose::chain_steps(step).unwrap_or_else(|| vec![step.to_string()])
}

/// The `gate` subcommand an element of a step starts with, as `"$VAR" <word>`.
fn called_subcommand(element: &str, gate_var: &str) -> Option<String> {
    let call = [format!("\"${gate_var}\""), format!("\"${{{gate_var}}}\"")];
    let rest = call
        .iter()
        .find_map(|c| element.trim_start().strip_prefix(c.as_str()))?;
    let word = rest.split_whitespace().next()?;
    (!word.starts_with('-')).then(|| word.to_string())
}

fn left_line(name: &str) -> String {
    format!(
        "gate fence-run: {name}: {} was not run here; it is {}",
        crate::spawn_tally::FENCE,
        crate::spawn_tally::JUDGED_BY
    )
}

/// An element that starts `gate spawn-tally`, a compile the gate and the round judge and a builder's pass leaves out.
fn gate_judged(element: &str, gate_var: &str) -> bool {
    [format!("\"${gate_var}\""), format!("\"${{{gate_var}}}\"")]
        .iter()
        .any(|c| element.contains(&format!("{c} {} ", crate::spawn_tally::FENCE)))
}

fn lists(usage: &str, word: &str) -> bool {
    usage.lines().any(|l| {
        let mut w = l.split_whitespace().skip_while(|w| *w != "gate");
        w.next().is_some() && w.next() == Some(word)
    })
}

/// The `gate` subcommand a step calls first, when this gate does not list it.
fn unlisted_subcommand(step: &str, gate_var: &str) -> Option<String> {
    elements(step)
        .iter()
        .find_map(|e| called_subcommand(e, gate_var))
        .filter(|word| !lists(crate::USAGE, word))
}

/// The first of `names` that no directory of `path` holds as an executable file.
fn missing_program<'a>(names: &[&'a str], path: &str) -> Option<&'a str> {
    names.iter().copied().find(|n| {
        !std::env::split_paths(path).any(|d| {
            std::fs::metadata(d.join(n)).is_ok_and(|m| {
                m.is_file()
                    && std::os::unix::fs::PermissionsExt::mode(&m.permissions()) & 0o111 != 0
            })
        })
    })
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
                static RUNS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                let run = RUNS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                root.join(format!("{TREE_PREFIX}{}-{run}-{name}", std::process::id()))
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
            said!("gate fence-run: cannot remove {}: {e}", self.tree.display());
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

/// Makes `tree` and locks it. A sweep may remove the directory before it is opened or after it
/// is locked, so the lock counts only once the path still names the locked directory.
fn claim(tree: &Path) -> std::io::Result<File> {
    claim_with(tree, || {})
}

fn claim_with(tree: &Path, mut after_create: impl FnMut()) -> std::io::Result<File> {
    loop {
        std::fs::create_dir_all(tree)?;
        after_create();
        let held = match File::open(tree) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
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
        if let Ok(opened) = File::open(entry.path()) {
            sweep_opened(&entry.path(), &opened);
        }
    }
}

/// `opened` was opened at `path` some time ago. Its lock is the owner's only while the path
/// still names it: a path re-made since is another run's, and not this lock's to remove.
fn sweep_opened(path: &Path, opened: &File) {
    if !opened.metadata().is_ok_and(|m| m.is_dir())
        || flock(opened, libc::LOCK_EX | libc::LOCK_NB).is_err()
    {
        return;
    }
    let names_opened = std::fs::metadata(path).is_ok_and(|m| {
        opened
            .metadata()
            .is_ok_and(|o| o.ino() == m.ino() && o.dev() == m.dev())
    });
    if names_opened {
        let _ = std::fs::remove_dir_all(path);
    }
}

fn run_in(
    tree: &std::path::Path,
    name: &str,
    base: &str,
    envs: &[(String, String)],
    judge: Option<&Judge>,
) -> i32 {
    let path = tree.join(crate::def::PATH);
    // The gate's own subcommands are the running binary's: the installed one may predate one
    // this tree adds, and would read its name as a branch to judge.
    let own = match std::env::current_exe() {
        Ok(exe) => format!("'{}'", exe.display().to_string().replace('\'', r"'\''")),
        Err(e) => {
            said!("gate fence-run: cannot name the running gate: {e}");
            return 2;
        }
    };
    let mut gate_var = None;
    let mut all_bins: Vec<Bin> = Vec::new();
    let mut steps: Vec<Fence> = Vec::new();
    let fences = std::fs::read_to_string(&path)
        .map_err(|e| format!("{}: {e}", path.display()))
        .and_then(|t| crate::def::parse(&t))
        .and_then(|d| {
            all_bins = d.bins.clone();
            steps = list(&d, None)?;
            gate_var = d
                .bins
                .iter()
                .find(|b| b.package == env!("CARGO_PKG_NAME"))
                .map(|b| b.var.clone());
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
            said!("gate fence-run: {e}");
            return 2;
        }
    };
    let Some(fence) = fences.iter().find(|f| f.name == name) else {
        let known: Vec<&str> = fences.iter().map(|f| f.name.as_str()).collect();
        said!(
            "gate fence-run: {name} is not a fence of this tree; its fences: {}",
            known.join(" ")
        );
        return 2;
    };
    let read_bins: Vec<String> = all_bins
        .iter()
        .filter(|b| b.package != env!("CARGO_PKG_NAME") && fence.command.contains(&b.var))
        .map(|b| b.package.clone())
        .collect();
    if let Some(word) = judge.and(gate_var.as_deref()).and_then(|v| {
        let step = steps.iter().find(|f| f.name == name)?;
        unlisted_subcommand(&step.command, v)
    }) {
        println!(
            "gate fence-run: {name}: `gate {word}` is not a subcommand of this gate; left to the gate, which judges it with the branch's own program"
        );
        return 0;
    }
    let bash = |command: &str| {
        // batch-job: the fence's own command, bounded by the caller's timeout
        std::process::Command::new("bash")
            .args(["-c", command])
            .current_dir(tree)
            .envs(crate::engine::fence_env("HEAD", base))
            .envs(envs.iter().map(|(k, v)| (k, v)))
            .env_remove("RUSTC_WRAPPER")
            .env_remove(crate::testenv_image::LEFT_TO_GATE_ENV)
            .envs(judge.map(|_| (crate::testenv_image::LEFT_TO_GATE_ENV, "1")))
            .stdin(std::process::Stdio::null())
            .counted()
            .status()
    };
    let program = own_sources(name).filter(|_| judge.is_some());
    let raw = steps
        .iter()
        .find(|f| f.name == name)
        .map_or(fence.command.as_str(), |f| f.command.as_str());
    let per_element = gate_var.as_deref().filter(|var| {
        judge.is_some()
            && (program.is_some_and(|p| p.subcommand.is_some())
                || elements(raw).iter().any(|e| gate_judged(e, var)))
    });
    let (status, excusable) = match per_element {
        Some(var) => {
            let prefix = fence.command.strip_suffix(raw).unwrap_or_default();
            let sub = program.and_then(|p| p.subcommand);
            let mut last = (bash("true"), false);
            for e in elements(raw) {
                if gate_judged(&e, var) {
                    println!("{}", left_line(name));
                    continue;
                }
                last = (bash(&format!("{prefix}{e}")), false);
                if !matches!(&last.0, Ok(s) if s.success()) {
                    last.1 =
                        sub.is_some_and(|sub| called_subcommand(&e, var).as_deref() == Some(sub));
                    break;
                }
            }
            last
        }
        None => (
            bash(&fence.command),
            program.is_some_and(|p| p.subcommand.is_none()),
        ),
    };
    match status {
        Ok(s) if s.success() => 0,
        Ok(s) if s.code() == Some(crate::engine::NOVERDICT) => {
            said!(
                "gate fence-run: {name} refused (exit {}); no verdict",
                crate::engine::NOVERDICT
            );
            2
        }
        Ok(_) => red(name, base, envs, judge.filter(|_| excusable), &read_bins),
        Err(e) => {
            said!("gate fence-run: cannot run {name}: {e}");
            2
        }
    }
}

/// A fence that exited red: a refusal when a program it reads is not in the release, else a
/// finding, which `--left-to-gate` leaves to the gate when the branch changes the check's source.
fn red(
    name: &str,
    base: &str,
    envs: &[(String, String)],
    judge: Option<&Judge>,
    read_bins: &[String],
) -> i32 {
    let path = envs
        .iter()
        .rev()
        .find(|(k, _)| k == "PATH")
        .map(|(_, v)| v.clone())
        .or_else(|| std::env::var("PATH").ok())
        .unwrap_or_default();
    let names: Vec<&str> = read_bins.iter().map(String::as_str).collect();
    if let Some(program) = missing_program(&names, &path) {
        said!("gate fence-run: refusing, {name} reads {program}, which is in none of {path}; no verdict");
        return 2;
    }
    let Some(judge) = judge else { return 1 };
    match changed_own_source(name, changed_paths(judge.repo, base, judge.tip)) {
        Some(file) => {
            println!(
                "gate fence-run: {name}: the finding above is from the released program, and this branch changes {file}; left to the gate, which judges it with the branch's own program"
            );
            0
        }
        None => 1,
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

    /// An exit with the lines fence-run said on the way to it, so a mismatch explains itself.
    struct Exit(i32, Vec<String>);

    impl PartialEq<i32> for Exit {
        fn eq(&self, other: &i32) -> bool {
            self.0 == *other
        }
    }

    impl std::fmt::Debug for Exit {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "{} (fence-run said: {:?})", self.0, self.1)
        }
    }

    fn observed(run: impl FnOnce() -> i32) -> Exit {
        SAID.with(|s| s.borrow_mut().clear());
        let code = run();
        Exit(code, SAID.with(|s| std::mem::take(&mut *s.borrow_mut())))
    }

    fn fence_run(root: &str, tip: &str, name: &str) -> Exit {
        observed(|| fence_run_unobserved(root, tip, name))
    }

    fn fence_run_unobserved(root: &str, tip: &str, name: &str) -> i32 {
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

    #[test_id(tn45azc)]
    #[test]
    fn a_sweep_that_opened_a_tree_before_its_path_was_re_made_leaves_the_live_run_its_tree() {
        let t = testkit::TempDir::new("fence-sweep-remade");
        let tree = t.path().join(format!("{TREE_PREFIX}1-gate"));
        let _old = claim(&tree).unwrap();
        let listed = File::open(&tree).unwrap();
        drop(_old);
        std::fs::remove_dir_all(&tree).unwrap();
        let _live = claim(&tree).unwrap();
        std::fs::write(tree.join("marker"), "live").unwrap();
        sweep_opened(&tree, &listed);
        assert_eq!(
            std::fs::read_to_string(tree.join("marker")).unwrap(),
            "live"
        );
    }

    #[test_id(t2eqiv3)]
    #[test]
    fn a_tree_swept_after_it_is_made_and_before_it_is_locked_is_made_again_by_its_run() {
        let t = testkit::TempDir::new("fence-sweep-unlocked");
        let tree = t.path().join(format!("{TREE_PREFIX}1-gate"));
        let mut swept = false;
        let held = claim_with(&tree, || {
            if !std::mem::replace(&mut swept, true) {
                sweep(t.path());
                assert!(!tree.exists(), "the sweep took the unlocked tree");
            }
        })
        .unwrap();
        assert!(swept && tree.is_dir());
        drop(held);
    }

    // Real git: two clones of one name held together.
    #[test_id(tlpim4p)]
    #[test]
    fn two_checkouts_of_one_name_in_one_process_hold_trees_of_their_own() {
        let (_t, root, tip) = repo_with_fences("fence-own-trees", "step bash spira/ok.sh\n");
        let a = Checkout::of(&root, &tip, "gate", None).unwrap();
        let b = Checkout::of(&root, &tip, "gate", None).unwrap();
        assert_ne!(a.tree, b.tree);
    }

    // Real bash and git: concurrent runs of one fence name in one process.
    #[test_id(t87rdfx)]
    #[test]
    fn two_runs_of_the_fence_named_gate_at_once_each_return_their_own_exit() {
        let own = std::env::current_exe().unwrap().display().to_string();
        let steps = |want: &str| {
            format!("bin SPIRA_FIXTURE_BIN gate\nstep test \"$SPIRA_FIXTURE_BIN\" = '{want}'\n")
        };
        let (_a, root_a, tip_a) = repo_with_fences("fence-par-a", &steps(&own));
        let (_b, root_b, tip_b) = repo_with_fences("fence-par-b", &steps("nonesuch"));
        for _ in 0..6 {
            let go = std::sync::Barrier::new(2);
            let (a, b) = std::thread::scope(|s| {
                let a = s.spawn(|| {
                    go.wait();
                    fence_run(&root_a, &tip_a, "gate")
                });
                let b = s.spawn(|| {
                    go.wait();
                    fence_run(&root_b, &tip_b, "gate")
                });
                (a.join().unwrap(), b.join().unwrap())
            });
            assert_eq!(a, 0);
            assert_eq!(b, 1);
        }
    }

    #[test_id(tfclrjo)]
    #[test]
    fn a_mismatched_exit_of_two_carries_the_line_fence_run_said() {
        let (_t, root, tip) = repo_with_fences("fence-said", "step bash spira/ok.sh\n");
        let got = fence_run(&root, &tip, "nonesuch");
        assert_eq!(got, 2);
        let shown = format!("{got:?}");
        assert!(
            shown.contains("nonesuch is not a fence of this tree"),
            "{shown}"
        );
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

    /// A repository whose base commit holds `gate.steps` and whose tip adds `changed`.
    fn branch_changing(
        tag: &str,
        steps: &str,
        changed: &str,
    ) -> (testkit::TempDir, String, String, String) {
        let t = testkit::TempDir::new(tag);
        let r = t.path();
        testkit::git(r, &["init", "-q", "-b", "main"]);
        std::fs::write(r.join(crate::def::PATH), steps).unwrap();
        testkit::git(r, &["add", "."]);
        testkit::git(r, &["commit", "-q", "-m", "base"]);
        let base = testkit::git(r, &["rev-parse", "HEAD"]);
        let file = r.join(changed);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "changed\n").unwrap();
        testkit::git(r, &["add", "."]);
        testkit::git(r, &["commit", "-q", "-m", "tip"]);
        let tip = testkit::git(r, &["rev-parse", "HEAD"]);
        let root = r.display().to_string();
        (t, root, base, tip)
    }

    /// `gate fence-run` as `work checks` (`left`) or the submit proof and the round's trial run it.
    fn fence_run_on(root: &str, base: &str, tip: &str, name: &str, left: bool, path: &str) -> Exit {
        observed(|| fence_run_on_unobserved(root, base, tip, name, left, path))
    }

    fn fence_run_on_unobserved(
        root: &str,
        base: &str,
        tip: &str,
        name: &str,
        left: bool,
        path: &str,
    ) -> i32 {
        let mut args: Vec<String> = [name, "--repo", root, "--tip", tip, "--base", base]
            .map(String::from)
            .to_vec();
        if left {
            args.push("--left-to-gate".into());
        }
        run_with(&args, &[("PATH".to_string(), path.to_string())], None)
    }

    fn path_with_red_guard(t: &testkit::TempDir) -> String {
        let bin = t.path().join("released-bin");
        std::fs::create_dir_all(&bin).unwrap();
        testkit::write_exe(
            bin.join("lifecycle-guard"),
            &format!(
                "#!{}\necho 'lifecycle-guard: REFUSED'\nexit 1\n",
                system_paths::BIN_SH
            ),
        );
        format!("{}:{}", bin.display(), system_paths::SYSTEM_PATH_MIN)
    }

    const GUARD_STEPS: &str =
        "bin SPIRA_GUARD_BIN lifecycle-guard\nstep \"$SPIRA_GUARD_BIN\" --gate .\n";

    // Real bash and git: fence-run checks out a clone and runs the fence in it.
    #[test_id(tcbabrl)]
    #[test]
    fn a_guard_finding_on_a_branch_that_leaves_the_guards_source_alone_fails_the_row() {
        let (t, root, base, tip) = branch_changing("fence-guard-alone", GUARD_STEPS, "docs/x.md");
        let path = path_with_red_guard(&t);
        assert_eq!(
            fence_run_on(&root, &base, &tip, "lifecycle-guard", true, &path),
            1
        );
    }

    // Real bash and git: fence-run checks out a clone and runs the fence in it.
    #[test_id(t85910t)]
    #[test]
    fn a_guard_finding_on_a_branch_that_changes_the_guards_source_passes_the_row_for_the_gate() {
        let (t, root, base, tip) = branch_changing(
            "fence-guard-changed",
            GUARD_STEPS,
            "lifecycle-guard/src/rules.rs",
        );
        let path = path_with_red_guard(&t);
        assert_eq!(
            fence_run_on(&root, &base, &tip, "lifecycle-guard", true, &path),
            0
        );
        assert_eq!(
            changed_own_source(
                "lifecycle-guard",
                Ok(vec!["a".into(), "lifecycle-guard/src/rules.rs".into()])
            )
            .as_deref(),
            Some("lifecycle-guard/src/rules.rs")
        );
    }

    // Real bash and git: fence-run checks out a clone and runs the fence in it.
    #[test_id(tydxkwk)]
    #[test]
    fn a_finding_is_still_red_for_the_submit_proof_and_the_round_trial_when_the_source_changed() {
        let (t, root, base, tip) = branch_changing(
            "fence-guard-others",
            GUARD_STEPS,
            "lifecycle-guard/src/rules.rs",
        );
        let path = path_with_red_guard(&t);
        assert_eq!(
            fence_run_on(&root, &base, &tip, "lifecycle-guard", false, &path),
            1
        );
    }

    // Real bash and git: fence-run checks out a clone and runs the fence in it.
    #[test_id(tupgars)]
    #[test]
    fn an_unreadable_diff_excuses_no_finding() {
        let (t, root, _base, tip) = branch_changing(
            "fence-guard-nodiff",
            GUARD_STEPS,
            "lifecycle-guard/src/rules.rs",
        );
        let path = path_with_red_guard(&t);
        assert_eq!(
            fence_run_on(&root, "no-such-ref", &tip, "lifecycle-guard", true, &path),
            1
        );
        assert_eq!(changed_own_source("lifecycle-guard", Err("x".into())), None);
    }

    // Real bash and git: fence-run checks out a clone and runs the fence in it.
    #[test_id(tu5bset)]
    #[test]
    fn a_fixture_config_finding_is_left_to_the_gate_only_when_its_source_changed() {
        let steps =
            "bin SPIRA_FIXTURE_BIN gate\nstep \"$SPIRA_FIXTURE_BIN\" fixture-config --tree .\n";
        for (changed, want) in [
            ("gate/src/fixture.rs", 0),
            ("spira-config/src/lib.rs", 0),
            ("gate/src/fences.rs", 1),
        ] {
            let (_t, root, base, tip) = branch_changing("fence-fixture", steps, changed);
            assert_eq!(
                fence_run_on(
                    &root,
                    &base,
                    &tip,
                    "gate",
                    true,
                    system_paths::SYSTEM_PATH_MIN
                ),
                want,
                "{changed}"
            );
            assert_eq!(
                fence_run_on(
                    &root,
                    &base,
                    &tip,
                    "gate",
                    false,
                    system_paths::SYSTEM_PATH_MIN
                ),
                1,
                "{changed}"
            );
        }
    }

    // Real bash and git: fence-run checks out a clone and runs the fence in it.
    #[test_id(t8yz69h)]
    #[test]
    fn a_finding_of_the_other_half_of_the_gate_fence_is_never_left_to_the_gate() {
        let steps =
            "bin SPIRA_FIXTURE_BIN gate\nstep \"$SPIRA_FIXTURE_BIN\" -h >/dev/null && false\n";
        let (_t, root, base, tip) =
            branch_changing("fence-other-half", steps, "spira-config/src/lib.rs");
        assert_eq!(
            fence_run_on(
                &root,
                &base,
                &tip,
                "gate",
                true,
                system_paths::SYSTEM_PATH_MIN
            ),
            1
        );
    }

    // Real bash and git: what a fence process is told of who is running it.
    #[test_id(t2z3eox)]
    #[test]
    fn a_step_is_told_it_is_left_to_the_gate_only_under_that_fence_run() {
        let var = crate::testenv_image::LEFT_TO_GATE_ENV;
        let steps = format!("step test \"${{{var}:-}}\" = 1\n");
        let (_t, root, base, tip) = branch_changing("fence-left-to-gate", &steps, "x");
        let path = system_paths::SYSTEM_PATH_MIN;
        assert_eq!(fence_run_on(&root, &base, &tip, "test", true, path), 0);
        assert_eq!(fence_run_on(&root, &base, &tip, "test", false, path), 1);
    }

    #[test_id(tlfltys)]
    #[test]
    fn a_subcommand_listed_at_the_end_of_a_usage_line_is_listed() {
        assert!(lists(
            "  gate fixture-config --tree <dir>\n  gate other\n",
            "other"
        ));
        assert!(!lists("  gate fixture-config\n", "fixture"));
    }

    // Real bash and git: fence-run checks out a clone and runs the fence in it.
    #[test_id(tzldb0l)]
    #[test]
    fn a_step_calling_a_subcommand_the_released_gate_lacks_passes_and_never_starts_the_gate_with_it(
    ) {
        let t = testkit::TempDir::new("fence-unknown-word");
        let marker = t.path().join("started");
        let steps = format!(
            "bin SPIRA_FIXTURE_BIN gate\nstep \"$SPIRA_FIXTURE_BIN\" brand-new-check --tree . && touch {}\n",
            marker.display()
        );
        let (_r, root, base, tip) = branch_changing("fence-unknown-word-repo", &steps, "x");
        assert_eq!(
            fence_run_on(
                &root,
                &base,
                &tip,
                "gate",
                true,
                system_paths::SYSTEM_PATH_MIN
            ),
            0
        );
        assert!(!marker.exists());
        assert_eq!(
            unlisted_subcommand("\"$V\" fixture-config --tree .", "V"),
            None
        );
        assert_eq!(
            unlisted_subcommand("\"$V\" brand-new-check", "V").as_deref(),
            Some("brand-new-check")
        );
        assert_eq!(unlisted_subcommand("\"$V\" -h | grep x", "V"), None);
    }

    // Real bash and git: fence-run checks out a clone and runs the fence in it.
    #[test_id(tzvs00w)]
    #[test]
    fn a_released_program_that_is_missing_is_a_refusal_naming_it_not_a_finding() {
        let (_t, root, base, tip) = branch_changing("fence-no-guard", GUARD_STEPS, "docs/x.md");
        assert_eq!(
            fence_run_on(
                &root,
                &base,
                &tip,
                "lifecycle-guard",
                true,
                system_paths::SYSTEM_PATH_MIN
            ),
            2
        );
        assert_eq!(
            missing_program(&["lifecycle-guard"], system_paths::SYSTEM_PATH_MIN),
            Some("lifecycle-guard")
        );
        assert_eq!(
            missing_program(&["sh"], system_paths::SYSTEM_PATH_MIN),
            None
        );
    }

    // Real bash and git: fence-run checks out a clone and runs the fence in it.
    #[test_id(tnoclp1)]
    #[test]
    fn work_checks_leaves_spawn_tally_to_the_gate_and_still_runs_fixture_config() {
        let t = testkit::TempDir::new("fence-spawn-left");
        let (fc, st) = (t.path().join("fc"), t.path().join("st"));
        let steps = format!(
            "bin SPIRA_FIXTURE_BIN gate\nstep bash -c 'touch {}' && {{ \"$SPIRA_FIXTURE_BIN\" spawn-tally --tree . ; touch {}; }}\n",
            fc.display(),
            st.display()
        );
        let (_r, root, base, tip) =
            branch_changing("fence-spawn-left-repo", &steps, "runtime/src/x.rs");
        let path = system_paths::SYSTEM_PATH_MIN;
        assert_eq!(fence_run_on(&root, &base, &tip, "gate", true, path), 0);
        assert!(fc.exists() && !st.exists());
        for f in [&fc, &st] {
            let _ = std::fs::remove_file(f);
        }
        assert_eq!(fence_run_on(&root, &base, &tip, "gate", false, path), 0);
        assert!(
            fc.exists() && st.exists(),
            "the gate, the submit proof and the trial run both halves"
        );
    }

    // Real bash and git: fence-run checks out a clone and runs the fence in it.
    #[test_id(tnoclp2)]
    #[test]
    fn a_fixture_config_finding_still_fails_the_row_beside_a_skipped_spawn_tally() {
        let t = testkit::TempDir::new("fence-spawn-red");
        let st = t.path().join("st");
        let steps = format!(
            "bin SPIRA_FIXTURE_BIN gate\nstep \"$SPIRA_FIXTURE_BIN\" fixture-config --tree . && {{ \"$SPIRA_FIXTURE_BIN\" spawn-tally --tree . ; touch {}; }}\n",
            st.display()
        );
        let (_r, root, base, tip) =
            branch_changing("fence-spawn-red-repo", &steps, "gate/src/fences.rs");
        let path = system_paths::SYSTEM_PATH_MIN;
        assert_eq!(fence_run_on(&root, &base, &tip, "gate", true, path), 1);
        assert!(!st.exists());
    }

    // Real bash and git: fence-run checks out a clone and runs the fence in it.
    #[test_id(tnoclp3)]
    #[test]
    fn the_shipped_gate_fence_row_skips_its_spawn_tally_half_and_the_round_runs_it() {
        let d = crate::def::parse(&std::fs::read_to_string(root().join(crate::def::PATH)).unwrap())
            .unwrap();
        let var = &d.bins.iter().find(|b| b.package == "gate").unwrap().var;
        let fence = list(&d, None)
            .unwrap()
            .into_iter()
            .find(|f| f.name == "gate")
            .unwrap();
        let half = elements(&fence.command)
            .into_iter()
            .find(|e| gate_judged(e, var))
            .unwrap();
        assert!(d.command().contains(&half), "the gate string holds it");
        let t = testkit::TempDir::new("fence-shipped-half");
        let fc = t.path().join("fc");
        let steps = format!(
            "bin {var} gate\nstep bash -c 'touch {}' && {half}\n",
            fc.display()
        );
        let (_r, root, base, tip) =
            branch_changing("fence-shipped-half-repo", &steps, "runtime/src/x.rs");
        let path = system_paths::SYSTEM_PATH_MIN;
        assert_eq!(fence_run_on(&root, &base, &tip, "gate", true, path), 0);
        assert!(fc.exists());
        std::fs::remove_file(&fc).unwrap();
        assert_eq!(fence_run_on(&root, &base, &tip, "gate", false, path), 0);
        assert!(
            fc.exists(),
            "the submit proof and the trial run the whole step"
        );
        let line = left_line("gate");
        assert!(line.contains("spawn-tally") && line.contains(crate::spawn_tally::JUDGED_BY));
    }
}
