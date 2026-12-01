//! The trial, in the order DESIGN.md "Order of the trial" gives. One way out: [`Trial::finish`].

use crate::basecache;
use crate::cert;
use crate::def::{self, Resolved};
use crate::fence;
use crate::compose::{self, Composition, Forces};
use crate::key::{self, KeyInputs};
use crate::own;
use spira_config::ejection;
use crate::machine::{self, GateState, Run};
use crate::parse::{self, Attribution};
use crate::ports::{Ctx, Merge, World};
use crate::stall;
use crate::stopped::Stopped;
use crate::tier::{self, Tier};
use crate::toolkey;
use spira_config::GateMode;
use std::path::{Path, PathBuf};

pub const PASS: i32 = 0;
pub const FAIL: i32 = 1;
pub const NOVERDICT: i32 = 75;
pub const BASEFAIL: i32 = 76;

/// `spira_gate_outcome`.
pub fn outcome(st: i32) -> &'static str {
    match st {
        PASS => "PASS",
        NOVERDICT => "NO_VERDICT",
        BASEFAIL => "BASE_FAIL",
        _ => "FAIL",
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verdict {
    pub status: i32,
    pub reason: String,
    pub msg: String,
}

/// A build directory is sound to reuse when the gate judged the tree or was cut at a cap; a
/// refusal means the target itself is suspect.
pub(crate) fn hands_on_build(vd: &Verdict) -> bool {
    vd.status != NOVERDICT || crate::publish::is_cap_reason(&vd.reason)
}

fn v(status: i32, reason: &str, msg: impl Into<String>) -> Verdict {
    Verdict {
        status,
        reason: reason.into(),
        msg: msg.into(),
    }
}

/// A FAIL THAT SAYS NOTHING AT ALL IS NO_VERDICT: it is the machinery failing to run a check.
pub fn settle(mut vd: Verdict) -> Verdict {
    if ![PASS, NOVERDICT, BASEFAIL].contains(&vd.status) && vd.msg.trim().is_empty() {
        vd.reason = format!("no-evidence:{}", vd.reason);
        vd.status = NOVERDICT;
        vd.msg = "the gate returned a failure with no output at all — that is the machinery failing to run a check, not the branch failing one".into();
    }
    vd
}

pub struct Args {
    pub home: PathBuf,
    pub branch: String,
    pub repo: Option<String>,
    /// `--release-bins` (sp-z61hj): on a PASS, build the release profile of the judged tree
    /// in the gate tree (tmpfs, through the build cache), so a hand landing ships it with
    /// `queue land-local --worktree <gate tree>` instead of rebuilding in a worktree on disk.
    pub release_bins: bool,
}

/// Records a move of the gate machine, or returns the NO_VERDICT that refuses the run.
macro_rules! mv {
    ($t:expr, $to:expr, $why:expr) => {
        if let Err(e) = $t.mv($to, $why) {
            return e;
        }
    };
}

/// What a trial's environment names itself by; gate-diag's `test.result` records read them.
pub const REPO_NAME_ENV: &str = "SPIRA_GATE_REPO_NAME";
pub const BRANCH_ENV: &str = "SPIRA_GATE_BRANCH";
pub const BEAD_ENV: &str = "SPIRA_GATE_BEAD";

/// What the finish needs to know about how far the trial got.
#[derive(Default)]
struct State {
    machine: Option<Run>,
    repo_name: String,
    repo: PathBuf,
    run: String,
    target_root: String,
    target_cap_mib: u64,
    /// yield.sh records need the repository; armed once it resolved.
    armed: bool,
    gate_log: PathBuf,
    start: u64,
    waited: u64,
    /// The tree-lock wait at millisecond precision; `waited` truncates a sub-second wait to 0.
    waited_ms: u64,
    branch_tree: String,
    branch_tip: String,
    suite: String,
    key: String,
    held_lock: bool,
    tree: Option<PathBuf>,
    tmpdir: Option<PathBuf>,
    filelist: Option<PathBuf>,
    /// The file the gate command writes its steps to (`SPIRA_GATE_STEPS`).
    steps_file: Option<PathBuf>,
    /// The file testenv appends each repo tier's status to (`SPIRA_TESTENV_TIER_EVENTS`).
    tiers_file: Option<PathBuf>,
    /// The longest declared step of the branch trial's gate command and its seconds.
    slowest_step: Option<(String, u64)>,
    /// `<test>:<red|timeout>/<green|red|timeout|unrun|held|stall>` per test the gate ran once more.
    reruns: Vec<String>,
    /// The tests the branch trial saw red, as the finish publishes them.
    red_tests: Vec<crate::publish::RedTest>,
    /// A command the trial ran calls testenv, so a `VERDICT` line in its output is testenv's.
    ran_testenv: bool,
    /// The branch trial's whole output, kept as a file when the verdict is not a PASS.
    gate_out: String,
    changed: Vec<String>,
    bead: String,
    /// The composition's label once one was chosen (DESIGN.md "Composition"); empty before.
    compose: String,
    /// (phase, wall seconds), in the order they ran; the base trial's carry a `base-` prefix.
    phases: Vec<(String, u64)>,
    /// The build phase's breakdown and cargo's report, once a unit build read one.
    build_timing: Option<(crate::buildtiming::Build, String)>,
    /// The test phase's nextest timings, once a unit test phase ran.
    unit_timings: Option<spira_config::unit_tier::UnitTimings>,
    /// The workspace members composition parsed from the merged tree; empty when it parsed none.
    members: Vec<compose::Member>,
    /// The sink of the test phase's `test.result` records, closed as the trial finishes.
    test_events: Option<spira_otel::logs::LogPush>,
    op_marks: OpMarks,
    /// The unit test phase failed and its nextest run named no test and printed no summary.
    nextest_unreported: bool,
    /// Declared test binaries the trial found absent from its target directory.
    target_vanished: Vec<String>,
    /// The `bin` target names of the crates the composition's `test_bins` name.
    test_bin_files: Vec<String>,
    /// `<at>/<digest>` of the deny list the trial ran with; empty before one was resolved.
    deny_label: String,
    /// Seconds the trial spent waiting for a slot (testenv's `queue-wait=` lines), inside
    /// the `gate` phase's wall.
    queue_secs: u64,
    /// `release` or `tree`: where the branch trial's tools came from; empty when it needs none.
    tools_from: String,
    build_dir: String,
    cold_reason: String,
    /// The tree certificate (cert.rs) a PASS writes: the merged tree judged, the revision
    /// that carries it, where verdicts live, the harness hash and the suites covered.
    merged_tree: String,
    rev: String,
    verdict_dir: PathBuf,
    harness_h: String,
    pass_suites: String,
    caller: String,
    /// The gate-run TSD row's (telemetry.rs): the mode in force and the branch's shape.
    gate_mode: String,
    branch_type: String,
    /// The gate command's PATH, set outright: the launcher's release PATH, then cargo for the
    /// tree builds (sp-31gtu). Empty until SPIRA_RELEASE has been read.
    path: String,
    /// The compiler wrapper's environment for every build the trial runs (sp-z61hj).
    build_env: Vec<(String, String)>,
    /// Cargo's jobs for every call the trial makes ([`compose::jobs`] of the host's cores).
    jobs: u64,
    /// Why the build cache cannot be used; refused only by a trial that builds (sp-z61hj).
    cache_refusal: Option<String>,
    /// What `--release-bins` builds with: HOME, SPIRA_RELEASE and the trial's timeout.
    home_dir: String,
    release: String,
    timeout: String,
    replayed: bool,
    replay_note: String,
    /// Seconds the tests have used of SPIRA_GATE_DEADLINE; builds are not charged to it.
    test_secs: u64,
    /// What the trial judged by: `testenv:<tiers>`, `gate.steps`, `column`, `syntax`; `-` before it resolved.
    ran: String,
}

/// The most flips one gate acts on (law-a-detector-files-a-bounded-batch), counted separately by
/// each filer: the rerun's rows and fix beads, and the cross-bead detector's deletion incidents.
/// The round's own bound is `MAX_FLIP_TESTS` in
/// `batcher/src/drive.rs`.
pub const MAX_GATE_FLIPS: usize = 3;

/// The one discriminating rerun of a red unit test phase (DESIGN.md "The rerun of a red test"):
/// the failing tests run once more on the same tree under the same nextest config. A test
/// green on the rerun is a flip: fix bead filed, registry row written, verdict stands without
/// it. `Err` is a verdict that ends the trial.
fn rerun_red_tests<W: World>(w: &W, at: RerunScope, name: &str, cmd: &str) -> Result<RerunNote, Verdict> {
    let Composition::Unit { crates, targets, .. } = at.comp else { return Ok(RerunNote::default()) };
    let failed = parse::failed_tests(at.out);
    if parse::red_units(at.out, at.tiers) != ["phase:test"] || failed.is_empty() || parse::red_fence(at.out) {
        return Ok(RerunNote::default());
    }
    let rerunnable = |t: &&String| t.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == ':');
    let nextest: Vec<String> = parse::failed_nextest(at.out).into_iter().filter(|t| rerunnable(&t)).collect();
    let libtest: Vec<String> = failed.iter().filter(|t| !parse::failed_nextest(at.out).contains(t)).filter(rerunnable).cloned().collect();
    let rerun_cmd = compose::unit_rerun_command(crates, *targets, &nextest, &parse::cargo_reruns(at.out), &libtest);
    let mut again = String::new();
    if !rerun_cmd.is_empty() {
        if *at.test_secs >= at.deadline {
            return Err(deadline_verdict(at.deadline, "test-rerun", *at.test_secs, &rerun_cmd, ""));
        }
        let t = w.now();
        let (rc, o) = w.run_gate(at.tree, &at.env, at.timeout, &rerun_cmd);
        let wall = w.now().saturating_sub(t);
        *at.test_secs += wall;
        at.phases.push(("test-rerun".into(), wall));
        if rc == 124 && at.by_deadline {
            return Err(deadline_verdict(at.deadline, "test-rerun", *at.test_secs, &rerun_cmd, &o));
        }
        if rc == 124 {
            return Err(v(NOVERDICT, "timeout", format!(
                "gate: {name}'s rerun of its red tests was killed at {}s — it judged nothing.\ngate: command: {rerun_cmd}\ngate: this is the harness's budget, not a fault in the branch; raise SPIRA_GATE_TIMEOUT.\n{o}", at.timeout)));
        }
        if w.signalled() {
            return Err(v(NOVERDICT, "died", format!("gate: signalled during the rerun of the red tests of {name}")));
        }
        again = o;
    }
    let (mut flipped, mut killed, mut twice, mut unproven, mut unrecorded) = (vec![], vec![], vec![], vec![], vec![]);
    for t in &failed {
        let first = parse::red_kind(at.out, t);
        let (second, bucket) = if parse::passed_test(&again, t) && first == "timeout" {
            ("green", &mut killed)
        } else if parse::passed_test(&again, t) {
            ("green", &mut flipped)
        } else if parse::failed_tests(&again).contains(t) {
            (parse::red_kind(&again, t), &mut twice)
        } else {
            ("unrun", &mut unproven)
        };
        at.reruns.push(format!("{t}:{first}/{second}"));
        bucket.push(t.clone());
    }
    let mut notes = String::new();
    if !killed.is_empty() {
        let stall = killed.len() > 1;
        if stall {
            for t in &killed {
                for e in at.reruns.iter_mut().filter(|e| **e == format!("{t}:timeout/green")) {
                    *e = format!("{t}:timeout/stall");
                }
            }
        }
        // A slow-timeout kill the rerun clears is the host's load, never the test's nondeterminism.
        let line = if stall {
            format!("gate: host stall — {} were killed at the slow timeout together and passed on a rerun of the same tree; a gate fault, not the tests'; no row, no bead", killed.join(" "))
        } else {
            format!("gate: slow-kill — {} was killed at the slow timeout and passed on a rerun of the same tree; a gate fault, not the test's; no row, no bead", killed[0])
        };
        w.eprint(&line);
        notes.push_str(&line);
        notes.push('\n');
    }
    let bead = if at.bead.is_empty() { "an unnamed branch".to_string() } else { at.bead.to_string() };
    let mut held = Vec::new();
    for t in std::mem::take(&mut flipped) {
        if flipped.len() == MAX_GATE_FLIPS {
            let first = parse::red_kind(at.out, &t);
            let green = format!("{t}:{first}/green");
            for e in at.reruns.iter_mut().filter(|e| **e == green) {
                *e = format!("{t}:{first}/held");
            }
            held.push(t);
            continue;
        }
        let Some(id) = crate::ports::flip_test_id(&t) else {
            unrecorded.push(t);
            continue;
        };
        let line = |o: &str| o.lines().map(str::trim).find(|l| l.contains(t.as_str()) && (spira_config::unit_tier::nextest_status(l) || l.starts_with("test "))).unwrap_or("(no status line)").to_string();
        let title = format!("{}: {t} flipped in the gate of {bead} and was disabled — fix it or replace it with a deterministic test", at.repo);
        let body = format!(
            "{t} was red in the gate of {bead} and green on a rerun of the same tree {tree}, so the gate disabled it in the test registry for the registry's hold and let the item's verdict stand without it (law-a-flipping-test-is-disabled-by-a-registry-row).\n\nFirst run: {}\nRerun:     {}\n\nDeliverable: find the nondeterminism, then fix the test or replace it with a deterministic one; it runs again when the row expires.\n",
            line(at.out), line(&again), tree = at.tree_id);
        let unrecordable = |what: &str, e: String| v(NOVERDICT, "flip-unrecorded", format!(
            "gate: {name}'s test {t} flipped (red, then green on a rerun of the same tree {}), but {what}: {e}\ngate: a flip is never passed without its record; no verdict for {bead}.", at.tree_id));
        let fix = w.file_flip_fix(at.repo, &t, &title, &body).map_err(|e| unrecordable("its fix bead could not be filed", e))?;
        let reason = format!("{id} flipped in the gate of {bead} (red, then green on a rerun of the same tree {})", at.tree_id);
        let row = w.registry_disable(&id, &fix, &reason).map_err(|e| unrecordable(&format!("its registry row could not be written (fix bead {fix})"), e))?;
        let until = crate::real::utc_of(row.until.max(0) as u64);
        let line = format!("gate: flipped — {t} red, then green on a rerun of the same tree; disabled until {}, fix bead {fix}", &until[..10]);
        w.eprint(&line);
        notes.push_str(&line);
        notes.push('\n');
        flipped.push(t);
    }
    if twice.is_empty() && unproven.is_empty() && unrecorded.is_empty() && held.is_empty() {
        return Err(v(PASS, "pass", format!("gate: {name}'s own gate failed: {cmd}\n{}\n{notes}", at.out)));
    }
    let spaced = |l: &[String]| l.join(" ");
    let mut tail = String::new();
    tail.push_str(&notes);
    if !twice.is_empty() {
        tail.push_str(&format!("gate: red twice on the same tree {}: {}\n", at.tree_id, spaced(&twice)));
    }
    if !unproven.is_empty() {
        tail.push_str(&format!("gate: not rerun: {}\n", spaced(&unproven)));
    }
    if !unrecorded.is_empty() {
        tail.push_str(&format!("gate: flipped but carries no test id, so no registry row can hold it: {}\n", spaced(&unrecorded)));
    }
    if !held.is_empty() {
        let line = format!("gate: held back by the flip cap ({MAX_GATE_FLIPS}): {} — more flips than the cap in one gate is the box, not the tests; no row, no bead", spaced(&held));
        w.eprint(&line);
        tail.push_str(&line);
        tail.push('\n');
    }
    Ok(RerunNote { text: format!("\n{}", tail.trim_end()), held: !held.is_empty() })
}

#[derive(Default)]
struct RerunNote {
    /// What a `branch-red` FAIL appends.
    text: String,
    /// A flip was held back by the cap: the red is the branch's whatever the base shows.
    held: bool,
}

/// What the rerun of a red unit test phase reads: the first run and the tree it ran on.
struct RerunScope<'a> {
    comp: &'a Composition,
    out: &'a str,
    tiers: &'a [Tier],
    env: Vec<(String, String)>,
    tree: &'a Path,
    tree_id: &'a str,
    timeout: &'a str,
    deadline: u64,
    by_deadline: bool,
    repo: &'a str,
    bead: &'a str,
    test_secs: &'a mut u64,
    phases: &'a mut Vec<(String, u64)>,
    reruns: &'a mut Vec<String>,
}

pub struct Trial<'w, W: World> {
    w: &'w W,
    a: Args,
    s: State,
}

impl<'w, W: World> Trial<'w, W> {
    pub fn new(w: &'w W, a: Args) -> Self {
        Trial {
            w,
            a,
            s: State {
                suite: "-".into(),
                ran: "-".into(),
                ..State::default()
            },
        }
    }

    /// Run the trial and its one exit; returns the exit status.
    pub fn run(mut self) -> i32 {
        let verdict = self.trial();
        self.finish(verdict)
    }

    fn trial(&mut self) -> Verdict {
        let w = self.w;
        let ctx = match w.context(self.a.repo.as_deref()) {
            Ok(c) => c,
            Err(e) => {
                self.s.repo_name = self.a.repo.clone().unwrap_or_else(|| "?".into());
                return v(
                    NOVERDICT,
                    "lib-unavailable",
                    format!(
                        "gate: lib.sh could not be sourced from {} — refusing to judge.\n{e}",
                        self.a.home.display()
                    ),
                );
            }
        };
        self.s.repo_name = ctx.repo_name.clone();
        self.s.bead = ctx.var("SPIRA_GATE_BEAD").to_string();
        let br = self.a.branch.clone();
        let name = ctx.repo_name.clone();

        let map = ctx.var("SPIRA_REPO_MAP");
        if map.is_empty() || !w.readable(Path::new(map)) {
            let shown = if map.is_empty() { "<unset>" } else { map };
            return v(NOVERDICT, "no-repo-map-file", format!(
                "gate: the repository map at {shown} cannot be read — refusing to judge.\ngate: without it every repository looks like one with no gate command, and every branch\ngate: would pass a trial that never ran."));
        }
        let Some(repo) = ctx.repo_root.clone() else {
            return v(
                NOVERDICT,
                "no-repo-map",
                format!("gate: repo-map has no entry for '{name}' — refusing to guess a checkout"),
            );
        };
        // THE LAUNCHER'S PATH, SET OUTRIGHT (sp-31gtu): the gate command runs under `env -i`
        // with PATH built from SPIRA_RELEASE — never the PATH this process inherited — so a
        // bare tool name in a step is the running release's. The box's own tool tail
        // (spira.path, sp-c7b85) is appended after the system directories for cargo (the
        // tree builds — `bin` lines, unit phases) and every other box tool a step might name.
        // Unset SPIRA_RELEASE, or a tail entry inside a release or a checkout, is a refusal
        // naming it, never a fallback.
        if let Err(e) = self.resolve_build(&ctx) {
            return v(NOVERDICT, "release-unset", format!("gate: {e} — refusing to judge"));
        }
        self.s.home_dir = ctx.var("HOME").to_string();
        self.s.release = ctx.var(spira_config::RELEASE_ENV).to_string();
        self.s.timeout = ctx.var("SPIRA_GATE_TIMEOUT").to_string();
        let repo = PathBuf::from(repo);
        self.s.repo = repo.clone();
        self.s.run = ctx.var("SPIRA_RUN").to_string();
        self.s.target_root = ctx.var("SPIRA_GATE_TARGET_ROOT").to_string();
        match Self::target_limits(&ctx) {
            Ok(lim) => self.s.target_cap_mib = lim.cap_mib,
            Err(e) => return v(NOVERDICT, "target-cap-unset", format!("gate: {e} — refusing to judge")),
        }
        self.s.gate_log = PathBuf::from(
            ctx.var_or("SPIRA_GATE_LOG", &format!("{}/gate.log", self.s.run))
                .to_string(),
        );
        self.s.branch_tree = w
            .rev_parse(&repo, &format!("{br}^{{tree}}"))
            .unwrap_or_else(|| "-".into());
        self.s.branch_tip = w
            .rev_parse(&repo, &format!("{br}^{{commit}}"))
            .unwrap_or_else(|| "-".into());
        self.s.armed = true;
        self.s.start = w.now();
        self.s.verdict_dir = PathBuf::from(
            ctx.var_or("SPIRA_VERDICTS", &format!("{}/verdicts", self.s.run))
                .to_string(),
        );
        self.s.caller = ctx.var_or("SPIRA_GATE_CALLER", &br).to_string();
        let id = machine::id_for(&self.s.bead, &br);
        w.machine_clear_cancel(Path::new(&self.s.run), &id);
        self.s.machine = Some(Run::new(&id, &br, &name));
        mv!(self, GateState::Queued, &format!("branch {br}"));

        let Some(base) = ctx.landref.clone() else {
            let why = if ctx.declared_base.is_empty() {
                format!("gate: give it a `base` column in {map}")
            } else {
                format!("gate: {map} declares base '{}' for it, but that ref did not verify in {} (missing, or git timed out under load)", ctx.declared_base, repo.display())
            };
            return v(NOVERDICT, "no-base", format!(
                "gate: cannot resolve the ref '{name}' lands on — refusing to guess a base\n{why}"));
        };
        // THE BASE IS PINNED (sp-hh5h0): the landing ref is resolved to a commit once, here,
        // and every later read — the merge, the touched set, the gate string's
        // SPIRA_GATE_BASE, the base trial — uses that commit. The ref moves while a trial
        // runs (a landing lands); re-reading it by name made the base trial judge a
        // different base than the merge was cut from, and a red the old base shared was
        // charged to the branch because the new base had fixed it. `base` stays the name,
        // for the messages.
        let Some(base_rev) = w
            .rev_parse(&repo, &format!("{base}^{{commit}}"))
            .filter(|r| !r.is_empty())
        else {
            return v(NOVERDICT, "no-base", format!(
                "gate: the ref '{base}' that {name} lands on does not resolve to a commit — refusing to guess a base\ngate: give it a `base` column in {map}"));
        };
        let range = format!("{base_rev}...{br}");
        let files = match w.diff_names(&repo, &range) {
            Ok(f) => f,
            Err(out) => {
                return v(NOVERDICT, "no-diff", format!(
                    "gate: cannot diff {base}...{br} in {name} — one of them does not resolve in this checkout\n{out}"))
            }
        };
        let status_list = w.diff_name_status(&repo, &range);
        let ejected = self.ejected(&ctx);

        // THE MERGE (DESIGN.md "The merge"): what would land is what is judged.
        let merged_tree = match w.merge_tree(&repo, &base_rev, &br) {
            Merge::Clean(t) => t,
            Merge::Conflict(paths) => {
                let list: String = paths
                    .iter()
                    .fold(String::new(), |acc, p| acc + "gate:   " + p + "\n");
                return v(FAIL, "no-rebase", format!(
                    "gate: {br} does not merge onto {base} — the branch's own defect; nothing about the work is judged.\n{list}gate: rebase it onto {base}."));
            }
            Merge::Failed(e) => {
                return v(NOVERDICT, "merge-failed", format!("gate: cannot merge {br} onto {base} in {name} to judge it — refusing to judge the branch alone.\n{e}"));
            }
        };
        let (rev, label) = if w.is_ancestor(&repo, &base_rev, &br) {
            (br.clone(), br.clone())
        } else {
            match w.commit_merge(&repo, &merged_tree, &base_rev, &br) {
                Some(c) => (c.clone(), c),
                None => {
                    return v(NOVERDICT, "merge-failed", format!("gate: cannot record the merge of {br} onto {base} in {name} — refusing to judge the branch alone."));
                }
            }
        };

        self.s.merged_tree = merged_tree.clone();
        self.s.rev = rev.clone();

        // LAYER 1 — every changed shell script parses, as it would land.
        for f in files.lines().filter(|f| f.ends_with(".sh")) {
            let Some(content) = w.show_blob(&repo, &rev, f) else {
                continue;
            };
            if let Err(syntax) = w.bash_n(&content) {
                return v(FAIL, "syntax", format!("gate: {f} fails bash -n\n{syntax}"));
            }
        }
        let Some(exclude) = w.which("exclude.sh") else {
            return v(
                NOVERDICT,
                "missing-exclude",
                "gate: exclude.sh is not on PATH — refusing to land unchecked".to_string(),
            );
        };
        let offenders = w.exclude_filter(&exclude, &w.ls_tree_all(&repo, &rev));
        let offenders = offenders.trim_end_matches('\n');
        if !offenders.is_empty() {
            let listed: Vec<String> = offenders.lines().map(|l| format!("gate:   {l}")).collect();
            return v(FAIL, "beads-data", format!(
                "gate: {br} would land beads data in the harness tree:\n{}\ngate: a beads database is never public and belongs in no shared repository.\ngate: remove them from the branch — there is no override for this one.",
                listed.join("\n")));
        }
        let Some(skew) = w.which("skew") else {
            return v(
                NOVERDICT,
                "missing-skew",
                "gate: skew is not on PATH — refusing to land unchecked".to_string(),
            );
        };
        let (skew_rc, skew_out) = w.skew_foreign(&skew, &repo, &base_rev, &br);
        if skew_rc == 3 {
            return v(NOVERDICT, "skew-init-fault", format!(
                "gate: skew could not initialize — conf.sh or the database may be unavailable.\ngate: the foreign-harness check did not run; this is a machinery fault, not a branch fault.\n{skew_out}"));
        }
        if skew_rc != 0 {
            return v(
                FAIL,
                "foreign-harness",
                format!(
                    "gate: {br} belongs in the harness's own repository, not {name}.\n{skew_out}"
                ),
            );
        }

        let Some(cite) = w.which("spira-lc") else {
            return v(
                NOVERDICT,
                "missing-commit-cite",
                "gate: spira-lc is not on PATH — refusing to land unchecked".to_string(),
            );
        };
        let (cite_rc, cite_out) = w.commit_cite(&cite, &repo, &base_rev, &br);
        match cite_rc {
            0 => {}
            3 => {
                return v(FAIL, "phantom-bead-id", format!(
                    "gate: {br} cites a bead id that does not exist:\n{cite_out}"));
            }
            _ => {
                return v(NOVERDICT, "commit-cite-fault", format!(
                    "gate: the bead store did not answer — the commit-citation check did not run.\ngate: this is a machinery fault, not a branch fault.\n{cite_out}"));
            }
        }

        // LAYER 2 — the repository's own gate. THE TREE OWNS ITS GATE (sp-quu2w): the
        // definition is the tree under test's `gate.steps`, and the base trial runs the
        // landing ref's own. The repo-map column is read only for a repository whose landing
        // ref has never carried one; once it has, a tree without a readable definition is
        // refused, never quietly gated by config.
        let column = ctx.gate_cmd.clone();
        let base_blob = w.show_blob(&repo, &base_rev, def::PATH);
        let tree_blob = w.show_blob(&repo, &rev, def::PATH);
        let local = ctx.land == spira_config::gate_source::QUEUE_LOCAL;
        let declaration = |at: &str| w.show_blob(&repo, at, own::DECL).map(|b| String::from_utf8_lossy(&b).into_owned());
        let (base_decl, tree_decl) = (declaration(&base_rev), declaration(&rev));
        let has_image = |at: &str| local && w.ls_tree_has(&repo, at, own::HARNESS_IMAGE);
        let base_side = def::Side { steps: base_blob.as_deref(), declaration: base_decl.as_deref(), containerfile: has_image(&base_rev) };
        let tree_side = def::Side { steps: tree_blob.as_deref(), declaration: tree_decl.as_deref(), containerfile: has_image(&rev) };
        let mut testenv: Option<(Vec<String>, bool)> = None;
        let (cmd, tree_def) = match def::resolve(base_side, tree_side, &ctx.land, &column) {
            Resolved::Column(c) => {
                self.s.ran = if c.trim().is_empty() { "syntax" } else { "column" }.into();
                (c, None)
            }
            Resolved::Tree(d) => {
                self.s.ran = "gate.steps".into();
                if !column.trim().is_empty() {
                    w.eprint(&format!("gate: {name}'s repo-map gate column is ignored — the tree's {} is its gate (sp-quu2w); clear the column", def::PATH));
                }
                (d.command(), Some(d))
            }
            Resolved::Testenv { tiers, build_tier } => {
                if !column.trim().is_empty() {
                    w.eprint(&format!("gate: {name}'s repo-map gate column is ignored — the tree's {} declares its CI; clear the column", own::DECL));
                }
                let text = testenv_text(&tiers, build_tier);
                self.s.ran = format!("testenv:{}", tiers.join(","));
                testenv = Some((tiers, build_tier));
                (text, None)
            }
            Resolved::Refused { branch: true, why } => {
                return v(FAIL, "gate-definition", format!(
                    "gate: {br} as it would land has no gate definition the gate can read.\ngate: {why}\ngate: the tree under test owns its gate ({}); fix it on the branch.", def::PATH));
            }
            Resolved::Refused { branch: false, why } => {
                return v(BASEFAIL, "base-gate-definition", format!(
                    "gate: {base}'s own gate definition does not read — this branch did not cause it.\ngate: {why}\ngate: fix {} on {base}.", def::PATH));
            }
        };
        let base_def = def::resolve_base(base_side, &ctx.land, &column);
        if cmd.is_empty() {
            if [&tree_side, &base_side].iter().any(|side| matches!(side.source(&ctx.land, &column), Ok(spira_config::gate_source::GateSource::Nothing { declares_tiers: true }))) {
                return v(NOVERDICT, spira_config::gate_source::CERTIFIES_NOTHING, format!(
                    "gate: {name} declares test tiers in {} and its gate runs none of them; a syntax-only pass would certify nothing.\ngate: declare `ci_entry` on a queue.local repository, or add {} — until then {br} stays SUBMITTED.", own::DECL, def::PATH));
            }
            return v(PASS, "syntax-only", "");
        }
        for p in parse::bash_paths(&cmd) {
            if tree_def.is_none() {
                if !w.ls_tree_has(&repo, &base_rev, &p) {
                    return v(NOVERDICT, "cmd-missing-file", format!(
                        "gate: {name}'s gate command names 'bash {p}' but {p} is absent from {base}.\ngate: command: {cmd}\ngate: this is a gate configuration error, not a fault in any branch.\ngate: land {p} on the base before wiring it into the gate command, or remove it."));
                }
                continue;
            }
            // A tree definition names files of the same tree: the branch that deletes a
            // fence script removes its step in the same commit.
            if !w.ls_tree_has(&repo, &rev, &p) {
                let base_names_it = matches!(&base_def, Ok(Resolved::Tree(b)) if parse::bash_paths(&b.command()).contains(&p));
                if base_names_it && !w.ls_tree_has(&repo, &base_rev, &p) {
                    return v(BASEFAIL, "base-gate-definition", format!(
                        "gate: {base}'s own {} names 'bash {p}' and {base} does not carry {p} — this branch did not cause it.\ngate: fix {} on {base}.", def::PATH, def::PATH));
                }
                return v(FAIL, "gate-definition", format!(
                    "gate: {br} as it would land names 'bash {p}' in {} but does not carry {p}.\ngate: command: {cmd}\ngate: a branch that deletes a fence removes its `step` line in the same commit.", def::PATH));
            }
        }

        // THE MODE (DESIGN.md "Composition"): typed, per repository, through spira-config.
        let mode = match w.gate_mode(&name) {
            Ok(m) => m,
            Err(e) => {
                w.eprint(&format!("gate: the configuration does not validate ({e})\ngate: composing as gate_mode=suites, today's whole sequence — the stronger check."));
                GateMode::Suites
            }
        };
        self.s.gate_mode = mode.as_str().into();
        // FENCES MODE (gate_mode = fences): the definition loses its suites step and every
        // `bin` only that step read, so the key, the tools phase, the trial and the fence
        // check all see the string that runs. SPIRA_GATE_ALL=1 still runs it whole. The
        // re-entry suites still run (sp-p3srm), so a branch that may have any — the round
        // named suites against its bead, or it changes a suite — keeps the bin the re-entry
        // phase reads (the tree's own suite runner).
        let fences_only = testenv.is_none() && compose::fences_only(mode, &Forces { gate_all: ctx.var("SPIRA_GATE_ALL") == "1", ..Forces::default() });
        let may_reenter = !ejected.trim().is_empty()
            || files.lines().any(|p| p.trim().strip_prefix("spira/").is_some_and(compose::is_suite_name));
        let reentry_reads = if may_reenter { vec![compose::reentry_command(&[])] } else { Vec::new() };
        let (cmd, tree_def) = match (fences_only, tree_def) {
            (false, d) => (cmd, d),
            (true, Some(d)) => {
                let also: Vec<String> = reentry_reads.clone();
                let f = d.fences_only(&also);
                (f.command(), Some(f))
            }
            (true, None) => (compose::without_suites(&cmd), None),
        };
        // A unit-mode PASS is not a suites-mode PASS: the mode is part of what was judged.
        // Suites mode hashes the command alone, so today's keys are unchanged.
        let cmd_text = tree_def.as_ref().map(def::Def::key_text).unwrap_or_else(|| cmd.clone());
        let key_cmd = match mode {
            _ if testenv.is_some() => cmd_text,
            GateMode::Unit => format!("{cmd_text}\n# gate_mode=unit"),
            GateMode::Fences => format!("{cmd_text}\n# gate_mode=fences"),
            GateMode::Suites => cmd_text,
        };

        let at = w.now();
        let deny_text = match w.deny_list(at) {
            Ok(t) => t,
            Err(e) => return v(NOVERDICT, "deny-list", format!("gate: cannot resolve the deny list: {e}\ngate: no trial of {br} ran — refusing to judge as if no test were denied.")),
        };
        let deny = match spira_config::unit_tier::DenyList::parse(&deny_text) {
            Ok(d) => d,
            Err(e) => return v(NOVERDICT, "deny-list", format!("gate: the deny list does not parse: {e}\ngate: no trial of {br} ran — refusing to judge as if no test were denied.")),
        };

        // THE VERDICT CACHE.
        let verdict_dir = self.s.verdict_dir.clone();
        if let Some(h) = w.harness_hash() {
            self.s.harness_h = h.clone();
            self.s.key = key::gate_key(&KeyInputs {
                repo: &name,
                tree: &merged_tree,
                files: &files,
                cmd: &key_cmd,
                harness_h: &h,
                bead: if self.s.bead.is_empty() {
                    "none"
                } else {
                    &self.s.bead
                },
                ejected: &ejected,
                deny: &deny.render(),
            });
        }
        let mut cached: Option<Verdict> = None;
        if !self.s.key.is_empty() {
            if let Some(entry) = w.read(&verdict_dir.join(&self.s.key)) {
                if let Some((when, by)) =
                    key::cache_fresh(&entry, ctx.var("SPIRA_VERDICT_TTL"), w.stamp())
                {
                    self.s.pass_suites = key::cached_suites(&entry);
                    let hit = v(PASS, "cached", format!(
                        "gate: this exact tree already passed {name}'s gate at {when} ({by})\ngate: key {} — same tree, same changed files, same command, same harness.\ngate: gate PASS covered suites: {}",
                        self.s.key, key::cached_suites(&entry)));
                    if !self.a.release_bins {
                        return hit;
                    }
                    cached = Some(hit);
                }
            }
        }

        if cached.is_none() {
            if let Some(red) = crate::redcache::path(&verdict_dir, &self.s.key)
                .and_then(|p| w.read(&p))
                .and_then(|e| crate::redcache::fresh(&e, ctx.var("SPIRA_VERDICT_TTL"), w.stamp()))
            {
                self.s.suite = red.suite;
                self.s.replayed = true;
                self.s.replay_note = format!(" replayed=key:{}@{}", self.s.key, red.when);
                return v(red.status, &red.reason, format!(
                    "gate: this exact tree was already judged red by {name}'s gate at {} ({}) — repeated, not re-run.\ngate: key {} — same tree, same changed files, same command, same harness.\n{}{}",
                    red.when, red.by, self.s.key, red.msg, replay_exits(&self.s.bead, &base, &self.s.branch_tip)));
            }
        }

        let timeout = ctx.var("SPIRA_GATE_TIMEOUT").to_string();
        let lock_wait: u64 = key::digits(ctx.var("SPIRA_GATE_LOCK_WAIT"))
            .unwrap_or_else(|| key::digits(&timeout).unwrap_or(2700) * 4);

        // HOST-WIDE ADMISSION: every gate takes a slot.
        //
        // sp-q20wb: a gate that blocks here used to print nothing at all — not even the
        // composition line, so a genuine queue looked exactly like a hang — and gate.log's
        // `waited=` measured only the tree-lock wait after admission, never this one. Both
        // are fixed below: a first message on blocking (and one on being admitted, if the
        // wait was not instant), and the wait accumulated into `self.s.waited` so the
        // tree-lock section's own wait adds to it instead of overwriting it.
        let dir = PathBuf::from(format!("{}/gate-admission", self.s.run));
        w.mkdir_p(&dir);
        let t0 = w.now();
        let mut said: Option<u64> = None;
        'wait: loop {
            // Re-read on every pass (sp-q20wb): a raised SPIRA_CERTIFY_PAR in the config
            // document must reach a gate already waiting, which the frozen `Ctx` —
            // captured once when lib.sh sourced conf.sh at this process's start — cannot.
            // `admission_wait_line` below takes this same `par`, never re-deriving its
            // own: one source for the pool's size, not two.
            let par = self.admission_par(&ctx);
            for slot in 1..=par {
                if w.admission_try(&dir, slot, &br) {
                    if said.is_some() {
                        w.eprint(&format!("gate: admitted to a gate slot after {}s", w.now().saturating_sub(t0)));
                    }
                    break 'wait;
                }
            }
            // Visible, never silent (sp-f4ig1): who holds the pool, first and every 60s.
            if said.is_none_or(|t| w.now().saturating_sub(t) >= 60) {
                w.eprint(&format!("gate: {}", w.admission_wait_line(&self.s.run, par)));
                said = Some(w.now());
            }
            if w.signalled() {
                self.s.waited = w.now() - t0;
                return v(
                    NOVERDICT,
                    "died",
                    "gate: signalled while waiting for admission",
                );
            }
            if w.now().saturating_sub(t0) >= lock_wait {
                self.s.waited = w.now() - t0;
                return v(NOVERDICT, "admission-timeout", format!(
                    "gate: all {par} host-wide gate admission slots busy for {lock_wait}s — no verdict on {br}\ngate: this is host-wide gate concurrency (SPIRA_CERTIFY_PAR={par}), not a fault in the branch."));
            }
            w.sleep_ms(1000);
        }
        // sp-q20wb: gate.log's `waited=` covers admission too now, not only the tree
        // lock that follows it — the tree-lock section below adds its own wait to this
        // instead of overwriting it.
        self.s.waited = w.now() - t0;
        let admitted = format!("gate slot after {}s", self.s.waited);
        mv!(self, GateState::Admitted, &admitted);

        // THE TREE, locked for the whole trial.
        let tree = PathBuf::from(format!(
            "{}/worktree/.gate.{}.{}",
            self.s.run,
            repo.file_name()
                .map(|f| f.to_string_lossy().into_owned())
                .unwrap_or_default(),
            parse::tree_key(&br)
        ));
        if let Some(sweep) = w.which("gate-sweep.sh") {
            w.sweep(&sweep, &repo);
        }
        if let Some(parent) = tree.parent() {
            w.mkdir_p(parent);
        }
        let lock = PathBuf::from(format!("{}.lock", tree.display()));
        if !w.tree_lock_open(&lock) {
            return v(
                NOVERDICT,
                "no-lockfile",
                format!(
                    "gate: cannot open the gate tree's lock at {}",
                    lock.display()
                ),
            );
        }
        // sp-q20wb: carried forward so an admission wait above adds to this one in
        // gate.log's `waited=`, rather than the tree-lock wait overwriting it.
        let admission_waited = self.s.waited;
        let t0 = w.now();
        let t0_ms = w.now_ms();
        loop {
            if w.tree_lock_try() {
                break;
            }
            if w.signalled() {
                self.s.waited = admission_waited + w.now().saturating_sub(t0);
                return v(
                    NOVERDICT,
                    "died",
                    "gate: signalled while waiting for the gate tree",
                );
            }
            if w.now().saturating_sub(t0) >= lock_wait {
                self.s.waited = admission_waited + (w.now() - t0);
                self.s.start = w.now();
                return v(NOVERDICT, "lock-timeout", format!(
                    "gate: another gate has held {} for {lock_wait}s — no verdict on {br}\ngate: this is a queue, not a fault in the branch; retry, or raise SPIRA_GATE_LOCK_WAIT.",
                    tree.display()));
            }
            w.sleep_ms(200);
        }
        self.s.held_lock = true;
        self.s.tree = Some(tree.clone());
        let tmpdir = PathBuf::from(format!("{}.tmp", tree.display()));
        self.s.tmpdir = Some(tmpdir.clone());
        if let Err(why) = w.reset_dir(&tmpdir) {
            return v(
                NOVERDICT,
                "tmpdir-unusable",
                format!("gate: cannot reset the trial's TMPDIR at {}: {why}", tmpdir.display()),
            );
        }
        let tree_waited = w.now() - t0;
        self.s.waited_ms = w.now_ms().saturating_sub(t0_ms);
        self.s.waited = admission_waited + tree_waited;
        self.s.start = w.now();
        if !self.s.bead.is_empty() {
            w.lc_gate_start(&self.s.bead);
        }
        if tree_waited > 0 {
            w.eprint(&format!("gate: waited {tree_waited}s for {}", tree.display()));
        }
        w.write_holder(&PathBuf::from(format!("{}.lock.holder", tree.display())));

        let want = w
            .rev_parse(&repo, &format!("{rev}^{{commit}}"))
            .unwrap_or_default();
        if let Err(e) = self.gate_at(&repo, &tree, &rev, &want) {
            w.eprint(&e);
            return v(NOVERDICT, "tree-unidentified", "");
        }
        mv!(self, GateState::Rebased, &format!("{br} merged onto {base}; the merge is checked out in the gate tree"));

        self.s.jobs = compose::jobs(key::digits(&ctx.host_cores).unwrap_or(1));
        // A cached PASS keeps its verdict, but --release-bins still needs the judged tree's binaries.
        if let Some(hit) = cached {
            match self.prepare_build_tree(&ctx, &tree, false) {
                Ok(bd) => {
                    self.s.build_dir = bd.field();
                    self.s.cold_reason = bd.cold_reason();
                }
                Err(e) => return e,
            }
            return hit;
        }

        let list = if status_list.trim().is_empty() {
            files.clone()
        } else {
            status_list.trim_end_matches('\n').to_string()
        };
        self.s.changed = list.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect();
        self.s.filelist = w.temp_file(&format!("{list}\n"));
        self.s.steps_file = w.temp_file("");
        self.s.tiers_file = w.temp_file("");

        // THE SUITES' SHARE OF THE DEADLINE, from config: the gate phase's cutoff and the
        // re-entry selector's budget. No fallback — a gate whose budget does not parse refuses.
        let Some(budget) = key::digits(ctx.var("SPIRA_GATE_BUDGET")) else {
            return v(NOVERDICT, "config", format!("gate: SPIRA_GATE_BUDGET={:?} is not a number of seconds — refusing to run a gate with no suites budget.", ctx.var("SPIRA_GATE_BUDGET")));
        };

        // THE COMPOSITION: what the branch touches decides what runs.
        let comp = if testenv.is_some() { Composition::Suites { why: "testenv".into() } } else { self.composition(mode, &ctx, &repo, &base_rev, &rev, &tree) };
        let build_phase: Option<bool> = match &testenv {
            Some((_, build_tier)) => Some(*build_tier),
            None => (!comp.suites_off() && w.declares_build_tier(&tree)).then_some(true),
        };
        // THE RE-ENTRY CHECK: the suites the round named, against the tree under test.
        let mut named = ejected.clone();
        if let Ok(changed) = w.diff_raw(&repo, &base_rev, &rev) {
            for s in compose::touched_suites(&changed) {
                named.push(' ');
                named.push_str(&s);
            }
        }
        let mut re = compose::reentry(&named, |s| {
            w.exists(&tree.join("spira").join(s)) && w.ls_tree_has(&repo, &rev, &format!("spira/{s}"))
        });
        let (deleted, absent): (Vec<String>, Vec<String>) =
            re.gone.iter().cloned().partition(|s| w.ls_tree_has(&repo, &base_rev, &format!("spira/{s}")));
        for s in &deleted {
            w.eprint(&format!("gate: re-entry: {s} deleted by this branch — the deletion answers it"));
        }
        if !absent.is_empty() {
            self.s.suite = absent[0].clone();
            return v(NOVERDICT, "reentry-missing", format!(
                "gate: re-entry names suites that exist on neither the base nor this branch: {}\ngate: a deletion by the branch answers a named suite; a suite that never existed (a typo, a stale name) is refused, not dropped.",
                absent.join(" ")));
        }
        re.gone = deleted;
        let timing = w
            .read(&Path::new(&self.s.run).join("tsd/suite-timing.jsonl"))
            .map(|t| suite_select::timing::p90s(&t, 20).by_suite)
            .unwrap_or_default();
        let (kept, over) = compose::defer_over_budget(
            &re.required,
            &timing,
            budget,
        );
        for (s, t) in &over {
            w.eprint(&format!(
                "gate: re-entry: {s} deferred to the round — recorded {t}s, past what is left of the gate's {}s suite budget; the round runs it",
                budget
            ));
        }
        re.required = kept;
        // The base trial runs only the named suites the base has: a suite this branch adds
        // cannot be red on the base, and naming it there faults the runner ("unknown suite"),
        // which read as base-untestable and held every branch that adds a suite.
        let base_required: Vec<String> =
            re.required.iter().filter(|s| w.ls_tree_has(&repo, &base_rev, &format!("spira/{s}"))).cloned().collect();
        self.s.compose = comp.label();
        self.s.branch_type = crate::telemetry::branch_type(&crate::telemetry::shape(
            w, mode, &comp, &ctx, &repo, &base_rev, &rev, &tree,
        ))
        .into();
        if !re.required.is_empty() {
            self.s.compose.push_str("+reentry");
        }
        w.eprint(&describe(&comp, ctx.var("SPIRA_GATE_UNIT_MAX_CRATES")));
        if let Some(line) = describe_reentry(&self.s.bead, &re) {
            w.eprint(&line);
        }
        let jobs = compose::jobs(key::digits(&ctx.host_cores).unwrap_or(1));

        let env = |branch: &str, repeat: &str| -> Vec<(String, String)> {
            let e = |k: &str, v: &str| (k.to_string(), v.to_string());
            vec![
                // Set outright from SPIRA_RELEASE (sp-31gtu): the release's bin/ and spira/, the
                // system dirs, then cargo for the tree builds. Never the inherited PATH.
                e("PATH", &self.s.path),
                e(spira_config::RELEASE_ENV, ctx.var(spira_config::RELEASE_ENV)),
                // The one source of config: testenv and every tool a step runs refuse without
                // it (2026-10-06: every suites composition was a harness fault, settings-refused).
                e("SPIRA_TOML", ctx.var("SPIRA_TOML")),
                // Everything the trial runs is on the gate's admission (sp-f4ig1): its testenv and
                // cargo take no compile or test slot of their own (no hold-and-wait, no deadlock).
                e(spira_config::admission::INHERIT_ENV, "gate"),
                e("HOME", ctx.var("HOME")),
                e("TMPDIR", &tmpdir.to_string_lossy()),
                e("TERM", "dumb"),
                e("SPIRA_GATE_REPO", &repo.to_string_lossy()),
                e(REPO_NAME_ENV, &name),
                e(BRANCH_ENV, branch),
                e("SPIRA_GATE_BASE", &base_rev),
                e(BEAD_ENV, &self.s.bead),
                e("SPIRA_GATE_SELECT_HEAD", &br),
                e(
                    "SPIRA_GATE_FILES",
                    &self
                        .s
                        .filelist
                        .as_ref()
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                ),
                e(
                    "SPIRA_GATE_STEPS",
                    &self.s.steps_file.as_ref().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(),
                ),
                e(
                    tier::EVENTS_ENV,
                    &self.s.tiers_file.as_ref().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(),
                ),
                e("SPIRA_GATE_EJECTED_SUITES", &ejected),
                e("SPIRA_GATE_ALL", ctx.var_or("SPIRA_GATE_ALL", "0")),
                e("SPIRA_BATCH_MAXPAR", ctx.var("SPIRA_BATCH_MAXPAR")),
                e("SPIRA_VERDICT_REPEAT_CONSIDERED", repeat),
                e("SPIRA_GATE_BUDGET", ctx.var("SPIRA_GATE_BUDGET")),
                e("SPIRA_RUN", &self.s.run),
                e(
                    spira_config::build::TF_PLUGIN_CACHE_ENV,
                    &spira_config::build::tf_plugin_cache(Path::new(&self.s.run))
                        .map(|d| d.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                ),
                // The runner's budget split and warm path (testenv DESIGN.md §11): the
                // operator's knobs reach the trial they tune; unset = the runner's defaults.
                e("SPIRA_TESTENV_SETUP_SHARE", ctx.var("SPIRA_TESTENV_SETUP_SHARE")),
                e("SPIRA_TESTENV_WARM_SLOTS", ctx.var("SPIRA_TESTENV_WARM_SLOTS")),
                // The build cache's switch reaches testenv, which resolves its own wrapper.
                e(spira_config::build::CACHE_ENV, ctx.var(spira_config::build::CACHE_ENV)),
            ]
            .into_iter()
            .chain(self.s.build_env.iter().cloned())
            .collect()
        };

        // A TRIAL THAT BUILDS IN THE TREE (the tools phase, the unit phases, --release-bins)
        // needs the build cache — absent, it refuses before any build (sp-z61hj) — and builds
        // on tmpfs.
        let builds = tree_def.as_ref().is_some_and(|d| !d.bins.is_empty())
            || matches!(comp, Composition::Unit { .. })
            || matches!(comp, Composition::Suites { ref why } if why == "mode") && w.exists(&tree.join("Cargo.toml")) && build_phase.is_none()
            || self.a.release_bins;
        if builds {
            match self.prepare_build_tree(&ctx, &tree, matches!(comp, Composition::Unit { .. })) {
                Ok(bd) => {
                    self.s.build_dir = bd.field();
                    self.s.cold_reason = bd.cold_reason();
                }
                Err(e) => return e,
            }
        }
        // THE TOOLS ARE THE TREE'S, PROVABLY (sp-g9f3t): keyed by the tree id the gate tree
        // holds, which must be the merge's.
        let want_tree = w.rev_parse(&repo, &format!("{rev}^{{tree}}")).unwrap_or_default();
        let touched: Option<Vec<String>> = w.diff_raw(&repo, &base_rev, &rev).ok().map(|c| c.into_iter().map(|c| c.path).collect());
        let release = self.release_tools(&ctx, &tree, tree_def.as_ref(), touched.as_deref());
        let tools = match tools_for(w, &tree, &want_tree, tree_def.as_ref(), &comp, jobs, release.as_deref()) {
            Ok(t) => t,
            Err(e) => {
                return v(NOVERDICT, "tools-unattributed", format!("{e}\ngate: no trial of {br} ran — refusing to judge with tools it cannot attribute."));
            }
        };
        let Some(deadline) = key::digits(ctx.var("SPIRA_GATE_DEADLINE")) else {
            return v(NOVERDICT, "config", format!("gate: SPIRA_GATE_DEADLINE={:?} is not a number of seconds — refusing to run a gate with no wall-clock bound.", ctx.var("SPIRA_GATE_DEADLINE")));
        };
        let Some(stall) = key::digits(ctx.var("SPIRA_GATE_BUILD_STALL")).filter(|s| *s > 0) else {
            return v(NOVERDICT, "config", format!("gate: SPIRA_GATE_BUILD_STALL={:?} is not a number of seconds — refusing to run a build nothing watches.", ctx.var("SPIRA_GATE_BUILD_STALL")));
        };
        let (Some(secs), Some(periods)) = (
            key::digits(ctx.var("SPIRA_UNIT_TEST_DEADLINE_SECS")).filter(|n| *n > 0),
            key::digits(ctx.var("SPIRA_UNIT_TEST_DEADLINE_PERIODS")).filter(|n| *n > 0),
        ) else {
            return v(NOVERDICT, "config", "gate: SPIRA_UNIT_TEST_DEADLINE_SECS and SPIRA_UNIT_TEST_DEADLINE_PERIODS must be positive numbers — refusing to run unit tests with no per-test deadline.");
        };
        let (Some(test_secs), Some(test_periods)) = (
            key::digits(ctx.var("SPIRA_INTEGRATION_TEST_DEADLINE_SECS")).filter(|n| *n > 0),
            key::digits(ctx.var("SPIRA_INTEGRATION_TEST_DEADLINE_PERIODS")).filter(|n| *n > 0),
        ) else {
            return v(NOVERDICT, "config", "gate: SPIRA_INTEGRATION_TEST_DEADLINE_SECS and SPIRA_INTEGRATION_TEST_DEADLINE_PERIODS must be positive numbers — refusing to run the tests/ targets with no per-test deadline.");
        };
        self.s.deny_label = format!("{at}/{}", &key::sha256_hex(deny_text.as_bytes())[..12]);
        w.eprint(&format!("gate: deny list {} ({} rows)", self.s.deny_label, deny.render().lines().count()));
        let limits = Limits { deadline, budget, stall, unit_deadline: (secs, periods), integration_deadline: (test_secs, test_periods), deny, deny_text, test_bin_files: self.s.test_bin_files.clone() };
        let by_deadline = key::digits(&timeout).is_none_or(|t| deadline <= t);
        let eff = |spent: u64| {
            let rem = deadline.saturating_sub(spent).max(1);
            key::digits(&timeout).map_or(rem, |t| t.min(rem)).to_string()
        };
        let fkey = self.fences_key(&want_tree, &limits.deny);
        let mut mark_err: Option<String> = None;
        let tiers_file = self.s.tiers_file.clone();
        self.s.ran_testenv = build_phase.is_some() || !re.required.is_empty() || compose::gate_string(&comp, &cmd).0.contains("testenv");
        let mut test_steps: Vec<(String, Option<f64>)> = Vec::new();
        let (rc, out, ph, tiers) = {
            let (run_dir, machine, op_marks) = (Path::new(&self.s.run), &mut self.s.machine, &mut self.s.op_marks);
            let mut mark = |to: GateState, why: &str| {
                op_marks.phase_started(w, why);
                let Some(r) = machine.as_mut() else { return };
                let moved = r.enter(to, why, w.now()).and_then(|m| if m { w.machine_save(run_dir, r) } else { Ok(()) });
                if let Err(e) = moved {
                    mark_err.get_or_insert(e);
                }
            };
            let report = !w.otlp_endpoint().trim().is_empty();
            let steps = &mut test_steps;
            let mut tested = |o: &str| {
                if report {
                    steps.push((o.to_string(), w.load1()));
                }
            };
            let mut run = |envs: Vec<(String, String)>| {
                run_composed(
                    w,
                    &tree,
                    &comp,
                    &with_bins(envs, tree_def.as_ref(), tools.as_ref()),
                    &timeout,
                    &limits,
                    &mut self.s.test_secs,
                    &cmd,
                    tools.as_ref(),
                    jobs,
                    &re.required,
                    "",
                    fkey.as_ref(),
                    &mut mark,
                    &mut self.s.build_timing,
                    &mut self.s.unit_timings,
                    &mut self.s.nextest_unreported,
                    &mut self.s.target_vanished,
                    build_phase,
                    &mut tested,
                )
            };
            let first_env = env(&label, ctx.var("SPIRA_VERDICT_REPEAT_CONSIDERED"));
            let first = run(first_env.clone());
            let first_tiers = take_tiers(w, tiers_file.as_deref());
            if cache_in_force(&first_env) && first.0 != 0 && parse::cache_transport_failure(&first.1) {
                w.eprint("gate: the build's sccache server was lost mid-build — retrying the trial once without the compiler cache");
                if let Some((dir, name)) = self.s.steps_file.as_deref().and_then(|f| Some((f.parent()?, f.file_name()?.to_str()?))) {
                    w.write_atomic(dir, name, "");
                }
                let (rc, out, ph) = run(without_cache(first_env));
                let ph = first.2.into_iter().chain(ph).collect();
                (rc, out, ph, take_tiers(w, tiers_file.as_deref()))
            } else {
                (first.0, first.1, first.2, first_tiers)
            }
        };
        self.s.op_marks.end = w.cgroup_mark();
        let phase_end = w.now();
        if let Composition::Unit { targets, .. } = &comp {
            let judged = crate::testevents::Judged { repo_name: &self.s.repo_name, bead: &self.s.bead, gate: &self.s.key, tree: &merged_tree };
            for (step, load1) in &test_steps {
                crate::testevents::emit(w, &repo, &self.s.members, *targets, &judged, step, *load1, &mut self.s.test_events);
            }
        }
        if let Some(text) = self.s.steps_file.as_ref().and_then(|f| w.read(f)) {
            let (steps, skipped) = parse::step_secs(&text, phase_end);
            if skipped > 0 {
                w.eprint(&format!("gate: {skipped} unreadable line(s) in SPIRA_GATE_STEPS skipped"));
            }
            self.s.slowest_step = parse::longest(steps);
        }
        self.s.gate_out = out.clone();
        // Read now: the base trial checks the base out over this tree.
        self.s.red_tests = self.red_tests(&out, &ctx, &repo, &base_rev, &rev, &tree);
        self.s.tools_from = match tools.as_ref() {
            Some(t) if t.release => "release",
            Some(_) => "tree",
            None => "",
        }
        .into();
        self.s.phases.extend(ph);
        if let Some(e) = mark_err {
            return v(NOVERDICT, "machine-fault", format!("gate: cannot record the gate's moves: {e} — refusing to judge what it cannot record"));
        }
        self.s.queue_secs = parse::queue_secs(&out);
        if stall::is_stall(rc, &out) {
            return stall_verdict(&self.s.phases, &out);
        }
        if w.signalled() {
            return v(
                NOVERDICT,
                "died",
                format!("gate: signalled during the trial of {br}"),
            );
        }
        // EVERY FENCE PROVES IT CHECKED (sp-ufbkh). The fences the string that ran names must
        // each have printed `fence: <name> checked <n> <unit>` with n > 0; a fence that exited
        // 0 without it (skipped, a precondition unmet, empty input) judged nothing, and a
        // trial that judged nothing is never a PASS.
        // A tree declaring [tier.build] runs its gate in testenv: the fences print into the
        // tier's log, and testenv's rc is their verdict.
        let fences = if build_phase.is_some() {
            Vec::new()
        } else {
            fence::expected(&compose::gate_string(&comp, &cmd).0)
        };
        if rc == 0 {
            let quiet = fence::silent(&fences, &out);
            if !quiet.is_empty() {
                self.s.suite = quiet[0].clone();
                return v(NOVERDICT, "fence-silent", format!(
                    "gate: fence-silent — the gate exited 0, but these fences printed no `fence: <name> checked <n> <unit>` line (or checked 0): {}\ngate: a fence that checked nothing proves nothing; a fence that cannot check must exit non-zero naming what is missing.\n{}",
                    quiet.join(" "),
                    parse::tail_bytes(&out, 4000)));
            }
            let missing = compose::unproven(&out, &re.required);
            if !missing.is_empty() {
                self.s.suite = missing[0].clone();
                return v(NOVERDICT, "reentry-unproven", format!(
                    "gate: the round returned {} with suites named against it, and this gate did not see them pass: {}\ngate: each must report ok (a skip, a deferral or no line proves nothing) before the bead re-certifies.\n{}",
                    if self.s.bead.is_empty() { "this branch" } else { &self.s.bead },
                    missing.join(" "),
                    parse::tail_bytes(&out, 4000)));
            }
            let ran = parse::ran_suites(&out, &tiers);
            if let Some(mismatch) = summary_mismatch(ran.len(), parse::verdict_ran(&out)) {
                return v(NOVERDICT, "summary-mismatch", format!(
                    "gate: summary-mismatch — {mismatch}\ngate: a summary that names fewer suites than the runner executed does not record what was certified.\n{}",
                    parse::tail_bytes(&out, 4000)));
            }
            let pass_suites = if ran.is_empty() {
                "-".to_string()
            } else {
                ran.join(",")
            };
            self.s.pass_suites = pass_suites.clone();
            if !self.s.key.is_empty() {
                w.mkdir_p(&verdict_dir);
                let by = ctx.var_or("SPIRA_GATE_CALLER", &br).to_string();
                let entry = key::render_entry(&w.utc(), w.stamp(), &by, &name, &br, &pass_suites);
                w.write_atomic(
                    &verdict_dir,
                    &self.s.key,
                    &format!("{entry}compose={}\n", self.s.compose),
                );
            }
            let checked = fence::summary(&fences, &out);
            return v(
                PASS,
                "pass",
                if checked.is_empty() {
                    format!("gate: gate PASS covered suites: {pass_suites}")
                } else {
                    format!("gate: fences checked: {checked}\ngate: gate PASS covered suites: {pass_suites}")
                },
            );
        }
        let out = if out.trim().is_empty() {
            format!("(the command printed nothing; it exited {rc})")
        } else {
            out
        };
        self.s.suite = parse::red_units(&out, &tiers)
            .into_iter()
            .next()
            .unwrap_or_else(|| "-".into());

        if rc == NOVERDICT && out.contains(TOOLS_UNATTRIBUTED) {
            return v(NOVERDICT, "tools-unattributed", format!(
                "{out}\ngate: no verdict on {br} — its tools could not be attributed to the tree under test."));
        }
        if spira_config::scratch::is_exhaustion(&out) {
            return v(NOVERDICT, "scratch-short", format!(
                "gate: {name}'s build ran out of scratch space mid-trial — the host's room, not a fault in {br}.\n{}\n{}",
                self.scratch_cause(&out),
                parse::tail_bytes(&out, 4000)));
        }
        if !self.s.target_vanished.is_empty() {
            return v(NOVERDICT, "target-vanished", format!(
                "gate: {name}'s declared test binaries are absent from {}: {} — the harness's target, not a fault in {br}.\n{}",
                tree.join("target/debug").display(),
                self.s.target_vanished.join(", "),
                parse::tail_bytes(&out, 4000)));
        }
        if parse::missing_built_binary(&out) || !w.target_intact(&tree) {
            return v(NOVERDICT, "target-vanished", format!(
                "gate: {name}'s a binary its build produced is missing at test time — the harness's target, not a fault in {br}.\n{}",
                parse::tail_bytes(&out, 4000)));
        }
        if parse::cache_transport_failure(&out) {
            return v(NOVERDICT, "build-cache-fault", format!(
                "gate: {name}'s build lost its compiler cache — the host's cache server, not a fault in {br}: {}\n{}",
                parse::cache_failure_line(&out).unwrap_or_default(),
                parse::tail_bytes(&out, 4000)));
        }
        if let Some(d) = parse::harness_fault_detail(&out) {
            return v(NOVERDICT, "harness-fault", format!(
                "gate: {name}'s batch reported a harness fault — container died mid-batch ({d}).\ngate: command: {cmd}\n{out}"));
        }
        if self.s.nextest_unreported {
            return v(NOVERDICT, "harness-fault", format!(
                "gate: {name}'s unit nextest run printed no `Summary [` line — no test was judged, so this is the harness, not {br}.\ngate: command: {cmd}\n{}",
                parse::tail_bytes(&out, 4000)));
        }
        if rc == 124 && by_deadline && last_phase_charged(&self.s.phases) {
            return killed_verdict(&self.s.phases, budget, deadline, self.s.test_secs, &cmd, &out);
        }
        if rc == 124 {
            return v(NOVERDICT, "timeout", format!(
                "gate: {name}'s own gate was killed at {timeout}s — it judged nothing.\ngate: command: {cmd}\ngate: this is the harness's budget, not a fault in the branch; raise SPIRA_GATE_TIMEOUT.\n{out}"));
        }
        // THE BUDGET IS THE TRIAL'S (testenv DESIGN.md D9, sp-govet): a trial whose setup did
        // not finish inside its share of SPIRA_GATE_BUDGET, or whose every suite was deferred,
        // judged nothing — a named NO_VERDICT, never a pass and never the branch's red.
        if rc == NOVERDICT {
            if parse::testenv_fault_reason(&out).as_deref() == Some("queue") {
                return v(NOVERDICT, "queue", format!(
                    "gate: {name}'s suites trial waited {}s for a testenv slot and gave up inside its share of SPIRA_GATE_BUDGET={}s; it judged nothing.\ngate: this is the host's queue, not a fault in the branch.\ngate: command: {cmd}\n{out}",
                    parse::queue_secs(&out),
                    ctx.var("SPIRA_GATE_BUDGET")));
            }
            if let Some(r) = parse::testenv_fault_reason(&out).filter(|r| r.starts_with("deadline-")) {
                let phase = &r["deadline-".len()..];
                return v(NOVERDICT, "budget", format!(
                    "gate: {name}'s suites trial did not fit its budget — phase `{phase}` was cut at its share of SPIRA_GATE_BUDGET={}s; it judged nothing.\ngate: command: {cmd}\n{out}",
                    ctx.var("SPIRA_GATE_BUDGET")));
            }
            if parse::testenv_fault_reason(&out).as_deref() == Some("cache-wait") {
                return v(NOVERDICT, "cache-wait", format!(
                    "gate: {name}'s suites trial waited for the repository's warm cache, which a host round held past the wait's bound; it judged nothing and {br} was not judged.\ngate: the runner's output below names the holder.\ngate: command: {cmd}\n{out}"));
            }
            return v(NOVERDICT, "harness-fault", format!(
                "gate: {name}'s own gate reported a harness fault (exit {NOVERDICT}) — container or install failed.\ngate: command: {cmd}\n{out}"));
        }

        // THE RERUN comes before the checkout of the base: it runs on the tree the first run ran on.
        let rerun = {
            let mut rerun_env = compose::test_phase_env(&with_bins(env(&label, ctx.var("SPIRA_VERDICT_REPEAT_CONSIDERED")), tree_def.as_ref(), tools.as_ref()), jobs);
            rerun_env.retain(|(k, _)| k != spira_config::unit_tier::DENY_LIST_ENV);
            rerun_env.push((spira_config::unit_tier::DENY_LIST_ENV.to_string(), tree.join(compose::DENY_LIST).to_string_lossy().into_owned()));
            let timeout_left = eff(self.s.test_secs);
            let tree_id = if self.s.branch_tree.is_empty() { want_tree.clone() } else { self.s.branch_tree.clone() };
            let attempt = RerunScope { comp: &comp, out: &out, tiers: &tiers, env: rerun_env, tree: &tree, tree_id: &tree_id, timeout: &timeout_left, deadline, by_deadline, repo: &self.s.repo_name, bead: &self.s.bead, test_secs: &mut self.s.test_secs, phases: &mut self.s.phases, reruns: &mut self.s.reruns };
            match rerun_red_tests(w, attempt, &name, &cmd) {
                Ok(note) => note,
                Err(verdict) => return verdict,
            }
        };

        // WHOSE FAULT: the same command on the landing ref itself — the pinned commit the
        // merge was cut from, never the ref re-read by name (sp-hh5h0).
        let mut base_ran = false;
        let (mut base_rc, mut base_out) = (1, String::new());
        let mut base_tiers: Vec<Tier> = Vec::new();
        // THE BASE TRIAL RUNS THE BASE'S OWN DEFINITION (sp-quu2w): the landing ref's
        // gate.steps, or its column when it never adopted one. A base definition that does
        // not read leaves the base untested — whose fault the red is stays unestablished.
        // Under fences mode the base runs the same mode: its definition without its suites step.
        let base_gate = if testenv.is_some() { None } else { match &base_def {
            Ok(Resolved::Tree(d)) if fences_only => {
                let f = d.fences_only(&reentry_reads);
                Some((f.command(), Some(f)))
            }
            Ok(Resolved::Tree(d)) => Some((d.command(), Some(d.clone()))),
            Ok(Resolved::Column(c)) if fences_only => Some((compose::without_suites(c), None)),
            Ok(Resolved::Column(c)) => Some((c.clone(), None)),
            Ok(Resolved::Refused { .. } | Resolved::Testenv { .. }) => None,
            Err(e) => {
                w.eprint(&format!("gate: {base}'s own {} does not read — no base trial: {e}", def::PATH));
                None
            }
        } };
        // THE BASE'S TOOLS ARE THE BASE'S, PROVABLY (sp-g9f3t): after the checkout, the gate
        // tree must hold the base's tree id, and the tools the steps read are keyed by it —
        // never the branch trial's build left in target/debug, never another tree's. One that
        // cannot be attributed leaves the base untested (BaseUntestable), never judged.
        let base_tree = w.rev_parse(&repo, &format!("{base_rev}^{{tree}}")).unwrap_or_default();
        let base_tools = base_gate.as_ref().and_then(|(_, bdef)| {
            if let Err(e) = self.gate_at(&repo, &tree, &base_rev, &base_rev) {
                w.eprint(&e);
                return None;
            }
            let release = self.release_tools(&ctx, &tree, bdef.as_ref(), Some(&[]));
            // The base never runs a unit composition: its trial is fences or testenv.
            match tools_for(w, &tree, &base_tree, bdef.as_ref(), &Composition::Fences, jobs, release.as_deref()) {
                Ok(t) => Some(t),
                Err(e) => {
                    w.eprint(&format!("{e}\ngate: no base trial — {base}'s tools cannot be attributed to {base}'s tree."));
                    None
                }
            }
        });
        // A TESTENV-GATED TRIAL'S BASE is the landing ref's own default tiers, through testenv in
        // the image its declaration names — never a host command. A landing ref that does not
        // declare them leaves the red the branch's own.
        let base_testenv = match (&testenv, &base_def) {
            (Some(_), Ok(Resolved::Testenv { tiers, .. })) => Some(tiers.clone()),
            _ => None,
        };
        if base_testenv.is_some() {
            match self.gate_at(&repo, &tree, &base_rev, &base_rev) {
                Err(e) => w.eprint(&e),
                Ok(()) => {
                    let base_comp = Composition::Suites { why: "testenv".into() };
                    let (r, o, ph) = run_composed(
                        w,
                        &tree,
                        &base_comp,
                        &env(&base_rev, "base trial — confirming whether base is independently red"),
                        &timeout,
                        &limits,
                        &mut self.s.test_secs,
                        &cmd,
                        None,
                        jobs,
                        &[],
                        "base-",
                        None,
                        &mut |_, _| {},
                        &mut None,
                        &mut None,
                        &mut false,
                        &mut Vec::new(),
                        Some(false),
                        &mut |_| {},
                    );
                    base_tiers = take_tiers(w, tiers_file.as_deref());
                    self.s.phases.extend(ph);
                    if stall::is_stall(r, &o) {
                        return stall_verdict(&self.s.phases, &o);
                    }
                    if r == 124 && by_deadline && last_phase_charged(&self.s.phases) {
                        return killed_verdict(&self.s.phases, budget, deadline, self.s.test_secs, &cmd, &o);
                    }
                    base_rc = r;
                    base_out = o;
                    base_ran = r != 124 && r != NOVERDICT;
                }
            }
        }
        if let (Some((base_cmd, bdef)), Some(base_tools)) = (base_gate.as_ref(), base_tools.as_ref()) {
            // A branch red before its suites step ran (a fence, the selector) is judged on the
            // base's fences only: the base's suites answer no question this red asks, and they
            // were most of every such base trial's wall (sp-govet: base-gate 164-501 s behind
            // a 12 s fence red).
            //
            // sp-kqger: NEITHER A SUITES NOR A UNIT COMPOSITION MIRRORS THE BRANCH'S SELECTION
            // ON THE BASE, for the same reason — it was the 275-337 s cost this bead exists to cut,
            // and it answered nothing the branch's own red suites did not already ask. The
            // base's fences run instead (cheap, ~12-60 s); each red suite is judged by the
            // base-suite cache below, or a targeted rerun that pays for only the suites the
            // cache could not answer.
            let base_comp = Composition::Fences;
            let unit_base_cmd;
            let base_cmd = if matches!(comp, Composition::Unit { .. }) {
                unit_base_cmd = compose::gate_string(&comp, base_cmd).0;
                &unit_base_cmd
            } else {
                base_cmd
            };
            let base_fkey = self.fences_key(&base_tree, &limits.deny);
            let (r, o, ph) = run_composed(
                w,
                &tree,
                &base_comp,
                &with_bins(
                    env(
                        &base_rev,
                        "base trial — confirming whether base is independently red",
                    ),
                    bdef.as_ref(),
                    base_tools.as_ref(),
                ),
                &timeout,
                &limits,
                &mut self.s.test_secs,
                base_cmd,
                base_tools.as_ref(),
                jobs,
                &base_required,
                "base-",
                base_fkey.as_ref(),
                &mut |_, _| {},
                &mut None,
                &mut None,
                &mut false,
                &mut Vec::new(),
                None,
                &mut |_| {},
            );
            base_tiers = take_tiers(w, tiers_file.as_deref());
            let before_tests = r != 0 && ph.last().is_some_and(|(n, _)| n == "base-tools" || n == "base-build");
            self.s.phases.extend(ph);
            if stall::is_stall(r, &o) {
                return stall_verdict(&self.s.phases, &o);
            }
            if r == 124 && by_deadline && last_phase_charged(&self.s.phases) {
                return killed_verdict(&self.s.phases, budget, deadline, self.s.test_secs, base_cmd, &o);
            }
            base_rc = r;
            base_out = o;
            base_ran = r != 124 && r != NOVERDICT && !before_tests;
        }
        if w.signalled() {
            return v(
                NOVERDICT,
                "died",
                format!("gate: signalled during the base trial for {br}"),
            );
        }
        // sp-kqger fix: the base's own `bin` tools (if its tree declares any, e.g. a
        // tree-owned testenv, sp-isom7) outlive the `if let` above, so the image-tag query
        // and the targeted rerun below can use them too — never bare names on the release's
        // PATH, which may not resolve at all for a tree whose testenv it cannot run.
        let base_bdef: Option<&def::Def> = base_gate.as_ref().and_then(|(_, d)| d.as_ref());
        let base_tools_ref: Option<&Tools> = base_tools.as_ref().and_then(Option::as_ref);

        // EACH RED IS JUDGED ON THE BASE ON THAT SUITE (sp-hh5h0). A branch red the base
        // trial did not run — its selection differed, or --deadline deferred it — is run on
        // the base now, by name, before anyone is blamed. A suite the base does not have is
        // the branch's own and needs no run.
        //
        // sp-kqger: THE BASE-SUITE CACHE. Since the base trial above never ran the branch's
        // suites at all (a suites composition is always judged fences-only now), every named
        // red suite reaches this loop. Each is answered by `basecache` — keyed on the base
        // tree (already this cache's own directory), the suite, the gate's harness and the
        // testenv image a rebuild of the suite container would change — or, on a miss, by the
        // same targeted rerun the bash's "unrun" suites always used, now paying for only the
        // suites the cache could not answer. A full cache hit skips the rerun entirely: a
        // flip-suspect (green in the cache, red on the branch) re-runs nothing extra.
        let mut absent: Vec<String> = Vec::new();
        if let Some(declared) = &base_testenv {
            absent = parse::red_units(&out, &tiers).into_iter().filter(|u| !declared.contains(u)).collect();
        } else if base_ran {
            let base_ran_set = parse::ran_suites(&base_out, &base_tiers);
            let cacheable = matches!(comp, Composition::Suites { .. });
            let mut image_tag: Option<String> = None;
            let mut image_tag_tried = false;
            let mut unrun: Vec<String> = Vec::new();
            for s in parse::red_suites(&out, &tiers) {
                if base_ran_set.contains(&s) {
                    continue;
                }
                if !w.ls_tree_has(&repo, &base_rev, &format!("spira/{s}")) {
                    absent.push(s);
                    continue;
                }
                if cacheable {
                    if !image_tag_tried {
                        image_tag_tried = true;
                        // A pure hash of the suite container's build closure in this tree
                        // (Containerfile, deps.toml) — the fourth key component, alongside
                        // the base tree, the suite and the harness. None when it cannot be
                        // read: every lookup below then misses, and nothing is cached.
                        let t = w.now();
                        let (tag_rc, tag_out) = w.run_gate(
                            &tree,
                            &with_bins(
                                env(
                                    &base_rev,
                                    "testenv image tag (sp-kqger base-suite cache)",
                                ),
                                base_bdef,
                                base_tools_ref,
                            ),
                            &eff(self.s.test_secs),
                            "\"${SPIRA_TESTENV_BIN:-testenv}\" container tag",
                        );
                        self.s.test_secs += w.now().saturating_sub(t);
                        self.s
                            .phases
                            .push(("base-image-tag".into(), w.now().saturating_sub(t)));
                        image_tag = (tag_rc == 0)
                            .then(|| tag_out.trim().to_string())
                            .filter(|s| !s.is_empty());
                    }
                    if let Some(tag) = &image_tag {
                        let hit = basecache::path(&self.s.verdict_dir, &self.s.repo_name, &base_tree, &s)
                            .and_then(|p| w.read(&p))
                            .and_then(|e| basecache::fresh(&e, &self.s.harness_h, tag));
                        if let Some(pass) = hit {
                            base_out.push_str(&format!(
                                "\n  {s:<32} {} cached (sp-kqger base-suite cache)",
                                if pass { "ok     " } else { "RED    " }
                            ));
                            if !pass {
                                base_rc = base_rc.max(1);
                            }
                            continue;
                        }
                    }
                }
                unrun.push(s);
            }
            if !unrun.is_empty() {
                let rerun = base_rerun_cmd(&unrun);
                let t = w.now();
                let (r, o) = run_gate_uncached_once(
                    w,
                    &tree,
                    &with_bins(
                        env(
                            &base_rev,
                            "base trial — the branch's red suites the base trial did not run",
                        ),
                        base_bdef,
                        base_tools_ref,
                    ),
                    &eff(self.s.test_secs),
                    &rerun,
                );
                self.s.test_secs += w.now().saturating_sub(t);
                self.s
                    .phases
                    .push(("base-rerun".into(), w.now().saturating_sub(t)));
                if r == 124 && by_deadline {
                    return deadline_verdict(deadline, "base-rerun", self.s.test_secs, &rerun, &o);
                }
                if w.signalled() {
                    return v(
                        NOVERDICT,
                        "died",
                        format!("gate: signalled during the base trial for {br}"),
                    );
                }
                let rerun_tiers = take_tiers(w, tiers_file.as_deref());
                base_tiers.extend(rerun_tiers.iter().cloned());
                if !o.is_empty() {
                    base_out.push_str(&format!(
                        "\ngate: re-ran on {base} ({}): {}\n{o}",
                        short(&base_rev),
                        unrun.join(" ")
                    ));
                }
                if r != 0 && base_rc == 0 {
                    base_rc = r;
                }
                // sp-kqger: warm the cache with whatever this rerun actually judged. A suite
                // it never reported on (a fault, an unexpected timeout) is left uncached —
                // the next gate asks again rather than trusting a run that did not answer.
                if let Some(tag) = &image_tag {
                    let ran = parse::ran_suites(&o, &rerun_tiers);
                    let fresh_reds = parse::red_suites(&o, &rerun_tiers);
                    let when = w.utc();
                    let at = w.stamp();
                    for s in &unrun {
                        if !ran.contains(s) {
                            continue;
                        }
                        let Some(p) = basecache::path(&self.s.verdict_dir, &self.s.repo_name, &base_tree, s) else {
                            continue;
                        };
                        let Some(dir) = p.parent() else { continue };
                        let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
                            continue;
                        };
                        w.mkdir_p(dir);
                        w.write_atomic(
                            dir,
                            name,
                            &basecache::render(!fresh_reds.contains(s), &self.s.harness_h, tag, &when, at),
                        );
                    }
                }
            }
        }
        if spira_config::scratch::is_exhaustion(&base_out) {
            return v(NOVERDICT, "scratch-short", format!(
                "gate: {name}'s base trial ran out of scratch space — the host's room; it judged neither {base} nor {br}.\n{}\n{}",
                self.scratch_cause(&base_out),
                parse::tail_bytes(&base_out, 4000)));
        }
        if parse::missing_built_binary(&base_out) || !w.target_intact(&tree) {
            return v(NOVERDICT, "target-vanished", format!(
                "gate: {name}'s a binary its build produced is missing at test time — the harness's target; it judged neither {base} nor {br}.\n{}",
                parse::tail_bytes(&base_out, 4000)));
        }
        if parse::cache_transport_failure(&base_out) {
            return v(NOVERDICT, "build-cache-fault", format!(
                "gate: {name}'s base trial lost its compiler cache — the host's cache server; it judged neither {base} nor {br}: {}\n{}",
                parse::cache_failure_line(&base_out).unwrap_or_default(),
                parse::tail_bytes(&base_out, 4000)));
        }
        let spaced = |v: &[String]| v.join(" ");
        // A held flip passed its rerun, so no base comparison can clear it.
        let attribution = if rerun.held {
            Attribution::BranchRed("phase:test".into())
        } else if testenv.is_some() && base_testenv.is_none() {
            if matches!(base_def, Ok(Resolved::Column(_))) {
                Attribution::BranchRed(parse::red_units(&out, &tiers).into_iter().next().unwrap_or_else(|| "-".into()))
            } else {
                Attribution::BaseUntestable
            }
        } else {
            parse::attribute((&out, &tiers), base_ran, base_rc, (&base_out, &base_tiers), &absent)
        };
        if matches!(attribution, Attribution::BaseRed(_)) {
            let reds = parse::red_suites(&base_out, &base_tiers);
            let timeouts = parse::timed_out_suites(&base_out);
            let retryable = base_testenv.is_none()
                && !reds.is_empty()
                && reds.iter().all(|s| {
                    !timeouts.contains(s) && w.ls_tree_has(&repo, &base_rev, &format!("spira/{s}"))
                });
            if retryable {
                let t = w.now();
                let (rr, o) = run_gate_uncached_once(
                    w,
                    &tree,
                    &with_bins(
                        env(
                            &base_rev,
                            "base trial — a base red must reproduce before it holds a branch",
                        ),
                        base_bdef,
                        base_tools_ref,
                    ),
                    &eff(self.s.test_secs),
                    &base_rerun_cmd(&reds),
                );
                self.s.test_secs += w.now().saturating_sub(t);
                self.s
                    .phases
                    .push(("base-retry".into(), w.now().saturating_sub(t)));
                if rr == 124 && by_deadline {
                    return deadline_verdict(deadline, "base-retry", self.s.test_secs, &base_rerun_cmd(&reds), &o);
                }
                if w.signalled() {
                    return v(
                        NOVERDICT,
                        "died",
                        format!("gate: signalled during the base trial for {br}"),
                    );
                }
                let rerun_tiers = take_tiers(w, tiers_file.as_deref());
                base_tiers.extend(rerun_tiers.iter().cloned());
                let ran = parse::ran_suites(&o, &rerun_tiers);
                let again = parse::red_suites(&o, &rerun_tiers);
                if reds.iter().all(|s| ran.contains(s) && !again.contains(s)) {
                    self.s.suite = reds[0].clone();
                    return v(NOVERDICT, "base-flake", format!(
                        "gate: {name}'s base trial was red on {} but did not reproduce on a second run of {base} — a flake, not a base red.\ngate: no verdict for {br}; it is re-gated, not held.\n--- {base}'s first output ---\n{}\n--- the retry ---\n{o}",
                        spaced(&reds), parse::tail_bytes(&base_out, 4000)));
                }
            }
        }
        match attribution {
            Attribution::BranchRed(s) => {
                self.s.suite = s;
                if base_ran && base_rc != 0 {
                    let base_reds = parse::red_units(&base_out, &base_tiers);
                    let (own, inherited): (Vec<String>, Vec<String>) = parse::red_units(&out, &tiers).into_iter().partition(|x| !base_reds.contains(x));
                    let own = if rerun.held {
                        format!("charged to this branch without a base comparison: {}", spaced(&own))
                    } else {
                        format!("red on this branch and not on {base}: {}", spaced(&own))
                    };
                    return v(FAIL, "branch-red", format!(
                        "gate: {name}'s own gate failed: {cmd}\n{out}\ngate: {own}\ngate: inherited, not judged (red on {base} too): {}\ngate: {base} is red on: {}{}",
                        spaced(&inherited), spaced(&base_reds), rerun.text));
                }
                if let Some(flips) = (!rerun.held).then(|| self.shared_unit_red(&out, &tiers)).flatten() {
                    let notes: String = flips.iter().map(|(t, beads)| format!(
                        "gate: not judged — {t} also failed on {} with disjoint diffs in the last 7d: a red on the base or in the gate, not this branch's\n",
                        beads.join(", "))).collect();
                    let held = self.file_flips(&flips, &out);
                    let held = if held.is_empty() {
                        String::new()
                    } else {
                        let line = format!("gate: held back by the flip cap ({MAX_GATE_FLIPS}): {} — no deletion incident filed", held.join(" "));
                        self.w.eprint(&line);
                        format!("{line}\n")
                    };
                    return v(PASS, "pass", format!("gate: {name}'s own gate failed: {cmd}\n{out}\n{notes}{held}"));
                }
                let failed = parse::failed_tests(&out);
                let closing = if !base_ran && rerun.held {
                    let said = if base_out.trim().is_empty() { String::new() } else { format!("\n--- {base}'s own attempt ---\n{}", parse::tail_bytes(&base_out, 4000)) };
                    format!("gate: {base} gave no verdict; a held flip is charged to this branch without it.{said}")
                } else if matches!(comp, Composition::Unit { .. }) && failed.is_empty() {
                    format!("gate: {base}'s fences pass, so the red is charged to this branch.")
                } else if matches!(comp, Composition::Unit { .. }) {
                    format!("gate: {base}'s fences pass; its tests were not run (unit mode tries the base's fences only), so the red is charged to this branch: {}", spaced(&failed))
                } else {
                    format!("gate: the same command passes against {base}, so this is the branch's own.")
                };
                v(FAIL, "branch-red", format!("gate: {name}'s own gate failed: {cmd}\n{out}\n{closing}{}", rerun.text))
            }
            Attribution::BaseTimeout(s) => {
                self.s.suite = s;
                let t: String = parse::timed_out_suites(&base_out).iter().fold(String::new(), |acc, x| acc + x + " ");
                v(NOVERDICT, "base-timeout", format!(
                    "gate: {name}'s base trial timed out on {t}— no verdict for {br}.\ngate: a killed suite cannot prove the base is broken; retry when the box is quieter."))
            }
            Attribution::BaseRed(_) if testenv.is_none() && !parse::red_units(&out, &tiers).is_empty() => {
                let reds = parse::red_units(&out, &tiers);
                let green: Vec<String> = parse::ran_suites(&out, &tiers).into_iter().filter(|x| !reds.contains(x)).collect();
                self.s.pass_suites = if green.is_empty() { "-".into() } else { green.join(",") };
                let checked = fence::summary(&fences, &out);
                v(PASS, "pass", format!(
                    "{}gate: gate PASS covered suites: {}\ngate: inherited, not judged (red on {base} too, so not this branch's): {}\ngate: {base} is red on: {}\n--- {base}'s own output ---\n{}",
                    if checked.is_empty() { String::new() } else { format!("gate: fences checked: {checked}\n") },
                    self.s.pass_suites, spaced(&reds), spaced(&parse::red_units(&base_out, &base_tiers)), parse::tail_bytes(&base_out, 8000)))
            }
            Attribution::BaseRed(s) => {
                let s = if s == "-" && matches!(comp, Composition::Unit { .. }) {
                    parse::failed_tests(&base_out)
                        .into_iter()
                        .next()
                        .or_else(|| parse::fence_refusal(&base_out))
                        .unwrap_or(s)
                } else {
                    s
                };
                self.s.suite = s;
                let reds = parse::red_units(&base_out, &base_tiers).join("\n");
                let reds = if reds.is_empty() { "(no suite named; read the output)".to_string() } else { reds };
                v(BASEFAIL, "base-red", format!(
                    "gate: {name}'s own gate fails against {base} — this branch did not cause it.\ngate: command: {cmd}\ngate: red on {base}: {reds}\n--- {base}'s own output ---\n{}\n--- this branch's output ---\n{}\ngate: fix the repository, or clear that command from {map}.",
                    parse::tail_bytes(&base_out, 8000), parse::tail_bytes(&out, 4000)))
            }
            Attribution::BaseUntestable => {
                // sp-e5v53-2: name exactly why, from whatever the base side actually
                // produced — the fences' own failure when base_ran never became true at
                // all, or the targeted rerun's own fault output (a testenv VERDICT FAULT,
                // its stderr) when it ran but could not judge. An attempt that produced
                // nothing at all is said as that, never silently as "cannot be established"
                // alone — a reader should never have to go read gate.log's phases to learn
                // whether the base was tried.
                let why = if base_out.trim().is_empty() {
                    "gate: the base side produced no output at all — see gate.log's phases for whether it ran.".to_string()
                } else {
                    format!("--- {base}'s own attempt ---\n{}", parse::tail_bytes(&base_out, 4000))
                };
                v(NOVERDICT, "base-untestable", format!(
                    "gate: {name}'s own gate failed: {cmd}\n{out}\ngate: and the same command could not be tried against {base}, so whose fault this is\ngate: cannot be established — refusing to charge it to the branch on a guess.\n{why}"))
            }
        }
    }

    /// DESIGN.md "Composition": suites mode never looks; unit mode reads the touched set
    /// (landing ref → the revision under test) and the workspace graph of the gate tree.
    #[allow(clippy::too_many_arguments)]
    fn composition(
        &mut self,
        mode: GateMode,
        ctx: &Ctx,
        repo: &Path,
        base: &str,
        rev: &str,
        tree: &Path,
    ) -> Composition {
        if mode == GateMode::Suites {
            return Composition::Suites { why: "mode".into() };
        }
        let Some(unit_cap) = key::digits(ctx.var("SPIRA_GATE_UNIT_MAX_CRATES")).filter(|n| *n > 0) else {
            self.w.eprint(&format!("gate: SPIRA_GATE_UNIT_MAX_CRATES={:?} is not a positive crate count", ctx.var("SPIRA_GATE_UNIT_MAX_CRATES")));
            return Composition::Suites { why: "unit-cap-config".into() };
        };
        let forces = Forces {
            gate_all: ctx.var("SPIRA_GATE_ALL") == "1",
            unit_cap: Some(unit_cap as usize),
        };
        let changed = match self.w.diff_raw(repo, base, rev) {
            Ok(c) => c,
            Err(e) => {
                self.w.eprint(&format!(
                    "gate: cannot read the touched set {base}..{rev}: {e}"
                ));
                return Composition::Suites {
                    why: "no-diff".into(),
                };
            }
        };
        let members = self.members(ctx, tree);
        match &members {
            Ok(m) => self.s.members = m.clone(),
            Err(e) => self.w.eprint(&format!("gate: cargo metadata failed in the gate tree: {e}")),
        }
        let comp = compose::compose(
            mode,
            &forces,
            &changed,
            members.as_deref().map_err(String::as_str),
        );
        if let (Composition::Unit { test_bins, .. }, Ok(m)) = (&comp, &members) {
            self.s.test_bin_files = compose::bin_files(test_bins, m);
        }
        comp
    }

    /// The command PATH (from SPIRA_RELEASE) and the build cache's environment. Err only when SPIRA_RELEASE does not give a PATH; a missing build cache is kept
    /// in `cache_refusal` for whatever builds to refuse on.
    fn resolve_build(&mut self, ctx: &Ctx) -> Result<(), String> {
        let w = self.w;
        match spira_config::release_path_from_env_with_tail(Some(ctx.var(spira_config::RELEASE_ENV)), ctx.var("SPIRA_PATH")) {
            Ok(p) => self.s.path = p,
            Err(e) => return Err(e.to_string()),
        }
        // THE BUILD CACHE (sp-z61hj; spira-config/DESIGN-build-cache.md): every cargo build the
        // trial runs — the tools, the unit phases, the build fence, testenv's — compiles
        // through the box's one sccache, resolved on the PATH the command gets. Resolved here,
        // required where the trial builds in the tree (below: absent is a refusal, never a cold
        // build of every dependency); a definition that builds nothing never needs it.
        // SPIRA_BUILD_CACHE=off opts out, loudly.
        self.s.build_env = spira_config::build::cargo_home_env(|k| {
            let v = ctx.var(k);
            (!v.is_empty()).then(|| v.to_string())
        });
        match w.build_wrapper(&self.s.path, ctx.var(spira_config::build::CACHE_ENV)) {
            Ok(wr) => {
                if wr == spira_config::build::Wrapper::Off {
                    w.eprint(&format!("gate: {}", wr.describe()));
                }
                // The token keeps every other admission (testenv's run slot and unit pool) inherited.
                // THE SHARED STORE (sp-xtdqi): `SPIRA_SCCACHE_DAV_ADDR`, resolved in-process
                // (`merge_resolved_config`, `Real::context`) the same as every other
                // `spira.toml`-only key this `ctx` already carries — never a bare env read.
                let store = spira_config::build::Store::from_values(|k| {
                    let v = ctx.var(k);
                    (!v.is_empty()).then(|| v.to_string())
                });
                self.s.build_env.extend(wr.env(store.as_ref()));
                self.s.build_env.push((spira_config::admission::INHERIT_ENV.to_string(), "gate".to_string()));
            }
            Err(e) => self.s.cache_refusal = Some(e),
        }
        Ok(())
    }

    /// The active release's `bin`, when this run's tools are the release's: the definition
    /// builds tools, the tree's dependency closure of them is readable, and none of `changed`
    /// is in it. Anything unreadable builds from the tree instead, never guesses.
    fn release_tools(&self, ctx: &Ctx, tree: &Path, d: Option<&def::Def>, changed: Option<&[String]>) -> Option<PathBuf> {
        let d = d.filter(|d| !d.bins.is_empty())?;
        let Some(changed) = changed else {
            self.w.eprint("gate: tools built from the tree (the touched set cannot be read)");
            return None;
        };
        let release = ctx.var(spira_config::RELEASE_ENV);
        if release.is_empty() {
            return None;
        }
        let members = match self.members(ctx, tree) {
            Ok(m) => m,
            Err(e) => {
                self.w.eprint(&format!("gate: tools built from the tree (cargo metadata: {})", e.trim()));
                return None;
            }
        };
        let closure = match toolkey::closure(&members, &d.packages()) {
            Ok(c) => c,
            Err(e) => {
                self.w.eprint(&format!("gate: tools built from the tree ({e})"));
                return None;
            }
        };
        let dirs: Vec<String> = closure.iter().map(|m| m.dir.clone()).collect();
        if let Some(c) = toolkey::first_touched(changed, &dirs) {
            self.w.eprint(&format!("gate: tools built from the tree ({c} is in their source closure)"));
            return None;
        }
        Some(Path::new(release).join("bin"))
    }

    fn members(&self, ctx: &Ctx, tree: &Path) -> Result<Vec<compose::Member>, String> {
        self.w
            .cargo_metadata(tree, &self.s.path, ctx.var("HOME"))
            .and_then(|j| compose::parse_metadata(&j))
    }

    fn fences_key(&self, tree: &str, deny: &spira_config::unit_tier::DenyList) -> Option<crate::fencecache::Key> {
        let deny = crate::fencecache::deny_id(deny, &self.s.bead);
        crate::fencecache::path(&self.s.verdict_dir, &self.s.repo_name, tree)
            .map(|path| crate::fencecache::Key { path, harness: self.s.harness_h.clone(), deny })
    }

    /// `gate_at`: through the port, which proves HEAD == want.
    fn gate_at(&self, repo: &Path, tree: &Path, rev: &str, want: &str) -> Result<(), String> {
        if want.is_empty() {
            return Err(format!(
                "gate: cannot resolve {rev} in {}",
                self.s.repo_name
            ));
        }
        self.w.checkout(repo, tree, rev, want)
    }

    /// Each test `out` shows red that carries a test id, once.
    fn red_tests(&self, out: &str, ctx: &Ctx, repo: &Path, base: &str, rev: &str, tree: &Path) -> Vec<crate::publish::RedTest> {
        let failed = parse::failed_test_packages(out);
        if failed.is_empty() {
            return Vec::new();
        }
        let w = self.w;
        let changed = w.diff_raw(repo, base, rev).ok();
        let members = crate::telemetry::members(w, ctx, tree).ok();
        let mut reds: Vec<crate::publish::RedTest> = Vec::new();
        for (test, package) in failed {
            let Some(id) = crate::ports::flip_test_id(&test).and_then(|i| i.strip_prefix("test:").map(String::from)) else {
                w.eprint(&format!("gate: red test {test} carries no test id; no test/ topic for it"));
                continue;
            };
            if reds.iter().any(|r| r.id == id) {
                continue;
            }
            let touches_crate = package.and_then(|p| {
                let members = members.as_deref().filter(|m| m.iter().any(|m| m.name == p))?;
                Some(crate::publish::touches(changed.as_deref()?, members, &p))
            });
            reds.push(crate::publish::RedTest { id, touches_crate });
        }
        reds
    }

    /// `self.s.changed` entries are `<status>\t<path>`; the ejection record keys on paths alone.
    fn changed_paths(&self) -> Vec<String> {
        self.s.changed.iter().map(|e| e.rsplit('\t').next().unwrap_or(e).to_string()).collect()
    }

    /// The failing tests of `out` when the unit test phase is its only red and every failing test
    /// also failed on other beads with disjoint diffs; `None` on any doubt, leaving the red the branch's.
    fn shared_unit_red(&self, out: &str, tiers: &[Tier]) -> Option<Vec<(String, Vec<String>)>> {
        let tip = self.s.branch_tip.as_str();
        if self.s.bead.is_empty() || tip.is_empty() || tip == "-" || parse::red_units(out, tiers) != ["phase:test"] || parse::failed_tests(out).is_empty() || parse::red_fence(out) {
            return None;
        }
        let digest = ejection::digest(tip, &self.changed_paths(), out);
        let prior = self.w.lc_prior_failures(self.w.now() as i64 - ejection::LOOKBACK_SECS).ok()?;
        ejection::flipped(&self.s.bead, &digest, &prior)
    }

    /// One deletion incident for each of the first [`MAX_GATE_FLIPS`] flipping tests; returns the
    /// rest, held back. A filing, failed or held, never changes the verdict.
    fn file_flips(&self, flips: &[(String, Vec<String>)], out: &str) -> Vec<String> {
        let failures = ejection::failures(out);
        let (filed, held) = flips.split_at(flips.len().min(MAX_GATE_FLIPS));
        for (test, beads) in filed {
            let at = failures.iter().find(|f| &f.test == test).and_then(|f| f.location.clone()).unwrap_or_else(|| "an unknown location".into());
            let named = match crate::ports::flip_test_id(test) {
                Some(id) => format!("{test} [{id}]"),
                None => test.clone(),
            };
            let title = format!("test {named} flips: red on {} beads with disjoint diffs", beads.len() + 1);
            let body = format!(
                "{named} fails at {at} on {} (tip {}) and on {} with disjoint diffs: a test that fails on unrelated diffs flips.\n\nDelete it in the same round (law-a-test-that-flips-is-deleted) and file a follow-on bead that restores the coverage it gave.\n",
                self.s.bead, self.s.branch_tip, beads.join(", "));
            if let Err(e) = self.w.file_flip(&self.s.repo_name, test, &title, &body) {
                self.w.eprint(&format!("gate: could not file the deletion of flipping test {test}: {e}"));
            }
        }
        held.iter().map(|(test, _)| test.clone()).collect()
    }

    /// EJECTED SUITES: the first line of `$SPIRA_RUN/ejected/<bead>` — the suites a
    /// withdrawal is known to have reddened (spira-claim reopen writes it). Its own
    /// directory, not the retired landstate ledger's (sp-2c1n0).
    /// Records the run's move to `to`. A move the machine refuses, or cannot write, or a
    /// `gate cancel` found at the boundary, is the NO_VERDICT that ends the run.
    fn mv(&mut self, to: GateState, reason: &str) -> Result<(), Verdict> {
        let w = self.w;
        let Some(r) = self.s.machine.as_mut() else { return Ok(()) };
        let run = Path::new(&self.s.run);
        r.enter(to, reason, w.now()).map_err(|e| v(NOVERDICT, "machine-fault", e))?;
        w.machine_save(run, r).map_err(|e| {
            v(NOVERDICT, "machine-fault", format!("gate: cannot record the gate's move to {}: {e} — refusing to judge what it cannot record", to.as_str()))
        })?;
        if w.machine_cancelled(run, &r.id) {
            return Err(v(NOVERDICT, "cancelled", "gate: cancelled by `gate cancel`"));
        }
        Ok(())
    }

    /// The run's last move: its verdict. A record that cannot be written is said, not hidden.
    fn conclude(&mut self, vd: &Verdict) {
        let w = self.w;
        let Some(r) = self.s.machine.as_mut() else { return };
        let run = Path::new(&self.s.run);
        let why = format!("{} {}", outcome(vd.status), vd.reason);
        if let Err(e) = r.enter(GateState::Verdict, &why, w.now()).and_then(|_| w.machine_save(run, r)) {
            w.eprint(&format!("gate: the verdict could not be recorded for `gate status`: {e}"));
        }
        w.machine_clear_cancel(run, &r.id);
    }

    fn ejected(&self, ctx: &Ctx) -> String {
        if self.s.bead.is_empty() {
            return String::new();
        }
        let run = ctx.var("SPIRA_RUN");
        let run = if run.is_empty() { system_paths::NONEXISTENT } else { run };
        let ej = PathBuf::from(format!("{run}/ejected/{}", self.s.bead));
        self.w
            .read(&ej)
            .and_then(|c| c.lines().next().map(str::to_string))
            .unwrap_or_default()
    }

    /// The config document's own `certify_par`, read fresh; else `SPIRA_CERTIFY_PAR` as this
    /// trial's `Ctx` froze it at start; else derived from the box. Called on every pass of the
    /// admission wait (sp-q20wb): the live config read is what lets a limit raised in the
    /// file admit a gate that is already waiting — the frozen `Ctx` value cannot change
    /// mid-trial, since conf.sh exported it once, before this process's `exec`.
    fn admission_par(&self, ctx: &Ctx) -> u64 {
        if let Some(n) = self.w.certify_par_live() {
            return n.max(1);
        }
        if let Some(n) = key::digits(ctx.var("SPIRA_CERTIFY_PAR")) {
            return n;
        }
        let par = (self.w.nproc_all() / 4).max(1);
        let par_mem = (self.w.mem_avail_mib() / 400).max(1);
        par.min(par_mem)
    }

    /// Every PASS certifies the merged tree it judged (cert.rs; queue/DESIGN.md §8 D12): the
    /// record `queue land-local` requires before it lands a head with that tree. Keyed by
    /// `(repo, tree)` only; a PASS that never reached the merge certifies nothing.
    fn record_red(&self, vd: &Verdict) {
        let w = self.w;
        let Some(p) = crate::redcache::path(&self.s.verdict_dir, &self.s.key) else { return };
        let (Some(dir), Some(name)) = (p.parent(), p.file_name().and_then(|n| n.to_str())) else { return };
        w.mkdir_p(dir);
        w.write_atomic(dir, name, &crate::redcache::render(vd.status, &vd.reason, &self.s.suite, &w.utc(), w.stamp(), &self.s.caller, &self.s.branch_tip, &vd.msg));
    }

    fn certify(&self) {
        let w = self.w;
        let Some(dir) = cert::path(&self.s.verdict_dir, &self.s.repo_name, &self.s.merged_tree)
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
        else {
            return;
        };
        let c = cert::Cert {
            source: cert::Source::Gate,
            tree: self.s.merged_tree.clone(),
            repo: self.s.repo_name.clone(),
            rev: self.s.rev.clone(),
            branch: self.a.branch.clone(),
            by: self.s.caller.clone(),
            when: w.utc(),
            at: w.stamp(),
            harness: self.s.harness_h.clone(),
            suites: self.s.pass_suites.clone(),
        };
        w.mkdir_p(&dir);
        w.write_atomic(&dir, &self.s.merged_tree, &cert::render(&c));
    }

    /// What filled the room: the user's quota or the filesystem (by the error the build hit),
    /// and the target root's room and what the gate's own targets held.
    fn scratch_cause(&self, out: &str) -> String {
        let lower = out.to_lowercase();
        let what = if lower.contains("disk quota exceeded") {
            "the user's quota ran out (the filesystem may still have room)"
        } else {
            "the filesystem ran out of space"
        };
        format!("gate: {what}\n{}", self.w.target_room(&self.s.target_root, &self.s.run))
    }

    fn target_limits(ctx: &Ctx) -> Result<crate::target::Limits, String> {
        crate::target::Limits::from_vars(
            ctx.var("SPIRA_GATE_TARGET_CAP_MIB"),
            ctx.var("SPIRA_TMPFS_SHED_FREE_MIB"),
        )
    }

    /// Where the bead's builder built at its last submit, when the bead has one and the wait is configured.
    fn builders_dir(&self, ctx: &Ctx) -> Option<crate::ports::Builder> {
        let wait = key::digits(ctx.var("SPIRA_GATE_BUILDER_DIR_WAIT_SECS"))?;
        if self.s.bead.is_empty() {
            return None;
        }
        let (tip, dir) = self.w.lc_build_dir(&self.s.bead)?;
        Some(crate::ports::Builder { bead: self.s.bead.clone(), tip, dir, wait: std::time::Duration::from_secs(wait), path: self.s.path.clone() })
    }

    /// The refusals a tree build meets before it starts: no build cache, a target that cannot be prepared.
    fn prepare_build_tree(&self, ctx: &Ctx, tree: &Path, in_builders_dir: bool) -> Result<crate::telemetry::BuildDir, Verdict> {
        let w = self.w;
        if let Some(e) = &self.s.cache_refusal {
            return Err(v(NOVERDICT, "no-build-cache", format!("gate: {e} — refusing to judge")));
        }
        let lim = match Self::target_limits(ctx) {
            Ok(l) => l,
            Err(e) => return Err(v(NOVERDICT, "target-cap-unset", format!("gate: {e} — refusing to judge"))),
        };
        let short = |e: String| Err(v(NOVERDICT, "scratch-short", format!("{e}\ngate: the scratch target could not be prepared on the host, not a fault in the branch.")));
        let builder = if in_builders_dir { self.builders_dir(ctx) } else { None };
        match w.target_on_tmpfs(tree, ctx.var("SPIRA_GATE_TARGET_ROOT"), &self.s.run, &lim, builder.as_ref(), &self.s.repo_name) {
            Ok(out) => {
                w.eprint(&out.line);
                Ok(out.build_dir)
            }
            Err(e) => short(e),
        }
    }

    /// The one way out: meters, records, certifies and cleans up.
    /// `--release-bins` after a PASS (sp-z61hj): `cargo build --release --workspace` of the
    /// judged tree in the gate tree — its build directories are on tmpfs and it compiles
    /// through the build cache, so a hand landing writes nothing to the disk for it. A failed
    /// build empties `target/release`, so `queue land-local --worktree` can never ship an
    /// older tree's binaries from it (fail closed). The verdict is unchanged: it judged the
    /// tree; the binaries are the landing's.
    fn release_bins(&mut self) {
        let w = self.w;
        let Some(tree) = self.s.tree.clone() else { return };
        let e = |k: &str, v: &str| (k.to_string(), v.to_string());
        let mut env = vec![
            e("PATH", &self.s.path),
            e(spira_config::RELEASE_ENV, &self.s.release),
            e("HOME", &self.s.home_dir),
            e("TERM", "dumb"),
        ];
        if let Some(t) = &self.s.tmpdir {
            env.push(e("TMPDIR", &t.to_string_lossy()));
        }
        env.extend(self.s.build_env.iter().cloned());
        let cmd = release_bins_command(self.s.jobs.max(1));
        let t0 = w.now();
        let (rc, out) = w.run_gate(&tree, &env, &self.s.timeout, &cmd);
        self.s.phases.push(("release-bins".into(), w.now().saturating_sub(t0)));
        let full = spira_config::room::is_space_failure(&out);
        if full && rc == 0 {
            w.run_gate(&tree, &env, &self.s.timeout, "find target/release -mindepth 1 -delete 2>/dev/null; true");
        }
        if rc == 0 && !full {
            w.eprint(&format!(
                "gate: --release-bins: the release binaries of tree {} are in {}/target/release — land with: queue land-local <repo> --head <sha> --members <…> --worktree {}",
                self.s.merged_tree,
                tree.display(),
                tree.display()
            ));
        } else {
            let tail: Vec<&str> = out.lines().rev().take(20).collect();
            w.eprint(&format!(
                "{}\ngate: --release-bins: the release build FAILED (exit {rc}){} — target/release emptied; there are no binaries to land",
                tail.into_iter().rev().collect::<Vec<_>>().join("\n"),
                if full { " writing to a full disk or an exhausted quota (EDQUOT/ENOSPC)" } else { "" }
            ));
        }
    }

    fn emit_ops(&self, run: &crate::telemetry::GateRun) {
        let w = self.w;
        let at = |secs: u64| std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs);
        let marks = &self.s.op_marks;
        let op = |phase: Option<&str>, start: u64, secs: u64, cost, tests| spira_otel::ops::Op {
            operation: "gate".into(),
            phase: phase.map(String::from),
            subject: if run.bead.is_empty() { run.branch.clone() } else { run.bead.clone() },
            repo: Some(run.repo.clone()).filter(|r| !r.is_empty()),
            start: at(start),
            duration: std::time::Duration::from_secs(secs),
            result: run.status.clone(),
            cost,
            tests,
            place: None,
        };
        let between = |a: Option<&spira_otel::cgroup::Mark>, b: Option<&spira_otel::cgroup::Mark>| Some(b?.cost_since(a?));
        match (&marks.build, &marks.test, &self.s.unit_timings) {
            (build, Some(test), Some(t)) => {
                if let Some(b) = build {
                    w.emit_op(&op(Some("build"), b.0, run.unit_build_secs, between(b.1.as_ref(), test.1.as_ref()), None));
                }
                w.emit_op(&op(Some("tests"), test.0, run.unit_run_secs, between(test.1.as_ref(), marks.end.as_ref()), Some(t.tests)));
            }
            _ => w.emit_op(&op(None, self.s.start, run.ran_secs, None, None)),
        }
    }

    /// Wall seconds of a phase of the branch trial, when a unit test phase ran.
    fn unit_phase_secs(&self, name: &str) -> u64 {
        match self.s.unit_timings {
            Some(_) => self.s.phases.iter().filter(|(n, _)| n == name || (name == "test" && n.starts_with("test-") && n != "test-rerun")).map(|p| p.1).sum(),
            None => 0,
        }
    }

    fn unit_slowest(&self) -> String {
        self.s.unit_timings.as_ref().map_or(String::new(), |t| t.slowest_record())
    }

    /// ` unit_build_secs=… unit_run_secs=… unit_tests=… unit_slowest=…` after a unit test phase; empty without one.
    fn unit_suffix(&self) -> String {
        let Some(t) = &self.s.unit_timings else { return String::new() };
        let recompiled = parse::recompiled_secs(self.s.phases.iter().map(|(n, s)| (n.as_str(), *s))).map_or(String::new(), |_| " test_recompiled=1".into());
        format!(
            " unit_build_secs={} unit_run_secs={} unit_tests={} unit_slowest={}{recompiled}",
            self.unit_phase_secs("build"),
            self.unit_phase_secs("test"),
            t.tests,
            t.slowest_field(),
        )
    }

    fn deny_suffix(&self) -> String {
        if self.s.deny_label.is_empty() {
            String::new()
        } else {
            format!(" deny_list={}", self.s.deny_label)
        }
    }

    fn finish(&mut self, vd: Verdict) -> i32 {
        let mut vd = vd;
        let w = self.w;
        if vd.reason == "died" {
            if let Some(r) = &self.s.machine {
                if w.machine_cancelled(Path::new(&self.s.run), &r.id) {
                    vd = v(NOVERDICT, "cancelled", "gate: cancelled by `gate cancel`");
                }
            }
        }
        vd = settle(vd);
        self.conclude(&vd);
        if let Some(t) = self.s.tmpdir.take() {
            w.remove_dir_all(&t);
        }
        // Before the verdict line, which stays the last line the gate prints.
        if let Some(sink) = self.s.test_events.take() {
            let lost = sink.close(crate::testevents::FLUSH);
            if lost > 0 {
                w.eprint(&format!("gate: {lost} test.result record(s) not sent to the Collector (the verdict does not read them)"));
            }
        }
        if !vd.msg.is_empty() {
            w.eprint(&vd.msg);
        }
        let repo_name = if self.s.repo_name.is_empty() {
            "?"
        } else {
            &self.s.repo_name
        };
        w.eprint(&format!(
            "gate: VERDICT={} reason={} branch={} repo={} suite={} ran={}",
            outcome(vd.status),
            vd.reason,
            self.a.branch,
            repo_name,
            self.s.suite,
            self.s.ran
        ));
        if !self.s.replayed && crate::redcache::recordable(vd.status, &vd.reason) {
            self.record_red(&vd);
        }
        if vd.status == PASS {
            self.certify();
            if self.a.release_bins {
                self.release_bins();
            }
        }
        if let Some(f) = self.s.filelist.take() {
            w.remove(&f);
        }
        if let Some(f) = self.s.steps_file.take() {
            w.remove(&f);
        }
        if let Some(f) = self.s.tiers_file.take() {
            w.remove(&f);
        }
        if let Some(t) = &self.s.tree {
            w.release_target(t, vd.status == PASS && self.a.release_bins, hands_on_build(&vd), self.s.target_cap_mib, &self.s.repo_name);
            w.remove(&PathBuf::from(format!("{}.lock.holder", t.display())));
            if self.s.held_lock && vd.status != PASS && w.exists(&t.join(".git")) {
                w.remove_worktree(&self.s.repo, t);
            }
        }
        if self.s.armed {
            let ran = w.now().saturating_sub(self.s.start);
            let ts = w.utc();
            let kept = if vd.status == PASS {
                None
            } else {
                crate::telemetry::keep_gate_out(w, &self.s.run, &ts, &self.s.gate_out)
            };
            let slowest_step = self.s.slowest_step.as_ref().map_or(String::new(), |(n, s)| format!("{}:{s}", n.replace(' ', "_")));
            w.append(
                &self.s.gate_log,
                &format!(
                    "{} {} {} waited={}s ran={}s rc={} {}{}{}{}{}{}{}{}{}{} test_clock={}s{}{}\n",
                    w.utc(),
                    self.s.repo_name,
                    self.a.branch,
                    self.s.waited,
                    ran,
                    vd.status,
                    vd.reason,
                    meter_suffix(&self.s.compose, &self.s.phases, self.s.queue_secs),
                    self.s.build_timing.as_ref().map_or(String::new(), |(b, _)| b.suffix()),
                    self.unit_suffix(),
                    self.deny_suffix(),
                    tools_field(&self.s.tools_from, &self.s.phases),
                    if slowest_step.is_empty() { String::new() } else { format!(" slowest_step={slowest_step}") },
                    self.s.replay_note,
                    if self.s.waited_ms > 0 { format!(" waited_ms={}", self.s.waited_ms) } else { String::new() },
                    if self.s.build_dir.is_empty() { String::new() } else { format!(" build_dir={}", crate::telemetry::build_dir_kind(&self.s.build_dir)) },
                    self.s.test_secs,
                    kept.as_ref().map_or(String::new(), |p| format!(" out={}", p.display())),
                    if self.s.reruns.is_empty() { String::new() } else { format!(" reruns={}", self.s.reruns.join(",")) },
                ),
            );
            let (red_unit, red_line) = if outcome(vd.status) == "FAIL" && vd.reason == "branch-red" {
                let (u, l) = spira_config::red_at::red_at(&self.s.suite, &vd.msg);
                (if u.is_empty() { "-".to_string() } else { u }, l)
            } else {
                Default::default()
            };
            let run = crate::telemetry::GateRun {
                repo: self.s.repo_name.clone(),
                branch: self.a.branch.clone(),
                bead: self.s.bead.clone(),
                caller: self.s.caller.clone(),
                status: outcome(vd.status).into(),
                rc: vd.status,
                reason: vd.reason.clone(),
                waited_secs: self.s.waited,
                ran_secs: ran,
                gate_mode: self.s.gate_mode.clone(),
                compose: self.s.compose.clone(),
                branch_type: self.s.branch_type.clone(),
                queue_secs: self.s.queue_secs,
                phases: meter_suffix(&self.s.compose, &self.s.phases, 0)
                    .split_once(" phases=")
                    .map(|(_, p)| p.to_string())
                    .unwrap_or_default(),
                compiled: self.s.build_timing.as_ref().map_or(0, |(b, _)| b.compiled),
                fresh: self.s.build_timing.as_ref().map_or(0, |(b, _)| b.fresh),
                slowest: self.s.build_timing.as_ref().map_or(String::new(), |(b, _)| b.slowest_field()),
                build_dir: self.s.build_dir.clone(),
                cold_reason: self.s.cold_reason.clone(),
                unit_build_secs: self.unit_phase_secs("build"),
                unit_run_secs: self.unit_phase_secs("test"),
                unit_tests: self.s.unit_timings.as_ref().map_or(0, |t| t.tests),
                unit_slowest: self.unit_slowest(),
                red_unit,
                red_line,
                deny_list: self.s.deny_label.clone(),
                slowest_step,
                reruns: self.s.reruns.join(","),
            };
            if let Some((_, html)) = self.s.build_timing.as_ref().filter(|(_, h)| !h.is_empty()) {
                crate::telemetry::keep_report(w, &self.s.run, &ts, html);
            }
            crate::telemetry::append(w, &self.s.run, &ts, &run);
            // The branch's own run names its sender ahead of a later base run's.
            let killed_by = self.s.ran_testenv.then(|| Stopped::in_verdict(&self.s.gate_out).or_else(|| Stopped::in_verdict(&vd.msg))).flatten();
            w.publish(&crate::publish::messages(&run, killed_by.as_ref(), &self.s.branch_tree, &self.s.red_tests, w.stamp()));
            w.push_metrics(&run);
            self.emit_ops(&run);
            if let Some(y) = w.which("yield.sh") {
                if vd.status == PASS {
                    w.yield_sh(
                        &y,
                        &self.s.run,
                        &[
                            "pass",
                            &self.s.repo_name,
                            &self.a.branch,
                            &self.s.branch_tree,
                        ],
                    );
                } else {
                    let st = vd.status.to_string();
                    let detail = match vd.reason.as_str() {
                        "harness-fault" | "cache-wait" => parse::fault_detail(&vd.msg),
                        "deadline" | "build-stall" => parse::tail_bytes(&vd.msg, 4000),
                        _ => String::new(),
                    };
                    w.yield_sh(
                        &y,
                        &self.s.run,
                        &[
                            "record",
                            &self.s.repo_name,
                            &self.a.branch,
                            &st,
                            &vd.reason,
                            &self.s.branch_tree,
                            &self.s.suite,
                            &detail,
                        ],
                    );
                }
            }
        }
        if !self.s.bead.is_empty() && !self.s.branch_tip.is_empty() && self.s.branch_tip != "-" {
            let (o, d) = match vd.status {
                PASS => ("pass", self.s.key.clone()),
                NOVERDICT | BASEFAIL => ("infra", vd.reason.clone()),
                _ => ("red", vd.reason.clone()),
            };
            w.keep_logs(&[self.s.bead.as_str()], &[("trial.out".to_string(), vd.msg.clone().into_bytes())]);
            if o == "red" {
                w.lc_failure(&self.s.bead, &self.s.branch_tip, &self.changed_paths(), &vd.msg);
            }
            let (step, message) = if o == "red" { spira_config::red_at::red_at(&self.s.suite, &vd.msg) } else { Default::default() };
            let refused = w.lc_certify(&self.s.bead, &self.s.branch_tip, o, &d, &step, &message);
            if refused.contains("tip mismatch") && self.s.armed {
                w.append(
                    &self.s.gate_log,
                    &format!(
                        "{} {} {} tip-mismatch bead={} tested={} — the lifecycle row holds another tip; this {o} certifies nothing ({})\n",
                        w.utc(),
                        self.s.repo_name,
                        self.a.branch,
                        self.s.bead,
                        self.s.branch_tip,
                        refused.replace('\n', " ")
                    ),
                );
            }
        }
        vd.status
    }
}

fn summary_mismatch(listed: usize, runner_ran: Option<usize>) -> Option<String> {
    match runner_ran {
        Some(n) if listed < n => Some(format!(
            "the runner reported ran={n} but only {listed} suites could be named from its output"
        )),
        _ => None,
    }
}

/// The gate.log fields after the reason: ` compose=<label> phases=<name>:<secs>,… queue=<secs>
/// ` (queue only when the trial waited for a slot), empty until a composition was chosen. Readers split the note on spaces and take its first word
/// as the reason (yield.sh), so trailing fields are compatible.
pub fn meter_suffix(compose: &str, phases: &[(String, u64)], queue_secs: u64) -> String {
    if compose.is_empty() {
        return String::new();
    }
    let ph: Vec<String> = phases.iter().map(|(n, t)| format!("{n}:{t}")).collect();
    let ph = if ph.is_empty() {
        "-".to_string()
    } else {
        ph.join(",")
    };
    let queue = if queue_secs > 0 {
        format!(" queue={queue_secs}")
    } else {
        String::new()
    };
    format!(" compose={compose} phases={ph}{queue}")
}

/// ` tools=release` or ` tools=tree:<secs>` (the tools phase's wall), empty when the trial needed none.
pub fn tools_field(from: &str, phases: &[(String, u64)]) -> String {
    match from {
        "" => String::new(),
        "tree" => format!(" tools=tree:{}", phases.iter().find(|(n, _)| n == "tools").map_or(0, |p| p.1)),
        f => format!(" tools={f}"),
    }
}

/// The line the trial prints once it has chosen what to run.
pub fn describe(c: &Composition, unit_cap: &str) -> String {
    match c {
        Composition::Suites { why } => format!(
            "gate: composition=suites ({why}) — the repository's gate string, whole"
        ),
        Composition::Fences => {
            "gate: composition=fences — the fences and the build fence, suites off (nothing buildable touched, or gate_mode=fences)".into()
        }
        Composition::Unit { touched, crates, dropped, .. } => {
            let line = format!(
                "gate: composition=unit — fences (suites off, no build fence: the build phase is the compile check), then cargo build and test on the host for {} crates: {} (touched: {})",
                crates.len(),
                crates.join(" "),
                touched.join(" ")
            );
            if dropped.is_empty() {
                line
            } else {
                format!("{line} — narrowed past SPIRA_GATE_UNIT_MAX_CRATES={unit_cap}: not tested here (the round tests them): {}", dropped.join(" "))
            }
        }
    }
}

/// The line the trial prints when the round named suites against the bead.
pub fn describe_reentry(bead: &str, r: &compose::Reentry) -> Option<String> {
    if r.required.is_empty() && r.gone.is_empty() && r.invalid.is_empty() {
        return None;
    }
    let who = if bead.is_empty() { "this branch" } else { bead };
    let mut s =
        format!(
        "gate: re-entry — the round named suites against {who}; each must pass in this gate: {}",
        if r.required.is_empty() { "-".to_string() } else { r.required.join(" ") }
    );
    if !r.gone.is_empty() {
        s.push_str(&format!(
            " (no longer on the tree, nothing to run: {})",
            r.gone.join(" ")
        ));
    }
    if !r.invalid.is_empty() {
        s.push_str(&format!(
            " (not suite names, ignored: {})",
            r.invalid.join(" ")
        ));
    }
    Some(s)
}

/// Whether a phase's wall counts against SPIRA_GATE_DEADLINE (`base-` prefix ignored).
/// Compilation is never charged: a build is ended for stalling, not for taking long.
pub fn charged(name: &str) -> bool {
    !matches!(name.strip_prefix("base-").unwrap_or(name), "tools" | "fences" | "build" | "reentry-build" | "publish")
}

/// A re-entry phase is watched for stall and charged the suites' seconds testenv reports, not its wall.
fn reports_its_own_time(name: &str) -> bool {
    matches!(name.strip_prefix("base-").unwrap_or(name), "reentry")
}

pub fn last_phase_charged(phases: &[(String, u64)]) -> bool {
    phases.last().is_none_or(|(n, _)| charged(n))
}

/// NO_VERDICT: a build phase showed no progress for SPIRA_GATE_BUILD_STALL seconds.
pub fn stall_verdict(phases: &[(String, u64)], out: &str) -> Verdict {
    let phase = phases.last().map_or("-", |p| p.0.as_str());
    v(NOVERDICT, "build-stall", format!(
        "gate: build-stall — phase `{phase}` stopped making progress and was ended; it judged nothing.\n{}",
        parse::tail_bytes(out, 4000)))
}

pub struct Limits {
    pub deadline: u64,
    /// `SPIRA_GATE_BUDGET`: the suites' share of the deadline, and the gate phase's cutoff.
    pub budget: u64,
    pub stall: u64,
    /// One unit test's deadline: the period in seconds and the periods before it is terminated.
    pub unit_deadline: (u64, u64),
    /// The same pair for one test of a `tests/` target.
    pub integration_deadline: (u64, u64),
    pub deny: spira_config::unit_tier::DenyList,
    /// The registry's own text of that list, beads kept: what the lint's row rules read.
    pub deny_text: String,
    /// The files the unit composition's declared test binaries are in `target/debug`.
    pub test_bin_files: Vec<String>,
}

/// The most a charged phase may take, seconds (`base-` prefix ignored); the gate cap is no
/// shorter than the suites budget handed to testenv. Phases not listed take what is left of
/// the deadline.
pub fn phase_cap(name: &str, budget: u64) -> Option<u64> {
    match name.strip_prefix("base-").unwrap_or(name) {
        "gate" => Some(budget),
        _ => None,
    }
}

/// The last phase run, if it was killed at its own cap rather than by the whole-gate deadline.
pub fn phase_cap_hit(phases: &[(String, u64)], budget: u64) -> Option<(&str, u64, u64)> {
    let (name, ran) = phases.last()?;
    let cap = phase_cap(name, budget)?;
    (*ran >= cap).then_some((name.as_str(), *ran, cap))
}

/// NO_VERDICT: a phase was killed at its own cap, well inside the whole-gate deadline.
pub fn phase_cap_verdict(phase: &str, ran: u64, cap: u64, cmd: &str, out: &str) -> Verdict {
    v(NOVERDICT, "phase-cap", format!(
        "gate: phase `{phase}` was killed at its {cap}s cap (ran {ran}s) — the whole-gate deadline was not reached; it judged nothing.\ngate: command: {cmd}\n{out}"))
}

/// The verdict for a gate command killed (rc 124) under the deadline: the phase cap when
/// the last phase reached its own, else the whole-gate deadline.
pub fn killed_verdict(phases: &[(String, u64)], budget: u64, deadline: u64, ran: u64, cmd: &str, out: &str) -> Verdict {
    match phase_cap_hit(phases, budget) {
        Some((p, r, c)) if ran < deadline => phase_cap_verdict(p, r, c, cmd, out),
        _ => deadline_verdict(
            deadline,
            phases.last().map_or("-", |p| p.0.as_str()),
            ran,
            cmd,
            out,
        ),
    }
}

/// NO_VERDICT: the gate ran out of wall clock — in `phase` — and judged nothing.
pub fn deadline_verdict(deadline: u64, phase: &str, ran: u64, cmd: &str, out: &str) -> Verdict {
    v(NOVERDICT, "deadline", format!(
        "gate: deadline — phase `{phase}` was running when the gate hit its limit (ran {ran}s; whole-gate deadline {deadline}s, SPIRA_GATE_DEADLINE; phase caps in gate/DESIGN.md); it judged nothing.\ngate: command: {cmd}\n{out}"))
}

/// Run a composition's phases in order, each under what is left of `timeout`, stopping at
/// the first non-zero status. Returns (status, the phases' output joined, the phase walls).
/// The base re-run: the named suites through testenv, on the revision in
/// `SPIRA_GATE_BRANCH` (the pinned base), no deadline — the gate timeout bounds it. testenv's
/// 2 and 3 are its own faults, NO_VERDICT, as the gate string maps them. Names are
/// `red_suites` words; anything that is not a suite name (`is_suite_name`, the selector's
/// rule) is dropped, never quoted into a shell.
/// The base re-run's first words: a no-op that names it in a process listing and a trace.
pub const BASE_RERUN_MARK: &str = ": base-rerun; ";

pub fn base_rerun_cmd(suites: &[String]) -> String {
    let list: Vec<&str> = suites
        .iter()
        .map(String::as_str)
        .filter(|s| crate::compose::is_suite_name(s))
        .collect();
    // `${SPIRA_TESTENV_BIN:-testenv}` (sp-kqger fix): a tree that owns its own testenv
    // (`bin SPIRA_TESTENV_BIN testenv` in gate.steps, sp-isom7 — "the release's testenv
    // could not run such a branch's suites at all") needs THAT binary here too, never the
    // release's bare name on PATH, which may not even resolve. `with_bins` sets the
    // variable when the base's own definition declares one; unset, this falls back to
    // bare `testenv` exactly as it always did. Scar: before this, every targeted rerun
    // against such a tree exited 127 near-instantly, mapped to NO_VERDICT base-untestable
    // — invisible while this path was rare, then most of every red gate once sp-kqger
    // made it the primary one.
    //
    // `"$SPIRA_GATE_REPO"` (sp-e5v53-2 fix): the repository gate string always passes
    // testenv its repo as a second positional argument; this call never did, since sp-hh5h0.
    // Without it, `resolve_repo` falls back to `$SPIRA_REPO` (never set in the gate
    // command's `env -i` environment — DESIGN.md "The gate command's environment") or the
    // harness root, whose basename rarely matches a configured repo, so `landref` finds no
    // `base` column for it and the whole call faults `VERDICT FAULT rc=2 reason=base-ref`
    // before a single suite runs — mapped by the case clause below to NO_VERDICT, so
    // `base_out` never gains the suite's line at all: `BaseUntestable`, indistinguishable
    // from a rerun that genuinely could not judge. Scar: concierge/sp-g3uwp (red on
    // test-persona-model.sh) and sp-ooh1k (red on test-install-dolt-*), both after sp-e5v53
    // had already fixed the bare-`testenv`-name defect — a second, independent omission in
    // the same pre-existing call.
    format!("{BASE_RERUN_MARK}{}", testenv_suites_cmd(&list.join(",")))
}

fn testenv_suites_cmd(list: &str) -> String {
    testenv_cmd(Some(list), None, None)
}

/// The testenv call a gate phase makes: the named suites or the declaration's default
/// tiers, in a share (`(key, keep)`) that a later call continues or finishes.
fn testenv_cmd(suites: Option<&str>, share: Option<(&str, bool)>, deadline: Option<u64>) -> String {
    let deadline = deadline.map_or(String::new(), |d| format!("--deadline {d} "));
    let suites = suites.map_or(String::new(), |l| format!("--suites {l} "));
    let share = share.map_or(String::new(), |(k, keep)| format!("{} {k} ", if keep { "--share-keep" } else { "--share" }));
    testenv_call(&format!("{suites}{deadline}{share}"))
}

/// What a testenv-gated trial names itself in its key, messages and VERDICT line.
fn testenv_text(tiers: &[String], build_tier: bool) -> String {
    format!("testenv:{}{}", tiers.join(","), if build_tier { "+build" } else { "" })
}

/// The call that merges a kept share into the warm cache; it runs no tier and judges nothing.
fn testenv_publish_cmd(share_key: &str) -> String {
    testenv_call(&format!("--share-publish {share_key} "))
}

fn testenv_call(flags: &str) -> String {
    format!(
        "_b=0; \"${{SPIRA_TESTENV_BIN:-testenv}}\" {flags}\"$SPIRA_GATE_BRANCH\" \"$SPIRA_GATE_REPO\" || _b=$?; case \"$_b\" in 2|3|127) exit 75;; *) exit \"$_b\";; esac"
    )
}


fn short(rev: &str) -> &str {
    rev.get(..12).unwrap_or(rev)
}

/// The environment with each `bin` of a tree definition pointing at the binary built from
/// `tree` (sp-quu2w), replacing the installed one the context named.
/// Marks a trial that stopped because its tools could not be attributed to its tree.
pub const TOOLS_UNATTRIBUTED: &str = "gate: tools-unattributed";

/// A trial's tools: the active release's `bin` (`release`, nothing built), or the tree's own
/// built into a directory keyed by the tree id they were built from (sp-g9f3t; DESIGN.md "Tools
/// from the active release"), with the build to run first (None when that directory already
/// holds this tree's).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tools {
    pub build: Option<String>,
    pub tree: PathBuf,
    pub dir: PathBuf,
    pub id: String,
    pub pkgs: Vec<String>,
    pub release: bool,
}

/// The tools of the trial about to run in `tree`. With `release` (the active release's `bin`)
/// they are its binaries and nothing is built; Err names a tool it lacks, a harness fault. Else
/// they are the tree's, which must hold `want` (a git tree id). Ok(None) when the definition
/// builds nothing; Err naming the mismatch when the gate tree holds another tree, or its HEAD
/// cannot be read — the caller refuses, never guesses. Under a unit `comp` the build is the
/// build phase's first command with the tools in its selection ([`compose::unit_build_commands`]),
/// so cargo compiles each unit once for both phases.
#[allow(clippy::too_many_arguments)]
pub fn tools_for<W: World>(
    w: &W,
    tree: &Path,
    want: &str,
    d: Option<&def::Def>,
    comp: &Composition,
    jobs: u64,
    release: Option<&Path>,
) -> Result<Option<Tools>, String> {
    let Some(d) = d.filter(|d| !d.bins.is_empty()) else {
        return Ok(None);
    };
    let pkgs = d.packages();
    if let Some(bin) = release {
        if let Some(p) = pkgs.iter().find(|p| !w.exists(&bin.join(p))) {
            return Err(format!(
                "{TOOLS_UNATTRIBUTED}: harness fault — the active release's {} lacks {p}, which the gate steps name",
                bin.display()
            ));
        }
        return Ok(Some(Tools { build: None, tree: tree.to_path_buf(), dir: bin.to_path_buf(), id: want.to_string(), pkgs, release: true }));
    }
    let have = w.rev_parse(tree, "HEAD^{tree}").unwrap_or_default();
    if want.is_empty() || have != want {
        return Err(format!(
            "{TOOLS_UNATTRIBUTED}: {} holds tree {}, not {} — its tools would not be the tree's",
            tree.display(),
            if have.is_empty() { "<unreadable>" } else { &have },
            if want.is_empty() { "<unresolved>" } else { want }
        ));
    }
    let dir = def::Def::tools_dir(tree, want);
    let mut t = Tools { build: None, tree: tree.to_path_buf(), dir, id: want.to_string(), pkgs, release: false };
    if tools_proved(w, &t.dir, want, &t.pkgs).is_ok() {
        w.eprint(&format!("gate: tools for tree {want} reused from {} (built from this tree)", t.dir.display()));
        return Ok(Some(t));
    }
    t.build = match comp {
        Composition::Unit { crates, test_bins, .. } => compose::unit_build_commands(crates, test_bins, &t.pkgs, jobs)
            .into_iter()
            .next()
            .map(|bins| bins + &d.tool_proofs()),
        _ => d.tools_command(jobs),
    };
    Ok(Some(t))
}

/// `dir` is stamped with `id` and holds every package.
fn tools_proved<W: World>(w: &W, dir: &Path, id: &str, pkgs: &[String]) -> Result<(), String> {
    let stamp = w.read(&dir.join(def::TOOLS_STAMP)).unwrap_or_default();
    if stamp.trim() != id {
        return Err(format!(
            "{TOOLS_UNATTRIBUTED}: {} is stamped '{}', not tree {id}",
            dir.display(),
            stamp.trim()
        ));
    }
    match pkgs.iter().find(|p| !w.exists(&dir.join(p))) {
        Some(p) => Err(format!("{TOOLS_UNATTRIBUTED}: {} lacks {p}", dir.display())),
        None => Ok(()),
    }
}

/// The `--release-bins` command (sp-z61hj): the release profile of the whole workspace,
/// one-shot, locked; on failure `target/release` is emptied so nothing stale can be landed.
pub fn release_bins_command(jobs: u64) -> String {
    format!(
        "cargo build -j {jobs} --release --workspace --locked {} || {{ _r=$?; find target/release -mindepth 1 -delete 2>/dev/null; exit $_r; }}",
        spira_config::build::one_shot_words("release")
    )
}

/// The tier statuses testenv recorded since the last call, which empties the file so the
/// next run's record is its own.
fn take_tiers<W: World>(w: &W, file: Option<&Path>) -> Vec<Tier> {
    let Some((file, dir, name)) = file.and_then(|f| Some((f, f.parent()?, f.file_name()?.to_str()?))) else { return Vec::new() };
    let text = w.read(file).unwrap_or_default();
    if !text.is_empty() {
        w.write_atomic(dir, name, "");
        if w.read(file).is_some_and(|t| !t.is_empty()) {
            w.eprint("gate: the tier record could not be cleared; the next run's tiers may include this one's");
        }
    }
    tier::read(&text)
}

/// Adds the report cargo just left to `timing`, which holds this trial's earlier builds only
/// when `built`. The first report is the one kept.
fn add_timing<W: World>(w: &W, report: &Path, timing: &mut Option<(crate::buildtiming::Build, String)>, built: bool) {
    let this = w.read(report).and_then(|h| Some((crate::buildtiming::parse(&h)?, h))).filter(|(_, h)| !h.is_empty());
    *timing = match (timing.take().filter(|_| built), this) {
        (Some((a, h)), Some((b, _))) => Some((a.plus(b), h)),
        (a, b) => b.or(a),
    };
}

/// `run_gate`, run once more without the compiler cache when it lost its sccache server.
fn run_gate_uncached_once<W: World>(w: &W, tree: &Path, env: &[(String, String)], timeout: &str, cmd: &str) -> (i32, String) {
    let first = w.run_gate(tree, env, timeout, cmd);
    if cache_in_force(env) && first.0 != 0 && parse::cache_transport_failure(&first.1) {
        w.eprint("gate: the base trial's sccache server was lost mid-build — retrying it once without the compiler cache");
        let file = env.iter().find(|(k, _)| k == tier::EVENTS_ENV).map(|(_, v)| PathBuf::from(v));
        take_tiers(w, file.as_deref());
        return w.run_gate(tree, &without_cache(env.to_vec()), timeout, cmd);
    }
    first
}

/// Whether the trial's builds compile through sccache.
pub(crate) fn cache_in_force(env: &[(String, String)]) -> bool {
    env.iter().find(|(n, _)| n == "RUSTC_WRAPPER").is_some_and(|(_, w)| !w.is_empty())
}

/// The trial's environment with its compiler cache switched off.
pub(crate) fn without_cache(mut env: Vec<(String, String)>) -> Vec<(String, String)> {
    let mut set = |k: &str, v: &str| match env.iter_mut().find(|(n, _)| n == k) {
        Some(e) => e.1 = v.to_string(),
        None => env.push((k.to_string(), v.to_string())),
    };
    set("RUSTC_WRAPPER", "");
    set(spira_config::build::CACHE_ENV, "off");
    env
}

pub fn with_bins(
    mut env: Vec<(String, String)>,
    d: Option<&def::Def>,
    tools: Option<&Tools>,
) -> Vec<(String, String)> {
    let Some(t) = tools else { return env };
    for b in d.map(|d| d.bins.as_slice()).unwrap_or(&[]) {
        let p = t.dir.join(&b.package).to_string_lossy().into_owned();
        env.retain(|(k, _)| k != &b.var);
        env.push((b.var.clone(), p));
        // A tree-built testenv drives the tree's own harness (sp-isom7). It used to find it
        // by walking up from its own executable, which now resolves into the tmpfs build root
        // (sp-z61hj) — so the gate names it: the harness of the tree's testenv is the tree.
        if b.package == "testenv" {
            env.retain(|(k, _)| k != "SPIRA_TESTENV_HARNESS");
            env.push(("SPIRA_TESTENV_HARNESS".into(), t.tree.to_string_lossy().into_owned()));
        }
    }
    env
}

/// Where the unit trial's build and test phases began (clock secs, cgroup reading) and where the test phase ended.
#[derive(Default)]
struct OpMarks {
    build: Option<(u64, Option<spira_otel::cgroup::Mark>)>,
    test: Option<(u64, Option<spira_otel::cgroup::Mark>)>,
    end: Option<spira_otel::cgroup::Mark>,
}

impl OpMarks {
    fn phase_started<W: World>(&mut self, w: &W, name: &str) {
        let slot = match name {
            "build" => &mut self.build,
            "test" => &mut self.test,
            _ => return,
        };
        if slot.is_none() {
            *slot = Some((w.now(), w.cgroup_mark()));
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn run_composed<W: World>(
    w: &W,
    tree: &Path,
    comp: &Composition,
    env: &[(String, String)],
    timeout: &str,
    limits: &Limits,
    test_secs: &mut u64,
    cmd: &str,
    tools: Option<&Tools>,
    jobs: u64,
    reentry: &[String],
    prefix: &str,
    fences: Option<&crate::fencecache::Key>,
    mark: &mut dyn FnMut(GateState, &str),
    timing: &mut Option<(crate::buildtiming::Build, String)>,
    unit: &mut Option<spira_config::unit_tier::UnitTimings>,
    unreported: &mut bool,
    vanished: &mut Vec<String>,
    build_phase: Option<bool>,
    tested: &mut dyn FnMut(&str),
) -> (i32, String, Vec<(String, u64)>) {
    vanished.clear();
    let first_state = if comp.suites_off() { GateState::Fences } else { GateState::Trial };
    let budget = key::digits(timeout);
    let start = w.now();
    let left = |name: &str, spent: u64| {
        let outer = budget.map(|b| b.saturating_sub(w.now().saturating_sub(start)).max(1));
        let test = (charged(name) && !reports_its_own_time(name)).then(|| limits.deadline.saturating_sub(spent).max(1));
        [outer, test, phase_cap(name, limits.budget)]
            .into_iter()
            .flatten()
            .min()
            .map_or(timeout.to_string(), |r| r.to_string())
    };
    let go = |name: &str, env: &[(String, String)], cmd: &str, spent: &mut u64| {
        let t = w.now();
        let to = left(name, *spent);
        let (rc, out) = if charged(name) && !reports_its_own_time(name) {
            w.run_gate(tree, env, &to, cmd)
        } else {
            w.run_build(tree, env, &to, limits.stall, cmd)
        };
        let wall = w.now().saturating_sub(t);
        if reports_its_own_time(name) {
            *spent += parse::testenv_suites_secs(&out).unwrap_or(wall);
        } else if charged(name) {
            *spent += wall;
        }
        (rc, out, wall)
    };
    let mut phases = Vec::new();
    let report = tree.join(crate::buildtiming::REPORT);
    // Whether `timing` and `built_secs` already hold a build of this trial.
    let mut built = false;
    let mut built_secs = 0;
    // THE TOOLS PHASE (sp-quu2w): the binaries the steps call, built from the tree under
    // test, before any step runs. A tree whose tools do not build is judged like any red.
    // Built into the shared target/, then installed into the directory keyed by the tree id
    // (sp-g9f3t), and — built or reused — proved before any step reads it.
    if let Some(tl) = tools.filter(|t| !t.release) {
        mark(first_state, "tools");
        if let Some(t) = &tl.build {
            // A unit trial's tools build is its bins build: the compile is timed here.
            let timed = prefix.is_empty() && matches!(comp, Composition::Unit { .. });
            if timed {
                w.remove(&report);
            }
            let (rc, out, wall) = go("tools", env, t, test_secs);
            phases.push((format!("{prefix}tools"), wall));
            if timed {
                add_timing(w, &report, timing, built);
                built = true;
                built_secs = wall;
            }
            if rc != 0 || w.signalled() {
                return (rc, format!("{out}\ngate: phase 'tools' failed (exit {rc}): {t}"), phases);
            }
            if let Err(e) = w.install_tools(&tl.tree, &tl.pkgs, &tl.dir, &tl.id) {
                return (NOVERDICT, format!("{out}\n{TOOLS_UNATTRIBUTED}: {e}"), phases);
            }
        }
        if let Err(e) = tools_proved(w, &tl.dir, &tl.id, &tl.pkgs) {
            return (NOVERDICT, e, phases);
        }
    }
    let deny_env;
    let env = {
        let file = tree.join(compose::DENY_LIST);
        if let (Some(dir), Some(name)) = (file.parent(), file.file_name().and_then(|n| n.to_str())) {
            w.mkdir_p(dir);
            w.write_atomic(dir, name, &limits.deny_text);
        }
        let mut e = env.to_vec();
        e.retain(|(k, _)| k != spira_config::unit_tier::DENY_LIST_ENV);
        e.push((spira_config::unit_tier::DENY_LIST_ENV.to_string(), file.to_string_lossy().into_owned()));
        deny_env = e;
        &deny_env[..]
    };
    let first = if comp.suites_off() { "fences" } else { "gate" };
    mark(first_state, if comp.suites_off() { "fences" } else { "the gate command: fences and suites" });
    // A unit composition builds once (sp-aprxm): its build phase, not the build fence.
    let (cmd, _) = compose::gate_string(comp, cmd);
    let mut fences_rc = 0;
    let proved = fences
        .filter(|_| comp.suites_off())
        .and_then(|k| w.read(&k.path).and_then(|e| crate::fencecache::fresh(&e, &k.harness, &cmd, &k.deny)));
    let declared = build_phase.is_some();
    let share_key: String = tree
        .file_name()
        .map_or("gate".into(), |n| n.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '_' }).collect());
    let cmd = if declared {
        let repo = env.iter().find(|(k, _)| k == "SPIRA_GATE_REPO_NAME").map_or("the repository", |(_, v)| v.as_str());
        w.eprint(&format!("gate: {repo} declares its tiers in {}: the gate phase runs testenv's default tiers, not the repo-map gate column", own::DECL));
        testenv_cmd(None, prefix.is_empty().then_some((share_key.as_str(), true)), Some(limits.budget))
    } else {
        cmd
    };
    let cmd = cmd.as_str();
    if prefix.is_empty() && build_phase == Some(true) {
        let build_cmd = testenv_cmd(Some("build"), Some((&share_key, true)), None);
        let (rc, out, wall) = go("build", env, &build_cmd, test_secs);
        phases.push(("build".to_string(), wall));
        if rc != 0 || w.signalled() {
            return (rc, format!("{out}\ngate: phase 'build' failed (exit {rc}): {build_cmd}"), phases);
        }
    }
    let mut out = match proved {
        Some(o) => {
            w.eprint(&format!("gate: fences reused from a proved run of this tree ({})", fences.map_or(String::new(), |k| k.path.display().to_string())));
            o
        }
        None => {
            let (rc, out, wall) = go(first, env, cmd, test_secs);
            phases.push((format!("{prefix}{first}"), wall));
            if w.signalled() || rc == 124 || rc == NOVERDICT || stall::is_stall(rc, &out) || (rc != 0 && !matches!(comp, Composition::Unit { .. })) {
                return (rc, out, phases);
            }
            if declared && prefix.is_empty() && rc == 0 {
                let (_, publish_out, wall) = go("publish", env, &testenv_publish_cmd(&share_key), test_secs);
                phases.push(("publish".to_string(), wall));
                w.eprint(&format!("gate: warm cache publish (not a verdict) took {wall}s\n{}", parse::tail_bytes(&publish_out, 2000)));
                if w.signalled() {
                    return (NOVERDICT, out, phases);
                }
            }
            fences_rc = rc;
            if let Some(k) = fences.filter(|k| fences_rc == 0 && comp.suites_off() && !k.harness.is_empty()) {
                if fence::silent(&fence::expected(cmd), &out).is_empty() {
                    if let (Some(dir), Some(name)) = (k.path.parent(), k.path.file_name().and_then(|n| n.to_str())) {
                        w.mkdir_p(dir);
                        w.write_atomic(dir, name, &crate::fencecache::render(&k.harness, cmd, &k.deny, &out));
                    }
                }
            }
            out
        }
    };
    let mut steps: Vec<(&str, String)> = match comp {
        Composition::Unit { crates, targets, test_bins, .. } => {
            let [_, test] = compose::unit_commands_with(crates, test_bins, *targets, jobs, &limits.deny);
            let tree_tools = tools.filter(|t| !t.release).map_or(&[][..], |t| &t.pkgs);
            compose::unit_build_commands(crates, test_bins, tree_tools, jobs).into_iter().map(|c| ("build", c)).chain([test]).collect()
        }
        _ => Vec::new(),
    };
    // THE RE-ENTRY PHASE, last: whatever of the named suites the phases before did not show
    // passing (all of them after a unit or fences gate or suites-off; only those the gate
    // string's budget deferred or skipped after a suites gate).
    let mut reentry_done = false;
    loop {
        let (name, c) = if !steps.is_empty() {
            steps.remove(0)
        } else if !reentry_done {
            reentry_done = true;
            let still = compose::unproven(&out, reentry);
            if still.is_empty() {
                break;
            }
            ("reentry", compose::reentry_command(&still))
        } else {
            break;
        };
        let out_of_time = budget.is_some_and(|b| w.now().saturating_sub(start) >= b);
        if out_of_time || (charged(name) && *test_secs >= limits.deadline) {
            out.push_str(&format!(
                "\ngate: {} spent before the {name} phase",
                if out_of_time { format!("SPIRA_GATE_TIMEOUT ({timeout}s)") } else { format!("SPIRA_GATE_DEADLINE ({}s)", limits.deadline) }
            ));
            phases.push((format!("{prefix}{name}"), 0));
            return (124, out, phases);
        }
        let unit_test = name == "test" && prefix.is_empty() && matches!(comp, Composition::Unit { .. });
        if unit_test {
            *vanished = w.absent_bins(tree, &limits.test_bin_files);
            if !vanished.is_empty() {
                return (NOVERDICT, out, phases);
            }
        }
        mark(GateState::Trial, name);
        if name == "test" {
            let file = tree.join(compose::NEXTEST_CONFIG);
            if let (Some(dir), Some(name)) = (file.parent(), file.file_name().and_then(|n| n.to_str())) {
                w.mkdir_p(dir);
                w.write_atomic(dir, name, &spira_config::unit_tier::nextest_config(limits.unit_deadline, limits.integration_deadline, &limits.deny));
            }
        }
        let hermetic;
        let step_env = if name == "test" {
            hermetic = compose::test_phase_env(env, jobs);
            &hermetic[..]
        } else {
            env
        };
        let timed = name == "build" && prefix.is_empty();
        if timed {
            w.remove(&report);
        }
        let (r, o, wall) = go(name, step_env, &c, test_secs);
        let split = if name == "test" && prefix.is_empty() && matches!(comp, Composition::Unit { .. }) { parse::test_split(&o, wall) } else { None };
        match (split, parse::testenv_suites_secs(&o).filter(|_| reports_its_own_time(name))) {
            (Some(parts), _) => phases.extend(parts),
            (None, Some(suites)) => {
                phases.push((format!("{prefix}{name}-build"), wall.saturating_sub(suites)));
                phases.push((format!("{prefix}{name}"), suites));
            }
            (None, None) => phases.push((format!("{prefix}{name}"), wall)),
        }
        if name == "test" && prefix.is_empty() && matches!(comp, Composition::Unit { .. }) {
            let t = spira_config::unit_tier::timings(&o);
            let ran_nextest = matches!(comp, Composition::Unit { targets, .. } if targets.lib || targets.bin);
            *unreported = ran_nextest
                && r != 0
                && r != 124
                && r != NOVERDICT
                && !t.summarized;
            *unit = Some(t);
            tested(&o);
        }
        if timed {
            add_timing(w, &report, timing, built);
            built = true;
        }
        if !o.is_empty() {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&o);
        }
        if r != 0 {
            if unit_test {
                *vanished = w.absent_bins(tree, &limits.test_bin_files);
                if !vanished.is_empty() {
                    return (NOVERDICT, out, phases);
                }
            }
            out.push_str(&format!("\ngate: phase '{name}' failed (exit {r}): {c}"));
            if let (Composition::Unit { crates, .. }, "test") = (comp, name) {
                let mut reruns = parse::cargo_reruns(&o);
                if reruns.is_empty() {
                    let failed = parse::failed_tests(&o);
                    let packages = compose::unit_packages(crates);
                    reruns.push(if failed.is_empty() { packages } else { format!("{packages} -- {}", failed.join(" ")) });
                }
                for rerun in reruns {
                    out.push_str(&format!(
                        "\ngate: reproduce (from the workspace root): {}",
                        compose::reproduce_line(step_env, &rerun)
                    ));
                }
            }
            // A gate string that is not an `&&` chain prints no `gate-step` line, and this
            // return drops `fences_rc`.
            if fences_rc != 0 {
                out.push_str(&format!("\n{} {fences_rc}", parse::FENCES_EXITED));
            }
            return (r, out, phases);
        }
        if timed {
            built_secs += wall;
            if steps.first().is_none_or(|(next, _)| *next != "build") {
                w.note_first_build(&tree.join("target").join("debug"), built_secs);
            }
        }
        if w.signalled() {
            return (r, out, phases);
        }
        if reports_its_own_time(name) && *test_secs >= limits.deadline {
            return (124, out, phases);
        }
    }
    (fences_rc, out, phases)
}

/// The two variables every fence reads: the commit it judges and the ref it is judged against.
pub fn fence_env<'a>(branch: &'a str, base: &'a str) -> [(&'static str, &'a str); 2] {
    [("SPIRA_GATE_BRANCH", branch), ("SPIRA_GATE_BASE", base)]
}

/// `gate --definition [repo-name]` (sp-quu2w): the gate command the landing ref's tree
/// defines for the repository — its `gate.steps`, composed; or its repo-map column when the
/// landing ref never carried one. The one reader of a repository's gate outside a trial
/// (doctor.sh's compile-check check), so the resolution lives here and nowhere else.
pub fn definition<W: World>(w: &W, repo: Option<&str>) -> Result<String, String> {
    let ctx = w.context(repo)?;
    let name = ctx.repo_name.clone();
    let root = ctx
        .repo_root
        .clone()
        .ok_or_else(|| format!("repo-map has no entry for '{name}'"))?;
    let base = ctx
        .landref
        .clone()
        .ok_or_else(|| format!("cannot resolve the ref '{name}' lands on"))?;
    let root = PathBuf::from(root);
    let blob = w.show_blob(&root, &base, def::PATH);
    let local = ctx.land == spira_config::gate_source::QUEUE_LOCAL;
    let decl = local.then(|| w.show_blob(&root, &base, own::DECL).map(|b| String::from_utf8_lossy(&b).into_owned())).flatten();
    let side = def::Side { steps: blob.as_deref(), declaration: decl.as_deref(), containerfile: local && w.ls_tree_has(&root, &base, own::HARNESS_IMAGE) };
    match def::resolve_base(side, &ctx.land, &ctx.gate_cmd)? {
        Resolved::Tree(d) => Ok(d.command()),
        Resolved::Column(c) => Ok(c),
        Resolved::Testenv { .. } => Ok(testenv_cmd(None, None, None)),
        Resolved::Refused { why, .. } => Err(why),
    }
}

fn replay_exits(bead: &str, base: &str, tip: &str) -> String {
    let bead = if bead.is_empty() { "<bead>" } else { bead };
    format!("gate: judged again when {base} moves (the key carries the merged tree), or once the red is absolved: queue absolve {bead} --by concierge --reason … --evidence … --evidence-tip {tip}\n")
}
