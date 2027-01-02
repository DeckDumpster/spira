//! The trial, in the order DESIGN.md "Order of the trial" gives. One way out: [`Trial::finish`].

use crate::cert;
use crate::compose::{self, Composition, Forces};
use crate::def::{self, Resolved};
use crate::fence;
use crate::key::{self, KeyInputs};
use crate::machine::{self, GateState, Run};
use crate::own;
use crate::parse::{self, Attribution};
use crate::ports::{
    Call, Ctx, FlipAsk, FlipCall, FlipJudged, JudgeAsk, Judged, Merge, OtherRed, RoundBuild, Side,
    World,
};
use crate::recording::{Offer, Recording};
use crate::stall;
use crate::stopped::Stopped;
use crate::tier::{self, Tier};
use crate::toolkey;
use batcher::unitattr::{PackageGraph, Reach};
use lifecycle::certify_answer::CertifyCause;
use rebase_stale::merge_into;
use spira_config::ejection;
use spira_config::gate_input::{self, Input};
use spira_config::gate_source::{DefinitionAnswer, DefinitionSource};
use spira_config::GateMode;
use std::path::{Path, PathBuf};

pub const PASS: i32 = 0;
pub const FAIL: i32 = 1;
pub const NOVERDICT: i32 = 75;
pub const BASEFAIL: i32 = 76;

/// The NO_VERDICT reason of a red the gate judge laid on the host; the pass reads it.
pub const HOST: &str = "host";
/// How the sentence that says so begins; the pass puts that line on the item.
pub const HOST_LINE: &str = "gate: host outcome: ";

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
    /// The red units the base is red on too: judged, but not charged to the branch.
    pub inherited: Vec<String>,
}

/// A build directory is sound to reuse when the gate judged the tree, was cut at a cap, or built
/// and ran the branch before the base's fences failed; a refusal means the target itself is suspect.
pub(crate) fn hands_on_build(vd: &Verdict) -> bool {
    vd.status != NOVERDICT
        || vd.reason == HOST
        || crate::publish::is_cap_reason(&vd.reason)
        || vd.reason == "base-untestable"
}

fn v(status: i32, reason: &str, msg: impl Into<String>) -> Verdict {
    Verdict {
        status,
        reason: reason.into(),
        msg: msg.into(),
        inherited: Vec::new(),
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
    /// What the lifecycle came to hold of this run's verdict; set once the certify answer is in.
    recording: Option<Recording>,
    gate_log: PathBuf,
    start: u64,
    /// When the run that judged a replayed red started.
    replayed_start: Option<u64>,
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
    /// What outside the tree the trials read, as a kept verdict records it.
    inputs: Vec<String>,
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
    /// What the unit trial's compile phases wrote.
    compile: crate::compile_meter::Compile,
    /// The test phase's nextest timings, once a unit test phase ran.
    unit_timings: Option<spira_config::unit_tier::UnitTimings>,
    /// The workspace members composition parsed from the merged tree; empty when it parsed none.
    members: Vec<compose::Member>,
    /// The test phase's `test.result` records, sent once the verdict is known.
    test_events: Vec<crate::testevents::Held>,
    op_marks: OpMarks,
    /// The unit test phase failed and its nextest run named no test and printed no summary.
    nextest_unreported: bool,
    /// Crates a deadline-cut unit test phase finished no test of, with the seconds of their tests that did finish.
    left_to_round: Vec<(String, f64)>,
    /// Declared test binaries the trial found absent from its target directory.
    target_vanished: Vec<String>,
    /// The `bin` target names of the crates the composition's `test_bins` name.
    test_bin_files: Vec<String>,
    /// `<at>/<digest>` of the deny list the trial ran with; empty before one was resolved.
    deny_label: String,
    /// [`DenyList::judged_id`] of that list for the gated bead; empty before one was resolved.
    deny_judged: String,
    /// Seconds the trial spent waiting for a slot (testenv's `queue-wait=` lines), inside
    /// the `gate` phase's wall.
    queue_secs: u64,
    /// Seconds of `ran=` before the first phase, which no phase counts.
    setup_secs: u64,
    /// The measured spans of the build directory's take-on and hand-on, once each has run.
    take_on_secs: std::cell::Cell<Option<u64>>,
    hand_on_secs: Option<u64>,
    /// Seconds of the take-on spent waiting for a running prebuild, which `take_on` leaves out.
    prebuild_wait_secs: std::cell::Cell<Option<u64>>,
    /// `release` or `tree`: where the branch trial's tools came from; empty when it needs none.
    tools_from: String,
    build_dir: String,
    cold_reason: String,
    /// Why a gate that prepared a build directory did not build in its builder's.
    builder_unused: std::cell::RefCell<String>,
    /// What a unit gate's kept build directory compiled anyway, and cargo's reasons.
    rebuilt: crate::rebuilt::Rebuilt,
    /// The tree certificate (cert.rs) a PASS writes: the merged tree judged, the revision
    /// that carries it, where verdicts live, the harness hash and the suites covered.
    merged_tree: String,
    rev: String,
    verdict_dir: PathBuf,
    harness_h: String,
    pass_suites: String,
    /// The identity of the operator's check policy the trial runs under, and the digest each
    /// fixture it reads matched; empty when the tree owns its gate.
    policy: String,
    policy_fixtures: Vec<(String, String)>,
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
pub const MAX_GATE_FLIPS: usize = 3;

/// A deadline kill whose rerun passes in under this fraction of the deadline is the host's load:
/// a test that slow on its own would not clear in a sliver of the time it was given.
const LOAD_KILL_RERUN_DIVISOR: f64 = 10.0;

/// The deadline `test` was killed at in `first` and the seconds its green rerun took in `again`,
/// when the rerun took under [`LOAD_KILL_RERUN_DIVISOR`] of the deadline.
fn load_kill(first: &str, again: &str, test: &str) -> Option<(f64, f64)> {
    let killed_at = parse::nextest_secs(first, "TIMEOUT", test)?;
    let rerun = parse::nextest_secs(again, "PASS", test)?;
    (rerun * LOAD_KILL_RERUN_DIVISOR < killed_at).then_some((killed_at, rerun))
}

/// Whether something other than the test phase is red in `out`.
fn red_beside_tests(out: &str, tiers: &[Tier]) -> bool {
    parse::red_units(out, tiers) != ["phase:test"] || parse::red_fence(out)
}

/// `out` as the red of everything but the test phase, once its tests are settled.
fn without_test_phase(out: &str) -> String {
    out.lines()
        .filter(|l| !l.starts_with("gate: phase 'test' failed"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// `out` past its last `gate-step` line: the build and test phases' own output.
fn after_gate_steps(out: &str) -> String {
    let lines: Vec<&str> = out.lines().collect();
    let from = lines
        .iter()
        .rposition(|l| l.trim().starts_with("gate-step "))
        .map_or(0, |i| i + 1);
    lines[from..].join("\n")
}

/// The command that runs the failing tests of a red unit test phase once more; empty for any other red.
fn red_rerun_command(comp: &Composition, out: &str) -> String {
    let Composition::Unit {
        crates, read_check, ..
    } = comp
    else {
        return String::new();
    };
    let crates = &compose::built_crates(crates, *read_check);
    let failed = parse::failed_tests(out);
    let nextest: Vec<String> = parse::failed_nextest(out)
        .into_iter()
        .filter(|t| rerunnable(t))
        .collect();
    let libtest: Vec<String> = failed
        .iter()
        .filter(|t| !parse::failed_nextest(out).contains(t))
        .filter(|t| rerunnable(t))
        .cloned()
        .collect();
    compose::unit_rerun_command(crates, &nextest, &parse::cargo_reruns(out), &libtest)
}

/// A test name that can be quoted into a rerun's filter.
fn rerunnable(test: &str) -> bool {
    test.chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == ':')
}

/// What a judge's rerun of `tests` runs: only the binaries `out` shows them red in; `whole`, the
/// gate's own rerun, when nextest named none for one of them (a libtest red) or there is no rerun
/// to narrow.
fn narrowed_rerun(out: &str, tests: &[String], whole: &str, comp: &Composition) -> String {
    let reds: Vec<(&str, &str)> = out
        .lines()
        .filter_map(spira_config::unit_tier::nextest_red_in)
        .collect();
    let mut binaries: Vec<(&str, Vec<&str>)> = Vec::new();
    for test in tests {
        let mut named = reds.iter().filter(|(_, n)| n == test).peekable();
        if whole.is_empty() || !rerunnable(test) || named.peek().is_none() {
            return whole.to_string();
        }
        for (binary, name) in named {
            match binaries.iter_mut().find(|(b, _)| b == binary) {
                Some((_, names)) if names.contains(name) => {}
                Some((_, names)) => names.push(name),
                None => binaries.push((binary, vec![name])),
            }
        }
    }
    if binaries.is_empty() {
        return whole.to_string();
    }
    let crates = match comp {
        Composition::Unit {
            crates, read_check, ..
        } => &compose::built_crates(crates, *read_check)[..],
        _ => &[],
    };
    compose::judge_rerun_command(&binaries, crates)
}

/// The one discriminating rerun of a red unit test phase (DESIGN.md "The rerun of a red test"):
/// the failing tests run once more on the same tree under the same nextest config. A test
/// green on the rerun is handed to the gate judge: only its `test` ruling files the fix bead and
/// writes the registry row, `host` lets the verdict stand with its evidence, and `branch` or no
/// ruling is the branch's red. `Err` is a verdict that ends the trial.
fn rerun_red_tests<W: World>(
    w: &W,
    mut at: RerunScope,
    name: &str,
    cmd: &str,
) -> Result<RerunNote, Verdict> {
    if !matches!(at.comp, Composition::Unit { .. }) {
        return Ok(RerunNote::default());
    }
    let failed = parse::failed_tests(at.out);
    if !parse::red_units(at.out, at.tiers)
        .iter()
        .any(|u| u == "phase:test")
        || failed.is_empty()
    {
        return Ok(RerunNote::default());
    }
    let rerun_cmd = red_rerun_command(at.comp, at.out);
    let mut again = String::new();
    if !rerun_cmd.is_empty() {
        if *at.test_secs >= at.deadline {
            return Err(deadline_verdict(
                at.deadline,
                "test-rerun",
                *at.test_secs,
                &rerun_cmd,
                "",
            ));
        }
        let t = w.now();
        let (rc, o) = w.run_gate(at.tree, &at.env, at.timeout, &rerun_cmd);
        let wall = w.now().saturating_sub(t);
        *at.test_secs += wall;
        at.phases.push(("test-rerun".into(), wall));
        if rc == 124 && at.by_deadline {
            return Err(deadline_verdict(
                at.deadline,
                "test-rerun",
                *at.test_secs,
                &rerun_cmd,
                &o,
            ));
        }
        if rc == 124 {
            return Err(v(NOVERDICT, "timeout", format!(
                "gate: {name}'s rerun of its red tests was killed at {}s — it judged nothing.\ngate: command: {rerun_cmd}\ngate: this is the harness's budget, not a fault in the branch; raise SPIRA_GATE_TIMEOUT.\n{o}", at.timeout)));
        }
        if w.signalled() {
            return Err(v(
                NOVERDICT,
                "died",
                format!("gate: signalled during the rerun of the red tests of {name}"),
            ));
        }
        again = o;
    }
    let (mut cleared, mut twice, mut unproven, mut unrecorded) = (vec![], vec![], vec![], vec![]);
    for t in &failed {
        let first = parse::red_kind(at.out, t);
        let (second, bucket) = if parse::failed_tests(&again).contains(t) {
            (parse::red_kind(&again, t), &mut twice)
        } else if parse::passed_test(&again, t) {
            ("green", &mut cleared)
        } else {
            ("unrun", &mut unproven)
        };
        at.reruns.push(format!("{t}:{first}/{second}"));
        bucket.push(t.clone());
    }
    let bead = if at.bead.is_empty() {
        "an unnamed branch".to_string()
    } else {
        at.bead.to_string()
    };
    let (mut notes, mut judged, mut held, mut charged) = (String::new(), 0, Vec::new(), Vec::new());
    let mut ruled_ours: Vec<String> = Vec::new();
    let (mut asked, mut host) = (0, Vec::new());
    let mut reading = ReachReading::default();
    for t in cleared {
        let first = parse::red_kind(at.out, &t);
        if let Some((killed_at, rerun)) = load_kill(at.out, &again, &t) {
            let green = format!("{t}:{first}/green");
            for e in at.reruns.iter_mut().filter(|e| **e == green) {
                *e = format!("{t}:{first}/load");
            }
            let line = format!("gate: load — {t} was killed at the {killed_at}s deadline and its rerun of the same tree passed in {rerun}s; the gate host's load, not the test's nondeterminism: no row, no bead");
            w.eprint(&line);
            notes.push_str(&line);
            notes.push('\n');
            continue;
        }
        if judged == MAX_GATE_FLIPS {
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
        judged += 1;
        let how = if first == "timeout" {
            "killed at the slow timeout, then green"
        } else {
            "red, then green"
        };
        if let (Reach::NotReach, package) = reading.of(w, &at, &t) {
            let seen = format!("{how} on a rerun of the same tree {}", at.tree_id);
            let line = settle_unreached(
                w,
                &at,
                &DisableScope {
                    repo: at.repo,
                    name,
                    bead: &bead,
                    seen: &seen,
                },
                &t,
                &package,
                &again,
            )?;
            let green = format!("{t}:{first}/green");
            for e in at.reruns.iter_mut().filter(|e| **e == green) {
                *e = format!("{t}:{first}/unreached");
            }
            notes.push_str(&line);
            notes.push('\n');
            continue;
        }
        let judge_cmd = narrowed_rerun(at.out, std::slice::from_ref(&t), &rerun_cmd, at.comp);
        let ruled = judge_cleared(w, &mut at, &t, &again, &judge_cmd);
        asked += 1;
        let relabel = |reruns: &mut Vec<String>, to: &str| {
            let green = format!("{t}:{first}/green");
            for e in reruns.iter_mut().filter(|e| **e == green) {
                *e = format!("{t}:{first}/{to}");
            }
        };
        let (call, evidence) = match ruled {
            Ok(j) => (j.call, j.evidence),
            Err(why) => {
                relabel(at.reruns, "branch");
                ruled_ours.push(t.clone());
                charged.push(format!("gate: the gate judge gave no verdict on {t} ({why}); a test {how} on a rerun is the branch's red without one"));
                continue;
            }
        };
        match call {
            FlipCall::Branch => {
                ruled_ours.push(t.clone());
                relabel(at.reruns, "branch");
            }
            FlipCall::Host => relabel(at.reruns, "host"),
            FlipCall::Test => {}
        }
        match call {
            FlipCall::Branch => charged.push(format!("gate: the gate judge ruled {t}, {how} on a rerun of the same tree, the branch's: {evidence}")),
            FlipCall::Host => {
                host.push(t.clone());
                let line = format!("gate: host — the gate judge ruled the host caused {t}, {how} on a rerun of the same tree; no row, no bead: {evidence}");
                w.eprint(&line);
                notes.push_str(&line);
                notes.push('\n');
            }
            FlipCall::Test => {
                let line = |o: &str| status_line(o, &t);
                let title = format!("{}: {t} flipped in the gate of {bead} and was disabled — fix it or replace it with a deterministic test", at.repo);
                let body = format!(
                    "{t} was red in the gate of {bead} and green on a rerun of the same tree {tree}; the gate judge ruled the nondeterminism the test's own, so the gate disabled it in the test registry for the registry's hold and let the item's verdict stand without it (law-a-flipping-test-is-disabled-by-a-registry-row).\n\nFirst run: {}\n{}Rerun:     {}\n\nThe judge's evidence:\n{evidence}\n\n## Build\n\nFind the nondeterminism in {t}, then fix the test or replace it with a deterministic one; it runs again when the row expires.\n",
                    line(at.out), capture_lines(at.out, &t), line(&again), tree = at.tree_id);
                let seen = format!("{how} on a rerun of the same tree {}", at.tree_id);
                let reason = format!("{id} flipped in the gate of {bead} ({seen}) and was ruled the test's own by the gate judge");
                let line = disable_test(w, &DisableScope { repo: at.repo, name, bead: &bead, seen: &seen }, &t, &id, &title, &body, &reason)?;
                notes.push_str(&line);
                notes.push('\n');
            }
        }
    }
    if twice.is_empty()
        && unproven.is_empty()
        && unrecorded.is_empty()
        && held.is_empty()
        && charged.is_empty()
    {
        if red_beside_tests(at.out, at.tiers) {
            return Ok(RerunNote {
                text: format!("\n{}", notes.trim_end()),
                charged: Vec::new(),
                settled: true,
            });
        }
        return Err(v(
            PASS,
            "pass",
            format!("gate: {name}'s own gate failed: {cmd}\n{}\n{notes}", at.out),
        ));
    }
    let spaced = |l: &[String]| l.join(" ");
    // The judge ruled the host every time it was asked, so what the cap kept from it goes too.
    if !held.is_empty()
        && asked > 0
        && host.len() == asked
        && twice.is_empty()
        && unproven.is_empty()
        && unrecorded.is_empty()
        && charged.is_empty()
    {
        return Err(v(NOVERDICT, HOST, format!(
            "{HOST_LINE}the gate judge ruled the host caused every red test it was asked about ({}) and the flip cap ({MAX_GATE_FLIPS}) kept {} from it, so nothing is charged and the gate runs again at this tip.\n{notes}--- first run ---\n{}\n--- rerun ---\n{}",
            spaced(&host), spaced(&held), parse::tail_bytes(at.out, 4000), parse::tail_bytes(&again, 4000))));
    }
    let mut tail = String::new();
    tail.push_str(&notes);
    for line in &charged {
        tail.push_str(line);
        tail.push('\n');
    }
    if !twice.is_empty() {
        let named: Vec<String> = twice
            .iter()
            .map(|t| match parse::red_kind(&again, t) {
                "timeout" => format!("{t} (timed out)"),
                _ => t.clone(),
            })
            .collect();
        tail.push_str(&format!(
            "gate: red twice on the same tree {}: {}\n",
            at.tree_id,
            spaced(&named)
        ));
    }
    if !unproven.is_empty() {
        tail.push_str(&format!("gate: not rerun: {}\n", spaced(&unproven)));
    }
    if !unrecorded.is_empty() {
        tail.push_str(&format!(
            "gate: flipped but carries no test id, so no registry row can hold it: {}\n",
            spaced(&unrecorded)
        ));
    }
    if !held.is_empty() {
        let line = format!("gate: held back by the flip cap ({MAX_GATE_FLIPS}): {} — more flips than the cap in one gate is the box, not the tests; no row, no bead", spaced(&held));
        w.eprint(&line);
        tail.push_str(&line);
        tail.push('\n');
    }
    Ok(RerunNote {
        text: format!("\n{}", tail.trim_end()),
        charged: [ruled_ours, held].concat(),
        settled: false,
    })
}

/// The line of `out` that reports `test`'s run.
fn status_line(out: &str, test: &str) -> String {
    out.lines()
        .find(|l| {
            l.contains(test)
                && !l.trim_start().starts_with("SLOW ")
                && (spira_config::unit_tier::nextest_status(l)
                    || l.trim_start().starts_with("test "))
        })
        .map_or("(no status line)", str::trim)
        .to_string()
}

/// What the killed `test` was blocked on, one line each, ahead of whatever tail of `out` a reader
/// is handed; empty when its `TIMEOUT` carries no capture.
fn capture_lines(out: &str, test: &str) -> String {
    spira_config::unit_tier::stall_capture(out, test)
        .map(|c| format!("{c}\n"))
        .unwrap_or_default()
}

/// The phases a judge session leaves in `gate.log`: its wall, and its reruns' wall within it.
fn judge_phases(session: u64, reruns: u64) -> [(String, u64); 2] {
    [("judge".into(), session), ("judge-rerun".into(), reruns)]
}

/// The gate judge's ruling on one test the rerun cleared. Its reruns run `rerun_cmd` on the
/// branch tree or the base tree, and the tree is put back at the branch's after. Err is no
/// verdict, including a diff or history the judge could not be handed.
fn judge_cleared<W: World>(
    w: &W,
    at: &mut RerunScope,
    test: &str,
    again: &str,
    rerun_cmd: &str,
) -> Result<FlipJudged, String> {
    let deadline_secs = at.judge_deadline.clone()?;
    let diff = w
        .diff_text(at.repo_path, at.base_rev, at.rev)
        .map_err(|e| format!("the diff could not be read: {e}"))?;
    let history = match crate::ports::flip_test_id(test) {
        Some(id) => w
            .registry_history(&id)
            .map_err(|e| format!("the registry history could not be read: {e}"))?,
        None => String::new(),
    };
    let reruns = JudgeReruns {
        repo: at.repo_path,
        tree: at.tree,
        rev: at.rev,
        want: at.want,
        base_rev: at.base_rev,
        env: &at.env,
        timeout: at.timeout,
        path: at.path,
        home: at.home,
        secs: Default::default(),
        moved: Default::default(),
    };
    let rerun_on = |side: Side| reruns.run(w, side, rerun_cmd);
    let first_output = format!(
        "{}{}",
        capture_lines(at.out, test),
        parse::tail_bytes(at.out, 8000)
    );
    let asked_at = w.now();
    let ruled = w.judge_flip(&FlipAsk {
        bead: at.bead,
        tip: at.rev,
        repo: at.repo_path,
        test,
        first_output: &first_output,
        rerun_output: &parse::tail_bytes(again, 8000),
        diff: &parse::tail_bytes(&diff, 60000),
        history: &history,
        deadline_secs,
        rerun: &rerun_on,
    });
    let session = w.now().saturating_sub(asked_at);
    at.phases.extend(judge_phases(session, reruns.secs.get()));
    *at.test_secs += reruns.secs.get();
    reruns.put_back(w);
    ruled
}

/// A judge session's reruns: each on the side's own tree, their wall summed in `secs`.
struct JudgeReruns<'a> {
    repo: &'a Path,
    tree: &'a Path,
    rev: &'a str,
    want: &'a str,
    base_rev: &'a str,
    env: &'a [(String, String)],
    timeout: &'a str,
    path: &'a str,
    home: &'a str,
    secs: std::cell::Cell<u64>,
    moved: std::cell::Cell<bool>,
}

impl JudgeReruns<'_> {
    fn run<W: World>(&self, w: &W, side: Side, cmd: &str) -> String {
        let (rev, tree_id) = if side == Side::Branch {
            (self.rev, self.want)
        } else {
            (self.base_rev, self.base_rev)
        };
        if cmd.is_empty() {
            return "no rerun command can be built for this red".into();
        }
        if let Err(e) = w.checkout(self.repo, self.tree, rev, tree_id) {
            return format!("the tree could not be put at {rev}: {e}");
        }
        self.moved.set(true);
        let t = w.now();
        let said = match side {
            // The gate's build phase already built the branch's programs.
            Side::Branch => Ok(self.gate_run(w, cmd)),
            Side::Base => self.on_base(w, cmd),
        };
        self.secs.set(self.secs.get() + w.now().saturating_sub(t));
        match said {
            Ok((rc, o)) => format!("exit {rc}\n{}", parse::tail_bytes(&o, 8000)),
            Err(why) => why,
        }
    }

    fn gate_run<W: World>(&self, w: &W, cmd: &str) -> (i32, String) {
        w.run_gate(self.tree, self.env, self.timeout, cmd)
    }

    /// Err runs no test: one that launched the branch's programs would say nothing of the base.
    fn on_base<W: World>(&self, w: &W, cmd: &str) -> Result<(i32, String), String> {
        let members = w
            .cargo_metadata(self.tree, self.path, self.home)
            .and_then(|j| compose::parse_metadata(&j))
            .map_err(|e| {
                format!("the base's helper programs could not be listed, so no test ran: {e}")
            })?;
        let Some(base) = compose::base_rerun(cmd, &members) else {
            return Ok(self.gate_run(w, cmd));
        };
        let (rc, o) = self.gate_run(w, &base.keep);
        if rc != 0 {
            return Err(format!(
                "the branch's helper programs could not be kept aside, so no test ran: exit {rc} {o}"
            ));
        }
        let ran = self.gate_run(w, &base.run);
        let (rc, o) = self.gate_run(w, &base.restore);
        if rc != 0 {
            w.eprint(&format!(
                "gate: the branch's helper programs could not be put back after the judge's base rerun: exit {rc} {o}"
            ));
        }
        Ok(ran)
    }

    /// The tree back at the branch's, when a rerun moved it.
    fn put_back<W: World>(&self, w: &W) {
        if !self.moved.get() {
            return;
        }
        if let Err(e) = w.checkout(self.repo, self.tree, self.rev, self.want) {
            w.eprint(&format!(
                "gate: the tree could not be put back at {} after the judge's reruns: {e}",
                self.rev
            ));
        }
    }
}

struct Shared {
    flips: Vec<(String, Vec<String>)>,
    others: Vec<OtherRed>,
}

/// Why a judged flaky red did not pass: a verdict that ends the gate, or a reason to charge the branch.
enum Stop {
    Verdict(Verdict),
    Branch(String),
}

/// The config key bounding the gate judge's wait.
const JUDGE_DEADLINE_KEY: &str = "SPIRA_GATE_JUDGE_DEADLINE_SECS";

fn judge_deadline(raw: &str) -> Result<u64, String> {
    raw.trim()
        .parse::<u64>()
        .ok()
        .filter(|s| *s > 0)
        .ok_or_else(|| format!("{JUDGE_DEADLINE_KEY} is not a positive number of seconds: {raw:?}"))
}

struct DisableScope<'a> {
    repo: &'a str,
    name: &'a str,
    bead: &'a str,
    seen: &'a str,
}

/// The fix bead of `test` (the open one, else a new one). A record that cannot be written is the
/// `flip-unrecorded` NO_VERDICT: a flip is never passed without it.
fn record_fix<W: World>(
    w: &W,
    at: &DisableScope,
    test: &str,
    id: &str,
    title: &str,
    body: &str,
) -> Result<String, Verdict> {
    let records = w.fix_records();
    crate::flip::fix_item(&*records, at.repo, id, &mut || {
        w.file_flip_fix(at.bead, at.repo, test, title, body)
    })
    .map_err(|e| unrecordable(at, test, "its fix bead could not be filed", e))
}

fn unrecordable(at: &DisableScope, test: &str, what: &str, e: String) -> Verdict {
    v(NOVERDICT, "flip-unrecorded", format!(
        "gate: {}'s test {test} flipped ({}), but {what}: {e}\ngate: a flip is never passed without its record; no verdict for {}.", at.name, at.seen, at.bead))
}

/// The fix bead and the registry row that disable `test`; the note line on success.
fn disable_test<W: World>(
    w: &W,
    at: &DisableScope,
    test: &str,
    id: &str,
    title: &str,
    body: &str,
    reason: &str,
) -> Result<String, Verdict> {
    let fix = record_fix(w, at, test, id, title, body)?;
    let row = w.registry_disable(id, &fix, reason).map_err(|e| {
        unrecordable(
            at,
            test,
            &format!("its registry row could not be written (fix bead {fix})"),
            e,
        )
    })?;
    let until = crate::real::utc_of(row.until.max(0) as u64);
    let line = format!(
        "gate: flipped — {test} {}; disabled until {}, fix bead {fix}",
        at.seen,
        &until[..10]
    );
    w.eprint(&line);
    Ok(line)
}

/// The round's reach reading of a cleared red, taken at the first one: the merged tree's package
/// graph and the branch's changed files.
#[derive(Default)]
struct ReachReading {
    read: Option<Result<(PackageGraph, Vec<String>), String>>,
}

impl ReachReading {
    /// The reach of the branch's change to the package of `test`, with that package.
    fn of<W: World>(&mut self, w: &W, at: &RerunScope, test: &str) -> (Reach, String) {
        let (graph, changed) = match self.read.get_or_insert_with(|| {
            let meta = w.cargo_metadata(at.tree, at.path, at.home)?;
            let graph = PackageGraph::from_metadata(&meta)
                .ok_or("cargo metadata of the workspace was not readable")?;
            let changed = w
                .diff_raw(at.repo_path, at.base_rev, at.rev)?
                .into_iter()
                .map(|c| c.path)
                .collect();
            Ok((graph, changed))
        }) {
            Ok(r) => r,
            Err(why) => return (Reach::CannotTell(why.clone()), String::new()),
        };
        match parse::failed_test_packages(at.out)
            .into_iter()
            .find(|(t, _)| t == test)
            .and_then(|(_, p)| p)
        {
            Some(package) => (
                graph.reach(changed, std::slice::from_ref(&package)),
                package,
            ),
            None => (
                Reach::CannotTell(format!("no package of {test} is named by the red")),
                String::new(),
            ),
        }
    }
}

/// An unreached red that passed its rerun: no judge, no row; the test's one open fix item, else a
/// new one carrying the reading. The note line.
fn settle_unreached<W: World>(
    w: &W,
    at: &RerunScope,
    scope: &DisableScope,
    test: &str,
    package: &str,
    again: &str,
) -> Result<String, Verdict> {
    let (bead, seen) = (scope.bead, scope.seen);
    let id = crate::ports::flip_test_id(test).unwrap_or_else(|| test.to_string());
    let reading = format!("failing packages: {package}\n- {bead}: does not reach\n");
    let title = format!("{}: {test} was red in the gate of {bead} and green on a rerun of the same tree — fix or delete it", at.repo);
    let body = format!(
        "{test} was red in the gate of {bead} and green on a rerun of the same tree {tree}; the branch's change cannot reach it (reading below), so the gate settled the red as if it had been green. Nothing was disabled.\n\n## The reach reading\n\n{reading}\n\nFirst run: {}\n{}Rerun:     {}\n\n## Build\n\nFind the nondeterminism in {test}, then fix or delete the test.\n",
        status_line(at.out, test), capture_lines(at.out, test), status_line(again, test), tree = at.tree_id);
    let fix = record_fix(w, scope, test, &id, &title, &body)?;
    let line = format!(
        "gate: unreached — {test} {seen}; {}; no judge, no row; fix bead {fix}",
        reading.trim().replace('\n', "; ")
    );
    w.eprint(&line);
    Ok(line)
}

#[derive(Default)]
struct RerunNote {
    /// What a `branch-red` FAIL appends.
    text: String,
    /// Cleared tests held by the cap, ruled the branch's, or given no ruling: any makes the red the
    /// branch's whatever the base shows.
    charged: Vec<String>,
    /// The rerun and the judge cleared every failing test, and something else is red.
    settled: bool,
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
    repo_path: &'a Path,
    rev: &'a str,
    want: &'a str,
    base_rev: &'a str,
    judge_deadline: Result<u64, String>,
    path: &'a str,
    home: &'a str,
}

pub struct Trial<'w, W: World> {
    w: &'w W,
    a: Args,
    s: State,
}

/// `gate prebuild [repo]`, run after a landing: compile the landing ref's commit as a unit gate
/// compiles (every crate, so any branch's selection is warm) and hand the build directory on as
/// the pool's landed entry. The exit status.
pub fn prebuild<W: World>(w: &W, home: PathBuf, repo: Option<String>) -> i32 {
    let a = Args {
        home,
        branch: String::new(),
        repo,
        release_bins: false,
    };
    match Trial::new(w, a).prebuild() {
        Ok(said) => {
            w.eprint(&format!("gate prebuild: {said}"));
            0
        }
        Err(why) => {
            w.eprint(&format!("gate prebuild: {why}"));
            1
        }
    }
}

impl<'w, W: World> Trial<'w, W> {
    fn prebuild(mut self) -> Result<String, String> {
        let w = self.w;
        let ctx = w.context(self.a.repo.as_deref())?;
        let name = ctx.repo_name.clone();
        self.s.repo_name = name.clone();
        let repo = PathBuf::from(
            ctx.repo_root
                .clone()
                .ok_or_else(|| format!("repo-map has no entry for '{name}'"))?,
        );
        let landref = ctx
            .landref
            .clone()
            .ok_or_else(|| format!("cannot resolve the ref '{name}' lands on"))?;
        self.resolve_build(&ctx)?;
        if let Some(e) = &self.s.cache_refusal {
            return Err(e.clone());
        }
        self.s.run = ctx.var("SPIRA_RUN").to_string();
        let cap_mib = Self::target_limits(&ctx)?.cap_mib;
        let stall = key::digits(ctx.var("SPIRA_GATE_BUILD_STALL"))
            .filter(|s| *s > 0)
            .ok_or("SPIRA_GATE_BUILD_STALL is not a number of seconds")?;
        let timeout = ctx.var("SPIRA_GATE_TIMEOUT").to_string();

        let target_root = ctx.var("SPIRA_GATE_TARGET_ROOT");
        let resolve = || w.rev_parse(&repo, &format!("{landref}^{{commit}}"));
        let Some(commit) = w.prebuild_claim(target_root, &self.s.run, &name, &resolve)? else {
            return Ok(format!("{landref} is already built"));
        };
        let tree_id = w
            .rev_parse(&repo, &format!("{commit}^{{tree}}"))
            .ok_or_else(|| format!("{commit} has no tree"))?;
        match w.prebuild_take_round(&RoundBuild {
            explicit_root: target_root,
            run: &self.s.run,
            repo: &name,
            repo_path: &repo,
            path: &self.s.path,
            commit: &commit,
            tree: &tree_id,
            cap_mib,
        }) {
            Ok(()) => {
                return Ok(format!(
                    "{commit} handed on from its round's build; nothing compiled"
                ))
            }
            Err(why) => w.eprint(&format!(
                "gate prebuild: compiling {commit}, no round build to hand on: {why}"
            )),
        }

        let tree = PathBuf::from(format!(
            "{}/worktree/.gate.{}{}",
            self.s.run,
            repo.file_name()
                .map(|f| f.to_string_lossy().into_owned())
                .unwrap_or_default(),
            crate::warm::PREBUILD_TREE
        ));
        if let Some(parent) = tree.parent() {
            w.mkdir_p(parent);
        }
        let lock = PathBuf::from(format!("{}.lock", tree.display()));
        if !(w.tree_lock_open(&lock) && w.tree_lock_try()) {
            return Err(format!("cannot lock the tree {}", tree.display()));
        }
        w.write_holder(&PathBuf::from(format!("{}.lock.holder", tree.display())));
        let tmpdir = PathBuf::from(format!("{}.tmp", tree.display()));
        w.reset_dir(&tmpdir)?;
        self.gate_at(&repo, &tree, &commit, &commit)?;
        if !w.exists(&tree.join("Cargo.toml")) {
            return Ok(format!("{commit} is no cargo workspace"));
        }
        self.prepare_build_tree(&ctx, &tree, false)
            .map_err(|vd| vd.msg)?;

        let built = self.prebuild_compiles(&ctx, &tree, &tmpdir, &timeout, stall);
        w.release_target(&tree, false, built.is_ok(), cap_mib, &name);
        w.remove(&PathBuf::from(format!("{}.lock.holder", tree.display())));
        built.map(|()| format!("built {commit}"))
    }

    /// What every command a trial runs in its tree gets, and so what a unit's fingerprint reads:
    /// the gate's compiles and the prebuild's are one environment, or no unit one made is fresh
    /// to the other.
    fn compile_env(&self, ctx: &Ctx, tree: &Path, tmpdir: &Path) -> Vec<(String, String)> {
        let e = |k: &str, v: &str| (k.to_string(), v.to_string());
        [
            // Set outright from SPIRA_RELEASE (sp-31gtu): the release's bin/ and spira/, the
            // system dirs, then cargo for the tree builds. Never the inherited PATH.
            e("PATH", &self.s.path),
            e(
                spira_config::RELEASE_ENV,
                ctx.var(spira_config::RELEASE_ENV),
            ),
            // The one source of config: testenv and every tool a step runs refuse without
            // it (2026-10-06: every suites composition was a harness fault, settings-refused).
            e("SPIRA_TOML", ctx.var("SPIRA_TOML")),
            // Everything the trial runs is on the gate's admission (sp-f4ig1): its testenv and
            // cargo take no compile or test slot of their own (no hold-and-wait, no deadlock).
            e(spira_config::admission::INHERIT_ENV, "gate"),
            // The caller's jobs, for build-fence. Not as CARGO_*: sccache hashes those into keys.
            e(
                spira_config::shares::STEP_JOBS_ENV,
                ctx.var(spira_config::shares::JOBS_ENV),
            ),
            e("HOME", ctx.var("HOME")),
            e("TMPDIR", &tmpdir.to_string_lossy()),
            e("TERM", "dumb"),
            e("SPIRA_RUN", &self.s.run),
        ]
        .into_iter()
        .chain(self.s.build_env.iter().cloned())
        .chain(spira_config::build::base_dirs(
            tree,
            Some(&tree.join("target")),
        ))
        .collect()
    }

    /// The tools, build and spawn-tally compiles of a unit gate, over every workspace crate.
    fn prebuild_compiles(
        &self,
        ctx: &Ctx,
        tree: &Path,
        tmpdir: &Path,
        timeout: &str,
        stall: u64,
    ) -> Result<(), String> {
        let w = self.w;
        let members = self.members(ctx, tree)?;
        let crates: Vec<String> = members.iter().map(|m| m.name.clone()).collect();
        let test_bins = compose::test_bins_of(&crates, &members);
        let jobs = handed_jobs(ctx)?;
        let env = self.compile_env(ctx, tree, tmpdir);
        let run = |cmd: &str| match w.run_build(tree, &env, timeout, stall, cmd) {
            (0, _) => Ok(()),
            (rc, out) => Err(format!(
                "`{cmd}` exited {rc}\n{}",
                parse::tail_bytes(&out, 4000)
            )),
        };
        for cmd in compose::unit_build_commands(&crates, &test_bins, &[], jobs) {
            run(&cmd)?;
        }
        if w.exists(&tree.join(crate::spawn_tally::CONF_DIR)) {
            let me = std::env::current_exe().map_err(|e| e.to_string())?;
            let cmd = format!(
                "'{}' {} --tree . --all",
                me.display(),
                crate::spawn_tally::FENCE
            );
            // A finding is the landed tree's to answer for; what clippy built is still good.
            if let Err(why) = run(&cmd) {
                w.eprint(&format!("gate prebuild: {why}"));
            }
        }
        Ok(())
    }

    /// Whether everything a kept verdict read outside the tree still answers as it did.
    fn still_read(&self, ctx: &Ctx, repo: &Path, head: &str) -> bool {
        let env = [
            ("PATH", self.s.path.as_str()),
            (
                spira_config::RELEASE_ENV,
                ctx.var(spira_config::RELEASE_ENV),
            ),
            ("SPIRA_TOML", ctx.var("SPIRA_TOML")),
            ("HOME", ctx.var("HOME")),
            ("SPIRA_RUN", self.s.run.as_str()),
            ("TERM", "dumb"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string()));
        still_answers(
            self.w,
            repo,
            &env,
            crate::redcache::recorded_inputs(head)
                .iter()
                .map(|l| Input::parse(l)),
        )
    }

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
            return v(
                NOVERDICT,
                "release-unset",
                format!("gate: {e} — refusing to judge"),
            );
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
            Err(e) => {
                return v(
                    NOVERDICT,
                    "target-cap-unset",
                    format!("gate: {e} — refusing to judge"),
                )
            }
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
        self.s.caller = ctx
            .var_or(spira_config::admission::CALLER_ENV, &br)
            .to_string();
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
            return v(
                NOVERDICT,
                "no-base",
                format!(
                "gate: cannot resolve the ref '{name}' lands on — refusing to guess a base\n{why}"),
            );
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
        w.eprint(&format!("{}{base_rev}", crate::BASE_LINE));
        let range = format!("{base_rev}...{br}");
        let mut files = match w.diff_names(&repo, &range) {
            Ok(f) => f,
            Err(out) => {
                return v(NOVERDICT, "no-diff", format!(
                    "gate: cannot diff {base}...{br} in {name} — one of them does not resolve in this checkout\n{out}"))
            }
        };
        let mut status_list = w.diff_name_status(&repo, &range);
        let ejected = self.ejected(&ctx);

        // THE MERGE (DESIGN.md "The merge"): what would land is what is judged. A conflict is
        // settled by the round's own resolver and the resolution is judged; the branch is not moved.
        let mut resolved_tip: Option<String> = None;
        let merged_tree = match w.merge_tree(&repo, &base_rev, &br) {
            Merge::Clean(t) => t,
            Merge::Conflict(paths) => {
                let list: String = paths
                    .iter()
                    .fold(String::new(), |acc, p| acc + "gate:   " + p + "\n");
                let id = if self.s.bead.is_empty() {
                    br.as_str()
                } else {
                    self.s.bead.as_str()
                };
                let tip = if self.s.branch_tip == "-" {
                    br.as_str()
                } else {
                    self.s.branch_tip.as_str()
                };
                let run = PathBuf::from(&self.s.run);
                let scratch = run
                    .join("worktree")
                    .join(format!(".gate-resolve-{name}-{}", w.pid()));
                let target = run.join("gate-resolve.target");
                let job = crate::ports::Conflict {
                    id,
                    branch_tip: tip,
                    base_rev: &base_rev,
                    base_label: &base,
                    scratch: &scratch,
                    target: &target,
                };
                match w.resolve_conflict(&repo, &job) {
                    Ok(merge_into::Outcome::Resolved(r)) => {
                        for f in &r.files {
                            w.eprint(&merge_into::proof_note(id, &base, f));
                        }
                        w.eprint(&format!("gate: {br} conflicted with {base}; resolved by the round's rules onto {base_rev} and judged as {}", r.tip));
                        let range = format!("{base_rev}...{}", r.tip);
                        match w.diff_names(&repo, &range) {
                            Ok(f) => files = f,
                            Err(out) => {
                                return v(
                                    NOVERDICT,
                                    "no-diff",
                                    format!(
                                        "gate: cannot diff {base}...{} in {name}\n{out}",
                                        r.tip
                                    ),
                                );
                            }
                        }
                        status_list = w.diff_name_status(&repo, &range);
                        let Some(tree) = w
                            .rev_parse(&repo, &format!("{}^{{tree}}", r.tip))
                            .filter(|t| !t.is_empty())
                        else {
                            return v(NOVERDICT, "merge-failed", format!("gate: cannot read the tree of the resolution of {br} onto {base} in {name} — refusing to judge the branch alone."));
                        };
                        resolved_tip = Some(r.tip);
                        tree
                    }
                    Ok(merge_into::Outcome::Unresolved(unresolved)) => {
                        let note = merge_into::unresolved_note(id, &base, &unresolved);
                        return v(FAIL, "no-rebase", format!(
                            "{note}\ngate: {br} does not merge onto {base}, and the round's rules cannot settle it — the branch's own defect; nothing about the work is judged.\n{list}gate: rebase it onto {base}."));
                    }
                    Err(e) => {
                        return v(NOVERDICT, "merge-failed", format!("gate: cannot resolve the conflict of {br} with {base} in {name} — the resolver did not run, so this is the harness, not the branch.\n{e}"));
                    }
                }
            }
            Merge::Failed(e) => {
                return v(NOVERDICT, "merge-failed", format!("gate: cannot merge {br} onto {base} in {name} to judge it — refusing to judge the branch alone.\n{e}"));
            }
        };
        let (rev, label) = if let Some(tip) = resolved_tip.clone() {
            (tip.clone(), tip)
        } else if w.is_ancestor(&repo, &base_rev, &br) {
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
        let (skew_rc, skew_out) = w.skew_foreign(
            &skew,
            &repo,
            &base_rev,
            resolved_tip.as_deref().unwrap_or(&br),
        );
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
                return v(
                    FAIL,
                    "phantom-bead-id",
                    format!("gate: {br} cites a bead id that does not exist:\n{cite_out}"),
                );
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
        let declaration = |at: &str| {
            w.show_blob(&repo, at, own::DECL)
                .map(|b| String::from_utf8_lossy(&b).into_owned())
        };
        let (base_decl, tree_decl) = (declaration(&base_rev), declaration(&rev));
        let has_image = |at: &str| local && w.ls_tree_has(&repo, at, own::HARNESS_IMAGE);
        let base_side = def::Side {
            steps: base_blob.as_deref(),
            declaration: base_decl.as_deref(),
            containerfile: has_image(&base_rev),
        };
        let tree_side = def::Side {
            steps: tree_blob.as_deref(),
            declaration: tree_decl.as_deref(),
            containerfile: has_image(&rev),
        };
        let policy = match w.check_policy(&name) {
            Ok(p) => p,
            Err(e) => {
                return v(NOVERDICT, "policy", format!(
                    "gate: {name}'s registered check policy cannot be read: {e}\ngate: the tree's own declaration is never run in its place; {br} was not judged."));
            }
        };
        if let Some(p) = &policy {
            match p.verify_fixtures() {
                Ok(f) => self.s.policy_fixtures = f,
                Err(e) => {
                    return v(NOVERDICT, "fixture", format!(
                        "gate: {name}: {e}\ngate: no check started; the fixture is the host's, so nothing is charged to {br}."));
                }
            }
            self.s.policy = p.identity();
        }
        let mut testenv: Option<(Vec<String>, bool)> = None;
        let resolved = match &policy {
            Some(p) => Resolved::Testenv {
                tiers: p.check_names(),
                build_tier: false,
            },
            None => def::resolve(base_side, tree_side, &ctx.land, &column),
        };
        let (cmd, tree_def) = match resolved {
            Resolved::Column(c) => {
                self.s.ran = if c.trim().is_empty() {
                    "syntax"
                } else {
                    "column"
                }
                .into();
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
                if !column.trim().is_empty() && policy.is_none() {
                    w.eprint(&format!("gate: {name}'s repo-map gate column is ignored — the tree's {} declares its CI; clear the column", own::DECL));
                }
                let text = if policy.is_some() {
                    format!("{POLICY_TEXT}{}", tiers.join(","))
                } else {
                    testenv_text(&tiers, build_tier)
                };
                self.s.ran = if policy.is_some() {
                    text.clone()
                } else {
                    format!("testenv:{}", tiers.join(","))
                };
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
            if [&tree_side, &base_side].iter().any(|side| {
                matches!(
                    side.source(&ctx.land, &column),
                    Ok(spira_config::gate_source::GateSource::Nothing {
                        declares_tiers: true
                    })
                )
            }) {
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
        // check all see the string that runs. SPIRA_GATE_ALL=1 still runs it whole.
        let fences_only = testenv.is_none()
            && compose::fences_only(
                mode,
                &Forces {
                    gate_all: ctx.var("SPIRA_GATE_ALL") == "1",
                },
            );
        let (cmd, tree_def) = match (fences_only, tree_def) {
            (false, d) => (cmd, d),
            (true, Some(d)) => {
                let f = d.fences_only();
                (f.command(), Some(f))
            }
            (true, None) => (compose::without_suites(&cmd), None),
        };
        // A unit-mode PASS is not a suites-mode PASS: the mode is part of what was judged.
        // Suites mode hashes the command alone, so today's keys are unchanged.
        let cmd_text = tree_def
            .as_ref()
            .map(def::Def::key_text)
            .unwrap_or_else(|| cmd.clone());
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

        self.s.deny_judged = deny.judged_id(&self.s.bead);
        w.eprint(&format!(
            "{}{}",
            spira_config::unit_tier::JUDGED_LINE,
            self.s.deny_judged
        ));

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
                deny: &deny.judged_input(&self.s.bead),
                policy: &self.s.policy,
            });
        }
        let mut cached: Option<Verdict> = None;
        if !self.s.key.is_empty() {
            if let Some(entry) = w
                .read(&verdict_dir.join(&self.s.key))
                .filter(|e| key::entry_policy(e) == self.s.policy)
            {
                if let Some((when, by)) =
                    key::cache_fresh(&entry, ctx.var("SPIRA_VERDICT_TTL"), w.stamp())
                        .filter(|_| self.still_read(&ctx, &repo, &entry))
                {
                    self.s.pass_suites = key::cached_suites(&entry);
                    let hit = v(PASS, "cached", format!(
                        "gate: this exact tree already passed {name}'s gate at {when} ({by})\ngate: key {} — same tree, same changed files, same command, same harness, same outside inputs.\ngate: gate PASS covered suites: {}",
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
                .filter(|red| {
                    self.still_read(&ctx, &repo, &crate::redcache::input_lines(&red.inputs))
                })
            {
                self.s.suite = red.suite;
                self.s.replayed = true;
                self.s.replayed_start = Some(red.started);
                self.s.replay_note = format!(" replayed=key:{}@{}", self.s.key, red.when);
                return v(red.status, &red.reason, format!(
                    "gate: this exact tree was already judged red by {name}'s gate at {} ({}) — repeated, not re-run.\ngate: key {} — same tree, same changed files, same command, same harness, same outside inputs.\n{}{}",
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
            if self.s.caller == spira_config::admission::WORKER_CALLER {
                break 'wait;
            }
            // Re-read on every pass (sp-q20wb): a raised SPIRA_CERTIFY_PAR in the config
            // document must reach a gate already waiting, which the frozen `Ctx` —
            // captured once when lib.sh sourced conf.sh at this process's start — cannot.
            // `admission_wait_line` below takes this same `par`, never re-deriving its
            // own: one source for the pool's size, not two.
            let par = match self.admission_par(&ctx) {
                Ok(n) => n,
                Err(why) => return v(NOVERDICT, "config", why),
            };
            for slot in 1..=par {
                if w.admission_try(&dir, slot, &br) {
                    if said.is_some() {
                        w.eprint(&format!(
                            "gate: admitted to a gate slot after {}s",
                            w.now().saturating_sub(t0)
                        ));
                    }
                    break 'wait;
                }
            }
            // Visible, never silent (sp-f4ig1): who holds the pool, first and every 60s.
            if said.is_none_or(|t| w.now().saturating_sub(t) >= 60) {
                w.eprint(&format!(
                    "gate: {}",
                    w.admission_wait_line(&self.s.run, par)
                ));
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
                format!(
                    "gate: cannot reset the trial's TMPDIR at {}: {why}",
                    tmpdir.display()
                ),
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
            w.eprint(&format!(
                "gate: waited {tree_waited}s for {}",
                tree.display()
            ));
        }
        w.write_holder(&PathBuf::from(format!("{}.lock.holder", tree.display())));

        let want = w
            .rev_parse(&repo, &format!("{rev}^{{commit}}"))
            .unwrap_or_default();
        if let Err(e) = self.gate_at(&repo, &tree, &rev, &want) {
            return v(NOVERDICT, "tree-unidentified", e);
        }
        mv!(
            self,
            GateState::Rebased,
            &format!("{br} merged onto {base}; the merge is checked out in the gate tree")
        );

        self.s.jobs = match handed_jobs(&ctx) {
            Ok(n) => n,
            Err(why) => return v(NOVERDICT, "config", format!("gate: {why}")),
        };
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
        self.s.changed = list
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(String::from)
            .collect();
        self.s.filelist = w.temp_file(&format!("{list}\n"));
        self.s.steps_file = w.temp_file("");
        self.s.tiers_file = w.temp_file("");

        // THE SUITES' SHARE OF THE DEADLINE, from config: the gate phase's cutoff. No fallback — a gate whose budget does not parse refuses.
        let Some(budget) = key::digits(ctx.var("SPIRA_GATE_BUDGET")) else {
            return v(NOVERDICT, "config", format!("gate: SPIRA_GATE_BUDGET={:?} is not a number of seconds — refusing to run a gate with no suites budget.", ctx.var("SPIRA_GATE_BUDGET")));
        };

        // THE COMPOSITION: what the branch touches decides what runs.
        let comp = if testenv.is_some() {
            Composition::Suites {
                why: "testenv".into(),
            }
        } else {
            self.composition(mode, &ctx, &repo, &base_rev, &rev, &tree)
        };
        let build_phase: Option<bool> = match &testenv {
            Some((_, build_tier)) => Some(*build_tier),
            None => (!comp.suites_off() && w.declares_build_tier(&tree)).then_some(true),
        };
        self.s.compose = comp.label();
        self.s.branch_type = crate::telemetry::branch_type(&crate::telemetry::shape(
            w, mode, &comp, &ctx, &repo, &base_rev, &rev, &tree,
        ))
        .into();
        w.eprint(&describe(&comp));
        let jobs = self.s.jobs;

        let compiling = self.compile_env(&ctx, &tree, &tmpdir);
        let image_record = Path::new(&self.s.run)
            .join("gate-image")
            .join(format!("{rev}.json"));
        w.remove(&image_record);
        let env = |branch: &str, repeat: &str| -> Vec<(String, String)> {
            let e = |k: &str, v: &str| (k.to_string(), v.to_string());
            let rest = vec![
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
                    STEPS_ENV,
                    &self
                        .s
                        .steps_file
                        .as_ref()
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                ),
                e(
                    tier::EVENTS_ENV,
                    &self
                        .s
                        .tiers_file
                        .as_ref()
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                ),
                e(
                    crate::testenv_image::RECORD_ENV,
                    &image_record.to_string_lossy(),
                ),
                e("SPIRA_GATE_ALL", ctx.var_or("SPIRA_GATE_ALL", "0")),
                e(
                    spira_config::shares::TESTS_ENV,
                    ctx.var(spira_config::shares::TESTS_ENV),
                ),
                e("SPIRA_VERDICT_REPEAT_CONSIDERED", repeat),
                e("SPIRA_GATE_BUDGET", ctx.var("SPIRA_GATE_BUDGET")),
                e(
                    spira_config::build::TF_PLUGIN_CACHE_ENV,
                    &spira_config::build::tf_plugin_cache(Path::new(&self.s.run))
                        .map(|d| d.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                ),
                // The runner's budget split and warm path (testenv DESIGN.md §11): the
                // operator's knobs reach the trial they tune; unset = the runner's defaults.
                e(
                    "SPIRA_TESTENV_SETUP_SHARE",
                    ctx.var("SPIRA_TESTENV_SETUP_SHARE"),
                ),
                e(
                    "SPIRA_TESTENV_WARM_SLOTS",
                    ctx.var("SPIRA_TESTENV_WARM_SLOTS"),
                ),
                // The build cache's switch reaches testenv, which resolves its own wrapper.
                e(
                    spira_config::build::CACHE_ENV,
                    ctx.var(spira_config::build::CACHE_ENV),
                ),
            ];
            compiling
                .iter()
                .cloned()
                .chain(user_bus(&ctx))
                .chain(rest)
                .collect()
        };

        // A TRIAL THAT BUILDS IN THE TREE (the tools phase, the unit phases, --release-bins)
        // needs the build cache — absent, it refuses before any build (sp-z61hj) — and builds
        // on tmpfs.
        let builds = tree_def.as_ref().is_some_and(|d| !d.bins.is_empty())
            || matches!(comp, Composition::Unit { .. })
            || matches!(comp, Composition::Suites { ref why } if why == "mode")
                && w.exists(&tree.join("Cargo.toml"))
                && build_phase.is_none()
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
        if matches!(comp, Composition::Unit { .. })
            && matches!(
                crate::telemetry::build_dir_kind(&self.s.build_dir),
                "warm" | "builder"
            )
        {
            self.s.rebuilt.over = key::digits(ctx.var("SPIRA_GATE_REBUILD_EXPLAIN_SECS"));
            if !self.s.rebuilt.on() {
                w.eprint("gate: SPIRA_GATE_REBUILD_EXPLAIN_SECS is not a number of seconds — this gate will not say what it rebuilt");
            }
        }
        // THE TOOLS ARE THE TREE'S, PROVABLY (sp-g9f3t): keyed by the tree id the gate tree
        // holds, which must be the merge's.
        let want_tree = w
            .rev_parse(&repo, &format!("{rev}^{{tree}}"))
            .unwrap_or_default();
        let touched: Option<Vec<String>> = w
            .diff_raw(&repo, &base_rev, &rev)
            .ok()
            .map(|c| c.into_iter().map(|c| c.path).collect());
        let choice = self.tool_choice(
            &ctx,
            &repo,
            &tree,
            &base_rev,
            &rev,
            tree_def.as_ref(),
            touched.as_deref(),
        );
        let tools = match tools_for(
            w,
            &tree,
            &want_tree,
            tree_def.as_ref(),
            &comp,
            jobs,
            &choice,
        ) {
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
        w.eprint(&format!(
            "gate: deny list {} ({} rows)",
            self.s.deny_label,
            deny.render().lines().count()
        ));
        let limits = Limits {
            deadline,
            budget,
            stall,
            unit_deadline: (secs, periods),
            integration_deadline: (test_secs, test_periods),
            deny,
            deny_text,
            test_bin_files: self.s.test_bin_files.clone(),
        };
        let by_deadline = key::digits(&timeout).is_none_or(|t| deadline <= t);
        let eff = |spent: u64| {
            let rem = deadline.saturating_sub(spent).max(1);
            key::digits(&timeout)
                .map_or(rem, |t| t.min(rem))
                .to_string()
        };
        let fkey = self.fences_key(&want_tree, &limits.deny);
        let mut mark_err: Option<String> = None;
        let tiers_file = self.s.tiers_file.clone();
        self.s.ran_testenv =
            build_phase.is_some() || compose::gate_string(&comp, &cmd).0.contains("testenv");
        let mut test_steps: Vec<String> = Vec::new();
        let (rc, out, ph, tiers) = {
            let (run_dir, machine, op_marks) = (
                Path::new(&self.s.run),
                &mut self.s.machine,
                &mut self.s.op_marks,
            );
            let mut mark = |to: GateState, why: &str| {
                op_marks.phase_started(w, why);
                let Some(r) = machine.as_mut() else { return };
                let moved = r.enter(to, why, w.now()).and_then(|m| {
                    if m {
                        w.machine_save(run_dir, r)
                    } else {
                        Ok(())
                    }
                });
                if let Err(e) = moved {
                    mark_err.get_or_insert(e);
                }
            };
            self.s.setup_secs = w.now().saturating_sub(self.s.start);
            let steps = &mut test_steps;
            let mut tested = |o: &str| {
                steps.push(o.to_string());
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
                    "",
                    fkey.as_ref(),
                    &mut mark,
                    &mut self.s.build_timing,
                    &mut self.s.compile,
                    &mut self.s.unit_timings,
                    &mut self.s.nextest_unreported,
                    &mut self.s.target_vanished,
                    build_phase,
                    &mut tested,
                    &mut self.s.rebuilt,
                    &mut self.s.left_to_round,
                )
            };
            let first_env = env(&label, ctx.var("SPIRA_VERDICT_REPEAT_CONSIDERED"));
            let first = run(first_env.clone());
            let first_tiers = take_tiers(w, tiers_file.as_deref());
            if cache_in_force(&first_env)
                && first.0 != 0
                && parse::cache_transport_failure(&first.1)
            {
                w.eprint("gate: the build's sccache server was lost mid-build — retrying the trial once without the compiler cache");
                if let Some((dir, name)) = self
                    .s
                    .steps_file
                    .as_deref()
                    .and_then(|f| Some((f.parent()?, f.file_name()?.to_str()?)))
                {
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
            let judged = crate::testevents::Judged {
                repo_name: &self.s.repo_name,
                bead: &self.s.bead,
                gate: &self.s.key,
                tree: &merged_tree,
            };
            for step in test_steps
                .iter()
                .filter(|_| !w.otlp_endpoint().trim().is_empty())
            {
                crate::testevents::hold(
                    w,
                    &repo,
                    &self.s.members,
                    *targets,
                    &judged,
                    step,
                    &mut self.s.test_events,
                );
            }
        }
        if let Some(text) = self.s.steps_file.as_ref().and_then(|f| w.read(f)) {
            let (steps, skipped) = parse::step_secs(&text, phase_end);
            if skipped > 0 {
                w.eprint(&format!(
                    "gate: {skipped} unreadable line(s) in SPIRA_GATE_STEPS skipped"
                ));
            }
            self.s.slowest_step = parse::longest(steps);
        }
        note_inputs(&mut self.s.inputs, &out);
        self.s.gate_out = out.clone();
        // Read now: the base trial checks the base out over this tree.
        self.s.red_tests = self.red_tests(&out, &ctx, &repo, &base_rev, &rev, &tree);
        if tools.is_some() {
            self.s.tools_from = choice.field();
        }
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
        // THE TESTENV IMAGE the step started alongside the tests is settled here: a build that
        // ended red on the tree is the gate's red, one still running is left to the batcher.
        let mut image_note = String::new();
        match crate::testenv_image::settle(w.read(&image_record).as_deref()) {
            crate::testenv_image::Settle::Pass(note) => {
                if let Some(n) = note {
                    image_note = format!("\ngate: {n}");
                }
            }
            crate::testenv_image::Settle::Red(evidence) => {
                self.s.suite = crate::testenv_image::FENCE.to_string();
                return v(FAIL, crate::testenv_image::RED_REASON, format!(
                    "gate: the testenv image of {br} does not build — the tree is red, not the host.\n{evidence}"));
            }
            crate::testenv_image::Settle::Fault(cause) => {
                self.s.suite = crate::testenv_image::FENCE.to_string();
                return v(NOVERDICT, "harness-fault", format!(
                    "gate: the testenv image of {br} could not be built — {cause}\ngate: this is the host, not a fault in {br}; it judged nothing."));
            }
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
                let by = ctx
                    .var_or(spira_config::admission::CALLER_ENV, &br)
                    .to_string();
                let entry = key::render_entry(&w.utc(), w.stamp(), &by, &name, &br, &pass_suites);
                let policy = if self.s.policy.is_empty() {
                    String::new()
                } else {
                    format!("policy={}\n", self.s.policy)
                };
                w.write_atomic(
                    &verdict_dir,
                    &self.s.key,
                    &format!(
                        "{entry}{policy}compose={}\n{}",
                        self.s.compose,
                        crate::redcache::input_lines(&self.s.inputs)
                    ),
                );
            }
            let checked = fence::summary(&fences, &out);
            let left = if self.s.left_to_round.is_empty() {
                String::new()
            } else {
                format!(
                    "\ngate: deadline — tests left to the round, {}",
                    left_field(&self.s.left_to_round)
                )
            };
            return v(
                PASS,
                "pass",
                if checked.is_empty() {
                    format!("gate: gate PASS covered suites: {pass_suites}{left}")
                } else {
                    format!("gate: fences checked: {checked}\ngate: gate PASS covered suites: {pass_suites}{left}")
                } + &image_note,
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
        if rc == 124
            && by_deadline
            && last_phase_charged(&self.s.phases)
            && !timeout_spent_compiling(&self.s.phases, budget, self.s.test_secs, deadline)
        {
            return killed_verdict(
                &self.s.phases,
                budget,
                deadline,
                self.s.test_secs,
                &cmd,
                &out,
            );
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
            if let Some(r) =
                parse::testenv_fault_reason(&out).filter(|r| r.starts_with("deadline-"))
            {
                let phase = &r["deadline-".len()..];
                return v(NOVERDICT, "budget", format!(
                    "gate: {name}'s suites trial did not fit its budget — phase `{phase}` was cut at its share of SPIRA_GATE_BUDGET={}s; it judged nothing.\ngate: command: {cmd}\n{out}",
                    ctx.var("SPIRA_GATE_BUDGET")));
            }
            if parse::testenv_fault_reason(&out).as_deref() == Some("cache-wait") {
                return v(NOVERDICT, "cache-wait", format!(
                    "gate: {name}'s suites trial waited for the repository's warm cache, which a host round held past the wait's bound; it judged nothing and {br} was not judged.\ngate: the runner's output below names the holder.\ngate: command: {cmd}\n{out}"));
            }
            if let Some((fence, cause)) = parse::fence_could_not_run(&out) {
                return v(NOVERDICT, "harness-fault", format!(
                    "gate: the {fence} fence could not run — {cause}\ngate: this is the host, not a fault in {br}; it judged nothing.\ngate: command: {cmd}\n{out}"));
            }
            return v(NOVERDICT, "harness-fault", format!(
                "gate: {name}'s own gate reported a harness fault (exit {NOVERDICT}) — container or install failed.\ngate: command: {cmd}\n{out}"));
        }

        // THE RERUN comes before the checkout of the base: it runs on the tree the first run ran on.
        let rerun_env = {
            let mut rerun_env = compose::test_phase_env(
                &with_bins(
                    env(&label, ctx.var("SPIRA_VERDICT_REPEAT_CONSIDERED")),
                    tree_def.as_ref(),
                    tools.as_ref(),
                ),
                jobs,
            );
            rerun_env.retain(|(k, _)| k != spira_config::unit_tier::DENY_LIST_ENV);
            rerun_env.push((
                spira_config::unit_tier::DENY_LIST_ENV.to_string(),
                tree.join(compose::DENY_LIST).to_string_lossy().into_owned(),
            ));
            rerun_env
        };
        let beside = red_beside_tests(&out, &tiers);
        // A NO_VERDICT about the tests, held while the rest of the red is judged: a red of the
        // branch's own still fails the gate.
        let mut unsettled: Option<Verdict> = None;
        let rerun = {
            let timeout_left = eff(self.s.test_secs);
            let tree_id = if self.s.branch_tree.is_empty() {
                want_tree.clone()
            } else {
                self.s.branch_tree.clone()
            };
            let attempt = RerunScope {
                comp: &comp,
                out: &out,
                tiers: &tiers,
                env: rerun_env.clone(),
                tree: &tree,
                tree_id: &tree_id,
                timeout: &timeout_left,
                deadline,
                by_deadline,
                repo: &self.s.repo_name,
                bead: &self.s.bead,
                test_secs: &mut self.s.test_secs,
                phases: &mut self.s.phases,
                reruns: &mut self.s.reruns,
                repo_path: &repo,
                rev: &rev,
                want: &want,
                base_rev: &base_rev,
                judge_deadline: judge_deadline(ctx.var(JUDGE_DEADLINE_KEY)),
                path: &self.s.path,
                home: ctx.var("HOME"),
            };
            match rerun_red_tests(w, attempt, &name, &cmd) {
                Ok(note) => note,
                Err(verdict) if verdict.status == NOVERDICT && beside && !w.signalled() => {
                    let note = RerunNote {
                        text: format!("\n{}", verdict.msg),
                        charged: Vec::new(),
                        settled: true,
                    };
                    unsettled = Some(verdict);
                    note
                }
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
        let base_gate = if testenv.is_some() {
            None
        } else {
            match &base_def {
                Ok(Resolved::Tree(d)) if fences_only => {
                    let f = d.fences_only();
                    Some((f.command(), Some(f)))
                }
                Ok(Resolved::Tree(d)) => Some((d.command(), Some(d.clone()))),
                Ok(Resolved::Column(c)) if fences_only => Some((compose::without_suites(c), None)),
                Ok(Resolved::Column(c)) => Some((c.clone(), None)),
                Ok(Resolved::Refused { .. } | Resolved::Testenv { .. }) => None,
                Err(e) => {
                    w.eprint(&format!(
                        "gate: {base}'s own {} does not read — no base trial: {e}",
                        def::PATH
                    ));
                    None
                }
            }
        };
        // THE BASE'S TOOLS ARE THE BASE'S, PROVABLY (sp-g9f3t): after the checkout, the gate
        // tree must hold the base's tree id, and the tools the steps read are keyed by it —
        // never the branch trial's build left in target/debug, never another tree's. One that
        // cannot be attributed leaves the base untested (BaseUntestable), never judged.
        let base_tree = w
            .rev_parse(&repo, &format!("{base_rev}^{{tree}}"))
            .unwrap_or_default();
        let base_tools = base_gate.as_ref().and_then(|(_, bdef)| {
            if let Err(e) = self.gate_at(&repo, &tree, &base_rev, &base_rev) {
                w.eprint(&e);
                return None;
            }
            let choice = self.tool_choice(&ctx, &repo, &tree, &base_rev, &base_rev, bdef.as_ref(), Some(&[]));
            // The base never runs a unit composition: its trial is fences or testenv.
            match tools_for(w, &tree, &base_tree, bdef.as_ref(), &Composition::Fences, jobs, &choice) {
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
            (Some((tiers, _)), _) if !self.s.policy.is_empty() => Some(tiers.clone()),
            (Some(_), Ok(Resolved::Testenv { tiers, .. })) => Some(tiers.clone()),
            _ => None,
        };
        if base_testenv.is_some() {
            match self.gate_at(&repo, &tree, &base_rev, &base_rev) {
                Err(e) => w.eprint(&e),
                Ok(()) => {
                    let base_comp = Composition::Suites {
                        why: "testenv".into(),
                    };
                    let (r, o, ph) = run_composed(
                        w,
                        &tree,
                        &base_comp,
                        &env(
                            &base_rev,
                            "base trial — confirming whether base is independently red",
                        ),
                        &timeout,
                        &limits,
                        &mut self.s.test_secs,
                        &cmd,
                        None,
                        jobs,
                        "base-",
                        None,
                        &mut |_, _| {},
                        &mut None,
                        &mut Default::default(),
                        &mut None,
                        &mut false,
                        &mut Vec::new(),
                        Some(false),
                        &mut |_| {},
                        &mut self.s.rebuilt,
                        &mut Vec::new(),
                    );
                    base_tiers = take_tiers(w, tiers_file.as_deref());
                    self.s.phases.extend(ph);
                    if stall::is_stall(r, &o) {
                        return stall_verdict(&self.s.phases, &o);
                    }
                    if r == 124
                        && by_deadline
                        && last_phase_charged(&self.s.phases)
                        && !timeout_spent_compiling(
                            &self.s.phases,
                            budget,
                            self.s.test_secs,
                            deadline,
                        )
                    {
                        return killed_verdict(
                            &self.s.phases,
                            budget,
                            deadline,
                            self.s.test_secs,
                            &cmd,
                            &o,
                        );
                    }
                    note_inputs(&mut self.s.inputs, &o);
                    base_rc = r;
                    base_out = o;
                    base_ran = r != 124 && r != NOVERDICT;
                }
            }
        }
        if let (Some((base_cmd, bdef)), Some(base_tools)) =
            (base_gate.as_ref(), base_tools.as_ref())
        {
            // A branch red before its suites step ran (a fence, the selector) is judged on the
            // base's fences only: the base's suites answer no question this red asks, and they
            // were most of every such base trial's wall (sp-govet: base-gate 164-501 s behind
            // a 12 s fence red).
            //
            // sp-kqger: NEITHER A SUITES NOR A UNIT COMPOSITION MIRRORS THE BRANCH'S SELECTION
            // ON THE BASE, for the same reason — it was the 275-337 s cost this bead exists to cut,
            // and it answered nothing the branch's own red suites did not already ask. The
            // base's fences run instead (cheap, ~12-60 s).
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
                "base-",
                base_fkey.as_ref(),
                &mut |_, _| {},
                &mut None,
                &mut Default::default(),
                &mut None,
                &mut false,
                &mut Vec::new(),
                None,
                &mut |_| {},
                &mut self.s.rebuilt,
                &mut Vec::new(),
            );
            base_tiers = take_tiers(w, tiers_file.as_deref());
            note_inputs(&mut self.s.inputs, &o);
            let before_tests = r != 0
                && ph
                    .last()
                    .is_some_and(|(n, _)| n == "base-tools" || n == "base-build");
            self.s.phases.extend(ph);
            if stall::is_stall(r, &o) {
                return stall_verdict(&self.s.phases, &o);
            }
            if r == 124
                && by_deadline
                && last_phase_charged(&self.s.phases)
                && !timeout_spent_compiling(&self.s.phases, budget, self.s.test_secs, deadline)
            {
                return killed_verdict(
                    &self.s.phases,
                    budget,
                    deadline,
                    self.s.test_secs,
                    base_cmd,
                    &o,
                );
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
        // A branch red the base does not carry is the branch's own.
        let mut absent: Vec<String> = Vec::new();
        if let Some(declared) = &base_testenv {
            absent = parse::red_units(&out, &tiers)
                .into_iter()
                .filter(|u| !declared.contains(u))
                .collect();
        } else if base_ran {
            let base_ran_set = parse::ran_suites(&base_out, &base_tiers);
            absent = parse::red_suites(&out, &tiers)
                .into_iter()
                .filter(|s| {
                    !base_ran_set.contains(s)
                        && !w.ls_tree_has(&repo, &base_rev, &format!("spira/{s}"))
                })
                .collect();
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
        let unit = matches!(comp, Composition::Unit { .. });
        let base_reds = parse::red_units(&base_out, &base_tiers);
        // A held flip passed its rerun, so no base comparison can clear it.
        let attribute = |red: &str| {
            if !rerun.charged.is_empty() {
                let units = parse::red_units(red, &tiers);
                let own = units.iter().find(|u| !base_reds.contains(u));
                Attribution::BranchRed(
                    own.or(units.first())
                        .cloned()
                        .unwrap_or_else(|| "phase:test".into()),
                )
            } else if testenv.is_some() && base_testenv.is_none() {
                if matches!(base_def, Ok(Resolved::Column(_))) {
                    Attribution::BranchRed(
                        parse::red_units(red, &tiers)
                            .into_iter()
                            .next()
                            .unwrap_or_else(|| "-".into()),
                    )
                } else {
                    Attribution::BaseUntestable
                }
            } else {
                parse::attribute(
                    (red, &tiers),
                    base_ran,
                    base_rc,
                    (&base_out, &base_tiers),
                    &absent,
                )
            }
        };
        // What is left to attribute: the whole red, less the tests once they are settled.
        let mut red = if rerun.settled {
            without_test_phase(&out)
        } else {
            out.clone()
        };
        let mut attribution = attribute(&red);
        let mut judged_note = String::new();
        let asks_shared = base_ran
            && rerun.charged.is_empty()
            && !rerun.settled
            && matches!(attribution, Attribution::BranchRed(_));
        if let Some(shared) = asks_shared
            .then(|| self.shared_unit_red(&out, &tiers))
            .flatten()
        {
            let rerun_cmd = narrowed_rerun(
                &out,
                &parse::failed_tests(&out),
                &red_rerun_command(&comp, &out),
                &comp,
            );
            let rerun_timeout = eff(self.s.test_secs);
            let base_result = if base_out.trim().is_empty() {
                format!("{base} gave no result: its tests were not run")
            } else {
                format!("{base}'s fences were run, not its tests (unit mode tries the base's fences only):\n{}", parse::tail_bytes(&base_out, 4000))
            };
            let reruns = JudgeReruns {
                repo: &repo,
                tree: &tree,
                rev: &rev,
                want: &want,
                base_rev: &base_rev,
                env: &rerun_env,
                timeout: &rerun_timeout,
                path: &self.s.path,
                home: ctx.var("HOME"),
                secs: Default::default(),
                moved: Default::default(),
            };
            let rerun_on = |side: Side| reruns.run(w, side, &rerun_cmd);
            let asked = judge_deadline(ctx.var(JUDGE_DEADLINE_KEY)).and_then(|deadline_secs| {
                let asked_at = w.now();
                let ruled = w.gate_judge(&JudgeAsk {
                    bead: &self.s.bead,
                    tip: &self.s.branch_tip,
                    repo: &repo,
                    output: &out,
                    others: &shared.others,
                    base_result: &base_result,
                    deadline_secs,
                    rerun: &rerun_on,
                });
                let session = w.now().saturating_sub(asked_at);
                self.s
                    .phases
                    .extend(judge_phases(session, reruns.secs.get()));
                ruled
            });
            self.s.test_secs += reruns.secs.get();
            reruns.put_back(w);
            let cleared = match asked {
                Ok(Judged {
                    call: Call::Base,
                    evidence,
                }) => Some(self.judged_base(&shared.flips, &evidence)),
                Ok(Judged {
                    call: Call::Flaky,
                    evidence,
                }) => match self.judged_flaky(&shared.flips, &name, &evidence) {
                    Ok(text) => Some(text),
                    Err(Stop::Verdict(verdict)) if beside => {
                        let text = verdict.msg.clone();
                        unsettled = Some(verdict);
                        Some(text)
                    }
                    Err(Stop::Verdict(verdict)) => return verdict,
                    Err(Stop::Branch(why)) => {
                        judged_note = format!("\ngate: the gate judge ruled the red flaky, but {why}; it is charged to this branch");
                        None
                    }
                },
                Ok(Judged {
                    call: Call::Branch,
                    evidence,
                }) => {
                    judged_note =
                        format!("\ngate: the gate judge ruled the red this branch's: {evidence}");
                    None
                }
                Err(why) => {
                    judged_note = format!("\ngate: the gate judge gave no verdict ({why}); the red is charged to this branch");
                    None
                }
            };
            if let Some(text) = cleared {
                if !beside {
                    return v(
                        PASS,
                        "pass",
                        format!("gate: {name}'s own gate failed: {cmd}\n{out}\n{text}"),
                    );
                }
                judged_note = format!("\n{}", text.trim_end());
                red = without_test_phase(&out);
                attribution = attribute(&red);
            }
        }
        if !matches!(attribution, Attribution::BranchRed(_)) {
            if let Some(verdict) = unsettled {
                return verdict;
            }
        }
        let failed = parse::failed_tests(&out);
        // The base trial runs no unit test, so a named test is never listed against the base:
        // its rerun and the judge speak for it.
        let against_base: Vec<String> = parse::red_units(&red, &tiers)
            .into_iter()
            .filter(|u| !(unit && u == "phase:test" && !failed.is_empty()))
            .collect();
        let round_merge = w
            .round_merge_parents(
                &repo,
                if self.s.branch_tip == "-" { &br } else { &self.s.branch_tip },
            )
            .map(|p| {
                format!(
                    "\ngate: this tip is a round's conflict-resolution merge of {} and {}, not the item's own commit: the red may be the other parent's work.",
                    p[0], p[1]
                )
            })
            .unwrap_or_default();
        match attribution {
            Attribution::BranchRed(s) => {
                self.s.suite = s;
                if base_ran && base_rc != 0 {
                    let (own, inherited): (Vec<String>, Vec<String>) = against_base
                        .into_iter()
                        .partition(|x| !base_reds.contains(x));
                    let mut said = String::new();
                    if !own.is_empty() {
                        said.push_str(&format!(
                            "\ngate: red on this branch and not on {base}: {}",
                            spaced(&own)
                        ));
                    }
                    if !rerun.charged.is_empty() {
                        said.push_str(&format!(
                            "\ngate: charged to this branch without a base comparison: {}",
                            spaced(&rerun.charged)
                        ));
                    }
                    let mut verdict = v(FAIL, "branch-red", format!(
                        "gate: {name}'s own gate failed: {cmd}\n{out}{said}\ngate: inherited, not judged (red on {base} too): {}\ngate: {base} is red on: {}{}{judged_note}{round_merge}",
                        spaced(&inherited), spaced(&base_reds), rerun.text));
                    verdict.inherited = inherited;
                    return verdict;
                }
                let closing = if !base_ran && !rerun.charged.is_empty() {
                    let said = if base_out.trim().is_empty() {
                        String::new()
                    } else {
                        format!(
                            "\n--- {base}'s own attempt ---\n{}",
                            parse::tail_bytes(&base_out, 4000)
                        )
                    };
                    format!("gate: {base} gave no verdict; a held or judged test is charged to this branch without it.{said}")
                } else if unit && failed.is_empty() {
                    format!("gate: {base}'s fences pass, so the red is charged to this branch.")
                } else if unit && beside {
                    let named = if against_base.is_empty() {
                        ".".to_string()
                    } else {
                        format!(": {}", spaced(&against_base))
                    };
                    format!("gate: {base}'s fences pass, so the fence red is charged to this branch{named}")
                } else if unit {
                    format!("gate: the base trial runs {base}'s fences only and judges no test: each red test is listed below by what its rerun of the same tree showed, and one the rerun did not clear stays red.")
                } else {
                    format!("gate: the same command passes against {base}, so this is the branch's own.")
                };
                v(
                    FAIL,
                    "branch-red",
                    format!(
                        "gate: {name}'s own gate failed: {cmd}\n{out}\n{closing}{}{judged_note}{round_merge}",
                        rerun.text
                    ),
                )
            }
            Attribution::BaseTimeout(s) => {
                self.s.suite = s;
                let t: String = parse::timed_out_suites(&base_out)
                    .iter()
                    .fold(String::new(), |acc, x| acc + x + " ");
                v(NOVERDICT, "base-timeout", format!(
                    "gate: {name}'s base trial timed out on {t}— no verdict for {br}.\ngate: a killed suite cannot prove the base is broken; retry when the box is quieter."))
            }
            Attribution::BaseRed(_)
                if testenv.is_none() && !parse::red_units(&red, &tiers).is_empty() =>
            {
                let reds = parse::red_units(&red, &tiers);
                let green: Vec<String> = parse::ran_suites(&out, &tiers)
                    .into_iter()
                    .filter(|x| !reds.contains(x))
                    .collect();
                self.s.pass_suites = if green.is_empty() {
                    "-".into()
                } else {
                    green.join(",")
                };
                let checked = fence::summary(&fences, &out);
                v(PASS, "pass", format!(
                    "{}gate: gate PASS covered suites: {}\ngate: inherited, not judged (red on {base} too, so not this branch's): {}\ngate: {base} is red on: {}{}{judged_note}\n--- {base}'s own output ---\n{}",
                    if checked.is_empty() { String::new() } else { format!("gate: fences checked: {checked}\n") },
                    self.s.pass_suites, spaced(&reds), spaced(&base_reds), rerun.text, parse::tail_bytes(&base_out, 8000)))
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
                let reds = if reds.is_empty() {
                    "(no suite named; read the output)".to_string()
                } else {
                    reds
                };
                v(BASEFAIL, "base-red", format!(
                    "gate: {name}'s own gate fails against {base} — this branch did not cause it.\ngate: command: {cmd}\ngate: red on {base}: {reds}{}{judged_note}\n--- {base}'s own output ---\n{}\n--- this branch's output ---\n{}\ngate: fix the repository, or clear that command from {map}.",
                    rerun.text, parse::tail_bytes(&base_out, 8000), parse::tail_bytes(&out, 4000)))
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
                    format!(
                        "--- {base}'s own attempt ---\n{}",
                        parse::tail_bytes(&base_out, 4000)
                    )
                };
                v(NOVERDICT, "base-untestable", format!(
                    "gate: {name}'s own gate failed: {cmd}\n{out}\ngate: and the same command could not be tried against {base}, so whose fault this is\ngate: cannot be established — refusing to charge it to the branch on a guess.\n{why}{}{judged_note}", rerun.text))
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
        let forces = Forces {
            gate_all: ctx.var("SPIRA_GATE_ALL") == "1",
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
            Err(e) => self.w.eprint(&format!(
                "gate: cargo metadata failed in the gate tree: {e}"
            )),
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

    /// The command PATH (a release unit's, from SPIRA_RELEASE and HOME) and the build cache's environment.
    /// Err only when SPIRA_RELEASE or HOME does not give a PATH; a missing build cache is kept in `cache_refusal`.
    fn resolve_build(&mut self, ctx: &Ctx) -> Result<(), String> {
        let w = self.w;
        match spira_config::release_env::launcher_path(
            Some(ctx.var(spira_config::RELEASE_ENV)),
            Some(ctx.var("HOME")),
            ctx.var("SPIRA_PATH"),
        ) {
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
                self.s.build_env.push((
                    spira_config::admission::INHERIT_ENV.to_string(),
                    "gate".to_string(),
                ));
            }
            Err(e) => self.s.cache_refusal = Some(e),
        }
        Ok(())
    }

    /// Where each `bin` tool of the trial comes from: the active release's `bin`, unless
    /// `changed` (the diff `base..rev`) touches that tool's own source. Anything unreadable builds
    /// every tool from the tree instead, never guesses.
    #[allow(clippy::too_many_arguments)]
    fn tool_choice(
        &self,
        ctx: &Ctx,
        repo: &Path,
        tree: &Path,
        base: &str,
        rev: &str,
        d: Option<&def::Def>,
        changed: Option<&[String]>,
    ) -> toolkey::Choice {
        let pkgs = d.map(def::Def::packages).unwrap_or_default();
        if pkgs.is_empty() {
            return toolkey::Choice::default();
        }
        let all_tree = |why: &str, said: String| {
            self.w
                .eprint(&format!("gate: every tool built from the tree ({said})"));
            toolkey::Choice::all_tree(pkgs.clone(), why)
        };
        let Some(changed) = changed else {
            return all_tree("diff-unreadable", "the touched set cannot be read".into());
        };
        let release = ctx.var(spira_config::RELEASE_ENV);
        if release.is_empty() {
            return all_tree(
                "no-release",
                format!("{} is not set", spira_config::RELEASE_ENV),
            );
        }
        let members = match self.members(ctx, tree) {
            Ok(m) => m,
            Err(e) => {
                return all_tree("cargo-metadata", format!("cargo metadata: {}", e.trim()));
            }
        };
        let workspace: Vec<&str> = members.iter().map(|m| m.name.as_str()).collect();
        let locks = changed.iter().any(|c| c == toolkey::LOCK).then(|| {
            let at = |r: &str| {
                let lock = self
                    .w
                    .show_blob(repo, r, toolkey::LOCK)
                    .map(|b| String::from_utf8_lossy(&b).into_owned());
                if lock.is_none() {
                    self.w.eprint(&format!(
                        "gate: cannot read {} at {r}; a tool that resolves from it is built from the tree",
                        toolkey::LOCK
                    ));
                }
                lock
            };
            (at(base), at(rev))
        });
        let mut tools = Vec::new();
        for p in pkgs.iter() {
            let closure = match toolkey::closure(&members, std::slice::from_ref(p)) {
                Ok(c) => c,
                Err(e) => {
                    return all_tree("workspace-graph", e);
                }
            };
            let compiled: Vec<toolkey::Compiled> = closure
                .iter()
                .map(|m| toolkey::Compiled::scan(tree, &m.dir))
                .collect();
            let reads: Vec<String> = closure.iter().flat_map(|m| m.reads.clone()).collect();
            let names: Vec<&str> = closure.iter().map(|m| m.name.as_str()).collect();
            let lock_unread = std::cell::Cell::new(false);
            let lock_moved = || {
                let entries = |lock: &Option<String>| {
                    let e = toolkey::lock_entries(lock.as_deref()?, &names, &workspace);
                    e.map_err(|e| self.w.eprint(&format!("gate: {p}: {e}")))
                        .ok()
                };
                match locks.as_ref().map(|(b, r)| (entries(b), entries(r))) {
                    Some((Some(a), Some(z))) => a != z,
                    _ => {
                        lock_unread.set(true);
                        true
                    }
                }
            };
            let touched = toolkey::first_source_touch(changed, &compiled, &reads, lock_moved);
            let source = match touched {
                Some(c) => {
                    let why = if c == toolkey::LOCK && lock_unread.get() {
                        format!("{c}-unreadable")
                    } else {
                        c.to_string()
                    };
                    self.w.eprint(&format!(
                        "gate: tool {p} built from the tree ({why} is in its source)"
                    ));
                    toolkey::Source::Tree(why)
                }
                None => {
                    self.w.eprint(&format!(
                        "gate: tool {p} is the active release's ({release}/bin/{p}): no changed path is in its source"
                    ));
                    toolkey::Source::Release
                }
            };
            tools.push((p.clone(), source));
        }
        toolkey::Choice {
            release: Path::new(release).join("bin"),
            tools,
        }
    }

    fn members(&self, ctx: &Ctx, tree: &Path) -> Result<Vec<compose::Member>, String> {
        self.w
            .cargo_metadata(tree, &self.s.path, ctx.var("HOME"))
            .and_then(|j| compose::parse_metadata(&j))
            .map(|m| compose::with_reads(m, tree))
    }

    fn fences_key(
        &self,
        tree: &str,
        deny: &spira_config::unit_tier::DenyList,
    ) -> Option<crate::fencecache::Key> {
        let deny = crate::fencecache::deny_id(deny, &self.s.bead);
        crate::fencecache::path(&self.s.verdict_dir, &self.s.repo_name, tree).map(|path| {
            crate::fencecache::Key {
                path,
                harness: self.s.harness_h.clone(),
                deny,
            }
        })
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
    fn red_tests(
        &self,
        out: &str,
        ctx: &Ctx,
        repo: &Path,
        base: &str,
        rev: &str,
        tree: &Path,
    ) -> Vec<crate::publish::RedTest> {
        let failed = parse::failed_test_packages(out);
        if failed.is_empty() {
            return Vec::new();
        }
        let w = self.w;
        let changed = w.diff_raw(repo, base, rev).ok();
        let members = crate::telemetry::members(w, ctx, tree).ok();
        let mut reds: Vec<crate::publish::RedTest> = Vec::new();
        for (test, package) in failed {
            let Some(id) = crate::ports::flip_test_id(&test)
                .and_then(|i| i.strip_prefix("test:").map(String::from))
            else {
                w.eprint(&format!(
                    "gate: red test {test} carries no test id; no test/ topic for it"
                ));
                continue;
            };
            if reds.iter().any(|r| r.id == id) {
                continue;
            }
            let touches_crate = package.and_then(|p| {
                let members = members
                    .as_deref()
                    .filter(|m| m.iter().any(|m| m.name == p))?;
                Some(crate::publish::touches(changed.as_deref()?, members, &p))
            });
            reds.push(crate::publish::RedTest { id, touches_crate });
        }
        reds
    }

    /// `self.s.changed` entries are `<status>\t<path>`; the ejection record keys on paths alone.
    fn changed_paths(&self) -> Vec<String> {
        self.s
            .changed
            .iter()
            .map(|e| e.rsplit('\t').next().unwrap_or(e).to_string())
            .collect()
    }

    /// The failing tests of `out`'s unit test phase when every failing test also failed on other
    /// beads with disjoint diffs, with those beads; `None` on any doubt,
    /// leaving the red the branch's. It only decides whether the gate judge is asked.
    fn shared_unit_red(&self, out: &str, tiers: &[Tier]) -> Option<Shared> {
        let tip = self.s.branch_tip.as_str();
        if self.s.bead.is_empty()
            || tip.is_empty()
            || tip == "-"
            || !parse::red_units(out, tiers)
                .iter()
                .any(|u| u == "phase:test")
            || parse::failed_tests(out).is_empty()
        {
            return None;
        }
        // A digest of the whole output would name a red fence step and none of the tests.
        let digest = ejection::digest(tip, &self.changed_paths(), &after_gate_steps(out));
        let prior = self
            .w
            .lc_prior_failures(self.w.now() as i64 - ejection::LOOKBACK_SECS)
            .ok()?;
        let flips = ejection::flipped(&self.s.bead, &digest, &prior)?;
        let others = ejection::shared_reds(&self.s.bead, &digest, &prior)
            .into_iter()
            .map(|(bead, tests)| {
                let digests: Vec<&str> = prior
                    .iter()
                    .filter(|(b, _)| *b == bead)
                    .map(|(_, d)| d.as_str())
                    .collect();
                let paths = digests
                    .iter()
                    .flat_map(|d| ejection::parse(d).files)
                    .collect();
                OtherRed {
                    bead,
                    tests,
                    digest: digests.join("\n"),
                    paths,
                }
            })
            .collect();
        Some(Shared { flips, others })
    }

    /// The judge ruled the red the base's: one incident for each of the first [`MAX_GATE_FLIPS`]
    /// tests, the rest named as held back. A filing, failed or held, never changes the verdict.
    fn judged_base(&self, flips: &[(String, Vec<String>)], evidence: &str) -> String {
        let failures = ejection::failures(&self.s.gate_out);
        let (filed, held) = flips.split_at(flips.len().min(MAX_GATE_FLIPS));
        for (test, beads) in filed {
            let at = failures
                .iter()
                .find(|f| &f.test == test)
                .and_then(|f| f.location.clone())
                .unwrap_or_else(|| "an unknown location".into());
            let named = match crate::ports::flip_test_id(test) {
                Some(id) => format!("{test} [{id}]"),
                None => test.clone(),
            };
            let title = format!(
                "test {named} is red on the base: it failed on {} beads with disjoint diffs",
                beads.len() + 1
            );
            let body = format!(
                "{named} fails at {at} on {} (tip {}) and on {}, on diffs sharing no file; the gate judge ruled it red on the base, not in any of those branches.\n\nThe judge's evidence:\n{evidence}\n",
                self.s.bead, self.s.branch_tip, beads.join(", "));
            if let Err(e) = self.w.file_base_red(&self.s.repo_name, test, &title, &body) {
                self.w
                    .eprint(&format!("gate: could not file the base red of {test}: {e}"));
            }
        }
        let mut text = format!(
            "gate: the gate judge ruled the red the base's, not this branch's: {evidence}\n"
        );
        for (t, beads) in flips {
            text.push_str(&format!("gate: not judged against this branch — {t} also failed on {} with disjoint diffs in the last 7d\n", beads.join(", ")));
        }
        if !held.is_empty() {
            let line = format!("gate: held back by the flip cap ({MAX_GATE_FLIPS}): {} — no base-red incident filed", held.iter().map(|(t, _)| t.as_str()).collect::<Vec<_>>().join(" "));
            self.w.eprint(&line);
            text.push_str(&format!("{line}\n"));
        }
        text
    }

    /// The judge ruled the red flaky: each of the first [`MAX_GATE_FLIPS`] tests is disabled as a
    /// gate flip is, the rest named as held back. A test with no id cannot be disabled, so the red stays
    /// the branch's.
    fn judged_flaky(
        &self,
        flips: &[(String, Vec<String>)],
        name: &str,
        evidence: &str,
    ) -> Result<String, Stop> {
        let (disable, held) = flips.split_at(flips.len().min(MAX_GATE_FLIPS));
        let ids: Vec<(String, String)> = disable
            .iter()
            .filter_map(|(t, _)| crate::ports::flip_test_id(t).map(|id| (t.clone(), id)))
            .collect();
        if ids.len() != disable.len() {
            let unnamed: Vec<&str> = disable
                .iter()
                .map(|(t, _)| t.as_str())
                .filter(|t| crate::ports::flip_test_id(t).is_none())
                .collect();
            return Err(Stop::Branch(format!(
                "{} carries no test id, so no registry row can hold it",
                unnamed.join(" ")
            )));
        }
        let (repo, bead) = (self.s.repo_name.as_str(), self.s.bead.as_str());
        let seen = format!(
            "red in this gate and ruled flaky by the gate judge on {} beads' evidence",
            flips.first().map_or(0, |(_, b)| b.len() + 1)
        );
        let mut text =
            format!("gate: the gate judge ruled the red flaky, not this branch's: {evidence}\n");
        for (t, id) in &ids {
            let beads = flips
                .iter()
                .find(|(f, _)| f == t)
                .map(|(_, b)| b.join(", "))
                .unwrap_or_default();
            let title = format!("{repo}: {t} was ruled flaky by the gate judge in the gate of {bead} and was disabled — fix it or replace it with a deterministic test");
            let body = format!(
                "{t} was red in the gate of {bead} and on {beads}, on diffs sharing no file. The gate judge ruled it flaky, so the gate disabled it in the test registry for the registry's hold and let the item's verdict stand without it (law-a-flipping-test-is-disabled-by-a-registry-row).\n\nThe judge's evidence:\n{evidence}\n\n## Build\n\nFind the nondeterminism in {t}, then fix the test or replace it with a deterministic one; it runs again when the row expires.\n");
            let reason = format!("{id} ruled flaky by the gate judge in the gate of {bead}");
            let line = disable_test(
                self.w,
                &DisableScope {
                    repo,
                    name,
                    bead,
                    seen: &seen,
                },
                t,
                id,
                &title,
                &body,
                &reason,
            )
            .map_err(Stop::Verdict)?;
            text.push_str(&line);
            text.push('\n');
        }
        if !held.is_empty() {
            let line = format!(
                "gate: held back by the flip cap ({MAX_GATE_FLIPS}): {} — no row, no bead",
                held.iter()
                    .map(|(t, _)| t.as_str())
                    .collect::<Vec<_>>()
                    .join(" ")
            );
            self.w.eprint(&line);
            text.push_str(&format!("{line}\n"));
        }
        Ok(text)
    }

    /// EJECTED SUITES: the first line of `$SPIRA_RUN/ejected/<bead>` — the suites a
    /// withdrawal is known to have reddened (spira-claim reopen writes it). Its own
    /// directory, not the retired landstate ledger's (sp-2c1n0).
    /// Records the run's move to `to`. A move the machine refuses, or cannot write, or a
    /// `gate cancel` found at the boundary, is the NO_VERDICT that ends the run.
    fn mv(&mut self, to: GateState, reason: &str) -> Result<(), Verdict> {
        let w = self.w;
        let Some(r) = self.s.machine.as_mut() else {
            return Ok(());
        };
        let run = Path::new(&self.s.run);
        r.enter(to, reason, w.now())
            .map_err(|e| v(NOVERDICT, "machine-fault", e))?;
        w.machine_save(run, r).map_err(|e| {
            v(NOVERDICT, "machine-fault", format!("gate: cannot record the gate's move to {}: {e} — refusing to judge what it cannot record", to.as_str()))
        })?;
        if let Some(cause) = w.machine_cancelled(run, &r.id) {
            return Err(v(NOVERDICT, cause, "gate: cancelled by `gate cancel`"));
        }
        Ok(())
    }

    /// The run's last move: its verdict. A record that cannot be written is said, not hidden.
    fn conclude(&mut self, vd: &Verdict) {
        let w = self.w;
        let Some(r) = self.s.machine.as_mut() else {
            return;
        };
        let run = Path::new(&self.s.run);
        let why = format!("{} {}", outcome(vd.status), vd.reason);
        r.recording = self.s.recording.clone();
        if let Err(e) = r
            .enter(GateState::Verdict, &why, w.now())
            .and_then(|_| w.machine_save(run, r))
        {
            w.eprint(&format!(
                "gate: the verdict could not be recorded for `gate status`: {e}"
            ));
        }
        w.machine_clear_cancel(run, &r.id);
    }

    /// Hands the verdict to the lifecycle and says what it came to hold. A red gate hands its
    /// failing output to the bead first. A run with no bead or no tip writes nothing.
    fn record_verdict(&mut self, vd: &Verdict) -> Recording {
        let w = self.w;
        let tip = self.s.branch_tip.clone();
        let rec = if let Some(r) = crate::recording::not_attempted(&self.s.bead, &tip) {
            r
        } else if vd.reason == machine::HOST_ROUND {
            crate::recording::Recording::not_attempted(&tip, "a round took the host")
        } else {
            let (o, d) = match vd.status {
                PASS => ("pass", self.s.key.clone()),
                NOVERDICT if vd.reason == spira_config::gate_source::CERTIFIES_NOTHING => {
                    ("nothing", vd.reason.clone())
                }
                NOVERDICT | BASEFAIL => ("infra", vd.reason.clone()),
                _ => ("red", vd.reason.clone()),
            };
            let full = w.keep_logs(
                &[self.s.bead.as_str()],
                &[(ejection::TRIAL_OUT.to_string(), vd.msg.clone().into_bytes())],
            );
            if o == "red" {
                w.lc_failure(
                    &self.s.bead,
                    &tip,
                    &self.changed_paths(),
                    &vd.msg,
                    &vd.inherited,
                    full.as_deref(),
                );
            }
            let (step, message) = if o == "red" {
                spira_config::red_at::red_at(&self.s.suite, &vd.msg)
            } else {
                Default::default()
            };
            let deny = if o == "red" { &self.s.deny_judged } else { "" };
            let bead = self.s.bead.as_str();
            let started = self.judged_from().to_string();
            crate::recording::record(
                &Offer {
                    bead,
                    tip: &tip,
                    outcome: o,
                },
                &|| w.lc_certify(bead, &tip, o, &d, &step, &message, deny, &started),
                &|| w.lc_row(bead),
            )
        };
        if self.s.bead.is_empty() {
            return rec;
        }
        let log = if self.s.gate_log.as_os_str().is_empty() {
            Path::new(&self.s.run).join("gate.log")
        } else {
            self.s.gate_log.clone()
        };
        let stale = if rec.cause == Some(CertifyCause::Stale) {
            " tip-mismatch — the lifecycle row holds another tip; this verdict certifies nothing"
        } else {
            ""
        };
        w.append(
            &log,
            &format!(
                "{} {} {} bead={} tested={} {}{stale}\n",
                w.utc(),
                self.s.repo_name,
                self.a.branch,
                self.s.bead,
                tip,
                rec.log_fields(),
            ),
        );
        rec
    }

    fn judged_from(&self) -> u64 {
        self.s.replayed_start.unwrap_or(self.s.start)
    }

    fn ejected(&self, ctx: &Ctx) -> String {
        if self.s.bead.is_empty() {
            return String::new();
        }
        let run = ctx.var("SPIRA_RUN");
        let run = if run.is_empty() {
            system_paths::NONEXISTENT
        } else {
            run
        };
        let ej = PathBuf::from(format!("{run}/ejected/{}", self.s.bead));
        self.w
            .read(&ej)
            .and_then(|c| c.lines().next().map(str::to_string))
            .unwrap_or_default()
    }

    /// The config document's own `certify_par`, read fresh; else `SPIRA_CERTIFY_PAR` as this
    /// trial's `Ctx` froze it at start. Read on every pass of the admission wait (sp-q20wb): a
    /// limit raised in the file admits a gate that is already waiting.
    fn admission_par(&self, ctx: &Ctx) -> Result<u64, String> {
        if let Some(n) = self.w.certify_par_live() {
            return Ok(n.max(1));
        }
        key::digits(ctx.var("SPIRA_CERTIFY_PAR")).ok_or_else(|| {
            "gate: SPIRA_CERTIFY_PAR and certify_par are both missing — no number is worked out from the box".to_string()
        })
    }

    /// Every PASS certifies the merged tree it judged (cert.rs; queue/DESIGN.md §8 D12): the
    /// record `queue land-local` requires before it lands a head with that tree. Keyed by
    /// `(repo, tree)` only; a PASS that never reached the merge certifies nothing.
    fn record_red(&self, vd: &Verdict) {
        let w = self.w;
        let Some(p) = crate::redcache::path(&self.s.verdict_dir, &self.s.key) else {
            return;
        };
        let (Some(dir), Some(name)) = (p.parent(), p.file_name().and_then(|n| n.to_str())) else {
            return;
        };
        w.mkdir_p(dir);
        w.write_atomic(
            dir,
            name,
            &crate::redcache::render(
                vd.status,
                &vd.reason,
                &self.s.suite,
                &w.utc(),
                w.stamp(),
                self.s.start,
                &self.s.caller,
                &self.s.branch_tip,
                &self.s.inputs,
                &vd.msg,
            ),
        );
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
            policy: if self.s.policy.is_empty() {
                "-".into()
            } else {
                self.s.policy.clone()
            },
            fixtures: self.s.policy_fixtures.clone(),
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
        format!(
            "gate: {what}\n{}",
            self.w.target_room(&self.s.target_root, &self.s.run)
        )
    }

    fn target_limits(ctx: &Ctx) -> Result<crate::target::Limits, String> {
        crate::target::Limits::from_vars(
            ctx.var("SPIRA_GATE_TARGET_CAP_MIB"),
            ctx.var("SPIRA_TMPFS_SHED_FREE_MIB"),
        )
    }

    /// Where the bead's builder built at its last submit, when the bead has one and the wait is configured.
    fn builders_dir(&self, ctx: &Ctx) -> Result<crate::ports::Builder, &'static str> {
        let wait =
            key::digits(ctx.var("SPIRA_GATE_BUILDER_DIR_WAIT_SECS")).ok_or("no-wait-configured")?;
        if self.s.bead.is_empty() {
            return Err("no-bead");
        }
        let (tip, dir) = self
            .w
            .lc_build_dir(&self.s.bead)
            .ok_or("no-build-dir-recorded")?;
        Ok(crate::ports::Builder {
            bead: self.s.bead.clone(),
            tested: tip == self.s.branch_tip,
            tip,
            dir,
            wait: std::time::Duration::from_secs(wait),
            path: self.s.path.clone(),
        })
    }

    /// The refusals a tree build meets before it starts: no build cache, a target that cannot be prepared.
    fn prepare_build_tree(
        &self,
        ctx: &Ctx,
        tree: &Path,
        in_builders_dir: bool,
    ) -> Result<crate::telemetry::BuildDir, Verdict> {
        let w = self.w;
        if let Some(e) = &self.s.cache_refusal {
            return Err(v(
                NOVERDICT,
                "no-build-cache",
                format!("gate: {e} — refusing to judge"),
            ));
        }
        let lim = match Self::target_limits(ctx) {
            Ok(l) => l,
            Err(e) => {
                return Err(v(
                    NOVERDICT,
                    "target-cap-unset",
                    format!("gate: {e} — refusing to judge"),
                ))
            }
        };
        let short = |e: String| {
            Err(v(NOVERDICT, "scratch-short", format!("{e}\ngate: the scratch target could not be prepared on the host, not a fault in the branch.")))
        };
        let builder = if in_builders_dir {
            self.builders_dir(ctx)
        } else {
            Err("not-a-unit-gate")
        };
        let not_tried = builder.as_ref().err().map(|why| why.to_string());
        let builder = builder.ok();
        let began = w.now();
        let prepared = w.target_on_tmpfs(
            tree,
            ctx.var("SPIRA_GATE_TARGET_ROOT"),
            &self.s.run,
            &lim,
            builder.as_ref(),
            crate::ports::BuildsFor {
                repo: &self.s.repo_name,
                path: &self.s.path,
            },
        );
        let took = w.now().saturating_sub(began);
        let waited = prepared.as_ref().ok().and_then(|o| o.prebuild_wait_secs);
        self.s.prebuild_wait_secs.set(waited);
        self.s
            .take_on_secs
            .set(Some(took.saturating_sub(waited.unwrap_or(0))));
        match prepared {
            Ok(out) => {
                *self.s.builder_unused.borrow_mut() =
                    not_tried.or(out.builder_unused).unwrap_or_default();
                w.eprint(&out.line);
                Ok(out.build_dir)
            }
            Err(e) => short(e),
        }
    }

    /// The two spans of `ran=` that `phases=` does not hold. `wrapup` is after the verdict
    /// (the clean, the hand-on and the lease's release), less a `--release-bins` build, which
    /// is a phase. `take_on` and `hand_on` are the parts of them spent on the build directory.
    fn outside_suffix(&self, after_verdict: u64) -> String {
        let bins: u64 = (self.s.phases.iter())
            .filter(|(n, _)| n == "release-bins")
            .map(|(_, s)| s)
            .sum();
        match (self.s.setup_secs, after_verdict.saturating_sub(bins)) {
            (0, 0) => String::new(),
            (setup, wrapup) => {
                let mut line = format!(" outside=setup:{setup},wrapup:{wrapup}");
                for (name, secs) in [
                    ("take_on", self.s.take_on_secs.get()),
                    ("hand_on", self.s.hand_on_secs),
                    ("prebuild_wait", self.s.prebuild_wait_secs.get()),
                ] {
                    if let Some(secs) = secs {
                        line.push_str(&format!(",{name}:{secs}"));
                    }
                }
                line
            }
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
        let Some(tree) = self.s.tree.clone() else {
            return;
        };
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
        env.extend(spira_config::build::base_dirs(
            &tree,
            Some(&tree.join("target")),
        ));
        let cmd = release_bins_command(self.s.jobs.max(1));
        let t0 = w.now();
        let (rc, out) = w.run_gate(&tree, &env, &self.s.timeout, &cmd);
        self.s
            .phases
            .push(("release-bins".into(), w.now().saturating_sub(t0)));
        let full = spira_config::room::is_space_failure(&out);
        if full && rc == 0 {
            w.run_gate(
                &tree,
                &env,
                &self.s.timeout,
                "find target/release -mindepth 1 -delete 2>/dev/null; true",
            );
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
            subject: if run.bead.is_empty() {
                run.branch.clone()
            } else {
                run.bead.clone()
            },
            repo: Some(run.repo.clone()).filter(|r| !r.is_empty()),
            start: at(start),
            duration: std::time::Duration::from_secs(secs),
            result: run.status.clone(),
            cost,
            tests,
            place: None,
        };
        let between = |a: Option<&spira_otel::cgroup::Mark>,
                       b: Option<&spira_otel::cgroup::Mark>| {
            Some(b?.cost_since(a?))
        };
        match (&marks.build, &marks.test, &self.s.unit_timings) {
            (build, Some(test), Some(t)) => {
                if let Some(b) = build {
                    w.emit_op(&op(
                        Some("build"),
                        b.0,
                        run.unit_build_secs,
                        between(b.1.as_ref(), test.1.as_ref()),
                        None,
                    ));
                }
                w.emit_op(&op(
                    Some("tests"),
                    test.0,
                    run.unit_run_secs,
                    between(test.1.as_ref(), marks.end.as_ref()),
                    Some(t.tests),
                ));
            }
            _ => w.emit_op(&op(None, self.s.start, run.ran_secs, None, None)),
        }
    }

    /// Wall seconds of a phase of the branch trial, when a unit test phase ran.
    fn unit_phase_secs(&self, name: &str) -> u64 {
        match self.s.unit_timings {
            Some(_) => self
                .s
                .phases
                .iter()
                .filter(|(n, _)| {
                    n == name
                        || (name == "test"
                            && n.starts_with("test-")
                            && !matches!(n.as_str(), "test-rerun" | "test-build"))
                })
                .map(|p| p.1)
                .sum(),
            None => 0,
        }
    }

    fn unit_slowest(&self) -> String {
        self.s
            .unit_timings
            .as_ref()
            .map_or(String::new(), |t| t.slowest_record())
    }

    /// ` unit_build_secs=… unit_run_secs=… unit_tests=… unit_slowest=…` after a unit test phase; empty without one.
    fn unit_suffix(&self) -> String {
        let Some(t) = &self.s.unit_timings else {
            return String::new();
        };
        let recompiled =
            parse::recompiled_secs(self.s.phases.iter().map(|(n, s)| (n.as_str(), *s)))
                .map_or(String::new(), |_| " test_recompiled=1".into());
        let left = if self.s.left_to_round.is_empty() {
            String::new()
        } else {
            format!(" left_to_round=\"{}\"", left_field(&self.s.left_to_round))
        };
        format!(
            " unit_build_secs={} unit_run_secs={} unit_tests={} unit_slowest={}{recompiled}{left}",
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

    /// A repository whose gate ends twice running on one runner fault has a gate that cannot
    /// run: the second raises an item naming the `reason=` line, the first only remembers it.
    fn watch_faults(&self, vd: &Verdict) {
        let w = self.w;
        let name = &self.s.repo_name;
        if name.is_empty() || self.s.run.is_empty() || self.s.replayed {
            return;
        }
        let dir = Path::new(&self.s.run).join("gate-fault");
        let last = dir.join(name);
        let reason = (vd.status == NOVERDICT && vd.reason == "harness-fault")
            .then(|| parse::testenv_fault_reason(&vd.msg))
            .flatten();
        let Some(reason) = reason else {
            w.remove(&last);
            return;
        };
        let before = w.read(&last);
        w.write_atomic(&dir, name, &reason);
        if before.as_deref().map(str::trim) != Some(reason.as_str()) {
            return;
        }
        let key = format!("gate-fault:{name}:{reason}");
        let title = format!("{name}'s gate faults on every run: reason={reason}");
        let body = format!(
            "The last two gate runs of {name} ended in the same runner fault, `reason={reason}`, so its tests are not being run by its own gate.\n\n{}",
            parse::fault_detail(&vd.msg)
        );
        let records = w.fix_records();
        let filed = crate::flip::fix_item(&*records, name, &key, &mut || {
            w.file_flip_fix(&self.s.bead, name, &key, &title, &body)
        });
        if let Err(e) = filed {
            w.eprint(&format!(
                "gate: the repeated fault reason={reason} of {name} could not be raised: {e}"
            ));
        }
    }

    fn finish(&mut self, vd: Verdict) -> i32 {
        let mut vd = vd;
        let w = self.w;
        let judged = w.now();
        if vd.reason == "died" {
            if let Some(r) = &self.s.machine {
                if let Some(cause) = w.machine_cancelled(Path::new(&self.s.run), &r.id) {
                    vd = v(NOVERDICT, cause, "gate: cancelled by `gate cancel`");
                }
            }
        }
        vd = settle(vd);
        self.s.recording = Some(self.record_verdict(&vd));
        self.conclude(&vd);
        if !self.s.repo.as_os_str().is_empty() {
            if let Some(sweep) = w.which("gate-sweep.sh") {
                w.sweep(&sweep, &self.s.repo);
            }
        }
        if let Some(t) = self.s.tmpdir.take() {
            w.remove_dir_all(&t);
        }
        // Tests a `gate cancel` killed were not observed to fail.
        let cancelled = vd.reason == "cancelled";
        // Before the verdict line, which stays the last line the gate prints.
        let held = std::mem::take(&mut self.s.test_events);
        let lost = crate::testevents::send(&w.otlp_endpoint(), held, cancelled);
        if lost > 0 {
            w.eprint(&format!("gate: {lost} test.result record(s) not sent to the Collector (the verdict does not read them)"));
        }
        if !vd.msg.is_empty() {
            w.eprint(&vd.msg);
        }
        let repo_name = if self.s.repo_name.is_empty() {
            "?"
        } else {
            &self.s.repo_name
        };
        w.eprint(&format!("{}{}", crate::STARTED_LINE, self.judged_from()));
        w.eprint(&format!(
            "gate: VERDICT={} reason={} branch={} repo={} suite={} ran={}{}",
            outcome(vd.status),
            vd.reason,
            self.a.branch,
            repo_name,
            self.s.suite,
            self.s.ran,
            if self.s.policy.is_empty() {
                String::new()
            } else {
                format!(" policy={}", self.s.policy)
            }
        ));
        let withdrawn = self
            .s
            .recording
            .as_ref()
            .is_some_and(|r| r.cause == Some(CertifyCause::Withdrawn));
        if withdrawn {
            // A cached copy would repeat the old run's red and be refused until it expired.
            if let Some(p) = crate::redcache::path(&self.s.verdict_dir, &self.s.key) {
                w.remove(&p);
            }
        } else if !self.s.replayed && crate::redcache::recordable(vd.status, &vd.reason) {
            self.record_red(&vd);
        }
        self.watch_faults(&vd);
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
            let began = w.now();
            w.release_target(
                t,
                vd.status == PASS && self.a.release_bins,
                hands_on_build(&vd),
                self.s.target_cap_mib,
                &self.s.repo_name,
            );
            if self.s.take_on_secs.get().is_some() {
                self.s.hand_on_secs = Some(w.now().saturating_sub(began));
            }
            w.remove(&PathBuf::from(format!("{}.lock.holder", t.display())));
            if self.s.held_lock && vd.status != PASS && w.exists(&t.join(".git")) {
                w.remove_worktree(&self.s.repo, t);
            }
        }
        if self.s.armed {
            let ran = w.now().saturating_sub(self.s.start);
            let outside = self.outside_suffix(w.now().saturating_sub(judged));
            let ts = w.utc();
            let kept = if vd.status == PASS {
                None
            } else {
                crate::telemetry::keep_gate_out(w, &self.s.run, &ts, &self.s.gate_out)
            };
            let slowest_step = self
                .s
                .slowest_step
                .as_ref()
                .map_or(String::new(), |(n, s)| {
                    format!("{}:{s}", n.replace(' ', "_"))
                });
            w.append(
                &self.s.gate_log,
                &format!(
                    "{} {} {} waited={}s ran={}s rc={} {}{}{}{}{}{}{}{}{}{}{} test_clock={}s{}{}{}{outside}\n",
                    w.utc(),
                    self.s.repo_name,
                    self.a.branch,
                    self.s.waited,
                    ran,
                    vd.status,
                    vd.reason,
                    meter_suffix(&self.s.compose, &self.s.phases, self.s.queue_secs),
                    self.s
                        .build_timing
                        .as_ref()
                        .map_or(String::new(), |(b, _)| b.suffix()),
                    self.unit_suffix(),
                    self.deny_suffix(),
                    tools_field(&self.s.tools_from),
                    if slowest_step.is_empty() {
                        String::new()
                    } else {
                        format!(" slowest_step={slowest_step}")
                    },
                    self.s.replay_note,
                    if self.s.waited_ms > 0 {
                        format!(" waited_ms={}", self.s.waited_ms)
                    } else {
                        String::new()
                    },
                    if self.s.build_dir.is_empty() {
                        String::new()
                    } else {
                        let unused = self.s.builder_unused.borrow();
                        let why = match unused.as_str() {
                            "" => String::new(),
                            why => format!(" builder_unused={why}"),
                        };
                        crate::telemetry::build_dir_meter(&self.s.build_dir) + &why
                    },
                    crate::telemetry::GateRun::default()
                        .with_compile(&self.s.compile)
                        .compile_suffix(),
                    self.s.test_secs,
                    kept.as_ref()
                        .map_or(String::new(), |p| format!(" out={}", p.display())),
                    if self.s.reruns.is_empty() {
                        String::new()
                    } else {
                        format!(" reruns={}", self.s.reruns.join(","))
                    },
                    self.s.rebuilt.suffix(),
                ),
            );
            let (red_unit, red_line) = if outcome(vd.status) == "FAIL" && vd.reason == "branch-red"
            {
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
                slowest: self
                    .s
                    .build_timing
                    .as_ref()
                    .map_or(String::new(), |(b, _)| b.slowest_field()),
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
                rebuilt: self.s.rebuilt.suffix().trim_start().to_string(),
                outside: outside
                    .trim_start()
                    .trim_start_matches("outside=")
                    .to_string(),
                ..Default::default()
            }
            .with_compile(&self.s.compile);
            if let Some((_, html)) = self.s.build_timing.as_ref().filter(|(_, h)| !h.is_empty()) {
                crate::telemetry::keep_report(w, &self.s.run, &ts, html);
            }
            crate::telemetry::append(w, &self.s.run, &ts, &run);
            // The branch's own run names its sender ahead of a later base run's.
            let killed_by = self
                .s
                .ran_testenv
                .then(|| {
                    Stopped::in_verdict(&self.s.gate_out).or_else(|| Stopped::in_verdict(&vd.msg))
                })
                .flatten();
            w.publish(&crate::publish::messages(
                &run,
                killed_by.as_ref(),
                self.s.recording.as_ref(),
                &self.s.branch_tree,
                if cancelled { &[] } else { &self.s.red_tests },
                w.stamp(),
            ));
            w.push_metrics(&run);
            self.emit_ops(&run);
            if let Some(y) = w.which("yield.sh") {
                let complaint = if vd.status == PASS {
                    w.yield_sh(
                        &y,
                        &self.s.run,
                        &[
                            "pass",
                            &self.s.repo_name,
                            &self.a.branch,
                            &self.s.branch_tree,
                        ],
                    )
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
                    )
                };
                if !complaint.is_empty() {
                    eprintln!("{complaint}");
                }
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

/// ` tools=<package>:release,<package>:tree(<why>),…` ([`toolkey::Choice::field`]), empty when the trial needed none.
pub fn tools_field(from: &str) -> String {
    match from {
        "" => String::new(),
        f => format!(" tools={f}"),
    }
}

/// The line the trial prints once it has chosen what to run.
pub fn describe(c: &Composition) -> String {
    match c {
        Composition::Suites { why } => format!(
            "gate: composition=suites ({why}) — the repository's gate string, whole"
        ),
        Composition::Fences => {
            "gate: composition=fences — the fences and the build fence, suites off (nothing buildable touched, or gate_mode=fences)".into()
        }
        Composition::Unit { touched, crates, .. } => {
            format!(
                "gate: composition=unit — fences (suites off, no build fence: the build phase is the compile check), then cargo build and test on the host for {} crates: {} (touched: {})",
                crates.len(),
                crates.join(" "),
                touched.join(" ")
            )
        }
    }
}

/// `<n> crates: <crate>:<secs>s …`, the form the composition line uses for its crates.
pub fn left_field(left: &[(String, f64)]) -> String {
    let named: Vec<String> = left.iter().map(|(c, s)| format!("{c}:{s:.1}s")).collect();
    format!("{} crates: {}", left.len(), named.join(" "))
}

/// Whether a phase's wall counts against SPIRA_GATE_DEADLINE (`base-` prefix ignored).
/// Compilation is never charged: a build is ended for stalling, not for taking long.
pub fn charged(name: &str) -> bool {
    !matches!(
        name.strip_prefix("base-").unwrap_or(name),
        "tools" | "fences" | "build" | "gate-build" | "gate-own" | "publish"
    )
}

pub fn last_phase_charged(phases: &[(String, u64)]) -> bool {
    phases.last().is_none_or(|(n, _)| charged(n))
}

const STEPS_ENV: &str = "SPIRA_GATE_STEPS";

/// The step a gate command was in when it was ended, and each step's wall, from its steps file.
fn steps_note(steps: &str, now: u64) -> String {
    let (steps, _) = parse::step_secs(steps, now);
    let Some((last, _)) = steps.last() else {
        return String::new();
    };
    let each: Vec<String> = steps.iter().map(|(n, s)| format!("{n}={s}s")).collect();
    format!(
        "\ngate: ended in step `{last}`; time in each step: {}",
        each.join(", ")
    )
}

/// The command was ended under its clocks only because compiling, or a step under its own limit,
/// used SPIRA_GATE_TIMEOUT up.
fn timeout_spent_compiling(
    phases: &[(String, u64)],
    budget: u64,
    spent: u64,
    deadline: u64,
) -> bool {
    let compiled = phases
        .iter()
        .rev()
        .nth(1)
        .is_some_and(|(n, _)| n.ends_with("gate-build") || n.ends_with("gate-own"));
    compiled && phase_cap_hit(phases, budget).is_none() && spent < deadline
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
    /// Compiling counts against neither.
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
pub fn killed_verdict(
    phases: &[(String, u64)],
    budget: u64,
    deadline: u64,
    ran: u64,
    cmd: &str,
    out: &str,
) -> Verdict {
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
/// The testenv call a gate phase makes: the named suites or the declaration's default
/// tiers, in a share (`(key, keep)`) that a later call continues or finishes.
fn testenv_cmd(
    suites: Option<&str>,
    share: Option<(&str, bool)>,
    deadline: Option<u64>,
    repo: TestenvRepo,
) -> String {
    let deadline = deadline.map_or(String::new(), |d| format!("--deadline {d} "));
    let suites = suites.map_or(String::new(), |l| format!("--suites {l} "));
    let share = share.map_or(String::new(), |(k, keep)| {
        format!("{} {k} ", if keep { "--share-keep" } else { "--share" })
    });
    testenv_call(&format!("{suites}{deadline}{share}"), repo)
}

/// What a check-policy trial names itself in its key, messages and VERDICT line.
const POLICY_TEXT: &str = "policy:";

/// What a testenv-gated trial names itself in its key, messages and VERDICT line.
fn testenv_text(tiers: &[String], build_tier: bool) -> String {
    format!(
        "testenv:{}{}",
        tiers.join(","),
        if build_tier { "+build" } else { "" }
    )
}

/// The call that merges a kept share into the warm cache; it runs no tier and judges nothing.
fn testenv_publish_cmd(share_key: &str, repo: TestenvRepo) -> String {
    testenv_call(&format!("--share-publish {share_key} "), repo)
}

/// How a testenv call names the repository: by its checkout, or, under a check policy, by the
/// registered name the policy is found under.
#[derive(Clone, Copy)]
enum TestenvRepo {
    Checkout,
    Registered,
}

impl TestenvRepo {
    fn of(cmd: &str) -> TestenvRepo {
        if cmd.starts_with(POLICY_TEXT) {
            TestenvRepo::Registered
        } else {
            TestenvRepo::Checkout
        }
    }

    fn word(self) -> &'static str {
        match self {
            TestenvRepo::Checkout => "$SPIRA_GATE_REPO",
            TestenvRepo::Registered => "$SPIRA_GATE_REPO_NAME",
        }
    }
}

fn testenv_call(flags: &str, repo: TestenvRepo) -> String {
    format!(
        "_b=0; \"${{SPIRA_TESTENV_BIN:-testenv}}\" {flags}\"$SPIRA_GATE_BRANCH\" \"{}\" || _b=$?; case \"$_b\" in 2|3|127) exit 75;; *) exit \"$_b\";; esac",
        repo.word()
    )
}

/// The environment with each `bin` of a tree definition pointing at the binary built from
/// `tree` (sp-quu2w), replacing the installed one the context named.
/// Marks a trial that stopped because its tools could not be attributed to its tree.
pub const TOOLS_UNATTRIBUTED: &str = "gate: tools-unattributed";

/// A trial's tools: `pkgs` are the tree's own, built into `dir`, a directory keyed by the tree
/// id they were built from (sp-g9f3t; DESIGN.md "Tools from the active release"), with the build
/// to run first (None when that directory already holds this tree's, or nothing is built); every
/// other `bin` package is the active release's, in `release`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tools {
    pub build: Option<String>,
    pub tree: PathBuf,
    pub dir: PathBuf,
    pub id: String,
    pub pkgs: Vec<String>,
    pub release: PathBuf,
}

impl Tools {
    /// Where the steps find `package`'s binary.
    pub fn path(&self, package: &str) -> PathBuf {
        if self.pkgs.iter().any(|p| p == package) {
            self.dir.join(package)
        } else {
            self.release.join(package)
        }
    }
}

/// The tools of the trial about to run in `tree`, as `choice` assigns them. A release tool must
/// be runnable in the release's `bin`; Err names one that is not, a harness fault, and it is
/// never built from the tree in its place. The tree's tools need the tree to hold `want` (a git
/// tree id). Ok(None) when the definition builds nothing; Err naming the mismatch when the gate
/// tree holds another tree, or its HEAD cannot be read — the caller refuses, never guesses.
/// Under a unit `comp` the build is the build phase's first command with the tree's tools in its
/// selection ([`compose::unit_build_commands`]), so cargo compiles each unit once for both phases.
pub fn tools_for<W: World>(
    w: &W,
    tree: &Path,
    want: &str,
    d: Option<&def::Def>,
    comp: &Composition,
    jobs: u64,
    choice: &toolkey::Choice,
) -> Result<Option<Tools>, String> {
    let Some(d) = d.filter(|d| !d.bins.is_empty()) else {
        return Ok(None);
    };
    let pkgs = choice.tree_pkgs();
    let bin = &choice.release;
    if let Some(p) = d
        .packages()
        .into_iter()
        .find(|p| !pkgs.contains(p) && !w.runnable(&bin.join(p)))
    {
        return Err(format!(
            "{TOOLS_UNATTRIBUTED}: harness fault — the active release's {} lacks {p} (absent or not executable), which the gate steps name; it is not built from the tree in its place",
            bin.display()
        ));
    }
    let mut t = Tools {
        build: None,
        tree: tree.to_path_buf(),
        dir: def::Def::tools_dir(tree, want),
        id: want.to_string(),
        pkgs,
        release: bin.to_path_buf(),
    };
    if t.pkgs.is_empty() {
        return Ok(Some(t));
    }
    let have = w.rev_parse(tree, "HEAD^{tree}").unwrap_or_default();
    if want.is_empty() || have != want {
        return Err(format!(
            "{TOOLS_UNATTRIBUTED}: {} holds tree {}, not {} — its tools would not be the tree's",
            tree.display(),
            if have.is_empty() {
                "<unreadable>"
            } else {
                &have
            },
            if want.is_empty() {
                "<unresolved>"
            } else {
                want
            }
        ));
    }
    if tools_proved(w, &t.dir, want, &t.pkgs).is_ok() {
        w.eprint(&format!(
            "gate: tools for tree {want} reused from {} (built from this tree)",
            t.dir.display()
        ));
        return Ok(Some(t));
    }
    let built = def::Def {
        bins: d
            .bins
            .iter()
            .filter(|b| t.pkgs.contains(&b.package))
            .cloned()
            .collect(),
        ..def::Def::default()
    };
    t.build = match comp {
        Composition::Unit {
            crates,
            test_bins,
            read_check,
            ..
        } => compose::unit_build_commands(
            &compose::built_crates(crates, *read_check),
            test_bins,
            &t.pkgs,
            jobs,
        )
        .into_iter()
        .next()
        .map(|bins| bins + &built.tool_proofs()),
        _ => built.tools_command(jobs),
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
    let Some((file, dir, name)) =
        file.and_then(|f| Some((f, f.parent()?, f.file_name()?.to_str()?)))
    else {
        return Vec::new();
    };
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
fn add_timing<W: World>(
    w: &W,
    report: &Path,
    timing: &mut Option<(crate::buildtiming::Build, String)>,
    built: bool,
) {
    let this = w
        .read(report)
        .and_then(|h| Some((crate::buildtiming::parse(&h)?, h)))
        .filter(|(_, h)| !h.is_empty());
    *timing = match (timing.take().filter(|_| built), this) {
        (Some((a, h)), Some((b, _))) => Some((a.plus(b), h)),
        (a, b) => b.or(a),
    };
}

/// The user bus testenv starts its scope on, named in the trial's clean environment; both
/// variables or neither, since testenv refuses on either one empty.
fn user_bus(ctx: &Ctx) -> Vec<(String, String)> {
    let dir = ctx.var("XDG_RUNTIME_DIR");
    if dir.is_empty() {
        return Vec::new();
    }
    let addr = ctx.var_or("DBUS_SESSION_BUS_ADDRESS", "");
    let addr = if addr.is_empty() {
        format!("unix:path={dir}/bus")
    } else {
        addr.to_string()
    };
    vec![
        ("XDG_RUNTIME_DIR".into(), dir.into()),
        ("DBUS_SESSION_BUS_ADDRESS".into(), addr),
    ]
}

/// Whether the trial's builds compile through sccache.
pub(crate) fn cache_in_force(env: &[(String, String)]) -> bool {
    env.iter()
        .find(|(n, _)| n == "RUSTC_WRAPPER")
        .is_some_and(|(_, w)| !w.is_empty())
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
        let p = t.path(&b.package).to_string_lossy().into_owned();
        env.retain(|(k, _)| k != &b.var);
        env.push((b.var.clone(), p));
        // A tree-built testenv drives the tree's own harness (sp-isom7). It used to find it
        // by walking up from its own executable, which now resolves into the tmpfs build root
        // (sp-z61hj) — so the gate names it: the harness of the tree's testenv is the tree.
        if b.package == "testenv" {
            env.retain(|(k, _)| k != "SPIRA_TESTENV_HARNESS");
            env.push((
                "SPIRA_TESTENV_HARNESS".into(),
                t.tree.to_string_lossy().into_owned(),
            ));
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
    prefix: &str,
    fences: Option<&crate::fencecache::Key>,
    mark: &mut dyn FnMut(GateState, &str),
    timing: &mut Option<(crate::buildtiming::Build, String)>,
    compile: &mut crate::compile_meter::Compile,
    unit: &mut Option<spira_config::unit_tier::UnitTimings>,
    unreported: &mut bool,
    vanished: &mut Vec<String>,
    build_phase: Option<bool>,
    tested: &mut dyn FnMut(&str),
    rebuilt: &mut crate::rebuilt::Rebuilt,
    left_to_round: &mut Vec<(String, f64)>,
) -> (i32, String, Vec<(String, u64)>) {
    vanished.clear();
    let first_state = if comp.suites_off() {
        GateState::Fences
    } else {
        GateState::Trial
    };
    let budget = key::digits(timeout);
    let start = w.now();
    let outer = || {
        let left = budget.map(|b| b.saturating_sub(w.now().saturating_sub(start)).max(1));
        left.map_or(timeout.to_string(), |r| r.to_string())
    };
    // What a charged phase may run for, compiles aside.
    let clock = |name: &str, spent: u64| {
        let left = limits.deadline.saturating_sub(spent).max(1);
        phase_cap(name, limits.budget).map_or(left, |c| c.min(left))
    };
    let unit_comp = matches!(comp, Composition::Unit { .. });
    let go = |name: &str, env: &[(String, String)], cmd: &str, spent: &mut u64| {
        let t = w.now();
        let (rc, out) = if charged(name) {
            let cut = clock(name, *spent);
            w.run_clocked(tree, env, &outer(), cut, limits.stall, cmd)
        } else {
            w.run_build(tree, env, &outer(), limits.stall, cmd)
        };
        let wall = w.now().saturating_sub(t);
        let compile = match name {
            "test" if unit_comp => parse::test_compile_secs(&out, wall),
            "gate" => parse::step_compile_secs(&out, wall),
            _ => 0,
        };
        if charged(name) {
            *spent += wall.saturating_sub(compile + parse::step_own_secs(&out, wall));
        }
        (rc, out, wall)
    };
    let verbose = |env: &[(String, String)]| {
        let mut e = env.to_vec();
        let (k, v) = crate::rebuilt::VERBOSE;
        e.push((k.to_string(), v.to_string()));
        e
    };
    let mut phases = Vec::new();
    let metered_unit = prefix.is_empty() && matches!(comp, Composition::Unit { .. });
    let report = tree.join(crate::buildtiming::REPORT);
    // Whether `timing` and `built_secs` already hold a build of this trial.
    let mut built = false;
    let mut built_secs = 0;
    // THE TOOLS PHASE (sp-quu2w): the binaries the steps call, built from the tree under
    // test, before any step runs. A tree whose tools do not build is judged like any red.
    // Built into the shared target/, then installed into the directory keyed by the tree id
    // (sp-g9f3t), and — built or reused — proved before any step reads it.
    if let Some(tl) = tools.filter(|t| !t.pkgs.is_empty()) {
        mark(first_state, "tools");
        if let Some(t) = &tl.build {
            // A unit trial's tools build is its bins build: the compile is timed here.
            let timed = prefix.is_empty() && matches!(comp, Composition::Unit { .. });
            if timed {
                w.remove(&report);
            }
            let asked = rebuilt.on().then(|| verbose(env));
            let ((rc, mut out, wall), read) =
                crate::compile_meter::metered(w, metered_unit, tree, || {
                    go("tools", asked.as_deref().unwrap_or(env), t, test_secs)
                });
            if asked.is_some() {
                out = rebuilt.phase(format!("{prefix}tools"), wall, &out);
            }
            phases.push((format!("{prefix}tools"), wall));
            if metered_unit {
                compile.add_tools(read);
            }
            if timed {
                add_timing(w, &report, timing, built);
                built = true;
                built_secs = wall;
            }
            if rc != 0 || w.signalled() {
                return (
                    rc,
                    format!("{out}\ngate: phase 'tools' failed (exit {rc}): {t}"),
                    phases,
                );
            }
            if let Err(e) = w.install_tools(&tl.tree, &tl.pkgs, &tl.dir, &tl.id) {
                return (
                    NOVERDICT,
                    format!("{out}\n{TOOLS_UNATTRIBUTED}: {e}"),
                    phases,
                );
            }
        }
        if let Err(e) = tools_proved(w, &tl.dir, &tl.id, &tl.pkgs) {
            return (NOVERDICT, e, phases);
        }
    }
    let deny_env;
    let env = {
        let file = tree.join(compose::DENY_LIST);
        if let (Some(dir), Some(name)) = (file.parent(), file.file_name().and_then(|n| n.to_str()))
        {
            w.mkdir_p(dir);
            w.write_atomic(dir, name, &limits.deny_text);
        }
        let mut e = env.to_vec();
        e.retain(|(k, _)| k != spira_config::unit_tier::DENY_LIST_ENV);
        e.push((
            spira_config::unit_tier::DENY_LIST_ENV.to_string(),
            file.to_string_lossy().into_owned(),
        ));
        deny_env = e;
        &deny_env[..]
    };
    let first = if comp.suites_off() { "fences" } else { "gate" };
    mark(
        first_state,
        if comp.suites_off() {
            "fences"
        } else {
            "the gate command: fences and suites"
        },
    );
    // A unit composition builds once (sp-aprxm): its build phase, not the build fence.
    let (cmd, _) = compose::gate_string(comp, cmd);
    let mut fences_rc = 0;
    let proved = fences.filter(|_| comp.suites_off()).and_then(|k| {
        w.read(&k.path)
            .and_then(|e| crate::fencecache::fresh(&e, &k.harness, &cmd, &k.deny))
            .filter(|o| still_answers(w, tree, env, gate_input::declared(o).into_iter().map(Some)))
    });
    let declared = build_phase.is_some();
    let share_key: String = tree.file_name().map_or("gate".into(), |n| {
        n.to_string_lossy()
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                    c
                } else {
                    '_'
                }
            })
            .collect()
    });
    let repo_arg = TestenvRepo::of(&cmd);
    let cmd = if declared {
        let repo = env
            .iter()
            .find(|(k, _)| k == "SPIRA_GATE_REPO_NAME")
            .map_or("the repository", |(_, v)| v.as_str());
        w.eprint(&format!("gate: {repo} declares its tiers in {}: the gate phase runs testenv's default tiers, not the repo-map gate column", own::DECL));
        testenv_cmd(
            None,
            prefix.is_empty().then_some((share_key.as_str(), true)),
            Some(limits.budget),
            repo_arg,
        )
    } else {
        cmd
    };
    let cmd = cmd.as_str();
    if prefix.is_empty() && build_phase == Some(true) {
        let build_cmd = testenv_cmd(Some("build"), Some((&share_key, true)), None, repo_arg);
        let ((rc, out, wall), read) = crate::compile_meter::metered(w, metered_unit, tree, || {
            go("build", env, &build_cmd, test_secs)
        });
        if metered_unit {
            compile.add_build(read, "", None);
        }
        phases.push(("build".to_string(), wall));
        if rc != 0 || w.signalled() {
            return (
                rc,
                format!("{out}\ngate: phase 'build' failed (exit {rc}): {build_cmd}"),
                phases,
            );
        }
    }
    let mut out = match proved {
        Some(o) => {
            w.eprint(&format!(
                "gate: fences reused from a proved run of this tree ({})",
                fences.map_or(String::new(), |k| k.path.display().to_string())
            ));
            o
        }
        None => {
            let steps_file = env
                .iter()
                .find(|(k, v)| k == STEPS_ENV && !v.is_empty())
                .map(|(_, v)| PathBuf::from(v));
            // The base trial's command writes to the branch's file.
            if let Some((dir, name)) = steps_file
                .as_deref()
                .filter(|f| w.read(f).is_some_and(|t| !t.is_empty()))
                .and_then(|f| Some((f.parent()?, f.file_name()?.to_str()?)))
            {
                w.write_atomic(dir, name, "");
            }
            let (rc, mut out, wall) = go(first, env, cmd, test_secs);
            let compile = if first == "gate" {
                parse::step_compile_secs(&out, wall)
            } else {
                0
            };
            if compile > 0 {
                phases.push((format!("{prefix}{first}-build"), compile));
            }
            let own = if first == "gate" {
                parse::step_own_secs(&out, wall)
            } else {
                0
            };
            if own > 0 {
                phases.push((format!("{prefix}{first}-own"), own));
            }
            phases.push((
                format!("{prefix}{first}"),
                wall.saturating_sub(compile + own),
            ));
            rebuilt.fences(prefix, &out);
            if rc == 124 || stall::is_stall(rc, &out) {
                if let Some(text) = steps_file.and_then(|f| w.read(&f)) {
                    out.push_str(&steps_note(&text, w.now()));
                }
            }
            if w.signalled()
                || rc == 124
                || rc == NOVERDICT
                || stall::is_stall(rc, &out)
                || (rc != 0 && !matches!(comp, Composition::Unit { .. }))
            {
                return (rc, out, phases);
            }
            if declared && prefix.is_empty() && rc == 0 {
                let (_, publish_out, wall) = go(
                    "publish",
                    env,
                    &testenv_publish_cmd(&share_key, repo_arg),
                    test_secs,
                );
                phases.push(("publish".to_string(), wall));
                w.eprint(&format!(
                    "gate: warm cache publish (not a verdict) took {wall}s\n{}",
                    parse::tail_bytes(&publish_out, 2000)
                ));
                if w.signalled() {
                    return (NOVERDICT, out, phases);
                }
            }
            fences_rc = rc;
            if let Some(k) =
                fences.filter(|k| fences_rc == 0 && comp.suites_off() && !k.harness.is_empty())
            {
                if fence::silent(&fence::expected(cmd), &out).is_empty() {
                    if let (Some(dir), Some(name)) =
                        (k.path.parent(), k.path.file_name().and_then(|n| n.to_str()))
                    {
                        w.mkdir_p(dir);
                        w.write_atomic(
                            dir,
                            name,
                            &crate::fencecache::render(&k.harness, cmd, &k.deny, &out),
                        );
                    }
                }
            }
            out
        }
    };
    let mut steps: Vec<(&str, String)> = match comp {
        Composition::Unit {
            crates,
            targets,
            test_bins,
            read_check,
            ..
        } => {
            let [_, test] = compose::unit_commands_with(
                crates,
                test_bins,
                *targets,
                *read_check,
                jobs,
                &limits.deny,
            );
            let tree_tools = tools.map_or(&[][..], |t| &t.pkgs);
            compose::unit_build_commands(
                &compose::built_crates(crates, *read_check),
                test_bins,
                tree_tools,
                jobs,
            )
            .into_iter()
            .map(|c| ("build", c))
            .chain([test])
            .collect()
        }
        _ => Vec::new(),
    };
    while !steps.is_empty() {
        let (name, c) = steps.remove(0);
        let out_of_time = budget.is_some_and(|b| w.now().saturating_sub(start) >= b);
        if out_of_time || (charged(name) && *test_secs >= limits.deadline) {
            out.push_str(&format!(
                "\ngate: {} spent before the {name} phase",
                if out_of_time {
                    format!("SPIRA_GATE_TIMEOUT ({timeout}s)")
                } else {
                    format!("SPIRA_GATE_DEADLINE ({}s)", limits.deadline)
                }
            ));
            phases.push((format!("{prefix}{name}"), 0));
            return (124, out, phases);
        }
        let unit_test =
            name == "test" && prefix.is_empty() && matches!(comp, Composition::Unit { .. });
        if unit_test {
            *vanished = w.absent_bins(tree, &limits.test_bin_files);
            if !vanished.is_empty() {
                return (NOVERDICT, out, phases);
            }
        }
        mark(GateState::Trial, name);
        if name == "test" {
            let file = tree.join(compose::NEXTEST_CONFIG);
            if let (Some(dir), Some(name)) =
                (file.parent(), file.file_name().and_then(|n| n.to_str()))
            {
                w.mkdir_p(dir);
                w.write_atomic(
                    dir,
                    name,
                    &spira_config::unit_tier::nextest_config(
                        limits.unit_deadline,
                        limits.integration_deadline,
                        &limits.deny,
                        "debug",
                    ),
                );
            }
        }
        let hermetic;
        let step_env = if name == "test" {
            hermetic = compose::test_phase_env(env, jobs);
            &hermetic[..]
        } else {
            env
        };
        let asked = (name == "build" && rebuilt.on()).then(|| verbose(step_env));
        let timed = name == "build" && prefix.is_empty();
        if timed {
            w.remove(&report);
        }
        let mark = (timed && metered_unit)
            .then(|| w.build_mark(tree))
            .flatten();
        let (ran, read) = crate::compile_meter::metered(w, timed && metered_unit, tree, || {
            go(name, asked.as_deref().unwrap_or(step_env), &c, test_secs)
        });
        if timed && metered_unit {
            let listed = if c.contains("--no-run") { &ran.1 } else { "" };
            let reused = mark.and_then(|m| {
                w.written_before(tree, &crate::compile_meter::executables(listed), m)
            });
            compile.add_build(read, listed, reused);
        }
        let (mut r, mut o, wall) = ran;
        let cut = unit_test && r == 124 && budget.is_none_or(|b| limits.deadline <= b);
        let seen = if cut {
            spira_config::unit_tier::results(&o)
        } else {
            Vec::new()
        };
        let yielded = !seen.is_empty();
        if let (
            true,
            Composition::Unit {
                crates, read_check, ..
            },
        ) = (yielded, comp)
        {
            let red = seen.iter().any(|t| {
                matches!(
                    t.outcome,
                    spira_otel::testresult::Outcome::Fail
                        | spira_otel::testresult::Outcome::Timeout
                )
            });
            *left_to_round = compose::built_crates(crates, *read_check)
                .into_iter()
                .map(|c| {
                    let secs = seen
                        .iter()
                        .filter(|t| t.crate_name() == c)
                        .fold(0.0, |a, t| a + t.secs);
                    (c, secs)
                })
                .collect();
            left_to_round.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            r = i32::from(red);
            o.push_str(&format!(
                "\ngate: deadline — the test phase reached SPIRA_GATE_DEADLINE ({}s) and answers on the {} tests that finished; no crate's tests are known complete, so {} left to the round",
                limits.deadline,
                seen.len(),
                left_field(left_to_round)
            ));
        }
        if asked.is_some() {
            o = rebuilt.phase(format!("{prefix}{name}"), wall, &o);
        }
        let mut test_compile = String::new();
        if unit_test {
            (test_compile, o) = crate::rebuilt::test_output(&o);
        }
        let split =
            if name == "test" && prefix.is_empty() && matches!(comp, Composition::Unit { .. }) {
                parse::test_split(&o, wall)
            } else {
                None
            };
        let compiled = if unit_test {
            parse::test_build_secs(&o, wall)
        } else {
            0
        };
        match split {
            Some(parts) => phases.extend(parts),
            None if compiled > 0 => {
                phases.push(("test-build".into(), compiled));
                phases.push((format!("{prefix}{name}"), wall - compiled));
            }
            None => phases.push((format!("{prefix}{name}"), wall)),
        }
        if unit_test {
            let walls = phases.iter().map(|(n, s)| (n.as_str(), *s));
            if let Some(secs) = parse::recompiled_secs(walls) {
                rebuilt.test(secs, &test_compile);
            }
        }
        if name == "test" && prefix.is_empty() && matches!(comp, Composition::Unit { .. }) {
            let t = spira_config::unit_tier::timings(&o);
            let ran_nextest =
                matches!(comp, Composition::Unit { targets, .. } if targets.lib || targets.bin);
            *unreported =
                ran_nextest && !yielded && r != 0 && r != 124 && r != NOVERDICT && !t.summarized;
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
            if let (
                Composition::Unit {
                    crates, read_check, ..
                },
                "test",
            ) = (comp, name)
            {
                let crates = &compose::built_crates(crates, *read_check);
                let mut reruns = parse::cargo_reruns(&o);
                if reruns.is_empty() {
                    let failed = parse::failed_tests(&o);
                    let packages = compose::unit_packages(crates);
                    reruns.push(if failed.is_empty() {
                        packages
                    } else {
                        format!("{packages} -- {}", failed.join(" "))
                    });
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
                w.note_built(tree);
            }
        }
        if w.signalled() {
            return (r, out, phases);
        }
    }
    (fences_rc, out, phases)
}

/// The two variables every fence reads: the commit it judges and the ref it is judged against.
pub fn fence_env<'a>(branch: &'a str, base: &'a str) -> [(&'static str, &'a str); 2] {
    [("SPIRA_GATE_BRANCH", branch), ("SPIRA_GATE_BASE", base)]
}

/// `gate --definition [--json] [repo-name]` (sp-quu2w): the gate command the landing ref's tree
/// defines for the repository — its `gate.steps`, composed; or its repo-map column when the
/// landing ref never carried one. The one reader of a repository's gate outside a trial
/// (doctor.sh's compile-check check), so the resolution lives here and nowhere else.
pub fn definition<W: World>(w: &W, repo: Option<&str>) -> Result<String, String> {
    definition_answer(w, repo).map(|a| a.command)
}

/// `definition`, typed: `gate --definition --json`.
pub fn definition_answer<W: World>(w: &W, repo: Option<&str>) -> Result<DefinitionAnswer, String> {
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
    if w.check_policy(&name)?.is_some() {
        return Ok(DefinitionAnswer {
            land: ctx.land.clone(),
            source: DefinitionSource::Policy,
            command: testenv_cmd(None, None, None, TestenvRepo::Registered),
            build_tier: false,
        });
    }
    let blob = w.show_blob(&root, &base, def::PATH);
    let local = ctx.land == spira_config::gate_source::QUEUE_LOCAL;
    let decl = local
        .then(|| {
            w.show_blob(&root, &base, own::DECL)
                .map(|b| String::from_utf8_lossy(&b).into_owned())
        })
        .flatten();
    let side = def::Side {
        steps: blob.as_deref(),
        declaration: decl.as_deref(),
        containerfile: local && w.ls_tree_has(&root, &base, own::HARNESS_IMAGE),
    };
    let answer = |source, command: String, build_tier| DefinitionAnswer {
        land: ctx.land.clone(),
        source,
        command,
        build_tier,
    };
    match def::resolve_base(side, &ctx.land, &ctx.gate_cmd)? {
        Resolved::Tree(d) => Ok(answer(DefinitionSource::Tree, d.command(), false)),
        Resolved::Column(c) => Ok(answer(DefinitionSource::Column, c, false)),
        Resolved::Testenv { build_tier, .. } => Ok(answer(
            DefinitionSource::Testenv,
            testenv_cmd(None, None, None, TestenvRepo::Checkout),
            build_tier,
        )),
        Resolved::Refused { why, .. } => Err(why),
    }
}

/// Adds the inputs `out` declares to those a kept verdict of this run records.
fn note_inputs(inputs: &mut Vec<String>, out: &str) {
    for fields in gate_input::declared(out).iter().map(Input::fields) {
        if !inputs.contains(&fields) {
            inputs.push(fields);
        }
    }
}

/// An input that did not parse, or whose command cannot be run now, does not hold.
fn still_answers<W: World>(
    w: &W,
    dir: &Path,
    env: &[(String, String)],
    mut inputs: impl Iterator<Item = Option<Input>>,
) -> bool {
    inputs.all(|i| i.is_some_and(|i| w.probe(dir, env, &i.argv).is_some_and(|a| i.matches(&a))))
}

fn replay_exits(bead: &str, base: &str, tip: &str) -> String {
    let bead = if bead.is_empty() { "<bead>" } else { bead };
    format!("gate: judged again when {base} moves (the key carries the merged tree), when something outside the tree that it judged from changes, or once the red is absolved: queue absolve {bead} --by concierge --reason … --evidence … --evidence-tip {tip}\n")
}

/// The cargo jobs the gate's caller handed it.
fn handed_jobs(ctx: &Ctx) -> Result<u64, String> {
    use spira_config::shares::{handed, JOBS_ENV};
    handed(JOBS_ENV, Some(ctx.var(JOBS_ENV))).map(u64::from)
}
