//! Pure logic for the `work` client: which bead a raw argv is allowed to name, and how a
//! verb typed by the dwarf becomes the richer argv spira-lc's `work` dispatch expects. `main.rs`
//! touches the environment and the socket, and [`read_tip`] git, so the rules below are covered
//! without a fixture.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
pub mod apply;
pub mod brief;
pub mod confined;
pub mod contract;
pub mod help;
pub mod landing;
pub mod mail;
pub mod packages;
pub mod reads;
pub mod reuse;
pub mod review;
pub mod scratch;
pub mod supply;
mod tip;
pub mod trusted;
use help::{refusal, R};
use spira_config::contained::{self, Left};
use std::ffi::OsStr;
use std::io;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::process::Output;
use std::time::Duration;
pub use tip::{merge_sibling_tip, read_tip};

pub const CANNOT_TELL: i32 = 2;
pub const REFUSED: i32 = 3;

pub use ::bead::looks_like_bead_id;

/// A `[[check]]` row's command, run from the worktree root with no shell.
pub fn done_argv(run: &str) -> Vec<String> {
    habits::config::argv(run, &[])
}

/// The compile a row's `build` key starts before its program, as an argv.
pub fn row_build_argv(build: Option<&str>) -> Option<Vec<String>> {
    let package = build?;
    Some(
        ["cargo", "build", "-p", package, "--bin", package]
            .map(String::from)
            .to_vec(),
    )
}

/// The program a row runs: built from the worktree when it declares `build`, otherwise resolved
/// from the release. Answers the path and whether it was built.
pub fn row_exe(
    row: &habits::config::Check,
    resolve: impl FnOnce() -> Result<std::path::PathBuf, String>,
    build: impl FnOnce(&str) -> Result<std::path::PathBuf, String>,
) -> Result<(std::path::PathBuf, bool), String> {
    match row.build.as_deref() {
        Some(package) => build(package).map(|p| (p, true)),
        None => resolve().map(|p| (p, false)),
    }
}

/// What a row has cost since `work` turned to it: crate selection, a declared build and the run.
pub struct RowClock<'a> {
    now: &'a dyn Fn() -> std::time::Duration,
    from: std::time::Duration,
}

impl<'a> RowClock<'a> {
    pub fn start(now: &'a dyn Fn() -> std::time::Duration) -> Self {
        RowClock { now, from: now() }
    }

    pub fn secs(&self) -> u64 {
        (self.now)().saturating_sub(self.from).as_secs()
    }
}

/// Monotonic time since the first call in this process.
pub fn monotonic() -> std::time::Duration {
    static ORIGIN: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    ORIGIN.get_or_init(std::time::Instant::now).elapsed()
}

/// The ref `work checks` selects the affected crates against, as `work crates` does.
pub const CHECKS_BASE: &str = "local/main";
/// The budget of a row derived from a round fence.
const FENCE_ROW_BUDGET_MS: u64 = 300_000;

/// The rows `work checks` owes for the fences the round runs before any suite: one per fence of
/// the tree's `gate.steps` (`gate::fences::list`, the list the round itself is handed), run as
/// the released `gate fence-run` on the tip, which leaves to the gate what only the branch's own
/// programs can judge. Nothing here names a fence, so a fence added to `gate.steps` is
/// checked with no second edit. A row cut at its budget is deferred to the round, which runs every
/// fence of `gate.steps` again under the fence's own limit (`round-vm` `fence_run`).
pub fn fence_rows(gate_steps: &str) -> Result<Vec<habits::config::Check>, String> {
    let def = gate::def::parse(gate_steps)?;
    Ok(gate::fences::list(&def, None)?
        .into_iter()
        .map(|f| habits::config::Check {
            run: format!(
                "gate fence-run {} --repo . --tip HEAD --base {CHECKS_BASE} --left-to-gate",
                f.name
            ),
            name: format!("fence-{}", f.name),
            budget_ms: FENCE_ROW_BUDGET_MS,
            build: None,
            deferred_to: Some("round".into()),
            needs: Vec::new(),
        })
        .collect())
}

/// The variables every row runs under: the dev shell's own, and the item it is run for, named
/// as the gate names it to its steps.
pub fn row_vars(
    shell: Option<&repo_contract::shell::ShellEnv>,
    bead: &str,
) -> Vec<(String, String)> {
    let mut vars: Vec<(String, String)> = shell
        .map(|s| s.row_vars().map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default();
    vars.push((gate::engine::BEAD_ENV.to_string(), bead.to_string()));
    vars
}

/// The `[[check]]` rows the repository declares, those that apply changes first, then one per fence
/// of its `gate.steps`, so every row that only judges sees the tip the others leave. A tree
/// with no `gate.steps` owes no fence rows; one that does not parse is refused.
pub fn declared_rows(root: &std::path::Path) -> Result<Vec<habits::config::Check>, String> {
    let read = |path: &str| match std::fs::read_to_string(root.join(path)) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{path}: {e}")),
    };
    rows_of(
        read(".spira/checks.toml")?.as_deref(),
        read(gate::def::PATH)?.as_deref(),
    )
}

/// [`declared_rows`] from the two files' texts.
pub fn rows_of(
    checks_toml: Option<&str>,
    gate_steps: Option<&str>,
) -> Result<Vec<habits::config::Check>, String> {
    let mut rows = checks_toml.map_or(Ok(Vec::new()), habits::config::parse_checks)?;
    rows.sort_by_key(|r| !apply::applies(&r.run));
    if let Some(text) = gate_steps {
        rows.extend(fence_rows(text).map_err(|e| format!("{}: {e}", gate::def::PATH))?);
    }
    Ok(rows)
}

/// The per-worktree file (under the worktree's git dir) a passing `work checks` is recorded in.
pub const CHECKS_PASS_FILE: &str = "spira-checks.pass";
/// The token in a `[[check]]` row's `run` that becomes the crates the diff affects.
pub const AFFECTED: &str = "{affected}";

/// The file under the worktree's git directory a row's record is written to.
pub const CHECKS_RECORD_FILE: &str = "spira-check-record.json";
pub const CHECKS_LOG: &str = "checks.log";

/// The crates a branch's diff affects, as `{affected}` in a `[[check]]` row expands it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Affected {
    /// A workspace-wide build input changed (root `Cargo.toml`, `Cargo.lock`, the toolchain pin,
    /// `.cargo/`): `--workspace`. Carries every workspace member, which the unit gate selects then.
    Workspace(Vec<String>),
    /// The touched crates and every transitive dependent; empty when no crate is touched.
    Crates(Vec<String>),
}

/// The workspace root `cargo metadata` reports: the tree whose sources the selection scans.
fn workspace_root(metadata_json: &str) -> Result<std::path::PathBuf, String> {
    serde_json::from_str::<serde_json::Value>(metadata_json)
        .map_err(|e| format!("cargo metadata: {e}"))?
        .get("workspace_root")
        .and_then(|r| r.as_str())
        .map(std::path::PathBuf::from)
        .ok_or_else(|| "cargo metadata: no workspace_root".to_string())
}

/// sp-8oc3xj: the round's unit tier's own selection (`testenv::unit::write_crates`, which writes
/// `target/unit-tests.crates`, calls `gate::compose::select_crates(.., true)`), so the submit
/// lint and the round check the same crates (law-test-selection-and-plan-are-one-source).
pub fn affected_scope(diff_raw: &[u8], metadata_json: &str) -> Result<Affected, String> {
    use gate::compose::{classify, parse_diff_raw, parse_metadata, select_crates, Class};
    let members = parse_metadata(metadata_json)?;
    if parse_diff_raw(diff_raw)
        .iter()
        .any(|c| classify(c, &members) == Class::Workspace)
    {
        return Ok(Affected::Workspace(
            members.into_iter().map(|m| m.name).collect(),
        ));
    }
    select_crates(
        diff_raw,
        metadata_json,
        &workspace_root(metadata_json)?,
        true,
    )
    .map(Affected::Crates)
}

/// A row's argv with `{branch}` expanded to `branch`, `{record}` to `record` and `{affected}` to
/// `--workspace` or `-p <crate>` words. `None`: the row names `{affected}` and the diff affects no
/// crate, so there is nothing for it to check.
pub fn check_argv(
    run: &str,
    affected: &Affected,
    branch: &str,
    record: &std::path::Path,
) -> Option<Vec<String>> {
    let argv = habits::config::argv(
        run,
        &[("branch", branch), ("record", &record.to_string_lossy())],
    );
    if !argv.iter().any(|t| t == AFFECTED) {
        return Some(argv);
    }
    let words: Vec<String> = match affected {
        Affected::Workspace(_) => vec!["--workspace".to_string()],
        Affected::Crates(c) if c.is_empty() => return None,
        Affected::Crates(c) => c
            .iter()
            .flat_map(|c| ["-p".to_string(), c.clone()])
            .collect(),
    };
    Some(
        argv.into_iter()
            .flat_map(|t| {
                if t == AFFECTED {
                    words.clone()
                } else {
                    vec![t]
                }
            })
            .collect(),
    )
}

/// How one `[[check]]` row ended, from its exit status alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Ok,
    Fail,
    /// Cut at its budget (`timeout`'s 124) by a row that names the stage that runs it again.
    Deferred,
}

const TIMEOUT_CUT: i32 = 124;

/// Whether a row's run was ended before it finished: `timeout`'s 124, a signal (128+N, of 64
/// signals), or no exit status at all.
pub fn cut_at_budget(code: Option<i32>) -> bool {
    code.is_none_or(|c| c == TIMEOUT_CUT || (129..=192).contains(&c))
}

pub fn row_outcome(code: i32, deferred_to: Option<&str>) -> Outcome {
    match code {
        0 => Outcome::Ok,
        TIMEOUT_CUT if deferred_to.is_some() => Outcome::Deferred,
        _ => Outcome::Fail,
    }
}

/// The failing test names a testenv unit-tier row logged: `unit-tests: N failing test(s):`, then one
/// name per line indented two spaces, each line behind testenv's `spira: batch: ` log prefix.
pub fn failing_tests(output: &str) -> Vec<String> {
    const PREFIX: &str = "spira: batch: ";
    let body = |l: &str| l.split_once(PREFIX).map_or(l, |(_, r)| r).to_string();
    let mut lines = output
        .lines()
        .map(body)
        .skip_while(|l| !(l.starts_with("unit-tests: ") && l.ends_with("failing test(s):")));
    lines.next();
    lines
        .take_while(|l| l.starts_with("  "))
        .filter(|l| !l.starts_with("   ") && !l.trim_start().starts_with("(+"))
        .map(|l| l.trim().to_string())
        .collect()
}

/// The value of `--unit-red-on-base` in a `submit`'s arguments.
pub fn unit_red_on_base<'a>(prefix: &str, args: &'a [String]) -> Option<&'a str> {
    args.iter()
        .position(|a| a == UNIT_RED_ON_BASE)
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
        .filter(|v| looks_like_bead_id(prefix, v))
}

pub const UNIT_RED_ON_BASE: &str = "--unit-red-on-base";
/// The failing test names the client appends beside [`UNIT_RED_ON_BASE`]; a caller never types it.
pub const UNIT_RED_TESTS: &str = "--unit-red-tests";
/// The `checks.log` word for a row's exit: [`row_outcome`] with a fault (exit 2, a signal, or no exit) apart from a red.
pub fn check_outcome(rc: Option<i32>, staged: bool) -> &'static str {
    match (row_outcome(rc.unwrap_or(-1), staged.then_some("stage")), rc) {
        (Outcome::Ok, _) => "pass",
        (Outcome::Deferred, _) => "deferred",
        (Outcome::Fail, Some(2 | 129..=192) | None) => "fault",
        (Outcome::Fail, _) => "red",
    }
}

/// The seconds string `bounded` takes for a row budget; a zero budget is one millisecond, never "no deadline".
pub fn bounded_deadline(budget_ms: u64) -> String {
    let ms = budget_ms.max(1);
    format!("{}.{:03}", ms / 1000, ms % 1000)
}

/// The most of one line [`last_said`] restates.
const SAID_CHARS: usize = 1200;

/// What failed row `row` ended on: its last line of stderr, else of stdout.
pub fn last_said(row: &str, stdout: &str, stderr: &str) -> Option<String> {
    // A boxed row's notices are on its own output, after what the program said.
    let notice = format!("-- {row}: {LEFT}");
    let last = |text: &str| {
        let mut lines = text.lines().rev();
        let line = lines.find(|l| !l.trim().is_empty() && !l.starts_with(&notice))?;
        Some(line.trim().chars().take(SAID_CHARS).collect::<String>())
    };
    let line = last(stderr).or_else(|| last(stdout))?;
    Some(format!("  {row}: {line}"))
}

const LEFT: &str = "left a process running";

/// What `work checks` says of the processes row `row` left running.
pub fn left_running(row: &str, left: &[Left]) -> String {
    left.iter()
        .map(|l| {
            let end = if l.survived {
                " that could not be ended"
            } else {
                ", now ended"
            };
            format!("-- {row}: {LEFT}{end}: pid {}: {}\n", l.pid, l.command)
        })
        .collect()
}

/// Runs a row's program until it ends or `budget_ms` is spent, then ends whatever it left running.
/// The budget is also spent as soon as `cut` is readable.
pub fn run_row(
    exe: &Path,
    args: &[String],
    dir: &Path,
    path_env: &OsStr,
    shell_vars: &[(String, String)],
    budget_ms: u64,
    cut: Option<OwnedFd>,
) -> io::Result<(Output, Vec<Left>)> {
    let mut program = spira_config::bounded::bounded_for(exe, &bounded_deadline(budget_ms));
    if let Some(cut) = cut {
        program.expire_when(cut);
    }
    program
        .args(args)
        .envs(shell_vars.iter().map(|(k, v)| (k, v)))
        .env("PATH", path_env)
        .current_dir(dir);
    contained::output(&mut program)
}

/// The directories a row's program resolves against: the flake shell's PATH alone when the
/// repository has a dev shell, otherwise the release dirs.
pub fn row_dirs(
    shell: Option<&repo_contract::shell::ShellEnv>,
    dirs: Vec<std::path::PathBuf>,
) -> Vec<std::path::PathBuf> {
    shell.map_or(dirs, |s| s.path_dirs())
}

/// A row's program among `dirs`, or why it is not run.
pub fn resolve_row_program(
    prog: &str,
    dirs: &[std::path::PathBuf],
) -> Result<std::path::PathBuf, String> {
    trusted::resolve(prog, dirs).ok_or_else(|| unresolved_reason(prog, dirs))
}

fn unresolved_reason(prog: &str, dirs: &[std::path::PathBuf]) -> String {
    if prog.starts_with('{') && prog.ends_with('}') {
        format!("{prog} is not a check token this release knows; the row was written for another release, so rebase onto local/main")
    } else {
        format!(
            "{prog} resolves in none of the row's directories: {}",
            trusted::join_path(dirs)
        )
    }
}

/// [`resolve_row_program`] for a row of the repository at `root`: a relative path is read from
/// there, where the row runs, and in a flake shell the reason names the shell.
pub fn row_program(
    root: &Path,
    prog: &str,
    shell: Option<&repo_contract::shell::ShellEnv>,
    dirs: &[std::path::PathBuf],
) -> Result<std::path::PathBuf, String> {
    let found = if prog.contains('/') {
        trusted::resolve(&root.join(prog).to_string_lossy(), dirs)
            .ok_or_else(|| unresolved_reason(prog, dirs))
    } else {
        resolve_row_program(prog, dirs)
    };
    found.map_err(|why| match shell {
        Some(s) => format!(
            "{prog} is not supplied by the flake dev shell of {} ({})",
            root.join("flake.nix").display(),
            s.key
        ),
        None => why,
    })
}

/// The rows of the tree at `root` whose program resolves nowhere. A `boxed` session has none to
/// tell of: its rows run on its host, and entering a dev shell needs what only the host has.
pub fn row_warnings(
    root: &Path,
    boxed: bool,
    shell: impl FnOnce() -> Result<Option<repo_contract::shell::ShellEnv>, String>,
    dirs: Vec<std::path::PathBuf>,
) -> Vec<String> {
    if boxed {
        return Vec::new();
    }
    let entered = match shell() {
        Ok(entered) => entered,
        Err(e) => {
            return vec![format!(
                "`work checks` cannot enter the repository's dev shell: {e}"
            )]
        }
    };
    let dirs = row_dirs(entered.as_ref(), dirs);
    let within = match entered {
        Some(_) => " in the repository's flake dev shell",
        None => "",
    };
    declared_rows(root)
        .unwrap_or_default()
        .into_iter()
        .filter(|r| r.build.is_none())
        .filter_map(|row| {
            let argv = done_argv(&row.run);
            let prog = argv.first()?;
            row_program(root, prog, entered.as_ref(), &dirs).is_err().then(|| {
                format!("check {:?} runs {prog:?}, which resolves nowhere{within}; `work checks` will fail it", row.name)
            })
        })
        .collect()
}

/// One row's facts, as `<run>/checks.log` states them.
pub struct CheckLine<'a> {
    pub ts: &'a str,
    pub repo: &'a str,
    pub branch: &'a str,
    pub bead: &'a str,
    pub row: &'a str,
    pub via: &'a str,
    pub rc: Option<i32>,
    pub staged: bool,
    pub ran_s: u64,
    pub budget_s: u64,
    pub record: Option<&'a gate::unitrecord::UnitRecord>,
    /// The workspace packages a compiling row recompiled and found fresh.
    pub units: Option<&'a gate::units::Units>,
    pub deferred_to: Option<&'a str>,
}

/// The `checks.log` line: fixed field order, `-` for what the row did not report.
pub fn checks_log_line(l: &CheckLine) -> String {
    fn or_dash<T: std::fmt::Display>(v: Option<T>) -> String {
        v.map_or_else(|| "-".to_string(), |v| v.to_string())
    }
    fn names(set: &std::collections::BTreeSet<String>) -> String {
        match set.is_empty() {
            true => "none".into(),
            false => set.iter().cloned().collect::<Vec<_>>().join(","),
        }
    }
    let r = l.record;
    let phases = match r {
        Some(r) => format!("build:{},test:{}", or_dash(r.build_s), or_dash(r.test_s)),
        None => "-".into(),
    };
    format!(
        "{} {} {} bead={} row={} via={} rc={} outcome={} ran={} phases={} crates={} selection={} target={} compiled={} fresh={} budget={} deferred_to={}",
        l.ts,
        l.repo,
        l.branch,
        if l.bead.is_empty() { "-" } else { l.bead },
        l.row,
        l.via,
        or_dash(l.rc),
        check_outcome(l.rc, l.staged),
        l.ran_s,
        phases,
        or_dash(r.map(|r| r.crates.len())),
        or_dash(r.and_then(|r| r.selection.as_deref())),
        or_dash(r.and_then(|r| r.target.as_deref())),
        or_dash(r.and_then(|r| r.compiled).map(|n| n.to_string()).or_else(|| l.units.map(|u| names(&u.compiled)))),
        or_dash(r.and_then(|r| r.fresh).map(|n| n.to_string()).or_else(|| l.units.map(|u| names(&u.fresh)))),
        l.budget_s,
        or_dash(l.deferred_to),
    )
}

/// What a pass of `work checks` is recorded against: the tip, the base the crates were selected
/// against, and the checks file's text.
pub fn checks_pass_key(head: &str, base: &str, checks_toml: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    checks_toml.hash(&mut h);
    format!("{head} {base} {:016x}", h.finish())
}

/// The pass key read through `git`: the tip, the fork with `CHECKS_BASE` (the landing ref moving
/// does not change what `{affected}` selected), and the checks file's text.
pub fn checks_pass_key_from(
    git: &dyn Fn(&[&str]) -> Option<String>,
    checks_toml: &str,
) -> Option<String> {
    let head = git(&["rev-parse", "HEAD"])?;
    let fork = git(&["merge-base", CHECKS_BASE, "HEAD"])?;
    Some(checks_pass_key(&head, &fork, checks_toml))
}

/// Whether `work submit` may skip the checks: they passed at this exact key and the tree holds
/// no tracked change, so what passed is the tip submitted.
pub fn checks_already_passed(recorded: Option<&str>, key: &str, clean: bool) -> bool {
    clean && recorded.map(str::trim) == Some(key)
}

/// The one enforcement point for "a verb naming any bead other than the bound one is
/// refused" (acceptance criterion): every token in the verb's own arguments is checked,
/// not just a designated slot, because a designated slot can be bypassed by whatever else
/// the model hands us. The first argument of `superseded-by` (the successor) and of `stack-on`
/// (the sibling) are the sole, deliberate exceptions: each names a *different* bead by design.
/// The flags of a target-bead verdict whose value names the follow-on bead or escalation the
/// dwarf filed: another bead by design, validated by the broker.
const TARGET_EXIT_FLAGS: &[&str] = &["--follow-on", "--escalation"];

pub fn foreign_bead_reference<'a>(
    prefix: &str,
    verb: &str,
    bound: &str,
    args: &'a [String],
) -> Option<&'a str> {
    for (i, a) in args.iter().enumerate() {
        if matches!(verb, "superseded-by" | "stack-on") && i == 0 {
            continue;
        }
        if i > 0 && verb == "submit" && args[i - 1] == UNIT_RED_ON_BASE {
            continue;
        }
        if i > 0 && verb == "file-followup" && args[i - 1] == "--blocks" {
            continue;
        }
        if i > 0
            && matches!(verb, "submit" | "done")
            && TARGET_EXIT_FLAGS.contains(&args[i - 1].as_str())
        {
            continue;
        }
        // A verdict's title, quote and reasons are a draft's words, which may name any item.
        if verb != "sheet" && looks_like_bead_id(prefix, a) && !a.eq_ignore_ascii_case(bound) {
            return Some(a);
        }
    }
    None
}

/// `work pass-done` takes no argument of the caller's: the session it names is the client's own.
pub fn pass_done_args(args: &[String], session: Option<&str>) -> Result<Vec<String>, String> {
    if let Some(extra) = args.first() {
        return Err(format!("work pass-done takes no argument, not {extra:?}"));
    }
    match session.filter(|s| !s.is_empty()) {
        Some(s) => Ok(vec!["--session".to_string(), s.to_string()]),
        None => Err(
            "work pass-done: SPIRA_DWARF is not set — only a called session finishes a pass".into(),
        ),
    }
}

/// The verbs bound to the called bead: they act on it and nothing else.
pub const BOUND_VERBS: &[&str] = &[
    "show",
    "note",
    "submit",
    "done",
    "blocked",
    "file-followup",
    "split",
    "superseded-by",
    "stack-on",
    "ack",
    "logs",
    "cite-check",
    "sheet",
    "issue",
];

/// The verbs that name their own target (sp-st0mm): reads of other beads, a lane persona's
/// writes to other beads, the operator mailbox, and the harness tools that reach bd. Which
/// persona may run which is the broker's allow table (spira-lc/src/work.rs `ALLOW`), not
/// this client's — a client-side check is one the caller could skip.
pub const LANE_VERBS: &[&str] = &[
    "ask",
    "read",
    "list",
    "search",
    "open-items",
    "note-on",
    "file",
    "sop",
    "mender",
];

pub const VERBS: &[&str] = &[
    "show",
    "note",
    "submit",
    "done",
    "blocked",
    "file-followup",
    "split",
    "superseded-by",
    "stack-on",
    "ack",
    "logs",
    "cite-check",
    "sheet",
    "issue",
    "ask",
    "read",
    "list",
    "search",
    "open-items",
    "note-on",
    "file",
    "sop",
    "mender",
];

/// What serves a verb answered in this process.
#[derive(Clone, Copy)]
pub enum Local {
    Crates,
    Test,
    StatuteCheck,
    Review,
    Law,
    Checks,
    Prime,
    Help,
}

/// Verbs answered in this process, never sent to the socket.
pub const LOCAL_VERBS: &[(&str, Local)] = &[
    ("crates", Local::Crates),
    ("test", Local::Test),
    ("statute-check", Local::StatuteCheck),
    ("review", Local::Review),
    ("law", Local::Law),
    ("checks", Local::Checks),
    ("prime", Local::Prime),
    ("help", Local::Help),
];

/// Every top-level verb `work` dispatches.
pub fn verbs() -> impl Iterator<Item = &'static str> {
    VERBS
        .iter()
        .copied()
        .chain(spira_config::verbs::names(LOCAL_VERBS))
}

/// The `-p` selection for a branch's diff: every workspace member it touches plus its direct
/// dependents — the gate's own selection (`gate::compose`), never `--workspace`. A
/// workspace-wide input (root manifest, lockfile, toolchain pin) names every member.
pub fn crates_selection(diff_raw: &[u8], metadata_json: &str) -> Result<Vec<String>, String> {
    gate::compose::select_crates(
        diff_raw,
        metadata_json,
        &workspace_root(metadata_json)?,
        false,
    )
}

/// What `work statute-check` owes for a plan: `None` when it matches no governed decision (no
/// check, no note); otherwise the full text of every statute returned, and the note recorded on
/// the bead naming the plan and the statutes. A returned statute whose text is missing from
/// the mirror is an error, never a silent omission.
pub fn statute_check_report(
    registry: &str,
    plan: &str,
    text_of: impl Fn(&str) -> Option<String>,
) -> Result<Option<(String, String)>, String> {
    let hits = bead::statute::plan_check(registry, plan)?;
    if hits.is_empty() {
        return Ok(None);
    }
    let mut out = String::new();
    for h in &hits {
        let text = text_of(&h.slug).ok_or_else(|| {
            format!(
                "{} was returned but its text is not in the statute mirror",
                h.slug
            )
        })?;
        out.push_str(&format!(
            "{} (matched {:?})\n{}\n\n",
            h.slug,
            h.matched,
            text.trim()
        ));
    }
    let slugs = hits
        .iter()
        .map(|h| h.slug.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let note = format!(
        "Statute check before a governed decision.\nPlan: {}\nReturned: {slugs}",
        plan.trim()
    );
    Ok(Some((out, note)))
}

/// The cargo target a `work checks` build writes to: the session's `CARGO_TARGET_DIR` — its owned
/// build directory (sp-ke0uk8), selectively cleaned for this worktree at lease — when it has one,
/// else the worktree's own `target/`. Never a second tree beneath it: one directory per bead.
pub fn check_target(var: Option<std::ffi::OsString>, root: &std::path::Path) -> std::path::PathBuf {
    var.map(std::path::PathBuf::from)
        .unwrap_or_else(|| root.join("target"))
}

/// `crates` as the words to append to a cargo command: `-p a -p b`, empty when nothing buildable changed.
pub fn crates_words(crates: &[String]) -> String {
    crates
        .iter()
        .map(|c| format!("-p {c}"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// The values of one cargo option in `args`: `--long v`, `--long=v`, `-s v`, `-sv` and `-s=v`.
fn option_values<'a>(args: &'a [String], long: &str, short: &str) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut words = args.iter().map(String::as_str);
    while let Some(word) = words.next() {
        if word == long || word == short {
            out.extend(words.next());
        } else if let Some(v) = word.strip_prefix(long).and_then(|v| v.strip_prefix('=')) {
            out.push(v);
        } else if let Some(v) = word.strip_prefix(short) {
            out.push(v.strip_prefix('=').unwrap_or(v));
        }
    }
    out
}

/// The words cargo itself reads: everything before `--`.
fn cargo_words(args: &[String]) -> &[String] {
    &args[..args.iter().position(|a| a == "--").unwrap_or(args.len())]
}

/// The packages `args` name with `-p`/`--package`, without any `@version`.
pub fn named_packages(args: &[String]) -> Vec<String> {
    option_values(cargo_words(args), "--package", "-p")
        .into_iter()
        .map(|v| v.split('@').next().unwrap_or(v).to_string())
        .collect()
}

fn names_a_target(args: &[String]) -> bool {
    const FLAGS: &[&str] = &[
        "--lib",
        "--bins",
        "--bin",
        "--test",
        "--tests",
        "--doc",
        "--example",
        "--examples",
        "--bench",
        "--benches",
        "--all-targets",
    ];
    cargo_words(args).iter().any(|a| {
        FLAGS
            .iter()
            .any(|f| a == f || a.strip_prefix(f).is_some_and(|r| r.starts_with('=')))
    })
}

fn enables_integration(args: &[String]) -> bool {
    let words = cargo_words(args);
    words.iter().any(|a| a == "--all-features")
        || option_values(words, "--features", "-F")
            .into_iter()
            .flat_map(|list| list.split([',', ' ']))
            .any(|f| f == "integration" || f.ends_with("/integration"))
}

/// The directories of the crates `args` run whole, unit and integration, with no target, filter or
/// other narrowing; `None` for any other run, or a package the workspace lacks.
pub fn whole_crates(args: &[String], members: &[gate::compose::Member]) -> Option<Vec<String>> {
    if !enables_integration(args) || names_a_target(args) || args.iter().any(|a| a == "--") {
        return None;
    }
    let mut words = args.iter().map(String::as_str);
    while let Some(word) = words.next() {
        match word {
            "-p" | "--package" | "--features" | "-F" => {
                words.next();
            }
            "--no-fail-fast" => {}
            w if ["-p", "--package=", "--features=", "-F"]
                .iter()
                .any(|f| w.starts_with(f) && w.len() > f.len()) => {}
            _ => return None,
        }
    }
    let mut dirs = Vec::new();
    for name in named_packages(args) {
        dirs.push(members.iter().find(|m| m.name == name)?.dir.clone());
    }
    dirs.sort();
    dirs.dedup();
    (!dirs.is_empty()).then_some(dirs)
}

/// `--lib` and each bin that holds tests: `--bins` would link the `test = false` ones too. A
/// package that is no member takes `--lib --bins`, so cargo is the one to refuse it.
fn unit_targets(crates: &[String], members: &[gate::compose::Member]) -> Vec<String> {
    let selected: Vec<_> = members
        .iter()
        .filter(|m| crates.contains(&m.name))
        .collect();
    if crates.iter().any(|c| !members.iter().any(|m| m.name == *c)) {
        return vec!["--lib".into(), "--bins".into()];
    }
    let lib = selected.iter().any(|m| m.targets.lib);
    let bins = selected.iter().flat_map(|m| &m.tested_bins);
    lib.then(|| "--lib".to_string())
        .into_iter()
        .chain(bins.flat_map(|b| ["--bin".to_string(), b.clone()]))
        .collect()
}

/// The cargo commands `work test <args>` runs, in order; empty when there is nothing to test.
/// `selection` stands in for `-p` words when `args` name no package. Tests compile with
/// `integration`, as the gate does, when a selected crate declares it; without the caller's own
/// spelling of it or a target flag the run is the gate's unit tier ([`unit_targets`]). The selected crates' declared test-bins are built first, in the gate's words. `Err` is the flag that asks for the whole workspace.
pub fn test_plan(
    args: &[String],
    members: &[gate::compose::Member],
    selection: &[String],
) -> Result<Vec<Vec<String>>, String> {
    if let Some(flag) = cargo_words(args)
        .iter()
        .find(|a| *a == "--workspace" || *a == "--all")
    {
        return Err(flag.clone());
    }
    let unifier = spira_config::unit_tier::UNIFIER_PACKAGE;
    let mut crates = named_packages(args);
    let mut test = args.to_vec();
    if crates.is_empty() {
        if selection.is_empty() {
            return Ok(Vec::new());
        }
        let at = cargo_words(args).len();
        test.splice(at..at, crates_words(selection).split(' ').map(String::from));
        crates = selection.to_vec();
    }
    // It has no target, so cargo refuses `--lib` over it alone.
    if crates.iter().all(|c| c == unifier) {
        return Ok(Vec::new());
    }
    let cargo = |verb: &str, rest: Vec<String>| {
        ["cargo".to_string(), verb.to_string()]
            .into_iter()
            .chain(rest)
            .collect::<Vec<_>>()
    };
    // cargo refuses `--features integration` when no selected package declares it.
    let declares = |names: &[String]| {
        members
            .iter()
            .any(|m| m.integration && names.contains(&m.name))
    };
    let at = cargo_words(&test).len();
    let mut extra: Vec<String> = Vec::new();
    if !enables_integration(&test) {
        if declares(&crates) {
            extra.extend(["--features", "integration"].map(String::from));
        }
        if !names_a_target(&test) {
            let targets = unit_targets(&crates, members);
            if targets.is_empty() {
                return Ok(Vec::new());
            }
            extra.extend(targets);
        }
    }
    test.splice(at..at, extra);
    let mut plan = Vec::new();
    // The gate selects the feature unifier, so a build directory filled here is what it reuses.
    let named = crates.len();
    gate::compose::with_unifier(&mut crates, members);
    if crates.len() > named {
        let at = cargo_words(&test).len();
        test.splice(at..at, ["-p".to_string(), unifier.to_string()]);
    }
    let mut bins = gate::compose::test_bins_of(&crates, members);
    if !bins.is_empty() && crates.iter().any(|c| c == unifier) {
        bins.push(unifier.to_string());
    }
    if !bins.is_empty() {
        let selection = bins
            .iter()
            .map(|b| format!("-p {b}"))
            .collect::<Vec<_>>()
            .join(" ");
        let mut words = spira_config::unit_tier::bin_build_words(&selection);
        if !declares(&bins) {
            words = words.replace("--features integration ", "");
        }
        plan.push(
            ["cargo".to_string()]
                .into_iter()
                .chain(words.split_whitespace().map(String::from))
                .collect(),
        );
    }
    plan.push(cargo("test", test));
    Ok(plan)
}

fn positive_key(
    get: impl Fn(&str) -> Result<String, String>,
    k: &str,
    without: &str,
) -> Result<u64, String> {
    let v = get(k).map_err(|e| format!("{k}: {e}"))?;
    v.trim()
        .parse::<u64>()
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| format!("{k} = {v:?} must be a positive number — refusing to {without}"))
}

pub use spira_config::unit_tier::COMPILE_HANG_KEY;

/// The hang guard on each compile step; a missing, unparsable or zero value is refused by name.
pub fn compile_hang_guard(
    get: impl Fn(&str) -> Result<String, String>,
) -> Result<Duration, String> {
    positive_key(get, COMPILE_HANG_KEY, "compile with no hang guard").map(Duration::from_secs)
}

/// What a plan command compiles, as the guard's line names it.
pub fn compile_step(argv: &[String]) -> &'static str {
    match argv.get(1).map(String::as_str) {
        Some("build") => "test-bins build",
        _ => "test compile",
    }
}

/// Whether a stderr line of `argv` says its compile is over: nextest's `Starting <n> tests across`.
/// A `build` command is all compile, so none of its lines does.
pub fn ends_compile(argv: &[String], line: &str) -> bool {
    if compile_step(argv) == "test-bins build" {
        return false;
    }
    let line = forge::ports::strip_escapes(line);
    let mut words = line.split_whitespace();
    words.next() == Some("Starting")
        && words.next().is_some_and(|n| n.parse::<u64>().is_ok())
        && words.next().is_some_and(|w| w.starts_with("test"))
        && words.next() == Some("across")
}

/// The per-test deadlines of the gate, read from its keys: each is (seconds per period, periods).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TestDeadlines {
    pub unit: (u64, u64),
    pub tests: (u64, u64),
}

impl TestDeadlines {
    /// Reads the four keys through `get`; one missing, unparsable or zero is refused by name.
    pub fn read(get: impl Fn(&str) -> Result<String, String>) -> Result<TestDeadlines, String> {
        let key = |k: &str| positive_key(&get, k, "run tests with no per-test deadline");
        Ok(TestDeadlines {
            unit: (
                key("SPIRA_UNIT_TEST_DEADLINE_SECS")?,
                key("SPIRA_UNIT_TEST_DEADLINE_PERIODS")?,
            ),
            tests: (
                key("SPIRA_INTEGRATION_TEST_DEADLINE_SECS")?,
                key("SPIRA_INTEGRATION_TEST_DEADLINE_PERIODS")?,
            ),
        })
    }

    /// The nextest config that applies them, the gate's own text.
    pub fn config(&self, wrapped: bool) -> String {
        spira_config::unit_tier::nextest_config_wrapping(
            self.unit,
            self.tests,
            &Default::default(),
            wrapped.then_some("debug"),
        )
    }

    /// The seconds a test of nextest binary `binary` runs before it is ended: a `tests/` target is
    /// `<crate>::<target>`, a lib is `<crate>`, a bin `<crate>::bin/<name>`.
    pub fn secs_of(&self, binary: &str) -> u64 {
        let (s, p) = match binary.split_once("::") {
            Some((_, rest)) if !rest.starts_with("bin/") => self.tests,
            _ => self.unit,
        };
        s * p
    }
}

/// The words the wrapper is probed with: what the nextest `config` has it take ahead of a
/// command, then a command that succeeds at once. `None` when the config names no wrapper.
pub fn wrapper_probe(config: &str) -> Option<Vec<String>> {
    let line = config.lines().find(|l| l.contains("command-line = "))?;
    let line = line.split('"').nth(1)?;
    let mut words: Vec<String> = line.split_whitespace().skip(1).map(String::from).collect();
    words.push("true".into());
    Some(words)
}

/// `cargo test <rest>` as the nextest run that ends a test at its deadline; any other command as it is.
pub fn nextest_words(argv: &[String], config: &std::path::Path) -> Vec<String> {
    match argv {
        [cargo, test, rest @ ..] if cargo == "cargo" && test == "test" => {
            ["cargo", "nextest", "run", "--config-file"]
                .map(String::from)
                .into_iter()
                .chain([config.display().to_string(), "--no-fail-fast".to_string()])
                .chain(rest.iter().cloned())
                .collect()
        }
        _ => argv.to_vec(),
    }
}

/// One line per test the nextest `log` shows ended at its deadline.
pub fn ended_at_deadline(log: &str, deadlines: &TestDeadlines) -> Vec<String> {
    spira_config::unit_tier::results(&forge::ports::strip_escapes(log))
        .into_iter()
        .filter(|t| t.outcome == spira_otel::testresult::Outcome::Timeout)
        .map(|t| {
            format!(
                "work test: {} {} was ended at the deadline of {} seconds",
                t.binary,
                t.name,
                deadlines.secs_of(&t.binary)
            )
        })
        .collect()
}

/// Runs `plan` in order through `run`, which answers a command's exit code. The first non-zero
/// code ends the run and is the result.
pub fn run_plan<E>(
    plan: &[Vec<String>],
    mut run: impl FnMut(&[String]) -> Result<i32, E>,
) -> Result<i32, E> {
    for argv in plan {
        let code = run(argv)?;
        if code != 0 {
            return Ok(code);
        }
    }
    Ok(0)
}

/// The tokens the client appends itself; a caller typing one could otherwise name another
/// persona (`--actor`) or smuggle a body (`--stdin`) past the broker's trailer parse.
pub const RESERVED: &[&str] = &["--actor", "--stdin", "--writer", UNIT_RED_TESTS];

/// A bound verb needs `SPIRA_WORK_BEAD_ID`, except `source-verdict show <request>`, which names
/// what it reads; a lane verb runs unbound too (a lane persona
/// has no bead of its own), and sends `-` in the bound slot.
pub fn needs_binding(verb: &str, _args: &[String]) -> bool {
    BOUND_VERBS.contains(&verb)
}

/// The flags whose value is a file the BROKER cannot read (it is another user, in another
/// directory): the client reads it and sends it as the request's stdin instead.
const FILE_FLAGS: &[&str] = &["--body-file", "--reason-file", "--why"];

/// Turns the caller's file and `-` arguments into the one body the request carries: a
/// `--body-file F` (F not `-`) is read here and becomes `--body-file -`; a lone `-` (or a
/// file flag's `-`) reads stdin. At most one body per request. Pure but for the two readers.
pub fn collect_body(
    args: &[String],
    read_file: impl Fn(&str) -> Result<String, String>,
    read_stdin: impl FnOnce() -> Result<String, String>,
) -> Result<(Vec<String>, Option<String>), String> {
    let mut out = Vec::with_capacity(args.len());
    let mut body: Option<String> = None;
    let mut want_stdin = false;
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if FILE_FLAGS.contains(&a.as_str()) {
            if let Some(path) = args.get(i + 1).filter(|p| p.as_str() != "-") {
                if body.is_some() || want_stdin {
                    return Err(refusal(
                        R::TwoBodies,
                        "",
                        &[("detail", &format!(" ({a} {path})"))],
                    ));
                }
                body = Some(read_file(path).map_err(|e| {
                    refusal(R::BodyRead, "", &[("err", &format!("reading {path}: {e}"))])
                })?);
                out.extend([a.clone(), "-".to_string()]);
                i += 2;
                continue;
            }
        }
        if a == "-" {
            if body.is_some() || want_stdin {
                return Err(refusal(R::TwoBodies, "", &[("detail", "")]));
            }
            want_stdin = true;
        }
        out.push(a.clone());
        i += 1;
    }
    if want_stdin {
        body =
            Some(read_stdin().map_err(|e| {
                refusal(R::BodyRead, "", &[("err", &format!("reading stdin: {e}"))])
            })?);
    }
    Ok((out, body))
}

/// `mender diagnose|outcome` and `mender death verdict` and `mender hold verdict` always carry their text on stdin; a lone `-` is dropped, since the
/// mender tool takes no such argument.
pub fn collect_mender_body(
    args: &[String],
    read_stdin: impl FnOnce() -> Result<String, String>,
) -> Result<(Vec<String>, Option<String>), String> {
    let verdict = matches!(args.first().map(String::as_str), Some("death" | "hold"))
        && args.get(1).map(String::as_str) == Some("verdict");
    if !verdict
        && !matches!(
            args.first().map(String::as_str),
            Some("diagnose" | "outcome")
        )
    {
        return Ok((args.to_vec(), None));
    }
    let rest: Vec<String> = args.iter().filter(|a| a.as_str() != "-").cloned().collect();
    let body = read_stdin()
        .map_err(|e| refusal(R::BodyRead, "", &[("err", &format!("reading stdin: {e}"))]))?;
    Ok((rest, Some(body)))
}

/// The body and arguments for `verb`: the one entry `main` calls. `mender` always carries stdin
/// as the body, and so does `sheet` unless a file flag names it. The store's
/// note parser takes a `-` where the body goes and no file flag.
pub fn gather_body(
    verb: &str,
    args: &[String],
    read_file: impl Fn(&str) -> Result<String, String>,
    read_stdin: impl FnOnce() -> Result<String, String>,
) -> Result<(Vec<String>, Option<String>), String> {
    match verb {
        "mender" => collect_mender_body(args, read_stdin),
        "sheet" => {
            let mut args = args.to_vec();
            if !args.iter().any(|a| FILE_FLAGS.contains(&a.as_str())) {
                args.retain(|a| a != "-");
                args.push("-".into());
            }
            let (_, body) = collect_body(&args, read_file, read_stdin)?;
            Ok((Vec::new(), body))
        }
        _ => {
            let (mut args, body) = collect_body(args, read_file, read_stdin)?;
            if body.is_some() && verb == "note" {
                if let Some(at) = args.iter().position(|a| FILE_FLAGS.contains(&a.as_str())) {
                    args.remove(at);
                }
            }
            Ok((args, body))
        }
    }
}

/// Builds the argv `work.rs` on the server expects: `[bound, verb, ...]`. Evidence the
/// dwarf's own environment must supply (git's HEAD for `submit`, the actor) is threaded in
/// by the caller, already computed — this function only assembles the wire request, it
/// never reaches out for anything itself.
pub fn build_request(
    prefix: &str,
    bound: &str,
    verb: &str,
    verb_args: &[String],
    tip: Option<&str>,
    actor: &str,
) -> Result<Vec<String>, String> {
    build_request_with_body(prefix, bound, verb, verb_args, tip, actor, None)
}

/// [`build_request`], with the body [`collect_body`] gathered carried as `--stdin <text>`
/// just before the client's own `--actor`.
pub fn build_request_with_body(
    prefix: &str,
    bound: &str,
    verb: &str,
    verb_args: &[String],
    tip: Option<&str>,
    actor: &str,
    body: Option<&str>,
) -> Result<Vec<String>, String> {
    build_request_in(prefix, bound, verb, verb_args, tip, actor, body, None)
}

/// [`build_request_with_body`], with the build directory the client owns: `submit` carries it
/// as `--build-dir`, so the gate builds where the builder built. `prefix` is the installation's
/// `spira.id_prefix`; a lane verb never consults it.
#[allow(clippy::too_many_arguments)]
pub fn build_request_in(
    prefix: &str,
    bound: &str,
    verb: &str,
    verb_args: &[String],
    tip: Option<&str>,
    actor: &str,
    body: Option<&str>,
    build_dir: Option<&str>,
) -> Result<Vec<String>, String> {
    if !VERBS.contains(&verb) {
        return Err(refusal(
            R::UnknownVerb,
            "",
            &[("verb", verb), ("want", &VERBS.join(", "))],
        ));
    }
    if let Some(r) = verb_args.iter().find(|a| RESERVED.contains(&a.as_str())) {
        return Err(refusal(R::ReservedFlag, verb, &[("flag", r)]));
    }
    if matches!(verb, "file-followup" | "split") && verb_args.iter().any(|a| a == "--for") {
        return Err(refusal(R::ForFlag, verb, &[]));
    }
    if !needs_binding(verb, verb_args) {
        let mut req = vec!["work".to_string(), bound.to_string(), verb.to_string()];
        req.extend(verb_args.iter().cloned());
        if let Some(b) = body {
            req.extend(["--stdin".to_string(), b.to_string()]);
        }
        req.extend(["--actor".to_string(), actor.to_string()]);
        return Ok(req);
    }
    if !looks_like_bead_id(prefix, bound) {
        return Err(refusal(R::NotBound, verb, &[]));
    }
    if let Some(foreign) = foreign_bead_reference(prefix, verb, bound, verb_args) {
        return Err(refusal(
            R::ForeignBead,
            verb,
            &[("foreign", foreign), ("bound", bound)],
        ));
    }

    let mut req = vec!["work".to_string(), bound.to_string(), verb.to_string()];
    match verb {
        "show" => {}
        "note" | "cite-check" | "sheet" => {
            req.extend(verb_args.iter().cloned());
            if verb == "note" {
                req.extend(["--writer".to_string(), "session".to_string()]);
            }
            if let Some(b) = body {
                req.extend(["--stdin".to_string(), b.to_string()]);
            }
            if verb == "sheet" {
                req.extend(["--actor".to_string(), actor.to_string()]);
            }
        }
        "submit" => {
            let Some(tip) = tip else {
                return Err(refusal(R::SubmitNoTip, "submit", &[]));
            };
            if let Some(t) = verb_args
                .iter()
                .find(|a| matches!(a.as_str(), "--tip" | "--build-dir"))
            {
                return Err(refusal(R::SubmitTipArg, "submit", &[("flag", t)]));
            }
            req.extend(verb_args.iter().filter(|a| a.as_str() != "-").cloned());
            if let Some(b) = body {
                req.extend(["--stdin".to_string(), b.to_string()]);
            }
            req.extend(["--tip".to_string(), tip.to_string()]);
            if let Some(d) = build_dir {
                req.extend(["--build-dir".to_string(), d.to_string()]);
            }
            req.extend(["--actor".to_string(), actor.to_string()]);
        }
        "file-followup" | "split" => {
            // The dwarf supplies only the title (design §3.5's surface has no --for): the
            // layer files as the same persona the dwarf itself is running as, the same
            // identity --actor already carries.
            req.extend(verb_args.iter().cloned());
            req.extend(["--for".to_string(), actor.to_string()]);
            if let Some(b) = body {
                req.extend(["--stdin".to_string(), b.to_string()]);
            }
            req.extend(["--actor".to_string(), actor.to_string()]);
        }
        "done" | "blocked" | "superseded-by" | "ack" | "logs" | "issue" => {
            req.extend(verb_args.iter().cloned());
            req.extend(["--actor".to_string(), actor.to_string()]);
        }
        "stack-on" => {
            if let Some(t) = verb_args.iter().find(|a| a.as_str() == "--tip") {
                return Err(refusal(R::ReservedFlag, "stack-on", &[("flag", t)]));
            }
            req.extend(verb_args.iter().cloned());
            if let Some(merged) = tip {
                req.extend(["--tip".to_string(), merged.to_string()]);
            }
            req.extend(["--actor".to_string(), actor.to_string()]);
        }
        _ => unreachable!(),
    }
    Ok(req)
}

/// What `work law [<part> | <part>.<n> | §<part>.<n> | <slug>]` prints, read from the statute book
/// directory `law`. `Err` carries the Part list when nothing matches.
pub fn law_view(law: &std::path::Path, arg: Option<&str>) -> Result<String, (String, String)> {
    let index = std::fs::read_to_string(law.join("index.md")).map_err(|e| {
        (
            format!("{}: {e}", law.join("index.md").display()),
            String::new(),
        )
    })?;
    let Some(arg) = arg else { return Ok(index) };
    let miss = || {
        (
            format!("no Part or section '{arg}'; the Parts are:"),
            index.clone(),
        )
    };
    let entries = |dir: &std::path::Path| -> Vec<(String, std::path::PathBuf)> {
        let mut v: Vec<_> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
            .collect();
        v.sort();
        v
    };
    let key_of = |name: &str| name.split_once('-').map(|(k, _)| k.to_string());
    let part_dir = |n: &str| {
        entries(law)
            .into_iter()
            .find(|(name, p)| p.is_dir() && key_of(name).as_deref() == Some(n))
    };
    let read = |p: &std::path::Path| {
        std::fs::read_to_string(p).map_err(|e| (format!("{}: {e}", p.display()), String::new()))
    };
    if arg.chars().all(|c| c.is_ascii_digit()) && !arg.is_empty() {
        let (_, dir) = part_dir(arg).ok_or_else(miss)?;
        return read(&dir.join("index.md"));
    }
    let by_slug = |slug: &str| {
        let want = format!("{slug}.md");
        entries(law)
            .into_iter()
            .filter(|(_, p)| p.is_dir())
            .find_map(|(_, dir)| {
                entries(&dir)
                    .into_iter()
                    .find(|(name, _)| name.split_once('-').is_some_and(|(_, rest)| rest == want))
                    .map(|(_, f)| f)
            })
    };
    if let Some(toc) = std::fs::read_to_string(law.join("toc.toml"))
        .ok()
        .and_then(|t| rule::code::parse_toc(&t).ok())
    {
        let pointers = match std::fs::read_to_string(law.join("pointers.toml")) {
            Ok(t) => rule::code::parse_pointers(&t).map_err(|e| (e, String::new()))?,
            Err(_) => rule::code::Pointers::default(),
        };
        return match rule::code::resolve(&toc, &pointers, arg) {
            Ok(r) => {
                let file = by_slug(&r.slug).ok_or_else(miss)?;
                let body = read(&file)?;
                Ok(r.hops.iter().fold(String::new(), |acc, h| acc + h + "\n")
                    + &if r.hops.is_empty() {
                        body
                    } else {
                        format!("\n{body}")
                    })
            }
            Err(rule::code::Miss::Cycle(c)) => {
                Err((format!("pointers form a cycle: {c}"), String::new()))
            }
            Err(rule::code::Miss::Unknown) => Err(miss()),
        };
    }
    if let Some((part, n)) = arg.split_once('.') {
        if !part.is_empty() && !n.is_empty() && arg.chars().all(|c| c.is_ascii_digit() || c == '.')
        {
            let (_, dir) = part_dir(part).ok_or_else(miss)?;
            let (_, file) = entries(&dir)
                .into_iter()
                .find(|(name, _)| key_of(name).as_deref() == Some(arg))
                .ok_or_else(miss)?;
            return read(&file);
        }
    }
    by_slug(&format!("law-{}", arg.strip_prefix("law-").unwrap_or(arg)))
        .ok_or_else(miss)
        .and_then(|f| read(&f))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| w.to_string()).collect()
    }

    #[test_id(tl7k2qd)]
    #[test]
    fn what_a_boxed_row_ended_on_is_not_the_notice_of_what_it_left_running() {
        let left = [Left {
            pid: 7,
            command: "srv".into(),
            survived: false,
        }];
        let out = format!("boom\n{}", left_running("unit", &left));
        assert_eq!(last_said("unit", &out, ""), Some("  unit: boom".into()));
    }

    #[test_id(tco9iw5)]
    #[test]
    fn a_rows_variables_never_enforce_purity_without_a_build_top() {
        let shell = repo_contract::shell::parse_dev_env(
            r#"{"variables":{
                "PATH":{"type":"exported","value":"tools"},
                "NIX_BUILD_TOP":{"type":"exported","value":"top"},
                "NIX_ENFORCE_PURITY":{"type":"exported","value":"1"},
                "NIX_STORE":{"type":"exported","value":"store"}}}"#,
        )
        .unwrap();
        let process = row_vars(Some(&shell), "sp-3m1p9");
        let build: Vec<(String, String)> = shell
            .row_vars()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        for vars in [process, build] {
            let get = |key: &str| vars.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str());
            assert_eq!(get("NIX_BUILD_TOP"), None);
            assert_ne!(get("NIX_ENFORCE_PURITY"), Some("1"));
            assert_eq!(get("NIX_STORE"), Some("store"));
        }
    }

    #[test_id(tsfkk6j)]
    #[test]
    fn the_wrapper_is_probed_with_the_words_the_config_has_it_take() {
        let d = TestDeadlines {
            unit: (7, 3),
            tests: (11, 4),
        };
        assert_eq!(
            wrapper_probe(&d.config(true)),
            Some(argv(&["7", "3", "true"]))
        );
        assert_eq!(wrapper_probe(&d.config(false)), None);
    }

    #[test_id(t9sqdp1)]
    #[test]
    fn a_verb_naming_another_bead_is_refused_and_the_bound_bead_is_not() {
        let own = argv(&["sp-3m1p9", "hello"]);
        assert_eq!(foreign_bead_reference("sp", "note", "sp-3m1p9", &own), None);
        let other = argv(&["sp-zzzzz"]);
        assert_eq!(
            foreign_bead_reference("sp", "note", "sp-3m1p9", &other),
            Some("sp-zzzzz")
        );
        assert_eq!(
            foreign_bead_reference("sp", "stack-on", "sp-3m1p9", &other),
            None
        );
    }

    #[test_id(t6c8zdz)]
    #[test]
    fn an_unknown_verb_builds_no_request() {
        let err = build_request("sp", "sp-3m1p9", "no-such-verb", &[], None, "dwarf")
            .expect_err("unknown verb");
        assert!(err.contains("no-such-verb"), "{err}");
    }

    #[test_id(tlm84sz)]
    #[test]
    fn a_submit_with_a_refutation_carries_its_stdin_text_beside_the_flag_and_not_the_dash() {
        let args: Vec<String> = ["--refutes", "tnew0001:3", "-"]
            .iter()
            .map(|a| a.to_string())
            .collect();
        let req = build_request_with_body(
            "sp",
            "sp-3m1p9",
            "submit",
            &args,
            Some("abc"),
            "dwarf",
            Some("the clock is a parameter"),
        )
        .unwrap();
        let at = |f: &str| req.iter().position(|a| a == f).unwrap();
        assert_eq!(req[at("--refutes") + 1], "tnew0001:3");
        assert_eq!(req[at("--stdin") + 1], "the clock is a parameter");
        assert!(!req.iter().any(|a| a == "-"), "{req:?}");
        assert_eq!(req[at("--tip") + 1], "abc");
    }

    fn selection_fixture() -> (testkit::TempDir, String) {
        let t = testkit::TempDir::new("work-selection");
        for (rel, text) in [
            ("a/src/x.rs", ""),
            ("b/src/lib.rs", ""),
            (
                "b/tests/t.rs",
                "fn f() { let _ = include_str!(\"../../a/src/x.rs\"); }\n",
            ),
        ] {
            let p = t.path().join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }
        let root = t.path().display();
        let json = format!(
            r#"{{"workspace_root":"{root}","workspace_members":["a","b"],"packages":[
            {{"id":"a","name":"a","manifest_path":"{root}/a/Cargo.toml","dependencies":[]}},
            {{"id":"b","name":"b","manifest_path":"{root}/b/Cargo.toml","dependencies":[]}}]}}"#
        );
        (t, json)
    }

    #[test_id(thd4z2d)]
    #[test]
    fn the_selection_scans_the_workspace_root_the_metadata_names_and_refuses_one_without() {
        let (_t, json) = selection_fixture();
        let raw = b":100644 100644 aaa bbb M\0a/src/x.rs\0";
        assert_eq!(crates_selection(raw, &json).unwrap(), ["a", "b"]);
        assert!(matches!(
            affected_scope(raw, &json),
            Ok(Affected::Crates(c)) if c == ["a", "b"]
        ));
        let no_root = json.replace("workspace_root", "elsewhere");
        assert!(crates_selection(raw, &no_root).is_err());
    }

    #[test_id(tdqi9cn)]
    #[test]
    fn the_spira_lint_row_of_this_trees_checks_starts_no_compiler() {
        let root = testkit::manifest_dir().join("..");
        let rows = habits::config::load_checks(&root).unwrap();
        let row = rows.iter().find(|r| r.name == "spira-lint").unwrap();
        let started = std::cell::RefCell::new(Vec::<String>::new());
        let (_, built) = row_exe(
            row,
            || {
                started.borrow_mut().push(done_argv(&row.run)[0].clone());
                Ok("release-gate".into())
            },
            |package| {
                started
                    .borrow_mut()
                    .push(row_build_argv(Some(package)).unwrap().join(" "));
                Ok("tree-gate".into())
            },
        )
        .unwrap();
        assert!(!built, "{started:?}");
        assert_eq!(*started.borrow(), ["gate"]);
    }

    #[test_id(tfq3m8w)]
    #[test]
    fn every_fence_row_of_this_trees_gate_steps_resolves_from_the_release_and_starts_no_build() {
        let root = testkit::manifest_dir().join("..");
        let rows = declared_rows(&root).unwrap();
        let fences: Vec<_> = rows
            .iter()
            .filter(|r| r.name.starts_with("fence-"))
            .collect();
        assert!(fences.len() >= 7, "{}", fences.len());
        for row in fences {
            let started = std::cell::RefCell::new(Vec::<String>::new());
            let (_, built) = row_exe(
                row,
                || {
                    started.borrow_mut().push(done_argv(&row.run)[0].clone());
                    Ok("release-gate".into())
                },
                |package| {
                    started
                        .borrow_mut()
                        .push(row_build_argv(Some(package)).unwrap().join(" "));
                    Ok("tree-gate".into())
                },
            )
            .unwrap();
            assert!(!built, "{}: {started:?}", row.name);
            assert_eq!(*started.borrow(), ["gate"], "{}", row.name);
        }
    }

    #[test_id(tn5r2ej)]
    #[test]
    fn the_seconds_of_a_row_include_its_crate_selection_and_its_build() {
        let t = std::cell::Cell::new(std::time::Duration::from_secs(100));
        let now = || t.get();
        let advance = |s: u64| t.set(t.get() + std::time::Duration::from_secs(s));
        let clock = RowClock::start(&now);
        advance(7);
        let row = habits::config::Check {
            name: "r".into(),
            run: "r {affected}".into(),
            budget_ms: 1000,
            build: Some("r".into()),
            deferred_to: None,
            needs: Vec::new(),
        };
        row_exe(
            &row,
            || unreachable!("a row that declares build is built"),
            |_| {
                advance(11);
                Ok("r".into())
            },
        )
        .unwrap();
        advance(3);
        assert_eq!(clock.secs(), 21);
    }

    #[test_id(tgu21eb)]
    #[test]
    fn the_verbs_stated_are_the_verbs_dispatch_accepts() {
        let accepts = |verb: &str| {
            spira_config::verbs::find(LOCAL_VERBS, verb).is_some()
                || !build_request("sp", "sp-abc12", verb, &[], None, "a")
                    .err()
                    .is_some_and(|e| e.contains("unknown verb"))
        };
        for v in verbs() {
            assert!(accepts(v), "{v}");
        }
        assert!(!accepts("no-such-verb"));
    }

    #[test_id(te6fss2)]
    #[test]
    fn a_default_test_run_names_no_target_that_holds_no_test() {
        let member = |name: &str, lib: bool, tested: &[&str]| gate::compose::Member {
            name: name.into(),
            targets: gate::compose::Targets {
                lib,
                bin: true,
                test: false,
            },
            bins: vec!["skipped".into()],
            tested_bins: tested.iter().map(|b| b.to_string()).collect(),
            ..Default::default()
        };
        let members = [member("a", true, &["tool"]), member("b", false, &[])];
        let run = |packages: &[&str]| {
            let selection: Vec<String> = packages.iter().map(|p| p.to_string()).collect();
            test_plan(&[], &members, &selection)
                .unwrap()
                .pop()
                .map(|c| c.join(" "))
        };
        assert_eq!(
            run(&["a", "b"]).unwrap(),
            "cargo test -p a -p b --lib --bin tool"
        );
        assert_eq!(run(&["b"]), None);
        assert!(run(&["nobody"]).unwrap().ends_with(" --lib --bins"));
    }

    #[test_id(tw9c5rh)]
    #[test]
    fn a_boxed_session_is_warned_of_nothing_and_enters_no_dev_shell() {
        let root = testkit::TempDir::new("work-row-warnings");
        std::fs::create_dir(root.join(".spira")).unwrap();
        std::fs::write(
            root.join(".spira/checks.toml"),
            "[[check]]\nname = \"a\"\nrun = \"nowhere-tool\"\nbudget_ms = 1\n",
        )
        .unwrap();
        let refused = || Err("no key".to_string());
        let said = row_warnings(&root, false, refused, Vec::new());
        assert!(said[0].contains("cannot enter"), "{said:?}");
        let said = row_warnings(&root, false, || Ok(None), Vec::new());
        assert!(said[0].contains("nowhere-tool"), "{said:?}");
        let never = || -> Result<Option<repo_contract::shell::ShellEnv>, String> {
            panic!("a box cannot enter a dev shell")
        };
        assert!(row_warnings(&root, true, never, Vec::new()).is_empty());
    }
}
