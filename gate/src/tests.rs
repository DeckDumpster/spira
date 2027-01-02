//! The decision logic driven through a recording fake of every boundary (DESIGN.md "Boundaries").

use crate::compose::Changed;
use crate::engine::{
    hands_on_build, Args, Trial, Verdict, BASEFAIL, FAIL, HOST_LINE, NOVERDICT, PASS,
};
use crate::fencecache;
use crate::key;
use crate::ports::{
    Call, Conflict, Ctx, FlipAsk, FlipCall, FlipJudged, JudgeAsk, Judged, Merge, Side, World,
};
use rebase_stale::merge_into::{FileProof, Outcome, Resolved};
use rebase_stale::resolve::ConflictFile;
use spira_config::GateMode;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

const REPO: &str = "r/spira";
const RUN: &str = "run";
mod recording_trials;

const BASE: &str = "local/main";
const BR: &str = "spira/sp-a";
const MERGE_SHA: &str = "m3rg3";

type UnitRuns = HashMap<(String, &'static str), (i32, String)>;
/// (bead, tip, changed files, output) of each `lc_failure`.
type KeptLogs = (Vec<String>, Vec<(String, Vec<u8>)>);
type Recorded = (String, String, Vec<String>, String);
/// (bead, others' (bead, digest, paths), deadline, (side, answer) of each rerun called) of one judge ask.
type JudgeSeen = (
    String,
    Vec<(String, String, Vec<String>)>,
    u64,
    Vec<(Side, String)>,
);

/// What the gate judge was handed for one flipped test, and the answers of the reruns it called.
struct FlipSeen {
    test: String,
    first_output: String,
    rerun_output: String,
    diff: String,
    history: String,
    deadline_secs: u64,
    reruns: Vec<(Side, String)>,
}

struct Fake {
    /// What a probed outside input answers, by its command; absent is one that cannot be run.
    answers: RefCell<HashMap<String, String>>,
    ctx: RefCell<Result<Ctx, String>>,
    readable: RefCell<HashSet<PathBuf>>,
    files: RefCell<HashMap<PathBuf, String>>,
    diff: RefCell<Result<String, String>>,
    merge: RefCell<Merge>,
    resolve: RefCell<Result<Outcome, String>>,
    ancestor: Cell<bool>,
    blobs: RefCell<HashMap<String, Vec<u8>>>,
    /// Files present but with no execute bit.
    not_exec: RefCell<HashSet<PathBuf>>,
    bash_n_bad: RefCell<HashSet<Vec<u8>>>,
    beads: RefCell<String>,
    skew: Cell<i32>,
    cite: Cell<i32>,
    admission_free: Cell<bool>,
    admission_who: RefCell<Vec<String>>,
    lock_free: Cell<bool>,
    reset_fails: Cell<bool>,
    reset_cleared: Cell<usize>,
    live_dirs: RefCell<HashSet<PathBuf>>,
    reset_log: RefCell<Vec<PathBuf>>,
    removed_dirs: RefCell<Vec<PathBuf>>,
    /// The lock is held for this many `tree_lock_try` calls, then free.
    lock_busy_tries: Cell<u32>,
    lock_open: Cell<bool>,
    locks_opened: RefCell<Vec<PathBuf>>,
    checkout_err: RefCell<Option<String>>,
    worktree: Cell<bool>,
    /// (status, output) by the SPIRA_GATE_BRANCH the trial ran with.
    runs: RefCell<HashMap<String, (i32, String)>>,
    ran: RefCell<Vec<Vec<(String, String)>>>,
    checkouts: RefCell<Vec<String>>,
    written: RefCell<Vec<(PathBuf, String)>>,
    deny_written: RefCell<Vec<(PathBuf, String)>>,
    unit_config: RefCell<Vec<(PathBuf, String)>>,
    deny: RefCell<Result<String, String>>,
    deny_calls: Cell<u32>,
    appended: RefCell<Vec<String>>,
    harness: Cell<&'static str>,
    /// run/tsd rows (telemetry.rs), kept apart from the gate.log meter.
    tsd: RefCell<Vec<String>>,
    yields: RefCell<Vec<Vec<String>>>,
    lc: RefCell<Vec<Vec<String>>>,
    failures: RefCell<Vec<Recorded>>,
    digests: RefCell<Vec<String>>,
    kept_logs: RefCell<Vec<KeptLogs>>,
    prior_failures: RefCell<Result<Vec<(String, String)>, String>>,
    flips: RefCell<Vec<(String, String)>>,
    flips_body: RefCell<Vec<String>>,
    flip_answer: RefCell<Result<(), String>>,
    /// What the gate judge answers; the default is no verdict.
    judge: RefCell<Result<Judged, String>>,
    /// Each ask the judge got: (bead, others' (bead, digest, paths), deadline, reruns it called with their answers).
    judge_asks: RefCell<Vec<JudgeSeen>>,
    /// What the judge answers for a test the rerun cleared; the default is no verdict.
    flip_judge: RefCell<Result<FlipJudged, String>>,
    flip_asks: RefCell<Vec<FlipSeen>>,
    /// Rulings by test name, ahead of `flip_judge`.
    flip_judge_for: RefCell<Vec<(String, Result<FlipJudged, String>)>>,
    judge_calls_on_flip: RefCell<Vec<Side>>,
    /// The rerun calls the judge makes when asked.
    judge_calls: RefCell<Vec<Side>>,
    /// What a judge session takes beyond the reruns it asks for.
    judge_thinks: Cell<u64>,
    lc_denies: RefCell<Vec<String>>,
    /// (repo, test, title, body) of each fix bead filed for a flip the gate proved.
    fix_beads: RefCell<Vec<(String, String, String, String)>>,
    /// The item in whose gate each fix bead's test flipped.
    fix_origins: RefCell<Vec<String>>,
    /// (test, bead, reason) of each registry row written for such a flip.
    registry_rows: RefCell<Vec<(String, String, String)>>,
    /// Why filing a fix bead, or writing its row, is refused.
    fix_refused: RefCell<Option<String>>,
    records: crate::flip::MemoryRecords,
    row_refused: RefCell<Option<String>>,
    prior_since: RefCell<Vec<i64>>,
    gate_starts: RefCell<Vec<String>>,
    /// The `build-dir` fact the bead's builder left, and why leasing it fails (when it does).
    build_dir_fact: RefCell<Option<(String, PathBuf)>>,
    builder_unusable: RefCell<Option<crate::telemetry::BuilderMiss>>,
    pool_miss: Cell<crate::telemetry::PoolMiss>,
    /// The line a gate's own warm directory adds, when one was adopted.
    warm_line: RefCell<Option<String>>,
    builders: RefCell<Vec<Option<crate::ports::Builder>>>,
    /// The lifecycle the world's certify and row-read calls reach; none answers each certify as applied.
    lifecycle: RefCell<Option<crate::lc_fixture::LcFixture>>,
    removed_trees: Cell<u32>,
    /// Every (profile directory, seconds) `note_first_build` was handed.
    first_builds: RefCell<Vec<(PathBuf, u64)>>,
    built_notes: Cell<usize>,
    err: RefCell<Vec<String>>,
    clock: Cell<u64>,
    signal: Cell<bool>,
    /// Every message the trial handed the publish port.
    published: RefCell<Vec<(String, serde_json::Value)>>,
    publish_discards: Cell<bool>,
    // ---- composition (sp-2ghui)
    mode: RefCell<Result<GateMode, String>>,
    policy: RefCell<Result<Option<spira_config::check_policy::CheckPolicy>, String>>,
    touched: RefCell<Result<Vec<Changed>, String>>,
    /// `cargo metadata` JSON by the revision the tree holds (the last checkout).
    metadata: RefCell<HashMap<String, Result<String, String>>>,
    metadata_reads: Cell<usize>,
    /// What each member's integration tests call, by member name.
    /// (status, output) of a unit phase by (tree revision, the phase's first word after
    /// `cargo build …` is the build, `cargo test …` the tests.
    unit_runs: RefCell<UnitRuns>,
    /// What a tree's `target/cargo-timings/cargo-timing.html` reads as.
    timing_report: RefCell<Option<String>>,
    /// Reports answered one per read, in order, ahead of `timing_report`.
    timing_reports: RefCell<std::collections::VecDeque<String>>,
    /// A report an earlier trial left in the tree: read until something removes it.
    stale_report: RefCell<Option<String>>,
    /// Every command run_gate was handed, in order.
    cmds: RefCell<Vec<String>>,
    /// Seconds each run_gate advances the clock by, per command kind.
    phase_secs: Cell<u64>,
    /// The cumulative bytes written and build-directory sizes the gate reads, in order; unread once empty.
    writes: RefCell<std::collections::VecDeque<u64>>,
    dir_sizes: RefCell<std::collections::VecDeque<u64>>,
    /// How many listed test binaries a build left unwritten.
    reused: std::cell::Cell<u64>,
    /// Every trial `push_metrics` was handed.
    pushed_runs: RefCell<Vec<crate::telemetry::GateRun>>,
    /// The cgroup readings `cgroup_mark` hands out, in order.
    marks: RefCell<std::collections::VecDeque<spira_otel::cgroup::Mark>>,
    ops: RefCell<Vec<spira_otel::ops::Op>>,
    otlp_endpoint: RefCell<String>,
    ls_tree_inputs: RefCell<String>,
    repo_build_secs: Cell<Option<u64>>,
    publish_run: Cell<(i32, u64)>,
    repo_build_result: RefCell<Option<(i32, String)>>,
    /// What the gate command writes to `SPIRA_GATE_STEPS`, as (offset from the phase's start, name) lines.
    steps_written: RefCell<Vec<(u64, String)>>,
    /// What testenv records to `SPIRA_TESTENV_TIER_EVENTS` for the trial of a branch key, as run.events text.
    tier_events: RefCell<HashMap<String, String>>,
    empty_temp_files: Cell<usize>,
    /// Every file `remove` was handed.
    removed: RefCell<Vec<PathBuf>>,
    /// The gate outputs kept beside the run record.
    kept_outs: RefCell<Vec<(PathBuf, String)>>,
    /// (seconds, a compiler line every n seconds, until this second; 0 = silent) a build phase takes.
    build_script: Cell<Option<(u64, u64, u64)>>,
    /// (seconds compiling, seconds of checks) the gate command takes.
    step_compile: Cell<Option<(u64, u64)>>,
    /// Seconds of `step_compile`'s command that a step spends under its own limit.
    step_own: Cell<u64>,
    // ---- per-suite base judgement (sp-hh5h0)
    /// What `<landing ref>^{commit}` resolves to on each successive read; the last repeats.
    /// Empty: the ref is its own commit (the name).
    landref_tips: RefCell<Vec<String>>,
    /// Suites the base does not have (`ls_tree_has spira/<suite>` is false).
    base_lacks: RefCell<HashSet<String>>,
    covered_runs: RefCell<HashMap<String, (i32, String)>>,
    // ---- positive controls (sp-ufbkh)
    /// Fences that exit 0 without their `fence: <name> checked` line. Every other fence the
    /// gate string names prints `checked 1` when the string exits 0, as a real one does.
    silent_fences: RefCell<HashSet<String>>,
    /// Step word (script path or tool word) -> the fence names that step prints.
    fence_prints: RefCell<Vec<(String, Vec<String>)>>,
    /// The tree each gate-string run happened in.
    trees: RefCell<Vec<PathBuf>>,
    // ---- the tree owns its gate (sp-quu2w)
    /// `<rev>:<path>` a revision does not carry (`ls_tree_has` is false for it).
    gone: RefCell<HashSet<String>>,
    // ---- tools keyed by the tree (sp-g9f3t)
    /// (status, output) a gate-string run returns when its SPIRA_LINT_BIN is this path —
    /// a binary that would answer differently from the one built from the tree under test.
    lint_by_bin: RefCell<HashMap<String, (i32, String)>>,
    /// What the gate tree's `HEAD^{tree}` reads instead of the last checkout's tree.
    tree_drift: RefCell<Option<String>>,
    /// Apply `tree_drift` only once this many checkouts have happened (0 = always).
    drift_after_checkouts: Cell<usize>,
    /// Every install_tools call: (dir, tree id). An Err to return instead, when set.
    installs: RefCell<Vec<(PathBuf, String)>>,
    install_err: RefCell<Option<String>>,
    /// `<rev>:<path>` object ids rev_parse answers (absent: the default answer).
    objects: RefCell<HashMap<String, String>>,
    round_merge: RefCell<Option<Vec<String>>>,
    /// Every run_gate call: (command, the timeout it was given).
    timeouts: RefCell<Vec<(String, String)>>,
    /// The (timeout, deadline) the engine handed each unit test phase.
    test_phases: RefCell<Vec<(String, u64)>>,
    /// The `want` every checkout was asked to prove.
    checkout_wants: RefCell<Vec<String>>,
    // ---- build IO (sp-z61hj)
    /// What build_wrapper answers; the (path, setting) it was asked with.
    wrapper: RefCell<Result<spira_config::build::Wrapper, String>>,
    wrapper_asked: RefCell<Vec<(String, String)>>,
    /// What target_on_tmpfs answers; the trees it was asked for.
    target_err: RefCell<Option<String>>,
    /// The real move deletes a pre-tmpfs `target/tree-tools` from the disk; set to model it.
    target_clears_tools: Cell<bool>,
    /// Another process removed the tree's build output after it was built.
    target_swept: Cell<bool>,
    /// What `absent_bins` answers on each call, in order; empty once exhausted.
    absent_bins: RefCell<std::collections::VecDeque<Vec<String>>>,
    targets: RefCell<Vec<PathBuf>>,
    target_repos: RefCell<Vec<String>>,
    target_roots: RefCell<Vec<String>>,
    released: RefCell<Vec<(PathBuf, bool)>>,
    hand_on: RefCell<Vec<bool>>,
    release_caps: RefCell<Vec<u64>>,
    /// Seconds preparing the build directory, and releasing it, advance the clock by.
    target_secs: Cell<(u64, u64)>,
    prebuild_wait: Cell<u64>,
    /// What `prebuild_claim` answers, and what taking the round's build does.
    claim: RefCell<Option<String>>,
    round_build: RefCell<Result<(), String>>,
    round_asked: RefCell<Vec<(String, String)>>,
    /// `<BASE>^{tree}` answers this instead of the default `tree-of-<BASE>`, for a test that needs a
    /// real-looking tree id.
    base_tree_override: RefCell<Option<String>>,
    // ---- admission (sp-q20wb)
    /// What `certify_par_live` answers once `certify_par_live_after` calls have passed;
    /// None (the default, immediately) falls back to `Ctx`'s frozen `SPIRA_CERTIFY_PAR`,
    /// exactly as every test not about the live re-read expects.
    certify_par_live: Cell<Option<u64>>,
    /// Calls to `certify_par_live` before it stops answering None and starts answering
    /// `certify_par_live` — the fixture for "the file is edited while a gate already waits."
    certify_par_live_after: Cell<u32>,
    /// `admission_try` fails this many times (across every slot tried) before it answers
    /// `admission_free` — a countdown, so a test can make the wait last some real ticks
    /// before the slot is granted, rather than either instantly free or never free.
    admission_free_after: Cell<u32>,
    /// When set, only this exact slot number is ever free — every other slot always
    /// reports busy, regardless of `admission_free`/`admission_free_after`.
    admission_only_slot_free: Cell<Option<u64>>,
    // ---- the gate machine
    /// Every save of the run's record, in order.
    machine: RefCell<Vec<crate::machine::Run>>,
    /// The refusal `machine_save` answers.
    machine_err: RefCell<Option<String>>,
    /// A cancel request appears once the record holds this many events.
    cancel_at: Cell<Option<usize>>,
    /// The cancel request is one a round taking the host made.
    cancel_for_host_round: Cell<bool>,
    /// A `gate cancel` lands while a test phase runs, cutting it.
    cancel_during_tests: Cell<bool>,
}

fn ctx() -> Ctx {
    let mut vars = HashMap::new();
    for (k, v) in [
        ("SPIRA_REPO_MAP", "cfg/repo-map"),
        ("SPIRA_RUN", RUN),
        ("SPIRA_VERDICT_TTL", "86400"),
        ("SPIRA_CERTIFY_PAR", "2"),
        ("CARGO_BUILD_JOBS", "8"),
        ("TESTENV_SUITES_AT_ONCE", "3"),
        ("HOME", "fixture-home"),
        ("SPIRA_RELEASE", "rel"),
        // The box's own tool tail (sp-c7b85) — cargo, for the tree builds a gate step runs.
        ("SPIRA_PATH", "box/.cargo/bin"),
        ("SPIRA_GATE_TIMEOUT", "2700"),
        ("SPIRA_GATE_BUDGET", "300"),
        ("SPIRA_GATE_DEADLINE", "300"),
        ("SPIRA_GATE_BUILD_STALL", "300"),
        ("SPIRA_GATE_JUDGE_DEADLINE_SECS", "45"),
        ("SPIRA_GATE_BUILDER_DIR_WAIT_SECS", "120"),
        ("SPIRA_GATE_REBUILD_EXPLAIN_SECS", "60"),
        ("SPIRA_GATE_TARGET_CAP_MIB", "12288"),
        ("SPIRA_UNIT_TEST_DEADLINE_SECS", "60"),
        ("SPIRA_UNIT_TEST_DEADLINE_PERIODS", "2"),
        ("SPIRA_INTEGRATION_TEST_DEADLINE_SECS", "60"),
        ("SPIRA_INTEGRATION_TEST_DEADLINE_PERIODS", "2"),
    ] {
        vars.insert(k.to_string(), v.to_string());
    }
    Ctx {
        repo_name: "spira".into(),
        vars,
        repo_root: Some(REPO.into()),
        landref: Some(BASE.into()),
        declared_base: String::new(),
        gate_cmd: "bash spira/fence.sh && run-suites".into(),
        land: "push".into(),
    }
}

const JOBS: u64 = 8;

impl Fake {
    fn new() -> Fake {
        let readable: HashSet<PathBuf> = [
            "cfg/repo-map",
            "h/exclude.sh",
            "h/skew",
            "h/spira-lc",
            "h/yield.sh",
        ]
        .iter()
        .map(PathBuf::from)
        .collect();
        let mut runs = HashMap::new();
        runs.insert(
            MERGE_SHA.to_string(),
            (0, "test-a.sh ok\ntest-b.sh ok".to_string()),
        );
        runs.insert(BR.to_string(), (0, "test-a.sh ok".to_string()));
        // The landing ref runs the suites the branch trials redden, and they pass on it.
        runs.insert(
            BASE.to_string(),
            (0, "test-a.sh ok\ntest-b.sh ok".to_string()),
        );
        Fake {
            answers: Default::default(),
            ctx: RefCell::new(Ok(ctx())),
            readable: RefCell::new(readable),
            files: RefCell::new(HashMap::new()),
            diff: RefCell::new(Ok("spira/x.sh\nsrc/a.rs".into())),
            merge: RefCell::new(Merge::Clean("mergedtree".into())),
            resolve: RefCell::new(Ok(Outcome::Unresolved(vec![ConflictFile {
                path: "spira/lib.sh".into(),
                reason: "both sides edited a line".into(),
                quoted: "<<<<<<< ours\nx\n=======\ny\n>>>>>>> theirs".into(),
            }]))),
            ancestor: Cell::new(false),
            blobs: RefCell::new(HashMap::new()),
            not_exec: RefCell::new(HashSet::new()),
            bash_n_bad: RefCell::new(HashSet::new()),
            beads: RefCell::new(String::new()),
            skew: Cell::new(0),
            cite: Cell::new(0),
            admission_free: Cell::new(true),
            admission_who: RefCell::new(Vec::new()),
            lock_free: Cell::new(true),
            reset_fails: Cell::new(false),
            reset_cleared: Cell::new(0),
            reset_log: RefCell::new(Vec::new()),
            live_dirs: RefCell::new(HashSet::new()),
            removed_dirs: RefCell::new(Vec::new()),
            lock_busy_tries: Cell::new(0),
            lock_open: Cell::new(true),
            locks_opened: RefCell::new(Vec::new()),
            checkout_err: RefCell::new(None),
            worktree: Cell::new(true),
            runs: RefCell::new(runs),
            ran: RefCell::new(Vec::new()),
            checkouts: RefCell::new(Vec::new()),
            written: RefCell::new(Vec::new()),
            deny_written: RefCell::new(Vec::new()),
            unit_config: RefCell::new(Vec::new()),
            deny: RefCell::new(Ok(String::new())),
            deny_calls: Cell::new(0),
            appended: RefCell::new(Vec::new()),
            harness: Cell::new("harness"),
            tsd: RefCell::new(Vec::new()),
            yields: RefCell::new(Vec::new()),
            lc: RefCell::new(Vec::new()),
            failures: RefCell::new(Vec::new()),
            digests: RefCell::new(Vec::new()),
            kept_logs: RefCell::new(Vec::new()),
            prior_failures: RefCell::new(Ok(Vec::new())),
            flips: RefCell::new(Vec::new()),
            lc_denies: RefCell::new(Vec::new()),
            fix_beads: RefCell::new(Vec::new()),
            fix_origins: RefCell::new(Vec::new()),
            registry_rows: RefCell::new(Vec::new()),
            fix_refused: RefCell::new(None),
            records: Default::default(),
            row_refused: RefCell::new(None),
            flips_body: RefCell::new(Vec::new()),
            flip_answer: RefCell::new(Ok(())),
            judge: RefCell::new(Err("the judge is not scripted".into())),
            judge_asks: RefCell::new(Vec::new()),
            flip_judge: RefCell::new(Err("the judge is not scripted".into())),
            flip_asks: RefCell::new(Vec::new()),
            flip_judge_for: RefCell::new(Vec::new()),
            judge_calls_on_flip: RefCell::new(Vec::new()),
            judge_calls: RefCell::new(Vec::new()),
            judge_thinks: Cell::new(0),
            prior_since: RefCell::new(Vec::new()),
            gate_starts: RefCell::new(Vec::new()),
            build_dir_fact: RefCell::new(None),
            builder_unusable: RefCell::new(None),
            pool_miss: Cell::new(crate::telemetry::PoolMiss::Empty),
            warm_line: RefCell::new(None),
            builders: RefCell::new(Vec::new()),
            lifecycle: RefCell::new(None),
            removed_trees: Cell::new(0),
            first_builds: RefCell::new(Vec::new()),
            built_notes: Cell::new(0),
            err: RefCell::new(Vec::new()),
            clock: Cell::new(1_000_000),
            signal: Cell::new(false),
            mode: RefCell::new(Ok(GateMode::Suites)),
            policy: RefCell::new(Ok(None)),
            touched: RefCell::new(Ok(Vec::new())),
            metadata: RefCell::new(HashMap::new()),
            metadata_reads: Cell::new(0),
            unit_runs: RefCell::new(HashMap::new()),
            timing_report: RefCell::new(None),
            writes: RefCell::default(),
            dir_sizes: RefCell::default(),
            reused: Default::default(),
            pushed_runs: RefCell::default(),
            timing_reports: RefCell::default(),
            stale_report: RefCell::default(),
            cmds: RefCell::new(Vec::new()),
            phase_secs: Cell::new(7),
            marks: RefCell::new(Default::default()),
            otlp_endpoint: RefCell::new(String::new()),
            ls_tree_inputs: RefCell::new(String::new()),
            ops: RefCell::new(Vec::new()),
            repo_build_secs: Cell::new(None),
            publish_run: Cell::new((0, 0)),
            repo_build_result: RefCell::new(None),
            steps_written: RefCell::new(Vec::new()),
            tier_events: RefCell::default(),
            empty_temp_files: Cell::new(0),
            removed: RefCell::new(Vec::new()),
            kept_outs: RefCell::new(Vec::new()),
            build_script: Cell::new(None),
            step_compile: Cell::new(None),
            step_own: Cell::new(0),
            landref_tips: RefCell::new(Vec::new()),
            base_lacks: RefCell::new(HashSet::new()),
            covered_runs: RefCell::new(HashMap::new()),
            silent_fences: RefCell::new(HashSet::new()),
            fence_prints: RefCell::new(vec![("spira/fence.sh".into(), vec!["fence".into()])]),
            trees: RefCell::new(Vec::new()),
            gone: RefCell::new(HashSet::new()),
            lint_by_bin: RefCell::new(HashMap::new()),
            tree_drift: RefCell::new(None),
            drift_after_checkouts: Cell::new(0),
            installs: RefCell::new(Vec::new()),
            install_err: RefCell::new(None),
            objects: RefCell::default(),
            round_merge: RefCell::default(),
            timeouts: RefCell::default(),
            test_phases: RefCell::default(),
            checkout_wants: RefCell::default(),
            wrapper: RefCell::new(Ok(spira_config::build::Wrapper::Sccache(PathBuf::from(
                "box/.cargo/bin/sccache",
            )))),
            wrapper_asked: RefCell::new(Vec::new()),
            target_err: RefCell::new(None),
            target_swept: Cell::new(false),
            absent_bins: RefCell::new(Default::default()),
            target_clears_tools: Cell::new(false),
            targets: RefCell::new(Vec::new()),
            target_repos: RefCell::new(Vec::new()),
            target_roots: RefCell::new(Vec::new()),
            released: RefCell::new(Vec::new()),
            hand_on: RefCell::new(Vec::new()),
            release_caps: RefCell::new(Vec::new()),
            target_secs: Cell::new((0, 0)),
            prebuild_wait: Cell::new(0),
            claim: RefCell::new(None),
            round_build: RefCell::new(Ok(())),
            round_asked: RefCell::default(),
            base_tree_override: RefCell::new(None),
            certify_par_live: Cell::new(None),
            certify_par_live_after: Cell::new(0),
            admission_free_after: Cell::new(0),
            admission_only_slot_free: Cell::new(None),
            machine: RefCell::default(),
            machine_err: RefCell::default(),
            cancel_at: Cell::new(None),
            cancel_for_host_round: Cell::new(false),
            cancel_during_tests: Cell::new(false),
            published: RefCell::default(),
            publish_discards: Cell::new(false),
        }
    }
    /// A gate command that compiles. `timeout` counts every second; a `deadline`, which only a
    /// caller that watches the compile can give, counts the checks alone.
    fn compiling_step(
        &self,
        tree: &Path,
        env: &[(String, String)],
        timeout: &str,
        deadline: Option<u64>,
        cmd: &str,
    ) -> (i32, String) {
        let (compile, checks) = self.step_compile.get().unwrap_or_default();
        let limit = timeout.parse::<u64>().unwrap_or(u64::MAX);
        let over = deadline.map_or(u64::MAX, |d| compile + d);
        let own = self.step_own.get();
        let over = over.saturating_add(own);
        let cut = limit.min(over);
        self.phase_secs.set((compile + own + checks).min(cut));
        let (rc, out) = self.plain_run(tree, env, timeout, cmd);
        let rc = if compile + own + checks > cut {
            124
        } else {
            rc
        };
        let mark = deadline.map_or(String::new(), |_| {
            format!(
                "\n{}{}\n{}{}",
                crate::stall::COMPILE_MARK,
                compile.min(cut),
                crate::stall::OWN_MARK,
                own.min(cut)
            )
        });
        (rc, format!("{out}{mark}"))
    }
    fn plain_run(
        &self,
        tree: &Path,
        env: &[(String, String)],
        timeout: &str,
        cmd: &str,
    ) -> (i32, String) {
        self.timeouts
            .borrow_mut()
            .push((cmd.to_string(), timeout.to_string()));
        self.ran.borrow_mut().push(env.to_vec());
        self.cmds.borrow_mut().push(cmd.to_string());
        let t0 = self.clock.get();
        if cmd.contains("--share-publish") {
            let (rc, secs) = self.publish_run.get();
            self.clock.set(t0 + secs);
            return (rc, String::new());
        }
        let secs = match self.repo_build_secs.get() {
            Some(b) if cmd.contains("--suites build") => b,
            _ => self.phase_secs.get(),
        };
        self.clock.set(t0 + secs);
        if let Some((_, path)) = env
            .iter()
            .find(|(k, v)| k == "SPIRA_GATE_STEPS" && !v.is_empty())
        {
            let text: String = self
                .steps_written
                .borrow()
                .iter()
                .map(|(at, n)| format!("{n}\t{}\n", t0 + at))
                .collect();
            if !text.is_empty() {
                self.files.borrow_mut().insert(PathBuf::from(path), text);
            }
        }
        let br = env
            .iter()
            .find(|(k, _)| k == "SPIRA_GATE_BRANCH")
            .map(|(_, v)| v.clone())
            .unwrap_or_default();
        if cmd.starts_with("{ ")
            && cmd.contains("SPIRA_SELECT_BIN")
            && !cmd.contains("SPIRA_LINT_BIN")
        {
            let at = self.checkouts.borrow().last().cloned().unwrap_or_default();
            return self
                .covered_runs
                .borrow()
                .get(&at)
                .cloned()
                .unwrap_or((0, String::new()));
        }
        if let Some(r) = self
            .repo_build_result
            .borrow()
            .clone()
            .filter(|_| cmd.contains("--suites build"))
        {
            return r;
        }
        if cmd.starts_with("cargo ")
            || cmd.starts_with("CARGO_BUILD_JOBS=")
            || cmd.starts_with("tools/test-sandbox/runner --around cargo ")
        {
            let kind = if cmd.contains("cargo build") || cmd.contains("cargo test --no-run") {
                "build"
            } else if cmd.contains(" -E 'test(=") || cmd.contains(" -- --exact ") {
                "test-rerun"
            } else {
                "test"
            };
            let at = self.checkouts.borrow().last().cloned().unwrap_or_default();
            let (rc, mut o) = self
                .unit_runs
                .borrow()
                .get(&(at, kind))
                .cloned()
                .unwrap_or((0, format!("{kind} ok")));
            // nextest runs a tests/ target only when the command selects those targets
            if kind == "test-rerun" && !cmd.contains(" --test ") && !cmd.contains(" --tests ") {
                let integration = |l: &str| {
                    spira_config::unit_tier::nextest_status(l)
                        && l.split_whitespace()
                            .rev()
                            .nth(1)
                            .is_some_and(|b| b.contains("::") && !b.contains("::bin/"))
                };
                o = o
                    .lines()
                    .filter(|l| !integration(l))
                    .collect::<Vec<_>>()
                    .join("\n");
            }
            // cargo says why it rebuilds only when asked to be verbose
            if !env
                .iter()
                .any(|(k, v)| k == "CARGO_TERM_VERBOSE" && v == "true")
                && !cmd.contains(" --cargo-verbose")
            {
                o = o
                    .lines()
                    .filter(|l| !l.trim_start().starts_with("Dirty "))
                    .collect::<Vec<_>>()
                    .join("\n");
            }
            return (rc, o);
        }
        self.trees.borrow_mut().push(tree.to_path_buf());
        let lint = env
            .iter()
            .find(|(k, _)| k == "SPIRA_LINT_BIN")
            .map(|(_, v)| v.clone());
        if let Some(r) = lint.and_then(|l| self.lint_by_bin.borrow().get(&l).cloned()) {
            return r;
        }
        let uncached = env
            .iter()
            .any(|(k, v)| k == "SPIRA_BUILD_CACHE" && v == "off");
        let key = if uncached && self.runs.borrow().contains_key(&format!("{br}:uncached")) {
            format!("{br}:uncached")
        } else {
            br.clone()
        };
        if let Some((_, path)) = env
            .iter()
            .find(|(k, v)| k == crate::tier::EVENTS_ENV && !v.is_empty())
        {
            if let Some(text) = self.tier_events.borrow().get(&key) {
                self.files
                    .borrow_mut()
                    .insert(PathBuf::from(path), text.clone());
            }
        }
        let (rc, out) = self
            .runs
            .borrow()
            .get(&key)
            .cloned()
            .unwrap_or((0, String::new()));
        if rc != 0 {
            return (rc, out);
        }
        // The fences ran and passed: each prints its positive control, unless told not to.
        let silent = self.silent_fences.borrow();
        let mut lines: Vec<String> = self
            .fence_prints
            .borrow()
            .iter()
            .filter(|(word, _)| cmd.contains(word.as_str()))
            .flat_map(|(_, names)| names.clone())
            .filter(|f| !silent.contains(f))
            .map(|f| format!("fence: {f} checked 1 files"))
            .collect();
        if !out.is_empty() {
            lines.push(out);
        }
        (0, lines.join("\n"))
    }
    /// A build phase the script drives; `stall` None is a phase nothing watches.
    fn scripted_build(
        &self,
        tree: &Path,
        env: &[(String, String)],
        timeout: &str,
        stall: Option<u64>,
        cmd: &str,
    ) -> (i32, String) {
        let scripted = self
            .build_script
            .get()
            .filter(|_| cmd.starts_with("cargo build") || cmd.contains("cargo test --no-run"));
        let Some((secs, every, until)) = scripted else {
            return self.plain_run(tree, env, timeout, cmd);
        };
        self.timeouts
            .borrow_mut()
            .push((cmd.to_string(), timeout.to_string()));
        self.cmds.borrow_mut().push(cmd.to_string());
        let t0 = self.clock.get();
        let mut watch = crate::stall::Watch::new(stall.unwrap_or(u64::MAX), t0);
        for t in 1..=secs {
            let now = t0 + t;
            if every > 0 && t % every == 0 && t <= until {
                watch.line(now, &format!("   Compiling crate-{t}"));
            }
            if watch.stalled(now) {
                self.clock.set(now);
                return (crate::stall::RC, watch.message(stall.unwrap_or(0)));
            }
        }
        self.clock.set(t0 + secs);
        (0, "build ok".into())
    }
    fn prints(&self, word: &str, names: &[&str]) {
        self.fence_prints
            .borrow_mut()
            .push((word.into(), names.iter().map(|n| n.to_string()).collect()));
    }
    fn put_var(&self, k: &str, v: &str) {
        self.ctx
            .borrow_mut()
            .as_mut()
            .unwrap()
            .vars
            .insert(k.into(), v.into());
    }
    fn run(&self) -> i32 {
        self.run_with(false)
    }
    fn run_with(&self, release_bins: bool) -> i32 {
        self.run_on(BR, release_bins)
    }
    fn run_on(&self, branch: &str, release_bins: bool) -> i32 {
        Trial::new(
            self,
            Args {
                home: PathBuf::from("h"),
                branch: branch.into(),
                repo: Some("spira".into()),
                release_bins,
            },
        )
        .run()
    }
    fn stderr(&self) -> String {
        self.err.borrow().join("\n")
    }
    /// The VERDICT line as it read before `ran=` ended it.
    fn verdict_line(&self) -> String {
        let l = self.full_verdict_line();
        l.rsplit_once(" ran=")
            .map_or(l.clone(), |(head, _)| head.to_string())
    }
    fn full_verdict_line(&self) -> String {
        self.err.borrow().last().cloned().unwrap_or_default()
    }
    fn env_of(&self, i: usize, k: &str) -> String {
        self.ran.borrow()[i]
            .iter()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.clone())
            .unwrap_or_default()
    }
}

impl World for Fake {
    fn probe(&self, _: &Path, _: &[(String, String)], argv: &[String]) -> Option<String> {
        self.answers.borrow().get(&argv.join(" ")).cloned()
    }
    fn note_built(&self, _tree: &Path) {
        self.built_notes.set(self.built_notes.get() + 1);
    }
    fn note_first_build(&self, profile_dir: &Path, secs: u64) {
        self.first_builds
            .borrow_mut()
            .push((profile_dir.to_path_buf(), secs));
    }
    fn deny_list(&self, _at: u64) -> Result<String, String> {
        self.deny_calls.set(self.deny_calls.get() + 1);
        self.deny.borrow().clone()
    }
    fn context(&self, _: Option<&str>) -> Result<Ctx, String> {
        self.ctx.borrow().clone()
    }
    fn readable(&self, p: &Path) -> bool {
        self.readable.borrow().contains(p) || self.files.borrow().contains_key(p)
    }
    /// The fake PATH is one directory, /h: a script "is on PATH" when /h/<name> is readable.
    fn which(&self, name: &str) -> Option<PathBuf> {
        let p = Path::new("h").join(name);
        self.readable(&p).then_some(p)
    }
    fn runnable(&self, p: &Path) -> bool {
        self.files.borrow().contains_key(p) && !self.not_exec.borrow().contains(p)
    }
    fn exists(&self, p: &Path) -> bool {
        if p.ends_with(".git") {
            return self.worktree.get();
        }
        self.files.borrow().contains_key(p)
    }
    fn read(&self, p: &Path) -> Option<String> {
        if p.ends_with(crate::buildtiming::REPORT) {
            let stale = self.stale_report.borrow().clone();
            return stale
                .or_else(|| self.timing_reports.borrow_mut().pop_front())
                .or_else(|| self.timing_report.borrow().clone());
        }
        self.files.borrow().get(p).cloned()
    }
    fn mkdir_p(&self, _: &Path) {}
    fn reset_dir(&self, p: &Path) -> Result<(), String> {
        if self.reset_fails.get() {
            return Err("read-only file system".into());
        }
        self.reset_log.borrow_mut().push(p.to_path_buf());
        let before = self.files.borrow().len();
        self.files.borrow_mut().retain(|k, _| !k.starts_with(p));
        self.reset_cleared.set(before - self.files.borrow().len());
        self.live_dirs.borrow_mut().insert(p.to_path_buf());
        Ok(())
    }
    fn remove_dir_all(&self, p: &Path) {
        self.files.borrow_mut().retain(|k, _| !k.starts_with(p));
        self.live_dirs.borrow_mut().remove(p);
        self.removed_dirs.borrow_mut().push(p.to_path_buf());
    }
    fn write_atomic(&self, dir: &Path, name: &str, content: &str) {
        if name == "gate-unit-nextest.toml" {
            self.unit_config
                .borrow_mut()
                .push((dir.join(name), content.to_string()));
            return;
        }
        if name == "gate-deny-list" {
            self.deny_written
                .borrow_mut()
                .push((dir.join(name), content.to_string()));
            return;
        }
        if name.starts_with("gate-out-") {
            self.kept_outs
                .borrow_mut()
                .push((dir.join(name), content.to_string()));
            return;
        }
        if let Some(held) = self.files.borrow_mut().get_mut(&dir.join(name)) {
            *held = content.to_string();
        }
        self.written
            .borrow_mut()
            .push((dir.join(name), content.to_string()));
    }
    fn append(&self, p: &Path, line: &str) {
        if p.extension().is_some_and(|e| e == "jsonl") {
            self.tsd.borrow_mut().push(line.to_string());
            return;
        }
        self.appended.borrow_mut().push(line.to_string());
    }
    fn remove(&self, p: &Path) {
        if p.ends_with(crate::buildtiming::REPORT) {
            self.stale_report.take();
        }
        self.removed.borrow_mut().push(p.to_path_buf());
    }
    fn list_dir(&self, dir: &Path) -> Vec<String> {
        self.files
            .borrow()
            .keys()
            .filter(|p| p.parent() == Some(dir))
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .collect()
    }
    fn temp_file(&self, content: &str) -> Option<PathBuf> {
        let n = self.empty_temp_files.get();
        if content.is_empty() {
            self.empty_temp_files.set(n + 1);
        }
        Some(PathBuf::from(match (content.is_empty(), n) {
            (true, 0) => "tmp/steps".to_string(),
            (true, n) => format!("tmp/empty-{n}"),
            (false, _) => "tmp/files".to_string(),
        }))
    }
    fn rev_parse(&self, _: &Path, rev: &str) -> Option<String> {
        if let Some(id) = self.objects.borrow().get(rev) {
            return Some(id.clone()).filter(|i| !i.is_empty());
        }
        if rev == "HEAD^{tree}" {
            if let Some(d) = self.tree_drift.borrow().clone() {
                if self.checkouts.borrow().len() > self.drift_after_checkouts.get() {
                    return Some(d);
                }
            }
            let at = self.checkouts.borrow().last().cloned().unwrap_or_default();
            return Some(format!("tree-of-{at}"));
        }
        if rev == format!("{BASE}^{{tree}}") {
            if let Some(t) = self.base_tree_override.borrow().clone() {
                return Some(t);
            }
        }
        if rev.ends_with("^{tree}") {
            return Some(format!("tree-of-{}", rev.trim_end_matches("^{tree}")));
        }
        if rev == format!("{BASE}^{{commit}}") {
            let mut tips = self.landref_tips.borrow_mut();
            if let Some(t) = tips.first().cloned() {
                if tips.len() > 1 {
                    tips.remove(0);
                }
                return Some(t);
            }
        }
        Some(rev.trim_end_matches("^{commit}").to_string())
    }
    fn diff_names(&self, _: &Path, _: &str) -> Result<String, String> {
        self.diff.borrow().clone()
    }
    fn diff_name_status(&self, _: &Path, _: &str) -> String {
        "M\tspira/x.sh\nA\tsrc/a.rs".into()
    }
    fn merge_tree(&self, _: &Path, _: &str, _: &str) -> Merge {
        self.merge.borrow().clone()
    }
    fn resolve_conflict(&self, _: &Path, _: &Conflict) -> Result<Outcome, String> {
        self.resolve.borrow().clone()
    }
    fn round_merge_parents(&self, _: &Path, _: &str) -> Option<Vec<String>> {
        self.round_merge.borrow().clone()
    }
    fn is_ancestor(&self, _: &Path, _: &str, _: &str) -> bool {
        self.ancestor.get()
    }
    fn commit_merge(&self, _: &Path, _: &str, _: &str, _: &str) -> Option<String> {
        Some(MERGE_SHA.into())
    }
    fn show_blob(&self, _: &Path, rev: &str, path: &str) -> Option<Vec<u8>> {
        self.blobs.borrow().get(&format!("{rev}:{path}")).cloned()
    }
    fn ls_tree_all(&self, _: &Path, rev: &str) -> String {
        format!("tree-of {rev}\n")
    }
    fn ls_tree_has(&self, _: &Path, rev: &str, path: &str) -> bool {
        !self.gone.borrow().contains(&format!("{rev}:{path}"))
            && path != "spira/missing.sh"
            && !path
                .strip_prefix("spira/")
                .is_some_and(|s| rev == BASE && self.base_lacks.borrow().contains(s))
    }
    fn bash_n(&self, content: &[u8]) -> Result<(), String> {
        if self.bash_n_bad.borrow().contains(content) {
            return Err("line 1: syntax error".into());
        }
        Ok(())
    }
    fn exclude_filter(&self, _: &Path, _: &str) -> String {
        self.beads.borrow().clone()
    }
    fn skew_foreign(&self, _: &Path, _: &Path, _: &str, _: &str) -> (i32, String) {
        (self.skew.get(), "skew says".into())
    }
    fn commit_cite(&self, _: &Path, _: &Path, _: &str, _: &str) -> (i32, String) {
        (self.cite.get(), "abc cites sp-nope".into())
    }
    fn sweep(&self, _: &Path, _: &Path) {}
    fn yield_sh(&self, _: &Path, run: &str, args: &[&str]) -> String {
        let mut v = vec![run.to_string()];
        v.extend(args.iter().map(|s| s.to_string()));
        self.yields.borrow_mut().push(v);
        String::new()
    }
    fn lc_prior_failures(&self, since: i64) -> Result<Vec<(String, String)>, String> {
        self.prior_since.borrow_mut().push(since);
        self.prior_failures.borrow().clone()
    }
    fn gate_judge(&self, ask: &JudgeAsk) -> Result<Judged, String> {
        let reruns = self
            .judge_calls
            .borrow()
            .iter()
            .map(|side| (*side, (ask.rerun)(*side)))
            .collect();
        let others = ask
            .others
            .iter()
            .map(|o| (o.bead.clone(), o.digest.clone(), o.paths.clone()))
            .collect();
        self.clock.set(self.clock.get() + self.judge_thinks.get());
        self.judge_asks
            .borrow_mut()
            .push((ask.bead.into(), others, ask.deadline_secs, reruns));
        self.judge.borrow().clone()
    }
    fn judge_flip(&self, ask: &FlipAsk) -> Result<FlipJudged, String> {
        self.clock.set(self.clock.get() + self.judge_thinks.get());
        let reruns = self
            .judge_calls_on_flip
            .borrow()
            .iter()
            .map(|side| (*side, (ask.rerun)(*side)))
            .collect();
        self.flip_asks.borrow_mut().push(FlipSeen {
            test: ask.test.into(),
            first_output: ask.first_output.into(),
            rerun_output: ask.rerun_output.into(),
            diff: ask.diff.into(),
            history: ask.history.into(),
            deadline_secs: ask.deadline_secs,
            reruns,
        });
        let own = self
            .flip_judge_for
            .borrow()
            .iter()
            .find(|(t, _)| t == ask.test)
            .map(|(_, r)| r.clone());
        own.unwrap_or_else(|| self.flip_judge.borrow().clone())
    }
    fn diff_text(&self, _: &Path, base: &str, rev: &str) -> Result<String, String> {
        Ok(format!("diff {base}..{rev}\n+race"))
    }
    fn registry_history(&self, test: &str) -> Result<String, String> {
        Ok(format!("{test}: disabled by sp-old, cleared"))
    }
    fn file_base_red(&self, repo: &str, test: &str, title: &str, body: &str) -> Result<(), String> {
        self.flips.borrow_mut().push((repo.into(), test.into()));
        self.flips_body.borrow_mut().push(title.into());
        self.flips_body.borrow_mut().push(body.into());
        self.flip_answer.borrow().clone()
    }
    fn file_flip_fix(
        &self,
        bead: &str,
        repo: &str,
        test: &str,
        title: &str,
        body: &str,
    ) -> Result<String, String> {
        if let Some(e) = self.fix_refused.borrow().clone() {
            return Err(e);
        }
        self.fix_origins.borrow_mut().push(bead.into());
        let mut all = self.fix_beads.borrow_mut();
        all.push((repo.into(), test.into(), title.into(), body.into()));
        let id = format!("sp-fix{}", all.len());
        let key = crate::ports::flip_test_id(test).unwrap_or_else(|| test.into());
        self.records.item(&id, &key, "READY");
        Ok(id)
    }
    fn fix_records(&self) -> Box<dyn crate::flip::FixRecords + '_> {
        Box::new(&self.records)
    }
    fn registry_disable(
        &self,
        test: &str,
        bead: &str,
        reason: &str,
    ) -> Result<crate::flip::DisabledRow, String> {
        if let Some(e) = self.row_refused.borrow().clone() {
            return Err(e);
        }
        self.registry_rows
            .borrow_mut()
            .push((test.into(), bead.into(), reason.into()));
        Ok(crate::flip::DisabledRow {
            test: test.into(),
            state: "disabled".into(),
            bead: bead.into(),
            until: 1_790_000_000,
        })
    }
    fn lc_failure(
        &self,
        bead: &str,
        tip: &str,
        files: &[String],
        output: &str,
        inherited: &[String],
        full: Option<&str>,
    ) {
        let (why, steps) = spira_config::ejection::charged_steps(output, inherited);
        self.digests
            .borrow_mut()
            .push(spira_config::ejection::digest_steps(
                tip, files, &why, &steps, full,
            ));
        self.failures
            .borrow_mut()
            .push((bead.into(), tip.into(), files.to_vec(), output.into()));
    }
    fn keep_logs(&self, beads: &[&str], files: &[(String, Vec<u8>)]) -> Option<String> {
        self.kept_logs.borrow_mut().push((
            beads.iter().map(|b| b.to_string()).collect(),
            files.to_vec(),
        ));
        Some(format!("gate-1-{}", self.kept_logs.borrow().len() - 1))
    }
    fn lc_certify(
        &self,
        bead: &str,
        tip: &str,
        outcome: &str,
        detail: &str,
        step: &str,
        message: &str,
        deny: &str,
        started: &str,
    ) -> crate::recording::Called {
        self.lc_denies.borrow_mut().push(deny.to_string());
        self.lc.borrow_mut().push(
            [bead, tip, outcome, detail, step, message]
                .iter()
                .map(|s| s.to_string())
                .collect(),
        );
        match self.lifecycle.borrow().as_ref() {
            Some(lc) => lc.certify(&[
                bead, tip, outcome, detail, "gate", step, message, deny, started,
            ]),
            None => Ok((
                0,
                lifecycle::certify_answer::CertifyAnswer::new(
                    lifecycle::certify_answer::CertifyResult::Applied,
                )
                .to_line(),
            )),
        }
    }
    fn lc_row(&self, bead: &str) -> crate::recording::Called {
        match self.lifecycle.borrow().as_ref() {
            Some(lc) => lc.row(bead),
            None => Err("this world has no lifecycle".into()),
        }
    }
    fn lc_gate_start(&self, bead: &str) {
        self.gate_starts.borrow_mut().push(bead.to_string());
    }
    fn harness_hash(&self) -> Option<String> {
        Some(self.harness.get().into())
    }
    fn certify_par_live(&self) -> Option<u64> {
        let left = self.certify_par_live_after.get();
        if left > 0 {
            self.certify_par_live_after.set(left - 1);
            return None;
        }
        self.certify_par_live.get()
    }
    fn admission_try(&self, _: &Path, slot: u64, who: &str) -> bool {
        self.admission_who.borrow_mut().push(who.to_string());
        if let Some(only) = self.admission_only_slot_free.get() {
            return slot == only;
        }
        let left = self.admission_free_after.get();
        if left > 0 {
            self.admission_free_after.set(left - 1);
            return false;
        }
        self.admission_free.get()
    }
    fn admission_wait_line(&self, _: &str, par: u64) -> String {
        format!("waiting for a gate slot: {par} of {par} held by fake")
    }
    fn tree_lock_open(&self, lock: &Path) -> bool {
        self.locks_opened.borrow_mut().push(lock.to_path_buf());
        self.lock_open.get()
    }
    fn tree_lock_try(&self) -> bool {
        let busy = self.lock_busy_tries.get();
        if busy > 0 {
            self.lock_busy_tries.set(busy - 1);
            return false;
        }
        self.lock_free.get()
    }
    fn write_holder(&self, _: &Path) {}
    fn checkout(&self, _: &Path, _: &Path, rev: &str, want: &str) -> Result<(), String> {
        if let Some(e) = self.checkout_err.borrow().clone() {
            return Err(e);
        }
        self.checkouts.borrow_mut().push(rev.to_string());
        self.checkout_wants.borrow_mut().push(want.to_string());
        Ok(())
    }
    fn build_wrapper(
        &self,
        path: &str,
        setting: &str,
    ) -> Result<spira_config::build::Wrapper, String> {
        self.wrapper_asked
            .borrow_mut()
            .push((path.to_string(), setting.to_string()));
        self.wrapper.borrow().clone()
    }
    fn lc_build_dir(&self, _: &str) -> Option<(String, PathBuf)> {
        self.build_dir_fact.borrow().clone()
    }
    fn target_on_tmpfs(
        &self,
        tree: &Path,
        root: &str,
        _: &str,
        _: &crate::target::Limits,
        builder: Option<&crate::ports::Builder>,
        of: crate::ports::BuildsFor<'_>,
    ) -> Result<crate::ports::TargetOutcome, String> {
        use crate::telemetry::{BuildDir, BuilderMiss};
        self.clock.set(self.clock.get() + self.target_secs.get().0);
        self.target_repos.borrow_mut().push(of.repo.to_string());
        self.builders.borrow_mut().push(builder.cloned());
        self.targets.borrow_mut().push(tree.to_path_buf());
        self.target_roots.borrow_mut().push(root.to_string());
        if self.target_clears_tools.get() {
            let tools = tree.join("target/tree-tools");
            self.files
                .borrow_mut()
                .retain(|p, _| !p.starts_with(&tools));
        }
        let mut line = match self.target_err.borrow().clone() {
            Some(e) => return Err(e),
            None if !root.is_empty() => format!(
                "gate: build on {root}/{}",
                tree.file_name().unwrap().to_string_lossy()
            ),
            None => format!(
                "gate: build on /tmp/t/{}",
                tree.file_name().unwrap().to_string_lossy()
            ),
        };
        let mut miss = BuilderMiss::None;
        let used = match (builder, *self.builder_unusable.borrow()) {
            (Some(b), None) => {
                line.push_str(&format!(
                    "\n{}{} (leased from {}'s builder at {})",
                    crate::warm::BUILDER_IN,
                    b.dir.display(),
                    b.bead,
                    b.tip
                ));
                true
            }
            (Some(b), Some(m)) => {
                miss = m;
                line.push_str(&format!(
                    "\ngate: builder directory {} not used ({m:?})",
                    b.dir.display()
                ));
                false
            }
            (None, _) => false,
        };
        let build_dir = match (used, self.warm_line.borrow().as_ref()) {
            (true, _) => BuildDir::Builder,
            (false, Some(w)) => {
                line.push_str(&format!("\n{}{w}", crate::warm::WARM_FROM));
                BuildDir::Warm {
                    from: w.split(' ').next().unwrap_or("").into(),
                }
            }
            (false, None) => BuildDir::Cold {
                builder: miss,
                pool: self.pool_miss.get(),
            },
        };
        let waited = self.prebuild_wait.get();
        Ok(crate::ports::TargetOutcome {
            builder_unused: (miss != BuilderMiss::None).then(|| miss.word().to_string()),
            line,
            build_dir,
            prebuild_wait_secs: (waited > 0).then_some(waited),
        })
    }
    fn target_room(&self, root: &str, _: &str) -> String {
        format!("gate: target root {root}: 1 MiB writable, gate targets hold 7 MiB there")
    }
    fn target_intact(&self, _: &Path) -> bool {
        !self.target_swept.get()
    }
    fn absent_bins(&self, _: &Path, _: &[String]) -> Vec<String> {
        self.absent_bins
            .borrow_mut()
            .pop_front()
            .unwrap_or_default()
    }
    fn release_target(
        &self,
        tree: &Path,
        keep_release: bool,
        hand_on: bool,
        cap_mib: u64,
        _: &str,
    ) {
        self.clock.set(self.clock.get() + self.target_secs.get().1);
        self.hand_on.borrow_mut().push(hand_on);
        self.release_caps.borrow_mut().push(cap_mib);
        self.released
            .borrow_mut()
            .push((tree.to_path_buf(), keep_release));
    }
    fn install_tools(&self, _: &Path, pkgs: &[String], dir: &Path, id: &str) -> Result<(), String> {
        if let Some(e) = self.install_err.borrow().clone() {
            return Err(e);
        }
        self.installs
            .borrow_mut()
            .push((dir.to_path_buf(), id.to_string()));
        let mut files = self.files.borrow_mut();
        files.retain(|p, _| !p.starts_with(dir.parent().unwrap()) || p.starts_with(dir));
        files.insert(dir.join("TREE"), format!("{id}\n"));
        for p in pkgs {
            files.insert(dir.join(p), "#!built".into());
        }
        Ok(())
    }
    fn remove_worktree(&self, _: &Path, _: &Path) {
        self.removed_trees.set(self.removed_trees.get() + 1);
    }
    fn declares_build_tier(&self, _: &Path) -> bool {
        self.repo_build_secs.get().is_some()
    }
    fn run_build(
        &self,
        tree: &Path,
        env: &[(String, String)],
        timeout: &str,
        stall: u64,
        cmd: &str,
    ) -> (i32, String) {
        self.scripted_build(tree, env, timeout, Some(stall), cmd)
    }
    fn run_gate(
        &self,
        tree: &Path,
        env: &[(String, String)],
        timeout: &str,
        cmd: &str,
    ) -> (i32, String) {
        if self.step_compile.get().is_some() {
            return self.compiling_step(tree, env, timeout, None, cmd);
        }
        self.scripted_build(tree, env, timeout, None, cmd)
    }
    fn run_clocked(
        &self,
        tree: &Path,
        env: &[(String, String)],
        timeout: &str,
        deadline: u64,
        _stall: u64,
        cmd: &str,
    ) -> (i32, String) {
        if !cmd.contains(crate::compose::SUBSTEP_MARK) {
            if self.step_compile.get().is_some() {
                return self.compiling_step(tree, env, timeout, Some(deadline), cmd);
            }
            let limit = timeout.parse::<u64>().map_or(deadline, |t| t.min(deadline));
            return self.scripted_build(tree, env, &limit.to_string(), None, cmd);
        }
        self.test_phases
            .borrow_mut()
            .push((timeout.to_string(), deadline));
        let ran = self.scripted_build(tree, env, timeout, None, cmd);
        if self.cancel_during_tests.get() {
            self.signal.set(true);
            self.cancel_at.set(Some(0));
        }
        ran
    }
    fn diff_raw(&self, _: &Path, _: &str, _: &str) -> Result<Vec<Changed>, String> {
        self.touched.borrow().clone()
    }
    fn gate_mode(&self, _: &str) -> Result<GateMode, String> {
        self.mode.borrow().clone()
    }
    fn check_policy(
        &self,
        _: &str,
    ) -> Result<Option<spira_config::check_policy::CheckPolicy>, String> {
        self.policy.borrow().clone()
    }
    fn cargo_metadata(&self, _: &Path, _: &str, _: &str) -> Result<String, String> {
        self.metadata_reads.set(self.metadata_reads.get() + 1);
        let at = self.checkouts.borrow().last().cloned().unwrap_or_default();
        self.metadata.borrow().get(&at).cloned().unwrap_or_else(|| {
            Ok(metadata_json(&[
                ("gate", &[]),
                ("spira-config", &[]),
                ("queue", &["spira-config"]),
            ]))
        })
    }
    fn now(&self) -> u64 {
        self.clock.get()
    }
    fn publish(&self, messages: &[(String, serde_json::Value)]) {
        if !self.publish_discards.get() {
            self.published.borrow_mut().extend_from_slice(messages);
        }
    }
    fn written_bytes(&self) -> Option<u64> {
        self.writes.borrow_mut().pop_front()
    }
    fn dir_bytes(&self, _: &Path) -> Option<u64> {
        self.dir_sizes.borrow_mut().pop_front()
    }
    fn build_mark(&self, _: &Path) -> Option<std::time::SystemTime> {
        Some(std::time::UNIX_EPOCH)
    }
    fn written_before(&self, _: &Path, _: &[&str], _: std::time::SystemTime) -> Option<u64> {
        Some(self.reused.get())
    }
    fn push_metrics(&self, run: &crate::telemetry::GateRun) {
        self.pushed_runs.borrow_mut().push(run.clone());
    }
    fn cgroup_mark(&self) -> Option<spira_otel::cgroup::Mark> {
        self.marks.borrow_mut().pop_front()
    }
    fn otlp_endpoint(&self) -> String {
        self.otlp_endpoint.borrow().clone()
    }
    fn input_trees(&self, _: &Path, tree: &str) -> Result<String, String> {
        assert_eq!(tree, "mergedtree", "the hashes read the merged tree");
        Ok(self.ls_tree_inputs.borrow().clone())
    }
    fn emit_op(&self, op: &spira_otel::ops::Op) {
        self.ops.borrow_mut().push(op.clone());
    }
    fn utc(&self) -> String {
        "2026-09-29T00:00:00Z".into()
    }
    fn sleep_ms(&self, ms: u64) {
        self.clock.set(self.clock.get() + ms.div_ceil(1000));
    }
    fn pid(&self) -> u32 {
        42
    }
    fn signalled(&self) -> bool {
        self.signal.get()
    }
    fn machine_save(&self, _: &Path, r: &crate::machine::Run) -> Result<(), String> {
        if let Some(e) = self.machine_err.borrow().clone() {
            return Err(e);
        }
        self.machine.borrow_mut().push(r.clone());
        Ok(())
    }
    fn machine_cancelled(&self, _: &Path, _: &str) -> Option<&'static str> {
        let asked = self.cancel_at.get().is_some_and(|n| {
            self.machine
                .borrow()
                .last()
                .is_some_and(|r| r.events.len() >= n)
        });
        asked.then_some(if self.cancel_for_host_round.get() {
            crate::machine::HOST_ROUND
        } else {
            "cancelled"
        })
    }
    fn machine_clear_cancel(&self, _: &Path, _: &str) {}
    fn eprint(&self, s: &str) {
        self.err.borrow_mut().push(s.to_string());
    }
    fn prebuild_claim(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: &dyn Fn() -> Option<String>,
    ) -> Result<Option<String>, String> {
        Ok(self.claim.borrow().clone())
    }
    fn prebuild_take_round(&self, of: &crate::ports::RoundBuild<'_>) -> Result<(), String> {
        self.round_asked
            .borrow_mut()
            .push((of.commit.to_string(), of.tree.to_string()));
        self.round_build.borrow().clone()
    }
}

// ---------------------------------------------------------------------------- the merge

#[test_id(tm376ja)]
#[test]
fn a_branch_that_does_not_merge_is_red_no_rebase_never_no_verdict() {
    let f = Fake::new();
    *f.merge.borrow_mut() = Merge::Conflict(vec!["spira/lib.sh".into(), "Cargo.lock".into()]);
    *f.resolve.borrow_mut() = Ok(Outcome::Unresolved(vec![ConflictFile {
        path: "x".into(),
        reason: "r".into(),
        quoted: "q".into(),
    }]));
    assert_eq!(f.run(), FAIL);
    assert_eq!(
        f.verdict_line(),
        "gate: VERDICT=FAIL reason=no-rebase branch=spira/sp-a repo=spira suite=-"
    );
    let e = f.stderr();
    assert!(
        e.contains("does not merge onto local/main")
            && e.contains("gate:   spira/lib.sh")
            && e.contains("gate:   Cargo.lock"),
        "{e}"
    );
    assert!(f.ran.borrow().is_empty(), "no trial on a conflict");
    assert!(
        f.appended.borrow()[0].contains("rc=1 no-rebase"),
        "the conflict is metered"
    );
    assert_eq!(f.yields.borrow()[0][1..5], ["record", "spira", BR, "1"]);
}

const RESOLVED_SHA: &str = "r3s0lv3d";

fn resolved_outcome() -> Outcome {
    Outcome::Resolved(Resolved {
        tip: RESOLVED_SHA.into(),
        files: vec![
            FileProof {
                path: "spira/lib.sh".into(),
                against_onto: "onto-diff".into(),
                against_certified: "cert-diff".into(),
            },
            FileProof {
                path: "Cargo.lock".into(),
                against_onto: "o2".into(),
                against_certified: "c2".into(),
            },
        ],
    })
}

#[test_id(t75mm25)]
#[test]
fn a_conflict_the_round_resolves_is_judged_on_the_resolution() {
    let f = Fake::new();
    *f.merge.borrow_mut() = Merge::Conflict(vec!["spira/lib.sh".into(), "Cargo.lock".into()]);
    *f.resolve.borrow_mut() = Ok(resolved_outcome());
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert!(
        f.verdict_line().contains("VERDICT=PASS"),
        "{}",
        f.verdict_line()
    );
    assert!(!f.ran.borrow().is_empty(), "the trial ran");
    assert_eq!(f.checkouts.borrow()[0], RESOLVED_SHA);
    let e = f.stderr();
    assert!(
        e.contains("resolved-conflict") && e.contains("spira/lib.sh") && e.contains("Cargo.lock"),
        "{e}"
    );
    assert!(e.contains("resolved by the round's rules onto"), "{e}");
}

#[test_id(txegl4j)]
#[test]
fn a_conflict_the_rules_cannot_settle_is_no_rebase_with_the_hunks_quoted_and_no_trial() {
    let f = Fake::new();
    *f.merge.borrow_mut() = Merge::Conflict(vec!["spira/lib.sh".into()]);
    assert_eq!(f.run(), FAIL);
    assert!(
        f.verdict_line().contains("reason=no-rebase"),
        "{}",
        f.verdict_line()
    );
    let e = f.stderr();
    assert!(
        e.contains("rebase-conflict:")
            && e.contains("<<<<<<< ours")
            && e.contains("gate:   spira/lib.sh"),
        "{e}"
    );
    assert!(
        e.find("<<<<<<< ours").unwrap() < e.find("gate:   spira/lib.sh").unwrap(),
        "{e}"
    );
    assert!(f.ran.borrow().is_empty());
}

#[test_id(texxqe7)]
#[test]
fn a_resolver_that_cannot_run_is_no_verdict_never_a_fail() {
    let f = Fake::new();
    *f.merge.borrow_mut() = Merge::Conflict(vec!["spira/lib.sh".into()]);
    *f.resolve.borrow_mut() = Err("cannot create the scratch worktree".into());
    assert_eq!(f.run(), NOVERDICT);
    assert!(
        f.verdict_line().contains("reason=merge-failed"),
        "{}",
        f.verdict_line()
    );
    assert!(f.ran.borrow().is_empty());
}

#[test_id(twoc9zp)]
#[test]
fn a_merge_that_cannot_be_computed_is_no_verdict() {
    let f = Fake::new();
    *f.merge.borrow_mut() = Merge::Failed("boom".into());
    assert_eq!(f.run(), NOVERDICT);
    assert!(f.verdict_line().contains("reason=merge-failed"));
}

#[test_id(tm4h437)]
#[test]
fn a_stale_branch_is_judged_as_the_merge_commit() {
    let f = Fake::new();
    assert_eq!(f.run(), PASS);
    assert_eq!(
        f.checkouts.borrow()[0],
        MERGE_SHA,
        "the gate tree is the merge"
    );
    assert_eq!(
        f.env_of(0, "SPIRA_GATE_BRANCH"),
        MERGE_SHA,
        "testenv builds the merge"
    );
    assert_eq!(
        f.env_of(0, "SPIRA_GATE_SELECT_HEAD"),
        BR,
        "selection still reads the branch's changes"
    );
    assert_eq!(f.env_of(0, "SPIRA_GATE_BASE"), BASE);
    assert!(f
        .verdict_line()
        .starts_with("gate: VERDICT=PASS reason=pass"));
    assert!(f
        .stderr()
        .contains("gate PASS covered suites: test-a.sh,test-b.sh"));
}

#[test_id(tzn4oh2)]
#[test]
fn a_current_branch_is_judged_as_itself() {
    let f = Fake::new();
    f.ancestor.set(true);
    assert_eq!(f.run(), PASS);
    assert_eq!(f.checkouts.borrow()[0], BR);
    assert_eq!(f.env_of(0, "SPIRA_GATE_BRANCH"), BR);
}

#[test_id(tpo7xbh)]
#[test]
fn the_gate_command_gets_the_launcher_path_set_outright_from_spira_release() {
    let f = Fake::new();
    f.ancestor.set(true);
    f.put_var(
        "PATH",
        "inherited/.cargo/bin:checkout/target/release:usr/bin",
    );
    assert_eq!(f.run(), PASS);
    assert_eq!(
        f.env_of(0, "PATH"),
        format!(
            "rel/bin:rel/spira:{}:{}:{}",
            spira_config::spira_env_bin("fixture-home"),
            system_paths::SYSTEM_PATH,
            ctx().var("SPIRA_PATH")
        ),
        "the release's bin/ and spira/, the pinned env bin, the system dirs, then the box's own tool tail — nothing inherited"
    );
    assert_eq!(f.env_of(0, "SPIRA_RELEASE"), "rel");
}

#[test_id(tqgayck)]
#[test]
fn a_step_command_path_holds_the_spira_env_bin_after_the_release_and_before_the_system_dirs() {
    let f = Fake::new();
    f.ancestor.set(true);
    assert_eq!(f.run(), PASS);
    assert_eq!(f.env_of(0, "GATE_STEP_JOBS"), "8");
    let path = f.env_of(0, "PATH");
    let env_bin = spira_config::spira_env_bin("fixture-home");
    let dirs: Vec<&str> = path.split(':').collect();
    let at = |d: &str| {
        dirs.iter()
            .position(|x| *x == d)
            .unwrap_or_else(|| panic!("{d} not in {path}"))
    };
    assert!(at("rel/spira") < at(&env_bin), "{path}");
    assert!(
        at(&env_bin) < at(system_paths::SYSTEM_PATH.split(':').next().unwrap()),
        "{path}"
    );
}

#[test_id(tdfo29g)]
#[test]
fn the_trial_env_carries_spira_toml_so_the_box_tools_a_suites_step_runs_can_resolve_config() {
    let f = Fake::new();
    f.ancestor.set(true);
    f.put_var("SPIRA_TOML", "box/spira.toml");
    assert_eq!(f.run(), PASS);
    assert_eq!(f.env_of(0, "SPIRA_TOML"), "box/spira.toml");
}

#[test_id(t7ak8vp)]
#[test]
fn the_gated_item_reaches_the_gate_string_and_the_unit_phases_env() {
    let f = Fake::new();
    f.ancestor.set(true);
    f.put_var("SPIRA_GATE_BEAD", "sp-a");
    assert_eq!(f.run(), PASS);
    assert_eq!(f.env_of(0, "SPIRA_GATE_BEAD"), "sp-a");

    let f = unit_fake(&["gate/src/x.rs"]);
    f.put_var("SPIRA_GATE_BEAD", "sp-a");
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (0, "build-fence: make build ok".into()));
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    let n = f.cmds.borrow().len();
    for i in [0, n - 1] {
        assert_eq!(
            f.env_of(i, "SPIRA_GATE_BEAD"),
            "sp-a",
            "step {i}: the gate string and the unit phases both name the item"
        );
    }
}

#[test_id(t6392xf)]
#[test]
fn a_path_tail_entry_inside_a_release_is_no_verdict_naming_it_and_nothing_runs() {
    let f = Fake::new();
    f.ancestor.set(true);
    f.put_var("SPIRA_PATH", "x/spira-releases/def/bin");
    assert_eq!(f.run(), NOVERDICT);
    assert!(
        f.verdict_line().contains("reason=release-unset"),
        "{}",
        f.verdict_line()
    );
    assert!(f.stderr().contains("spira-releases"), "{}", f.stderr());
    assert!(f.ran.borrow().is_empty(), "no gate command ran");
}

#[test_id(tek2k23)]
#[test]
fn an_unset_target_cap_is_no_verdict_naming_it_and_nothing_runs() {
    let f = Fake::new();
    f.ancestor.set(true);
    f.put_var("SPIRA_GATE_TARGET_CAP_MIB", "");
    assert_eq!(f.run(), NOVERDICT);
    assert!(
        f.verdict_line().contains("reason=target-cap-unset"),
        "{}",
        f.verdict_line()
    );
    assert!(
        f.stderr().contains("SPIRA_GATE_TARGET_CAP_MIB"),
        "{}",
        f.stderr()
    );
    assert!(f.ran.borrow().is_empty(), "no gate command ran");
}

#[test_id(tmxj65u)]
#[test]
fn an_unset_spira_release_is_no_verdict_naming_it_and_nothing_runs() {
    let f = Fake::new();
    f.ancestor.set(true);
    f.put_var("SPIRA_RELEASE", "");
    assert_eq!(f.run(), NOVERDICT);
    assert!(
        f.verdict_line().contains("reason=release-unset"),
        "{}",
        f.verdict_line()
    );
    assert!(f.stderr().contains("SPIRA_RELEASE is not set"));
    assert!(f.ran.borrow().is_empty(), "no gate command ran");
}

#[test_id(thmxdhb)]
#[test]
fn an_empty_home_is_no_verdict_naming_it_and_nothing_runs() {
    let f = Fake::new();
    f.ancestor.set(true);
    f.put_var("HOME", "");
    assert_eq!(f.run(), NOVERDICT);
    assert!(
        f.verdict_line().contains("reason=release-unset"),
        "{}",
        f.verdict_line()
    );
    assert!(f.stderr().contains("HOME is not set"), "{}", f.stderr());
    assert!(f.ran.borrow().is_empty(), "no gate command ran");
}

// covers: UC-gate-verdict-05
#[test_id(tg5sj8j)]
#[test]
fn layer_one_reads_the_merged_content() {
    let f = Fake::new();
    f.blobs
        .borrow_mut()
        .insert(format!("{MERGE_SHA}:spira/x.sh"), b"if then".to_vec());
    f.blobs
        .borrow_mut()
        .insert(format!("{BR}:spira/x.sh"), b"true".to_vec());
    f.bash_n_bad.borrow_mut().insert(b"if then".to_vec());
    assert_eq!(f.run(), FAIL);
    assert!(f.verdict_line().contains("reason=syntax"));
    assert!(f
        .stderr()
        .contains("gate: spira/x.sh fails bash -n\nline 1: syntax error"));
}

// covers: UC-gate-verdict-05
#[test_id(t5wg6oq)]
#[test]
fn beads_data_in_the_merged_tree_is_refused() {
    let f = Fake::new();
    *f.beads.borrow_mut() = ".beads/issues.jsonl\n".into();
    assert_eq!(f.run(), FAIL);
    assert!(f.stderr().contains("gate:   .beads/issues.jsonl"));
    assert!(f.verdict_line().contains("reason=beads-data"));
}

// ---------------------------------------------------------------------------- the trial

#[test_id(tpecqak)]
#[test]
fn branch_red_on_a_green_base_is_the_branchs() {
    let f = Fake::new();
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, "test-a.sh ok\ntest-b.sh RED".into()));
    assert_eq!(f.run(), FAIL);
    assert_eq!(
        f.verdict_line(),
        "gate: VERDICT=FAIL reason=branch-red branch=spira/sp-a repo=spira suite=test-b.sh",
        "{}",
        f.stderr()
    );
    assert!(f
        .stderr()
        .contains("the same command passes against local/main"));
    assert_eq!(
        f.checkouts.borrow()[..],
        [MERGE_SHA.to_string(), BASE.to_string()]
    );
    assert_eq!(
        f.env_of(1, "SPIRA_VERDICT_REPEAT_CONSIDERED"),
        "base trial — confirming whether base is independently red"
    );
    assert_eq!(f.removed_trees.get(), 1, "a red tree is removed");
    assert_eq!(f.lc.borrow().len(), 0, "no bead, no certification event");
}

#[test_id(tw3m5ef)]
#[test]
fn a_red_tip_that_is_a_rounds_merge_says_so_and_names_its_parents() {
    let f = Fake::new();
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, "test-b.sh RED".into()));
    assert_eq!(f.run(), FAIL);
    assert!(!f.stderr().contains("conflict-resolution merge"));

    let f = Fake::new();
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, "test-b.sh RED".into()));
    *f.round_merge.borrow_mut() = Some(vec!["own0".into(), "round1".into()]);
    assert_eq!(f.run(), FAIL);
    assert!(
        f.stderr()
            .contains("a round's conflict-resolution merge of own0 and round1"),
        "{}",
        f.stderr()
    );
}

#[test_id(tctp413)]
#[test]
fn a_red_the_base_shares_is_the_bases() {
    let f = Fake::new();
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, "test-b.sh RED".into()));
    f.runs
        .borrow_mut()
        .insert(BASE.into(), (1, "test-b.sh RED\ntest-c.sh RED".into()));
    assert_eq!(f.run(), PASS);
    assert_eq!(
        f.verdict_line(),
        "gate: VERDICT=PASS reason=pass branch=spira/sp-a repo=spira suite=test-b.sh"
    );
    let e = f.stderr();
    assert!(
        e.contains(
            "gate: inherited, not judged (red on local/main too, so not this branch's): test-b.sh"
        ) && e.contains("gate: local/main is red on: test-b.sh test-c.sh"),
        "{e}"
    );
}

#[test_id(tecc05p)]
#[test]
fn a_red_only_on_the_branch_is_the_branchs_even_on_a_red_base() {
    let f = Fake::new();
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, "test-b.sh RED\ntest-d.sh RED".into()));
    f.runs
        .borrow_mut()
        .insert(BASE.into(), (1, "test-b.sh RED\ntest-d.sh ok".into()));
    assert_eq!(f.run(), FAIL);
    let e = f.stderr();
    assert!(e.contains("red on this branch and not on local/main: test-d.sh\ngate: inherited, not judged (red on local/main too): test-b.sh"), "{e}");
    assert!(f.verdict_line().ends_with("suite=test-d.sh"));
}

#[test_id(tetkzrk)]
#[test]
fn the_record_lists_only_the_steps_the_branch_is_charged_with() {
    let f = Fake::new();
    f.put_var("SPIRA_GATE_BEAD", "sp-a");
    f.runs.borrow_mut().insert(
        MERGE_SHA.into(),
        (
            1,
            "test-b.sh RED\nboom-b\ngate-step RED rc=1 :: test-b.sh\ntest-d.sh RED\nboom-d\ngate-step RED rc=1 :: test-d.sh".into(),
        ),
    );
    f.runs.borrow_mut().insert(
        BASE.into(),
        (
            1,
            "test-b.sh RED\ntest-d.sh ok\nboom-b\ngate-step RED rc=1 :: test-b.sh".into(),
        ),
    );
    assert_eq!(f.run(), FAIL, "{}", f.stderr());
    let records = f.digests.borrow();
    let record = records.last().expect("a red records its failure");
    assert!(record.contains("STEP test-d.sh\n"), "{record}");
    assert!(!record.contains("STEP test-b.sh"), "{record}");
    assert!(
        record.contains("why inherited from the base, not charged to this branch: test-b.sh\n"),
        "{record}"
    );
}

// ------------------------------------------- each red judged on the base on that suite (sp-hh5h0)

const SUITE: &str = "test-gate-verdict.sh";

fn red(suite: &str) -> String {
    format!("  {suite:<32} RED     rc=1 after 31s")
}

fn meter_row(f: &Fake) -> String {
    f.appended.borrow().last().cloned().unwrap_or_default()
}

/// The incident (gate.log 2026-09-29T19:45:58Z, concierge/sp-b4oct): the landing ref moved
/// between the branch trial and the base trial. The base trial must judge the commit the
/// merge was cut from, where the suite is red too — not the ref's new tip, which fixed it.
#[test_id(tvi51cj)]
#[test]
fn the_base_trial_judges_the_base_the_merge_was_cut_from() {
    let f = Fake::new();
    *f.landref_tips.borrow_mut() = vec!["old-base".into(), "new-base".into()];
    f.runs.borrow_mut().insert(
        MERGE_SHA.into(),
        (1, format!("  test-a.sh ok\n{}", red(SUITE))),
    );
    f.runs.borrow_mut().insert(
        "old-base".into(),
        (1, format!("  test-a.sh ok\n{}", red(SUITE))),
    );
    f.runs.borrow_mut().insert(
        "new-base".into(),
        (0, format!("  test-a.sh ok\n  {SUITE} ok")),
    );
    assert_eq!(f.run(), PASS);
    assert_eq!(
        f.verdict_line(),
        format!("gate: VERDICT=PASS reason=pass branch=spira/sp-a repo=spira suite={SUITE}")
    );
    assert_eq!(
        f.checkouts.borrow()[..],
        [MERGE_SHA.to_string(), "old-base".to_string()],
        "the base trial checks out the pinned commit"
    );
    assert_eq!(f.env_of(0, "SPIRA_GATE_BASE"), "old-base");
    assert_eq!(f.env_of(1, "SPIRA_GATE_BASE"), "old-base");
    assert_eq!(f.env_of(1, "SPIRA_GATE_BRANCH"), "old-base");
}

#[test_id(t5s13l6)]
#[test]
fn the_transcript_names_the_landing_commit_the_branch_was_merged_onto_not_the_one_the_ref_moved_to()
{
    let f = Fake::new();
    *f.landref_tips.borrow_mut() = vec!["old-base".into(), "new-base".into()];
    assert_eq!(f.run(), PASS);
    let err = f.stderr();
    assert!(err.lines().any(|l| l == "gate: BASE=old-base"), "{err}");
    assert!(!err.contains("new-base"), "{err}");
}

/// Acceptance 1: the branch trial and the base trial are both red on the same suite.
#[test_id(t9gqlpt)]
#[test]
fn the_same_suite_red_on_the_branch_and_the_base_is_base_red() {
    let f = Fake::new();
    f.runs.borrow_mut().insert(
        MERGE_SHA.into(),
        (1, format!("  test-a.sh ok\n{}", red(SUITE))),
    );
    f.runs
        .borrow_mut()
        .insert(BASE.into(), (1, format!("  test-a.sh ok\n{}", red(SUITE))));
    assert_eq!(f.run(), PASS);
    assert!(
        f.stderr().contains("gate: inherited, not judged"),
        "{}",
        f.stderr()
    );
    assert!(f.verdict_line().ends_with(&format!("suite={SUITE}")));
    assert_eq!(
        f.ran.borrow().len(),
        2,
        "the branch trial and the base trial"
    );
}

/// A real-looking git tree id (40 hex chars). The default fixture's `tree-of-<rev>` stands in
/// for the base tree everywhere else.
const BASE_TREE_HEX: &str = "0123456789abcdef0123456789abcdef01234567";

/// A red suite the base does not have is the branch's own; nothing to run on the base.
#[test_id(tuqrrsi)]
#[test]
fn a_red_suite_the_base_lacks_is_the_branchs_without_a_re_run() {
    let f = Fake::new();
    f.base_lacks.borrow_mut().insert("test-new.sh".into());
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, red("test-new.sh")));
    f.runs
        .borrow_mut()
        .insert(BASE.into(), (0, "  test-a.sh ok".into()));
    assert_eq!(f.run(), FAIL);
    assert!(f.verdict_line().ends_with("suite=test-new.sh"));
    assert_eq!(f.cmds.borrow().len(), 2);
}

#[test_id(tewap5e)]
#[test]
fn a_base_that_only_timed_out_proves_nothing() {
    let f = Fake::new();
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, "test-b.sh TIMEOUT".into()));
    f.runs
        .borrow_mut()
        .insert(BASE.into(), (1, "test-b.sh TIMEOUT".into()));
    assert_eq!(f.run(), NOVERDICT);
    assert!(f
        .stderr()
        .contains("base trial timed out on test-b.sh — no verdict for spira/sp-a."));
}

/// Fences are not charged to the deadline, so only the gate timeout can end the base trial:
/// its rc 124 leaves the base untestable, it is no deadline.
#[test_id(tle0qeh)]
#[test]
fn a_base_trial_that_did_not_run_leaves_it_untestable() {
    let f = Fake::new();
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, "test-b.sh RED".into()));
    f.runs
        .borrow_mut()
        .insert(BASE.into(), (124, String::new()));
    assert_eq!(f.run(), NOVERDICT);
    assert!(
        f.verdict_line().contains("reason=base-untestable"),
        "{}",
        f.verdict_line()
    );
}

#[test_id(tbvpm8s)]
#[test]
fn a_deadline_or_harness_fault_is_not_a_red() {
    for (rc, out, reason) in [
        (124, "test-a.sh ok", "deadline"),
        (75, "", "harness-fault"),
        (
            1,
            "batch: harness fault — container died mid-batch (podman gone)",
            "harness-fault",
        ),
    ] {
        let f = Fake::new();
        f.runs
            .borrow_mut()
            .insert(MERGE_SHA.into(), (rc, out.into()));
        assert_eq!(f.run(), NOVERDICT, "{reason}");
        assert!(
            f.verdict_line().contains(&format!("reason={reason}")),
            "{}",
            f.verdict_line()
        );
        assert_eq!(f.ran.borrow().len(), 1, "no base trial for {reason}");
    }
}

#[test_id(t49ag95)]
#[test]
fn a_silent_red_still_shows_its_status() {
    let f = Fake::new();
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, "  ".into()));
    assert_eq!(f.run(), FAIL);
    assert!(f
        .stderr()
        .contains("(the command printed nothing; it exited 1)"));
}

// covers: UC-gate-verdict-06
#[test_id(t9oon4u)]
#[test]
fn an_empty_gate_string_passes_on_syntax() {
    let f = Fake::new();
    f.ctx.borrow_mut().as_mut().unwrap().gate_cmd = String::new();
    assert_eq!(f.run(), PASS);
    assert!(f.verdict_line().contains("reason=syntax-only"));
    assert!(f.ran.borrow().is_empty());
}

// covers: UC-gate-verdict-07
#[test_id(t9bxk79)]
#[test]
fn a_gate_string_naming_a_file_the_base_lacks_is_configuration() {
    let f = Fake::new();
    f.ctx.borrow_mut().as_mut().unwrap().gate_cmd = "bash spira/missing.sh".into();
    assert_eq!(f.run(), NOVERDICT);
    assert!(f.verdict_line().contains("reason=cmd-missing-file"));
}

// covers: UC-gate-verdict-25
#[test_id(tvu5zb7)]
#[test]
fn the_early_refusals() {
    let f = Fake::new();
    f.readable.borrow_mut().remove(Path::new("cfg/repo-map"));
    assert_eq!(f.run(), NOVERDICT);
    assert!(f.verdict_line().contains("reason=no-repo-map-file"));
    assert!(
        f.appended.borrow().is_empty(),
        "nothing to meter before the repository resolves"
    );

    let f = Fake::new();
    f.ctx.borrow_mut().as_mut().unwrap().repo_root = None;
    assert_eq!(f.run(), NOVERDICT);
    assert!(f.verdict_line().contains("reason=no-repo-map"));

    let f = Fake::new();
    f.ctx.borrow_mut().as_mut().unwrap().landref = None;
    assert_eq!(f.run(), NOVERDICT);
    assert!(f.verdict_line().contains("reason=no-base"));

    let f = Fake::new();
    {
        let mut c = f.ctx.borrow_mut();
        let c = c.as_mut().unwrap();
        c.landref = None;
        c.declared_base = "origin/trunk".into();
    }
    assert_eq!(f.run(), NOVERDICT);
    assert!(
        f.stderr().contains("declares base 'origin/trunk'"),
        "{}",
        f.stderr()
    );
    assert!(
        !f.stderr().contains("give it a `base` column"),
        "{}",
        f.stderr()
    );

    let f = Fake::new();
    *f.diff.borrow_mut() = Err("fatal: bad revision".into());
    assert_eq!(f.run(), NOVERDICT);
    assert!(f.verdict_line().contains("reason=no-diff"));

    let f = Fake::new();
    *f.ctx.borrow_mut() = Err("exit 96".into());
    assert_eq!(f.run(), NOVERDICT);
    assert!(f.verdict_line().contains("reason=lib-unavailable"));
}

// covers: UC-gate-verdict-05
#[test_id(t83ad5i)]
#[test]
fn skew_init_fault_and_foreign_harness() {
    let f = Fake::new();
    f.skew.set(3);
    assert_eq!(f.run(), NOVERDICT);
    assert!(f.verdict_line().contains("reason=skew-init-fault"));
    let f = Fake::new();
    f.skew.set(1);
    assert_eq!(f.run(), FAIL);
    assert!(f.verdict_line().contains("reason=foreign-harness"));
}

// covers: UC-gate-verdict-03
#[test_id(th3mi7i)]
#[test]
fn an_unreadable_repo_map_is_no_verdict_and_a_repo_absent_from_it_is_another() {
    let f = Fake::new();
    f.readable.borrow_mut().remove(Path::new("cfg/repo-map"));
    assert_eq!(f.run(), NOVERDICT);
    assert!(
        f.verdict_line().contains("reason=no-repo-map-file"),
        "{}",
        f.verdict_line()
    );
    assert!(
        f.ran.borrow().is_empty(),
        "no trial runs against a map that cannot be read"
    );

    let f = Fake::new();
    f.ctx.borrow_mut().as_mut().unwrap().repo_root = None;
    assert_eq!(f.run(), NOVERDICT);
    assert!(
        f.verdict_line().contains("reason=no-repo-map"),
        "{}",
        f.verdict_line()
    );
    assert!(
        !f.verdict_line().contains("no-repo-map-file"),
        "{}",
        f.verdict_line()
    );
}

// covers: UC-gate-verdict-04
#[test_id(tsav7l4)]
#[test]
fn an_unresolvable_branch_or_base_is_no_verdict_75_naming_the_range_the_repo_and_gits_line() {
    let f = Fake::new();
    *f.diff.borrow_mut() = Err("fatal: bad revision 'spira/sp-a'".into());
    assert_eq!(f.run(), 75);
    assert!(
        f.verdict_line().contains("reason=no-diff"),
        "{}",
        f.verdict_line()
    );
    let err = f.stderr();
    assert!(err.contains(&format!("{BASE}...{BR}")), "{err}");
    assert!(err.contains(" in spira "), "{err}");
    assert!(err.contains("fatal: bad revision 'spira/sp-a'"), "{err}");

    let f = Fake::new();
    f.ctx.borrow_mut().as_mut().unwrap().landref = None;
    assert_eq!(f.run(), 75);
    assert!(
        f.verdict_line().contains("reason=no-base"),
        "{}",
        f.verdict_line()
    );
}

// covers: UC-gate-verdict-05
#[test_id(tj2nio1)]
#[test]
fn a_missing_exclude_or_skew_tool_is_no_verdict_not_a_pass() {
    let f = Fake::new();
    f.readable.borrow_mut().remove(Path::new("h/exclude.sh"));
    assert_eq!(f.run(), NOVERDICT);
    assert!(
        f.verdict_line().contains("reason=missing-exclude"),
        "{}",
        f.verdict_line()
    );
    assert!(f.ran.borrow().is_empty());

    let f = Fake::new();
    f.readable.borrow_mut().remove(Path::new("h/skew"));
    assert_eq!(f.run(), NOVERDICT);
    assert!(
        f.verdict_line().contains("reason=missing-skew"),
        "{}",
        f.verdict_line()
    );
    assert!(f.ran.borrow().is_empty());
}

// covers: UC-gate-verdict-05
#[test_id(tj23wqi)]
#[test]
fn beads_data_anywhere_in_the_branch_tree_fails_though_the_diff_does_not_name_it() {
    let f = Fake::new();
    *f.diff.borrow_mut() = Ok("src/a.rs\n".into());
    *f.beads.borrow_mut() = "deep/nested/.beads/issues.jsonl\n".into();
    assert_eq!(f.run(), FAIL);
    assert!(
        f.verdict_line().contains("reason=beads-data"),
        "{}",
        f.verdict_line()
    );
    assert!(
        f.stderr().contains("deep/nested/.beads/issues.jsonl"),
        "{}",
        f.stderr()
    );
}

// covers: UC-gate-verdict-07
#[test_id(tsrktr9)]
#[test]
fn a_gate_command_runs_once_the_file_it_names_is_on_the_base() {
    let f = Fake::new();
    f.ctx.borrow_mut().as_mut().unwrap().gate_cmd = "bash spira/present.sh".into();
    f.prints("spira/present.sh", &["present"]);
    assert_eq!(f.run(), PASS);
    assert_eq!(f.ran.borrow().len(), 1, "the command ran");
}

// covers: UC-gate-verdict-25
#[test_id(tyzwtje)]
#[test]
fn a_verdict_after_the_lock_counts_once_and_a_death_by_signal_too() {
    let f = Fake::new();
    assert_eq!(f.run(), PASS);
    assert_eq!(f.appended.borrow().len(), 1, "{:?}", f.appended.borrow());

    let f = Fake::new();
    f.admission_free.set(false);
    f.signal.set(true);
    assert_eq!(f.run(), NOVERDICT);
    assert_eq!(f.appended.borrow().len(), 1, "{:?}", f.appended.borrow());
}

#[test_id(te1bwfk)]
#[test]
fn phantom_bead_id_fails_and_store_fault_is_no_verdict() {
    let f = Fake::new();
    f.cite.set(3);
    assert_eq!(f.run(), FAIL);
    assert!(f.verdict_line().contains("reason=phantom-bead-id"));
    let f = Fake::new();
    f.cite.set(2);
    assert_eq!(f.run(), NOVERDICT);
    assert!(f.verdict_line().contains("reason=commit-cite-fault"));
}

#[test_id(tb1daun)]
#[test]
fn the_gate_and_submit_judge_the_same_messages_alike() {
    // spira-lc's `cite-check` and `work submit` both run `spira_config::cite::phantoms` and map
    // a phantom to 3, a store that cannot answer to 2; the gate is fed those codes here.
    let held = ["sp-real1".to_string()];
    for (message, refused) in [
        ("sp-real1: x\n\nanswers sp-a and sp-b", false),
        ("sp-real1: x\n\nsee sp-zzzzzz", true),
        ("sp-real1: x\n\nsee sp-real1", false),
    ] {
        let commits = vec![("0123456789abcdef".to_string(), message.to_string())];
        let found = spira_config::cite::phantoms(&commits, "sp", &mut |ids| {
            Ok(ids.iter().filter(|i| held.contains(i)).cloned().collect())
        })
        .unwrap();
        let f = Fake::new();
        f.cite.set(if found.is_empty() { 0 } else { 3 });
        assert_eq!(f.run() == FAIL, refused, "{message}");
        assert_eq!(!found.is_empty(), refused, "{message}");
    }
    let f = Fake::new();
    f.cite.set(2);
    assert_eq!(
        f.run(),
        NOVERDICT,
        "a store that cannot answer is no verdict, as it is CANNOT_TELL at submit"
    );
}

// ---------------------------------------------------------------------------- cache & key

fn key_for(f: &Fake, ejected: &str, bead: &str) -> String {
    key::gate_key(&key::KeyInputs {
        repo: "spira",
        tree: "mergedtree",
        files: &f.diff.borrow().clone().unwrap(),
        cmd: "bash spira/fence.sh && run-suites",
        harness_h: "harness",
        bead,
        ejected,
        deny: "",
        policy: "",
    })
}

#[test_id(t3cqqe5)]
#[test]
fn a_pass_is_cached_under_the_merged_tree() {
    let f = Fake::new();
    assert_eq!(f.run(), PASS);
    let (p, entry) = f.written.borrow()[0].clone();
    assert_eq!(
        p,
        PathBuf::from(format!("{RUN}/verdicts/{}", key_for(&f, "", "none")))
    );
    assert!(
        entry.contains("by=spira/sp-a\n")
            && entry.contains("suites=test-a.sh,test-b.sh\n")
            && entry.contains("at=1000007\n"),
        "{entry}"
    );
    assert_eq!(f.removed_trees.get(), 0, "a passing tree is kept for cargo");
}

#[test_id(tuy110r)]
#[test]
fn a_fresh_cached_pass_skips_admission_and_the_trial() {
    let f = Fake::new();
    let k = key_for(&f, "", "none");
    f.files.borrow_mut().insert(
        PathBuf::from(format!("{RUN}/verdicts/{k}")),
        key::render_entry(
            "2026-09-28T00:00:00Z",
            999_000,
            "dwarf",
            "spira",
            BR,
            "test-a.sh",
        ),
    );
    f.admission_free.set(false);
    assert_eq!(f.run(), PASS);
    assert!(f.verdict_line().contains("reason=cached"));
    assert!(
        f.stderr()
            .contains("already passed spira's gate at 2026-09-28T00:00:00Z (dwarf)")
            && f.stderr().contains("covered suites: test-a.sh")
    );
    assert!(f.ran.borrow().is_empty() && f.checkouts.borrow().is_empty());
    assert!(f.appended.borrow()[0].contains("rc=0 cached test_clock=0s\n"));
}

#[test_id(tjt2eoz)]
#[test]
fn a_stale_cached_pass_runs_again() {
    let f = Fake::new();
    f.put_var("SPIRA_VERDICT_TTL", "10");
    let k = key_for(&f, "", "none");
    f.files.borrow_mut().insert(
        PathBuf::from(format!("{RUN}/verdicts/{k}")),
        key::render_entry("w", 999_000, "b", "spira", BR, "-"),
    );
    assert_eq!(f.run(), PASS);
    assert!(f.verdict_line().contains("reason=pass"));
}

#[test_id(tvwlvj2)]
#[test]
fn only_a_pass_is_cached() {
    let f = Fake::new();
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, "test-b.sh RED".into()));
    f.run();
    assert!(
        f.written
            .borrow()
            .iter()
            .all(|(p, _)| p.to_string_lossy().contains("verdicts/red/")),
        "{:?}",
        f.written.borrow()
    );
}

/// A trial output declaring what `sop` answered about one runbook, and the gate's later reading.
fn shelf_line(answer: &str) -> String {
    let argv = ["sop", "alert-runbooks", "--shelf", "alarm-new"];
    spira_config::gate_input::Input::answered(answer, argv.map(String::from).to_vec()).line()
}

fn shelf_now(f: &Fake, answer: Option<&str>) {
    let key = "sop alert-runbooks --shelf alarm-new".to_string();
    match answer {
        Some(a) => f.answers.borrow_mut().insert(key, a.to_string()),
        None => f.answers.borrow_mut().remove(&key),
    };
}

/// The next run of `f` finds what this one kept, and starts its own record of commands.
fn keep_verdicts(f: &Fake) {
    for (p, c) in f.written.take() {
        f.files.borrow_mut().insert(p, c);
    }
    f.ran.borrow_mut().clear();
}

#[test_id(tre9dk1)]
#[test]
fn a_red_is_repeated_until_an_outside_input_it_judged_from_changes() {
    let f = Fake::new();
    f.put_var("SPIRA_VERDICT_TTL", "86400");
    let missing = shelf_line("alarm-new missing");
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, format!("{missing}\nred")));
    shelf_now(&f, Some("alarm-new missing"));
    assert_eq!(f.run(), FAIL, "{}", f.stderr());

    keep_verdicts(&f);
    assert_eq!(f.run(), FAIL);
    assert!(f.ran.borrow().is_empty(), "{:?}", f.ran.borrow());

    keep_verdicts(&f);
    shelf_now(&f, Some("alarm-new held"));
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (0, shelf_line("alarm-new held")));
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert!(!f.ran.borrow().is_empty());
}

#[test_id(tk3v8wa)]
#[test]
fn a_kept_green_and_its_fences_pass_are_judged_again_when_the_input_changed_or_cannot_be_read() {
    for now in [Some("alarm-new missing"), None] {
        let f = fences_fake(&["Cargo.lock"]);
        f.put_var("SPIRA_VERDICT_TTL", "86400");
        // A fences pass is kept only under a tree that reads as an object id.
        for rev in [format!("{MERGE_SHA}^{{tree}}"), "HEAD^{tree}".into()] {
            f.objects.borrow_mut().insert(rev, "a".repeat(40));
        }
        *f.base_tree_override.borrow_mut() = Some("a".repeat(40));
        f.runs
            .borrow_mut()
            .insert(MERGE_SHA.into(), (0, shelf_line("alarm-new held")));
        shelf_now(&f, Some("alarm-new held"));
        assert_eq!(f.run(), PASS, "{}", f.stderr());
        keep_verdicts(&f);
        assert!(
            f.files
                .borrow()
                .keys()
                .any(|p| p.to_string_lossy().contains("verdicts/fences/")),
            "a fences pass was kept"
        );
        assert_eq!(f.run(), PASS);
        assert!(f.ran.borrow().is_empty(), "{:?}", f.ran.borrow());

        keep_verdicts(&f);
        shelf_now(&f, now);
        f.runs
            .borrow_mut()
            .insert(MERGE_SHA.into(), (1, shelf_line("alarm-new missing")));
        assert_eq!(f.run(), FAIL, "{}", f.stderr());
    }
}

#[test_id(tkf4kqk)]
#[test]
fn a_red_is_answered_from_its_record_and_does_not_run_again() {
    let f = Fake::new();
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, "test-b.sh RED".into()));
    let first = f.run();
    let (p, entry) = f
        .written
        .borrow()
        .iter()
        .find(|(p, _)| p.to_string_lossy().contains("verdicts/red/"))
        .cloned()
        .expect("a red record");
    let line = f.verdict_line();
    let g = Fake::new();
    g.put_var("SPIRA_VERDICT_TTL", "86400");
    let entry = entry
        .lines()
        .map(|l| {
            if l.starts_with("at=") {
                "at=999999".to_string()
            } else {
                l.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    g.files.borrow_mut().insert(p, entry);
    assert_eq!(g.run(), first);
    assert!(g.ran.borrow().is_empty(), "{:?}", g.ran.borrow());
    assert!(
        g.verdict_line().contains("reason=branch-red") || line.contains("reason=base-red"),
        "{}",
        g.verdict_line()
    );
    assert!(g
        .written
        .borrow()
        .iter()
        .all(|(p, _)| !p.to_string_lossy().contains("verdicts/red/")));
    let log = g.appended.borrow()[0].clone();
    assert!(
        log.contains(" replayed=") && log.contains("replayed=key:"),
        "{log}"
    );
    let err = g.stderr();
    assert!(err.contains("queue absolve"), "{err}");
    assert!(err.contains(&format!("when {BASE} moves")), "{err}");
}

#[test_id(t5tqinx)]
#[test]
fn a_red_recorded_before_the_base_moved_is_not_replayed_after() {
    let f = Fake::new();
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, "test-b.sh RED".into()));
    f.run();
    let (p, entry) = f
        .written
        .borrow()
        .iter()
        .find(|(p, _)| p.to_string_lossy().contains("verdicts/red/"))
        .cloned()
        .expect("a red record");
    let g = Fake::new();
    g.put_var("SPIRA_VERDICT_TTL", "86400");
    *g.merge.borrow_mut() = Merge::Clean("a-merged-tree-after-the-base-moved".into());
    let entry = entry
        .lines()
        .map(|l| {
            if l.starts_with("at=") {
                "at=999999".to_string()
            } else {
                l.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    g.files.borrow_mut().insert(p, entry);
    g.run();
    assert!(!g.ran.borrow().is_empty(), "the moved base is judged again");
    assert!(
        !g.appended.borrow()[0].contains("replayed"),
        "{}",
        g.appended.borrow()[0]
    );
}

#[test_id(t84w535)]
#[test]
fn a_red_recorded_before_the_deny_list_changed_is_not_replayed_after() {
    let f = Fake::new();
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, "test-b.sh RED".into()));
    f.run();
    let (p, entry) = f
        .written
        .borrow()
        .iter()
        .find(|(p, _)| p.to_string_lossy().contains("verdicts/red/"))
        .cloned()
        .expect("a red record");
    let g = Fake::new();
    g.put_var("SPIRA_VERDICT_TTL", "86400");
    *g.deny.borrow_mut() = Ok("disabled\ttest:t0pab00\tsp-x\t9999999999\n".into());
    let entry = entry
        .lines()
        .map(|l| {
            if l.starts_with("at=") {
                "at=999999".to_string()
            } else {
                l.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    g.files.borrow_mut().insert(p, entry);
    g.run();
    assert!(
        !g.ran.borrow().is_empty(),
        "a changed deny list is judged again"
    );
    assert!(
        !g.appended.borrow()[0].contains("replayed"),
        "{}",
        g.appended.borrow()[0]
    );
}

#[test_id(t656a61)]
#[test]
fn a_red_recorded_before_a_row_was_repointed_to_the_gated_item_is_not_replayed_after() {
    let list = |owner: &str| format!("disabled\ttest:t0pab00\t{owner}\t9999999999\n");
    let f = Fake::new();
    f.put_var("SPIRA_GATE_BEAD", "sp-a");
    *f.deny.borrow_mut() = Ok(list("sp-other"));
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, "test-b.sh RED".into()));
    f.run();
    let (p, entry) = f
        .written
        .borrow()
        .iter()
        .find(|(p, _)| p.to_string_lossy().contains("verdicts/red/"))
        .cloned()
        .expect("a red record");
    let g = Fake::new();
    g.put_var("SPIRA_GATE_BEAD", "sp-a");
    g.put_var("SPIRA_VERDICT_TTL", "86400");
    *g.deny.borrow_mut() = Ok(list("sp-a"));
    let entry = entry
        .lines()
        .map(|l| {
            if l.starts_with("at=") {
                "at=999999".to_string()
            } else {
                l.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    g.files.borrow_mut().insert(p, entry);
    g.run();
    assert!(
        !g.ran.borrow().is_empty(),
        "a row the item now owns changes what its tree is judged by"
    );
}

#[test_id(tjheo9s)]
#[test]
fn a_red_gate_hands_the_lifecycle_the_deny_list_it_judged_under_and_prints_it() {
    let list = "disabled\ttest:t0pab00\tsp-x\t9999999999\n";
    let f = Fake::new();
    f.put_var("SPIRA_GATE_BEAD", "sp-a");
    *f.deny.borrow_mut() = Ok(list.to_string());
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, "test-b.sh RED".into()));
    f.run();
    let id = spira_config::unit_tier::DenyList::parse(list)
        .unwrap()
        .judged_id("sp-a");
    assert!(
        f.stderr().contains(&format!("gate: deny judged {id}")),
        "{}",
        f.stderr()
    );
    assert_eq!(
        f.lc_denies.borrow().last(),
        Some(&id),
        "{:?}",
        f.lc.borrow()
    );
}

#[test_id(t5a1ykw)]
#[test]
fn a_red_recorded_under_the_same_denied_tests_is_replayed_whatever_the_header_bead_or_expiry() {
    let f = Fake::new();
    *f.deny.borrow_mut() = Ok(
        "# test-registry deny-list at=1 rows=1\ndisabled\ttest:t0pab00\tsp-x\t9999999999\n".into(),
    );
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, "test-b.sh RED".into()));
    f.run();
    let (p, entry) = f
        .written
        .borrow()
        .iter()
        .find(|(p, _)| p.to_string_lossy().contains("verdicts/red/"))
        .cloned()
        .expect("a red record");
    let g = Fake::new();
    g.put_var("SPIRA_VERDICT_TTL", "86400");
    *g.deny.borrow_mut() = Ok(
        "# test-registry deny-list at=2 rows=1\ndisabled\ttest:t0pab00\tsp-y\t8888888888\n".into(),
    );
    let entry = entry
        .lines()
        .map(|l| {
            if l.starts_with("at=") {
                "at=999999".to_string()
            } else {
                l.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    g.files.borrow_mut().insert(p, entry);
    g.run();
    assert!(
        g.appended.borrow()[0].contains("replayed=key:"),
        "{}",
        g.appended.borrow()[0]
    );
}

#[test_id(terk6ed)]
#[test]
fn a_red_recorded_under_another_gate_is_not_replayed_and_the_tip_is_judged_again() {
    let f = Fake::new();
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, "test-b.sh RED".into()));
    f.run();
    let (p, entry) = f
        .written
        .borrow()
        .iter()
        .find(|(p, _)| p.to_string_lossy().contains("verdicts/red/"))
        .cloned()
        .expect("a red record");
    let g = Fake::new();
    g.harness.set("a-gate-that-changed");
    g.put_var("SPIRA_VERDICT_TTL", "86400");
    let entry = entry
        .lines()
        .map(|l| {
            if l.starts_with("at=") {
                "at=999999".to_string()
            } else {
                l.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    g.files.borrow_mut().insert(p, entry);
    assert_eq!(g.run(), PASS);
    assert!(!g.ran.borrow().is_empty(), "the changed gate ran the tip");
    assert!(
        !g.appended.borrow()[0].contains("replayed"),
        "{}",
        g.appended.borrow()[0]
    );
}

#[test_id(t0nt5zr)]
#[test]
fn forgetting_a_tip_removes_the_red_recorded_for_it_and_no_other() {
    let f = Fake::new();
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, "test-b.sh RED".into()));
    f.run();
    let entry = f
        .written
        .borrow()
        .iter()
        .find(|(p, _)| p.to_string_lossy().contains("verdicts/red/"))
        .map(|(_, e)| e.clone())
        .expect("a red record");
    let tip = entry
        .lines()
        .find_map(|l| l.strip_prefix("tip="))
        .expect("the entry names its tip")
        .to_string();
    assert!(!tip.is_empty() && tip != "-");
    let tmp = testkit::TempDir::new("redcache-forget");
    let dir = tmp.to_path_buf();
    let red = dir.join("red");
    std::fs::create_dir_all(&red).unwrap();
    std::fs::write(red.join("aaa"), &entry).unwrap();
    std::fs::write(
        red.join("bbb"),
        entry.replace(&format!("tip={tip}"), "tip=other"),
    )
    .unwrap();
    assert_eq!(crate::redcache::forget_tip(&dir, &tip), 1);
    assert!(!red.join("aaa").exists() && red.join("bbb").exists());
}

// ---------------------------------------------------------------------------- ejected suites

#[test_id(tgb4qb1)]
#[test]
fn ejected_suites_come_from_the_ejected_file() {
    let f = Fake::new();
    f.put_var("SPIRA_GATE_BEAD", "sp-a");
    f.files.borrow_mut().insert(
        PathBuf::from(format!("{RUN}/ejected/sp-a")),
        "test-x.sh,test-y.sh\nignored\n".into(),
    );
    assert_eq!(f.run(), PASS);
    assert_eq!(
        f.written.borrow()[0].0,
        PathBuf::from(format!(
            "{RUN}/verdicts/{}",
            key_for(&f, "test-x.sh,test-y.sh", "sp-a")
        ))
    );
}

#[test_id(to66wr1)]
#[test]
fn a_sidecar_under_the_retired_landstate_ledger_is_not_read() {
    // sp-2c1n0: the ledger is deleted; a stale `<id>.ejected` left under it forces nothing.
    let f = Fake::new();
    f.put_var("SPIRA_GATE_BEAD", "sp-a");
    f.files.borrow_mut().insert(
        PathBuf::from(format!("{RUN}/landstate/sp-a.ejected")),
        "test-z.sh\n".into(),
    );
    assert_eq!(f.run(), PASS);
    assert_eq!(
        f.written.borrow()[0].0,
        PathBuf::from(format!("{RUN}/verdicts/{}", key_for(&f, "", "sp-a")))
    );
}

// ---------------------------------------------------------------------------- admission & lock

#[test_id(tajpxl5)]
#[test]
fn admission_times_out_as_no_verdict() {
    let f = Fake::new();
    f.admission_free.set(false);
    f.put_var("SPIRA_GATE_LOCK_WAIT", "5");
    assert_eq!(f.run(), NOVERDICT);
    assert!(f
        .stderr()
        .contains("all 2 host-wide gate admission slots busy for 5s"));
    assert!(f.ran.borrow().is_empty());
}

#[test_id(tgadm01)]
#[test]
fn a_gate_the_worker_admitted_takes_no_pool_slot_and_waits_for_none() {
    let f = Fake::new();
    f.admission_free.set(false);
    f.put_var("SPIRA_GATE_LOCK_WAIT", "5");
    f.put_var(
        spira_config::admission::CALLER_ENV,
        spira_config::admission::WORKER_CALLER,
    );
    f.put_var("SPIRA_VERDICT_TTL", "86400");
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert!(f.admission_who.borrow().is_empty());
    assert!(!f.stderr().contains("waiting for a gate slot"));
}

#[test_id(t62rsdx)]
#[test]
fn a_full_gate_pool_is_said_naming_its_holders_and_a_taken_slot_names_the_branch() {
    let f = Fake::new();
    f.admission_free.set(false);
    f.put_var("SPIRA_GATE_LOCK_WAIT", "5");
    assert_eq!(f.run(), NOVERDICT);
    assert_eq!(
        f.stderr()
            .matches("gate: waiting for a gate slot: 2 of 2 held by fake")
            .count(),
        1,
        "{}",
        f.stderr()
    );
    // POSITIVE CONTROL: a free pool says nothing about waiting, records who holds the slot, and
    // every command the trial runs inherits the gate's admission.
    let g = Fake::new();
    g.put_var("SPIRA_VERDICT_TTL", "86400");
    assert_eq!(g.run(), PASS);
    assert!(!g.stderr().contains("waiting for a gate slot"));
    assert_eq!(
        g.admission_who.borrow().first().map(String::as_str),
        Some(BR)
    );
    assert_eq!(g.env_of(0, "SPIRA_ADMISSION"), "gate");
}

#[test_id(tetj8f8)]
#[test]
fn a_held_tree_times_out_and_meters_the_wait() {
    let f = Fake::new();
    f.lock_free.set(false);
    f.put_var("SPIRA_GATE_LOCK_WAIT", "3");
    assert_eq!(f.run(), NOVERDICT);
    assert!(f.verdict_line().contains("reason=lock-timeout"));
    let row = f.appended.borrow()[0].clone();
    assert!(row.contains("waited=3s ran=0s rc=75 lock-timeout"), "{row}");
    assert_eq!(
        f.removed_trees.get(),
        0,
        "a tree it never held is not removed"
    );
}

#[test_id(tpljjxu)]
#[test]
fn a_timed_out_gate_says_it_is_a_queue_not_a_fault_and_leaves_the_holders_tree() {
    let f = Fake::new();
    f.lock_free.set(false);
    f.put_var("SPIRA_GATE_LOCK_WAIT", "2");
    assert!(
        f.exists(&Path::new(GATE_TREE).join(".git")),
        "the holder's tree is registered"
    );
    assert_eq!(f.run(), NOVERDICT);
    assert!(
        f.stderr().contains("not a fault in the branch"),
        "{}",
        f.stderr()
    );
    assert_eq!(f.removed_trees.get(), 0);
    assert!(
        f.ran.borrow().is_empty(),
        "a gate that never got the tree judged nothing"
    );
}

#[test_id(tevuqvc)]
#[test]
fn a_lockfile_that_cannot_be_opened_is_no_verdict_no_lockfile() {
    let f = Fake::new();
    f.lock_open.set(false);
    assert_eq!(f.run(), NOVERDICT);
    assert!(
        f.verdict_line().contains("reason=no-lockfile"),
        "{}",
        f.verdict_line()
    );
    assert!(
        f.stderr().contains("cannot open the gate tree's lock"),
        "{}",
        f.stderr()
    );
    assert_eq!(f.removed_trees.get(), 0);
    assert!(f.ran.borrow().is_empty());
}

#[test_id(tlkwhwz)]
#[test]
fn gates_on_different_branches_lock_different_trees_and_one_branch_locks_one() {
    let lock_of = |branch: &str| {
        let f = Fake::new();
        f.run_on(branch, false);
        let lock = f
            .locks_opened
            .borrow()
            .first()
            .cloned()
            .expect("a lock was opened");
        lock
    };
    let a = lock_of("spira/sp-a");
    let b = lock_of("spira/sp-b");
    assert_eq!(a, PathBuf::from("run/worktree/.gate.spira.spira-sp-a.lock"));
    assert_eq!(b, PathBuf::from("run/worktree/.gate.spira.spira-sp-b.lock"));
    assert_eq!(
        a,
        lock_of("spira/sp-a"),
        "the same branch always contends for the same lock"
    );
}

#[test_id(tas4dem)]
#[test]
fn a_gate_that_waits_for_its_branchs_tree_meters_the_wait_and_then_judges_it() {
    let f = Fake::new();
    f.lock_busy_tries.set(3);
    f.put_var("SPIRA_GATE_LOCK_WAIT", "60");
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert!(
        f.stderr()
            .contains(&format!("gate: waited 3s for {GATE_TREE}")),
        "{}",
        f.stderr()
    );
    let row = f.appended.borrow()[0].clone();
    assert!(
        row.contains("waited=3s") && row.contains("waited_ms=3000"),
        "{row}"
    );
}

#[test_id(tn6y733)]
#[test]
fn a_gate_that_never_waited_for_its_tree_meters_no_wait() {
    let f = Fake::new();
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert!(!f.stderr().contains("gate: waited"), "{}", f.stderr());
    let row = f.appended.borrow()[0].clone();
    assert!(
        row.contains("waited=0s") && !row.contains("waited_ms="),
        "{row}"
    );
}

#[test_id(tgykx3n)]
#[test]
fn a_passing_gate_keeps_its_tree_and_a_red_one_removes_it() {
    let pass = Fake::new();
    assert_eq!(pass.run(), PASS, "{}", pass.stderr());
    assert_eq!(
        pass.removed_trees.get(),
        0,
        "a pass keeps the tree for the next gate's checkout"
    );
    let red = Fake::new();
    red.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, "  test-a.sh RED rc=1".into()));
    red.runs
        .borrow_mut()
        .insert(BASE.into(), (0, "test-a.sh ok".into()));
    assert_eq!(red.run(), FAIL, "{}", red.stderr());
    assert_eq!(
        red.removed_trees.get(),
        1,
        "a red gate removes the tree it held"
    );
}

#[test_id(t0o8zgr)]
#[test]
fn a_tree_that_cannot_be_checked_out_is_no_verdict_tree_unidentified_and_is_removed() {
    let f = Fake::new();
    f.put_var("SPIRA_GATE_BEAD", "sp-a");
    *f.checkout_err.borrow_mut() = Some("gate: worktree add failed".into());
    assert_eq!(f.run(), NOVERDICT);
    let explained = f.kept_logs.borrow()[0].1[0].1.clone();
    assert_eq!(explained, b"gate: worktree add failed");
    assert!(f.stderr().contains("gate: worktree add failed"));
    assert!(
        f.verdict_line().contains("reason=tree-unidentified"),
        "{}",
        f.verdict_line()
    );
    assert!(f.ran.borrow().is_empty());
    assert_eq!(
        f.removed_trees.get(),
        1,
        "the half-made tree is this process's to remove"
    );
}

#[test_id(twjqjoz)]
#[test]
fn a_tree_that_was_never_created_is_not_removed() {
    let f = Fake::new();
    f.worktree.set(false);
    *f.checkout_err.borrow_mut() = Some("gate: worktree add failed".into());
    assert_eq!(f.run(), NOVERDICT);
    assert_eq!(f.removed_trees.get(), 0, "nothing to deregister");
}

#[test_id(t0ql1rj)]
#[test]
fn a_signal_is_no_verdict() {
    let f = Fake::new();
    f.admission_free.set(false);
    f.signal.set(true);
    assert_eq!(f.run(), NOVERDICT);
    assert!(f.verdict_line().contains("reason=died"));
}

// --------------------------------------------- admission is visible, logged, re-read (sp-q20wb)
//
// sp-f4ig1 (landed after this bead, concurrently) owns the wait/holder-naming messages now —
// `admission_wait_line`, backed by `spira_config::admission` — so the fake here is a stub
// (`format!("waiting for a gate slot: {par} of {par} held by fake")`) and holder-naming
// itself is tested in that crate, not here. What stays this bead's own to prove: the wait is
// announced at all (not silent), gate.log's `waited=` covers admission, and the live
// re-read of the pool's size (`certify_par_live`) reaches an already-waiting gate.

/// The wait is announced once, not once per second: a gate held for a while does not spam.
#[test_id(tnnmo2u)]
#[test]
fn the_waiting_message_prints_exactly_once() {
    let f = Fake::new();
    f.admission_free.set(false);
    f.put_var("SPIRA_GATE_LOCK_WAIT", "3");
    f.run();
    let waits = f
        .stderr()
        .lines()
        .filter(|l| l.starts_with("gate: waiting for a gate slot"))
        .count();
    assert_eq!(waits, 1, "{}", f.stderr());
}

/// Being admitted after a real wait is also announced — and the wait reaches gate.log's
/// `waited=`, which used to measure only the tree-lock wait and read 0 for a gate that had
/// in fact queued for admission.
#[test_id(tag1s3e)]
#[test]
fn an_admission_wait_is_announced_when_admitted_and_logged_as_waited() {
    let f = Fake::new();
    f.admission_free_after.set(2); // both slots busy for exactly one full pass, then free
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert!(
        f.stderr()
            .contains("gate: admitted to a gate slot after 1s"),
        "{}",
        f.stderr()
    );
    let row = f.appended.borrow()[0].clone();
    assert!(row.contains("waited=1s"), "{row}");
}

/// A gate that never has to wait for admission announces neither message — the fast path
/// prints exactly what it always did.
#[test_id(tswyxmz)]
#[test]
fn an_instant_admission_announces_nothing() {
    let f = Fake::new();
    assert_eq!(f.run(), PASS);
    assert!(!f.stderr().contains("gate: waiting for a gate slot"));
    assert!(!f.stderr().contains("gate: admitted to a gate slot"));
}

/// sp-q20wb: raising the limit in the config document while a gate already waits must reach
/// it — the frozen `Ctx.SPIRA_CERTIFY_PAR` (conf.sh's export at this process's own start)
/// cannot. Fixture: slots 1-2 (the frozen par) are permanently busy; slot 3 is the only free
/// one, and only appears once the live config is read as 3 — one poll after the first,
/// standing in for "the operator edits the config while this gate is already waiting."
#[test_id(tssws7s)]
#[test]
fn a_limit_raised_in_the_live_config_admits_an_already_waiting_gate() {
    let f = Fake::new();
    f.admission_only_slot_free.set(Some(3));
    f.certify_par_live_after.set(1); // first poll still sees the frozen par (2)
    f.certify_par_live.set(Some(3)); // every poll after that sees the raised one
    f.put_var("SPIRA_GATE_LOCK_WAIT", "5");
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert!(
        f.stderr()
            .contains("gate: waiting for a gate slot: 2 of 2 held by fake"),
        "the first poll still used the frozen par of 2: {}",
        f.stderr()
    );
    assert!(
        f.stderr()
            .contains("gate: admitted to a gate slot after 1s"),
        "the second poll saw the raised par (3) and slot 3 was free: {}",
        f.stderr()
    );
}

// ---------------------------------------------------------------------------- the finish

#[test_id(t1ngk8r)]
#[test]
fn the_meter_row_and_yield_on_a_pass() {
    let f = Fake::new();
    f.run();
    assert_eq!(
        f.appended.borrow()[0],
        "2026-09-29T00:00:00Z spira spira/sp-a waited=0s ran=7s rc=0 pass compose=suites(mode) phases=gate:7 deny_list=1000000/e3b0c44298fc test_clock=7s\n",
        "the composition and its phase walls trail the reason (sp-2ghui)"
    );
    assert_eq!(
        f.yields.borrow()[0],
        [RUN, "pass", "spira", BR, "tree-of-spira/sp-a"]
    );
}

#[test_id(tkk6b7c)]
#[test]
fn a_red_certification_carries_the_failed_step_and_its_last_message_line() {
    let f = Fake::new();
    f.put_var("SPIRA_GATE_BEAD", "sp-a");
    f.runs.borrow_mut().insert(
        MERGE_SHA.into(),
        (
            1,
            "gate-step RED rc=1 :: fence-f\n  test-s1.sh RED rc=1 after 3s".into(),
        ),
    );
    f.runs.borrow_mut().insert(BASE.into(), (0, String::new()));
    f.run();
    let lc = f.lc.borrow()[0].clone();
    assert_eq!(lc[2], "red", "{lc:?}");
    assert!(
        !lc[4].is_empty() && lc[5].contains("test-s1.sh RED"),
        "{lc:?}"
    );
}

#[test_id(tf201gh)]
#[test]
fn a_red_fence_certifies_with_its_message_when_the_message_precedes_the_gate_step_line() {
    let f = Fake::new();
    f.put_var("SPIRA_GATE_BEAD", "sp-a");
    let out =
        "gate fixture-config: complete.toml does not resolve\ngate-step RED rc=1 :: fixture-config";
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, out.into()));
    f.runs.borrow_mut().insert(BASE.into(), (0, String::new()));
    f.run();
    let lc = f.lc.borrow()[0].clone();
    assert_eq!(
        (lc[4].as_str(), lc[5].as_str()),
        (
            "fixture-config",
            "gate fixture-config: complete.toml does not resolve"
        ),
        "{lc:?}"
    );
}

#[test_id(t0g3wmg)]
#[test]
fn a_branch_red_row_carries_its_red_unit_and_line_and_a_pass_row_carries_neither() {
    let f = Fake::new();
    f.put_var("SPIRA_GATE_BEAD", "sp-a");
    let out = "bwrap: execvp cargo: No such file or directory\ngate-step RED rc=1 :: unit-tests";
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, out.into()));
    f.runs.borrow_mut().insert(BASE.into(), (0, String::new()));
    f.run();
    let v = tsd_row(&f);
    assert_eq!(
        (v["status"].as_str(), v["reason"].as_str()),
        (Some("FAIL"), Some("branch-red")),
        "{v}"
    );
    assert_eq!(
        (v["red_unit"].as_str(), v["red_line"].as_str()),
        (
            Some("unit-tests"),
            Some("bwrap: execvp cargo: No such file or directory")
        )
    );
    let f = unit_fake(&["spira-config/src/lib.rs"]);
    assert_eq!(f.run(), PASS);
    let v = tsd_row(&f);
    assert_eq!(
        (v["red_unit"].as_str(), v["red_line"].as_str()),
        (Some(""), Some(""))
    );
}

#[test_id(tv4eoc4)]
#[test]
fn certification_events_follow_the_outcome() {
    for (rc, out, base, want) in [
        (0, "test-a.sh ok", 0, "pass"),
        (1, "test-b.sh RED", 0, "red"),
        (75, "", 0, "infra"),
    ] {
        let f = Fake::new();
        f.put_var("SPIRA_GATE_BEAD", "sp-a");
        f.runs
            .borrow_mut()
            .insert(MERGE_SHA.into(), (rc, out.into()));
        f.runs.borrow_mut().insert(
            BASE.into(),
            (
                base,
                if base == 0 {
                    "test-b.sh ok".to_string()
                } else {
                    out.to_string()
                },
            ),
        );
        f.run();
        let lc = f.lc.borrow()[0].clone();
        assert_eq!(
            lc[..3],
            ["sp-a".to_string(), BR.to_string(), want.to_string()],
            "{lc:?}"
        );
        if want == "pass" {
            assert_eq!(lc[3], key_for(&f, "", "sp-a"));
        }
    }
}

#[test_id(to8i1t7)]
#[test]
fn a_red_gate_hands_its_failing_output_to_the_bead_before_certifying() {
    let f = Fake::new();
    f.put_var("SPIRA_GATE_BEAD", "sp-a");
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, "test-a.sh ok\ntest-b.sh RED".into()));
    f.run();
    let got = f.failures.borrow();
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!((got[0].0.as_str(), got[0].1.as_str()), ("sp-a", BR));
    assert!(got[0].3.contains("test-b.sh"), "{:?}", got[0].3);
}

#[test_id(t80tai6)]
#[test]
fn a_red_and_a_passing_verdict_on_a_bead_tip_each_keep_one_send_back_entry_holding_the_message() {
    for (rc, out) in [(1, "test-a.sh ok\ntest-b.sh RED"), (0, "test-a.sh ok")] {
        let f = Fake::new();
        f.put_var("SPIRA_GATE_BEAD", "sp-a");
        f.runs
            .borrow_mut()
            .insert(MERGE_SHA.into(), (rc, out.into()));
        f.run();
        let kept = f.kept_logs.borrow();
        assert_eq!(kept.len(), 1, "rc {rc}: {kept:?}");
        assert_eq!(kept[0].0, vec!["sp-a".to_string()]);
        assert_eq!(kept[0].1.len(), 1);
        assert_eq!(kept[0].1[0].0, "trial.out");
        let text = String::from_utf8(kept[0].1[0].1.clone()).unwrap();
        assert!(text.contains("test-a.sh"), "{text}");
        if rc == 1 {
            assert_eq!(text, f.failures.borrow()[0].3, "the verdict's message");
            let digest = f.digests.borrow()[0].clone();
            assert!(digest.contains("work logs gate-1-0 trial.out"), "{digest}");
        }
    }
}

#[test_id(tm17dao)]
#[test]
fn a_green_gate_records_no_failure() {
    let f = Fake::new();
    f.put_var("SPIRA_GATE_BEAD", "sp-a");
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (0, "test-a.sh ok".into()));
    f.run();
    assert!(f.failures.borrow().is_empty());
}

#[test_id(tqn3b5q)]
#[test]
fn a_pass_the_row_refuses_for_its_tip_says_so_in_gate_log() {
    let f = Fake::new();
    f.put_var("SPIRA_GATE_BEAD", "sp-a");
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (0, "test-a.sh ok".into()));
    f.runs.borrow_mut().insert(BASE.into(), (0, String::new()));
    *f.lifecycle.borrow_mut() = Some(crate::lc_fixture::LcFixture::with_row(
        "sp-a",
        lifecycle::bead::BeadState::Submitted,
        "9b8e",
    ));
    f.run();
    let rows = f.appended.borrow().clone();
    assert!(
        rows.iter().any(|r| r.contains("tip-mismatch")
            && r.contains("tested=spira/sp-a")
            && r.contains("held=9b8e")),
        "{rows:?}"
    );

    let g = Fake::new();
    g.put_var("SPIRA_GATE_BEAD", "sp-a");
    g.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (0, "test-a.sh ok".into()));
    g.runs.borrow_mut().insert(BASE.into(), (0, String::new()));
    g.run();
    assert!(
        !g.appended
            .borrow()
            .iter()
            .any(|r| r.contains("tip-mismatch")),
        "no refusal, no note"
    );
}

#[test_id(tk9hkxg)]
#[test]
fn a_fail_with_no_message_is_downgraded() {
    use crate::engine::{outcome, settle, Verdict};
    let v = |st: i32, r: &str, m: &str| Verdict {
        status: st,
        reason: r.into(),
        msg: m.into(),
        inherited: Vec::new(),
    };
    let d = settle(v(FAIL, "syntax", " \n"));
    assert_eq!(
        (d.status, d.reason.as_str()),
        (NOVERDICT, "no-evidence:syntax")
    );
    assert!(!d.msg.is_empty());
    assert_eq!(
        settle(v(FAIL, "branch-red", "x")),
        v(FAIL, "branch-red", "x")
    );
    assert_eq!(
        settle(v(NOVERDICT, "tree-unidentified", "")),
        v(NOVERDICT, "tree-unidentified", "")
    );
    assert_eq!(
        settle(v(PASS, "syntax-only", "")),
        v(PASS, "syntax-only", "")
    );
    assert_eq!(settle(v(BASEFAIL, "base-red", "")).status, BASEFAIL);
    assert_eq!(
        [outcome(0), outcome(1), outcome(2), outcome(75), outcome(76)],
        ["PASS", "FAIL", "FAIL", "NO_VERDICT", "BASE_FAIL"]
    );
}

// ---------------------------------------------------------------------------- composition (sp-2ghui)

/// `cargo metadata --no-deps` JSON for members at `/t/<name>` with the named path deps.
fn metadata_json(members: &[(&str, &[&str])]) -> String {
    let pkgs: Vec<String> = members
        .iter()
        .map(|(n, deps)| {
            let d: Vec<String> = deps
                .iter()
                .map(|x| format!(r#"{{"name":"{x}","path":"/t/{x}"}}"#))
                .collect();
            format!(
                r#"{{"id":"{n} (path+file:///t/{n})","name":"{n}","manifest_path":"/t/{n}/Cargo.toml","dependencies":[{}],"targets":[{{"kind":["lib"]}},{{"kind":["bin"]}},{{"kind":["test"]}}]}}"#,
                d.join(",")
            )
        })
        .collect();
    let ids: Vec<String> = members
        .iter()
        .map(|(n, _)| format!(r#""{n} (path+file:///t/{n})""#))
        .collect();
    format!(
        r#"{{"workspace_root":"/t","workspace_members":[{}],"packages":[{}]}}"#,
        ids.join(","),
        pkgs.join(",")
    )
}

fn unit_fake(paths: &[&str]) -> Fake {
    let f = Fake::new();
    *f.mode.borrow_mut() = Ok(GateMode::Unit);
    *f.touched.borrow_mut() = Ok(paths
        .iter()
        .map(|p| Changed {
            path: p.to_string(),
            exec: false,
        })
        .collect());
    f
}

fn meter(f: &Fake) -> String {
    f.appended.borrow().last().cloned().unwrap_or_default()
}

#[test_id(tordbhg)]
#[test]
fn the_gate_log_says_how_much_of_ran_went_before_the_first_phase_and_after_the_verdict() {
    let f = unit_fake(&["spira-config/src/lib.rs"]);
    f.target_secs.set((40, 900));
    assert_eq!(f.run(), PASS);
    let m = meter(&f);
    assert!(m.contains(" outside=setup:40,wrapup:900"), "{m}");
}

#[test_id(t2i3uew)]
#[test]
fn the_gate_log_names_the_seconds_of_the_take_on_and_hand_on_of_the_build_directory() {
    let f = unit_fake(&["spira-config/src/lib.rs"]);
    f.target_secs.set((40, 900));
    assert_eq!(f.run(), PASS);
    let m = meter(&f);
    assert!(
        m.contains(" outside=setup:40,wrapup:900,take_on:40,hand_on:900"),
        "{m}"
    );
}

#[test_id(tpbw4k7)]
#[test]
fn a_wait_for_a_running_prebuild_is_its_own_field_and_not_in_the_take_on() {
    let f = unit_fake(&["spira-config/src/lib.rs"]);
    f.target_secs.set((40, 900));
    f.prebuild_wait.set(25);
    assert_eq!(f.run(), PASS);
    let m = meter(&f);
    assert!(
        m.contains(" outside=setup:40,wrapup:900,take_on:15,hand_on:900,prebuild_wait:25"),
        "{m}"
    );
}

#[test_id(toow3ak)]
#[test]
fn a_prebuild_of_a_tree_its_round_built_hands_that_build_on_and_compiles_nothing() {
    let f = Fake::new();
    f.claim.replace(Some(BASE.into()));
    assert_eq!(crate::engine::prebuild(&f, "h".into(), None), 0);
    assert_eq!(
        f.round_asked.borrow().as_slice(),
        &[(BASE.to_string(), format!("tree-of-{BASE}"))]
    );
    assert!(f.cmds.borrow().is_empty(), "{:?}", f.cmds.borrow());
    assert!(f.ran.borrow().is_empty());
    assert!(f
        .err
        .borrow()
        .iter()
        .any(|l| l.contains("nothing compiled")));
}

#[test_id(ts9g8tp)]
#[test]
fn a_prebuild_with_no_round_build_logs_why_it_compiles() {
    let f = Fake::new();
    f.claim.replace(Some(BASE.into()));
    *f.round_build.borrow_mut() = Err("the round ran on a VM".into());
    crate::engine::prebuild(&f, "h".into(), None);
    let said = f.err.borrow();
    assert!(
        said.iter()
            .any(|l| l.contains("compiling") && l.contains("the round ran on a VM")),
        "{said:?}"
    );
}

#[test_id(tbwpis1)]
#[test]
fn a_unit_builds_with_timings_and_the_gate_log_and_run_row_say_where_the_build_went() {
    let f = unit_fake(&["spira-config/src/lib.rs"]);
    *f.timing_report.borrow_mut() = Some(
        r#"<td>Fresh units:</td><td>3</td><td>Dirty units:</td><td>7</td>
const UNIT_DATA = [{"name":"runtime","target":"","start":4.2,"duration":88.4},{"name":"gate","target":" gate \"bin\" (test)","start":90.0,"duration":31.0}];"#
            .into(),
    );
    assert_eq!(f.run(), PASS);
    assert!(
        f.cmds
            .borrow()
            .iter()
            .any(|c| c.contains("cargo test --no-run") && c.contains(" --timings")),
        "{:?}",
        f.cmds.borrow()
    );
    let m = meter(&f);
    assert!(
        m.contains(" compiled=7 fresh=3 slowest=runtime/lib:88.4@4.2,gate/bin-test:31.0@90.0"),
        "{m}"
    );
    assert!(m.contains(" twice=0"), "{m}");
    assert!(
        f.tsd.borrow().iter().any(|r| r.contains("\"compiled\":7")),
        "{:?}",
        f.tsd.borrow()
    );
    assert!(f
        .written
        .borrow()
        .iter()
        .any(|(p, c)| p.to_string_lossy().contains("cargo-timing") && c.contains("UNIT_DATA")));
}

#[test_id(tm6q0v3)]
#[test]
fn a_unit_with_test_bins_sums_the_timings_of_both_build_commands() {
    let f = unit_fake(&["spira-config/src/lib.rs"]);
    let meta = metadata_json(&[
        ("gate", &[]),
        ("spira-config", &[]),
        ("queue", &["spira-config"]),
    ])
    .replace(
        r#""name":"queue","#,
        r#""name":"queue","metadata":{"spira":{"test-bins":["gate"]}},"#,
    );
    f.metadata.borrow_mut().insert(MERGE_SHA.into(), Ok(meta));
    *f.timing_report.borrow_mut() = Some(
        r#"<td>Fresh units:</td><td>3</td><td>Dirty units:</td><td>7</td>
const UNIT_DATA = [{"name":"runtime","target":"","start":4.2,"duration":88.4}];"#
            .into(),
    );
    assert_eq!(f.run(), PASS);
    let cmds = f.cmds.borrow().clone();
    let builds: Vec<&String> = cmds.iter().filter(|c| c.contains("--timings")).collect();
    assert_eq!(builds.len(), 2, "{cmds:?}");
    assert!(
        builds[0].contains("cargo build --timings")
            && builds[0].ends_with("-p queue -p spira-config -p gate --bins"),
        "{builds:?}"
    );
    assert!(
        builds[1].contains("cargo test --no-run --timings"),
        "{builds:?}"
    );
    let m = meter(&f);
    assert!(m.contains(" compiled=14 fresh=6 "), "{m}");
    assert!(m.contains(" twice=1"), "{m}");
}

/// The summed walls of the `build` phases the gate.log row names.
fn build_phase_secs(f: &Fake) -> u64 {
    let m = meter(f);
    let phases = m
        .split_once(" phases=")
        .unwrap_or_else(|| panic!("{m}"))
        .1
        .split(' ')
        .next()
        .unwrap();
    phases
        .split(',')
        .filter_map(|p| p.strip_prefix("build:"))
        .map(|s| s.parse::<u64>().unwrap())
        .sum()
}

#[test_id(tp8sop7)]
#[test]
fn a_passing_unit_gate_notes_its_build_phases_seconds_once_as_the_lease_folders_first_build() {
    let f = unit_fake(&["spira-config/src/lib.rs"]);
    f.phase_secs.set(7);
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    let secs = build_phase_secs(&f);
    assert_eq!(secs, 7, "{}", meter(&f));
    assert_eq!(
        *f.first_builds.borrow(),
        [(PathBuf::from(GATE_TREE).join("target/debug"), secs)]
    );
}

#[test_id(tuoj7ij)]
#[test]
fn a_unit_gate_with_two_build_commands_notes_their_sum_once() {
    let f = unit_fake(&["spira-config/src/lib.rs"]);
    f.phase_secs.set(7);
    let meta = metadata_json(&[
        ("gate", &[]),
        ("spira-config", &[]),
        ("queue", &["spira-config"]),
    ])
    .replace(
        r#""name":"queue","#,
        r#""name":"queue","metadata":{"spira":{"test-bins":["gate"]}},"#,
    );
    f.metadata.borrow_mut().insert(MERGE_SHA.into(), Ok(meta));
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert_eq!(build_phase_secs(&f), 14, "{}", meter(&f));
    assert_eq!(f.built_notes.get(), 1, "once, after the last build");
    assert_eq!(
        *f.first_builds.borrow(),
        [(PathBuf::from(GATE_TREE).join("target/debug"), 14)]
    );
}

#[test_id(taznl9x)]
#[test]
fn a_unit_gate_whose_build_fails_notes_no_first_build() {
    let f = unit_fake(&["spira-config/src/lib.rs"]);
    f.phase_secs.set(7);
    f.unit_runs.borrow_mut().insert(
        (MERGE_SHA.into(), "build"),
        (101, "error: could not compile".into()),
    );
    assert_eq!(f.run(), FAIL, "{}", f.stderr());
    assert_eq!(f.built_notes.get(), 0, "nothing built is shared");
    assert!(
        f.first_builds.borrow().is_empty(),
        "{:?}",
        f.first_builds.borrow()
    );
}

#[test_id(tp9y2yy)]
#[test]
fn a_gate_that_runs_no_unit_build_notes_no_first_build_even_after_a_tools_build() {
    let fences = unit_fake(&["docs/x.md"]);
    fences.phase_secs.set(7);
    assert_eq!(fences.run(), PASS, "{}", fences.stderr());
    assert!(
        fences.first_builds.borrow().is_empty(),
        "{:?}",
        fences.first_builds.borrow()
    );

    let tools = fences_fake(&["Cargo.lock", "spira/lib.sh"]);
    tools.put_var("SPIRA_GATE_BEAD", "");
    tools.phase_secs.set(7);
    assert_eq!(tools.run(), PASS, "{}", tools.stderr());
    assert!(
        meter(&tools).contains(" phases=tools:7,fences:7"),
        "{}",
        meter(&tools)
    );
    assert!(
        tools.first_builds.borrow().is_empty(),
        "{:?}",
        tools.first_builds.borrow()
    );
}

#[test_id(tnpiai0)]
#[test]
fn a_unit_gate_records_the_test_phases_count_seconds_and_slowest_tests_beside_the_build() {
    let f = unit_fake(&["spira-config/src/lib.rs"]);
    f.phase_secs.set(7);
    f.unit_runs.borrow_mut().insert(
        (MERGE_SHA.into(), "test"),
        (
            0,
            "        PASS [   0.250s] ( 1/3) gate a::quick\n        PASS [   4.500s] ( 2/3) gate a::slow\n        PASS [   1.000s] ( 3/3) queue b::mid\n------------\n     Summary [   5.750s] 3 tests run: 3 passed, 0 skipped".into(),
        ),
    );
    assert_eq!(f.run(), PASS);
    let m = meter(&f);
    assert!(m.contains(" unit_build_secs=7 unit_run_secs=7 unit_tests=3 unit_slowest=gate/a::slow:4.5,queue/b::mid:1,gate/a::quick:0.25"), "{m}");
    let rows = f.tsd.borrow();
    let row = rows
        .iter()
        .find(|r| r.contains("\"unit_tests\""))
        .unwrap_or_else(|| panic!("{rows:?}"));
    for want in [
        "\"unit_tests\":3",
        "\"unit_run_secs\":7",
        "\"unit_build_secs\":7",
        "gate/a::slow:4.5,queue/b::mid:1,gate/a::quick:0.25",
    ] {
        assert!(row.contains(want), "{want} missing from {row}");
    }
}

const SPLIT_FIN: &str = "    Finished `test` profile [unoptimized + debuginfo] target(s) in";
const BUILT: &str = "   Compiling queue v0.1.0 (/t/queue)\n";

#[test_id(t8zd4t2)]
#[test]
fn a_unit_gate_splits_its_test_phase_into_compile_list_run_integration_and_other_seconds() {
    let f = unit_fake(&["spira-config/src/lib.rs"]);
    f.phase_secs.set(7);
    let out = format!(
        "{BUILT}{SPLIT_FIN} 3.00s\n     Summary [   1.000s] 2 tests run: 2 passed, 0 skipped\ngate-substep unit secs=5\n{BUILT}{SPLIT_FIN} 3.00s\ngate-substep integration secs=1\n"
    );
    f.unit_runs
        .borrow_mut()
        .insert((MERGE_SHA.into(), "test"), (0, out));
    assert_eq!(f.run(), PASS);
    let m = meter(&f);
    assert!(m.contains(" phases=fences:7,build:7,test-build:4,test-list:1,test:1,test-integration:0,test-other:1 "), "{m}");
    assert!(m.contains(" unit_run_secs=3 "), "{m}");
    assert!(!m.contains("test_recompiled"), "{m}");
}

#[test_id(twpxkuf)]
#[test]
fn a_test_phase_that_compiles_for_over_thirty_seconds_after_its_build_phase_is_marked_recompiled() {
    for (built, fin, want) in [
        (BUILT, "3m 27s", true),
        (BUILT, "0.50s", false),
        ("", "3m 27s", false),
    ] {
        let f = unit_fake(&["spira-config/src/lib.rs"]);
        f.phase_secs.set(300);
        let out = format!("{built}{SPLIT_FIN} {fin}\n     Summary [   1.000s] 2 tests run: 2 passed, 0 skipped\ngate-substep unit secs=250\n");
        f.unit_runs
            .borrow_mut()
            .insert((MERGE_SHA.into(), "test"), (0, out));
        assert_eq!(f.run(), PASS);
        assert_eq!(
            meter(&f).contains(" test_recompiled=1"),
            want,
            "{built}{fin}: {}",
            meter(&f)
        );
    }
}

#[test_id(tqa7c10)]
#[test]
fn a_test_phase_that_compiles_past_the_deadline_is_judged_on_its_tests_and_charged_for_them_only() {
    let f = unit_fake(&["spira-config/src/lib.rs"]);
    f.phase_secs.set(421);
    let out = format!("{BUILT}{SPLIT_FIN} 6m 40s\n     Summary [   1.000s] 2 tests run: 2 passed, 0 skipped\ngate-substep unit secs=410\n");
    f.unit_runs
        .borrow_mut()
        .insert((MERGE_SHA.into(), "test"), (0, out));
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    let m = meter(&f);
    assert!(m.contains(",test-build:400,"), "{m}");
    assert!(m.contains(" test_recompiled=1"), "{m}");
    assert!(m.contains(" test_clock=21s"), "{m}");
    assert!(m.contains(" unit_run_secs=21 "), "{m}");
    let phases = f.test_phases.borrow();
    assert_eq!(phases.len(), 1, "{phases:?}");
    assert_eq!(phases[0].1, 300);
    assert!(phases[0].0.parse::<u64>().unwrap() > 300, "{phases:?}");
}

#[test_id(tqa7c11)]
#[test]
fn a_test_phase_whose_tests_run_past_the_deadline_is_still_cut_and_answers_on_the_tests_that_finished(
) {
    let f = unit_fake(&["spira-config/src/lib.rs"]);
    f.phase_secs.set(700);
    let out = format!("{BUILT}{SPLIT_FIN} 6m 40s\n{CUT_AFTER_QUEUE_PASSED}");
    f.unit_runs
        .borrow_mut()
        .insert((MERGE_SHA.into(), "test"), (124, out));
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    let m = meter(&f);
    assert!(m.contains(" test_clock=300s"), "{m}");
    assert!(m.contains(",test-build:400,test:300"), "{m}");
    assert!(m.contains("left_to_round="), "{m}");
}

#[test_id(tlj8iz9)]
#[test]
fn a_gate_whose_test_phase_did_not_run_records_no_unit_timings() {
    let f = unit_fake(&["docs/x.md"]);
    assert_eq!(f.run(), PASS);
    assert!(!meter(&f).contains("unit_"), "{}", meter(&f));
    let rows = f.tsd.borrow();
    assert!(
        rows.iter()
            .any(|r| r.contains("\"unit_tests\":0") && r.contains("\"unit_slowest\":\"\"")),
        "{rows:?}"
    );
}

#[test_id(tr50aw7)]
#[test]
fn a_unit_gate_builds_every_dependent_whatever_a_stale_crate_cap_says_in_both_modes() {
    for mode in [GateMode::Unit, GateMode::Fences] {
        for cap in [Some("1"), None] {
            let f = unit_fake(&["spira-config/src/lib.rs"]);
            *f.mode.borrow_mut() = Ok(mode);
            if let Some(c) = cap {
                f.put_var("SPIRA_GATE_UNIT_MAX_CRATES", c);
            }
            assert_eq!(f.run(), PASS, "{}", f.stderr());
            assert!(
                f.cmds.borrow()[1].ends_with(
                    "--features integration --config profile.dev.incremental=false -p queue -p spira-config --tests --examples"
                ),
                "{mode:?} {cap:?}: {:?}",
                f.cmds.borrow()
            );
            assert!(
                !meter(&f).contains("compose=suites"),
                "{mode:?} {cap:?}: {}",
                meter(&f)
            );
        }
    }
}

#[test_id(ts5h8xe)]
#[test]
fn a_unit_gate_leaves_nothing_to_the_round_and_says_so_in_no_narrowing_line() {
    for mode in [GateMode::Unit, GateMode::Fences] {
        let f = unit_fake(&["spira-config/src/lib.rs"]);
        *f.mode.borrow_mut() = Ok(mode);
        f.put_var("SPIRA_GATE_UNIT_MAX_CRATES", "1");
        assert_eq!(f.run(), PASS, "{}", f.stderr());
        let e = f.stderr();
        assert!(e.contains("composition=unit"), "{e}");
        assert!(e.contains("2 crates: queue spira-config"), "{e}");
        assert!(!e.contains("narrowed past"), "{e}");
        assert!(!e.contains("not tested here"), "{e}");
    }
}

#[test_id(t4c9n2w)]
#[test]
fn a_unit_gate_on_a_decider_path_still_tests_the_simulation() {
    let f = unit_fake(&["deciders/hold/src/lib.rs"]);
    f.put_var("SPIRA_GATE_UNIT_MAX_CRATES", "1");
    let meta = metadata_json(&[
        ("gate", &[]),
        ("task-declaration", &[]),
        ("deciders", &["task-declaration"]),
        ("spira-runtime", &["deciders"]),
        ("spira-sim", &["spira-runtime"]),
    ]);
    f.metadata.borrow_mut().insert(MERGE_SHA.into(), Ok(meta));
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert!(
        f.cmds.borrow().iter().any(|c| c.contains("-p spira-sim")),
        "{:?}",
        f.cmds.borrow()
    );
    assert!(
        f.cmds
            .borrow()
            .iter()
            .any(|c| c.contains("-p spira-runtime")),
        "{:?}",
        f.cmds.borrow()
    );
}

#[test_id(tfre20v)]
#[test]
fn a_unit_gate_tests_every_dependent_of_a_changed_task_crate() {
    let f = unit_fake(&["tasks-batcher/src/lib.rs", "wide/src/lib.rs"]);
    f.put_var("SPIRA_GATE_UNIT_MAX_CRATES", "1");
    let meta = metadata_json(&[
        ("task-declaration", &[]),
        ("tasks-batcher", &["task-declaration"]),
        ("wide", &[]),
        ("driver", &["tasks-batcher"]),
        ("bystander", &["tasks-batcher"]),
        ("wide-user", &["wide"]),
    ]);
    f.metadata.borrow_mut().insert(MERGE_SHA.into(), Ok(meta));
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    let cmds = f.cmds.borrow().join("\n");
    assert!(cmds.contains("-p driver"), "{cmds}");
    assert!(cmds.contains("-p bystander"), "{cmds}");
    assert!(cmds.contains("-p wide-user"), "{cmds}");
    assert!(!f.stderr().contains("not tested here"), "{}", f.stderr());
}

#[test_id(t4jq2iu)]
#[test]
fn a_unit_gate_on_a_decider_path_tests_the_runtime_that_holds_the_read_check_and_fails_when_it_is_red(
) {
    let f = unit_fake(&["deciders/hold/src/lib.rs"]);
    f.put_var("SPIRA_GATE_UNIT_MAX_CRATES", "1");
    let meta = metadata_json(&[
        ("gate", &[]),
        ("task-declaration", &[]),
        ("deciders", &["task-declaration"]),
        ("spira-runtime", &["deciders"]),
        ("spira-sim", &["spira-runtime"]),
    ]);
    f.metadata.borrow_mut().insert(MERGE_SHA.into(), Ok(meta));
    f.unit_runs.borrow_mut().insert(
        (MERGE_SHA.into(), "test"),
        (
            1,
            "        FAIL [   0.010s] (1/1) spira-runtime it::tm688r1\n  stderr ───\n    watch.runtime planning/\n\n     Summary [   0.010s] 1 test run: 0 passed, 1 failed, 0 skipped\n        FAIL [   0.010s] (1/1) spira-runtime it::tm688r1".into(),
        ),
    );
    assert_eq!(f.run(), FAIL, "{}", f.stderr());
    assert!(
        f.cmds.borrow().iter().any(|c| c.contains("nextest")
            && c.contains("-p spira-runtime")
            && c.contains("-p spira-sim")),
        "{:?}",
        f.cmds.borrow()
    );
    assert!(
        f.verdict_line().contains("reason=branch-red"),
        "{}",
        f.verdict_line()
    );
    assert!(f.stderr().contains("tm688r1"), "{}", f.stderr());
    assert!(
        f.stderr()
            .lines()
            .any(|l| l.contains("gate: reproduce") && l.contains("-p spira-runtime")),
        "{}",
        f.stderr()
    );
}

#[test_id(tj9up2l)]
#[test]
fn a_crate_cap_that_is_not_a_positive_count_changes_nothing_the_gate_selects() {
    for mode in [GateMode::Unit, GateMode::Fences] {
        for bad in ["0", "", "many"] {
            let f = unit_fake(&["spira-config/src/lib.rs"]);
            *f.mode.borrow_mut() = Ok(mode);
            f.put_var("SPIRA_GATE_UNIT_MAX_CRATES", bad);
            assert_eq!(f.run(), PASS, "{mode:?} {bad:?}: {}", f.stderr());
            assert!(
                meter(&f).contains("compose=unit"),
                "{mode:?} {bad:?}: {}",
                meter(&f)
            );
            assert!(
                !f.stderr().contains("not a positive crate count"),
                "{}",
                f.stderr()
            );
        }
    }
}

#[test_id(td9i1yu)]
#[test]
fn unit_mode_rust_only_runs_fences_then_the_touched_crates_tests_and_no_suite() {
    let f = unit_fake(&["spira-config/src/lib.rs", "docs/x.md"]);
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (0, "build-fence: make build ok".into()));
    assert_eq!(f.run(), PASS);
    let cmds = f.cmds.borrow().clone();
    assert_eq!(cmds.len(), 3, "{cmds:?}");
    assert_eq!(
        cmds[0], "bash spira/fence.sh && run-suites",
        "the gate string runs, whole"
    );
    // the host's 8 cores, NOT divided by SPIRA_CERTIFY_PAR 2 (sp-f4ig1 D3: no per-job limit);
    // spira-config brings its dependent queue
    assert_eq!(
        cmds[1],
        "CARGO_BUILD_JOBS=8 cargo test --no-run --timings --features integration --config profile.dev.incremental=false -p queue -p spira-config --tests --examples"
    );
    assert_eq!(
        cmds[2],
        crate::compose::unit_commands(
            &["queue".into(), "spira-config".into()],
            crate::compose::Targets {
                lib: true,
                bin: true,
                test: true
            },
            8,
            &Default::default()
        )[1]
        .1
    );
    assert!(!cmds[2].contains("--test-threads"), "{}", cmds[2]);
    let cfg = f.unit_config.borrow().clone();
    assert_eq!(cfg.len(), 1, "{cfg:?}");
    assert!(
        cfg[0].0.ends_with("target/gate-unit-nextest.toml"),
        "the nextest config lives under the trial tree's target directory: {cfg:?}"
    );
    assert_eq!(
        cfg[0].1,
        spira_config::unit_tier::nextest_config((60, 2), (60, 2), &Default::default(), "debug")
    );
    assert!(f.stderr().contains(
        "gate: composition=unit — fences (suites off, no build fence: the build phase is the compile check), then cargo build and test on the host for 2 crates: queue spira-config (touched: spira-config)"
    ));
    assert!(
        meter(&f).ends_with(" rc=0 pass compose=unit phases=fences:7,build:7,test:7 unit_build_secs=7 unit_run_secs=7 unit_tests=0 unit_slowest=- deny_list=1000000/e3b0c44298fc build_dir=cold builder_unused=no-bead compile_meter=unreadable tools_written_bytes=unread build_written_bytes=unread tools_dir_growth_bytes=unread build_dir_growth_bytes=unread test_binaries_linked=unread test_binaries_reused=unread test_clock=7s\n"),
        "{}",
        meter(&f)
    );
    let written = f.written.borrow();
    assert!(
        written[0].1.ends_with("suites=-\ncompose=unit\n"),
        "{}",
        written[0].1
    );
}

#[test_id(tavr7sp)]
#[test]
fn the_configured_integration_deadline_bounds_the_tests_targets_in_the_gates_nextest_config() {
    let f = unit_fake(&["spira-config/src/lib.rs"]);
    f.put_var("SPIRA_INTEGRATION_TEST_DEADLINE_SECS", "90");
    f.put_var("SPIRA_INTEGRATION_TEST_DEADLINE_PERIODS", "3");
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    let cfg = f.unit_config.borrow().clone();
    assert_eq!(
        cfg[0].1,
        spira_config::unit_tier::nextest_config((60, 2), (90, 3), &Default::default(), "debug")
    );
}

const TESTKIT_MISSING: &str = "        FAIL [   0.010s] (1/1) testkit t::a_standing\n  stderr ───\n    a_standing_condition_is_raised_once::tpdcn1g at testkit/src/lib.rs:295 ... binary testenv is not built at /srv/ssd-b/dwarf-build/dir.5/debug/testenv\n\n     Summary [   0.010s] 1 test run: 0 passed, 1 failed, 0 skipped\n        FAIL [   0.010s] (1/1) testkit t::a_standing";

fn vanished_fake(answers: &[&[&str]]) -> Fake {
    let f = unit_fake(&["spira-config/src/lib.rs"]);
    *f.absent_bins.borrow_mut() = answers
        .iter()
        .map(|a| a.iter().map(|s| s.to_string()).collect())
        .collect();
    f
}

fn stored_reds(f: &Fake) -> usize {
    f.written
        .borrow()
        .iter()
        .filter(|(p, _)| p.to_string_lossy().contains("/red/"))
        .count()
}

#[test_id(t2zctor)]
#[test]
fn a_declared_binary_absent_before_the_test_phase_is_no_verdict_and_no_test_runs() {
    let f = vanished_fake(&[&["testenv"]]);
    assert_eq!(f.run(), NOVERDICT, "{}", f.stderr());
    assert!(
        f.verdict_line().contains("reason=target-vanished"),
        "{}",
        f.verdict_line()
    );
    assert!(
        f.stderr().contains("absent from") && f.stderr().contains("testenv"),
        "{}",
        f.stderr()
    );
    assert!(
        !f.cmds.borrow().iter().any(|c| c.contains("nextest run")),
        "{:?}",
        f.cmds.borrow()
    );
    assert_eq!(stored_reds(&f), 0);
}

#[test_id(tr4c8y0)]
#[test]
fn a_declared_binary_absent_after_a_red_test_phase_is_no_verdict_never_branch_red() {
    let f = vanished_fake(&[&[], &["testenv"]]);
    f.unit_runs
        .borrow_mut()
        .insert((MERGE_SHA.into(), "test"), (1, TESTKIT_MISSING.into()));
    assert_eq!(f.run(), NOVERDICT, "{}", f.stderr());
    assert!(
        f.verdict_line().contains("reason=target-vanished"),
        "{}",
        f.verdict_line()
    );
    assert_eq!(stored_reds(&f), 0);
}

#[test_id(tlocqyi)]
#[test]
fn a_red_test_phase_with_every_declared_binary_present_is_still_branch_red() {
    let f = vanished_fake(&[&[], &[]]);
    f.unit_runs
        .borrow_mut()
        .insert((MERGE_SHA.into(), "test"), (1, TESTKIT_MISSING.into()));
    assert_eq!(f.run(), FAIL, "{}", f.stderr());
    assert!(
        f.verdict_line().contains("reason=branch-red"),
        "{}",
        f.verdict_line()
    );
    assert_eq!(
        stored_reds(&f),
        1,
        "the counter must see a red when one is stored"
    );
}

#[test_id(trpvrqf)]
#[test]
fn a_deny_list_reaches_the_nextest_config_the_integration_command_and_the_suites_env() {
    let list = "disabled\ttest:t0aaaaa\tsp-1\t-\nquarantined\ttest:t0bbbbb\tsp-2\t-\n";
    let f = unit_fake(&["spira-config/src/lib.rs"]);
    *f.deny.borrow_mut() = Ok(list.to_string());
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (0, "build-fence: make build ok".into()));
    assert_eq!(f.run(), PASS);
    let cfg = f.unit_config.borrow().clone();
    assert!(
        cfg[0]
            .1
            .contains("default-filter = \"not (test(/::t0aaaaa$/) | test(/::t0bbbbb$/))\"\n"),
        "{cfg:?}"
    );
    let cmds = f.cmds.borrow().clone();
    assert!(
        cmds[2].contains("nextest run --config-file target/gate-unit-nextest.toml")
            && cmds[2].contains(" -E 'kind(test)'")
            && !cmds[2].contains("--skip"),
        "{}",
        cmds[2]
    );
    assert!(
        f.env_of(0, "SPIRA_TEST_DENY_LIST")
            .ends_with("target/gate-deny-list"),
        "the gate-string step names the list file"
    );
    let written = f.deny_written.borrow();
    assert!(
        written
            .iter()
            .any(|(p, c)| p.ends_with("target/gate-deny-list") && c.contains("test:t0aaaaa")),
        "{written:?}"
    );

    let f = unit_fake(&["gate/src/x.rs"]);
    *f.deny.borrow_mut() = Ok(list.to_string());
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (0, "build-fence: make build ok".into()));
    assert_eq!(f.run(), PASS);
    let n = f.cmds.borrow().len();
    for i in [0, n - 1] {
        assert!(
            f.env_of(i, "SPIRA_TEST_DENY_LIST")
                .ends_with("target/gate-deny-list"),
            "step {i}: the gate string and the unit phases both name the list"
        );
    }

    let header = "# test-registry deny-list at=1 rows=0\n";
    let f = unit_fake(&["spira-config/src/lib.rs"]);
    *f.deny.borrow_mut() = Ok(header.to_string());
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (0, "build-fence: make build ok".into()));
    assert_eq!(f.run(), PASS);
    assert!(
        f.env_of(0, "SPIRA_TEST_DENY_LIST")
            .ends_with("target/gate-deny-list"),
        "an empty list still names its file"
    );
    let written = f.deny_written.borrow();
    assert!(
        written
            .iter()
            .any(|(p, c)| p.ends_with("target/gate-deny-list") && c == header),
        "{written:?}"
    );
    drop(written);
    assert!(!f.cmds.borrow()[2].contains("--skip"));
    assert!(!f.unit_config.borrow()[0].1.contains("default-filter"));
}

#[test_id(ts1j3kl)]
#[test]
fn a_gate_names_the_deny_list_it_ran_with_on_stderr_in_the_record_and_in_the_tsd_row() {
    let list = "disabled\ttest:t0aaaaa\tsp-1\t-\n";
    let f = unit_fake(&["spira-config/src/lib.rs"]);
    *f.deny.borrow_mut() = Ok(list.to_string());
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (0, "build-fence: make build ok".into()));
    assert_eq!(f.run(), PASS);
    assert_eq!(
        &crate::key::sha256_hex(b"abc")[..12],
        "ba7816bf8f01",
        "the digest test-registry prints for the same text"
    );
    let digest = &crate::key::sha256_hex(list.as_bytes())[..12];
    let line = f
        .stderr()
        .lines()
        .find(|l| l.starts_with("gate: deny list "))
        .unwrap_or_default()
        .to_string();
    let label = line
        .trim_start_matches("gate: deny list ")
        .split(' ')
        .next()
        .unwrap()
        .to_string();
    assert!(
        label.ends_with(&format!("/{digest}")) && line.ends_with("(1 rows)"),
        "{line}"
    );
    assert!(
        f.unit_config.borrow()[0].1.contains("default-filter"),
        "the filter reaches the nextest config"
    );
    assert!(
        meter(&f).contains(&format!(" deny_list={label} ")),
        "{}",
        meter(&f)
    );
    assert!(
        f.tsd
            .borrow()
            .iter()
            .any(|r| r.contains(&format!("\"deny_list\":\"{label}\""))),
        "{:?}",
        f.tsd.borrow()
    );
}

#[test_id(to49n2l)]
#[test]
fn a_deny_list_that_cannot_be_resolved_is_no_verdict_and_no_phase_runs() {
    for bad in [
        Err("registry locked".to_string()),
        Ok("garbage\n".to_string()),
    ] {
        let f = unit_fake(&["spira-config/src/lib.rs"]);
        *f.deny.borrow_mut() = bad;
        assert_eq!(f.run(), NOVERDICT);
        assert!(f.cmds.borrow().is_empty(), "no phase ran");
        assert!(f.stderr().contains("deny list"), "{}", f.stderr());
    }
}

/// sp-aprxm: a unit-mode gate builds once. The build fence's cold release `make build` is
/// dropped from the gate string for a unit composition (branch and base trial alike); a
/// composition with no build phase of its own keeps it.
#[test_id(t5rhpd5)]
#[test]
fn a_unit_gate_builds_once_and_every_other_composition_keeps_the_build_fence() {
    const G: &str = "bash spira/lint.sh && bash spira/build-fence.sh && run-suites";
    let set = |f: &Fake| {
        f.ctx.borrow_mut().as_mut().unwrap().gate_cmd = G.into();
        f.prints("spira/lint.sh", &["lint"]);
        f.prints("spira/build-fence.sh", &["build-fence"]);
    };

    let f = unit_fake(&["gate/src/x.rs"]);
    set(&f);
    assert_eq!(f.run(), PASS);
    let cmds = f.cmds.borrow().clone();
    assert_eq!(cmds[0], "bash spira/lint.sh && run-suites", "{cmds:?}");
    assert!(
        cmds[1].starts_with("CARGO_BUILD_JOBS=8 cargo test --no-run --timings"),
        "{cmds:?}"
    );
    assert!(cmds.iter().all(|c| !c.contains("build-fence")), "{cmds:?}");

    // The base trial of a red unit branch runs the same, fence-less string.
    let f = unit_fake(&["gate/src/x.rs"]);
    set(&f);
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, "tsd: test x ... FAILED".into()));
    let _ = f.run();
    let cmds = f.cmds.borrow().clone();
    assert_eq!(
        cmds.len(),
        4,
        "branch fences, build and test, then the base's fences only: {cmds:?}"
    );
    assert!(cmds.iter().all(|c| !c.contains("build-fence")), "{cmds:?}");

    for paths in [&["gate/src/x.rs", "spira/lib.sh"][..], &["docs/a.md"]] {
        let f = unit_fake(paths);
        set(&f);
        assert_eq!(f.run(), PASS);
        assert_eq!(
            f.cmds.borrow()[0],
            G,
            "{paths:?}: no build phase, so the fence stays"
        );
    }
    let f = Fake::new();
    set(&f);
    assert_eq!(f.run(), PASS);
    assert_eq!(
        f.cmds.borrow()[..],
        [G.to_string()],
        "suites mode: byte for byte"
    );
}

#[test_id(t0clx3n)]
#[test]
fn unit_mode_a_bash_touching_branch_runs_todays_gate_unchanged() {
    let f = unit_fake(&["gate/src/engine.rs", "spira/lib.sh"]);
    assert_eq!(f.run(), PASS);
    assert_eq!(
        f.cmds.borrow()[..],
        ["bash spira/fence.sh && run-suites".to_string()]
    );
    assert!(
        meter(&f).contains(" compose=suites(script) phases=gate:7"),
        "{}",
        meter(&f)
    );
}

fn cgroup_at(cpu_usec: u64, write_bytes: u64) -> spira_otel::cgroup::Mark {
    spira_otel::cgroup::Mark {
        counters: spira_otel::cgroup::Counters {
            cpu_usec,
            io: vec![spira_otel::cgroup::DiskIo {
                write_bytes,
                ..Default::default()
            }],
            ..Default::default()
        },
    }
}

fn cost(o: &spira_otel::ops::Op) -> Option<(u64, f64)> {
    o.cost.as_ref().map(|c| (c.write_bytes, c.cpu_seconds))
}

#[test_id(tuuze0x)]
#[test]
fn a_unit_trial_emits_a_build_op_and_a_tests_op_each_with_its_own_cost() {
    let f = unit_fake(&["spira-config/src/lib.rs"]);
    f.unit_runs.borrow_mut().insert(
        (MERGE_SHA.into(), "test"),
        (0, "        PASS [   0.250s] ( 1/2) gate a::quick\n        PASS [   1.000s] ( 2/2) gate a::b\n     Summary [   1.250s] 2 tests run: 2 passed, 0 skipped".into()),
    );
    *f.marks.borrow_mut() = [
        cgroup_at(1_000_000, 100),
        cgroup_at(3_000_000, 1100),
        cgroup_at(3_500_000, 1400),
    ]
    .into();
    assert_eq!(f.run(), PASS);
    let ops = f.ops.borrow();
    assert_eq!(ops.len(), 2, "{ops:?}");
    assert!(
        ops.iter()
            .all(|o| o.operation == "gate" && o.result == "PASS"),
        "{ops:?}"
    );
    assert_eq!(
        (ops[0].phase.as_deref(), cost(&ops[0]), ops[0].tests),
        (Some("build"), Some((1000, 2.0)), None)
    );
    assert_eq!(
        (ops[1].phase.as_deref(), cost(&ops[1]), ops[1].tests),
        (Some("tests"), Some((300, 0.5)), Some(2))
    );
}

#[test_id(t3opt8j)]
#[test]
fn a_fences_only_trial_emits_one_op_with_no_phase() {
    let f = unit_fake(&["docs/a.md"]);
    assert_eq!(f.run(), PASS);
    let ops = f.ops.borrow();
    assert_eq!(ops.len(), 1, "{ops:?}");
    assert_eq!(
        (ops[0].phase.as_deref(), ops[0].cost.is_none(), ops[0].tests),
        (None, true, None)
    );
}

#[test_id(t33s9xy)]
#[test]
fn unit_mode_nothing_buildable_runs_the_fences_only() {
    let f = unit_fake(&["docs/a.md", "spira/test-x.sh"]);
    assert_eq!(f.run(), PASS);
    assert_eq!(f.cmds.borrow().len(), 1);
    assert!(
        meter(&f).contains(" compose=fences phases=fences:7"),
        "{}",
        meter(&f)
    );
}

#[test_id(togs57y)]
#[test]
fn no_step_of_a_gate_receives_the_retired_selection_variables() {
    for f in [
        Fake::new(),
        unit_fake(&["gate/src/x.rs"]),
        fences_fake(&["docs/x.md"]),
    ] {
        f.run();
        for env in f.ran.borrow().iter() {
            for (k, _) in env {
                assert!(
                    !matches!(
                        k.as_str(),
                        "SPIRA_GATE_SUITES" | "SPIRA_GATE_COVERED" | "SPIRA_CERTIFY_ALWAYS_COVERS"
                    ),
                    "{k} reached a step"
                );
            }
        }
    }
}

#[test_id(tqmib66)]
#[test]
fn suites_mode_is_todays_gate_exactly() {
    // The default mode: the same one command, the same env, the same key as before.
    let f = Fake::new();
    *f.touched.borrow_mut() = Err("suites mode must not read the touched set".into());
    assert_eq!(f.run(), PASS);
    assert_eq!(
        f.cmds.borrow()[..],
        ["bash spira/fence.sh && run-suites".to_string()]
    );
    assert!(meter(&f).contains(" compose=suites(mode) phases=gate:7"));
    let unit = unit_fake(&["gate/src/x.rs"]);
    assert_eq!(unit.run(), PASS);
    assert_ne!(
        f.written.borrow()[0].0,
        unit.written.borrow()[0].0,
        "a unit-mode PASS is cached under its own key"
    );
}

#[test_id(tncd8nm)]
#[test]
fn a_repo_declaring_a_build_tier_builds_outside_the_cap_and_the_deadline() {
    let f = Fake::new();
    f.repo_build_secs.set(Some(400));
    f.phase_secs.set(200);
    assert_eq!(f.run(), PASS, "{}", f.verdict_line());
    let cmds = f.cmds.borrow().clone();
    assert!(cmds[0].contains("--suites build"), "{cmds:?}");
    let key = cmds[0]
        .split("--share-keep ")
        .nth(1)
        .and_then(|r| r.split(' ').next())
        .expect("the build keeps a share")
        .to_string();
    assert!(
        cmds[1].contains(&format!("--share-keep {key} ")),
        "{cmds:?}"
    );
    assert!(
        !cmds[1].contains("bash gate.sh") && !cmds[1].contains("--suites build"),
        "{cmds:?}"
    );
    let t = f.timeouts.borrow().clone();
    assert!(
        !t[0].1.is_empty() && t[0].1.parse::<u64>().unwrap() > 260,
        "the build is under no phase cap: {t:?}"
    );
    assert!(
        meter(&f).contains(" phases=build:400,gate:200"),
        "{}",
        meter(&f)
    );
    assert!(meter(&f).contains("test_clock=200s"), "{}", meter(&f));
}

#[test_id(tr9klv0)]
#[test]
fn a_repo_gate_phase_stops_at_its_verdict_and_the_publish_runs_after_it_uncapped_and_uncharged() {
    let f = Fake::new();
    f.repo_build_secs.set(Some(400));
    f.phase_secs.set(200);
    f.publish_run.set((0, 120));
    assert_eq!(f.run(), PASS, "{}", f.verdict_line());
    let cmds = f.cmds.borrow().clone();
    let key = cmds[0]
        .split("--share-keep ")
        .nth(1)
        .and_then(|r| r.split(' ').next())
        .expect("the build keeps a share")
        .to_string();
    assert!(
        cmds[1].contains(&format!("--share-keep {key} ")),
        "{cmds:?}"
    );
    assert!(
        cmds[2].contains(&format!("--share-publish {key} ")),
        "{cmds:?}"
    );
    assert!(
        meter(&f).contains("phases=build:400,gate:200,publish:120"),
        "{}",
        meter(&f)
    );
    assert!(meter(&f).contains("test_clock=200s"), "{}", meter(&f));
    let t = f.timeouts.borrow().clone();
    assert!(
        t[2].1.parse::<u64>().unwrap() > 260,
        "the publish is under no phase cap: {t:?}"
    );
}

#[test_id(tbfx5tw)]
#[test]
fn a_publish_that_fails_or_runs_long_never_changes_the_verdict() {
    let f = Fake::new();
    f.repo_build_secs.set(Some(30));
    f.phase_secs.set(200);
    f.publish_run.set((75, 300));
    assert_eq!(f.run(), PASS, "{}", f.verdict_line());
    assert!(
        !f.verdict_line().contains("phase-cap"),
        "{}",
        f.verdict_line()
    );
    assert!(
        f.cmds
            .borrow()
            .iter()
            .any(|c| c.contains("--share-publish")),
        "{:?}",
        f.cmds.borrow()
    );
    assert!(meter(&f).contains("gate:200,publish:300"), "{}", meter(&f));
    assert!(meter(&f).contains("test_clock=200s"), "{}", meter(&f));
}

#[test_id(t1p358b)]
#[test]
fn a_repo_build_that_stalls_is_a_build_stall_and_the_gate_phase_never_runs() {
    let f = Fake::new();
    f.repo_build_secs.set(Some(30));
    *f.repo_build_result.borrow_mut() =
        Some((crate::stall::RC, crate::stall::Watch::new(5, 0).message(5)));
    assert_eq!(f.run(), NOVERDICT);
    assert!(
        f.verdict_line().contains("reason=build-stall"),
        "{}",
        f.verdict_line()
    );
    assert!(
        f.cmds.borrow().iter().all(|c| c.contains("--suites build")),
        "{:?}",
        f.cmds.borrow()
    );
}

#[test_id(tfo6850)]
#[test]
fn a_repo_build_that_fails_is_the_branchs_red_and_the_gate_phase_never_runs() {
    let f = Fake::new();
    f.repo_build_secs.set(Some(30));
    *f.repo_build_result.borrow_mut() = Some((1, "error[E0308]".into()));
    assert_eq!(f.run(), 1, "{}", f.verdict_line());
    assert!(meter(&f).contains("phases=build:30,"), "{}", meter(&f));
    assert!(!meter(&f).contains("build:30,gate"), "{}", meter(&f));
}

#[test_id(taggoyg)]
#[test]
fn a_tree_with_no_build_tier_runs_no_build_phase() {
    let f = Fake::new();
    assert_eq!(f.run(), PASS);
    assert!(meter(&f).contains(" phases=gate:7"), "{}", meter(&f));
}

/// A fake whose gate command declares three steps and is killed at the gate phase's cap.
fn capped_with_steps() -> Fake {
    let f = Fake::new();
    // Non-defaults, and the production relationship: the budget is a share of the deadline,
    // so a phase cut at the budget is not the whole gate running out of clock.
    f.put_var("SPIRA_GATE_DEADLINE", "900");
    f.put_var("SPIRA_GATE_BUDGET", "260");
    f.phase_secs.set(260);
    *f.steps_written.borrow_mut() = vec![
        (0, "build tree".into()),
        (20, "fences".into()),
        (30, "suites".into()),
    ];
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (124, "== suites\n".into()));
    f
}

/// A gate under non-default clocks whose command compiles for `compile` seconds, then checks.
fn compiling_gate(compile: u64, checks: u64) -> Fake {
    let f = Fake::new();
    f.put_var("SPIRA_GATE_DEADLINE", "900");
    f.put_var("SPIRA_GATE_BUDGET", "260");
    f.put_var("SPIRA_GATE_TIMEOUT", "3600");
    f.step_compile.set(Some((compile, checks)));
    *f.steps_written.borrow_mut() = vec![(0, "fences".into()), (20, "clippy".into())];
    f
}

#[test_id(tq7w2nf)]
#[test]
fn a_slow_compile_inside_a_gate_step_is_charged_to_neither_clock() {
    let f = compiling_gate(1000, 100);
    assert_eq!(f.run(), PASS, "{}", f.verdict_line());
    let row = meter(&f);
    assert!(row.contains(" phases=gate-build:1000,gate:100"), "{row}");
    assert!(row.contains("test_clock=100s"), "{row}");
}

#[test_id(th5d8rk)]
#[test]
fn checks_past_the_budget_beside_a_compile_are_a_phase_cap_that_names_the_step() {
    let f = compiling_gate(400, 300);
    assert_eq!(f.run(), NOVERDICT);
    let row = meter(&f);
    assert!(row.contains(" phase-cap "), "{row}");
    let msg = f.stderr();
    assert!(
        msg.contains("ended in step `clippy`; time in each step: fences=20s, clippy=640s"),
        "{msg}"
    );
}

#[test_id(tzmd70t)]
#[test]
fn a_step_under_its_own_limit_past_both_gate_clocks_still_ends_in_its_own_verdict() {
    for rc in [0, 1] {
        let f = compiling_gate(0, 100);
        f.step_own.set(1000);
        if rc != 0 {
            f.runs
                .borrow_mut()
                .insert(MERGE_SHA.into(), (rc, "the step's red\n".into()));
        }
        let got = f.run();
        assert_eq!(
            got,
            if rc == 0 { PASS } else { FAIL },
            "{}",
            f.verdict_line()
        );
        let row = meter(&f);
        assert!(row.contains("gate-own:1000,gate:100"), "{row}");
        assert!(row.contains("test_clock=100s"), "{row}");
    }
}

#[test_id(tz3m6vb)]
#[test]
fn a_compile_that_uses_up_the_whole_timeout_is_a_timeout_not_a_deadline() {
    let f = compiling_gate(5000, 10);
    f.put_var("SPIRA_GATE_TIMEOUT", "1200");
    assert_eq!(f.run(), NOVERDICT);
    let row = meter(&f);
    assert!(row.contains(" timeout "), "{row}");
}

#[test_id(tprq5zk)]
#[test]
fn a_phase_cap_row_names_the_step_that_ran_long_and_keeps_the_output() {
    let f = capped_with_steps();
    assert_eq!(f.run(), NOVERDICT);
    let row = meter(&f);
    assert!(row.contains(" phase-cap "), "{row}");
    assert!(row.contains(" slowest_step=suites:230 "), "{row}");
    assert!(row.contains(" out="), "{row}");
    let kept = f.kept_outs.borrow().clone();
    assert_eq!(kept.len(), 1);
    assert!(kept[0].1.contains("== suites"));
    assert!(
        row.contains(&format!(" out={}", kept[0].0.display())),
        "{row}"
    );
    assert!(
        f.tsd
            .borrow()
            .last()
            .unwrap()
            .contains(r#""slowest_step":"suites:230""#),
        "{:?}",
        f.tsd.borrow()
    );
    assert!(
        f.removed.borrow().contains(&PathBuf::from("tmp/steps")),
        "the steps file is removed with the file list"
    );
}

#[test_id(ts69poa)]
#[test]
fn a_pass_row_carries_the_slowest_step_and_keeps_no_output() {
    let f = Fake::new();
    *f.steps_written.borrow_mut() = vec![(0, "fences".into()), (2, "run suites".into())];
    assert_eq!(f.run(), PASS);
    let row = meter(&f);
    assert!(row.contains(" slowest_step=run_suites:5 "), "{row}");
    assert!(!row.contains(" out="), "{row}");
    assert!(f.kept_outs.borrow().is_empty());
    assert!(
        f.tsd
            .borrow()
            .last()
            .unwrap()
            .contains(r#""slowest_step":"run_suites:5""#),
        "{:?}",
        f.tsd.borrow()
    );
}

#[test_id(tlixvt8)]
#[test]
fn a_command_that_writes_no_steps_gives_a_row_with_neither_field() {
    let f = Fake::new();
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (124, "slow".into()));
    f.phase_secs.set(260);
    assert_eq!(f.run(), NOVERDICT);
    assert!(!meter(&f).contains("slowest_step"), "{}", meter(&f));
}

#[test_id(t9m6a7r)]
#[test]
fn the_fifty_first_kept_output_removes_the_oldest() {
    let f = capped_with_steps();
    for i in 0..50 {
        f.files.borrow_mut().insert(
            PathBuf::from(format!("run/tsd/gate-out-2020-01-01T00:00:{i:02}Z.log")),
            String::new(),
        );
    }
    assert_eq!(f.run(), NOVERDICT);
    let removed: Vec<String> = f
        .removed
        .borrow()
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    let old: Vec<&String> = removed.iter().filter(|p| p.contains("gate-out-")).collect();
    assert_eq!(old.len(), 1, "{removed:?}");
    assert!(
        old[0].ends_with("gate-out-2020-01-01T00:00:00Z.log"),
        "{old:?}"
    );
}

#[test_id(t764by4)]
#[test]
fn a_suites_mode_gate_with_a_root_cargo_toml_builds_on_the_warm_target_of_its_repository() {
    let f = Fake::new();
    f.files.borrow_mut().insert(
        PathBuf::from(format!("{GATE_TREE}/Cargo.toml")),
        "[workspace]".into(),
    );
    assert_eq!(f.run(), PASS);
    assert_eq!(f.targets.borrow().len(), 1);
    assert_eq!(f.target_repos.borrow()[..], ["spira".to_string()]);
    assert!(meter(&f).contains(" build_dir="), "{}", meter(&f));
    assert!(meter(&f).contains("compose=suites(mode)"));
}

#[test_id(t0qp9kd)]
#[test]
fn an_unreadable_config_composes_as_suites() {
    let f = unit_fake(&["gate/src/x.rs"]);
    *f.mode.borrow_mut() = Err("repo.spira.gate_mode: unknown variant `fast`".into());
    assert_eq!(f.run(), PASS);
    assert_eq!(f.cmds.borrow().len(), 1);
    assert!(f.stderr().contains("the configuration does not validate"));
    assert!(meter(&f).contains("compose=suites(mode)"));
}

const GATE_TREE: &str = "run/worktree/.gate.spira.spira-sp-a";

#[test_id(t2po8p5)]
#[test]
fn unit_mode_no_metadata_falls_back_to_suites() {
    let f = unit_fake(&["gate/src/x.rs"]);
    f.metadata.borrow_mut().insert(
        MERGE_SHA.into(),
        Err("error: could not find Cargo.toml".into()),
    );
    assert_eq!(f.run(), PASS);
    assert_eq!(f.cmds.borrow().len(), 1);
    assert!(meter(&f).contains("compose=suites(no-metadata)"));
}

#[test_id(tk3aa1f)]
#[test]
fn a_red_unit_test_on_a_base_red_only_on_fence_steps_is_the_branchs() {
    let f = unit_fake(&["gate/src/x.rs"]);
    f.runs.borrow_mut().insert(
        MERGE_SHA.into(),
        (1, "gate-step RED rc=1 :: fence-f".into()),
    );
    f.runs
        .borrow_mut()
        .insert(BASE.into(), (1, "gate-step RED rc=1 :: fence-f".into()));
    f.unit_runs.borrow_mut().insert(
        (MERGE_SHA.into(), "test"),
        (100, "     TIMEOUT [  10.005s] (1/1) gate tests::x\n     Summary [  10.005s] 1 test run: 0 passed, 1 timed out, 0 skipped".into()),
    );
    f.unit_runs.borrow_mut().insert(
        (MERGE_SHA.into(), "test-rerun"),
        (100, "     TIMEOUT [  10.005s] (1/1) gate tests::x".into()),
    );
    assert_eq!(f.run(), FAIL, "{}", f.stderr());
    assert!(f.verdict_line().contains("reason=branch-red"));
    let verdict = verdict_message(&f);
    assert!(
        verdict.contains("gate: red twice on the same tree")
            && verdict.contains(": tests::x (timed out)"),
        "{verdict}"
    );
    assert!(
        !verdict.contains("red on this branch and not on local/main"),
        "{verdict}"
    );
    assert!(
        verdict.contains("inherited, not judged (red on local/main too): fence-f"),
        "{verdict}"
    );
}

#[test_id(tycexfx)]
#[test]
fn a_red_unit_test_on_a_green_base_is_the_branchs() {
    let f = unit_fake(&["gate/src/x.rs"]);
    f.unit_runs.borrow_mut().insert(
        (MERGE_SHA.into(), "test"),
        (101, "test tests::x ... FAILED\nerror: test failed, to rerun pass `-p gate --lib`\n     Summary [   0.010s] 1 test run: 0 passed, 1 failed, 0 skipped".into()),
    );
    assert_eq!(f.run(), FAIL);
    assert!(f.verdict_line().contains("reason=branch-red"));
    let err = f.stderr();
    let line = err
        .lines()
        .find(|l| l.starts_with("gate: reproduce (from the workspace root): env -i "))
        .expect(&err);
    assert!(line.contains("PATH=") && line.contains("HOME="), "{line}");
    assert!(line.ends_with(" cargo test --no-fail-fast --features integration --config profile.dev.incremental=false -p gate --lib"), "{line}");
    assert!(!line.contains("--test-threads"), "{line}");
    assert_eq!(line.matches(" -p ").count(), 1, "{line}");
    let cmds: Vec<String> = f
        .cmds
        .borrow()
        .iter()
        .filter(|c| !c.contains(" -- --exact "))
        .cloned()
        .collect();
    assert_eq!(
        cmds.len(),
        4,
        "branch fences/build/test, base fences only: {cmds:?}"
    );
    assert!(!meter(&f).contains("base-build") && !meter(&f).contains("base-test"));
    assert_eq!(
        f.deny_calls.get(),
        1,
        "the branch trial and the base trial share one snapshot"
    );
    assert_eq!(f.checkouts.borrow()[1], BASE);
    assert!(meter(&f).contains(
        "compose=unit phases=fences:7,build:7,test:7,test-rerun:7,base-fences:7 unit_build_secs=7 unit_run_secs=7 unit_tests=1 unit_slowest=- deny_list=1000000/e3b0c44298fc build_dir=cold builder_unused=no-bead compile_meter=unreadable tools_written_bytes=unread build_written_bytes=unread tools_dir_growth_bytes=unread build_dir_growth_bytes=unread test_binaries_linked=unread test_binaries_reused=unread test_clock=14s"
    ));
    assert!(
        meter(&f).trim_end().ends_with(" reruns=tests::x:red/unrun"),
        "{}",
        meter(&f)
    );
    assert!(f.stderr().contains("phase 'test' failed (exit 101)"));
    assert!(!f.stderr().contains("the same command passes against"));
    assert!(f.stderr().contains("judges no test"), "{}", f.stderr());
    assert!(
        f.stderr().contains("gate: not rerun: tests::x"),
        "{}",
        f.stderr()
    );
    assert!(!f.stderr().contains("is charged to this branch"));
}

#[test_id(t4qrifp)]
#[test]
fn a_red_units_failure_record_lists_bare_paths_not_name_status_lines() {
    let f = unit_fake(&["gate/src/x.rs"]);
    f.put_var("SPIRA_GATE_BEAD", "sp-a");
    f.unit_runs.borrow_mut().insert(
        (MERGE_SHA.into(), "test"),
        (101, "test tests::x ... FAILED\n     Summary [   0.010s] 1 test run: 0 passed, 1 failed, 0 skipped".into()),
    );
    assert_eq!(f.run(), FAIL);
    let got = f.failures.borrow();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].2, ["spira/x.sh", "src/a.rs"]);
}

#[test_id(tppeqw8)]
#[test]
fn a_red_unit_test_without_a_rerun_line_reproduces_with_the_phases_crates() {
    let f = unit_fake(&["gate/src/x.rs"]);
    f.unit_runs.borrow_mut().insert((MERGE_SHA.into(), "test"), (101, "test tests::x ... FAILED\n     Summary [   0.010s] 1 test run: 0 passed, 1 failed, 0 skipped".into()));
    assert_eq!(f.run(), FAIL);
    let err = f.stderr();
    let line = err
        .lines()
        .find(|l| l.starts_with("gate: reproduce (from the workspace root): env -i "))
        .expect(&err);
    assert!(
        line.contains(" --features integration --config profile.dev.incremental=false -p gate"),
        "{line}"
    );
}

const FLIP_OUT: &str = "---- t::flip stdout ----\n...\ntest t::flip ... FAILED\n     Summary [   0.010s] 1 test run: 0 passed, 1 failed, 0 skipped";

const FLIP_OUT_NEXTEST: &str = "        FAIL [   0.010s] (1/1) bin/t t::flip\n  stderr ───\n\n    thread 't::flip' panicked at x.rs:1:1:\n    no\n\n     Summary [   0.010s] 1 test run: 0 passed, 1 failed, 0 skipped\n        FAIL [   0.010s] (1/1) bin/t t::flip";

fn flip_fake(prior: Result<Vec<(String, String)>, String>) -> Fake {
    flip_fake_with(FLIP_OUT, prior)
}

fn flip_fake_with(out: &str, prior: Result<Vec<(String, String)>, String>) -> Fake {
    let f = unit_fake(&["gate/src/x.rs"]);
    f.put_var("SPIRA_GATE_BEAD", "sp-a");
    f.unit_runs
        .borrow_mut()
        .insert((MERGE_SHA.into(), "test"), (101, out.into()));
    *f.prior_failures.borrow_mut() = prior;
    f
}

fn other_red(bead: &str, tip: &str, file: &str) -> (String, String) {
    (
        bead.into(),
        spira_config::ejection::digest(tip, &[file.into()], FLIP_OUT),
    )
}

fn other_nextest_red(bead: &str, tip: &str, file: &str) -> (String, String) {
    (
        bead.into(),
        spira_config::ejection::digest(tip, &[file.into()], FLIP_OUT_NEXTEST),
    )
}

const RERUN_RED: &str = "        FAIL [   0.010s] (1/1) bin/t t::t0aaaaa\n     Summary [   0.010s] 1 test run: 0 passed, 1 failed, 0 skipped";
const RERUN_TIMEOUT: &str = "     TIMEOUT [  60.010s] (1/1) bin/t t::t0aaaaa\n     Summary [  60.010s] 1 test run: 0 passed, 1 failed, 0 skipped";
const RERUN_GREEN: &str = "        PASS [   0.010s] (1/1) bin/t t::t0aaaaa\n     Summary [   0.010s] 1 test run: 1 passed, 0 failed, 0 skipped";
const RERUN_GREEN_SLOW: &str = "        PASS [  45.000s] (1/1) bin/t t::t0aaaaa\n     Summary [  45.000s] 1 test run: 1 passed, 0 failed, 0 skipped";
const FIRST_SLOW_THEN_TIMEOUT: &str = "        SLOW [> 5.000s] (1/1) bin/t t::t0aaaaa\n     TIMEOUT [  10.005s] (1/1) bin/t t::t0aaaaa\n     Summary [  10.005s] 1 test run: 0 passed, 1 timed out, 0 skipped\n     TIMEOUT [  10.005s] (1/1) bin/t t::t0aaaaa";
const RERUN_GREEN_FAST: &str = "        PASS [   0.231s] (1/1) bin/t t::t0aaaaa\n     Summary [   0.231s] 1 test run: 1 passed, 0 failed, 0 skipped";
const RERUN_LIBTEST_RED: &str = "test x::t0aaaaa ... FAILED\nerror: test failed, to rerun pass `-p sim --test git_idle`\n     Summary [   0.010s] 1 test run: 0 passed, 1 failed, 0 skipped";

fn rerun_fake(first: &str, again: Option<&str>) -> Fake {
    let f = flip_fake_with(first, Ok(vec![]));
    *f.flip_judge.borrow_mut() = flip_ruling(FlipCall::Test);
    if let Some(o) = again {
        f.unit_runs.borrow_mut().insert(
            (MERGE_SHA.into(), "test-rerun"),
            (if o.contains("PASS [") { 0 } else { 100 }, o.into()),
        );
    }
    f
}

fn flip_ruling(call: FlipCall) -> Result<FlipJudged, String> {
    Ok(FlipJudged {
        call,
        evidence: format!("ran it ten times on the base: {call:?}"),
    })
}

fn rerun_cmds(f: &Fake) -> Vec<String> {
    f.cmds
        .borrow()
        .iter()
        .filter(|c| c.contains(" -E 'test(=") || c.contains(" -- --exact "))
        .cloned()
        .collect()
}

#[test_id(thzb2hw)]
#[test]
fn a_flipped_tests_fix_item_body_names_what_to_build_under_a_build_heading() {
    let f = rerun_fake(RERUN_RED, Some(RERUN_GREEN));
    *f.flip_judge.borrow_mut() = flip_ruling(FlipCall::Test);
    assert_eq!(f.run(), PASS);
    let body = f.fix_beads.borrow()[0].3.clone();
    let after = body.split_once("## Build\n").expect(&body).1;
    assert!(after.lines().any(|l| !l.trim().is_empty()), "{body}");
}

#[test_id(tg4q7zn)]
#[test]
fn a_flipped_tests_fix_item_is_filed_from_the_item_whose_gate_it_flipped_in() {
    let f = rerun_fake(RERUN_RED, Some(RERUN_GREEN));
    *f.flip_judge.borrow_mut() = flip_ruling(FlipCall::Test);
    assert_eq!(f.run(), PASS);
    assert_eq!(*f.fix_origins.borrow(), [BR.trim_start_matches("spira/")]);
}

#[test_id(tfkt6ej)]
#[test]
fn a_test_red_once_and_green_on_a_rerun_judged_the_tests_own_is_disabled_and_the_item_passes() {
    let f = rerun_fake(RERUN_RED, Some(RERUN_GREEN));
    *f.flip_judge.borrow_mut() = flip_ruling(FlipCall::Test);
    assert_eq!(f.run(), PASS);
    assert_eq!(f.fix_beads.borrow().len(), 1);
    let rows = f.registry_rows.borrow().clone();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (rows[0].0.as_str(), rows[0].1.as_str()),
        ("test:t0aaaaa", "sp-fix1")
    );
    assert_eq!((certified(&f, "pass"), certified(&f, "red")), (1, 0));
    assert!(f.stderr().contains("fix bead sp-fix1"), "{}", f.stderr());
    assert!(
        meter(&f).contains(" reruns=t::t0aaaaa:red/green"),
        "{}",
        meter(&f)
    );
    let (title, body) = (
        f.fix_beads.borrow()[0].2.clone(),
        f.fix_beads.borrow()[0].3.clone(),
    );
    assert!(
        title.starts_with("spira: t::t0aaaaa flipped in the gate of sp-a and was disabled"),
        "{title}"
    );
    assert!(
        body.contains("law-a-flipping-test-is-disabled-by-a-registry-row")
            && body.contains("FAIL [")
            && body.contains("PASS ["),
        "{body}"
    );
    assert!(body.contains("ran it ten times on the base"), "{body}");
}

#[test_id(tvtrr0n)]
#[test]
fn a_test_red_once_and_green_on_a_rerun_with_no_verdict_is_the_branchs_red_and_writes_nothing() {
    let f = rerun_fake(RERUN_RED, Some(RERUN_GREEN));
    *f.flip_judge.borrow_mut() = Err("the judge missed its 45s deadline".into());
    assert_eq!(f.run(), FAIL, "{}", f.stderr());
    assert!(
        f.verdict_line().contains("reason=branch-red"),
        "{}",
        f.verdict_line()
    );
    assert!(f.fix_beads.borrow().is_empty() && f.registry_rows.borrow().is_empty());
    assert!(
        verdict_message(&f)
            .contains("gave no verdict on t::t0aaaaa (the judge missed its 45s deadline)"),
        "{}",
        verdict_message(&f)
    );
    assert_eq!(certified(&f, "pass"), 0);
}

#[test_id(td4eel1)]
#[test]
fn a_test_red_once_and_green_on_a_rerun_judged_the_branchs_is_branch_red_with_the_evidence() {
    let f = rerun_fake(RERUN_RED, Some(RERUN_GREEN));
    *f.flip_judge.borrow_mut() = flip_ruling(FlipCall::Branch);
    assert_eq!(f.run(), FAIL, "{}", f.stderr());
    assert!(
        f.verdict_line().contains("reason=branch-red"),
        "{}",
        f.verdict_line()
    );
    assert!(verdict_message(&f).contains("ruled t::t0aaaaa, red, then green on a rerun of the same tree, the branch's: ran it ten times on the base: Branch"), "{}", verdict_message(&f));
    assert!(
        meter(&f).contains(" reruns=t::t0aaaaa:red/branch"),
        "{}",
        meter(&f)
    );
    assert!(f.fix_beads.borrow().is_empty() && f.registry_rows.borrow().is_empty());
}

#[test_id(tsvs9if)]
#[test]
fn a_judged_branch_flip_stays_the_branchs_red_though_the_base_fences_are_red_too() {
    let f = rerun_fake(RERUN_RED, Some(RERUN_GREEN));
    *f.flip_judge.borrow_mut() = flip_ruling(FlipCall::Branch);
    f.runs
        .borrow_mut()
        .insert(BASE.into(), (1, "gate-step RED rc=1 :: fence-f".into()));
    assert_eq!(f.run(), FAIL, "{}", f.stderr());
    assert!(
        verdict_message(&f).contains("charged to this branch without a base comparison"),
        "{}",
        verdict_message(&f)
    );
}

#[test_id(t7ob2w7)]
#[test]
fn a_test_red_once_and_green_on_a_rerun_judged_the_hosts_passes_with_the_evidence_and_no_row() {
    let f = rerun_fake(RERUN_RED, Some(RERUN_GREEN));
    *f.flip_judge.borrow_mut() = flip_ruling(FlipCall::Host);
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert!(f.fix_beads.borrow().is_empty() && f.registry_rows.borrow().is_empty());
    assert!(
        verdict_message(&f).contains("the gate judge ruled the host caused t::t0aaaaa")
            && verdict_message(&f).contains("ran it ten times on the base: Host"),
        "{}",
        verdict_message(&f)
    );
}

#[test_id(tzmvgm8)]
#[test]
fn the_flip_judge_is_handed_both_outputs_the_diff_the_history_and_both_reruns() {
    let f = rerun_fake(RERUN_RED, Some(RERUN_GREEN));
    *f.judge_calls_on_flip.borrow_mut() = vec![Side::Base, Side::Branch];
    f.run();
    let asks = f.flip_asks.borrow();
    assert_eq!(asks.len(), 1);
    let a = &asks[0];
    assert_eq!((a.test.as_str(), a.deadline_secs), ("t::t0aaaaa", 45));
    assert!(
        a.first_output.contains("FAIL [") && a.rerun_output.contains("PASS ["),
        "{} / {}",
        a.first_output,
        a.rerun_output
    );
    assert!(a.diff.contains("+race"), "{}", a.diff);
    assert!(
        a.history.contains("test:t0aaaaa: disabled by sp-old"),
        "{}",
        a.history
    );
    assert_eq!(
        a.reruns.iter().map(|r| r.0).collect::<Vec<_>>(),
        [Side::Base, Side::Branch]
    );
    assert!(
        a.reruns.iter().all(|r| r.1.starts_with("exit ")),
        "{:?}",
        a.reruns
    );
    assert_eq!(
        f.checkouts.borrow().last().map(String::as_str),
        Some(MERGE_SHA),
        "{:?}",
        f.checkouts.borrow()
    );
}

#[test_id(t2r0b55)]
#[test]
fn a_flip_with_no_test_id_is_never_put_to_the_judge() {
    let f = rerun_fake("        FAIL [   0.010s] (1/1) bin/t t::noid_a\n     Summary [   0.010s] 1 test run: 0 passed, 1 failed, 0 skipped", Some("        PASS [   0.010s] (1/1) bin/t t::noid_a\n"));
    assert_eq!(f.run(), FAIL);
    assert!(f.flip_asks.borrow().is_empty());
}

/// What fences that passed print into the same output as the unit tests.
const PASSING_FENCE_NOTES: &str = "bdq-read: considered x.rs:1: why\nlifecycle-guard: not yet refused at the gate: credential=1\n";

#[test_id(tvvh6lf)]
#[test]
fn a_passing_fences_note_does_not_stop_the_rerun_of_a_red_test() {
    let f = rerun_fake(
        &format!("{PASSING_FENCE_NOTES}{RERUN_RED}"),
        Some(RERUN_GREEN),
    );
    let status = f.run();
    assert_eq!(status, PASS, "reruns: {:?}\n{}", rerun_cmds(&f), f.stderr());
    assert_eq!(f.fix_beads.borrow().len(), 1);
    assert_eq!(f.registry_rows.borrow().len(), 1);
    assert!(
        meter(&f).contains(" reruns=t::t0aaaaa:red/green"),
        "{}",
        meter(&f)
    );
}

#[test_id(txoga17)]
#[test]
fn a_libtest_integration_red_is_rerun_on_its_own_target_exactly() {
    let f = rerun_fake(
        RERUN_LIBTEST_RED,
        Some("test x::t0aaaaa ... ok\ntest result: ok. 1 passed"),
    );
    *f.flip_judge.borrow_mut() = flip_ruling(FlipCall::Test);
    assert_eq!(f.run(), PASS);
    let cmds = rerun_cmds(&f);
    assert_eq!(cmds.len(), 1, "{cmds:?}");
    assert!(
        cmds[0].contains("-p sim --test git_idle") && cmds[0].contains("--exact"),
        "{}",
        cmds[0]
    );
    assert_eq!(f.registry_rows.borrow().len(), 1);
    assert!(
        meter(&f).contains(" reruns=x::t0aaaaa:red/green"),
        "{}",
        meter(&f)
    );
}

#[test_id(tly7k78)]
#[test]
fn a_test_red_on_both_runs_sends_the_item_back_and_writes_nothing() {
    let f = rerun_fake(RERUN_RED, Some(RERUN_RED));
    assert_eq!(f.run(), FAIL);
    assert!(
        f.stderr().contains("red twice on the same tree"),
        "{}",
        f.stderr()
    );
    assert!(f.fix_beads.borrow().is_empty() && f.registry_rows.borrow().is_empty());
    assert!(
        meter(&f).contains(" reruns=t::t0aaaaa:red/red"),
        "{}",
        meter(&f)
    );
}

#[test_id(tc9idj0)]
#[test]
fn a_test_that_times_out_twice_is_red_twice_under_the_same_nextest_config() {
    let f = rerun_fake(RERUN_TIMEOUT, Some(RERUN_TIMEOUT));
    assert_eq!(f.run(), FAIL);
    assert!(
        f.stderr().contains("red twice on the same tree"),
        "{}",
        f.stderr()
    );
    assert!(
        meter(&f).contains(" reruns=t::t0aaaaa:timeout/timeout"),
        "{}",
        meter(&f)
    );
    let cmds = f.cmds.borrow().clone();
    let config = format!("--config-file {}", crate::compose::NEXTEST_CONFIG);
    let with_config: Vec<&String> = cmds
        .iter()
        .filter(|c| c.contains(&config) && c.contains("nextest run"))
        .collect();
    assert_eq!(with_config.len(), 2, "{cmds:?}");
}

#[test_id(t3t9txf)]
#[test]
fn a_slow_timeout_kill_cleared_by_its_rerun_and_judged_the_hosts_passes_with_no_row() {
    let f = rerun_fake(RERUN_TIMEOUT, Some(RERUN_GREEN_SLOW));
    *f.flip_judge.borrow_mut() = flip_ruling(FlipCall::Host);
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert!(f.fix_beads.borrow().is_empty() && f.registry_rows.borrow().is_empty());
    assert!(verdict_message(&f).contains("the gate judge ruled the host caused t::t0aaaaa, killed at the slow timeout, then green") && verdict_message(&f).contains("Host"), "{}", verdict_message(&f));
    assert!(
        meter(&f).contains(" reruns=t::t0aaaaa:timeout/host"),
        "{}",
        meter(&f)
    );
}

#[test_id(tn43y5n)]
#[test]
fn a_slow_timeout_kills_capture_reaches_the_flip_item_and_the_gate_judge_past_the_judges_tail() {
    let capture = "stall-capture: wchan: thread 7 t::t0aaaaa: pipe_read\nstall-capture: io: rchar: 8006\nstall-capture: backtrace: #1 blocked_on_a_pipe_nobody_writes";
    let indented: String = capture.lines().map(|l| format!("        {l}\n")).collect();
    let first = format!("     TIMEOUT [  10.005s] (1/1) bin/t t::t0aaaaa\n  stderr ───\n{indented}{}     Summary [  10.005s] 1 test run: 0 passed, 1 timed out, 0 skipped\n     TIMEOUT [  10.005s] (1/1) bin/t t::t0aaaaa", "        later output\n".repeat(900));
    let f = rerun_fake(&first, Some(RERUN_GREEN_SLOW));
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    let body = f.fix_beads.borrow()[0].3.clone();
    assert!(
        body.contains(&format!(
            "First run: TIMEOUT [  10.005s] (1/1) bin/t t::t0aaaaa\n{capture}\nRerun:"
        )),
        "{body}"
    );
    let asked = f.flip_asks.borrow()[0].first_output.clone();
    assert!(
        asked.starts_with(capture),
        "the judge reads the capture even where its tail of the output begins after it: {asked}"
    );
}

#[test_id(tbb6jfd)]
#[test]
fn a_deadline_kill_whose_rerun_passes_in_a_sliver_of_the_deadline_is_the_hosts_load_and_disables_nothing(
) {
    let f = rerun_fake(FIRST_SLOW_THEN_TIMEOUT, Some(RERUN_GREEN_FAST));
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert!(
        f.fix_beads.borrow().is_empty() && f.registry_rows.borrow().is_empty(),
        "{:?}",
        f.fix_beads.borrow()
    );
    assert!(f.flip_asks.borrow().is_empty());
    assert!(verdict_message(&f).contains("gate: load — t::t0aaaaa was killed at the 10.005s deadline and its rerun of the same tree passed in 0.231s"), "{}", verdict_message(&f));
    assert!(
        meter(&f).contains(" reruns=t::t0aaaaa:timeout/load"),
        "{}",
        meter(&f)
    );
}

#[test_id(tcg4150)]
#[test]
fn a_flip_bead_quotes_the_first_runs_terminal_status_not_its_slow_progress_line() {
    let f = rerun_fake(FIRST_SLOW_THEN_TIMEOUT, Some(RERUN_GREEN_SLOW));
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    let body = f.fix_beads.borrow()[0].3.clone();
    assert!(
        body.contains("First run: TIMEOUT [  10.005s] (1/1) bin/t t::t0aaaaa\n"),
        "{body}"
    );
}

#[test_id(tsvl2b8)]
#[test]
fn a_slow_timeout_kill_cleared_by_its_rerun_with_no_verdict_or_judged_the_branchs_is_branch_red() {
    for ruling in [Err("no agent".to_string()), flip_ruling(FlipCall::Branch)] {
        let f = rerun_fake(RERUN_TIMEOUT, Some(RERUN_GREEN_SLOW));
        *f.flip_judge.borrow_mut() = ruling;
        assert_eq!(f.run(), FAIL, "{}", f.stderr());
        assert!(
            f.verdict_line().contains("reason=branch-red"),
            "{}",
            f.verdict_line()
        );
        assert!(f.fix_beads.borrow().is_empty() && f.registry_rows.borrow().is_empty());
    }
}

#[test_id(t7qmerp)]
#[test]
fn several_slow_timeout_kills_in_one_run_are_each_judged_and_a_host_ruling_disables_nothing() {
    let f = rerun_fake(&many_reds("TIMEOUT", 3), Some(&many_reds("PASS", 3)));
    *f.flip_judge.borrow_mut() = flip_ruling(FlipCall::Host);
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert!(f.fix_beads.borrow().is_empty() && f.registry_rows.borrow().is_empty());
    assert_eq!(f.flip_asks.borrow().len(), 3);
    assert!(!f.stderr().contains("held back"), "{}", f.stderr());
    for ruling in [Err("no agent".to_string()), flip_ruling(FlipCall::Branch)] {
        let f = rerun_fake(&many_reds("TIMEOUT", 3), Some(&many_reds("PASS", 3)));
        *f.flip_judge.borrow_mut() = ruling;
        assert_eq!(f.run(), FAIL, "{}", f.stderr());
        assert!(f.registry_rows.borrow().is_empty());
    }
}

#[test_id(tklnfq1)]
#[test]
fn a_slow_kill_beside_an_assertion_flip_disables_only_the_flip() {
    let first = "     TIMEOUT [  10.010s] (1/2) bin/t t::t0aaaaa\n        FAIL [   0.010s] (2/2) bin/t t::t0bbbbb\n     Summary [  10.010s] 2 tests run: 0 passed, 2 failed, 0 skipped\n";
    let again = "        PASS [   0.010s] (1/2) bin/t t::t0aaaaa\n        PASS [   0.010s] (2/2) bin/t t::t0bbbbb\n";
    let f = rerun_fake(first, Some(again));
    *f.flip_judge.borrow_mut() = flip_ruling(FlipCall::Test);
    *f.flip_judge_for.borrow_mut() = vec![("t::t0aaaaa".into(), flip_ruling(FlipCall::Host))];
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    let rows: Vec<String> = f
        .registry_rows
        .borrow()
        .iter()
        .map(|r| r.0.clone())
        .collect();
    assert_eq!(rows, ["test:t0bbbbb"]);
}

#[test_id(t9pu12h)]
#[test]
fn a_flip_whose_row_is_refused_is_no_verdict_flip_unrecorded() {
    let f = rerun_fake(RERUN_RED, Some(RERUN_GREEN));
    *f.flip_judge.borrow_mut() = flip_ruling(FlipCall::Test);
    *f.row_refused.borrow_mut() = Some("registry busy".into());
    assert_eq!(f.run(), NOVERDICT);
    assert!(
        f.stderr().contains("registry busy") && f.stderr().contains("t::t0aaaaa"),
        "{}",
        f.stderr()
    );
    assert!(meter(&f).contains("flip-unrecorded"), "{}", meter(&f));
    assert_eq!(certified(&f, "pass"), 0);
}

#[test_id(tr05ln7)]
#[test]
fn a_red_beside_a_failed_build_is_not_rerun() {
    let f = rerun_fake(RERUN_RED, Some(RERUN_GREEN));
    f.unit_runs.borrow_mut().insert(
        (MERGE_SHA.into(), "build"),
        (101, "error[E0308]: mismatched types".into()),
    );
    assert_eq!(f.run(), FAIL);
    assert!(rerun_cmds(&f).is_empty());
}

#[test_id(toh7n9h)]
#[test]
fn a_red_fence_that_printed_no_gate_step_line_keeps_the_gate_red_after_a_flip() {
    let f = rerun_fake(RERUN_RED, Some(RERUN_GREEN));
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, "the fence found an offender".into()));
    assert_eq!(f.run(), FAIL, "{}", f.stderr());
    assert_eq!(rerun_cmds(&f).len(), 1);
    assert_eq!(f.registry_rows.borrow().len(), 1);
    assert!(
        verdict_message(&f).contains("the fence red is charged to this branch.\n"),
        "{}",
        verdict_message(&f)
    );
}

#[test_id(tk4s30s)]
#[test]
fn a_rerun_that_shows_the_test_neither_passing_nor_failing_is_unproven_and_stays_red() {
    let f = rerun_fake(RERUN_RED, None);
    assert_eq!(f.run(), FAIL);
    assert!(
        f.stderr().contains("not rerun: t::t0aaaaa"),
        "{}",
        f.stderr()
    );
    assert!(f.registry_rows.borrow().is_empty());
}

#[test_id(tuvnjvo)]
#[test]
fn a_flip_with_no_test_id_stays_the_branchs_red_and_writes_no_row() {
    let f = rerun_fake("        FAIL [   0.010s] (1/1) bin/t t::flip\n     Summary [   0.010s] 1 test run: 0 passed, 1 failed, 0 skipped\n", Some("        PASS [   0.010s] (1/1) bin/t t::flip\n"));
    assert_eq!(f.run(), FAIL);
    assert!(f.stderr().contains("carries no test id"), "{}", f.stderr());
    assert!(f.fix_beads.borrow().is_empty() && f.registry_rows.borrow().is_empty());
}

const INTEGRATION_RED: &str = "        FAIL [   4.558s] (1/1) spira-runtime::it t::t0aaaaa\n     Summary [   4.558s] 1 test run: 0 passed, 1 failed, 0 skipped";
const INTEGRATION_GREEN: &str = "        PASS [   4.000s] (1/1) spira-runtime::it t::t0aaaaa\n     Summary [   4.000s] 1 test run: 1 passed, 0 failed, 0 skipped";

fn red_fence_beside(first: &str, again: &str) -> Fake {
    let f = rerun_fake(first, Some(again));
    f.runs.borrow_mut().insert(
        MERGE_SHA.into(),
        (1, "gate-step RED rc=1 :: fence-f".into()),
    );
    f
}

#[test_id(tb8u93p)]
#[test]
fn a_flip_beside_a_red_fence_is_rerun_and_judged_and_the_fence_still_fails_the_gate() {
    let f = red_fence_beside(RERUN_RED, RERUN_GREEN);
    assert_eq!(f.run(), FAIL, "{}", f.stderr());
    assert_eq!(rerun_cmds(&f).len(), 1, "{}", f.stderr());
    assert_eq!(f.flip_asks.borrow().len(), 1);
    assert_eq!(f.fix_beads.borrow().len(), 1);
    assert_eq!(f.registry_rows.borrow().len(), 1);
    assert!(
        f.verdict_line().contains("reason=branch-red")
            && f.verdict_line().ends_with("suite=fence-f"),
        "{}",
        f.verdict_line()
    );
    let said = verdict_message(&f);
    assert!(
        said.contains("fences pass, so the fence red is charged to this branch: fence-f"),
        "{said}"
    );
    assert!(said.contains("gate: flipped \u{2014} t::t0aaaaa"), "{said}");
    assert!(!said.contains("its tests were not run"), "{said}");
    assert_eq!(certified(&f, "pass"), 0);
}

#[test_id(tm2g98a)]
#[test]
fn a_test_red_twice_beside_a_red_fence_is_named_red_twice_not_charged_on_the_bases_fences() {
    let f = red_fence_beside(RERUN_RED, RERUN_RED);
    assert_eq!(f.run(), FAIL, "{}", f.stderr());
    assert_eq!(rerun_cmds(&f).len(), 1, "{}", f.stderr());
    let said = verdict_message(&f);
    assert!(
        said.contains("gate: red twice on the same tree") && said.contains(": t::t0aaaaa"),
        "{said}"
    );
    assert!(
        said.contains("the fence red is charged to this branch: fence-f"),
        "{said}"
    );
    assert!(
        !said.contains("its tests were not run") && !said.contains("branch: t::t0aaaaa"),
        "{said}"
    );
    assert!(
        f.verdict_line().ends_with("suite=fence-f"),
        "{}",
        f.verdict_line()
    );
    assert!(f.registry_rows.borrow().is_empty());
}

#[test_id(tatobx7)]
#[test]
fn a_flip_beside_a_fence_the_base_is_red_on_too_passes_with_both_judgements() {
    let f = red_fence_beside(RERUN_RED, RERUN_GREEN);
    f.runs
        .borrow_mut()
        .insert(BASE.into(), (1, "gate-step RED rc=1 :: fence-f".into()));
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert_eq!(f.registry_rows.borrow().len(), 1);
    let said = f.stderr();
    assert!(
        said.contains("red on local/main too, so not this branch's): fence-f\n")
            && said.contains("gate: flipped \u{2014} t::t0aaaaa"),
        "{said}"
    );
}

#[test_id(t5ktfql)]
#[test]
fn a_red_in_a_tests_target_is_rerun_there_and_judged() {
    let f = rerun_fake(INTEGRATION_RED, Some(INTEGRATION_GREEN));
    let status = f.run();
    assert!(!f.stderr().contains("not rerun"), "{}", f.stderr());
    assert_eq!(status, PASS, "{}", f.stderr());
    assert_eq!(f.flip_asks.borrow().len(), 1);
    assert_eq!(f.registry_rows.borrow().len(), 1);
    let cmds = rerun_cmds(&f);
    assert!(
        cmds.len() == 1 && cmds[0].contains(" --tests -E 'test(=t::t0aaaaa)'"),
        "{cmds:?}"
    );
}

/// The commands a judge's two reruns ran for the flip `red` shows; the gate's own rerun comes first.
fn judge_rerun_cmds(red: &str, green: &str) -> (String, Vec<String>) {
    let f = unit_fake(&["spira-config/src/lib.rs"]);
    f.put_var("SPIRA_GATE_BEAD", "sp-a");
    f.unit_runs
        .borrow_mut()
        .insert((MERGE_SHA.into(), "test"), (101, red.into()));
    f.unit_runs
        .borrow_mut()
        .insert((MERGE_SHA.into(), "test-rerun"), (0, green.into()));
    *f.flip_judge.borrow_mut() = flip_ruling(FlipCall::Host);
    *f.judge_calls_on_flip.borrow_mut() = vec![Side::Base, Side::Branch];
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    let mut cmds = rerun_cmds(&f);
    assert_eq!(cmds.len(), 3, "{cmds:?}");
    (cmds.remove(0), cmds)
}

#[test_id(tfdsf6l)]
#[test]
fn a_judges_rerun_of_a_lib_test_builds_only_that_crates_lib() {
    let (gates, judges) = judge_rerun_cmds(
        &INTEGRATION_RED.replace("spira-runtime::it", "spira-runtime"),
        &INTEGRATION_GREEN.replace("spira-runtime::it", "spira-runtime"),
    );
    assert!(gates.matches(" -p ").count() > 1, "{gates}");
    for c in judges {
        assert_eq!(c.matches(" -p ").count(), 1, "{c}");
        assert!(
            c.ends_with(" -p spira-runtime --lib -E 'test(=t::t0aaaaa)'"),
            "{c}"
        );
        assert!(c.contains(crate::compose::NEXTEST_CONFIG), "{c}");
    }
}

#[test_id(t3vmrlk)]
#[test]
fn a_judges_rerun_of_a_tests_target_builds_only_that_target() {
    let (gates, judges) = judge_rerun_cmds(INTEGRATION_RED, INTEGRATION_GREEN);
    assert!(gates.contains(" --tests -E 'test(="), "{gates}");
    for c in judges {
        assert_eq!(c.matches(" -p ").count(), 1, "{c}");
        assert!(
            c.ends_with(" -p spira-runtime --test it -E 'test(=t::t0aaaaa)'"),
            "{c}"
        );
    }
}

#[test_id(tz400tw)]
#[test]
fn a_judges_rerun_of_a_bin_test_builds_only_that_binary() {
    let (_, judges) = judge_rerun_cmds(
        &INTEGRATION_RED.replace("spira-runtime::it", "spira-runtime::bin/tool"),
        &INTEGRATION_GREEN.replace("spira-runtime::it", "spira-runtime::bin/tool"),
    );
    for c in judges {
        assert!(
            c.ends_with(" -p spira-runtime --bin tool -E 'test(=t::t0aaaaa)'"),
            "{c}"
        );
    }
}

#[test_id(tzce08l)]
#[test]
fn a_judges_rerun_of_a_libtest_red_is_the_gates_own_rerun() {
    let (gates, judges) = judge_rerun_cmds(
        RERUN_LIBTEST_RED,
        "test x::t0aaaaa ... ok\ntest result: ok. 1 passed",
    );
    assert_eq!(judges, [gates.clone(), gates]);
}

#[test_id(t4lbrcu)]
#[test]
fn a_gate_that_asks_the_judge_logs_the_sessions_and_its_reruns_seconds() {
    let phases = |f: &Fake| -> Vec<String> {
        let m = meter(f);
        let list = m.split(" phases=").nth(1).expect(&m);
        let list = list.split(' ').next().unwrap_or_default();
        list.split(',')
            .filter(|p| p.starts_with("judge"))
            .map(String::from)
            .collect()
    };
    let flip = rerun_fake(RERUN_RED, Some(RERUN_GREEN));
    *flip.judge_calls_on_flip.borrow_mut() = vec![Side::Base];
    flip.judge_thinks.set(100);
    flip.run();
    assert_eq!(phases(&flip), ["judge:107", "judge-rerun:7"]);
    // test, test-rerun and the judge's one rerun, and none of its thinking
    assert!(meter(&flip).contains(" test_clock=21s"), "{}", meter(&flip));

    let shared = flip_fake(Ok(vec![
        other_red("sp-x", "t1", "a.rs"),
        other_red("sp-y", "t2", "b.rs"),
    ]));
    shared.judge_thinks.set(100);
    shared.run();
    assert_eq!(shared.judge_asks.borrow().len(), 1);
    assert_eq!(phases(&shared), ["judge:100", "judge-rerun:0"]);

    let unasked = rerun_fake(RERUN_RED, Some(RERUN_RED));
    unasked.run();
    assert!(unasked.flip_asks.borrow().is_empty());
    assert!(phases(&unasked).is_empty(), "{}", meter(&unasked));
}

#[test_id(t10ebrf)]
#[test]
fn the_shared_red_judges_rerun_builds_only_the_binaries_the_reds_are_in() {
    let red = "        FAIL [   0.010s] (1/3) spira-runtime t::a\n        FAIL [   0.010s] (2/3) spira-sim::it t::b\n        FAIL [   0.010s] (3/3) spira-runtime t::c\n     Summary [   0.010s] 3 tests run: 0 passed, 3 failed, 0 skipped";
    let other = |bead: &str, tip: &str, file: &str| {
        let digest = spira_config::ejection::digest(tip, &[file.into()], red);
        (bead.to_string(), digest)
    };
    let f = flip_fake_with(
        red,
        Ok(vec![
            other("sp-x", "t1", "a.rs"),
            other("sp-y", "t2", "b.rs"),
        ]),
    );
    *f.judge_calls.borrow_mut() = vec![Side::Base];
    f.run();
    assert_eq!(f.judge_asks.borrow().len(), 1);
    let cmd = f
        .cmds
        .borrow()
        .iter()
        .rfind(|c| c.contains("_g_rc"))
        .cloned();
    let cmd = cmd.unwrap_or_else(|| panic!("{:?}", f.cmds.borrow()));
    assert_eq!(cmd.matches(" -p ").count(), 2, "{cmd}");
    assert!(
        cmd.contains(" -p spira-runtime --lib -E 'test(=t::a) | test(=t::c)'; _g_rc=$?; ")
            && cmd.ends_with(" -p spira-sim --test it -E 'test(=t::b)' || _g_rc=$?; exit $_g_rc"),
        "{cmd}"
    );
}

/// A workspace where `declarer`'s tests launch `helpers`, each a package with one binary of its name.
fn declaring_metadata(declarer: &str, helpers: &[&str]) -> String {
    let mut members: Vec<(&str, &[&str])> = vec![("gate", &[]), (declarer, &[])];
    members.extend(["helper", "newer"].map(|h| (h, &[] as &[&str])));
    let mut meta = metadata_json(&members);
    for h in ["helper", "newer"] {
        meta = meta.replace(
            &format!(r#""manifest_path":"/t/{h}/Cargo.toml","dependencies":[],"targets":[{{"kind":["lib"]}},{{"kind":["bin"]}}"#),
            &format!(r#""manifest_path":"/t/{h}/Cargo.toml","dependencies":[],"targets":[{{"kind":["lib"]}},{{"kind":["bin"],"name":"{h}-bin"}}"#),
        );
    }
    meta.replace(
        &format!(r#""name":"{declarer}","#),
        &format!(
            r#""name":"{declarer}","metadata":{{"spira":{{"test-bins":["{}"]}}}},"#,
            helpers.join(r#"",""#)
        ),
    )
}

/// The base declares one helper and the branch one more.
fn declare_helpers(f: &Fake, declarer: &str) {
    let mut metadata = f.metadata.borrow_mut();
    metadata.insert(
        MERGE_SHA.into(),
        Ok(declaring_metadata(declarer, &["helper", "newer"])),
    );
    metadata.insert(BASE.into(), Ok(declaring_metadata(declarer, &["helper"])));
}

/// A judge asked for the base then the branch: only the base builds, only what the base declares,
/// and the branch's programs are kept across that build.
fn assert_base_builds_its_helpers(f: &Fake, rerun: &str) {
    let cmds = f.cmds.borrow().clone();
    let judged: Vec<usize> = (0..cmds.len())
        .filter(|i| cmds[*i].contains(rerun))
        .collect();
    let [.., base, branch] = judged[..] else {
        panic!("{rerun}: {cmds:#?}")
    };
    let (build, tests) = cmds[base]
        .split_once("; tools/test-sandbox/runner ")
        .unwrap_or_else(|| panic!("the base runs no build before its tests: {}", cmds[base]));
    assert!(
        build.starts_with("cargo build ") && build.contains(" -p helper --bins || "),
        "{build}"
    );
    assert_eq!(build.matches(" -p ").count(), 1, "{build}");
    assert!(!tests.contains("cargo build"), "{tests}");
    assert_eq!(cmds[branch], format!("tools/test-sandbox/runner {tests}"));
    let keep = &cmds[base - 1];
    let restore = &cmds[base + 1];
    assert!(
        keep.contains("for b in helper-bin; do") && keep.contains("cp -p target/debug/$b "),
        "{keep}"
    );
    assert!(
        restore.contains("for b in helper-bin; do")
            && restore.contains("mv -f target/debug/.judge-keep/$b target/debug/$b")
            && restore.contains("else rm -f target/debug/$b;"),
        "{restore}"
    );
    assert!(base + 1 < branch);
}

#[test_id(t38f2ba)]
#[test]
fn a_flip_judges_base_rerun_builds_the_helpers_the_base_declares() {
    let f = rerun_fake(INTEGRATION_RED, Some(INTEGRATION_GREEN));
    declare_helpers(&f, "spira-runtime");
    touch(&f, &["spira-runtime/src/x.rs"]);
    *f.judge_calls_on_flip.borrow_mut() = vec![Side::Base, Side::Branch];
    f.phase_secs.set(7);
    f.run();
    assert_eq!(f.flip_asks.borrow().len(), 1, "{}", f.stderr());
    assert_base_builds_its_helpers(&f, " -p spira-runtime --test it -E 'test(=t::t0aaaaa)'");
    // keep, build-and-test, restore, then the branch's tests
    assert!(meter(&f).contains(",judge-rerun:28"), "{}", meter(&f));
}

#[test_id(tw9bv2m)]
#[test]
fn the_shared_red_judges_base_rerun_builds_the_helpers_the_base_declares() {
    let red = "        FAIL [   0.010s] (1/1) spira-runtime::it t::a\n     Summary [   0.010s] 1 test run: 0 passed, 1 failed, 0 skipped";
    let other = |bead: &str, tip: &str, file: &str| {
        let digest = spira_config::ejection::digest(tip, &[file.into()], red);
        (bead.to_string(), digest)
    };
    let f = flip_fake_with(
        red,
        Ok(vec![
            other("sp-x", "t1", "a.rs"),
            other("sp-y", "t2", "b.rs"),
        ]),
    );
    declare_helpers(&f, "spira-runtime");
    *f.judge_calls.borrow_mut() = vec![Side::Base, Side::Branch];
    f.run();
    assert_eq!(f.judge_asks.borrow().len(), 1, "{}", f.stderr());
    assert_base_builds_its_helpers(&f, " -p spira-runtime --test it -E 'test(=t::a)'");
}

#[test_id(tin0jrx)]
#[test]
fn a_judges_whole_rerun_of_a_libtest_red_builds_the_helpers_the_base_declares() {
    let f = rerun_fake(
        RERUN_LIBTEST_RED,
        Some("test x::t0aaaaa ... ok\ntest result: ok. 1 passed"),
    );
    f.unit_runs.borrow_mut().insert(
        (MERGE_SHA.into(), "test-rerun"),
        (
            0,
            "test x::t0aaaaa ... ok\ntest result: ok. 1 passed".into(),
        ),
    );
    declare_helpers(&f, "sim");
    touch(&f, &["sim/src/x.rs"]);
    *f.judge_calls_on_flip.borrow_mut() = vec![Side::Base, Side::Branch];
    f.run();
    assert_eq!(f.flip_asks.borrow().len(), 1, "{}", f.stderr());
    assert_base_builds_its_helpers(&f, " -p sim --test git_idle -- --exact ");
}

#[test_id(t462pk0)]
#[test]
fn a_judges_base_rerun_builds_the_wrapper_nextest_runs_around_every_test() {
    let f = rerun_fake(INTEGRATION_RED, Some(INTEGRATION_GREEN));
    let wrapped = declaring_metadata("spira-runtime", &["helper"]).replace(
        r#""name":"newer","#,
        r#""name":"newer","metadata":{"spira":{"test-wrapper":true}},"#,
    );
    f.metadata.borrow_mut().insert(BASE.into(), Ok(wrapped));
    *f.judge_calls_on_flip.borrow_mut() = vec![Side::Base];
    f.run();
    let base = rerun_cmds(&f).pop().unwrap_or_default();
    assert!(base.contains(" -p helper -p newer --bins || "), "{base}");
}

#[test_id(tkqmddv)]
#[test]
fn a_judge_whose_base_tree_cannot_be_read_runs_no_base_test() {
    let f = rerun_fake(INTEGRATION_RED, Some(INTEGRATION_GREEN));
    f.metadata
        .borrow_mut()
        .insert(BASE.into(), Err("no manifest".into()));
    *f.judge_calls_on_flip.borrow_mut() = vec![Side::Base];
    f.run();
    let asks = f.flip_asks.borrow();
    let said = &asks[0].reruns[0].1;
    assert!(said.contains("no manifest"), "{said}");
    assert_eq!(rerun_cmds(&f).len(), 1, "{:?}", rerun_cmds(&f));
}

#[test_id(tn0hwa3)]
#[test]
fn a_red_fence_still_fails_the_gate_when_the_rerun_beside_it_is_cut_or_its_row_refused() {
    let cut = red_fence_beside(RERUN_RED, RERUN_GREEN);
    cut.unit_runs
        .borrow_mut()
        .insert((MERGE_SHA.into(), "test-rerun"), (124, String::new()));
    let refused = red_fence_beside(RERUN_RED, RERUN_GREEN);
    *refused.row_refused.borrow_mut() = Some("registry busy".into());
    for (f, why) in [
        (cut, "phase `test-rerun` was running"),
        (refused, "registry busy"),
    ] {
        assert_eq!(f.run(), FAIL, "{}", f.stderr());
        assert!(
            f.verdict_line().ends_with("suite=fence-f"),
            "{}",
            f.verdict_line()
        );
        let said = verdict_message(&f);
        assert!(said.contains(why), "{said}");
    }
}

#[test_id(tgklc8c)]
#[test]
fn a_cut_rerun_beside_a_fence_the_base_is_red_on_too_is_no_verdict() {
    let f = red_fence_beside(RERUN_RED, RERUN_GREEN);
    f.runs
        .borrow_mut()
        .insert(BASE.into(), (1, "gate-step RED rc=1 :: fence-f".into()));
    f.unit_runs
        .borrow_mut()
        .insert((MERGE_SHA.into(), "test-rerun"), (124, String::new()));
    assert_eq!(f.run(), NOVERDICT, "{}", f.stderr());
    assert_eq!(certified(&f, "pass"), 0);
}

#[test_id(tykowwt)]
#[test]
fn only_the_tests_the_branch_is_charged_with_are_listed_as_charged_without_a_base_comparison() {
    let first = "        FAIL [   0.010s] (1/2) bin/t t::t0aaaaa\n        FAIL [   0.010s] (2/2) bin/t t::t0bbbbb\n     Summary [   0.010s] 2 tests run: 0 passed, 2 failed, 0 skipped\n";
    let again = "        PASS [   0.010s] (1/2) bin/t t::t0aaaaa\n        PASS [   0.010s] (2/2) bin/t t::t0bbbbb\n";
    let f = red_fence_beside(first, again);
    f.runs
        .borrow_mut()
        .insert(BASE.into(), (1, "gate-step RED rc=1 :: fence-f".into()));
    *f.flip_judge_for.borrow_mut() = vec![("t::t0aaaaa".into(), flip_ruling(FlipCall::Branch))];
    assert_eq!(f.run(), FAIL, "{}", f.stderr());
    assert!(
        verdict_message(&f)
            .contains("charged to this branch without a base comparison: t::t0aaaaa\n"),
        "{}",
        verdict_message(&f)
    );
}

fn shared_beside_an_inherited_fence(call: Call) -> Fake {
    let f = flip_fake_with(
        FLIP_OUT_NEXTEST,
        Ok(vec![
            other_nextest_red("sp-x", "t1", "a.rs"),
            other_nextest_red("sp-y", "t2", "b.rs"),
        ]),
    );
    for at in [MERGE_SHA, BASE] {
        f.runs
            .borrow_mut()
            .insert(at.into(), (1, "gate-step RED rc=1 :: fence-f".into()));
    }
    *f.judge.borrow_mut() = Ok(Judged {
        call,
        evidence: "ran the base".into(),
    });
    f
}

#[test_id(thqr0b4)]
#[test]
fn a_shared_red_beside_a_fence_the_base_is_red_on_too_is_judged_and_the_ruling_decides() {
    let cleared = shared_beside_an_inherited_fence(Call::Base);
    assert_eq!(cleared.run(), PASS, "{}", cleared.stderr());
    assert!(
        cleared
            .stderr()
            .contains("ruled the red the base's, not this branch's: ran the base"),
        "{}",
        cleared.stderr()
    );
    let charged = shared_beside_an_inherited_fence(Call::Branch);
    assert_eq!(charged.run(), FAIL, "{}", charged.stderr());
    assert!(
        verdict_message(&charged).contains("ruled the red this branch's: ran the base"),
        "{}",
        verdict_message(&charged)
    );
}

/// The printed message of a FAIL verdict, apart from the lines said while the trial ran.
fn verdict_message(f: &Fake) -> String {
    let said = f.err.borrow();
    said.iter()
        .find(|l| l.contains("own gate failed"))
        .cloned()
        .unwrap_or_default()
}

/// A nextest run of `n` distinct tests, `t::t0000001` onward, every one with `status`.
fn many_reds(status: &str, n: usize) -> String {
    let mut out: String = (1..=n)
        .map(|i| format!("        {status} [   0.010s] ({i}/{n}) bin/t t::t00000{i}\n"))
        .collect();
    let (passed, failed) = if status == "PASS" { (n, 0) } else { (0, n) };
    out.push_str(&format!(
        "     Summary [   0.010s] {n} tests run: {passed} passed, {failed} failed, 0 skipped"
    ));
    out
}

#[test_id(t7eja4q)]
#[test]
fn as_many_flips_as_the_cap_or_fewer_are_each_recorded_and_the_item_passes() {
    let f = rerun_fake(&many_reds("FAIL", 2), Some(&many_reds("PASS", 2)));
    *f.flip_judge.borrow_mut() = flip_ruling(FlipCall::Test);
    assert_eq!(f.run(), PASS);
    assert_eq!(f.fix_beads.borrow().len(), 2);
    assert_eq!(f.registry_rows.borrow().len(), 2);
    assert!(!f.stderr().contains("held back"), "{}", f.stderr());
}

#[test_id(tu45wjn)]
#[test]
fn flips_beyond_the_cap_file_nothing_are_named_as_held_back_and_the_item_goes_back() {
    let f = rerun_fake(&many_reds("FAIL", 4), Some(&many_reds("PASS", 4)));
    let status = f.run();
    assert_eq!(
        (status, f.fix_beads.borrow().len()),
        (FAIL, 3),
        "(status, fix beads)"
    );
    let rows: Vec<String> = f
        .registry_rows
        .borrow()
        .iter()
        .map(|r| r.0.clone())
        .collect();
    assert_eq!(rows, ["test:t000001", "test:t000002", "test:t000003"]);
    let verdict = verdict_message(&f);
    assert!(
        verdict.contains("\ngate: held back by the flip cap (3): t::t000004 "),
        "{verdict}"
    );
    assert!(
        meter(&f).contains("t::t000003:red/green,t::t000004:red/held"),
        "{}",
        meter(&f)
    );
    assert_eq!(certified(&f, "pass"), 0);
}

#[test_id(tiscj3i)]
#[test]
fn every_judged_flip_ruled_the_hosts_takes_the_held_ones_with_it_and_charges_nobody() {
    let f = rerun_fake(&many_reds("FAIL", 7), Some(&many_reds("PASS", 7)));
    *f.flip_judge.borrow_mut() = flip_ruling(FlipCall::Host);
    assert_eq!(f.run(), NOVERDICT, "{}", f.stderr());
    assert!(
        f.verdict_line().contains("reason=host "),
        "{}",
        f.verdict_line()
    );
    assert_eq!((certified(&f, "red"), certified(&f, "infra")), (0, 1));
    assert!(f.fix_beads.borrow().is_empty() && f.registry_rows.borrow().is_empty());
    let why = f
        .err
        .borrow()
        .iter()
        .flat_map(|s| s.lines())
        .find_map(|l| l.strip_prefix(HOST_LINE).map(str::to_string))
        .expect("the sentence for the item");
    assert!(
        why.contains("t::t000003") && why.contains("t::t000007") && why.ends_with("at this tip."),
        "{why}"
    );
}

#[test_id(t2ipkjz)]
#[test]
fn held_flips_stay_red_when_one_judged_flip_is_the_branchs_or_left_unruled() {
    for ruling in [flip_ruling(FlipCall::Branch), Err("unsure".into())] {
        let f = rerun_fake(&many_reds("FAIL", 4), Some(&many_reds("PASS", 4)));
        *f.flip_judge.borrow_mut() = flip_ruling(FlipCall::Host);
        *f.flip_judge_for.borrow_mut() = vec![("t::t000002".into(), ruling)];
        assert_eq!(f.run(), FAIL, "{}", f.stderr());
        assert_eq!(certified(&f, "red"), 1);
    }
}

#[test_id(tbyjsvv)]
#[test]
fn held_flips_that_other_beads_also_showed_stay_red_and_file_no_deletion() {
    let first = many_reds("FAIL", 4);
    let digest = |bead: &str, tip: &str, file: &str| {
        (
            bead.to_string(),
            spira_config::ejection::digest(tip, &[file.into()], &first),
        )
    };
    let f = rerun_fake(&first, Some(&many_reds("PASS", 4)));
    *f.prior_failures.borrow_mut() = Ok(vec![
        digest("sp-x", "t1", "a.rs"),
        digest("sp-y", "t2", "b.rs"),
    ]);
    let status = f.run();
    assert_eq!(
        (status, f.flips.borrow().len()),
        (FAIL, 0),
        "(status, deletion incidents)"
    );
    assert_eq!(
        (f.fix_beads.borrow().len(), certified(&f, "pass")),
        (3, 0),
        "(fix beads, certified passes)"
    );
    let verdict = verdict_message(&f);
    assert!(
        verdict.contains("\ngate: held back by the flip cap (3): t::t000004 "),
        "{verdict}"
    );
}

#[test_id(tmhqnd6)]
#[test]
fn held_flips_beside_a_red_base_fence_are_still_named_on_the_verdict() {
    let f = rerun_fake(&many_reds("FAIL", 4), Some(&many_reds("PASS", 4)));
    f.runs
        .borrow_mut()
        .insert(BASE.into(), (1, "gate-step RED rc=1 :: fence-f".into()));
    assert_eq!(f.run(), FAIL, "{}", f.stderr());
    let verdict = verdict_message(&f);
    assert!(verdict.contains("gate: local/main is red on:"), "{verdict}");
    assert!(
        !verdict.contains("red on this branch and not on"),
        "{verdict}"
    );
    assert!(
        verdict.contains("\ngate: held back by the flip cap (3): t::t000004 "),
        "{verdict}"
    );
}

#[test_id(tld5v6r)]
#[test]
fn held_flips_stay_the_branchs_red_when_the_base_was_never_tried() {
    let f = rerun_fake(&many_reds("FAIL", 4), Some(&many_reds("PASS", 4)));
    f.runs
        .borrow_mut()
        .insert(BASE.into(), (NOVERDICT, "base-host-broke".into()));
    assert_eq!(f.run(), FAIL, "{}", f.stderr());
    let verdict = verdict_message(&f);
    assert!(
        verdict.contains("\ngate: held back by the flip cap (3): t::t000004 "),
        "{verdict}"
    );
    assert!(
        verdict.contains("local/main gave no verdict") && verdict.contains("base-host-broke"),
        "{verdict}"
    );
    assert!(!verdict.contains("fences pass"), "{verdict}");
}

#[test_id(thocb57)]
#[test]
fn only_a_recorded_flip_uses_the_cap_and_every_flip_after_the_third_row_is_held() {
    let names = [
        "t000001", "noid_a", "t000002", "t000003", "noid_b", "t000004",
    ];
    let run = |status: &str, tally: &str| {
        let lines: String = names
            .iter()
            .map(|n| format!("        {status} [   0.010s] (1/6) bin/t t::{n}\n"))
            .collect();
        format!("{lines}     Summary [   0.010s] 6 tests run: {tally}, 0 skipped")
    };
    let f = rerun_fake(
        &run("FAIL", "0 passed, 6 failed"),
        Some(&run("PASS", "6 passed, 0 failed")),
    );
    *f.flip_judge.borrow_mut() = flip_ruling(FlipCall::Test);
    assert_eq!(f.run(), FAIL);
    let rows: Vec<String> = f
        .registry_rows
        .borrow()
        .iter()
        .map(|r| r.0.clone())
        .collect();
    assert_eq!(rows, ["test:t000001", "test:t000002", "test:t000003"]);
    let verdict = verdict_message(&f);
    assert!(
        verdict.contains("so no registry row can hold it: t::noid_a\n"),
        "{verdict}"
    );
    assert!(
        verdict.contains("flip cap (3): t::noid_b t::t000004 "),
        "{verdict}"
    );
    assert!(
        meter(&f).contains("t::noid_b:red/held,t::t000004:red/held"),
        "{}",
        meter(&f)
    );
}

#[test_id(tpwcbp4)]
#[test]
fn a_flip_beside_a_test_red_twice_is_recorded_and_the_item_still_goes_back() {
    let first = "        FAIL [   0.010s] (1/2) bin/t t::t0aaaaa\n        FAIL [   0.010s] (2/2) bin/t t::t0bbbbb\n     Summary [   0.010s] 2 tests run: 0 passed, 2 failed, 0 skipped\n";
    let again = "        PASS [   0.010s] (1/2) bin/t t::t0aaaaa\n        FAIL [   0.010s] (2/2) bin/t t::t0bbbbb\n";
    let f = rerun_fake(first, Some(again));
    *f.flip_judge.borrow_mut() = flip_ruling(FlipCall::Test);
    assert_eq!(f.run(), FAIL);
    assert_eq!(f.registry_rows.borrow().len(), 1);
    assert_eq!(f.registry_rows.borrow()[0].0, "test:t0aaaaa");
    assert!(
        f.stderr().contains("red twice on the same tree"),
        "{}",
        f.stderr()
    );
    assert!(f.stderr().contains("t::t0bbbbb"), "{}", f.stderr());
    assert_eq!(certified(&f, "pass"), 0);
}

#[test_id(tkdo1aa)]
#[test]
fn a_rerun_cut_by_the_clock_is_no_verdict_never_a_pass() {
    let f = rerun_fake(RERUN_RED, None);
    f.unit_runs
        .borrow_mut()
        .insert((MERGE_SHA.into(), "test-rerun"), (124, String::new()));
    assert_eq!(f.run(), NOVERDICT);
    assert_eq!(certified(&f, "pass"), 0);
    assert!(f.fix_beads.borrow().is_empty() && f.registry_rows.borrow().is_empty());
}

#[test_id(tle00r1)]
#[test]
fn a_suites_composition_never_reruns_a_red_test() {
    let f = Fake::new();
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, RERUN_RED.into()));
    assert_ne!(f.run(), PASS);
    assert!(rerun_cmds(&f).is_empty());
}

fn certified(f: &Fake, outcome: &str) -> usize {
    f.lc.borrow().iter().filter(|c| c[2] == outcome).count()
}

#[test_id(tbr44e6)]
#[test]
fn a_unit_red_whose_diff_shares_a_path_with_the_other_beads_is_the_branchs_whatever_the_status_letters(
) {
    let f = flip_fake(Ok(vec![
        other_red("sp-x", "t1", "src/a.rs"),
        other_red("sp-y", "t2", "b.rs"),
    ]));
    assert_eq!(f.run(), FAIL);
    assert_eq!(f.failures.borrow().len(), 1);
}

#[test_id(tabdsg7)]
#[test]
fn a_shared_unit_red_the_judge_gives_no_verdict_on_is_the_branchs_and_files_nothing() {
    let f = flip_fake(Ok(vec![
        other_red("sp-x", "t1", "a.rs"),
        other_red("sp-y", "t2", "b.rs"),
    ]));
    assert_eq!(f.run(), FAIL);
    assert!(
        f.verdict_line().contains("reason=branch-red"),
        "{}",
        f.verdict_line()
    );
    assert_eq!((certified(&f, "pass"), certified(&f, "red")), (0, 1));
    assert!(
        f.flips.borrow().is_empty()
            && f.fix_beads.borrow().is_empty()
            && f.registry_rows.borrow().is_empty()
    );
    let said = verdict_message(&f);
    assert!(
        said.contains("the gate judge gave no verdict (the judge is not scripted)"),
        "{said}"
    );
    assert!(said.contains("t::flip"), "{said}");
}

#[test_id(to92i52)]
#[test]
fn a_nextest_unit_red_two_other_beads_showed_on_disjoint_diffs_is_judged_by_the_judge() {
    let f = flip_fake_with(
        FLIP_OUT_NEXTEST,
        Ok(vec![
            other_nextest_red("sp-x", "t1", "a.rs"),
            other_nextest_red("sp-y", "t2", "b.rs"),
        ]),
    );
    *f.judge.borrow_mut() = Ok(Judged {
        call: Call::Base,
        evidence: "ran the base: red".into(),
    });
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert_eq!((certified(&f, "pass"), certified(&f, "red")), (1, 0));
    assert_eq!(f.judge_asks.borrow().len(), 1);
    assert_eq!(
        *f.flips.borrow(),
        vec![("spira".to_string(), "t::flip".to_string())]
    );
    assert!(
        verdict_message(&f)
            .contains("ruled the red the base's, not this branch's: ran the base: red"),
        "{}",
        verdict_message(&f)
    );
}

#[test_id(t979gn2)]
#[test]
fn a_passing_fences_note_does_not_stop_the_shared_unit_red_detector() {
    let out = format!("{PASSING_FENCE_NOTES}{FLIP_OUT_NEXTEST}");
    let f = flip_fake_with(
        &out,
        Ok(vec![
            other_nextest_red("sp-x", "t1", "a.rs"),
            other_nextest_red("sp-y", "t2", "b.rs"),
        ]),
    );
    assert_eq!(f.run(), FAIL, "{}", f.stderr());
    assert_eq!(f.judge_asks.borrow().len(), 1, "the judge was not asked");
    assert!(
        verdict_message(&f).contains("the gate judge gave no verdict"),
        "{}",
        verdict_message(&f)
    );
    assert!(f.flips.borrow().is_empty() && f.registry_rows.borrow().is_empty());
}

#[test_id(tlaw34x)]
#[test]
fn a_nextest_unit_red_whose_diff_shares_a_path_with_the_other_beads_is_the_branchs() {
    let f = flip_fake_with(
        FLIP_OUT_NEXTEST,
        Ok(vec![
            other_nextest_red("sp-x", "t1", "src/a.rs"),
            other_nextest_red("sp-y", "t2", "b.rs"),
        ]),
    );
    assert_eq!(f.run(), FAIL);
}

#[test_id(tuicbyc)]
#[test]
fn one_unshared_nextest_red_beside_a_shared_libtest_red_stays_the_branchs() {
    let both = format!(
        "{FLIP_OUT}\n        FAIL [   0.010s] (1/2) bin/t t::mine\n  stderr ───\n    boom\n"
    );
    let f = flip_fake_with(
        &both,
        Ok(vec![
            other_red("sp-x", "t1", "a.rs"),
            other_red("sp-y", "t2", "b.rs"),
        ]),
    );
    assert_eq!(f.run(), FAIL);
    assert_eq!((certified(&f, "pass"), certified(&f, "red")), (0, 1));
}

#[test_id(tyrtqcd)]
#[test]
fn a_shared_unit_red_judged_base_passes_and_files_one_base_red_incident_per_test_and_no_row() {
    let f = flip_fake(Ok(vec![
        other_red("sp-x", "t1", "a.rs"),
        other_red("sp-y", "t2", "b.rs"),
    ]));
    *f.judge.borrow_mut() = Ok(Judged {
        call: Call::Base,
        evidence: "ran t::flip on base: exit 100, assertion at x.rs:1".into(),
    });
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert_eq!((certified(&f, "pass"), certified(&f, "red")), (1, 0));
    assert_eq!(
        *f.flips.borrow(),
        vec![("spira".to_string(), "t::flip".to_string())]
    );
    let (title, body) = (
        f.flips_body.borrow()[0].clone(),
        f.flips_body.borrow()[1].clone(),
    );
    assert_eq!(
        title,
        "test t::flip is red on the base: it failed on 3 beads with disjoint diffs"
    );
    assert!(
        body.contains("sp-x")
            && body.contains("sp-y")
            && body.contains("ran t::flip on base: exit 100"),
        "{body}"
    );
    assert!(!body.contains("Delete it"), "{body}");
    assert!(f.fix_beads.borrow().is_empty() && f.registry_rows.borrow().is_empty());
    assert!(
        verdict_message(&f)
            .contains("ruled the red the base's, not this branch's: ran t::flip on base"),
        "{}",
        verdict_message(&f)
    );
}

#[test_id(t78ivqk)]
#[test]
fn a_judged_base_red_files_at_most_the_cap_names_the_rest_and_still_passes() {
    let gate = |reds: usize| {
        let first = many_reds("FAIL", reds);
        let other = |bead: &str, tip: &str, file: &str| {
            (
                bead.to_string(),
                spira_config::ejection::digest(tip, &[file.into()], &first),
            )
        };
        let f = flip_fake_with(
            &first,
            Ok(vec![
                other("sp-x", "t1", "a.rs"),
                other("sp-y", "t2", "b.rs"),
            ]),
        );
        f.unit_runs
            .borrow_mut()
            .insert((MERGE_SHA.into(), "test-rerun"), (100, first.clone()));
        *f.judge.borrow_mut() = Ok(Judged {
            call: Call::Base,
            evidence: "base is red".into(),
        });
        assert_eq!(f.run(), PASS, "{}", f.stderr());
        let filed: Vec<String> = f.flips.borrow().iter().map(|r| r.1.clone()).collect();
        assert_eq!(filed, ["t::t000001", "t::t000002", "t::t000003"]);
        assert_eq!(certified(&f, "pass"), 1);
        f
    };
    let at_the_cap = gate(3);
    assert!(
        !at_the_cap.stderr().contains("held back"),
        "{}",
        at_the_cap.stderr()
    );
    let over = gate(4);
    let held = "gate: held back by the flip cap (3): t::t000004 ";
    assert!(
        over.err.borrow().iter().any(|l| l.starts_with(held)),
        "{}",
        over.stderr()
    );
    let verdict = verdict_message(&over);
    assert!(verdict.contains(&format!("\n{held}")), "{verdict}");
}

#[test_id(tbiukrl)]
#[test]
fn a_shared_unit_red_judged_flaky_passes_and_disables_each_test_up_to_the_cap() {
    let first = many_reds("FAIL", 4);
    let other = |bead: &str, tip: &str, file: &str| {
        (
            bead.to_string(),
            spira_config::ejection::digest(tip, &[file.into()], &first),
        )
    };
    let f = flip_fake_with(
        &first,
        Ok(vec![
            other("sp-x", "t1", "a.rs"),
            other("sp-y", "t2", "b.rs"),
        ]),
    );
    f.unit_runs
        .borrow_mut()
        .insert((MERGE_SHA.into(), "test-rerun"), (100, first.clone()));
    *f.judge.borrow_mut() = Ok(Judged {
        call: Call::Flaky,
        evidence: "passed on 2 of 3 reruns of the branch tree".into(),
    });
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert_eq!(f.fix_beads.borrow().len(), 3);
    assert_eq!(f.registry_rows.borrow().len(), 3);
    assert!(
        f.flips.borrow().is_empty(),
        "a flaky ruling files no base-red incident"
    );
    let verdict = verdict_message(&f);
    assert!(
        verdict.contains("passed on 2 of 3 reruns")
            && verdict.contains("held back by the flip cap (3): t::t000004"),
        "{verdict}"
    );
    assert!(f.fix_beads.borrow()[0]
        .3
        .contains("passed on 2 of 3 reruns"));
}

#[test_id(t4y4qur)]
#[test]
fn a_flaky_rulings_fix_item_body_names_what_to_build_under_a_build_heading() {
    let first = many_reds("FAIL", 1);
    let other = |bead: &str, tip: &str, file: &str| {
        (
            bead.to_string(),
            spira_config::ejection::digest(tip, &[file.into()], &first),
        )
    };
    let f = flip_fake_with(
        &first,
        Ok(vec![
            other("sp-x", "t1", "a.rs"),
            other("sp-y", "t2", "b.rs"),
        ]),
    );
    f.unit_runs
        .borrow_mut()
        .insert((MERGE_SHA.into(), "test-rerun"), (100, first.clone()));
    *f.judge.borrow_mut() = Ok(Judged {
        call: Call::Flaky,
        evidence: "passed on 2 of 3 reruns of the branch tree".into(),
    });
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    let body = f.fix_beads.borrow()[0].3.clone();
    let after = body.split_once("## Build\n").expect(&body).1;
    assert!(after.lines().any(|l| !l.trim().is_empty()), "{body}");
}

#[test_id(thkksju)]
#[test]
fn a_flaky_ruling_whose_row_cannot_be_written_is_no_verdict_flip_unrecorded() {
    let first = many_reds("FAIL", 1);
    let other = |bead: &str, tip: &str, file: &str| {
        (
            bead.to_string(),
            spira_config::ejection::digest(tip, &[file.into()], &first),
        )
    };
    let f = flip_fake_with(
        &first,
        Ok(vec![
            other("sp-x", "t1", "a.rs"),
            other("sp-y", "t2", "b.rs"),
        ]),
    );
    f.unit_runs
        .borrow_mut()
        .insert((MERGE_SHA.into(), "test-rerun"), (100, first.clone()));
    *f.judge.borrow_mut() = Ok(Judged {
        call: Call::Flaky,
        evidence: "flaky".into(),
    });
    *f.row_refused.borrow_mut() = Some("registry busy".into());
    assert_eq!(f.run(), NOVERDICT, "{}", f.stderr());
    assert!(
        f.verdict_line().contains("reason=flip-unrecorded"),
        "{}",
        f.verdict_line()
    );
}

#[test_id(tmbffq4)]
#[test]
fn a_flaky_ruling_on_a_test_with_no_id_leaves_the_red_the_branchs() {
    let f = flip_fake(Ok(vec![
        other_red("sp-x", "t1", "a.rs"),
        other_red("sp-y", "t2", "b.rs"),
    ]));
    *f.judge.borrow_mut() = Ok(Judged {
        call: Call::Flaky,
        evidence: "flaky".into(),
    });
    assert_eq!(f.run(), FAIL, "{}", f.stderr());
    assert!(f.fix_beads.borrow().is_empty() && f.registry_rows.borrow().is_empty());
    assert!(
        verdict_message(&f).contains("carries no test id"),
        "{}",
        verdict_message(&f)
    );
}

#[test_id(trbbyk4)]
#[test]
fn a_shared_unit_red_judged_branch_fails_with_the_judges_evidence_and_files_nothing() {
    let f = flip_fake(Ok(vec![
        other_red("sp-x", "t1", "a.rs"),
        other_red("sp-y", "t2", "b.rs"),
    ]));
    *f.judge.borrow_mut() = Ok(Judged {
        call: Call::Branch,
        evidence: "the base passes t::flip; the branch fails it at x.rs:1".into(),
    });
    assert_eq!(f.run(), FAIL);
    assert!(f.verdict_line().contains("reason=branch-red"));
    assert!(
        verdict_message(&f).contains(
            "ruled the red this branch's: the base passes t::flip; the branch fails it at x.rs:1"
        ),
        "{}",
        verdict_message(&f)
    );
    assert!(
        f.flips.borrow().is_empty()
            && f.fix_beads.borrow().is_empty()
            && f.registry_rows.borrow().is_empty()
    );
}

#[test_id(tg7o25y)]
#[test]
fn the_judge_is_handed_the_other_beads_and_can_rerun_on_the_branch_tree_and_the_base_tree() {
    let f = flip_fake(Ok(vec![
        other_red("sp-x", "t1", "a.rs"),
        other_red("sp-y", "t2", "b.rs"),
    ]));
    *f.judge_calls.borrow_mut() = vec![Side::Base, Side::Branch];
    f.run();
    let asks = f.judge_asks.borrow();
    assert_eq!(asks.len(), 1);
    let (bead, others, deadline, reruns) = &asks[0];
    assert_eq!((bead.as_str(), *deadline), ("sp-a", 45));
    let beads: Vec<&str> = others.iter().map(|o| o.0.as_str()).collect();
    assert_eq!(beads, ["sp-x", "sp-y"]);
    assert!(
        others[0].1.contains("t::flip") && others[0].2 == ["a.rs"],
        "{others:?}"
    );
    assert_eq!(
        reruns.iter().map(|r| r.0).collect::<Vec<_>>(),
        [Side::Base, Side::Branch]
    );
    assert_eq!(
        rerun_cmds(&f).len(),
        3,
        "the gate's own rerun and the judge's two: {:?}",
        f.cmds.borrow()
    );
    let at = f.checkouts.borrow();
    assert_eq!(
        at.last().map(String::as_str),
        Some(MERGE_SHA),
        "the tree is put back on the branch after the judge's reruns: {at:?}"
    );
    assert!(
        reruns.iter().all(|r| r.1.starts_with("exit ")),
        "{reruns:?}"
    );
}

#[test_id(tju73gl)]
#[test]
fn a_judge_whose_deadline_is_not_a_positive_number_is_never_asked() {
    let f = flip_fake(Ok(vec![
        other_red("sp-x", "t1", "a.rs"),
        other_red("sp-y", "t2", "b.rs"),
    ]));
    f.put_var("SPIRA_GATE_JUDGE_DEADLINE_SECS", "");
    assert_eq!(f.run(), FAIL);
    assert!(f.judge_asks.borrow().is_empty());
    assert!(
        verdict_message(&f).contains("SPIRA_GATE_JUDGE_DEADLINE_SECS is not a positive number"),
        "{}",
        verdict_message(&f)
    );
}

#[test_id(th3ajj4)]
#[test]
fn a_unit_red_no_other_bead_or_one_other_bead_showed_never_asks_the_judge() {
    for prior in [Ok(vec![]), Ok(vec![other_red("sp-x", "t1", "a.rs")])] {
        let f = flip_fake(prior);
        assert_eq!(f.run(), FAIL);
        assert!(f.judge_asks.borrow().is_empty());
    }
}

#[test_id(tf1r2e3)]
#[test]
fn a_base_red_test_with_an_id_is_keyed_and_named_by_the_id() {
    assert_eq!(
        crate::ports::base_red_reference("spira", "t::flip::t0aaaaa"),
        "test-base-red:spira:test:t0aaaaa"
    );
    assert_eq!(
        crate::ports::base_red_reference("spira", "t::renamed::t0aaaaa"),
        "test-base-red:spira:test:t0aaaaa"
    );
    assert_eq!(
        crate::ports::base_red_reference("spira", "t::flip"),
        "test-base-red:spira:t::flip"
    );
}

#[test_id(t1rpfkl)]
#[test]
fn a_branch_red_files_no_flip() {
    let f = flip_fake(Ok(vec![]));
    assert_eq!(f.run(), FAIL);
    assert!(f.flips.borrow().is_empty());
}

#[test_id(tblpg8m)]
#[test]
fn a_base_red_filing_that_fails_still_certifies() {
    let f = flip_fake(Ok(vec![
        other_red("sp-x", "t1", "a.rs"),
        other_red("sp-y", "t2", "b.rs"),
    ]));
    *f.judge.borrow_mut() = Ok(Judged {
        call: Call::Base,
        evidence: "base is red".into(),
    });
    *f.flip_answer.borrow_mut() = Err("no db".into());
    assert_eq!(f.run(), PASS);
    assert_eq!(f.flips.borrow().len(), 1);
    assert!(
        f.stderr().contains("could not file the base red"),
        "{}",
        f.stderr()
    );
}

#[test_id(tuslcxk)]
#[test]
fn the_prior_failures_are_read_from_seven_days_back() {
    let f = flip_fake(Ok(vec![]));
    f.run();
    let since = f.prior_since.borrow().clone();
    assert_eq!(
        since,
        vec![f.now() as i64 - spira_config::ejection::LOOKBACK_SECS]
    );
}

#[test_id(t3iip2z)]
#[test]
fn a_unit_red_no_other_bead_showed_stays_the_branchs() {
    let f = flip_fake(Ok(vec![]));
    assert_eq!(f.run(), FAIL);
    assert!(f.verdict_line().contains("reason=branch-red"));
    assert_eq!((certified(&f, "pass"), certified(&f, "red")), (0, 1));
}

#[test_id(tmkytjv)]
#[test]
fn a_unit_red_seen_on_one_other_bead_stays_the_branchs() {
    let f = flip_fake(Ok(vec![other_red("sp-x", "t1", "a.rs")]));
    assert_eq!(f.run(), FAIL);
}

#[test_id(tol4205)]
#[test]
fn a_shared_unit_red_beside_a_red_fence_is_judged_and_the_fence_still_fails_the_gate() {
    let f = flip_fake_with(
        FLIP_OUT_NEXTEST,
        Ok(vec![
            other_nextest_red("sp-x", "t1", "a.rs"),
            other_nextest_red("sp-y", "t2", "b.rs"),
        ]),
    );
    f.runs.borrow_mut().insert(
        MERGE_SHA.into(),
        (1, "gate-step RED rc=1 :: fence-f".into()),
    );
    *f.judge.borrow_mut() = Ok(Judged {
        call: Call::Base,
        evidence: "ran the base: red".into(),
    });
    assert_eq!(f.run(), FAIL, "{}", f.stderr());
    assert_eq!(f.judge_asks.borrow().len(), 1);
    assert_eq!(f.flips.borrow().len(), 1);
    assert!(
        f.verdict_line().ends_with("suite=fence-f"),
        "{}",
        f.verdict_line()
    );
    let said = verdict_message(&f);
    assert!(
        said.contains("ruled the red the base's, not this branch's: ran the base: red")
            && said.contains("the fence red is charged to this branch: fence-f"),
        "{said}"
    );
    assert_eq!(certified(&f, "pass"), 0);
}

#[test_id(tc1xp8n)]
#[test]
fn a_shared_unit_red_beside_a_red_suite_or_a_failed_build_stays_the_branchs() {
    let prior = || {
        Ok(vec![
            other_red("sp-x", "t1", "a.rs"),
            other_red("sp-y", "t2", "b.rs"),
        ])
    };
    let f = flip_fake(prior());
    f.runs.borrow_mut().insert(
        MERGE_SHA.into(),
        (
            1,
            "gate-step RED rc=1 :: fence-f\n  test-s1.sh RED rc=1".into(),
        ),
    );
    assert_eq!(f.run(), FAIL);
    let f = flip_fake(prior());
    f.unit_runs.borrow_mut().insert(
        (MERGE_SHA.into(), "build"),
        (101, "error[E0308]: mismatched types".into()),
    );
    assert_eq!(f.run(), FAIL);
    assert_eq!(certified(&f, "pass"), 0);
}

#[test_id(tcoen7d)]
#[test]
fn a_shared_unit_red_whose_prior_read_failed_stays_the_branchs() {
    let f = flip_fake(Err("spira-lc: gone".into()));
    assert_eq!(f.run(), FAIL);
    assert_eq!(certified(&f, "pass"), 0);
}

#[test_id(tigttz4)]
#[test]
fn a_unit_base_trial_runs_fences_only_never_the_base_build_or_tests() {
    let f = unit_fake(&["gate/src/x.rs"]);
    f.unit_runs
        .borrow_mut()
        .insert((MERGE_SHA.into(), "test"), (101, "test tests::x ... FAILED\n     Summary [   0.010s] 1 test run: 0 passed, 1 failed, 0 skipped".into()));
    assert_eq!(f.run(), FAIL);
    let m = meter(&f);
    assert!(m.contains("base-fences:7"), "{m}");
    assert!(!m.contains("base-build") && !m.contains("base-test"), "{m}");
}

#[test_id(t0s8qf4)]
#[test]
fn a_gate_on_a_tree_with_a_proved_fences_verdict_runs_no_fences_phase() {
    let f = unit_fake(&["gate/src/x.rs"]);
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, "literal-lint: RED".into()));
    *f.base_tree_override.borrow_mut() = Some(BASE_TREE_HEX.into());
    f.files.borrow_mut().insert(
        PathBuf::from(format!("run/verdicts/fences/spira/{BASE_TREE_HEX}")),
        fencecache::render(
            "harness",
            "bash spira/fence.sh && run-suites",
            &fencecache::deny_id(&Default::default(), ""),
            "fence: x checked 3 files",
        ),
    );
    assert_eq!(f.run(), FAIL);
    let cmds = f.cmds.borrow().clone();
    assert_eq!(cmds[0], "bash spira/fence.sh && run-suites", "{cmds:?}");
    assert_eq!(
        cmds.len(),
        3,
        "the red fence is followed by build and test, and no base trial: {cmds:?}"
    );
    assert!(!meter(&f).contains("base-fences"), "{}", meter(&f));
}

#[test_id(t3p3xcf)]
#[test]
fn a_fences_verdict_is_reused_only_under_the_same_deny_rows_and_own_set() {
    let gate = |deny: &str, bead: &str, carried: Option<(PathBuf, String)>| {
        let f = unit_fake(&["gate/src/x.rs"]);
        f.runs
            .borrow_mut()
            .insert(MERGE_SHA.into(), (1, "literal-lint: RED".into()));
        *f.base_tree_override.borrow_mut() = Some(BASE_TREE_HEX.into());
        *f.deny.borrow_mut() = Ok(deny.to_string());
        f.put_var("SPIRA_GATE_BEAD", bead);
        f.files.borrow_mut().extend(carried);
        assert_eq!(f.run(), FAIL, "{}", f.stderr());
        f
    };
    let proved = |f: &Fake| {
        let want = PathBuf::from(format!("run/verdicts/fences/spira/{BASE_TREE_HEX}"));
        let entry = f.written.borrow().iter().find(|(p, _)| *p == want).cloned();
        entry.expect("the base trial records its fences PASS")
    };
    const ROW: &str = "disabled\ttest:t0aaaaa\tsp-x\t-\n";
    const OWNED: &str = "disabled\ttest:t0aaaaa\tsp-a\t-\n";
    for (case, written, read, reused) in [
        ("unchanged", ("", "sp-a"), ("", "sp-a"), true),
        ("row added", ("", "sp-a"), (ROW, "sp-a"), false),
        ("own set changed", (OWNED, "sp-a"), (OWNED, "sp-b"), false),
        (
            "another's rows do not split",
            (ROW, "sp-a"),
            (ROW, "sp-b"),
            true,
        ),
    ] {
        let first = gate(written.0, written.1, None);
        let second = gate(read.0, read.1, Some(proved(&first)));
        assert_eq!(
            !meter(&second).contains("base-fences"),
            reused,
            "{case}: {}",
            meter(&second)
        );
    }
}

#[test_id(t4mz4kt)]
#[test]
fn a_crate_the_base_lacks_is_not_tested_on_the_base() {
    let f = unit_fake(&["newcrate/src/lib.rs"]);
    f.metadata.borrow_mut().insert(
        MERGE_SHA.into(),
        Ok(metadata_json(&[("gate", &[]), ("newcrate", &[])])),
    );
    f.metadata
        .borrow_mut()
        .insert(BASE.into(), Ok(metadata_json(&[("gate", &[])])));
    f.unit_runs
        .borrow_mut()
        .insert((MERGE_SHA.into(), "test"), (101, "        FAIL [   0.010s] (1/1) newcrate t::x\n     Summary [   0.010s] 1 test run: 0 passed, 1 failed, 0 skipped\n".into()));
    assert_eq!(
        f.run(),
        FAIL,
        "the base has nothing to test, so the red is the branch's"
    );
    let cmds: Vec<String> = f
        .cmds
        .borrow()
        .iter()
        .filter(|c| !c.contains(" -E 'test(="))
        .cloned()
        .collect();
    assert_eq!(cmds.len(), 4, "base runs its fences only: {cmds:?}");
    assert!(meter(&f).contains("base-fences:7 unit_build_secs="));
}

#[test_id(tdqm59l)]
#[test]
fn a_gate_with_no_unit_test_deadline_is_no_verdict_config() {
    for var in [
        "SPIRA_UNIT_TEST_DEADLINE_SECS",
        "SPIRA_UNIT_TEST_DEADLINE_PERIODS",
        "SPIRA_INTEGRATION_TEST_DEADLINE_SECS",
        "SPIRA_INTEGRATION_TEST_DEADLINE_PERIODS",
    ] {
        for value in [None, Some("0")] {
            let f = unit_fake(&["gate/src/x.rs"]);
            match value {
                Some(v) => f.put_var(var, v),
                None => {
                    f.ctx.borrow_mut().as_mut().unwrap().vars.remove(var);
                }
            }
            assert_eq!(f.run(), NOVERDICT, "{var}={value:?}");
            assert!(
                f.verdict_line().contains("reason=config"),
                "{}",
                f.verdict_line()
            );
            assert!(
                f.cmds.borrow().is_empty(),
                "nothing ran: {:?}",
                f.cmds.borrow()
            );
        }
    }
}

#[test_id(thwoya8)]
#[test]
fn a_red_fence_in_unit_mode_still_runs_the_unit_phases() {
    let f = unit_fake(&["gate/src/x.rs"]);
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, "literal-lint: RED".into()));
    assert_eq!(f.run(), FAIL);
    // a red fence does not stop the unit phases: they report too, then the base's fences
    let cmds = f.cmds.borrow().clone();
    assert_eq!(cmds[0], "bash spira/fence.sh && run-suites");
    assert!(
        cmds[1].contains(" cargo test --no-run --timings"),
        "{cmds:?}"
    );
    assert!(
        cmds[2].contains("; tools/test-sandbox/runner --around cargo nextest run "),
        "{cmds:?}"
    );
    assert!(cmds[3].starts_with("bash spira/fence.sh"), "{cmds:?}");
}

#[test_id(tz8py1z)]
#[test]
fn the_unit_phases_share_the_gate_timeout() {
    let f = unit_fake(&["gate/src/x.rs"]);
    f.put_var("SPIRA_GATE_TIMEOUT", "10");
    f.phase_secs.set(6);
    assert_eq!(f.run(), NOVERDICT);
    assert!(
        f.verdict_line().contains("reason=timeout"),
        "{}",
        f.verdict_line()
    );
    assert!(f.stderr().contains("spent before the test phase"));
}

// ---------------------------------------------------------------------- the tree certificate

const HEX_TREE: &str = "0123456789abcdef0123456789abcdef01234567";

fn hex_fake() -> Fake {
    let f = Fake::new();
    *f.merge.borrow_mut() = Merge::Clean(HEX_TREE.into());
    f
}

fn cert_written(f: &Fake) -> Option<String> {
    let want = PathBuf::from(format!("{RUN}/verdicts/trees/spira/{HEX_TREE}"));
    f.written
        .borrow()
        .iter()
        .find(|(p, _)| *p == want)
        .map(|(_, c)| c.clone())
}

#[test_id(tpxvy7t)]
#[test]
fn a_pass_certifies_the_merged_tree_it_judged() {
    let f = hex_fake();
    assert_eq!(f.run(), PASS);
    let c = cert_written(&f).expect("a PASS writes the tree certificate");
    let parsed = crate::cert::certifies(&c, "spira", HEX_TREE).expect("it certifies (spira, T)");
    assert_eq!(parsed.source, crate::cert::Source::Gate);
    assert_eq!(
        parsed.rev, MERGE_SHA,
        "the revision that carries the merged tree"
    );
    assert_eq!(parsed.branch, BR);
    assert_eq!(
        parsed.harness, "harness",
        "recorded for the reader, never matched"
    );
    assert_eq!(parsed.suites, "test-a.sh,test-b.sh");
}

#[test_id(txx7e0l)]
#[test]
fn a_cached_pass_and_a_syntax_only_pass_certify_too() {
    let f = hex_fake();
    let k = key::gate_key(&key::KeyInputs {
        repo: "spira",
        tree: HEX_TREE,
        files: &f.diff.borrow().clone().unwrap(),
        cmd: "bash spira/fence.sh && run-suites",
        harness_h: "harness",
        bead: "none",
        ejected: "",
        deny: "",
        policy: "",
    });
    f.files.borrow_mut().insert(
        PathBuf::from(format!("{RUN}/verdicts/{k}")),
        key::render_entry("w", 999_000, "dwarf", "spira", BR, "test-a.sh"),
    );
    assert_eq!(f.run(), PASS);
    assert!(f.verdict_line().contains("reason=cached"));
    let c = cert_written(&f).expect("a cached PASS re-certifies");
    assert!(c.contains("suites=test-a.sh\n"), "{c}");

    let f = hex_fake();
    f.ctx.borrow_mut().as_mut().unwrap().gate_cmd = String::new();
    assert_eq!(f.run(), PASS);
    assert!(
        cert_written(&f).is_some(),
        "syntax-only is the repository's whole gate"
    );
}

#[test_id(ty2br1d)]
#[test]
fn no_verdict_other_than_pass_certifies() {
    let f = hex_fake();
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, "test-b.sh RED".into()));
    assert_ne!(f.run(), PASS);
    assert!(cert_written(&f).is_none());
    let f = hex_fake();
    f.admission_free.set(false);
    f.put_var("SPIRA_GATE_LOCK_WAIT", "1");
    assert_eq!(f.run(), NOVERDICT);
    assert!(cert_written(&f).is_none());
}

// ------------------------------------------------------------- the gate-run row (sp-cln99)

fn tsd_row(f: &Fake) -> serde_json::Value {
    let rows = f.tsd.borrow();
    assert_eq!(rows.len(), 1, "one gate-run row per trial: {rows:?}");
    serde_json::from_str(rows[0].trim_end()).unwrap()
}

#[test_id(tmip7yi)]
#[test]
fn a_rust_only_unit_pass_records_its_branch_type_mode_and_wall() {
    let f = unit_fake(&["spira-config/src/lib.rs"]);
    assert_eq!(f.run(), PASS);
    let v = tsd_row(&f);
    assert_eq!(v["family"], "gate-run");
    assert_eq!(v["status"], "PASS");
    assert_eq!(v["rc"], 0);
    assert_eq!(v["gate_mode"], "unit");
    assert_eq!(v["compose"], "unit");
    assert_eq!(v["branch_type"], "rust-only");
    assert_eq!(v["phases"], "fences:7,build:7,test:7");
    assert_eq!(v["build_dir"], "cold");
    assert_eq!(v["cold_reason"], "none/empty");
    assert_eq!(v["wall_secs"], v["ran_secs"]);
    assert_eq!(v["repo"], "spira");
    assert_eq!(v["branch"], BR);
}

#[test_id(t55b3i3)]
#[test]
fn suites_mode_still_records_what_the_branch_touches() {
    // Under gate_mode = suites every composition is suites(mode); the row classifies the
    // branch as unit mode would, so the Intent's by-type measure exists before the switch.
    for (paths, want) in [
        (&["spira/lib.sh"][..], "bash-touching"),
        (&["gate/src/engine.rs"][..], "rust-only"),
        (&["docs/x.md"][..], "nothing-buildable"),
    ] {
        let f = unit_fake(paths);
        *f.mode.borrow_mut() = Ok(GateMode::Suites);
        assert_eq!(f.run(), PASS);
        let v = tsd_row(&f);
        assert_eq!(v["compose"], "suites(mode)", "{paths:?}");
        assert_eq!(v["gate_mode"], "suites");
        assert_eq!(v["branch_type"], want, "{paths:?}");
    }
}

#[test_id(t89pu0w)]
#[test]
fn a_no_verdict_trial_is_recorded_as_one() {
    let f = Fake::new();
    f.lock_free.set(false);
    f.put_var("SPIRA_GATE_LOCK_WAIT", "3");
    assert_eq!(f.run(), NOVERDICT);
    let v = tsd_row(&f);
    assert_eq!(v["status"], "NO_VERDICT");
    assert_eq!(v["reason"], "lock-timeout");
    assert_eq!(v["waited_secs"], 3);
    assert_eq!(v["branch_type"], "unknown", "it ended before a composition");
}

// ------------------------------------------------ positive controls (sp-ufbkh)

/// The production gate string's shape: bash fences, spira-lint, the selector.
const FENCED: &str = r#"bash spira/inventory.sh && "$SPIRA_LINT_BIN" && bash spira/build-fence.sh && { _s="$("$SPIRA_SELECT_BIN" gate "$SPIRA_GATE_BASE" x)" || exit 75; [ -n "$_s" ] || exit 0; }"#;

fn fenced() -> Fake {
    let f = Fake::new();
    f.ctx.borrow_mut().as_mut().unwrap().gate_cmd = FENCED.into();
    for p in ["spira/inventory.sh", "spira/build-fence.sh"] {
        f.blobs
            .borrow_mut()
            .insert(format!("{BASE}:{p}"), b"x".to_vec());
    }
    f.prints("spira/inventory.sh", &["inventory"]);
    f.prints("spira/build-fence.sh", &["build-fence"]);
    f.prints(
        "$SPIRA_LINT_BIN",
        &[
            "spira-lint",
            "plan-matrix",
            "lockfile-lint",
            "test-id-row-orphan",
        ],
    );
    f
}

/// The checked-in step's shape: a wrapper script that execs spira-lint and prints no line.
const WRAPPED: &str = r#"bash spira/lint-staged.sh "$SPIRA_LINT_BIN" && bash spira/build-fence.sh && { _s="$("$SPIRA_SELECT_BIN" gate "$SPIRA_GATE_BASE" x)" || exit 75; [ -n "$_s" ] || exit 0; }"#;

fn wrapped() -> Fake {
    let f = fenced();
    f.ctx.borrow_mut().as_mut().unwrap().gate_cmd = WRAPPED.into();
    f.blobs
        .borrow_mut()
        .insert(format!("{BASE}:spira/lint-staged.sh"), b"x".to_vec());
    f
}

#[test_id(tsx1z7u)]
#[test]
fn a_wrapper_that_runs_spira_lint_is_judged_on_spira_lints_line() {
    let f = wrapped();
    assert_eq!(f.run(), PASS, "{}", f.stderr());
}

#[test_id(tf7ms0j)]
#[test]
fn a_unit_composition_judges_the_lint_wrapper_on_spira_lints_line() {
    let f = wrapped();
    *f.mode.borrow_mut() = Ok(GateMode::Unit);
    *f.touched.borrow_mut() = Ok(vec![Changed {
        path: "gate/src/x.rs".into(),
        exec: false,
    }]);
    assert_eq!(f.run(), PASS, "{}", f.stderr());
}

#[test_id(tp3p99e)]
#[test]
fn a_wrapper_script_that_prints_no_fence_line_of_its_own_still_passes() {
    let f = fenced();
    f.ctx.borrow_mut().as_mut().unwrap().gate_cmd =
        r#"bash spira/lint-staged.sh "$SPIRA_LINT_BIN" && bash spira/build-fence.sh"#.into();
    f.blobs
        .borrow_mut()
        .insert(format!("{BASE}:spira/lint-staged.sh"), b"x".to_vec());
    assert_eq!(f.run(), PASS, "{}", f.stderr());
}

#[test_id(txrm5ln)]
#[test]
fn a_wrapped_spira_lint_that_prints_nothing_is_fence_silent_on_spira_lint() {
    let f = wrapped();
    f.silent_fences.borrow_mut().insert("spira-lint".into());
    assert_eq!(f.run(), NOVERDICT, "{}", f.stderr());
    let vl = f.verdict_line();
    assert!(
        vl.contains("reason=fence-silent") && vl.contains("suite=spira-lint"),
        "{vl}"
    );
}

#[test_id(tw97q35)]
#[test]
fn a_fence_that_exits_0_without_its_line_is_no_verdict_fence_silent() {
    let f = fenced();
    f.silent_fences.borrow_mut().insert("lockfile-lint".into());
    assert_eq!(f.run(), NOVERDICT, "{}", f.stderr());
    let vl = f.verdict_line();
    assert!(vl.contains("reason=fence-silent"), "{vl}");
    assert!(
        vl.contains("suite=lockfile-lint"),
        "the fence is named: {vl}"
    );
    assert!(
        f.stderr().contains("printed no `fence: <name> checked"),
        "{}",
        f.stderr()
    );
    // No cache entry, no certificate: nothing was judged.
    assert!(
        f.written
            .borrow()
            .iter()
            .all(|(d, _)| !d.to_string_lossy().contains("verdicts")),
        "{:?}",
        f.written.borrow()
    );
}

fn branch_trial_prints(f: &Fake, out: &str) {
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.to_string(), (0, out.to_string()));
}

#[test_id(tqystne)]
#[test]
fn a_summary_naming_fewer_suites_than_the_runner_ran_is_no_verdict() {
    let f = Fake::new();
    branch_trial_prints(
        &f,
        "  test-a.sh   ok 1s\n  test-b.sh   ok 1s\nVERDICT GREEN ran=3",
    );
    assert_eq!(f.run(), NOVERDICT, "{}", f.stderr());
    assert!(
        f.verdict_line().contains("reason=summary-mismatch"),
        "{}",
        f.verdict_line()
    );
    assert!(f.stderr().contains("ran=3 but only 2"), "{}", f.stderr());
}

const TIER_GREEN: &str = "  gate                             ok      235s\n  log (gate): /x/batch-results/14e5433d/gate.log\nVERDICT GREEN ran=1 slot_wait=0s suite=236s";

fn branch_trial_records(f: &Fake, events: &str) {
    f.tier_events
        .borrow_mut()
        .insert(MERGE_SHA.to_string(), events.to_string());
}

#[test_id(tur4ita)]
#[test]
fn a_repo_tier_run_green_is_pass_naming_its_tier() {
    let f = Fake::new();
    f.repo_build_secs.set(Some(30));
    branch_trial_prints(&f, TIER_GREEN);
    branch_trial_records(&f, "1 suite gate ok");
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert!(
        f.stderr().contains("gate PASS covered suites: gate"),
        "{}",
        f.stderr()
    );
}

#[test_id(tjmnkc8)]
#[test]
fn a_repo_tier_run_red_names_its_tier_as_the_red_unit() {
    let f = Fake::new();
    f.repo_build_secs.set(Some(30));
    f.runs.borrow_mut().insert(
        MERGE_SHA.to_string(),
        (
            1,
            "  gate                             RED     after 12s\nVERDICT RED ran=1 red=1"
                .to_string(),
        ),
    );
    branch_trial_records(&f, "1 suite gate RED");
    f.run();
    assert!(
        f.verdict_line().contains("suite=gate"),
        "{}",
        f.verdict_line()
    );
}

#[test_id(twa22hl)]
#[test]
fn two_tier_rows_and_a_harness_row_each_count_toward_ran() {
    let f = Fake::new();
    f.repo_build_secs.set(Some(30));
    branch_trial_prints(&f, "  build                            ok      45s\n  gate                             ok      235s\n  test-a.sh   ok 1s\nVERDICT GREEN ran=3");
    branch_trial_records(&f, "1 suite build ok\n2 suite gate ok");
    assert_eq!(f.run(), PASS, "{}", f.stderr());
}

#[test_id(te78cfj)]
#[test]
fn a_printed_tier_row_without_the_typed_record_is_not_a_ran_suite() {
    let f = Fake::new();
    f.repo_build_secs.set(Some(30));
    branch_trial_prints(&f, TIER_GREEN);
    assert_eq!(f.run(), NOVERDICT, "{}", f.stderr());
    assert!(
        f.verdict_line().contains("reason=summary-mismatch"),
        "{}",
        f.verdict_line()
    );
}

#[test_id(t8ktdtm)]
#[test]
fn a_summary_naming_every_suite_the_runner_ran_still_passes() {
    let f = Fake::new();
    branch_trial_prints(&f, "  test-a.sh   ok 1s\n  test-b.sh   ok 1s\n  test-c.sh   SKIPPED\nVERDICT GREEN ran=2 skipped=1");
    assert_eq!(f.run(), PASS, "{}", f.stderr());
}

#[test_id(t3v8o2b)]
#[test]
fn a_plan_matrix_that_is_skipped_is_fence_silent_even_when_spira_lint_passes() {
    let f = fenced();
    f.silent_fences.borrow_mut().insert("plan-matrix".into());
    assert_eq!(f.run(), NOVERDICT);
    assert!(f.verdict_line().contains("reason=fence-silent"));
    assert!(f.verdict_line().contains("suite=plan-matrix"));
}

#[test_id(tj3yfus)]
#[test]
fn a_fence_that_reports_checked_0_is_silent() {
    let f = fenced();
    f.silent_fences.borrow_mut().insert("inventory".into());
    f.runs.borrow_mut().insert(
        MERGE_SHA.into(),
        (0, "fence: inventory checked 0 files".into()),
    );
    assert_eq!(f.run(), NOVERDICT);
    assert!(f.verdict_line().contains("suite=inventory"));
}

#[test_id(t24nlbb)]
#[test]
fn every_fence_with_its_line_passes_and_the_counts_are_reported() {
    let f = fenced();
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    let e = f.stderr();
    for n in [
        "inventory=1 files",
        "spira-lint=1 files",
        "plan-matrix=1 files",
        "build-fence=1 files",
        "lockfile-lint=1 files",
    ] {
        assert!(e.contains(n), "{n} missing from: {e}");
    }
}

#[test_id(to20vpj)]
#[test]
fn a_failing_trial_is_judged_as_before_not_as_silent() {
    let f = fenced();
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, "lockfile-lint: serde bumped".into()));
    assert_eq!(f.run(), FAIL);
    assert!(f.verdict_line().contains("reason=branch-red"));
}

#[test_id(tgebhq6)]
#[test]
fn the_fences_run_in_the_gate_tree_not_the_repository() {
    let f = fenced();
    assert_eq!(f.run(), PASS);
    let trees = f.trees.borrow();
    assert!(!trees.is_empty());
    for t in trees.iter() {
        let t = t.to_string_lossy();
        assert!(
            t.starts_with(&format!("{RUN}/worktree/.gate.")) && t != REPO,
            "a gate-string run outside the gate tree: {t}"
        );
    }
    // …while SPIRA_GATE_REPO stays the repository: the fences must not read it for their tree.
    assert_eq!(f.env_of(0, "SPIRA_GATE_REPO"), REPO);
}

#[test_id(tsxt98y)]
#[test]
fn a_unit_composition_does_not_expect_the_build_fence_it_dropped() {
    let f = fenced();
    *f.mode.borrow_mut() = Ok(GateMode::Unit);
    *f.touched.borrow_mut() = Ok(vec![Changed {
        path: "gate/src/x.rs".into(),
        exec: false,
    }]);
    f.silent_fences.borrow_mut().insert("build-fence".into());
    assert_eq!(f.run(), PASS, "{}", f.stderr());
}

// ------------------------------------------------------------ the tree owns its gate (sp-quu2w)

/// A two-fence tree definition that builds spira-lint from the tree.
const STEPS: &str = "# the tree's gate\nbin SPIRA_LINT_BIN spira-lint\nstep bash spira/a-fence.sh\nstep \"$SPIRA_LINT_BIN\" --only payload-argv-lint\nstep bash spira/b-fence.sh\n";

fn tree_owned(base: Option<&str>, merged: Option<&str>) -> Fake {
    let f = Fake::new();
    f.prints("spira/a-fence.sh", &["a-fence"]);
    f.prints("spira/b-fence.sh", &["b-fence"]);
    f.prints("spira/c-fence.sh", &["c-fence"]);
    f.prints(
        "$SPIRA_LINT_BIN",
        &[
            "spira-lint",
            "plan-matrix",
            "lockfile-lint",
            "test-id-row-orphan",
        ],
    );
    f.ctx.borrow_mut().as_mut().unwrap().gate_cmd = "bash spira/config-only.sh".into();
    if let Some(b) = base {
        f.blobs
            .borrow_mut()
            .insert(format!("{BASE}:gate.steps"), b.as_bytes().to_vec());
    }
    if let Some(m) = merged {
        f.blobs
            .borrow_mut()
            .insert(format!("{MERGE_SHA}:gate.steps"), m.as_bytes().to_vec());
    }
    f
}

fn gate_runs(f: &Fake) -> Vec<String> {
    f.cmds
        .borrow()
        .iter()
        .filter(|c| !c.starts_with("cargo "))
        .cloned()
        .collect()
}

#[test_id(tn0d59a)]
#[test]
fn a_tree_definition_is_the_gate_and_the_column_is_ignored() {
    let f = tree_owned(Some(STEPS), Some(STEPS));
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    let runs = gate_runs(&f);
    assert_eq!(
        runs[0],
        r#"bash spira/a-fence.sh && "$SPIRA_LINT_BIN" --only payload-argv-lint && bash spira/b-fence.sh"#
    );
    assert!(!runs.iter().any(|c| c.contains("config-only")), "{runs:?}");
    assert!(
        f.stderr().contains("repo-map gate column is ignored"),
        "{}",
        f.stderr()
    );
    // The tools phase ran first and the steps got the tree's spira-lint.
    let cmds = f.cmds.borrow();
    assert!(
        cmds[0].starts_with("cargo build -j ") && cmds[0].contains("-p spira-lint"),
        "{cmds:?}"
    );
    let lint = f.env_of(1, "SPIRA_LINT_BIN");
    // The binary the tools phase built, installed keyed by the merge's tree (sp-g9f3t).
    assert_eq!(
        lint,
        format!("{GATE_TREE}/target/tree-tools/tree-of-{MERGE_SHA}/spira-lint")
    );
    assert!(
        f.appended
            .borrow()
            .iter()
            .any(|l| l.contains("phases=tools:")),
        "{:?}",
        f.appended.borrow()
    );
}

#[test_id(tfmjfge)]
#[test]
fn a_branch_that_deletes_a_fence_and_its_step_passes() {
    // The base still has b-fence and names it; the branch deletes both.
    let without_b = STEPS.replace("step bash spira/b-fence.sh\n", "");
    let f = tree_owned(Some(STEPS), Some(&without_b));
    f.gone
        .borrow_mut()
        .insert(format!("{MERGE_SHA}:spira/b-fence.sh"));
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert!(!gate_runs(&f)[0].contains("b-fence"));
}

#[test_id(txcnz63)]
#[test]
fn a_branch_that_deletes_a_fence_but_leaves_it_named_fails() {
    let f = tree_owned(Some(STEPS), Some(STEPS));
    f.gone
        .borrow_mut()
        .insert(format!("{MERGE_SHA}:spira/b-fence.sh"));
    assert_eq!(f.run(), FAIL);
    assert!(
        f.verdict_line().contains("reason=gate-definition"),
        "{}",
        f.verdict_line()
    );
    assert!(
        f.stderr().contains("names 'bash spira/b-fence.sh'"),
        "{}",
        f.stderr()
    );
    assert!(
        f.ran.borrow().is_empty(),
        "nothing runs on a definition that cannot run"
    );
}

#[test_id(toiw4kj)]
#[test]
fn a_definition_the_base_already_breaks_is_the_bases() {
    let f = tree_owned(Some(STEPS), Some(STEPS));
    f.gone
        .borrow_mut()
        .insert(format!("{MERGE_SHA}:spira/b-fence.sh"));
    f.gone
        .borrow_mut()
        .insert(format!("{BASE}:spira/b-fence.sh"));
    assert_eq!(f.run(), BASEFAIL);
    assert!(f.verdict_line().contains("reason=base-gate-definition"));
    let f = tree_owned(Some("garbage\n"), Some("garbage\n"));
    assert_eq!(f.run(), BASEFAIL);
    assert!(f.verdict_line().contains("reason=base-gate-definition"));
}

#[test_id(t6l9lhj)]
#[test]
fn a_branch_that_deletes_or_breaks_the_definition_fails_closed() {
    let f = tree_owned(Some(STEPS), None);
    assert_eq!(f.run(), FAIL);
    assert!(f.verdict_line().contains("reason=gate-definition"));
    assert!(f.ran.borrow().is_empty());
    let f = tree_owned(Some(STEPS), Some("stpe bash spira/a-fence.sh\n"));
    assert_eq!(f.run(), FAIL);
    assert!(f.stderr().contains("unknown directive"), "{}", f.stderr());
    let f = tree_owned(Some(STEPS), Some("# nothing\n"));
    assert_eq!(f.run(), FAIL);
    assert!(f.stderr().contains("names no step"), "{}", f.stderr());
}

#[test_id(t710ll7)]
#[test]
fn a_repository_that_never_adopted_keeps_its_column() {
    let f = tree_owned(None, None);
    f.ctx.borrow_mut().as_mut().unwrap().gate_cmd = "bash spira/fence.sh && run-suites".into();
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert_eq!(gate_runs(&f)[0], "bash spira/fence.sh && run-suites");
    assert!(
        !f.cmds.borrow().iter().any(|c| c.contains("spira-lint")),
        "no tools phase"
    );
    assert_eq!(f.env_of(0, "SPIRA_LINT_BIN"), "");
    // …and the branch that adopts one is gated by it on its own first trial.
    let f = tree_owned(None, Some(STEPS));
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert!(gate_runs(&f)[0].starts_with("bash spira/a-fence.sh"));
}

#[test_id(tox60cw)]
#[test]
fn the_base_trial_runs_the_bases_own_definition() {
    let branch_steps = STEPS.replace(
        "step bash spira/b-fence.sh\n",
        "step bash spira/c-fence.sh\n",
    );
    let f = tree_owned(Some(STEPS), Some(&branch_steps));
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, "c-fence: violation".into()));
    assert_eq!(f.run(), FAIL);
    assert!(
        f.verdict_line().contains("reason=branch-red"),
        "{}",
        f.verdict_line()
    );
    let runs = gate_runs(&f);
    assert!(runs[0].ends_with("bash spira/c-fence.sh"), "{runs:?}");
    assert!(
        runs[1].ends_with("bash spira/b-fence.sh"),
        "the base trial ran the branch's definition: {runs:?}"
    );
    // Both trials built their tools, and the base's steps got the tree's binary too.
    let tools = f
        .cmds
        .borrow()
        .iter()
        .filter(|c| c.starts_with("cargo build"))
        .count();
    assert_eq!(tools, 2);
}

#[test_id(ty9mtyg)]
#[test]
fn the_definition_is_part_of_the_verdict_key() {
    let a = tree_owned(Some(STEPS), Some(STEPS));
    assert_eq!(a.run(), PASS);
    let b = tree_owned(
        Some(STEPS),
        Some(&STEPS.replace("bin SPIRA_LINT_BIN spira-lint\n", "")),
    );
    assert_eq!(b.run(), PASS);
    let key = |f: &Fake| {
        f.written
            .borrow()
            .iter()
            .find(|(p, _)| {
                p.starts_with("run/verdicts") && !p.to_string_lossy().contains("/trees/")
            })
            .map(|(p, _)| p.clone())
    };
    assert!(key(&a).is_some() && key(&b).is_some());
    assert_ne!(
        key(&a),
        key(&b),
        "a different tool set is a different trial"
    );
}

// ------------------------------------------- the trial's budget (testenv DESIGN.md §11, sp-govet)

#[test_id(tbrxtyd)]
#[test]
fn a_trial_that_gave_up_on_a_full_queue_is_a_queue_no_verdict_with_its_wait_metered() {
    let out = "testenv: gave up waiting for a slot after 90s (still 2/2 running)\ntestenv: queue-wait=95s pool=container\nVERDICT FAULT rc=2 ran=0 reason=queue";
    let f = Fake::new();
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (75, out.into()));
    assert_eq!(f.run(), NOVERDICT);
    assert!(
        f.verdict_line().contains("reason=queue"),
        "{}",
        f.verdict_line()
    );
    assert!(
        f.stderr().contains("waited 95s for a testenv slot"),
        "{}",
        f.stderr()
    );
    assert_eq!(f.ran.borrow().len(), 1, "no base trial for a queue give-up");
    assert!(meter_row(&f).contains(" queue=95"), "{}", meter_row(&f));
    assert!(
        f.tsd
            .borrow()
            .iter()
            .any(|r| r.contains("\"queue_secs\":95")),
        "{:?}",
        f.tsd.borrow()
    );
}

#[test_id(tfw6bk7)]
#[test]
fn queue_wait_words_are_summed_across_pools() {
    assert_eq!(
        crate::parse::queue_secs(
            "a queue-wait=5s pool=compile\nqueue-wait=7s pool=test\nqueue-wait=x"
        ),
        12
    );
    assert_eq!(crate::parse::queue_secs("nothing waited"), 0);
}

#[test_id(tsq6sqc)]
#[test]
fn a_suites_trial_cut_at_its_setup_share_is_a_budget_no_verdict_naming_the_phase() {
    for (out, phase) in [
        ("x\nVERDICT FAULT rc=2 ran=0 reason=deadline-up", "up"),
        ("VERDICT FAULT rc=2 ran=0 reason=deadline-build", "build"),
        (
            "  test-b.sh DEFERRED deadline\nVERDICT FAULT rc=2 ran=0 reason=deadline-suites",
            "suites",
        ),
    ] {
        let f = Fake::new();
        f.runs
            .borrow_mut()
            .insert(MERGE_SHA.into(), (75, out.into()));
        assert_eq!(f.run(), NOVERDICT);
        assert!(
            f.verdict_line().contains("reason=budget"),
            "{}",
            f.verdict_line()
        );
        assert!(
            f.stderr().contains(&format!(
                "phase `{phase}` was cut at its share of SPIRA_GATE_BUDGET=300s"
            )),
            "{}",
            f.stderr()
        );
        assert_eq!(f.ran.borrow().len(), 1, "no base trial for a budget cut");
    }
    // any other runner fault stays a harness fault
    let f = Fake::new();
    f.runs.borrow_mut().insert(
        MERGE_SHA.into(),
        (75, "VERDICT FAULT rc=2 ran=0 reason=container-up".into()),
    );
    assert_eq!(f.run(), NOVERDICT);
    assert!(f.verdict_line().contains("reason=harness-fault"));
}

#[test_id(towmqo7)]
#[test]
fn a_foreign_trial_that_waited_out_the_warm_cache_is_a_cache_wait_no_verdict() {
    let f = Fake::new();
    f.runs.borrow_mut().insert(
        MERGE_SHA.into(),
        (75, "  the warm cache stayed held for the 300s cap by round-vm x\nVERDICT FAULT rc=2 ran=0 reason=cache-wait".into()),
    );
    assert_eq!(f.run(), NOVERDICT);
    assert!(
        f.verdict_line().contains("reason=cache-wait"),
        "{}",
        f.verdict_line()
    );
    assert!(
        f.stderr()
            .contains("waited for the repository's warm cache"),
        "{}",
        f.stderr()
    );
    assert!(
        !f.stderr().contains("container or install failed"),
        "{}",
        f.stderr()
    );
    assert_eq!(f.ran.borrow().len(), 1, "no base trial for a cache wait");
    let y = f
        .yields
        .borrow()
        .iter()
        .find(|y| y.get(1).map(String::as_str) == Some("record"))
        .cloned()
        .expect("a record");
    assert!(
        y.last().unwrap().contains("by round-vm x"),
        "the record names the holder: {y:?}"
    );
    assert!(!crate::publish::is_cap_reason("cache-wait"));
}

#[test_id(t7omhqx)]
#[test]
fn a_red_before_the_suites_step_is_judged_on_the_bases_fences_only() {
    let f = Fake::new();
    f.runs.borrow_mut().insert(
        MERGE_SHA.into(),
        (1, "spira-lint: 1 violation(s) of rule literal-lint".into()),
    );
    assert_eq!(f.run(), FAIL);
    assert!(
        f.verdict_line().contains("reason=branch-red"),
        "{}",
        f.verdict_line()
    );
    assert!(meter(&f).contains("compose=suites("), "{}", meter(&f));
}

#[test_id(tsmfpix)]
#[test]
fn the_runners_budget_knobs_reach_the_gate_command() {
    let f = Fake::new();
    f.put_var("SPIRA_TESTENV_SETUP_SHARE", "70");
    f.put_var("SPIRA_TESTENV_WARM_SLOTS", "0");
    f.run();
    assert_eq!(f.env_of(0, "SPIRA_TESTENV_SETUP_SHARE"), "70");
    assert_eq!(f.env_of(0, "SPIRA_TESTENV_WARM_SLOTS"), "0");
}

#[test_id(tflt6g2)]
#[test]
fn the_same_runner_fault_ending_two_runs_in_a_row_raises_an_item_naming_its_reason() {
    let fault = (
        75,
        "VERDICT FAULT rc=2 ran=0 reason=no-user-bus".to_string(),
    );
    let first = Fake::new();
    first
        .runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), fault.clone());
    assert_eq!(first.run(), NOVERDICT);
    assert!(first.fix_beads.borrow().is_empty());
    let (path, held) = first
        .written
        .borrow()
        .iter()
        .find(|(p, _)| p.starts_with("run/gate-fault"))
        .cloned()
        .expect("the fault is remembered");
    assert_eq!(held, "no-user-bus");

    let second = Fake::new();
    second.files.borrow_mut().insert(path.clone(), held.clone());
    second
        .runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), fault.clone());
    assert_eq!(second.run(), NOVERDICT);
    let filed = second.fix_beads.borrow().clone();
    assert_eq!(filed.len(), 1);
    assert!(filed[0].2.contains("reason=no-user-bus"), "{:?}", filed[0]);

    let other = Fake::new();
    other.files.borrow_mut().insert(path, held);
    other.runs.borrow_mut().insert(
        MERGE_SHA.into(),
        (75, "VERDICT FAULT rc=2 ran=0 reason=container-up".into()),
    );
    other.run();
    assert!(other.fix_beads.borrow().is_empty());
}

#[test_id(tbus6g3)]
#[test]
fn the_context_reads_the_user_bus_from_the_workers_environment() {
    for k in ["XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS"] {
        assert!(crate::real::VARS.contains(&k), "{k}");
    }
    let f = Fake::new();
    f.put_var("XDG_RUNTIME_DIR", "run/user/4711");
    f.put_var("DBUS_SESSION_BUS_ADDRESS", "unix:path=elsewhere/bus");
    f.run();
    assert_eq!(
        f.env_of(0, "DBUS_SESSION_BUS_ADDRESS"),
        "unix:path=elsewhere/bus"
    );
}

#[test_id(tbus6g1)]
#[test]
fn the_gate_command_carries_the_user_bus_testenv_needs() {
    let f = Fake::new();
    f.put_var("XDG_RUNTIME_DIR", "run/user/4711");
    f.run();
    assert_eq!(f.env_of(0, "XDG_RUNTIME_DIR"), "run/user/4711");
    assert_eq!(
        f.env_of(0, "DBUS_SESSION_BUS_ADDRESS"),
        "unix:path=run/user/4711/bus"
    );
    let g = Fake::new();
    g.run();
    assert_eq!(g.env_of(0, "XDG_RUNTIME_DIR"), "");
}

// ------------------------------------------------- tools keyed by the tree (sp-g9f3t)

/// The 2026-09-30 base-red, as a fixture: the branch trial is red on its own, so the base
/// trial runs in the same gate tree. A spira-lint from another tree — the unkeyed
/// `target/debug/spira-lint` the branch trial left, or a keyed directory stamped for some other
/// tree — flags literals the base's own spira-lint allows. Reading either would charge the
/// branch's red to local/main (BASE_FAIL); the base's own tools, keyed by its tree, pass.
#[test_id(t963hxx)]
#[test]
fn the_base_trial_runs_tools_keyed_by_the_base_tree_never_a_stale_one() {
    let f = tree_owned(Some(STEPS), Some(STEPS));
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, "a-fence: red on the branch".into()));
    // literal-ok: the 2026-09-30 finding, quoted as the stale tool's answer.
    let stale = (
        1,
        "literal-lint: dwarf/src/tests.rs:249: \"needs-ryan\"".to_string(),
    );
    let unkeyed = format!("{GATE_TREE}/target/debug/spira-lint");
    let other = format!("{GATE_TREE}/target/tree-tools/tree-of-OTHER/spira-lint");
    f.lint_by_bin
        .borrow_mut()
        .insert(unkeyed.clone(), stale.clone());
    f.lint_by_bin.borrow_mut().insert(other.clone(), stale);
    f.files
        .borrow_mut()
        .insert(PathBuf::from(&other), "#!stale".into());
    f.files.borrow_mut().insert(
        PathBuf::from(format!("{GATE_TREE}/target/tree-tools/tree-of-OTHER/TREE")),
        "tree-of-OTHER\n".into(),
    );
    assert_eq!(f.run(), FAIL, "{}", f.stderr());
    assert!(
        f.verdict_line().contains("reason=branch-red"),
        "{}",
        f.verdict_line()
    );
    // Every gate-string run named a binary keyed by the tree that run judged.
    let ran = f.ran.borrow();
    let lints: Vec<String> = ran
        .iter()
        .filter_map(|e| {
            e.iter()
                .find(|(k, _)| k == "SPIRA_LINT_BIN")
                .map(|(_, v)| v.clone())
        })
        .collect();
    assert!(!lints.is_empty());
    assert!(
        lints.contains(&format!(
            "{GATE_TREE}/target/tree-tools/tree-of-{BASE}/spira-lint"
        )),
        "{lints:?}"
    );
    assert!(
        !lints.iter().any(|l| l == &unkeyed || l == &other),
        "{lints:?}"
    );
}

/// The gate tree does not hold the tree the trial judges: no tool is built or read, and the
/// branch trial is refused, never judged.
#[test_id(tepksr8)]
#[test]
fn a_gate_tree_holding_another_tree_is_refused_before_its_tools_are_built() {
    let f = tree_owned(Some(STEPS), Some(STEPS));
    *f.tree_drift.borrow_mut() = Some("tree-of-SOMETHING-ELSE".into());
    assert_eq!(f.run(), NOVERDICT, "{}", f.stderr());
    assert!(
        f.verdict_line().contains("reason=tools-unattributed"),
        "{}",
        f.verdict_line()
    );
    assert!(
        f.stderr()
            .contains("holds tree tree-of-SOMETHING-ELSE, not tree-of-m3rg3"),
        "{}",
        f.stderr()
    );
    assert!(f.cmds.borrow().is_empty(), "{:?}", f.cmds.borrow());
}

/// An install that fails leaves nothing keyed: the trial is refused, never judged with the
/// unkeyed build.
#[test_id(tyatw13)]
#[test]
fn a_failed_install_is_refused_not_judged() {
    let f = tree_owned(Some(STEPS), Some(STEPS));
    *f.install_err.borrow_mut() = Some("disk full".into());
    assert_eq!(f.run(), NOVERDICT, "{}", f.stderr());
    assert!(
        f.verdict_line().contains("reason=tools-unattributed"),
        "{}",
        f.verdict_line()
    );
    assert!(f.stderr().contains("disk full"), "{}", f.stderr());
    // The build ran; no step did.
    assert_eq!(gate_runs(&f).len(), 0, "{:?}", f.cmds.borrow());
}

/// The base trial's tree cannot be attributed: no base trial, so whose red it is stays
/// unestablished — NO_VERDICT, never BASE_FAIL on a guess.
#[test_id(tfpd1ea)]
#[test]
fn a_base_trial_whose_tree_cannot_be_attributed_does_not_run() {
    let f = tree_owned(Some(STEPS), Some(STEPS));
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, "a-fence: red".into()));
    f.runs
        .borrow_mut()
        .insert(BASE.into(), (1, "a-fence: red".into()));
    assert_eq!(
        f.run(),
        BASEFAIL,
        "control: the base trial runs and is red: {}",
        f.stderr()
    );

    let f = tree_owned(Some(STEPS), Some(STEPS));
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, "a-fence: red".into()));
    f.runs
        .borrow_mut()
        .insert(BASE.into(), (1, "a-fence: red".into()));
    // The base checkout does not leave the gate tree holding the base's tree.
    f.drift_after_checkouts.set(1);
    *f.tree_drift.borrow_mut() = Some("tree-of-STALE".into());
    assert_eq!(f.run(), NOVERDICT, "{}", f.stderr());
    assert!(
        f.verdict_line().contains("reason=base-untestable"),
        "{}",
        f.verdict_line()
    );
    assert!(
        f.stderr()
            .contains(&format!("holds tree tree-of-STALE, not tree-of-{BASE}")),
        "{}",
        f.stderr()
    );
}

/// Tools stamped for the very tree a trial judges are reused, not rebuilt; the stamp and
/// every package prove them.
#[test_id(th0xcb1)]
#[test]
fn tools_stamped_for_the_same_tree_are_reused() {
    let f = tree_owned(Some(STEPS), Some(STEPS));
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, "a-fence: red on the branch".into()));
    for id in [MERGE_SHA, BASE] {
        let dir = format!("{GATE_TREE}/target/tree-tools/tree-of-{id}");
        f.files.borrow_mut().insert(
            PathBuf::from(format!("{dir}/TREE")),
            format!("tree-of-{id}\n"),
        );
        f.files
            .borrow_mut()
            .insert(PathBuf::from(format!("{dir}/spira-lint")), "#!built".into());
    }
    assert_eq!(f.run(), FAIL, "{}", f.stderr());
    assert!(
        !f.cmds.borrow().iter().any(|c| c.starts_with("cargo build")),
        "{:?}",
        f.cmds.borrow()
    );
    assert!(
        f.stderr()
            .contains(&format!("tools for tree tree-of-{BASE} reused")),
        "{}",
        f.stderr()
    );
    let meter = f.appended.borrow().join("\n");
    assert!(!meter.contains("tools:"), "{meter}");
    // A stamp for the tree with a package missing is not reuse: it is rebuilt.
    let f = tree_owned(Some(STEPS), Some(STEPS));
    let dir = format!("{GATE_TREE}/target/tree-tools/tree-of-{MERGE_SHA}");
    f.files.borrow_mut().insert(
        PathBuf::from(format!("{dir}/TREE")),
        format!("tree-of-{MERGE_SHA}\n"),
    );
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert!(
        f.cmds.borrow()[0].starts_with("cargo build"),
        "{:?}",
        f.cmds.borrow()
    );
}

/// A gate tree from before the tmpfs build holds stamped tools on the disk; moving the build
/// to tmpfs empties them, and the first gate must rebuild and judge, not NO_VERDICT.
#[test_id(tfw7539)]
#[test]
fn a_pre_tmpfs_tree_with_stamped_tools_on_disk_gets_a_verdict_on_its_first_gate() {
    let f = tree_owned(Some(STEPS), Some(STEPS));
    f.target_clears_tools.set(true);
    for id in [MERGE_SHA, BASE] {
        let dir = format!("{GATE_TREE}/target/tree-tools/tree-of-{id}");
        f.files.borrow_mut().insert(
            PathBuf::from(format!("{dir}/TREE")),
            format!("tree-of-{id}\n"),
        );
        f.files
            .borrow_mut()
            .insert(PathBuf::from(format!("{dir}/spira-lint")), "#!built".into());
    }
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert!(
        !f.verdict_line().contains("tools-unattributed"),
        "{}",
        f.verdict_line()
    );
}

// ----------------------------------------------------------------- build IO (sp-z61hj)

/// Every gate-string run gets the build cache's wrapper, resolved on the PATH the command
/// gets (the release's plus the box tail), and the switch reaches testenv.
#[test_id(t8qx9gv)]
#[test]
fn every_run_compiles_through_the_wrapper_resolved_on_the_commands_path() {
    let f = Fake::new();
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    let asked = f.wrapper_asked.borrow().clone();
    assert_eq!(asked.len(), 1);
    assert!(asked[0].0.ends_with(":box/.cargo/bin"), "{asked:?}");
    assert_eq!(f.env_of(0, "RUSTC_WRAPPER"), "box/.cargo/bin/sccache");
    assert_eq!(f.env_of(0, "SCCACHE_IGNORE_SERVER_IO_ERROR"), "1");
    assert_eq!(f.env_of(0, "RUSTC"), "rustc", "or clippy is never cached");
    assert_ne!(f.env_of(0, "SCCACHE_BASEDIRS_VERBATIM_ENV_DEPS"), "");
    // No CARGO_* variable: sccache hashes those into every key (DESIGN-build-cache.md §2.2).
    for e in f.ran.borrow().iter() {
        assert!(e.iter().all(|(k, _)| !k.starts_with("CARGO_")), "{e:?}");
    }
}

/// The configured cargo home reaches the gate command and the release-bins build alike; an
/// empty key sets neither.
#[test_id(tfg1l2e)]
#[test]
fn the_configured_cargo_home_reaches_the_gate_command_and_the_release_bins_build() {
    let f = Fake::new();
    f.put_var("SPIRA_CARGO_HOME", "vol/cargo");
    assert_eq!(f.run_with(true), PASS, "{}", f.stderr());
    let ran = f.ran.borrow().clone();
    assert_eq!(f.env_of(0, "CARGO_HOME"), "vol/cargo");
    assert!(
        ran.last()
            .unwrap()
            .contains(&("CARGO_HOME".to_string(), "vol/cargo".to_string())),
        "release-bins: {:?}",
        ran.last()
    );
    let g = Fake::new();
    g.put_var("SPIRA_CARGO_HOME", "");
    assert_eq!(g.run_with(true), PASS, "{}", g.stderr());
    assert!(g
        .ran
        .borrow()
        .iter()
        .all(|e| e.iter().all(|(k, _)| k != "CARGO_HOME")));
    let h = Fake::new();
    h.put_var("SPIRA_CARGO_HOME", "vol/cargo");
    *h.wrapper.borrow_mut() = Err("sccache is not on the build's PATH (/x)".into());
    assert_eq!(h.run(), PASS, "{}", h.stderr());
    assert_eq!(
        h.env_of(0, "CARGO_HOME"),
        "vol/cargo",
        "a refused wrapper still gets the cargo home"
    );
}

/// Without `SPIRA_SCCACHE_DAV_ADDR` set, no webdav var reaches the build at all — the
/// no-store case stays exactly as it was before sp-xtdqi.
#[test_id(t9rlil9)]
#[test]
fn no_configured_store_means_no_webdav_vars_on_the_build() {
    let f = Fake::new();
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert_eq!(f.env_of(0, "SCCACHE_WEBDAV_ENDPOINT"), "");
    assert_eq!(f.env_of(0, "SCCACHE_WEBDAV_KEY_PREFIX"), "");
}

/// No sccache: a trial that builds in the tree (here, the definition's tools) refuses before
/// any build — never a cold build of every dependency. A trial that builds nothing (a
/// column-gated repository) does not need the cache and is judged.
#[test_id(t6or818)]
#[test]
fn an_absent_build_cache_refuses_a_building_trial_before_anything_builds() {
    let f = tree_owned(Some(STEPS), Some(STEPS));
    *f.wrapper.borrow_mut() = Err("sccache is not on the build's PATH (/x)".into());
    assert_eq!(f.run(), NOVERDICT, "{}", f.stderr());
    assert!(
        f.verdict_line().contains("reason=no-build-cache"),
        "{}",
        f.verdict_line()
    );
    assert!(
        f.cmds.borrow().is_empty(),
        "nothing built: {:?}",
        f.cmds.borrow()
    );

    let f = Fake::new();
    *f.wrapper.borrow_mut() = Err("sccache is not on the build's PATH (/x)".into());
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert!(f.targets.borrow().is_empty(), "no build, no tmpfs target");
    assert!(f
        .ran
        .borrow()
        .iter()
        .all(|e| e.iter().all(|(k, _)| k != "RUSTC_WRAPPER")));
}

/// SPIRA_BUILD_CACHE=off is honoured and said out loud; the switch is passed on.
#[test_id(tuca7cr)]
#[test]
fn the_opt_out_is_loud_and_reaches_the_command() {
    let f = Fake::new();
    f.put_var("SPIRA_BUILD_CACHE", "off");
    *f.wrapper.borrow_mut() = Ok(spira_config::build::Wrapper::Off);
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert_eq!(f.wrapper_asked.borrow()[0].1, "off");
    assert!(f.stderr().contains("build cache: OFF"), "{}", f.stderr());
    assert_eq!(f.env_of(0, "RUSTC_WRAPPER"), "");
    assert_eq!(f.env_of(0, "SPIRA_BUILD_CACHE"), "off");
}

/// The gate tree's build goes to tmpfs before anything builds; a target that cannot be prepared is no verdict.
#[test_id(tmtf9zn)]
#[test]
fn the_gate_tree_builds_on_tmpfs_and_an_unpreparable_target_is_no_verdict() {
    let f = tree_owned(Some(STEPS), Some(STEPS));
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert_eq!(f.targets.borrow().as_slice(), &[PathBuf::from(GATE_TREE)]);
    assert!(
        f.stderr().contains("gate: build on /tmp/t/"),
        "{}",
        f.stderr()
    );

    assert_eq!(
        f.released.borrow().as_slice(),
        &[(PathBuf::from(GATE_TREE), false)],
        "a finished gate drops its target"
    );

    let f = tree_owned(Some(STEPS), Some(STEPS));
    *f.target_err.borrow_mut() =
        Some("gate: cannot create /tmp/t/target: Permission denied".into());
    assert_eq!(f.run(), NOVERDICT, "{}", f.stderr());
    assert!(
        f.verdict_line().contains("reason=scratch-short"),
        "{}",
        f.verdict_line()
    );
    assert!(
        f.cmds.borrow().is_empty(),
        "nothing built: {:?}",
        f.cmds.borrow()
    );
}

/// The configured target root reaches the build, and the gate says where it builds.
#[test_id(t8wi44l)]
#[test]
fn the_gate_builds_on_the_configured_target_root() {
    let f = tree_owned(Some(STEPS), Some(STEPS));
    f.put_var("SPIRA_GATE_TARGET_ROOT", "cfg/root");
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert_eq!(
        f.target_roots.borrow().as_slice(),
        &["cfg/root".to_string()]
    );
    assert!(
        f.stderr().contains("gate: build on cfg/root/"),
        "{}",
        f.stderr()
    );
}

/// The gate's target root is config; a scratch-short verdict names the room the root had.
#[test_id(t492kus)]
#[test]
fn a_scratch_short_verdict_names_the_configured_root_and_what_the_targets_held() {
    let f = Fake::new();
    f.put_var("SPIRA_GATE_TARGET_ROOT", "cfg/root");
    f.runs.borrow_mut().insert(
        MERGE_SHA.into(),
        (
            1,
            "test-a.sh RED\nDisk quota exceeded (os error 122)".into(),
        ),
    );
    assert_eq!(f.run(), NOVERDICT, "{}", f.stderr());
    let e = f.stderr();
    assert!(
        e.contains("gate: target root cfg/root: 1 MiB writable, gate targets hold 7 MiB there"),
        "{e}"
    );
    assert!(e.contains("the user's quota"), "{e}");
}

/// A judged tree and one cut at a cap hand their build directory on; a refused one does not.
#[test_id(tv5vqzu)]
#[test]
fn a_build_directory_is_handed_on_when_judged_or_cut_and_not_when_refused() {
    let f = tree_owned(Some(STEPS), Some(STEPS));
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert_eq!(f.hand_on.borrow().as_slice(), &[true]);

    let f = capped_with_steps();
    assert_eq!(f.run(), NOVERDICT, "{}", f.stderr());
    assert!(
        f.verdict_line().contains("reason=phase-cap"),
        "{}",
        f.verdict_line()
    );
    assert!(
        f.hand_on.borrow().contains(&true),
        "{:?}",
        f.hand_on.borrow()
    );

    let f = Fake::new();
    f.runs.borrow_mut().insert(
        MERGE_SHA.into(),
        (1, "test-a.sh RED\nNo space left on device".into()),
    );
    assert_eq!(f.run(), NOVERDICT, "{}", f.stderr());
    assert!(
        !f.hand_on.borrow().contains(&true),
        "{:?}",
        f.hand_on.borrow()
    );
}

#[test_id(te4guhs)]
#[test]
fn only_the_cap_reasons_and_judged_statuses_hand_a_build_directory_on() {
    let vd = |status, reason: &str| Verdict {
        status,
        reason: reason.into(),
        msg: String::new(),
        inherited: Vec::new(),
    };
    for r in [
        "phase-cap",
        "budget",
        "deadline",
        "timeout",
        "base-untestable",
    ] {
        assert!(hands_on_build(&vd(NOVERDICT, r)), "{r}");
    }
    let src: String = include_str!("engine.rs")
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    let mut seen = 0;
    for part in src.split("v(NOVERDICT,\"").skip(1) {
        let r = &part[..part.find('"').unwrap()];
        seen += 1;
        let cap = matches!(
            r,
            "phase-cap" | "budget" | "deadline" | "timeout" | "base-untestable"
        );
        assert_eq!(hands_on_build(&vd(NOVERDICT, r)), cap, "{r}");
    }
    assert!(seen >= 45, "the scan must find the reasons: {seen}");
    for s in [PASS, 1, 76] {
        assert!(hands_on_build(&vd(s, "branch-red")), "{s}");
    }
}

/// A build that dies on the exhausted scratch filesystem is infrastructure — never the
/// branch's red, and never the base's.
#[test_id(tqedjoj)]
#[test]
fn a_build_that_hits_enospc_is_no_verdict_never_red() {
    for text in [
        "rustc-LLVM ERROR: Disk quota exceeded",
        "ld: error writing x: No space left on device",
    ] {
        let f = Fake::new();
        f.runs
            .borrow_mut()
            .insert(MERGE_SHA.into(), (1, format!("test-a.sh RED\n{text}")));
        assert_eq!(f.run(), NOVERDICT, "{}", f.stderr());
        assert!(
            f.verdict_line().contains("reason=scratch-short"),
            "{}",
            f.verdict_line()
        );
    }
    let f = Fake::new();
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, "test-a.sh RED".into()));
    f.runs.borrow_mut().insert(
        BASE.into(),
        (1, "test-a.sh RED\nDisk quota exceeded".into()),
    );
    assert_eq!(f.run(), NOVERDICT, "{}", f.stderr());
    assert!(
        f.verdict_line().contains("reason=scratch-short"),
        "{}",
        f.verdict_line()
    );
}

/// A build that loses its sccache server is infrastructure, whatever the base re-run says;
/// a real compile error without transport errors stays the branch's red.
#[test_id(tnu9o4w)]
#[test]
fn a_build_that_loses_sccache_is_no_verdict_but_a_compile_error_is_red() {
    let wedged = "test-a.sh RED\nsccache: error: failed to execute compile\ncaused by: Connection reset by peer (os error 104)";
    let f = Fake::new();
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, wedged.into()));
    assert_eq!(f.run(), NOVERDICT, "{}", f.stderr());
    assert!(
        f.verdict_line().contains("reason=build-cache-fault"),
        "{}",
        f.verdict_line()
    );
    let f = Fake::new();
    f.runs.borrow_mut().insert(
        MERGE_SHA.into(),
        (1, "test-a.sh RED\nerror[E0308]: mismatched types".into()),
    );
    assert_eq!(f.run(), FAIL, "{}", f.stderr());
    assert!(
        f.verdict_line().contains("reason=branch-red"),
        "{}",
        f.verdict_line()
    );
}

/// A trial that loses its sccache server is run once more with the cache off, and the gate
/// says so; if the uncached run is clean the gate passes.
#[test_id(trhlbk8)]
#[test]
fn a_trial_that_loses_sccache_retries_once_without_the_cache() {
    let wedged = "test-a.sh RED\nsccache: error: failed to execute compile\ncaused by: Connection reset by peer (os error 104)";
    let f = Fake::new();
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, wedged.into()));
    f.runs
        .borrow_mut()
        .insert(format!("{MERGE_SHA}:uncached"), (0, String::new()));
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert!(
        f.stderr()
            .contains("retrying the trial once without the compiler cache"),
        "{}",
        f.stderr()
    );
    let n = f.ran.borrow().len();
    assert_eq!(f.env_of(n - 1, "SPIRA_BUILD_CACHE"), "off");
    assert_eq!(f.env_of(n - 1, "RUSTC_WRAPPER"), "");
    assert!(
        meter(&f).contains(" phases=gate:7,gate:7 deny_list=1000000/e3b0c44298fc test_clock=14s"),
        "{}",
        meter(&f)
    );
}

const TEMP_DIR_FAULT: &str = "sccache: error: Failed to create temp dir\nsccache: caused by: Failed to create temp dir\nsccache: caused by: No such file or directory (os error 2) at path \"/w/sp-x/.runtime/session-tmp-1/sccacheAbC\"";

/// An sccache server that cannot create its temporary folder is a lost cache: the trial is
/// retried once without it.
#[test_id(t3eyqzo)]
#[test]
fn a_trial_whose_cache_server_cannot_create_its_temp_dir_retries_without_the_cache() {
    let f = Fake::new();
    f.runs.borrow_mut().insert(
        MERGE_SHA.into(),
        (1, format!("test-a.sh RED\n{TEMP_DIR_FAULT}")),
    );
    f.runs
        .borrow_mut()
        .insert(format!("{MERGE_SHA}:uncached"), (0, String::new()));
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert!(
        f.stderr()
            .contains("retrying the trial once without the compiler cache"),
        "{}",
        f.stderr()
    );
    let n = f.ran.borrow().len();
    assert_eq!(f.env_of(n - 1, "RUSTC_WRAPPER"), "");
}

const SUN_LEN_FAULT: &str = "sccache: error: path must be shorter than SUN_LEN";

#[test_id(tv9mimw)]
#[test]
fn a_trial_whose_cache_socket_path_is_too_long_retries_without_the_cache() {
    let f = Fake::new();
    f.runs.borrow_mut().insert(
        MERGE_SHA.into(),
        (1, format!("test-a.sh RED\n{SUN_LEN_FAULT}")),
    );
    f.runs
        .borrow_mut()
        .insert(format!("{MERGE_SHA}:uncached"), (0, String::new()));
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert!(
        f.stderr()
            .contains("retrying the trial once without the compiler cache"),
        "{}",
        f.stderr()
    );
    let n = f.ran.borrow().len();
    assert_eq!(f.env_of(n - 1, "RUSTC_WRAPPER"), "");
}

/// A trial that loses the cache on both runs is build-cache-fault quoting the server's line.
#[test_id(t5lkzq1)]
#[test]
fn a_trial_that_cannot_create_the_cache_temp_dir_twice_is_build_cache_fault() {
    let f = Fake::new();
    let out = format!("test-a.sh RED\n{TEMP_DIR_FAULT}");
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, out.clone()));
    f.runs
        .borrow_mut()
        .insert(format!("{MERGE_SHA}:uncached"), (1, out));
    assert_eq!(f.run(), NOVERDICT, "{}", f.stderr());
    assert!(
        f.verdict_line().contains("reason=build-cache-fault"),
        "{}",
        f.verdict_line()
    );
    assert!(f.stderr().contains("os error 2) at path"), "{}", f.stderr());
}

#[test_id(tq4ilj6)]
#[test]
fn a_trial_whose_cache_socket_path_is_too_long_twice_is_build_cache_fault() {
    let f = Fake::new();
    let out = format!("test-a.sh RED\n{SUN_LEN_FAULT}");
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, out.clone()));
    f.runs
        .borrow_mut()
        .insert(format!("{MERGE_SHA}:uncached"), (1, out));
    assert_eq!(f.run(), NOVERDICT, "{}", f.stderr());
    assert!(
        f.verdict_line().contains("reason=build-cache-fault"),
        "{}",
        f.verdict_line()
    );
    assert!(
        f.stderr()
            .contains(&format!("not a fault in {BR}: {SUN_LEN_FAULT}")),
        "{}",
        f.stderr()
    );
}

#[test_id(try8idy)]
#[test]
fn a_base_trial_whose_cache_socket_path_is_too_long_judges_neither_side() {
    let f = Fake::new();
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, "test-a.sh RED".into()));
    f.runs
        .borrow_mut()
        .insert(BASE.into(), (1, format!("test-a.sh RED\n{SUN_LEN_FAULT}")));
    assert_eq!(f.run(), NOVERDICT, "{}", f.stderr());
    assert!(
        f.verdict_line().contains("reason=build-cache-fault"),
        "{}",
        f.verdict_line()
    );
    assert!(f.stderr().contains("judged neither"), "{}", f.stderr());
}

/// A trial whose cache is already off, or whose red is not a cache fault, is never retried; a
/// retry that fails the same way is the verdict.
#[test_id(trds6hr)]
#[test]
fn only_a_cache_fault_on_a_cached_trial_is_retried_and_a_failed_retry_is_no_verdict() {
    let wedged = "test-a.sh RED\nsccache: error: failed to execute compile\ncaused by: Connection reset by peer (os error 104)";
    let f = Fake::new();
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, wedged.into()));
    f.runs
        .borrow_mut()
        .insert(format!("{MERGE_SHA}:uncached"), (1, wedged.into()));
    assert_eq!(f.run(), NOVERDICT, "{}", f.stderr());
    assert!(
        f.verdict_line().contains("reason=build-cache-fault"),
        "{}",
        f.verdict_line()
    );
    let retries = f.stderr().matches("retrying the trial once").count();
    assert_eq!(
        retries,
        1,
        "a retry that fails the same way is not retried again: {}",
        f.stderr()
    );

    let f = Fake::new();
    f.put_var("SPIRA_BUILD_CACHE", "off");
    *f.wrapper.borrow_mut() = Ok(spira_config::build::Wrapper::Off);
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, wedged.into()));
    assert_eq!(f.run(), NOVERDICT, "{}", f.stderr());
    assert!(!f.stderr().contains("retrying the trial"), "{}", f.stderr());

    let f = Fake::new();
    f.runs.borrow_mut().insert(
        MERGE_SHA.into(),
        (1, "test-a.sh RED\nerror[E0308]: mismatched types".into()),
    );
    assert_eq!(f.run(), FAIL, "{}", f.stderr());
    assert!(!f.stderr().contains("retrying the trial"), "{}", f.stderr());
}

#[test_id(t93iu5r)]
#[test]
fn the_uncached_env_empties_the_wrapper_and_says_the_cache_is_off() {
    let env = vec![(
        "RUSTC_WRAPPER".to_string(),
        "box/.cargo/bin/sccache".to_string(),
    )];
    assert!(crate::engine::cache_in_force(&env));
    let off = crate::engine::without_cache(env);
    assert!(
        off.contains(&("RUSTC_WRAPPER".to_string(), String::new())),
        "{off:?}"
    );
    assert!(
        off.contains(&("SPIRA_BUILD_CACHE".to_string(), "off".to_string())),
        "{off:?}"
    );
    assert!(!crate::engine::cache_in_force(&off));
}

/// A test binary the gate built and something else removed is the host's fault: the red text
/// may name `CARGO_BIN_EXE_*` or only say NotFound, and the branch is not blamed for either.
#[test_id(tu21dsd)]
#[test]
fn a_gate_whose_built_binaries_vanished_is_no_verdict_never_branch_red() {
    let missing = "test-a.sh RED\nthread 'main' panicked at spira-claim/tests/bin_is_built.rs:7:5:\nassertion failed: Path::new(env!(\"CARGO_BIN_EXE_spira-claim\")).is_file()";
    let f = Fake::new();
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, missing.into()));
    assert_eq!(f.run(), NOVERDICT, "{}", f.stderr());
    assert!(
        f.verdict_line().contains("reason=target-vanished"),
        "{}",
        f.verdict_line()
    );

    let f = Fake::new();
    f.target_swept.set(true);
    f.runs.borrow_mut().insert(
        MERGE_SHA.into(),
        (
            1,
            "test-a.sh RED\nspira-runtime runs: Os { code: 2, kind: NotFound }".into(),
        ),
    );
    assert_eq!(f.run(), NOVERDICT, "{}", f.stderr());
    assert!(
        f.verdict_line().contains("reason=target-vanished"),
        "{}",
        f.verdict_line()
    );

    let f = Fake::new();
    f.runs.borrow_mut().insert(
        MERGE_SHA.into(),
        (
            1,
            "test-a.sh RED\nspira-runtime runs: Os { code: 2, kind: NotFound }".into(),
        ),
    );
    assert_eq!(
        f.run(),
        FAIL,
        "a NotFound with the target intact is the branch's own: {}",
        f.stderr()
    );
}

#[test_id(tpafwxk)]
#[test]
fn the_tools_build_opts_out_of_incremental_like_the_unit_phases() {
    let d = crate::def::parse("bin SPIRA_LINT_BIN spira-lint\nstep \"$SPIRA_LINT_BIN\"\n").unwrap();
    let c = d.tools_command(4).unwrap();
    assert!(
        c.contains(&format!(" {} ", spira_config::build::one_shot_words("dev")))
            && !c.contains("--profile")
            && !c.contains("CARGO_INCREMENTAL"),
        "{c}"
    );
}

/// A tree-built testenv is told its harness is the gate tree: its own executable now
/// resolves into the tmpfs build root, above which no harness marker lies (sp-z61hj). A
/// definition that builds no testenv sets nothing (the release's testenv finds its own).
#[test_id(tz5kmsz)]
#[test]
fn a_tree_built_testenv_is_given_the_gate_tree_as_its_harness() {
    let steps = "bin SPIRA_LINT_BIN spira-lint\nbin SPIRA_TESTENV_BIN testenv\nstep bash spira/a-fence.sh\n";
    let f = tree_owned(Some(steps), Some(steps));
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    let ran = f.ran.borrow();
    let e = ran.last().unwrap();
    let get = |k: &str| e.iter().find(|(x, _)| x == k).map(|(_, v)| v.clone());
    assert_eq!(get("SPIRA_TESTENV_HARNESS").as_deref(), Some(GATE_TREE));
    assert!(get("SPIRA_TESTENV_BIN")
        .unwrap()
        .starts_with(&format!("{GATE_TREE}/target/tree-tools/")));
    drop(ran);
    let f = tree_owned(Some(STEPS), Some(STEPS));
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert!(f
        .ran
        .borrow()
        .iter()
        .all(|e| e.iter().all(|(k, _)| k != "SPIRA_TESTENV_HARNESS")));
}

/// `--release-bins` on a PASS: the judged tree's release profile is built in the gate tree
/// (tmpfs) through the build cache, one-shot, and the landing is told where it is.
#[test_id(tats1v1)]
#[test]
fn release_bins_builds_the_judged_tree_in_the_gate_tree_after_a_pass() {
    let f = Fake::new();
    assert_eq!(f.run_with(true), PASS, "{}", f.stderr());
    let cmds = f.cmds.borrow().clone();
    let last = cmds.last().unwrap();
    assert_eq!(last, &crate::engine::release_bins_command(JOBS));
    assert!(last.starts_with("cargo build -j 8 --release --workspace --locked --config profile.release.incremental=false"), "{last}");
    assert!(
        last.contains("find target/release -mindepth 1 -delete"),
        "a failed build leaves nothing to land: {last}"
    );
    let env = f.ran.borrow().last().unwrap().clone();
    assert!(
        env.contains(&(
            "RUSTC_WRAPPER".to_string(),
            "box/.cargo/bin/sccache".to_string()
        )),
        "{env:?}"
    );
    assert!(
        env.iter()
            .any(|(k, v)| k == "PATH" && v.ends_with(":box/.cargo/bin")),
        "{env:?}"
    );
    assert_eq!(
        f.trees.borrow().last().map(PathBuf::as_path),
        Some(Path::new(GATE_TREE))
    );
    assert!(
        f.stderr().contains(&format!("--worktree {GATE_TREE}")),
        "{}",
        f.stderr()
    );
    // Without the flag nothing extra is built.
    let g = Fake::new();
    g.put_var("SPIRA_VERDICT_TTL", "86400");
    assert_eq!(g.run(), PASS);
    assert!(
        !g.cmds.borrow().iter().any(|c| c.contains("--release")),
        "{:?}",
        g.cmds.borrow()
    );
}

/// A cached PASS with --release-bins keeps its cached verdict and still builds the judged
/// tree's release binaries in the gate tree.
#[test_id(tplau07)]
#[test]
fn a_cached_pass_with_release_bins_still_builds_the_judged_tree() {
    let f = Fake::new();
    let k = key_for(&f, "", "none");
    f.files.borrow_mut().insert(
        PathBuf::from(format!("{RUN}/verdicts/{k}")),
        key::render_entry(
            "2026-09-28T00:00:00Z",
            999_000,
            "dwarf",
            "spira",
            BR,
            "test-a.sh",
        ),
    );
    assert_eq!(f.run_with(true), PASS, "{}", f.stderr());
    assert!(
        f.stderr().contains("VERDICT=PASS reason=cached"),
        "{}",
        f.stderr()
    );
    let cmds = f.cmds.borrow().clone();
    assert_eq!(
        cmds.last(),
        Some(&crate::engine::release_bins_command(JOBS)),
        "{cmds:?}"
    );
    assert!(
        cmds.iter().all(|c| c.contains("--release")),
        "a cached verdict runs no trial: {cmds:?}"
    );
    assert!(
        f.checkouts.borrow().iter().any(|_| true),
        "the judged tree is checked out"
    );
    assert!(
        f.stderr().contains(&format!("--worktree {GATE_TREE}")),
        "{}",
        f.stderr()
    );
}

/// No PASS, no release build; a failed release build is said out loud and the verdict stands.
#[test_id(ta08srl)]
#[test]
fn release_bins_never_builds_for_a_red_tree_and_a_failed_build_is_loud() {
    let f = Fake::new();
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, "test-b.sh FAIL".into()));
    f.run_with(true);
    assert!(
        !f.cmds.borrow().iter().any(|c| c.contains("--release")),
        "{:?}",
        f.cmds.borrow()
    );

    let f = Fake::new();
    for at in [MERGE_SHA, BR, BASE] {
        f.unit_runs.borrow_mut().insert(
            (at.to_string(), "build"),
            (101, "error: could not compile `x`".into()),
        );
    }
    assert_eq!(f.run_with(true), PASS, "{}", f.stderr());
    assert!(
        f.stderr().contains("the release build FAILED (exit 101)"),
        "{}",
        f.stderr()
    );
}

/// A release build that wrote into a full disk or an exhausted quota is a failure even when
/// cargo exited 0: the target is emptied and the message names EDQUOT/ENOSPC.
#[test_id(tx5xy5v)]
#[test]
fn release_bins_write_failure_is_loud_and_empties_the_target() {
    let f = Fake::new();
    for at in [MERGE_SHA, BR, BASE] {
        f.unit_runs.borrow_mut().insert(
            (at.to_string(), "build"),
            (0, "error: failed to write: Disk quota exceeded".into()),
        );
    }
    assert_eq!(f.run_with(true), PASS, "{}", f.stderr());
    assert!(f.stderr().contains("EDQUOT/ENOSPC"), "{}", f.stderr());
    assert!(!f.stderr().contains("are in "), "{}", f.stderr());
    assert!(
        f.cmds
            .borrow()
            .last()
            .unwrap()
            .contains("find target/release -mindepth 1 -delete"),
        "{:?}",
        f.cmds.borrow()
    );
}

/// sp-f4ig1-fix: a gate never loses its verdict to an admission wait. Every command that can
/// compile — the trial's own and the after-PASS release-bins, which runs outside the trial's
/// environment — carries the gate's admission token, so testenv runs it on the gate's slot without queueing behind agent builds.
#[test_id(tu8tf25)]
#[test]
fn every_build_the_gate_runs_rides_on_the_gate_slot_including_release_bins() {
    let f = Fake::new();
    assert_eq!(f.run_with(true), PASS, "{}", f.stderr());
    let ran = f.ran.borrow().clone();
    assert!(ran.len() >= 2, "{ran:?}");
    for (i, env) in ran.iter().enumerate() {
        assert!(
            env.iter()
                .any(|(k, v)| k == "SPIRA_ADMISSION" && v == "gate"),
            "command {i} ({}) runs outside the gate's slot: {env:?}",
            f.cmds.borrow()[i]
        );
    }
    // POSITIVE CONTROL: the release-bins command is the one that used to lack it.
    assert_eq!(
        f.cmds.borrow().last().unwrap(),
        &crate::engine::release_bins_command(JOBS)
    );
}

/// A `spira-admit` on the PATH is not a compiler wrapper: every cargo the gate runs compiles
/// through sccache, with the gate's token for the pools that still read it.
#[test_id(t9l20op)]
#[test]
fn the_gates_cargo_compiles_through_sccache_even_with_spira_admit_on_the_path() {
    let f = Fake::new();
    f.files
        .borrow_mut()
        .insert(PathBuf::from("h/spira-admit"), String::new());
    assert_eq!(f.run_with(true), PASS, "{}", f.stderr());
    for (i, env) in f.ran.borrow().iter().enumerate() {
        let get = |k: &str| env.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
        assert_eq!(
            get("RUSTC_WRAPPER"),
            Some("box/.cargo/bin/sccache"),
            "command {i}: {env:?}"
        );
        assert_eq!(get("SPIRA_ADMISSION"), Some("gate"), "command {i}");
    }
}

#[test_id(t06hk90)]
#[test]
fn a_phase_that_outlasts_the_deadline_is_no_verdict_naming_the_phase() {
    let f = Fake::new();
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (124, String::new()));
    assert_eq!(f.run(), NOVERDICT);
    let line = f.verdict_line();
    assert!(line.contains("reason=deadline"), "{line}");
    assert!(
        f.stderr().contains("phase `gate` was running"),
        "{}",
        f.stderr()
    );
}

#[test_id(tlinvyu)]
#[test]
fn a_build_that_outlasts_the_deadline_still_reaches_a_verdict() {
    let f = unit_fake(&["gate/src/x.rs"]);
    f.phase_secs.set(20);
    f.build_script.set(Some((900, 60, 900)));
    assert_eq!(f.run(), PASS, "{}", f.verdict_line());
}

#[test_id(tdjsdvb)]
#[test]
fn tests_that_reach_the_deadline_answer_on_what_finished_and_name_the_crates_left_to_the_round() {
    for mode in [GateMode::Unit, GateMode::Fences] {
        let f = unit_fake(&["spira-config/src/lib.rs"]);
        *f.mode.borrow_mut() = Ok(mode);
        f.phase_secs.set(20);
        f.build_script.set(Some((900, 60, 900)));
        f.unit_runs.borrow_mut().insert(
            (MERGE_SHA.into(), "test"),
            (124, CUT_AFTER_QUEUE_PASSED.into()),
        );
        assert_eq!(f.run(), PASS, "{mode:?}: {}", f.stderr());
        let m = f.stderr();
        assert!(
            m.contains("tests left to the round, 2 crates: queue:1.5s spira-config:0.0s"),
            "{mode:?}: {m}"
        );
        assert!(
            meter(&f).contains("left_to_round=\"2 crates: queue:1.5s spira-config:0.0s\""),
            "{mode:?}: {}",
            meter(&f)
        );
    }
}

#[test_id(t9ie7n3)]
#[test]
fn tests_that_reach_the_deadline_with_a_finished_test_red_are_red_naming_it() {
    for mode in [GateMode::Unit, GateMode::Fences] {
        let f = unit_fake(&["spira-config/src/lib.rs"]);
        *f.mode.borrow_mut() = Ok(mode);
        f.phase_secs.set(20);
        f.build_script.set(Some((900, 60, 900)));
        f.unit_runs.borrow_mut().insert(
            (MERGE_SHA.into(), "test"),
            (124, format!("{CUT_AFTER_QUEUE_PASSED}\n        FAIL [   0.500s] ( 2/9) queue::tests t::tbadbad")),
        );
        let rc = f.run();
        assert_eq!(rc, FAIL, "{mode:?}: {}", f.stderr());
        assert!(
            f.verdict_line().contains("VERDICT=FAIL"),
            "{mode:?}: {}",
            f.verdict_line()
        );
        assert!(
            f.stderr().contains("t::tbadbad"),
            "{mode:?}: {}",
            f.stderr()
        );
    }
}

#[test_id(tkx5w2h)]
#[test]
fn tests_cut_at_the_deadline_with_none_finished_are_still_a_deadline() {
    let f = unit_fake(&["spira-config/src/lib.rs"]);
    f.phase_secs.set(20);
    f.build_script.set(Some((900, 60, 900)));
    f.unit_runs
        .borrow_mut()
        .insert((MERGE_SHA.into(), "test"), (124, String::new()));
    assert_eq!(f.run(), NOVERDICT);
    assert!(
        f.verdict_line().contains("reason=deadline"),
        "{}",
        f.verdict_line()
    );
}

const CUT_AFTER_QUEUE_PASSED: &str = "        PASS [   1.500s] ( 1/9) queue::tests t::tgoodgd";

#[test_id(to1kmlx)]
#[test]
fn a_build_with_no_progress_for_the_stall_bound_is_a_build_stall() {
    let f = unit_fake(&["gate/src/x.rs"]);
    f.build_script.set(Some((900, 0, 0)));
    assert_eq!(f.run(), NOVERDICT);
    let line = f.verdict_line();
    assert!(line.contains("reason=build-stall"), "{line}");
    assert!(f.stderr().contains("phase `build`"), "{}", f.stderr());
}

#[test_id(tohquq7)]
#[test]
fn a_build_stall_names_the_last_compiler_line() {
    let f = unit_fake(&["gate/src/x.rs"]);
    f.put_var("SPIRA_GATE_BUILD_STALL", "100");
    f.build_script.set(Some((900, 60, 120)));
    assert_eq!(f.run(), NOVERDICT);
    assert!(
        f.stderr()
            .contains("last compiler output: Compiling crate-120"),
        "{}",
        f.stderr()
    );
}

#[test_id(tl5dyeq)]
#[test]
fn an_operator_timeout_shorter_than_the_deadline_stays_a_timeout() {
    let f = Fake::new();
    f.put_var("SPIRA_GATE_TIMEOUT", "10");
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (124, String::new()));
    assert_eq!(f.run(), NOVERDICT);
    assert!(
        f.verdict_line().contains("reason=timeout"),
        "{}",
        f.verdict_line()
    );
}

#[test_id(tnjm2zs)]
#[test]
fn the_gate_phase_is_cut_at_the_configured_budget_never_a_literal() {
    // Both keys pinned to non-defaults: asserting against the shipped default passes just as
    // well when the code carries the number, which is how a 260s literal outlived a 300s
    // budget and a 900s deadline in production.
    let f = Fake::new();
    f.put_var("SPIRA_GATE_DEADLINE", "900");
    f.put_var("SPIRA_GATE_BUDGET", "420");
    f.repo_build_secs.set(Some(30));
    f.phase_secs.set(200);
    assert_eq!(f.run(), PASS, "{}", f.verdict_line());
    let t = f.timeouts.borrow().clone();
    let (_, to) = t
        .iter()
        .find(|(c, _)| {
            c.contains("testenv") && !c.contains("--suites build") && !c.contains("--share-publish")
        })
        .expect("a gate phase ran");
    assert_eq!(
        to, "420",
        "the gate phase's cutoff is the configured budget: {t:?}"
    );
    assert_eq!(crate::engine::phase_cap("base-gate", 420), Some(420));
    assert_eq!(crate::engine::phase_cap("publish", 420), None);
    assert_eq!(crate::engine::phase_cap("tools", 420), None);
}

#[test_id(t40odj7)]
#[test]
fn the_declared_build_tier_gate_phase_alone_hands_testenv_the_budget() {
    let f = Fake::new();
    f.put_var("SPIRA_GATE_DEADLINE", "900");
    f.put_var("SPIRA_GATE_BUDGET", "420");
    f.repo_build_secs.set(Some(30));
    assert_eq!(f.run(), PASS, "{}", f.verdict_line());
    let t = f.timeouts.borrow().clone();
    let has = |pick: &dyn Fn(&str) -> bool| {
        t.iter()
            .find(|(c, _)| c.contains("testenv") && pick(c))
            .map(|(c, _)| c.clone())
            .expect("phase ran")
    };
    let gate = has(&|c| !c.contains("--suites build") && !c.contains("--share-publish"));
    assert!(gate.contains("--deadline 420 "), "{gate}");
    assert!(!has(&|c| c.contains("--suites build")).contains("--deadline"));
    assert!(!has(&|c| c.contains("--share-publish")).contains("--deadline"));
}

#[test_id(t27uwa5)]
#[test]
fn an_unparsable_gate_budget_refuses_naming_the_key() {
    let f = Fake::new();
    f.put_var("SPIRA_GATE_BUDGET", "abc");
    assert_eq!(f.run(), NOVERDICT);
    let l = f.verdict_line();
    assert!(l.contains("reason=config"), "{l}");
    assert!(f.stderr().contains("SPIRA_GATE_BUDGET"), "{}", f.stderr());
}

#[test_id(tsgziv0)]
#[test]
fn a_phase_killed_at_its_cap_is_not_a_deadline() {
    use crate::engine::killed_verdict;
    let ph = |n: &str, s: u64| vec![("tools".to_string(), 8), (n.to_string(), s)];
    let at_cap = killed_verdict(&ph("gate", 260), 260, 300, 270, "c", "o");
    assert_eq!(at_cap.reason, "phase-cap");
    assert!(
        at_cap.msg.contains("`gate`") && at_cap.msg.contains("260s cap"),
        "{}",
        at_cap.msg
    );
    assert_eq!(
        killed_verdict(&ph("gate", 40), 260, 300, 300, "c", "o").reason,
        "deadline"
    );
    assert_eq!(
        killed_verdict(&ph("gate", 260), 260, 270, 270, "c", "o").reason,
        "deadline"
    );
}

#[test_id(t5519ry)]
#[test]
fn a_gate_with_no_declared_deadline_refuses() {
    let f = Fake::new();
    f.put_var("SPIRA_GATE_DEADLINE", "");
    assert_eq!(f.run(), NOVERDICT);
    assert!(
        f.verdict_line().contains("reason=config"),
        "{}",
        f.verdict_line()
    );
}

// ------------------------------------------------------- tools from the active release

/// The merge's tree id, as the fake resolves `<MERGE_SHA>^{tree}`.
fn want() -> String {
    format!("tree-of-{MERGE_SHA}")
}

/// A tree that builds spira-lint, whose closure is spira-lint + spira-config (its normal
/// dependency) — not gate, a member outside it — against a release that has spira-lint. Its
/// Cargo.lock moves the version of a crate spira-config resolves.
fn release_fake() -> Fake {
    let f = tree_owned(Some(STEPS), Some(STEPS));
    f.metadata.borrow_mut().insert(
        MERGE_SHA.into(),
        Ok(metadata_json(&[
            ("spira-lint", &["spira-config"]),
            ("spira-config", &[]),
            ("gate", &["spira-config"]),
        ])),
    );
    f.files
        .borrow_mut()
        .insert(PathBuf::from("rel/bin/spira-lint"), "#!release".into());
    let members: [(&str, &[&str]); 3] = [
        ("spira-lint", &["spira-config"]),
        ("spira-config", &["toml"]),
        ("gate", &["spira-config"]),
    ];
    locks(
        &f,
        lockfile(&members, &[("toml", "0.8.0")]),
        lockfile(&members, &[("toml", "0.8.1")]),
    );
    f
}

fn touch(f: &Fake, paths: &[&str]) {
    *f.touched.borrow_mut() = Ok(paths
        .iter()
        .map(|p| Changed {
            path: p.to_string(),
            exec: false,
        })
        .collect());
}

fn built(f: &Fake) -> bool {
    f.cmds.borrow().iter().any(|c| c.starts_with("cargo build"))
}

fn gate_log(f: &Fake) -> String {
    f.appended.borrow().join("")
}

/// A bead whose diff touches nothing the tools are built from runs its steps with the active
/// release's binaries, builds nothing, and says so in gate.log.
#[test_id(t334dbp)]
#[test]
fn a_diff_outside_the_tools_closure_runs_the_steps_with_the_releases_binaries() {
    let f = release_fake();
    touch(&f, &["gate/src/engine.rs", "spira/a-fence.sh"]);
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert!(!built(&f), "{:?}", f.cmds.borrow());
    assert_eq!(f.env_of(0, "SPIRA_LINT_BIN"), "rel/bin/spira-lint");
    let log = gate_log(&f);
    assert!(log.contains(" tools=spira-lint:release "), "{log}");
    assert!(!log.contains("tools:"), "no tools phase: {log}");
}

/// A bead that changes a tool's source, or what every tool is built from, builds the tools from
/// its tree for this run and its steps use those.
#[test_id(tma6clu)]
#[test]
fn a_diff_inside_the_tools_closure_builds_the_tools_from_the_tree() {
    for changed in [
        "spira-config/src/lib.rs",
        "spira-lint/src/main.rs",
        "Cargo.lock",
        "rust-toolchain.toml",
        ".cargo/config.toml",
    ] {
        let f = release_fake();
        touch(&f, &[changed]);
        assert_eq!(f.run(), PASS, "{changed}: {}", f.stderr());
        assert!(built(&f), "{changed}: {:?}", f.cmds.borrow());
        assert_eq!(
            f.env_of(1, "SPIRA_LINT_BIN"),
            format!("{GATE_TREE}/target/tree-tools/{}/spira-lint", want()),
            "{changed}"
        );
        let log = gate_log(&f);
        assert!(
            log.contains(&format!(" tools=spira-lint:tree({changed}) "))
                && log.contains("phases=tools:"),
            "{changed}: {log}"
        );
    }
}

/// A unit trial that builds its tools from its tree: spira-config is in spira-lint's closure.
/// lifecycle-guard is a tool the change does not affect, so it is the release's.
fn tree_tools_unit_fake() -> Fake {
    let steps = format!("{STEPS}bin SPIRA_GUARD_BIN lifecycle-guard\n");
    let f = tree_owned(Some(&steps), Some(&steps));
    *f.mode.borrow_mut() = Ok(GateMode::Unit);
    touch(&f, &["spira-config/src/lib.rs"]);
    f.metadata.borrow_mut().insert(
        MERGE_SHA.into(),
        Ok(metadata_json(&[
            ("spira-lint", &["spira-config"]),
            ("spira-config", &[]),
            ("queue", &["spira-config"]),
            ("lifecycle-guard", &[]),
        ])),
    );
    f.files
        .borrow_mut()
        .insert(PathBuf::from("rel/bin/lifecycle-guard"), "#!release".into());
    f
}

fn without_tool_proofs(cmd: &str) -> &str {
    cmd.split_once(" && { [ -x ")
        .map_or(cmd, |(build, _)| build)
}

fn first_unit_build(cmds: &[String]) -> &String {
    cmds.iter()
        .skip(1)
        .find(|c| c.starts_with("CARGO_BUILD_JOBS="))
        .unwrap_or_else(|| panic!("{cmds:?}"))
}

#[test_id(tgl1u5j)]
#[test]
fn a_unit_trials_tools_phase_runs_the_build_phases_first_command() {
    let f = tree_tools_unit_fake();
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    let cmds = f.cmds.borrow().clone();
    let tools = &cmds[0];
    assert!(
        tools.contains(" && { [ -x target/debug/spira-lint ] || "),
        "the proof stays: {tools}"
    );
    let build = first_unit_build(&cmds);
    assert_eq!(without_tool_proofs(tools), build, "{cmds:?}");
    assert!(
        build.ends_with("-p queue -p spira-config -p spira-lint --bins"),
        "{build}"
    );
    assert!(
        gate_log(&f)
            .contains(" tools=spira-lint:tree(spira-config/src/lib.rs),lifecycle-guard:release "),
        "{}",
        gate_log(&f)
    );
}

#[test_id(t1ujnuz)]
#[test]
fn tools_reused_from_the_same_tree_leave_the_build_command_unchanged() {
    let f = tree_tools_unit_fake();
    let dir = format!("{GATE_TREE}/target/tree-tools/{}", want());
    f.files.borrow_mut().insert(
        PathBuf::from(format!("{dir}/TREE")),
        format!("{}\n", want()),
    );
    for tool in ["spira-lint", "lifecycle-guard"] {
        f.files
            .borrow_mut()
            .insert(PathBuf::from(format!("{dir}/{tool}")), "#!built".into());
    }
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert!(f.stderr().contains("reused from"), "{}", f.stderr());
    let cmds = f.cmds.borrow().clone();
    assert!(
        !cmds.iter().any(|c| c.contains("[ -x ")),
        "no tools phase: {cmds:?}"
    );
    assert!(
        cmds.iter()
            .any(|c| c.ends_with("-p queue -p spira-config -p spira-lint --bins")),
        "{cmds:?}"
    );
}

#[test_id(tvkxrv6)]
#[test]
fn a_unit_trial_on_the_releases_tools_builds_only_the_affected_crates() {
    let f = tree_tools_unit_fake();
    touch(&f, &["queue/src/lib.rs"]);
    for tool in ["spira-lint", "lifecycle-guard"] {
        f.files
            .borrow_mut()
            .insert(PathBuf::from(format!("rel/bin/{tool}")), "#!release".into());
    }
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    let cmds = f.cmds.borrow().clone();
    assert!(
        gate_log(&f).contains(" tools=spira-lint:release,lifecycle-guard:release "),
        "{}",
        gate_log(&f)
    );
    let builds: Vec<&String> = cmds
        .iter()
        .filter(|c| c.contains("cargo build") || c.contains("--no-run"))
        .collect();
    assert_eq!(
        builds,
        [&crate::compose::unit_build_commands(&["queue".into()], &[], &[], 8)[0]],
        "{cmds:?}"
    );
}

/// The tools phase does the bins build's compiling, so its report is where a unit compiled
/// again by the test build shows.
#[test_id(tcls5k6)]
#[test]
fn a_unit_the_tools_phase_compiled_and_the_test_build_compiles_again_is_counted_twice() {
    let f = tree_tools_unit_fake();
    let report = |dirty: u64, units: &str| {
        format!("<td>Fresh units:</td><td>1</td><td>Dirty units:</td><td>{dirty}</td>\nconst UNIT_DATA = [{units}];")
    };
    let tokio = r#"{"name":"tokio","target":"","start":0.0,"duration":2.0}"#;
    f.timing_reports
        .borrow_mut()
        .extend([report(1, tokio), report(0, ""), report(1, tokio)]);
    f.phase_secs.set(7);
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    let m = gate_log(&f);
    assert!(m.contains(" compiled=2 fresh=3 "), "{m}");
    assert!(m.contains(" twice=1"), "{m}");
    assert_eq!(
        *f.first_builds.borrow(),
        [(PathBuf::from(GATE_TREE).join("target/debug"), 21)],
        "the tools compile is part of the folder's first build"
    );
}

#[test_id(t71elaf)]
#[test]
fn a_compile_red_in_the_unit_tools_build_is_the_branchs_at_the_tools_phase() {
    let f = tree_tools_unit_fake();
    f.phase_secs.set(7);
    f.unit_runs.borrow_mut().insert(
        (MERGE_SHA.into(), "build"),
        (101, "error: could not compile `queue`".into()),
    );
    assert_eq!(f.run(), FAIL, "{}", f.stderr());
    assert!(
        f.verdict_line().contains("reason=branch-red"),
        "{}",
        f.verdict_line()
    );
    assert!(
        f.stderr().contains("phase 'tools' failed (exit 101)"),
        "{}",
        f.stderr()
    );
    assert!(
        gate_log(&f).contains(" phases=tools:7,base-"),
        "the branch trial stopped at its tools: {}",
        gate_log(&f)
    );
    assert!(
        f.first_builds.borrow().is_empty(),
        "{:?}",
        f.first_builds.borrow()
    );
}

#[test_id(tgfgcsw)]
#[test]
fn a_timing_report_left_in_the_tree_is_not_counted_as_the_tools_builds() {
    let f = tree_tools_unit_fake();
    *f.stale_report.borrow_mut() = Some(
        "<td>Fresh units:</td><td>0</td><td>Dirty units:</td><td>99</td>\nconst UNIT_DATA = [];"
            .into(),
    );
    f.timing_report.borrow_mut().clone_from(&Some(
        "<td>Fresh units:</td><td>1</td><td>Dirty units:</td><td>2</td>\nconst UNIT_DATA = [];"
            .into(),
    ));
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert!(
        gate_log(&f).contains(" compiled=6 fresh=3 "),
        "{}",
        gate_log(&f)
    );
}

/// The base trial takes the release's tools even when the branch trial built from its tree:
/// the base touches nothing, and only the branch's build is paid for.
#[test_id(tsycovv)]
#[test]
fn the_base_trial_uses_the_releases_tools_when_the_branch_built_its_own() {
    let f = release_fake();
    touch(&f, &["spira-lint/src/main.rs"]);
    let meta = f.metadata.borrow()[MERGE_SHA].clone();
    f.metadata.borrow_mut().insert(BASE.into(), meta);
    f.runs.borrow_mut().insert(
        MERGE_SHA.into(),
        (1, "spira-lint: payload-argv-lint: violation at x:1".into()),
    );
    assert_eq!(f.run(), FAIL, "{}", f.stderr());
    let builds = f
        .cmds
        .borrow()
        .iter()
        .filter(|c| c.starts_with("cargo build"))
        .count();
    assert_eq!(builds, 1, "{:?}", f.cmds.borrow());
    let n = f.ran.borrow().len();
    assert!(n >= 2, "branch and base steps both ran");
    assert_eq!(
        f.env_of(0, "SPIRA_LINT_BIN"),
        format!("{GATE_TREE}/target/tree-tools/{}/spira-lint", want())
    );
    assert_eq!(f.env_of(n - 1, "SPIRA_LINT_BIN"), "rel/bin/spira-lint");
    assert!(
        gate_log(&f).contains(" tools=spira-lint:tree(spira-lint/src/main.rs) "),
        "{}",
        gate_log(&f)
    );
}

/// A release without a tool the steps name is a harness fault naming the tool, never a build.
#[test_id(t17kavs)]
#[test]
fn a_release_lacking_a_named_tool_is_a_fault_naming_it_not_a_silent_build() {
    let f = release_fake();
    f.files
        .borrow_mut()
        .remove(&PathBuf::from("rel/bin/spira-lint"));
    touch(&f, &["gate/src/engine.rs"]);
    assert_ne!(f.run(), PASS);
    assert!(!built(&f), "{:?}", f.cmds.borrow());
    let out = format!("{}{}", f.stderr(), f.verdict_line());
    assert!(
        out.contains("lacks spira-lint") && out.contains("tools-unattributed"),
        "{out}"
    );
}

/// Tools whose closure cannot be read are built from the tree: the choice fails closed.
#[test_id(t0qj4qw)]
#[test]
fn a_closure_that_cannot_be_read_builds_from_the_tree() {
    let f = release_fake();
    f.metadata
        .borrow_mut()
        .insert(MERGE_SHA.into(), Err("no cargo".into()));
    touch(&f, &["gate/src/engine.rs"]);
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert!(built(&f));
}

/// The closure a tool is built from follows normal and build dependencies transitively and
/// leaves dev dependencies and unrelated members out; a path is touched when it is inside a
/// closure directory or is a workspace-wide build input.
#[test_id(ty2a5r0)]
#[test]
fn the_tools_closure_follows_build_dependencies_and_not_dev_ones() {
    use crate::toolkey::{closure, first_touched};
    let m = |n: &str, build: &[&str], dev: &[&str]| crate::compose::Member {
        name: n.into(),
        dir: n.into(),
        deps: build.iter().chain(dev).map(|d| d.to_string()).collect(),
        build_deps: build.iter().map(|d| d.to_string()).collect(),
        targets: Default::default(),
        test_bins: vec![],
        reads: vec![],
        bins: vec![],
        tested_bins: vec![],
        test_wrapper: false,
        integration: false,
    };
    let ms = [
        m("lint", &["config"], &["testkit"]),
        m("config", &["leaf"], &[]),
        m("leaf", &[], &[]),
        m("testkit", &[], &[]),
        m("gate", &["config"], &[]),
    ];
    let c = closure(&ms, &["lint".into()]).unwrap();
    let dirs: Vec<String> = c.iter().map(|m| m.dir.clone()).collect();
    assert_eq!(dirs, ["lint", "config", "leaf"]);
    let compiled: Vec<_> = dirs
        .iter()
        .map(|d| crate::toolkey::Compiled::whole(d))
        .collect();
    let touched = |p: &str| first_touched(&[p.to_string()], &compiled, &[]).is_some();
    assert!(
        touched("leaf/src/lib.rs")
            && touched("Cargo.lock")
            && touched(".cargo/config.toml")
            && touched("rust-toolchain")
    );
    assert!(
        !touched("testkit/src/lib.rs")
            && !touched("gate/src/main.rs")
            && !touched("leafy/src/lib.rs")
            && !touched("spira/a.sh")
    );
    assert!(closure(&ms, &["nope".into()])
        .unwrap_err()
        .contains("nope is not a workspace member"));
}

/// The four tools of this repository's `gate.steps`: spira-lint and lifecycle-guard are built
/// from neither runtime nor each other; gate and testenv are built from runtime.
fn four_tools_fake(released: &[&str]) -> Fake {
    let steps = "bin SPIRA_LINT_BIN spira-lint\nbin SPIRA_TESTENV_BIN testenv\nbin SPIRA_GUARD_BIN lifecycle-guard\nbin SPIRA_FIXTURE_BIN gate\nstep bash spira/a-fence.sh\nstep \"$SPIRA_LINT_BIN\" --only payload-argv-lint\n";
    let f = tree_owned(Some(steps), Some(steps));
    f.metadata.borrow_mut().insert(
        MERGE_SHA.into(),
        Ok(metadata_json(&[
            ("spira-lint", &["spira-config"]),
            ("spira-config", &[]),
            ("lifecycle-guard", &[]),
            ("testenv", &["runtime", "spira-config"]),
            ("gate", &["runtime", "spira-config"]),
            ("runtime", &[]),
            ("testkit", &[]),
        ])),
    );
    for tool in released {
        f.files
            .borrow_mut()
            .insert(PathBuf::from(format!("rel/bin/{tool}")), "#!release".into());
    }
    f
}

const FOUR_TOOLS: [&str; 4] = ["spira-lint", "testenv", "lifecycle-guard", "gate"];

fn tree_tool(tool: &str) -> String {
    format!("{GATE_TREE}/target/tree-tools/{}/{tool}", want())
}

fn tools_builds(f: &Fake) -> Vec<String> {
    f.cmds
        .borrow()
        .iter()
        .filter(|c| c.contains("cargo build"))
        .cloned()
        .collect()
}

/// A change to a crate only gate and testenv are built from rebuilds those two; spira-lint and
/// lifecycle-guard stay the release's.
#[test_id(t9pg5vm)]
#[test]
fn a_change_outside_a_tools_own_source_leaves_that_tool_the_releases() {
    let f = four_tools_fake(&FOUR_TOOLS);
    touch(&f, &["runtime/src/x.rs"]);
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert_eq!(f.env_of(0, "SPIRA_LINT_BIN"), "rel/bin/spira-lint");
    assert_eq!(f.env_of(0, "SPIRA_GUARD_BIN"), "rel/bin/lifecycle-guard");
    assert_eq!(f.env_of(0, "SPIRA_TESTENV_BIN"), tree_tool("testenv"));
    assert_eq!(f.env_of(0, "SPIRA_FIXTURE_BIN"), tree_tool("gate"));
    let builds = tools_builds(&f);
    assert_eq!(builds.len(), 1, "{builds:?}");
    assert!(
        builds[0].contains(" -p testenv -p gate && "),
        "only the tree's tools are built: {builds:?}"
    );
    assert!(!builds[0].contains("spira-lint") && !builds[0].contains("lifecycle-guard"));
    let log = gate_log(&f);
    assert!(
        log.contains(" tools=spira-lint:release,testenv:tree(runtime/src/x.rs),lifecycle-guard:release,gate:tree(runtime/src/x.rs) "),
        "{log}"
    );
    assert!(
        f.stderr()
            .contains("gate: tool spira-lint is the active release's (rel/bin/spira-lint)"),
        "{}",
        f.stderr()
    );
    assert!(
        f.stderr()
            .contains("gate: tool gate built from the tree (runtime/src/x.rs is in its source)"),
        "{}",
        f.stderr()
    );
}

/// A branch that changes a spira-lint rule is judged by its own spira-lint, and only that tool
/// is built from its tree.
#[test_id(thzad10)]
#[test]
fn a_change_to_spira_lints_source_builds_spira_lint_alone_from_the_tree() {
    let f = four_tools_fake(&FOUR_TOOLS);
    touch(&f, &["spira-lint/src/rules/x.rs"]);
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert_eq!(f.env_of(1, "SPIRA_LINT_BIN"), tree_tool("spira-lint"));
    assert_eq!(f.env_of(1, "SPIRA_GUARD_BIN"), "rel/bin/lifecycle-guard");
    assert_eq!(f.env_of(1, "SPIRA_TESTENV_BIN"), "rel/bin/testenv");
    assert_eq!(f.env_of(1, "SPIRA_FIXTURE_BIN"), "rel/bin/gate");
    let builds = tools_builds(&f);
    assert_eq!(builds.len(), 1, "{builds:?}");
    assert!(builds[0].contains(" -p spira-lint && "), "{builds:?}");
    let log = gate_log(&f);
    assert!(
        log.contains(" tools=spira-lint:tree(spira-lint/src/rules/x.rs),testenv:release,lifecycle-guard:release,gate:release "),
        "{log}"
    );
}

/// The tools build is the dev profile, so a tree-built spira-lint is as fast as the release's
/// only when the dev profile optimises spira-lint and every workspace crate it links.
#[test_id(t1rbnj1)]
#[test]
fn a_tree_built_spira_lint_has_every_crate_it_links_optimised_in_the_tools_profile() {
    let f = four_tools_fake(&FOUR_TOOLS);
    touch(&f, &["spira-lint/src/rules/x.rs"]);
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    let builds = tools_builds(&f);
    assert_eq!(builds.len(), 1, "{builds:?}");
    assert!(
        !builds[0].contains("--release") && !builds[0].contains("--profile"),
        "the tools build is the dev profile: {builds:?}"
    );
    let root = spira_config::resolve::checkout_root_for_process().unwrap();
    let read = |dir: &std::path::Path| -> toml::Value {
        std::fs::read_to_string(dir.join("Cargo.toml"))
            .unwrap()
            .parse()
            .unwrap()
    };
    let dev = read(&root)["profile"]["dev"].clone();
    let mut todo = vec![root.join("spira-lint")];
    let mut seen = std::collections::BTreeSet::new();
    let mut unoptimised = Vec::new();
    while let Some(dir) = todo.pop() {
        let manifest = read(&dir);
        let name = manifest["package"]["name"].as_str().unwrap().to_string();
        if !seen.insert(name.clone()) {
            continue;
        }
        let level = dev["package"]
            .get(&name)
            .and_then(|p| p.get("opt-level"))
            .and_then(|l| l.as_integer());
        if level.unwrap_or(0) < 2 {
            unoptimised.push(name);
        }
        for dep in ["dependencies", "build-dependencies"] {
            for spec in manifest
                .get(dep)
                .and_then(|d| d.as_table())
                .into_iter()
                .flatten()
            {
                if let Some(path) = spec.1.get("path").and_then(|p| p.as_str()) {
                    todo.push(dir.join(path));
                }
            }
        }
    }
    assert!(
        unoptimised.is_empty(),
        "spira-lint links these at the dev profile's opt-level 0; add [profile.dev.package.<name>] opt-level = 2: {unoptimised:?}"
    );
}

/// The four tools with `deciders` reached through runtime and `testkit` through spira-lint.
fn deep_tools_fake() -> Fake {
    let f = four_tools_fake(&FOUR_TOOLS);
    f.metadata.borrow_mut().insert(
        MERGE_SHA.into(),
        Ok(metadata_json(&[
            ("spira-lint", &["spira-config", "testkit"]),
            ("spira-config", &[]),
            ("lifecycle-guard", &[]),
            ("testenv", &["runtime", "spira-config"]),
            ("gate", &["runtime", "spira-config"]),
            ("runtime", &["deciders"]),
            ("deciders", &[]),
            ("testkit", &[]),
        ])),
    );
    f
}

#[test_id(tu6cn2k)]
#[test]
fn a_readme_only_branch_leaves_every_tool_the_releases_and_builds_none() {
    let f = deep_tools_fake();
    touch(
        &f,
        &["deciders/fleet/README.md", "deciders/claim-count/task.toml"],
    );
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert!(!built(&f), "{:?}", f.cmds.borrow());
    let log = gate_log(&f);
    assert!(
        log.contains(
            " tools=spira-lint:release,testenv:release,lifecycle-guard:release,gate:release "
        ) && !log.contains("tools:"),
        "{log}"
    );
}

#[test_id(tp8fx3m)]
#[test]
fn a_dependencys_integration_test_file_leaves_spira_lint_the_releases() {
    let f = deep_tools_fake();
    touch(&f, &["testkit/tests/support/lc_store.rs"]);
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert!(
        gate_log(&f).contains(" tools=spira-lint:release,"),
        "{}",
        gate_log(&f)
    );
}

#[test_id(tq4wd9r)]
#[test]
fn a_change_under_the_gates_own_src_builds_gate_from_the_tree() {
    let f = deep_tools_fake();
    touch(&f, &["gate/src/engine.rs"]);
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert!(
        gate_log(&f).contains(" tools=spira-lint:release,testenv:release,lifecycle-guard:release,gate:tree(gate/src/engine.rs) "),
        "{}",
        gate_log(&f)
    );
}

/// In a unit trial the tools phase's bins build adds only the tree-built tools to the selection.
#[test_id(t6zvyy9)]
#[test]
fn a_unit_trials_tools_phase_adds_only_the_tree_built_tools_to_its_bins_build() {
    let f = four_tools_fake(&FOUR_TOOLS);
    *f.mode.borrow_mut() = Ok(GateMode::Unit);
    touch(&f, &["spira-lint/src/rules/x.rs"]);
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    let cmds = f.cmds.borrow().clone();
    let build = first_unit_build(&cmds);
    assert_eq!(
        build,
        &crate::compose::unit_build_commands(
            &["spira-lint".into()],
            &[],
            &["spira-lint".into()],
            8
        )[0],
        "{cmds:?}"
    );
    assert!(build.ends_with(" -p spira-lint --bins"), "{build}");
    for release in ["testenv", "lifecycle-guard", "gate"] {
        assert!(!build.contains(&format!("-p {release} ")), "{build}");
    }
    assert_eq!(without_tool_proofs(&cmds[0]), build, "{cmds:?}");
}

/// A release tool absent from the release is a harness fault naming it; nothing is built in its
/// place.
#[test_id(t0ga9wh)]
#[test]
fn a_release_lacking_one_of_several_tools_refuses_naming_it_and_builds_nothing() {
    let f = four_tools_fake(&["spira-lint", "testenv", "gate"]);
    touch(&f, &["spira/a-fence.sh"]);
    assert_eq!(f.run(), NOVERDICT, "{}", f.stderr());
    assert!(!built(&f), "{:?}", f.cmds.borrow());
    let l = f.verdict_line();
    assert!(l.contains("reason=tools-unattributed"), "{l}");
    let out = format!("{}{l}", f.stderr());
    assert!(
        out.contains("rel/bin lacks lifecycle-guard"),
        "the tool and the directory are named: {out}"
    );
}

/// A release tool present but not executable is refused the same way.
#[test_id(tj4sjpf)]
#[test]
fn a_release_tool_that_is_not_executable_refuses_naming_it_and_builds_nothing() {
    let f = four_tools_fake(&FOUR_TOOLS);
    f.not_exec
        .borrow_mut()
        .insert(PathBuf::from("rel/bin/lifecycle-guard"));
    touch(&f, &["spira/a-fence.sh"]);
    assert_eq!(f.run(), NOVERDICT, "{}", f.stderr());
    assert!(!built(&f), "{:?}", f.cmds.borrow());
    let l = f.verdict_line();
    assert!(l.contains("reason=tools-unattributed"), "{l}");
    let out = format!("{}{l}", f.stderr());
    assert!(
        out.contains("rel/bin lacks lifecycle-guard (absent or not executable)"),
        "{out}"
    );
}

/// A Cargo.lock with an `external` entry for each version given, and `members` (name, deps).
fn lockfile(members: &[(&str, &[&str])], external: &[(&str, &str)]) -> Vec<u8> {
    let mut s = String::from("version = 4\n");
    for (n, deps) in members {
        let d: Vec<String> = deps.iter().map(|d| format!("\"{d}\"")).collect();
        s += &format!(
            "\n[[package]]\nname = \"{n}\"\nversion = \"0.1.0\"\ndependencies = [{}]\n",
            d.join(", ")
        );
    }
    for (n, v) in external {
        s += &format!("\n[[package]]\nname = \"{n}\"\nversion = \"{v}\"\nsource = \"registry+https://example.invalid\"\n");
    }
    s.into_bytes()
}

fn locks(f: &Fake, base: Vec<u8>, merged: Vec<u8>) {
    let mut b = f.blobs.borrow_mut();
    b.insert(format!("{BASE}:Cargo.lock"), base);
    b.insert(format!("{MERGE_SHA}:Cargo.lock"), merged);
}

const LOCK_MEMBERS: [(&str, &[&str]); 6] = [
    ("spira-lint", &["spira-config", "regex"]),
    ("spira-config", &["toml"]),
    ("lifecycle-guard", &["tree-sitter"]),
    ("testenv", &["runtime", "spira-config"]),
    ("gate", &["runtime", "spira-config", "testkit"]),
    ("runtime", &["tokio"]),
];

/// A branch that adds a crate, and moves a dev dependency's lock entry, changes Cargo.lock only
/// in entries no tool's build resolves: every tool stays the release's.
#[test_id(ttyklxm)]
#[test]
fn a_lockfile_change_outside_every_tools_entries_leaves_the_releases_tools() {
    let f = four_tools_fake(&FOUR_TOOLS);
    touch(
        &f,
        &["newcrate/src/lib.rs", "Cargo.lock", "newcrate/Cargo.toml"],
    );
    let ext = [
        ("regex", "1.0.0"),
        ("toml", "0.8.0"),
        ("tree-sitter", "0.20.0"),
        ("tokio", "1.0.0"),
    ];
    let mut added: Vec<(&str, &[&str])> = LOCK_MEMBERS.to_vec();
    added.push(("newcrate", &["serde"]));
    added.push(("testkit", &["tempfile"]));
    let mut added_ext = ext.to_vec();
    added_ext.extend([("serde", "1.0.0"), ("tempfile", "3.1.0")]);
    let mut before: Vec<(&str, &[&str])> = LOCK_MEMBERS.to_vec();
    before.push(("testkit", &["tempfile"]));
    let mut before_ext = ext.to_vec();
    before_ext.push(("tempfile", "3.0.0"));
    locks(
        &f,
        lockfile(&before, &before_ext),
        lockfile(&added, &added_ext),
    );
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert!(!built(&f), "{:?}", f.cmds.borrow());
    let log = gate_log(&f);
    assert!(
        log.contains(
            " tools=spira-lint:release,testenv:release,lifecycle-guard:release,gate:release "
        ),
        "{log}"
    );
}

/// A Cargo.lock change to an entry one tool resolves builds that tool from the tree, and only it.
#[test_id(te4ia72)]
#[test]
fn a_lockfile_change_to_a_tools_own_entries_builds_that_tool_from_the_tree() {
    let f = four_tools_fake(&FOUR_TOOLS);
    touch(&f, &["Cargo.lock"]);
    let ext = |tree_sitter| {
        [
            ("regex", "1.0.0"),
            ("toml", "0.8.0"),
            ("tree-sitter", tree_sitter),
            ("tokio", "1.0.0"),
        ]
    };
    locks(
        &f,
        lockfile(&LOCK_MEMBERS, &ext("0.20.0")),
        lockfile(&LOCK_MEMBERS, &ext("0.21.0")),
    );
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    let log = gate_log(&f);
    assert!(
        log.contains(" tools=spira-lint:release,testenv:release,lifecycle-guard:tree(Cargo.lock),gate:release "),
        "{log}"
    );
}

/// A Cargo.lock that cannot be read on one side builds every tool from the tree, and the record
/// says it was unreadable, not changed.
#[test_id(t5abh92)]
#[test]
fn an_unreadable_lockfile_builds_the_tools_from_the_tree_naming_it_unreadable() {
    let f = four_tools_fake(&FOUR_TOOLS);
    touch(&f, &["Cargo.lock"]);
    f.blobs.borrow_mut().insert(
        format!("{MERGE_SHA}:Cargo.lock"),
        lockfile(&LOCK_MEMBERS, &[]),
    );
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    let log = gate_log(&f);
    assert!(
        log.contains(" tools=spira-lint:tree(Cargo.lock-unreadable),testenv:tree(Cargo.lock-unreadable),lifecycle-guard:tree(Cargo.lock-unreadable),gate:tree(Cargo.lock-unreadable) "),
        "{log}"
    );
    assert!(
        f.stderr()
            .contains(&format!("gate: cannot read Cargo.lock at {BASE}")),
        "{}",
        f.stderr()
    );
}

const BASE_F_S1: &str = "gate-step RED rc=1 :: fence-f\n  test-s1.sh RED rc=1 after 3s";

#[test_id(t850zrg)]
#[test]
fn a_branch_green_but_for_the_bases_reds_passes_with_them_inherited() {
    let f = Fake::new();
    f.runs.borrow_mut().insert(
        MERGE_SHA.into(),
        (
            1,
            "gate-step RED rc=1 :: fence-f\n  test-s1.sh RED rc=1 after 3s\n  test-s9.sh ok".into(),
        ),
    );
    f.runs
        .borrow_mut()
        .insert(BASE.into(), (1, BASE_F_S1.into()));
    assert_eq!(f.run(), PASS);
    let e = f.stderr();
    assert!(e.contains("inherited, not judged (red on local/main too, so not this branch's): test-s1.sh fence-f"), "{e}");
}

#[test_id(tjbo95h)]
#[test]
fn a_branch_that_adds_a_suite_red_and_a_fence_red_is_held_for_those_only() {
    let f = Fake::new();
    f.runs.borrow_mut().insert(
        MERGE_SHA.into(),
        (1, "gate-step RED rc=1 :: fence-f\ngate-step RED rc=1 :: fence-g\n  test-s1.sh RED rc=1\n  test-s2.sh RED rc=1".into()),
    );
    f.runs
        .borrow_mut()
        .insert(BASE.into(), (1, BASE_F_S1.into()));
    assert_eq!(f.run(), FAIL);
    let e = f.stderr();
    assert!(
        e.contains("red on this branch and not on local/main: test-s2.sh fence-g"),
        "{e}"
    );
    assert!(
        e.contains("inherited, not judged (red on local/main too): test-s1.sh fence-f"),
        "{e}"
    );
}

mod machine_events {
    use super::*;
    use crate::machine::GateState::{self, *};

    fn states(f: &Fake) -> Vec<GateState> {
        f.machine
            .borrow()
            .last()
            .map(|r| r.events.iter().map(|e| e.to).collect())
            .unwrap_or_default()
    }

    fn last_reason(f: &Fake) -> String {
        f.machine
            .borrow()
            .last()
            .and_then(|r| r.events.last().map(|e| e.reason.clone()))
            .unwrap_or_default()
    }

    #[test_id(tnhsz6d)]
    #[test]
    fn a_trial_is_recorded_from_queued_to_its_verdict() {
        let f = Fake::new();
        assert_eq!(f.run(), 0, "{}", f.stderr());
        assert_eq!(states(&f), vec![Queued, Admitted, Rebased, Trial, Verdict]);
        assert!(
            last_reason(&f).starts_with("PASS pass"),
            "{}",
            last_reason(&f)
        );
    }

    #[test_id(tkdq0ii)]
    #[test]
    fn a_branch_that_does_not_merge_ends_at_its_verdict_from_queued() {
        let f = Fake::new();
        *f.merge.borrow_mut() = Merge::Conflict(vec!["a".into()]);
        *f.resolve.borrow_mut() = Ok(Outcome::Unresolved(vec![ConflictFile {
            path: "x".into(),
            reason: "r".into(),
            quoted: "q".into(),
        }]));
        assert_eq!(f.run(), 1);
        assert_eq!(states(&f), vec![Queued, Verdict]);
        assert!(
            last_reason(&f).starts_with("FAIL no-rebase"),
            "{}",
            last_reason(&f)
        );
    }

    #[test_id(tccr54o)]
    #[test]
    fn a_record_that_cannot_be_written_refuses_the_run() {
        let f = Fake::new();
        *f.machine_err.borrow_mut() = Some("disk full".into());
        assert_eq!(f.run(), 75);
        assert!(
            f.verdict_line().contains("reason=machine-fault"),
            "{}",
            f.verdict_line()
        );
        assert!(f.ran.borrow().is_empty(), "nothing ran");
    }

    #[test_id(tckkqr3)]
    #[test]
    fn a_cancel_requested_while_the_run_is_live_ends_it_cancelled() {
        let f = Fake::new();
        f.cancel_at.set(Some(2));
        assert_eq!(f.run(), 75, "{}", f.stderr());
        assert!(
            f.verdict_line().contains("reason=cancelled"),
            "{}",
            f.verdict_line()
        );
        assert_eq!(states(&f), vec![Queued, Admitted, Verdict]);
        assert!(
            last_reason(&f).starts_with("NO_VERDICT cancelled"),
            "{}",
            last_reason(&f)
        );
    }

    #[test_id(t5qsy11)]
    #[test]
    fn a_run_cancelled_for_a_host_round_records_nothing_in_the_lifecycle() {
        for (host_round, reason, recorded) in [(true, "host-round", 0), (false, "cancelled", 1)] {
            let f = Fake::new();
            f.put_var("SPIRA_GATE_BEAD", "sp-a");
            f.cancel_at.set(Some(2));
            f.cancel_for_host_round.set(host_round);
            assert_eq!(f.run(), 75, "{}", f.stderr());
            assert!(
                f.verdict_line().contains(&format!("reason={reason}")),
                "{}",
                f.verdict_line()
            );
            assert_eq!(super::certified(&f, "infra"), recorded, "{reason}");
        }
    }

    #[test_id(t3u5djp)]
    #[test]
    fn a_host_round_cancel_that_stops_a_waiting_run_is_not_read_as_died_or_charged() {
        let f = Fake::new();
        f.put_var("SPIRA_GATE_BEAD", "sp-a");
        f.signal.set(true);
        f.cancel_at.set(Some(4));
        f.cancel_for_host_round.set(true);
        assert_eq!(f.run(), 75);
        assert!(
            f.verdict_line().contains("reason=host-round"),
            "{}",
            f.verdict_line()
        );
        assert_eq!(super::certified(&f, "infra"), 0);
    }

    #[test_id(tj3mk9n)]
    #[test]
    fn a_cancel_that_stops_a_waiting_run_reads_as_cancelled_not_died() {
        let f = Fake::new();
        f.signal.set(true);
        f.cancel_at.set(Some(4));
        assert_eq!(f.run(), 75);
        assert!(
            f.verdict_line().contains("reason=cancelled"),
            "{}",
            f.verdict_line()
        );
    }
}

// ------------------------------------------------- family J: what the verdict suites held

#[test_id(t8nwoi7)]
#[test]
fn a_timeout_names_its_budget_and_command_and_is_not_cached() {
    let f = Fake::new();
    f.put_var("SPIRA_GATE_TIMEOUT", "10");
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (124, String::new()));
    assert_eq!(f.run(), NOVERDICT);
    let e = f.stderr();
    assert!(
        e.contains("killed at 10s") && e.contains("gate: command: bash spira/fence.sh"),
        "{e}"
    );
    assert!(
        f.verdict_line()
            .contains("VERDICT=NO_VERDICT reason=timeout"),
        "{}",
        f.verdict_line()
    );
    assert!(f.written.borrow().is_empty(), "{:?}", f.written.borrow());
}

#[test_id(tckpv96)]
#[test]
fn a_harness_fault_is_never_cached_or_charged_to_the_base() {
    let f = Fake::new();
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (75, String::new()));
    assert_eq!(f.run(), NOVERDICT);
    assert!(f.verdict_line().contains("reason=harness-fault"));
    assert!(!f.stderr().contains("BASE_FAIL") && !f.verdict_line().contains("branch-red"));
    assert!(f.written.borrow().is_empty() && f.ran.borrow().len() == 1);
}

#[test_id(tuzt0qr)]
#[test]
fn a_container_death_found_only_at_the_deadline_keeps_its_real_cause() {
    let f = Fake::new();
    f.runs.borrow_mut().insert(
        MERGE_SHA.into(),
        (
            124,
            "batch: harness fault — container died mid-batch (ExitCode=137 OOMKilled=false)".into(),
        ),
    );
    assert_eq!(f.run(), NOVERDICT);
    let line = f.verdict_line();
    assert!(
        line.contains("reason=harness-fault") && !line.contains("reason=timeout"),
        "{line}"
    );
    assert!(
        f.stderr().contains("ExitCode=137 OOMKilled=false"),
        "{}",
        f.stderr()
    );
    assert!(f.written.borrow().is_empty());
}

#[test_id(t6i8595)]
#[test]
fn both_trials_see_the_same_env_contract() {
    let f = Fake::new();
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, "lint said no".into()));
    f.runs
        .borrow_mut()
        .insert(BASE.into(), (1, "lint said no".into()));
    f.run();
    assert_eq!(f.ran.borrow().len(), 2, "branch trial and base trial");
    for i in 0..2 {
        assert_eq!(f.env_of(i, "SPIRA_GATE_SELECT_HEAD"), BR, "trial {i}");
        assert_eq!(f.env_of(i, "SPIRA_GATE_BASE"), BASE, "trial {i}");
        assert_eq!(f.env_of(i, "SPIRA_GATE_BUDGET"), "300", "trial {i}");
        assert_eq!(f.env_of(i, "SPIRA_RUN"), RUN, "trial {i}");
        assert!(
            !f.ran.borrow()[i]
                .iter()
                .any(|(k, _)| k == "SPIRA_GATE_HOST_CORES"),
            "trial {i}: the retired host-cores export is back"
        );
    }
}

fn tmp_for(f: &Fake) -> String {
    let t = f.env_of(0, "TMPDIR");
    assert!(
        t.starts_with(&format!("{RUN}/worktree/.gate.")) && t.ends_with(".tmp"),
        "TMPDIR is <RUN>/worktree/.gate.<repo>.<key>.tmp, got {t:?}"
    );
    t
}

#[test_id(t5uhj97)]
#[test]
fn every_trial_gets_a_per_tree_tmpdir_on_the_run_disk() {
    let f = Fake::new();
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, "lint said no".into()));
    f.runs
        .borrow_mut()
        .insert(BASE.into(), (1, "lint said no".into()));
    f.run();
    assert_eq!(f.ran.borrow().len(), 2);
    let t = tmp_for(&f);
    assert_eq!(f.env_of(1, "TMPDIR"), t);
}

#[test_id(tr9y3be)]
#[test]
fn a_finished_trial_leaves_no_tmpdir_pass_or_red() {
    for red in [false, true] {
        let f = Fake::new();
        if red {
            f.runs
                .borrow_mut()
                .insert(MERGE_SHA.into(), (1, "lint said no".into()));
        }
        f.run();
        let t = PathBuf::from(tmp_for(&f));
        assert!(
            !f.live_dirs.borrow().contains(&t),
            "red={red}: {t:?} left behind"
        );
        assert!(
            f.removed_dirs.borrow().contains(&t),
            "red={red}: never removed"
        );
    }
}

#[test_id(tu3lld8)]
#[test]
fn a_stale_tmpdir_is_emptied_before_the_gate_command_runs() {
    let learn = Fake::new();
    learn.run();
    let t = PathBuf::from(tmp_for(&learn));
    let f = Fake::new();
    f.files
        .borrow_mut()
        .insert(t.join("libduckdb/duckdb.h"), "stale".into());
    f.run();
    assert_eq!(
        f.reset_cleared.get(),
        1,
        "the stale file was emptied at trial start"
    );
    assert_eq!(
        f.reset_log.borrow().first(),
        Some(&t),
        "reset before any command ran"
    );
}

#[test_id(tmotvvd)]
#[test]
fn a_tmpdir_that_cannot_be_reset_is_a_noverdict_naming_the_path_and_runs_nothing() {
    let f = Fake::new();
    f.reset_fails.set(true);
    f.run();
    assert!(f.ran.borrow().is_empty(), "no gate command may run");
    let err = f.err.borrow().join("\n");
    assert!(err.contains(".tmp") && err.contains("read-only"), "{err}");
    assert!(
        err.contains("VERDICT=NO_VERDICT reason=tmpdir-unusable"),
        "{err}"
    );
    assert!(
        f.live_dirs.borrow().is_empty(),
        "nothing left behind: {err}"
    );
}

#[test_id(ta78tpg)]
#[test]
fn a_red_keeps_its_early_diagnostic_whole_and_a_pass_prints_none_of_it() {
    let noisy = format!(
        "DIAG: kept\n{}",
        (1..=25)
            .map(|i| format!("suite-{i}.sh ok\n"))
            .collect::<String>()
    );
    let f = Fake::new();
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, noisy.clone()));
    f.runs.borrow_mut().insert(BASE.into(), (0, String::new()));
    assert_eq!(f.run(), FAIL);
    assert!(f.stderr().contains("DIAG: kept"), "{}", f.stderr());
    let f = Fake::new();
    f.runs.borrow_mut().insert(MERGE_SHA.into(), (0, noisy));
    assert_eq!(f.run(), PASS);
    assert!(!f.stderr().contains("DIAG: kept"), "{}", f.stderr());
}

#[test_id(twyn39j)]
#[test]
fn an_inherited_red_carries_the_bases_own_output() {
    let f = Fake::new();
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, red("test-shared.sh")));
    f.runs.borrow_mut().insert(
        BASE.into(),
        (1, format!("{}\nBASE-ONLY-EVIDENCE", red("test-shared.sh"))),
    );
    assert_eq!(f.run(), PASS);
    let e = f.stderr();
    assert!(
        e.contains("inherited, not judged") && e.contains("BASE-ONLY-EVIDENCE"),
        "{e}"
    );
    assert!(!f.verdict_line().contains("base-red"));
}

#[test_id(tdm1gbi)]
#[test]
fn a_base_with_reds_and_timeouts_inherits_the_shared_red() {
    let both = format!(
        "{}\n  test-slow.sh                     TIMEOUT after 600s",
        red("test-real.sh")
    );
    let f = Fake::new();
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, both.clone()));
    f.runs.borrow_mut().insert(BASE.into(), (1, both));
    assert_eq!(f.run(), PASS);
    assert!(f.stderr().contains("inherited, not judged") && f.stderr().contains("test-real.sh"));
}

#[test_id(tnl1a2n)]
#[test]
fn an_unnamed_red_on_both_trials_is_the_bases_with_no_suite() {
    let f = Fake::new();
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, "lint said no".into()));
    f.runs
        .borrow_mut()
        .insert(BASE.into(), (1, "lint said no".into()));
    f.run();
    let line = f.verdict_line();
    assert!(
        line.contains("reason=base-red") && line.ends_with("suite=-"),
        "{line}"
    );
}

#[test_id(tenhvdi)]
#[test]
fn a_base_trial_that_reports_a_harness_fault_is_no_verdict_not_base_fail() {
    let f = Fake::new();
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, "lint said no".into()));
    f.runs.borrow_mut().insert(BASE.into(), (75, String::new()));
    assert_eq!(f.run(), NOVERDICT);
    assert!(
        !f.verdict_line().contains("BASE_FAIL") && !f.verdict_line().contains("base-red"),
        "{}",
        f.verdict_line()
    );
}

// ------------------------------------------------- gate_mode = fences (fences and build only)

/// The repository's own checked-in definition: what production runs.
fn checked_in_steps() -> String {
    std::fs::read_to_string(
        spira_config::resolve::checkout_root_for_process()
            .unwrap()
            .join("gate.steps"),
    )
    .unwrap()
}

/// A fences-mode fake on the checked-in definition, certifying bead sp-a (suites off and a
/// bead: the case where every other mode still selects the covering suites).
fn fences_fake(paths: &[&str]) -> Fake {
    let steps = checked_in_steps();
    let f = tree_owned(Some(&steps), Some(&steps));
    f.prints("$SPIRA_GUARD_BIN", &["lifecycle-guard"]);
    f.prints("spira/build-fence.sh", &["build-fence"]);
    f.prints("$SPIRA_FIXTURE_BIN", &["fixture-config", "spawn-tally"]);
    f.prints("spira/round-image-preflight.sh", &["round-image-preflight"]);
    f.prints("spira/testenv-image.sh", &["testenv-image"]);
    f.prints("spira/grafana-load.sh", &["grafana-load"]);
    f.prints("spira/metrics-ready.sh", &["metrics-ready"]);
    f.prints("spira/ci-spill-guard.sh", &["ci-spill-guard"]);
    f.prints("spira/workflow-syntax.sh", &["workflow-syntax"]);
    f.prints("spira/release-files.sh", &["release-files"]);
    f.prints("spira/boundary.sh", &["boundary"]);
    f.prints("$SPIRA_SOP_BIN", &["alert-runbooks"]);
    *f.mode.borrow_mut() = Ok(GateMode::Fences);
    *f.touched.borrow_mut() = Ok(paths
        .iter()
        .map(|p| Changed {
            path: p.to_string(),
            exec: false,
        })
        .collect());
    f.put_var("SPIRA_GATE_BEAD", "sp-a");
    f
}

fn image_record(f: &Fake, record: &crate::testenv_image::Record) {
    f.files.borrow_mut().insert(
        PathBuf::from(format!("{RUN}/gate-image/{MERGE_SHA}.json")),
        serde_json::to_string(record).unwrap(),
    );
}

const DOCTOR_RED: &str = "STEP 7/9: RUN doctor-check\n26 ok, 3 waived, 1 FAIL\nFAIL docker — not found on PATH and not waived (add to waivers with a reason)\ndoctor-check: image build FAILED";

#[test_id(taobara)]
#[test]
fn a_tree_whose_testenv_image_does_not_build_is_the_gates_red_image_build_with_its_step() {
    let f = fences_fake(&["flake.lock"]);
    image_record(
        &f,
        &crate::testenv_image::Record::Red {
            evidence: DOCTOR_RED.into(),
        },
    );
    assert_eq!(f.run(), FAIL, "{}", f.stderr());
    let said = f.stderr();
    assert!(said.contains("reason=image-build"), "{said}");
    assert!(said.contains("STEP 7/9: RUN doctor-check"), "{said}");
    assert!(said.contains("FAIL docker — not found on PATH"), "{said}");
}

#[test_id(t8haf1p)]
#[test]
fn an_image_build_still_running_when_the_tests_end_leaves_a_pass_naming_the_batcher() {
    let f = fences_fake(&["flake.lock"]);
    image_record(
        &f,
        &crate::testenv_image::Record::Building {
            image: String::new(),
        },
    );
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert!(f.stderr().contains("left to the batcher"), "{}", f.stderr());
}

#[test_id(th341hl)]
#[test]
fn an_image_build_the_host_could_not_run_is_no_verdict_never_a_red() {
    let f = fences_fake(&["flake.lock"]);
    image_record(
        &f,
        &crate::testenv_image::Record::Fault {
            cause: "the host is out of disk space for the image build".into(),
        },
    );
    assert_eq!(f.run(), NOVERDICT, "{}", f.stderr());
    assert!(!f.stderr().contains("reason=image-build"), "{}", f.stderr());
    assert!(f.stderr().contains("out of disk space"), "{}", f.stderr());
}

#[test_id(twffkek)]
#[test]
fn a_step_that_could_not_reach_the_backend_is_no_verdict_naming_it() {
    let f = fences_fake(&["flake.lock"]);
    f.runs.borrow_mut().insert(
        MERGE_SHA.into(),
        (
            75,
            "testenv-image: could not run: testenv: the docker container backend does not answer"
                .into(),
        ),
    );
    assert_eq!(f.run(), NOVERDICT, "{}", f.stderr());
    let said = f.stderr();
    assert!(said.contains("the testenv-image fence could not run — testenv: the docker container backend does not answer"), "{said}");
    assert!(!said.contains("reason=image-build"), "{said}");
}

#[test_id(tnt20tf)]
#[test]
fn a_built_image_leaves_a_plain_pass() {
    let f = fences_fake(&["flake.lock"]);
    image_record(
        &f,
        &crate::testenv_image::Record::Ready {
            image: String::new(),
        },
    );
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert!(!f.stderr().contains("batcher"), "{}", f.stderr());
}

#[test_id(tl6wvtd)]
#[test]
fn fences_mode_runs_the_fence_tools_the_fences_and_the_build_fence_and_no_test_or_suite() {
    // A workspace input and a script, no crate: nothing here asks for a unit test.
    let f = fences_fake(&["Cargo.lock", "spira/lib.sh"]);
    f.put_var("SPIRA_GATE_BEAD", "");
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    let cmds = f.cmds.borrow().clone();
    assert_eq!(cmds.len(), 2, "the tools phase, then the fences: {cmds:?}");
    // The tools phase builds what the fences read — not the selector, not the suite runner.
    assert!(cmds[0].starts_with("cargo build -j "), "{cmds:?}");
    assert!(
        cmds[0].contains("-p spira-lint") && cmds[0].contains("-p lifecycle-guard"),
        "{}",
        cmds[0]
    );
    assert!(!cmds[0].contains("testenv"), "{}", cmds[0]);
    // The fences: the checked-in definition without its suites step, the build fence kept.
    let want = crate::def::parse(&checked_in_steps())
        .unwrap()
        .fences_only()
        .command();
    assert_eq!(cmds[1], want);
    assert!(cmds[1].contains("bash spira/build-fence.sh"), "{}", cmds[1]);
    assert!(
        cmds[1].contains("\"$SPIRA_LINT_BIN\"") && cmds[1].contains("\"$SPIRA_GUARD_BIN\""),
        "{}",
        cmds[1]
    );
    for gone in ["SPIRA_SELECT_BIN", "SPIRA_TESTENV_BIN", "--suites"] {
        assert!(!cmds[1].contains(gone), "{gone}: {}", cmds[1]);
    }
    assert!(
        !cmds.iter().any(|c| c.contains("cargo nextest run")),
        "no unit test phase: {cmds:?}"
    );
    assert_eq!(
        f.env_of(1, "SPIRA_TESTENV_BIN"),
        "",
        "the suite runner is not built or handed over"
    );
    assert!(
        f.stderr().contains("gate: composition=fences"),
        "{}",
        f.stderr()
    );
    assert!(
        meter(&f).contains(" compose=fences phases=tools:7,fences:7"),
        "{}",
        meter(&f)
    );
}

#[test_id(tr3f12q)]
#[test]
fn fences_mode_a_planted_fence_violation_still_fails_the_gate_and_the_base_runs_the_same_mode() {
    let f = fences_fake(&["docs/x.md"]);
    f.runs.borrow_mut().insert(
        MERGE_SHA.into(),
        (
            1,
            "spira-lint: payload-argv-lint: violation at docs/x.md:1".into(),
        ),
    );
    assert_eq!(f.run(), FAIL, "{}", f.stderr());
    assert!(
        f.verdict_line().contains("reason=branch-red"),
        "{}",
        f.verdict_line()
    );
    let runs = gate_runs(&f);
    let want = crate::def::parse(&checked_in_steps())
        .unwrap()
        .fences_only()
        .command();
    assert_eq!(
        runs,
        [want.clone(), want],
        "the base trial composes fences mode too"
    );
    assert!(!f
        .cmds
        .borrow()
        .iter()
        .any(|c| c.contains("; tools/test-sandbox/runner --around cargo nextest run ")));
}

#[test_id(thpv4e6)]
#[test]
fn fences_mode_a_unit_test_failure_in_a_touched_crate_fails_the_branch_at_the_gate() {
    // Fences mode runs the touched crates' unit tests after the fences: a broken unit test is
    // red here, not in a round 15 minutes and a VM pass later (Ryan 2026-10-29).
    let f = fences_fake(&["gate/src/x.rs"]);
    f.unit_runs.borrow_mut().insert(
        (MERGE_SHA.into(), "test"),
        (
            101,
            "test x ... FAILED\n     Summary [   0.010s] 1 test run: 0 passed, 1 failed, 0 skipped"
                .into(),
        ),
    );
    assert_eq!(f.run(), FAIL, "{}", f.stderr());
    assert!(
        f.cmds
            .borrow()
            .iter()
            .any(|c| c.contains("; tools/test-sandbox/runner --around cargo nextest run ")),
        "the touched crate's tests ran"
    );
    // Control: a branch touching no crate runs no unit tests and passes on the same fixture.
    let d = fences_fake(&["docs/x.md"]);
    d.unit_runs.borrow_mut().insert(
        (MERGE_SHA.into(), "test"),
        (
            101,
            "test x ... FAILED\n     Summary [   0.010s] 1 test run: 0 passed, 1 failed, 0 skipped"
                .into(),
        ),
    );
    assert_eq!(d.run(), PASS, "{}", d.stderr());
    assert!(!d
        .cmds
        .borrow()
        .iter()
        .any(|c| c.contains("cargo nextest run")));
}

#[test_id(t01wy26)]
#[test]
fn a_fences_mode_gate_waits_for_an_admission_slot_like_any_other() {
    let f = Fake::new();
    *f.mode.borrow_mut() = Ok(GateMode::Fences);
    f.admission_free.set(false);
    f.put_var("SPIRA_GATE_LOCK_WAIT", "5");
    assert_eq!(f.run(), NOVERDICT);
    assert!(
        f.verdict_line().contains("reason=admission-timeout"),
        "{}",
        f.verdict_line()
    );
}

// covers: UC-gate-verdict-22
#[test_id(tulg020)]
#[test]
fn every_verdict_is_recorded_with_its_branch_suite_and_tree_and_a_failing_recorder_changes_nothing()
{
    let f = Fake::new();
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, "test-a.sh ok\ntest-b.sh RED".into()));
    assert_eq!(f.run(), FAIL);
    assert_eq!(
        f.yields.borrow()[0],
        [
            RUN,
            "record",
            "spira",
            BR,
            "1",
            "branch-red",
            "tree-of-spira/sp-a",
            "test-b.sh",
            ""
        ],
        "a red names branch, reason, tree and suite"
    );

    let f = tree_owned(Some("garbage\n"), Some("garbage\n"));
    assert_eq!(f.run(), BASEFAIL);
    assert_eq!(
        f.yields.borrow()[0][1..6],
        ["record", "spira", BR, "76", "base-gate-definition"],
        "a base fault is recorded as 76, which yield.sh files as a gate fault"
    );

    let f = Fake::new();
    assert_eq!(f.run(), PASS);
    assert_eq!(f.yields.borrow()[0][1..4], ["pass", "spira", BR]);

    let t = testkit::TempDir::new("gate-yield-port");
    let (recorder, seen) = (t.path().join("yield.sh"), t.path().join("seen"));
    std::fs::write(
        &recorder,
        format!(
            "printf '%s %s' \"$SPIRA_RUN\" \"$*\" > {}\nexit 9\n",
            seen.display()
        ),
    )
    .unwrap();
    let complaint = crate::ports::World::yield_sh(
        &crate::real::Real::new(t.path().into()),
        &recorder,
        "run-dir",
        &["record", "spira", BR],
    );
    assert_eq!(
        std::fs::read_to_string(&seen).unwrap(),
        format!("run-dir record spira {BR}"),
        "the recorder ran with the gate's run directory"
    );
    assert_eq!(complaint, "", "a silent recorder's failure says nothing");
}

#[test_id(tjlwivt)]
#[test]
fn a_harness_fault_record_carries_the_runners_words() {
    let f = Fake::new();
    f.runs.borrow_mut().insert(MERGE_SHA.into(), (75, "batch: SPIRA_X is not declared; refusing\nVERDICT FAULT rc=2 ran=0 reason=settings-refused".into()));
    assert_eq!(f.run(), NOVERDICT, "{}", f.stderr());
    let y = f
        .yields
        .borrow()
        .iter()
        .find(|y| y.get(1).map(String::as_str) == Some("record"))
        .cloned()
        .expect("a record");
    let detail = y.last().unwrap();
    assert!(
        detail.contains("SPIRA_X is not declared") && !detail.contains('\n'),
        "{y:?}"
    );
}

#[test_id(tuadvkc)]
#[test]
fn fences_mode_is_its_own_verdict_key_and_gate_all_runs_the_string_whole() {
    let key = |f: &Fake| {
        f.written
            .borrow()
            .iter()
            .find(|(p, _)| {
                p.starts_with("run/verdicts") && !p.to_string_lossy().contains("/trees/")
            })
            .map(|(p, _)| p.clone())
    };
    let mut keys = Vec::new();
    for m in [GateMode::Fences, GateMode::Unit, GateMode::Suites] {
        let f = tree_owned(Some(STEPS), Some(STEPS));
        *f.mode.borrow_mut() = Ok(m);
        *f.touched.borrow_mut() = Ok(vec![Changed {
            path: "gate/src/x.rs".into(),
            exec: false,
        }]);
        assert_eq!(f.run(), PASS, "{m:?}: {}", f.stderr());
        keys.push(key(&f).expect("a PASS is cached"));
    }
    assert!(keys[0] != keys[1] && keys[0] != keys[2], "{keys:?}");
    // SPIRA_GATE_ALL=1 asks for the whole sequence, in any mode.
    const WITH_SUITES: &str = "bin SPIRA_LINT_BIN spira-lint\nbin SPIRA_SELECT_BIN selector\nstep \"$SPIRA_LINT_BIN\"\nstep { \"$SPIRA_SELECT_BIN\" gate x; }\n";
    let f = tree_owned(Some(WITH_SUITES), Some(WITH_SUITES));
    *f.mode.borrow_mut() = Ok(GateMode::Fences);
    f.put_var("SPIRA_GATE_ALL", "1");
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert!(
        gate_runs(&f)[0].contains("SPIRA_SELECT_BIN"),
        "{:?}",
        gate_runs(&f)
    );
    assert!(
        meter(&f).contains("compose=suites(gate-all)"),
        "{}",
        meter(&f)
    );
}

#[test_id(th6zjdb)]
#[test]
fn a_gate_records_its_start_for_the_bead_once_it_holds_the_tree() {
    let f = Fake::new();
    f.put_var("SPIRA_GATE_BEAD", "sp-a");
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (0, "test-a.sh ok".into()));
    f.runs.borrow_mut().insert(BASE.into(), (0, String::new()));
    f.run();
    assert_eq!(*f.gate_starts.borrow(), ["sp-a".to_string()]);

    let g = Fake::new();
    g.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (0, "test-a.sh ok".into()));
    g.runs.borrow_mut().insert(BASE.into(), (0, String::new()));
    g.run();
    assert!(
        g.gate_starts.borrow().is_empty(),
        "a gate with no bead has no fact to write"
    );
}

fn builder_fake() -> Fake {
    let f = unit_fake(&["spira-config/src/lib.rs"]);
    f.put_var("SPIRA_GATE_BEAD", "sp-a");
    *f.build_dir_fact.borrow_mut() = Some(("abc123".into(), PathBuf::from("pool/dir.4")));
    f
}

#[test_id(tqu9q74)]
#[test]
fn a_unit_gate_builds_in_the_directory_its_beads_builder_submitted_from() {
    let f = builder_fake();
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    let asked = f.builders.borrow();
    let b = asked[0]
        .as_ref()
        .expect("the build tree was prepared for the builder's directory");
    assert_eq!(
        (b.bead.as_str(), b.tip.as_str(), b.dir.as_path()),
        ("sp-a", "abc123", Path::new("pool/dir.4"))
    );
    assert_eq!(b.wait, std::time::Duration::from_secs(120));
    assert!(b.path.contains("box/.cargo/bin"), "{}", b.path);
    assert!(
        f.stderr()
            .contains("gate: build in pool/dir.4 (leased from sp-a's builder at abc123)"),
        "{}",
        f.stderr()
    );
    assert!(meter(&f).contains(" build_dir=builder "), "{}", meter(&f));
    assert!(!meter(&f).contains("warm_from"), "{}", meter(&f));
    assert_eq!(tsd_row(&f)["build_dir"], "builder");
    assert_eq!(tsd_row(&f)["cold_reason"], "");
}

#[test_id(tvuipwx)]
#[test]
fn a_builders_directory_is_marked_tested_only_at_the_tip_under_judgement() {
    for (tip, tested) in [(BR, true), ("abc123", false)] {
        let f = builder_fake();
        *f.build_dir_fact.borrow_mut() = Some((tip.into(), PathBuf::from("pool/dir.4")));
        assert_eq!(f.run(), PASS, "{}", f.stderr());
        assert_eq!(f.builders.borrow()[0].as_ref().unwrap().tested, tested);
    }
}

#[test_id(taqwu5f)]
#[test]
fn a_unit_gate_whose_bead_has_no_build_dir_fact_takes_the_warm_or_cold_path() {
    let f = builder_fake();
    *f.build_dir_fact.borrow_mut() = None;
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert_eq!(f.builders.borrow()[0], None);
    assert!(
        meter(&f).contains(" build_dir=cold builder_unused=no-build-dir-recorded "),
        "{}",
        meter(&f)
    );
    assert_eq!(tsd_row(&f)["cold_reason"], "none/empty");

    let w = builder_fake();
    *w.build_dir_fact.borrow_mut() = None;
    *w.warm_line.borrow_mut() = Some("c0ffee (3 unchanged files aged)".into());
    assert_eq!(w.run(), PASS);
    assert!(
        meter(&w).contains(" build_dir=warm warm_from=c0ffee "),
        "{}",
        meter(&w)
    );
    assert!(!meter(&f).contains("warm_from"), "{}", meter(&f));
    assert_eq!(tsd_row(&w)["cold_reason"], "");
}

#[test_id(tgaaa1a)]
#[test]
fn a_builders_directory_that_cannot_be_leased_cleaned_or_aged_leaves_the_gate_on_its_own_directory()
{
    use crate::telemetry::{BuilderMiss, PoolMiss};
    let cases = [
        (
            None,
            BuilderMiss::Taken,
            PoolMiss::Empty,
            "cold",
            "taken/empty",
        ),
        (
            None,
            BuilderMiss::Held,
            PoolMiss::Empty,
            "cold",
            "held/empty",
        ),
        (
            None,
            BuilderMiss::None,
            PoolMiss::Empty,
            "cold",
            "none/empty",
        ),
        (
            None,
            BuilderMiss::Taken,
            PoolMiss::Shed,
            "cold",
            "taken/shed",
        ),
        (
            Some("c0ffee (3 unchanged files aged)".to_string()),
            BuilderMiss::Taken,
            PoolMiss::Empty,
            "warm",
            "",
        ),
    ];
    for (warm, builder, pool, kind, reason) in cases {
        let f = builder_fake();
        *f.builder_unusable.borrow_mut() = Some(builder);
        f.pool_miss.set(pool);
        *f.warm_line.borrow_mut() = warm;
        assert_eq!(f.run(), PASS, "{}", f.stderr());
        assert!(
            f.builders.borrow()[0].is_some(),
            "the gate tried the builder's directory first"
        );
        if builder != BuilderMiss::None {
            let why = format!(" builder_unused={} ", builder.word());
            assert!(meter(&f).contains(&why), "{}", meter(&f));
        }
        assert!(
            meter(&f).contains(&format!(" build_dir={kind} ")),
            "{}",
            meter(&f)
        );
        assert_eq!(tsd_row(&f)["cold_reason"], reason);
        assert!(
            f.stderr().contains("builder directory pool/dir.4 not used"),
            "{}",
            f.stderr()
        );
    }
}

#[test_id(t2aanyy)]
#[test]
fn a_gate_with_no_lease_wait_configured_does_not_look_for_the_builders_directory() {
    let f = builder_fake();
    f.put_var("SPIRA_GATE_BUILDER_DIR_WAIT_SECS", "");
    assert_eq!(f.run(), PASS);
    assert_eq!(f.builders.borrow()[0], None);
    assert!(
        meter(&f).contains(" builder_unused=no-wait-configured "),
        "{}",
        meter(&f)
    );
}

fn cut_by_the_deadline_saying(out: String) -> String {
    let f = unit_fake(&["gate/src/x.rs"]);
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (0, "build-fence: make build ok".into()));
    f.unit_runs
        .borrow_mut()
        .insert((MERGE_SHA.into(), "test"), (124, out));
    assert_eq!(f.run(), NOVERDICT, "{}", f.stderr());
    let y = f
        .yields
        .borrow()
        .iter()
        .find(|y| y.get(1).map(String::as_str) == Some("record"))
        .cloned()
        .expect("a record");
    y.last().unwrap().clone()
}

#[test_id(t7s450c)]
#[test]
fn a_deadline_record_carries_the_tail_of_the_phase_output() {
    let detail = cut_by_the_deadline_saying("test tests::slow ... RUNNING-WHEN-CUT".into());
    assert!(detail.contains("RUNNING-WHEN-CUT"), "{detail}");
}

#[test_id(t9md1co)]
#[test]
fn a_deadline_record_keeps_only_the_last_4000_bytes() {
    let detail = cut_by_the_deadline_saying(format!("HEAD-MARK\n{}\nTAIL-MARK", "x".repeat(6000)));
    assert!(
        detail.contains("TAIL-MARK") && !detail.contains("HEAD-MARK") && detail.len() <= 4100,
        "{}",
        detail.len()
    );
}

/// The configured cap on the gate's target root also bounds the warm build directory.
#[test_id(tfhb3ds)]
#[test]
fn the_configured_target_cap_reaches_the_release_of_the_gate_tree() {
    let f = tree_owned(Some(STEPS), Some(STEPS));
    f.put_var("SPIRA_GATE_TARGET_CAP_MIB", "7777");
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert_eq!(f.release_caps.borrow().as_slice(), &[7777]);
}

#[test_id(txb2k3l)]
#[test]
fn a_unit_gate_whose_nextest_run_printed_no_summary_is_a_harness_fault_not_branch_red() {
    let f = unit_fake(&["gate/src/x.rs"]);
    f.unit_runs.borrow_mut().insert(
        (MERGE_SHA.into(), "test"),
        (1, "bwrap: execvp cargo: No such file or directory\n".into()),
    );
    assert_eq!(f.run(), NOVERDICT);
    assert!(
        f.verdict_line().contains("reason=harness-fault"),
        "{}",
        f.verdict_line()
    );
    assert!(
        f.stderr().contains("printed no `Summary [` line"),
        "{}",
        f.stderr()
    );
    assert!(!f.stderr().contains("charged to this branch"));
    assert!(!f.stderr().contains("reason=branch-red"));

    let g = unit_fake(&["gate/src/x.rs"]);
    g.unit_runs.borrow_mut().insert(
        (MERGE_SHA.into(), "test"),
        (101, "        FAIL [   0.010s] (1/3) gate tests::x\n     Summary [   1.000s] 3 tests run: 2 passed, 1 failed, 0 skipped\n".into()),
    );
    assert_eq!(g.run(), FAIL);
    assert!(
        g.verdict_line().contains("reason=branch-red"),
        "{}",
        g.verdict_line()
    );
    assert!(g.stderr().contains("tests::x"));
    assert!(!g.stderr().contains("harness-fault"), "{}", g.stderr());
}

#[test_id(tbbvdtr)]
#[test]
fn a_unit_run_cut_at_its_deadline_without_a_summary_is_not_the_missing_report_fault() {
    let f = unit_fake(&["gate/src/x.rs"]);
    f.unit_runs
        .borrow_mut()
        .insert((MERGE_SHA.into(), "test"), (124, String::new()));
    f.run();
    assert!(
        !f.stderr().contains("printed no `Summary [` line"),
        "{}",
        f.stderr()
    );
}

#[test_id(tilaj8r)]
#[test]
fn a_fences_pass_that_used_the_own_item_exemption_is_not_reused_for_another_item() {
    for (owner, reused) in [("sp-a", false), ("sp-z", true)] {
        let f = fences_fake(&["gate/src/x.rs"]);
        for rev in [MERGE_SHA, "HEAD"] {
            f.objects
                .borrow_mut()
                .insert(format!("{rev}^{{tree}}"), BASE_TREE_HEX.into());
        }
        *f.deny.borrow_mut() = Ok(format!("disabled\ttest:t0aaaaa\t{owner}\t-\n"));
        assert_eq!(f.run(), PASS, "{}", f.stderr());
        let proved = f
            .written
            .borrow()
            .iter()
            .find(|(p, _)| p.starts_with("run/verdicts/fences"))
            .cloned();
        let (path, entry) = proved.expect("the first gate records its fences PASS");
        f.files.borrow_mut().insert(path, entry);
        f.put_var("SPIRA_GATE_BEAD", "sp-b");
        f.err.borrow_mut().clear();
        assert_eq!(f.run(), PASS, "{}", f.stderr());
        assert_eq!(
            f.stderr().contains("fences reused"),
            reused,
            "row owned by {owner}: {}",
            f.stderr()
        );
    }
}

// ------------------------------------------------- the lint step reads the tree's config

/// A tree whose fixture config says `mode`, holding `files`, with the tree's own
/// `spira/lint-staged.sh`; fake `release` and `lint` stand in for the built tools.
fn lint_fixture(mode: &str, files: &[(&str, &str)]) -> (testkit::TempDir, std::path::PathBuf) {
    let t = testkit::TempDir::new("gate-lint-cfg");
    let w = |rel: &str, body: &str| {
        let p = t.path().join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    };
    w(
        "spira/testlib/complete.toml",
        &format!("[spira]\nffx_vocabulary_mode = \"{mode}\"\n"),
    );
    let root = spira_config::resolve::checkout_root_for_process().unwrap();
    w(
        "spira/lint-staged.sh",
        &std::fs::read_to_string(root.join("spira/lint-staged.sh")).unwrap(),
    );
    for (p, b) in files {
        w(p, b);
    }
    let bin = t.path().join("fakebin");
    std::fs::create_dir_all(&bin).unwrap();
    testkit::write_exe(
        bin.join("release"),
        "#!/bin/bash\n[ \"$1\" = config-stage ] && echo \"$SPIRA_TOML\"\n",
    );
    testkit::write_exe(
        bin.join("lint"),
        concat!(
            "#!/bin/bash\nif grep -q 'ffx_vocabulary_mode = \"enforce\"' \"$SPIRA_TOML\" && grep -rq aeon rule; then echo 'ffx-vocabulary: rule/tests/vocab.rs:16: the term \"aeon\"'; exit 1; fi\n", // ffx-ok
            "if [ \"$1\" = --deny-list ]; then\n",
            "  [ -n \"$2\" ] || { echo 'spira-lint: --deny-list names no file' >&2; exit 2; }\n",
            "  echo \"fence: test-id-row-orphan checked 1 registry ($2: 1 rows, 1 test rows)\"\n",
            "else echo 'fence: test-id-row-orphan checked 0 registry (none configured)'; fi\n",
            "while [ $# -gt 0 ]; do [ \"$1\" != --gate-bead ] || echo \"gate-bead=[$2]\"; shift; done\n",
        ),
    );
    (t, bin)
}

fn run_lint_step(t: &testkit::TempDir, bin: &std::path::Path, caller_mode: &str) -> (bool, String) {
    let deny = t.path().join("target/gate-deny-list");
    std::fs::create_dir_all(deny.parent().unwrap()).unwrap();
    std::fs::write(&deny, "disabled\ttest:t0aaaaa\tsp-1\t-\n").unwrap();
    run_lint_step_with_deny(t, bin, caller_mode, Some(deny.to_str().unwrap()))
}

fn run_lint_step_with_deny(
    t: &testkit::TempDir,
    bin: &std::path::Path,
    caller_mode: &str,
    deny: Option<&str>,
) -> (bool, String) {
    run_lint_step_with(t, bin, caller_mode, deny, None)
}

fn run_lint_step_with(
    t: &testkit::TempDir,
    bin: &std::path::Path,
    caller_mode: &str,
    deny: Option<&str>,
    gate_bead: Option<&str>,
) -> (bool, String) {
    let steps = checked_in_steps();
    let def = crate::def::parse(&steps).unwrap();
    let step = def
        .steps
        .iter()
        .find(|s| s.contains("SPIRA_LINT_BIN"))
        .expect("a spira-lint step");
    let caller = t.path().join("caller.toml");
    std::fs::write(
        &caller,
        format!("[spira]\nffx_vocabulary_mode = \"{caller_mode}\"\n"),
    )
    .unwrap();
    let mut cmd = std::process::Command::new(system_paths::BIN_BASH);
    cmd.args(["-c", step])
        .current_dir(t.path())
        .env_clear()
        .env(
            "PATH",
            format!("{}:{}", bin.display(), system_paths::SYSTEM_PATH_MIN),
        )
        .env("SPIRA_LINT_BIN", bin.join("lint"))
        .env("SPIRA_TOML", &caller);
    if let Some(d) = deny {
        cmd.env("SPIRA_TEST_DENY_LIST", d);
    }
    if let Some(b) = gate_bead {
        cmd.env("SPIRA_GATE_BEAD", b);
    }
    let out = cmd.output().unwrap();
    (
        out.status.success(),
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    )
}

#[test_id(t130o27)]
#[test]
fn the_lint_step_enforces_the_trees_ffx_mode_whatever_the_callers_config_says() {
    let (t, bin) = lint_fixture(
        "enforce",
        &[("rule/tests/vocab.rs", "// the aeon // ffx-ok\n")],
    );
    let (ok, out) = run_lint_step(&t, &bin, "report");
    assert!(!ok && out.contains("ffx-vocabulary"), "{out}");
}

#[test_id(t7xka2e)]
#[test]
fn the_lint_step_passes_a_tree_with_no_ffx_term() {
    let (t, bin) = lint_fixture("enforce", &[("rule/tests/vocab.rs", "// nothing here\n")]);
    let (ok, out) = run_lint_step(&t, &bin, "report");
    assert!(ok, "{out}");
}

#[test_id(tj7ga9w)]
#[test]
fn the_lint_step_hands_spira_lint_the_gates_deny_list_file() {
    let (t, bin) = lint_fixture("enforce", &[("rule/tests/vocab.rs", "// nothing here\n")]);
    let deny = t.path().join("target/gate-deny-list");
    let (ok, out) = run_lint_step(&t, &bin, "report");
    assert!(ok, "{out}");
    assert!(
        out.contains(&format!("checked 1 registry ({}", deny.display())),
        "{out}"
    );
}

#[test_id(tziw3qq)]
#[test]
fn the_lint_step_refuses_when_the_gate_handed_no_deny_list() {
    let (t, bin) = lint_fixture("enforce", &[("rule/tests/vocab.rs", "// nothing here\n")]);
    for deny in [None, Some("")] {
        let (ok, out) = run_lint_step_with_deny(&t, &bin, "report", deny);
        assert!(!ok && out.contains("--deny-list"), "{deny:?}: {out}");
    }
}

#[test_id(tbw806o)]
#[test]
fn the_lint_step_hands_spira_lint_the_gated_item_and_an_empty_one_when_unset() {
    let (t, bin) = lint_fixture("enforce", &[("rule/tests/vocab.rs", "// nothing here\n")]);
    let deny = t.path().join("target/gate-deny-list");
    for (item, want) in [(Some("sp-a"), "gate-bead=[sp-a]"), (None, "gate-bead=[]")] {
        let (ok, out) = run_lint_step_with(&t, &bin, "report", Some(deny.to_str().unwrap()), item);
        assert!(ok && out.contains(want), "{item:?}: {out}");
    }
}

#[test_id(tuoyq81)]
#[test]
fn the_lint_step_names_the_gate_tree_to_spira_lint() {
    let (t, bin) = lint_fixture("enforce", &[("rule/tests/vocab.rs", "// nothing here\n")]);
    testkit::write_exe(bin.join("lint"), "#!/bin/bash\nprintf '[%s]' \"$@\"\n");
    let (ok, out) = run_lint_step(&t, &bin, "report");
    let tree = t.path().canonicalize().unwrap();
    assert!(
        ok && out.contains(&format!("[--root][{}]", tree.display())),
        "{out}"
    );
}

#[test_id(thw75ht)]
#[test]
fn a_lint_step_that_could_not_ask_git_ends_the_gate_with_no_verdict_and_caches_nothing() {
    let (t, bin) = lint_fixture("enforce", &[]);
    let steps = checked_in_steps();
    let def = crate::def::parse(&steps).unwrap();
    let step = def
        .steps
        .iter()
        .find(|s| s.contains("SPIRA_LINT_BIN"))
        .expect("a spira-lint step");
    let gate_of = |lint_exit: u8| {
        testkit::write_exe(
            bin.join("lint"),
            &format!("#!/bin/bash\nexit {lint_exit}\n"),
        );
        let out = std::process::Command::new(system_paths::BIN_BASH)
            .args(["-c", &crate::compose::run_all(&format!("{step} && true"))])
            .current_dir(t.path())
            .env_clear()
            .env(
                "PATH",
                format!("{}:{}", bin.display(), system_paths::SYSTEM_PATH_MIN),
            )
            .env("SPIRA_LINT_BIN", bin.join("lint"))
            .env("SPIRA_TEST_DENY_LIST", "deny")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stdout).into_owned();
        let f = fences_fake(&["gate/src/x.rs"]);
        for rev in [MERGE_SHA, "HEAD"] {
            f.objects
                .borrow_mut()
                .insert(format!("{rev}^{{tree}}"), BASE_TREE_HEX.into());
        }
        if lint_exit != 0 {
            f.runs
                .borrow_mut()
                .insert(MERGE_SHA.into(), (out.status.code().unwrap(), said));
        }
        (f.run(), f)
    };
    let cached = |f: &Fake| {
        f.written
            .borrow()
            .iter()
            .any(|(p, _)| p.starts_with("run/verdicts/fences"))
    };

    let (rc, f) = gate_of(0);
    assert!(rc == PASS && cached(&f), "a pass is cached: {}", f.stderr());

    let (rc, f) = gate_of(75);
    assert_eq!(rc, NOVERDICT, "{}", f.stderr());
    let vl = f.verdict_line();
    assert!(vl.contains("reason=harness-fault"), "{vl}");
    assert!(!cached(&f), "{vl}");
    assert!(!vl.contains("branch-red"), "{vl}");
    assert!(
        !meter(&f).contains("base-fences"),
        "no base trial: {}",
        meter(&f)
    );
}

// ------------------------------------------------------------ a declared CI gates a queue.local repository (sp-euuj38)

const DECLARED_CI: &str =
    "ci_entry = \"bash gate.sh\"\ndefault = [\"gate\"]\n[tier.gate]\ncmd = \"x\"\n";

/// A `queue.local` repository with an empty column whose landing ref and branch both declare a CI.
fn testenv_gated(decl: &str) -> Fake {
    let f = Fake::new();
    {
        let mut c = f.ctx.borrow_mut();
        let c = c.as_mut().unwrap();
        c.gate_cmd = String::new();
        c.land = "queue.local".into();
    }
    for rev in [BASE, MERGE_SHA] {
        f.blobs.borrow_mut().insert(
            format!("{rev}:.spira/testenv.toml"),
            decl.as_bytes().to_vec(),
        );
        f.gone
            .borrow_mut()
            .insert(format!("{rev}:spira/testenv/Containerfile"));
    }
    f
}

fn testenv_calls(f: &Fake) -> Vec<String> {
    f.cmds
        .borrow()
        .iter()
        .filter(|c| c.contains("testenv"))
        .cloned()
        .collect()
}

#[test_id(tp3mdys)]
#[test]
fn an_empty_column_with_a_declared_ci_runs_its_default_tiers_not_syntax_only() {
    let f = testenv_gated(DECLARED_CI);
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    let line = f.full_verdict_line();
    assert!(
        line.contains("reason=pass") && line.ends_with(" ran=testenv:gate"),
        "{line}"
    );
    let calls = testenv_calls(&f);
    assert_eq!(
        calls.len(),
        2,
        "the gate phase, then the uncharged publish: {calls:?}"
    );
    assert!(
        !calls[0].contains("--suites") && calls[0].contains("--deadline 300 "),
        "{}",
        calls[0]
    );
    assert!(
        meter(&f).contains(" phases=gate:7,publish:0"),
        "{}",
        meter(&f)
    );
}

#[test_id(tf6qwhn)]
#[test]
fn a_declared_build_tier_runs_first_and_the_verdict_line_names_the_tiers_only() {
    let f = testenv_gated(&format!("{DECLARED_CI}[tier.build]\ncmd = \"y\"\n"));
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert!(
        testenv_calls(&f)[0].contains("--suites build"),
        "{:?}",
        testenv_calls(&f)
    );
    assert!(
        f.full_verdict_line().ends_with(" ran=testenv:gate"),
        "{}",
        f.verdict_line()
    );
}

#[test_id(tk7vcxe)]
#[test]
fn a_red_tier_green_on_the_base_is_the_branchs_and_the_base_runs_testenv() {
    let f = testenv_gated(DECLARED_CI);
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, String::new()));
    f.tier_events
        .borrow_mut()
        .insert(MERGE_SHA.into(), "1 suite gate RED\n".into());
    f.tier_events
        .borrow_mut()
        .insert(BASE.into(), "1 suite gate ok\n".into());
    assert_eq!(f.run(), FAIL, "{}", f.stderr());
    assert!(
        f.verdict_line().contains("reason=branch-red"),
        "{}",
        f.verdict_line()
    );
    let calls = testenv_calls(&f);
    let base = calls.last().unwrap();
    assert!(
        base.contains("--deadline 300 ") && !base.contains("--suites") && !base.contains("--share"),
        "{base}"
    );
    assert_eq!(f.checkouts.borrow().last().map(String::as_str), Some(BASE));
    assert!(meter(&f).contains(",base-gate:"), "{}", meter(&f));
}

#[test_id(tn2yzub)]
#[test]
fn a_tier_red_on_the_base_too_is_base_fail() {
    let f = testenv_gated(DECLARED_CI);
    for rev in [MERGE_SHA, BASE] {
        f.runs.borrow_mut().insert(rev.into(), (1, String::new()));
        f.tier_events
            .borrow_mut()
            .insert(rev.into(), "1 suite gate RED\n".into());
    }
    assert_eq!(f.run(), BASEFAIL, "{}", f.stderr());
    assert!(
        f.verdict_line().contains("reason=base-red"),
        "{}",
        f.verdict_line()
    );
    assert!(testenv_calls(&f).last().unwrap().contains("testenv"));
}

#[test_id(tz9kxra)]
#[test]
fn a_red_where_the_landing_ref_declares_no_ci_is_the_branchs_own() {
    let f = testenv_gated(DECLARED_CI);
    f.blobs
        .borrow_mut()
        .remove(&format!("{BASE}:.spira/testenv.toml"));
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, String::new()));
    f.tier_events
        .borrow_mut()
        .insert(MERGE_SHA.into(), "1 suite gate RED\n".into());
    assert_eq!(f.run(), FAIL, "{}", f.stderr());
    assert_eq!(
        testenv_calls(&f).len(),
        1,
        "no base trial: {:?}",
        testenv_calls(&f)
    );
}

#[test_id(tx5ldcv)]
#[test]
fn a_tier_killed_at_the_cap_is_no_verdict_and_certifies_nothing() {
    let f = testenv_gated(DECLARED_CI);
    f.put_var("SPIRA_GATE_DEADLINE", "900");
    f.phase_secs.set(300);
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (124, String::new()));
    assert_eq!(f.run(), NOVERDICT, "{}", f.stderr());
    assert!(
        f.verdict_line().contains("reason=phase-cap"),
        "{}",
        f.verdict_line()
    );
    assert!(
        f.written
            .borrow()
            .iter()
            .all(|(_, c)| !c.contains("compose=")),
        "{:?}",
        f.written.borrow()
    );
    let green = testenv_gated(DECLARED_CI);
    assert_eq!(green.run(), PASS);
    assert!(
        green
            .written
            .borrow()
            .iter()
            .any(|(_, c)| c.contains("compose=")),
        "a PASS writes the verdict entry this test looks for"
    );
}

#[test_id(tj9c4nx)]
#[test]
fn a_certifies_nothing_run_is_recorded_as_nothing_and_a_phase_cap_as_infra() {
    let f = testenv_gated(DECLARED_CI);
    f.put_var("SPIRA_GATE_BEAD", "sp-a");
    f.ctx.borrow_mut().as_mut().unwrap().land = "queue".into();
    assert_eq!(f.run(), NOVERDICT, "{}", f.stderr());
    assert_eq!(f.lc.borrow()[0][2], "nothing", "{:?}", f.lc.borrow());

    let g = testenv_gated(DECLARED_CI);
    g.put_var("SPIRA_GATE_BEAD", "sp-a");
    g.put_var("SPIRA_GATE_DEADLINE", "900");
    g.phase_secs.set(300);
    g.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (124, String::new()));
    assert_eq!(g.run(), NOVERDICT, "{}", g.stderr());
    assert_eq!(g.lc.borrow()[0][2], "infra", "{:?}", g.lc.borrow());
}

#[test_id(tza89fu)]
#[test]
fn a_base_whose_declaration_does_not_read_leaves_the_red_unjudged() {
    let f = testenv_gated(DECLARED_CI);
    f.blobs.borrow_mut().insert(
        format!("{BASE}:.spira/testenv.toml"),
        b"ci_entry = [".to_vec(),
    );
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, String::new()));
    f.tier_events
        .borrow_mut()
        .insert(MERGE_SHA.into(), "1 suite gate RED\n".into());
    assert_eq!(f.run(), NOVERDICT, "{}", f.stderr());
    assert!(
        f.verdict_line().contains("reason=base-untestable"),
        "{}",
        f.verdict_line()
    );
}

#[test_id(tqup6qx)]
#[test]
fn a_red_tier_the_landing_refs_declaration_lacks_is_the_branchs_own() {
    let f = testenv_gated(DECLARED_CI);
    let widened = "ci_entry = \"bash gate.sh\"\ndefault = [\"gate\", \"extra\"]\n[tier.gate]\ncmd = \"x\"\n[tier.extra]\ncmd = \"y\"\n";
    f.blobs.borrow_mut().insert(
        format!("{MERGE_SHA}:.spira/testenv.toml"),
        widened.as_bytes().to_vec(),
    );
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, String::new()));
    f.tier_events.borrow_mut().insert(
        MERGE_SHA.into(),
        "1 suite gate ok\n2 suite extra RED\n".into(),
    );
    f.runs.borrow_mut().insert(BASE.into(), (1, String::new()));
    f.tier_events
        .borrow_mut()
        .insert(BASE.into(), "1 suite gate RED\n".into());
    assert_eq!(f.run(), FAIL, "{}", f.stderr());
    assert!(
        f.verdict_line().ends_with("suite=extra"),
        "{}",
        f.verdict_line()
    );
}

#[test_id(tx4xvs0)]
#[test]
fn a_harness_containerfile_keeps_a_queue_local_repository_on_its_column() {
    let f = testenv_gated(DECLARED_CI);
    f.ctx.borrow_mut().as_mut().unwrap().gate_cmd = "bash spira/fence.sh".into();
    f.gone.borrow_mut().clear();
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert!(
        f.full_verdict_line().ends_with(" ran=column"),
        "{}",
        f.full_verdict_line()
    );
    assert!(testenv_calls(&f).is_empty(), "{:?}", f.cmds.borrow());
}

#[test_id(t9xinkj)]
#[test]
fn the_definition_of_a_declared_repository_is_the_testenv_call() {
    let f = testenv_gated(DECLARED_CI);
    let d = crate::engine::definition(&f, Some("spira")).unwrap();
    assert!(
        d.contains("testenv") && !d.contains("--suites") && !d.contains("bash gate.sh"),
        "{d}"
    );
}

#[test_id(thw6n80)]
#[test]
fn definition_json_names_land_source_and_build_tier() {
    use spira_config::gate_source::DefinitionSource;
    let f = testenv_gated(&format!("{DECLARED_CI}[tier.build]\ncmd = \"y\"\n"));
    let a = crate::engine::definition_answer(&f, Some("spira")).unwrap();
    assert_eq!(
        (a.land.as_str(), a.source, a.build_tier),
        ("queue.local", DefinitionSource::Testenv, true)
    );
    let bare = testenv_gated(DECLARED_CI);
    assert!(
        !crate::engine::definition_answer(&bare, Some("spira"))
            .unwrap()
            .build_tier
    );
    let forge = Fake::new();
    {
        let mut c = forge.ctx.borrow_mut();
        let c = c.as_mut().unwrap();
        c.gate_cmd = "bash ci.sh".into();
        c.land = "queue.forge".into();
    }
    let a = crate::engine::definition_answer(&forge, Some("spira")).unwrap();
    assert_eq!(
        (a.land.as_str(), a.source, a.command.as_str()),
        ("queue.forge", DefinitionSource::Column, "bash ci.sh")
    );
    let back = spira_config::gate_source::DefinitionAnswer::from_json(&a.to_json()).unwrap();
    assert_eq!(back, a);
}

#[test_id(ts4hbwm)]
#[test]
fn a_branch_removing_the_declaration_or_its_ci_entry_fails_the_definition() {
    let f = testenv_gated(DECLARED_CI);
    f.blobs
        .borrow_mut()
        .remove(&format!("{MERGE_SHA}:.spira/testenv.toml"));
    assert_eq!(f.run(), FAIL, "{}", f.stderr());
    assert!(
        f.verdict_line().contains("reason=gate-definition"),
        "{}",
        f.verdict_line()
    );
    let g = testenv_gated(DECLARED_CI);
    g.blobs.borrow_mut().insert(
        format!("{MERGE_SHA}:.spira/testenv.toml"),
        b"default = [\"gate\"]\n[tier.gate]\ncmd = \"x\"\n".to_vec(),
    );
    assert_eq!(g.run(), FAIL, "{}", g.stderr());
    assert!(
        g.verdict_line().contains("reason=gate-definition"),
        "{}",
        g.verdict_line()
    );
    assert!(testenv_calls(&g).is_empty());
}

#[test_id(tg1ujpe)]
#[test]
fn a_column_beside_a_declaration_is_never_run_by_the_trial_or_its_base() {
    let f = testenv_gated(DECLARED_CI);
    f.ctx.borrow_mut().as_mut().unwrap().gate_cmd = "bash gate.sh".into();
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, String::new()));
    f.tier_events
        .borrow_mut()
        .insert(MERGE_SHA.into(), "1 suite gate RED\n".into());
    assert_eq!(f.run(), FAIL, "{}", f.stderr());
    assert!(
        f.cmds.borrow().iter().all(|c| !c.contains("bash gate.sh")),
        "{:?}",
        f.cmds.borrow()
    );
    assert!(
        f.cmds.borrow().len() >= 2,
        "the base ran too: {:?}",
        f.cmds.borrow()
    );
}

#[test_id(tr8wnaq)]
#[test]
fn a_declaration_does_not_gate_a_forge_repository() {
    let f = testenv_gated(DECLARED_CI);
    f.ctx.borrow_mut().as_mut().unwrap().land = "queue".into();
    assert_eq!(f.run(), NOVERDICT, "{}", f.stderr());
    assert!(
        f.verdict_line().contains("reason=certifies-nothing")
            && f.full_verdict_line().ends_with(" ran=syntax"),
        "{}",
        f.verdict_line()
    );
    assert!(testenv_calls(&f).is_empty());
}

// ------------------------------------------------------------ a declared test tier is not certified on syntax alone

const DECLARED_NOT_RUN: &str = "default = [\"gate\"]\n[tier.gate]\ncmd = \"x\"\n";

/// A `queue.forge` repository with an empty column whose landing ref and branch both declare tiers.
fn forge_declaring() -> Fake {
    let f = hex_fake();
    {
        let mut c = f.ctx.borrow_mut();
        let c = c.as_mut().unwrap();
        c.gate_cmd = String::new();
        c.land = "queue.forge".into();
    }
    for rev in [BASE, MERGE_SHA] {
        f.blobs.borrow_mut().insert(
            format!("{rev}:.spira/testenv.toml"),
            DECLARED_NOT_RUN.as_bytes().to_vec(),
        );
    }
    f
}

#[test_id(tlgsslq)]
#[test]
fn a_repository_that_declares_tiers_its_gate_does_not_run_is_not_certified_on_syntax() {
    let f = forge_declaring();
    assert_eq!(f.run(), NOVERDICT, "{}", f.stderr());
    let line = f.verdict_line();
    assert!(
        line.contains(&format!(
            "reason={}",
            spira_config::gate_source::CERTIFIES_NOTHING
        )),
        "{line}"
    );
    assert!(
        f.stderr().contains(".spira/testenv.toml")
            && f.stderr().contains("ci_entry")
            && f.stderr().contains("gate.steps"),
        "{}",
        f.stderr()
    );
    assert!(cert_written(&f).is_none());
}

#[test_id(tmw2obm)]
#[test]
fn a_declaring_repository_whose_changed_script_fails_bash_n_still_fails_on_syntax() {
    let f = forge_declaring();
    f.blobs
        .borrow_mut()
        .insert(format!("{MERGE_SHA}:spira/x.sh"), b"if then".to_vec());
    f.bash_n_bad.borrow_mut().insert(b"if then".to_vec());
    assert_eq!(f.run(), FAIL);
    assert!(
        f.verdict_line().contains("reason=syntax"),
        "{}",
        f.verdict_line()
    );
}

#[test_id(t3ucmpf)]
#[test]
fn a_branch_that_deletes_the_declaration_the_landing_ref_has_is_not_certified_on_syntax() {
    let f = forge_declaring();
    f.blobs
        .borrow_mut()
        .remove(&format!("{MERGE_SHA}:.spira/testenv.toml"));
    assert_eq!(f.run(), NOVERDICT, "{}", f.stderr());
    assert!(
        f.verdict_line().contains("reason=certifies-nothing"),
        "{}",
        f.verdict_line()
    );
    assert!(cert_written(&f).is_none());
}

// ---- what a trial publishes

/// A unit red twice on the same tree, in the crate the branch touches.
fn published_red_fake() -> Fake {
    const RED: &str = "        FAIL [   0.010s] (1/1) gate t::t0aaaaa\n     Summary [   0.010s] 1 test run: 0 passed, 1 failed, 0 skipped";
    rerun_fake(RED, Some(RED))
}

fn published(f: &Fake, topic: &str) -> serde_json::Value {
    let sent = f.published.borrow();
    sent.iter()
        .find(|(t, _)| t == topic)
        .unwrap_or_else(|| panic!("nothing published on {topic}: {sent:?}"))
        .1
        .clone()
}

#[test_id(t6e8sv7)]
#[test]
fn a_red_trial_publishes_its_result_and_its_red_test() {
    let f = published_red_fake();

    assert_eq!(f.run(), FAIL, "{}", f.stderr());

    assert_eq!(
        published(&f, "gate/spira/sp-a"),
        serde_json::json!({"status": "FAIL", "rc": 1, "reason": "branch-red", "over_cap": false, "killed_by": null, "recording": {"outcome": "applied", "tip": "spira/sp-a"}})
    );
    let red = published(&f, "test/t0aaaaa/red");
    assert_eq!(
        (red["tree"].as_str(), red["touches_crate"].as_bool()),
        (Some("tree-of-spira/sp-a"), Some(true)),
        "{red}"
    );
    assert!(red["at"].is_u64(), "{red}");
}

/// A later subscriber missing a chatter message and getting a state one is spira-pub's tulqtgh.
#[test_id(tb148by)]
#[test]
fn a_red_test_is_published_as_chatter_and_the_trial_result_as_state() {
    let f = published_red_fake();

    assert_eq!(f.run(), FAIL, "{}", f.stderr());

    let classes: Vec<(String, spira_pub::Class)> = f
        .published
        .borrow()
        .iter()
        .map(|(t, _)| (t.clone(), crate::publish::class_of(t)))
        .collect();
    assert_eq!(
        classes,
        [
            ("gate/spira/sp-a".to_string(), spira_pub::Class::State),
            ("test/t0aaaaa/red".to_string(), spira_pub::Class::Chatter)
        ]
    );
}

#[test_id(t6lsjx1)]
#[test]
fn a_trial_whose_testenv_run_was_stopped_publishes_who_sent_the_signal() {
    let stopped = crate::stopped::Stopped {
        sig: 15,
        by_pid: Some(4242),
        cmd: "kill".into(),
        cgroup: "sender.service".into(),
    }; // not a path: a cgroup name
    let f = Fake::new();
    f.put_var("SPIRA_GATE_BEAD", "sp-a");
    f.ctx.borrow_mut().as_mut().unwrap().gate_cmd = "bash spira/fence.sh && testenv run".into();
    let out = format!(
        "VERDICT RED ran=1 red=1 first=unit-tests.sh: exit 143 {}",
        stopped.verdict_field()
    );
    f.runs.borrow_mut().insert(MERGE_SHA.into(), (1, out));

    f.run();

    let result = published(&f, "gate/spira/sp-a");
    assert_eq!(
        result["killed_by"],
        serde_json::json!({"sig": 15, "by_pid": 4242, "cmd": "kill", "cgroup": "sender.service"}), // not a path: a cgroup name
        "{result}"
    );
}

/// That an unreachable broker yields this error promptly is spira-pub's tbvwg01.
#[test_id(ts0etej)]
#[test]
fn a_trial_whose_publish_reaches_no_broker_ends_as_it_does_with_one_that_takes_nothing() {
    let sent = published_red_fake();
    let discarded = published_red_fake();
    discarded.publish_discards.set(true);

    assert_eq!(
        (sent.run(), discarded.run()),
        (FAIL, FAIL),
        "{}",
        sent.stderr()
    );

    assert!(!sent.published.borrow().is_empty() && discarded.published.borrow().is_empty());
    assert_eq!(sent.full_verdict_line(), discarded.full_verdict_line());
    assert_eq!(
        *sent.appended.borrow(),
        *discarded.appended.borrow(),
        "gate.log"
    );
    assert_eq!(sent.tsd.borrow().len(), 1);
    let row = |f: &Fake| f.tsd.borrow()[0].clone();
    assert_eq!(row(&sent), row(&discarded), "the gate-run row");
    crate::publish::send(
        Err(spira_pub::PubError::Unreachable { why: "x".into() }),
        &sent.published.borrow(),
    );
}

#[test_id(tcldycw)]
#[test]
fn a_trial_that_ran_no_testenv_takes_no_sender_from_what_its_tests_print() {
    let printed = crate::stopped::Stopped {
        sig: 9,
        by_pid: Some(1),
        cmd: "kill".into(),
        cgroup: "x".into(),
    };
    let f = flip_fake_with(
        &format!("VERDICT RED ran=1 red=1 {}", printed.verdict_field()),
        Ok(vec![]),
    );

    f.run();

    let result = published(&f, "gate/spira/sp-a");
    assert_eq!(
        result.get("killed_by"),
        Some(&serde_json::Value::Null),
        "{result}"
    );
}

// ---- a cancelled run's red tests

const RED_STATUSES: [&str; 2] = ["FAIL", "SIGTERM"];
/// Every status a cut run can show that is recorded as `fail` or `timeout`.
const CUT_STATUSES: [&str; 3] = ["FAIL", "SIGTERM", "TIMEOUT"];

fn red_output(status: &str) -> String {
    format!("     {status} [   0.010s] (1/1) gate t::t0aaaaa\n     Summary [   0.010s] 1 test run: 0 passed, 1 failed, 0 skipped")
}

fn cancelled_red_fake(status: &str, endpoint: &str) -> Fake {
    let f = flip_fake_with(&red_output(status), Ok(vec![]));
    f.cancel_during_tests.set(true);
    *f.otlp_endpoint.borrow_mut() = endpoint.to_string();
    f
}

fn outcomes(collector: &spira_otel::fixture::Collector) -> Vec<String> {
    collector
        .events()
        .iter()
        .map(|r| match r.attr("outcome") {
            Some(spira_otel::logs::Attr::Str(s)) => s.clone(),
            other => panic!("outcome: {other:?} in {r:?}"),
        })
        .collect()
}

#[test_id(tse9fqc)]
#[test]
fn a_cancelled_run_publishes_its_result_and_no_red_test() {
    for status in CUT_STATUSES {
        let f = cancelled_red_fake(status, "");

        assert_eq!(f.run(), NOVERDICT, "{}", f.stderr());

        assert!(
            f.verdict_line().contains("reason=cancelled"),
            "{}",
            f.verdict_line()
        );
        let topics: Vec<String> = f.published.borrow().iter().map(|m| m.0.clone()).collect();
        assert_eq!(topics, ["gate/spira/sp-a"], "{status}");
    }
}

#[test_id(tvi0guz)]
#[test]
fn a_cancelled_run_records_no_test_as_failed() {
    for status in CUT_STATUSES {
        let collector = spira_otel::fixture::Collector::start();
        let f = cancelled_red_fake(status, collector.addr());
        let passed = "        PASS [   0.010s] (1/2) gate t::t0bbbbb\n";
        f.unit_runs.borrow_mut().insert(
            (MERGE_SHA.into(), "test"),
            (101, format!("{passed}{}", red_output(status))),
        );

        assert_eq!(f.run(), NOVERDICT, "{}", f.stderr());

        assert!(
            f.verdict_line().contains("reason=cancelled"),
            "{}",
            f.verdict_line()
        );
        assert_eq!(
            outcomes(&collector),
            ["pass"],
            "{status}: what finished before the cancel is still recorded"
        );
    }
}

#[test_id(te7o8v5)]
#[test]
fn a_red_run_nobody_cancelled_publishes_and_records_the_red_test() {
    for status in RED_STATUSES {
        let collector = spira_otel::fixture::Collector::start();
        let red = red_output(status);
        let f = rerun_fake(&red, Some(&red));
        *f.otlp_endpoint.borrow_mut() = collector.addr().to_string();

        assert_eq!(f.run(), FAIL, "{status}: {}", f.stderr());

        assert!(
            f.verdict_line().contains("reason=branch-red"),
            "{}",
            f.verdict_line()
        );
        published(&f, "test/t0aaaaa/red");
        assert_eq!(outcomes(&collector), ["fail"], "{status}");
    }
}

// ---------------------------------------------------------------------------- test.result events

const THREE_TESTS: &str = "        PASS [   0.250s] ( 1/2) spira-config a::t0aaaaa\n        FAIL [   4.500s] ( 2/2) spira-config a::no_id\n     Summary [   4.750s] 2 tests run: 1 passed, 1 failed, 0 skipped\n        FAIL [   4.500s] ( 2/2) spira-config a::no_id\ngate-substep unit secs=5\n        PASS [   1.000s] ( 1/1) queue::round b::t0bbbbb\n     Summary [   1.000s] 1 test run: 1 passed, 0 skipped\ngate-substep integration secs=1\n";

const LS_TREE: &str = "040000 tree g1\tgate\n040000 tree c1\tspira-config\n040000 tree q1\tqueue\n100644 blob l1\tCargo.lock\n";

fn tested_fake(endpoint: &str) -> Fake {
    let f = unit_fake(&["spira-config/src/lib.rs"]);
    f.put_var("SPIRA_GATE_BEAD", "sp-a");
    *f.otlp_endpoint.borrow_mut() = endpoint.to_string();
    *f.ls_tree_inputs.borrow_mut() = LS_TREE.to_string();
    f.unit_runs
        .borrow_mut()
        .insert((MERGE_SHA.into(), "test"), (0, THREE_TESTS.into()));
    f
}

#[test_id(th6gwcc)]
#[test]
fn a_gates_test_step_sends_one_test_result_event_per_test_with_its_crates_input_hash() {
    let collector = spira_otel::fixture::Collector::start();
    let f = tested_fake(collector.addr());
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    let got = collector.events();
    assert_eq!(got.len(), 3, "{got:?}");
    let meta = metadata_json(&[
        ("gate", &[]),
        ("spira-config", &[]),
        ("queue", &["spira-config"]),
    ]);
    let members: Vec<_> = crate::compose::parse_metadata(&meta)
        .unwrap()
        .iter()
        .map(spira_config::input_hash::Member::from)
        .collect();
    let hashes = spira_config::input_hash::input_hashes(&members, LS_TREE);
    assert_ne!(hashes["queue"], hashes["spira-config"]);
    let want = [
        ("t0aaaaa", "a::t0aaaaa", "spira-config", "unit", "pass", 250),
        ("", "a::no_id", "spira-config", "unit", "fail", 4500),
        (
            "t0bbbbb",
            "b::t0bbbbb",
            "queue",
            "integration",
            "pass",
            1000,
        ),
    ];
    let verdict_key = f
        .written
        .borrow()
        .iter()
        .find(|(_, c)| c.contains("compose=unit"))
        .and_then(|(p, _)| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap();
    for (r, (id, name, krate, tier, outcome, ms)) in got.iter().zip(want) {
        assert_eq!(
            (r.body.as_str(), r.service.as_str()),
            ("test.result", "spira-gate")
        );
        let text = |k: &str| match r.attr(k) {
            Some(spira_otel::logs::Attr::Str(s)) => s.clone(),
            other => panic!("{k}: {other:?} in {r:?}"),
        };
        assert_eq!(
            [
                text("test_id"),
                text("name"),
                text("crate"),
                text("tier"),
                text("outcome")
            ],
            [id, name, krate, tier, outcome]
        );
        assert_eq!(
            r.attr("duration_ms"),
            Some(&spira_otel::logs::Attr::Int(ms))
        );
        assert_eq!(r.attr("load1"), None);
        assert_eq!(text("input_hash"), hashes[krate]);
        assert_eq!(
            [
                text("source"),
                text("gate"),
                text("bead"),
                text("repo"),
                text("tree")
            ],
            [
                "gate".to_string(),
                verdict_key.clone(),
                "sp-a".into(),
                "spira".into(),
                "mergedtree".into()
            ]
        );
        assert_eq!(text("runner"), crate::telemetry::host());
    }
}

#[test_id(tv3r03f)]
#[test]
fn an_empty_otlp_endpoint_sends_nothing_and_leaves_the_verdict_and_meter_as_they_were() {
    let collector = spira_otel::fixture::Collector::start();
    let on = tested_fake(collector.addr());
    assert_eq!(on.run(), PASS);
    let off = tested_fake("");
    assert_eq!(off.run(), PASS);
    assert_eq!(
        collector.events().len(),
        3,
        "positive control: only the configured gate sent"
    );
    assert_eq!(off.full_verdict_line(), on.full_verdict_line());
    assert_eq!(meter(&off), meter(&on));
    assert!(
        meter(&off).contains(
            " unit_tests=2 unit_slowest=spira-config/a::no_id:4.5,spira-config/a::t0aaaaa:0.25"
        ),
        "{}",
        meter(&off)
    );
}

#[test_id(tkb5ea2)]
#[test]
fn a_collector_that_is_down_leaves_the_verdict_a_pass_and_says_what_was_lost() {
    let down = "127.0.0.1:0".to_string();
    let f = tested_fake(&down);
    assert_eq!(f.run(), PASS);
    assert!(
        f.stderr()
            .contains("gate: 3 test.result record(s) not sent"),
        "{}",
        f.stderr()
    );
    assert!(
        f.full_verdict_line().starts_with("gate: VERDICT=PASS"),
        "the verdict line stays last: {}",
        f.stderr()
    );
}

fn argv(words: &[&str]) -> Vec<String> {
    words.iter().map(|w| w.to_string()).collect()
}

#[test_id(t76jwfb)]
#[test]
fn only_a_leading_help_flag_asks_for_help() {
    for words in [&["--help"][..], &["-h"]] {
        assert!(crate::asks_help(&argv(words)), "{words:?}");
    }
    for words in [
        &["status"][..],
        &["fences"],
        &["--home", "d", "b"],
        &["--definition"],
        &["spira/sp-a", "spira"],
        &[],
    ] {
        assert!(!crate::asks_help(&argv(words)), "{words:?}");
    }
}

#[test_id(tzouqet)]
#[test]
fn usage_names_every_form_main_dispatches() {
    for form in [
        "<branch> [repo-name]",
        "--home",
        "--release-bins",
        "--definition",
        "gate fences",
        "gate fixture-config",
        "gate spawn-tally",
        "gate fence-run",
        "gate status",
        "gate cancel",
    ] {
        assert!(
            crate::USAGE.contains(form),
            "{form} missing from {}",
            crate::USAGE
        );
    }
}

const THREE_BINARIES: &str = "  Executable unittests src/lib.rs (target/debug/deps/a-1)\n  Executable unittests src/main.rs (target/debug/deps/b-2)\n  Executable tests/it.rs (target/debug/deps/c-3)";

#[test_id(tt8rf9p)]
#[test]
fn a_unit_trials_row_and_metrics_carry_what_each_compile_phase_wrote_and_the_binaries_it_linked() {
    let f = tree_tools_unit_fake();
    f.unit_runs
        .borrow_mut()
        .insert((MERGE_SHA.into(), "build"), (0, THREE_BINARIES.into()));
    // before/after pairs of the tools step, then the bins build step and the `--no-run` step, which sum into `build`.
    f.writes
        .borrow_mut()
        .extend([100, 1_100, 1_100, 2_100, 2_100, 6_100]);
    f.dir_sizes.borrow_mut().extend([10, 50, 50, 70, 70, 250]);
    f.reused.set(2);
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    let v = tsd_row(&f);
    assert_eq!(v["compile_meter"], "read", "{v}");
    assert_eq!(
        (
            v["tools_written_bytes"].as_u64(),
            v["build_written_bytes"].as_u64()
        ),
        (Some(1_000), Some(5_000))
    );
    assert_eq!(
        (
            v["tools_dir_growth_bytes"].as_u64(),
            v["build_dir_growth_bytes"].as_u64()
        ),
        (Some(40), Some(200))
    );
    assert_eq!(v["test_binaries_linked"].as_u64(), Some(1));
    assert_eq!(v["test_binaries_reused"].as_u64(), Some(2));
    let log = meter(&f);
    assert!(log.contains(" tools_written_bytes=1000 build_written_bytes=5000 tools_dir_growth_bytes=40 build_dir_growth_bytes=200 test_binaries_linked=1 test_binaries_reused=2"), "{log}");
    let pushed = f.pushed_runs.borrow();
    assert_eq!(pushed.len(), 1);
    assert_eq!(
        crate::telemetry::compile_samples(&pushed[0]),
        vec![
            ("tools", crate::telemetry::COMPILE_WRITTEN_BYTES, 1_000.0),
            ("tools", crate::telemetry::COMPILE_DIR_GROWTH_BYTES, 40.0),
            ("build", crate::telemetry::COMPILE_WRITTEN_BYTES, 5_000.0),
            ("build", crate::telemetry::COMPILE_DIR_GROWTH_BYTES, 200.0),
        ]
    );
    assert_eq!(pushed[0].test_binaries_linked, Some(1));
}

#[test_id(tkgzx47)]
#[test]
fn a_compile_whose_bytes_cannot_be_read_says_unreadable_and_reports_no_number() {
    let f = tree_tools_unit_fake();
    f.unit_runs
        .borrow_mut()
        .insert((MERGE_SHA.into(), "build"), (0, THREE_BINARIES.into()));
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    let v = tsd_row(&f);
    assert_eq!(v["compile_meter"], "unreadable");
    assert!(
        v["build_written_bytes"].is_null()
            && v["tools_written_bytes"].is_null()
            && v["build_dir_growth_bytes"].is_null()
    );
    assert!(
        meter(&f).contains(" build_written_bytes=unread"),
        "{}",
        meter(&f)
    );
}

#[test_id(tg2vazp)]
#[test]
fn a_trial_with_no_compile_phase_carries_no_byte_fields() {
    let f = Fake::new();
    *f.mode.borrow_mut() = Ok(GateMode::Fences);
    f.writes.borrow_mut().extend([1, 2, 3, 4]);
    f.dir_sizes.borrow_mut().extend([1, 2, 3, 4]);
    f.run();
    let v = tsd_row(&f);
    assert_eq!(v["compile_meter"], "");
    for k in [
        "tools_written_bytes",
        "build_written_bytes",
        "tools_dir_growth_bytes",
        "build_dir_growth_bytes",
        "test_binaries_linked",
        "test_binaries_reused",
    ] {
        assert!(v[k].is_null(), "{k}: {v}");
    }
    assert!(
        !meter(&f).contains("compile_meter") && !meter(&f).contains("written_bytes"),
        "{}",
        meter(&f)
    );
    assert_eq!(f.writes.borrow().len(), 4, "nothing was read");
}

// ---------------------------------------------------------------- why a kept directory compiled

const DIRTY_BUILD: &str = "       Dirty spira-config v0.1.0 (/t/spira-config): the file `spira-config/src/lib.rs` has changed (1.5s, 1s after last build at 0.5s)
   Compiling spira-config v0.1.0 (/t/spira-config)
     Running `rustc --crate-name spira_config`
       Dirty queue v0.1.0 (/t/queue): the dependency `spira_config` was rebuilt
   Compiling queue v0.1.0 (/t/queue)
   Compiling runtime v0.1.0 (/t/runtime)";

const DIRTY_REASONS: &str = "cargo_named_no_reason=runtime;the_dependency_`spira_config`_was_rebuilt=queue;the_file_`spira-config/src/lib.rs`_has_changed=spira-config";

fn dirty_builds(f: &Fake, secs: u64) {
    f.phase_secs.set(secs);
    f.unit_runs
        .borrow_mut()
        .insert((MERGE_SHA.into(), "build"), (0, DIRTY_BUILD.into()));
}

fn warm(f: &Fake) {
    *f.warm_line.borrow_mut() = Some("c0ffee (3 unchanged files aged)".into());
}

fn token(f: &Fake, key: &str) -> Option<String> {
    meter(f)
        .split_whitespace()
        .find_map(|t| t.strip_prefix(&format!("{key}=")).map(String::from))
}

#[test_id(tlpp18h)]
#[test]
fn a_warm_units_long_build_names_each_rebuilt_package_with_cargos_reason() {
    let f = unit_fake(&["spira-config/src/lib.rs"]);
    warm(&f);
    dirty_builds(&f, 75);
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    let want = format!("75s;{DIRTY_REASONS}");
    assert_eq!(
        token(&f, "rebuilt_build"),
        Some(want.clone()),
        "{}",
        meter(&f)
    );
    assert_eq!(
        tsd_row(&f)["rebuilt"],
        format!("rebuilt_build={want}"),
        "{}",
        meter(&f)
    );
}

#[test_id(t2j7pg2)]
#[test]
fn a_warm_units_long_tools_build_is_explained_under_the_tools_phase() {
    let f = tree_tools_unit_fake();
    warm(&f);
    dirty_builds(&f, 75);
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert_eq!(
        token(&f, "rebuilt_tools"),
        Some(format!("75s;{DIRTY_REASONS}")),
        "{}",
        gate_log(&f)
    );
}

#[test_id(tjq4omp)]
#[test]
fn a_unit_in_its_builders_directory_explains_its_long_build() {
    let f = builder_fake();
    dirty_builds(&f, 75);
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert!(meter(&f).contains(" build_dir=builder "), "{}", meter(&f));
    assert_eq!(
        token(&f, "rebuilt_build"),
        Some(format!("75s;{DIRTY_REASONS}")),
        "{}",
        meter(&f)
    );
}

#[test_id(tndc1ax)]
#[test]
fn a_long_compile_inside_a_fence_step_is_explained_under_the_steps_name() {
    let f = unit_fake(&["spira-config/src/lib.rs"]);
    warm(&f);
    f.runs.borrow_mut().insert(
        MERGE_SHA.into(),
        (0, "gate-compile spawn-tally secs=75 units=why=gate".into()),
    );
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert_eq!(
        token(&f, "rebuilt_spawn-tally"),
        Some("75s;why=gate".into()),
        "{}",
        meter(&f)
    );
}

#[test_id(t1s8ehn)]
#[test]
fn a_red_warm_builds_output_keeps_the_compilers_error_and_loses_the_verbose_lines() {
    for f in [
        unit_fake(&["spira-config/src/lib.rs"]),
        tree_tools_unit_fake(),
    ] {
        warm(&f);
        f.unit_runs.borrow_mut().insert(
            (MERGE_SHA.into(), "build"),
            (
                101,
                format!("{DIRTY_BUILD}\nerror: could not compile `queue`"),
            ),
        );
        assert_eq!(f.run(), FAIL, "{}", f.stderr());
        let said = f.stderr();
        assert!(said.contains("error: could not compile `queue`"), "{said}");
        assert!(
            !said.contains("Dirty ") && !said.contains("Running `"),
            "{said}"
        );
    }
}

#[test_id(tr22nrr)]
#[test]
fn a_cold_unit_and_a_warm_one_within_the_threshold_write_no_explanation() {
    let cold = unit_fake(&["spira-config/src/lib.rs"]);
    dirty_builds(&cold, 75);
    let quick = unit_fake(&["spira-config/src/lib.rs"]);
    warm(&quick);
    dirty_builds(&quick, 60);
    let raised = unit_fake(&["spira-config/src/lib.rs"]);
    raised.put_var("SPIRA_GATE_REBUILD_EXPLAIN_SECS", "100");
    warm(&raised);
    dirty_builds(&raised, 75);
    for f in [&cold, &quick, &raised] {
        assert_eq!(f.run(), PASS, "{}", f.stderr());
        assert!(!meter(f).contains("rebuilt_"), "{}", meter(f));
        assert!(tsd_row(f).get("rebuilt").is_none());
    }
}

const VERBOSE_NOISE: &str = "       Fresh serde v1.0.0\n     Running `rustc --crate-name queue`\n";

fn test_phase_run(compile: &str, fin: &str) -> Fake {
    let (f, verdict) = test_phase_exiting(0, compile, fin);
    assert_eq!(verdict, PASS, "{}", f.stderr());
    f
}

fn test_phase_exiting(rc: i32, compile: &str, fin: &str) -> (Fake, i32) {
    let f = unit_fake(&["spira-config/src/lib.rs"]);
    warm(&f);
    f.phase_secs.set(300);
    let out = format!("{compile}{SPLIT_FIN} {fin}\n        PASS [   0.250s] (1/1) queue t::a\n     Summary [   1.000s] 1 test run: 1 passed, 0 skipped\ngate-substep unit secs=250\n");
    f.unit_runs
        .borrow_mut()
        .insert((MERGE_SHA.into(), "test"), (rc, out));
    let verdict = f.run();
    (f, verdict)
}

#[test_id(t11jkuj)]
#[test]
fn a_recompiling_test_phase_names_each_package_it_compiled_with_cargos_reason() {
    for (fin, secs) in [("3m 27s", 207), ("45.00s", 45)] {
        let f = test_phase_run(&format!("{DIRTY_BUILD}\n"), fin);
        let want = format!("{secs}s;{DIRTY_REASONS}");
        assert_eq!(
            token(&f, "rebuilt_test"),
            Some(want.clone()),
            "{}",
            meter(&f)
        );
        let row = tsd_row(&f)["rebuilt"].to_string();
        assert!(row.contains(&format!("rebuilt_test={want}")), "{row}");
    }
    let f = test_phase_run(&format!("{DIRTY_BUILD}\n"), "12.00s");
    assert_eq!(token(&f, "rebuilt_test"), None, "{}", meter(&f));
}

#[test_id(t8svxvn)]
#[test]
fn a_verbose_test_phase_reads_as_the_same_phase_printed_quiet() {
    let compiling = "   Compiling queue v0.1.0 (/t/queue)\n";
    let quiet = test_phase_run(compiling, "3m 27s");
    let verbose = test_phase_run(
        &format!("{VERBOSE_NOISE}{DIRTY_BUILD}\n{compiling}"),
        "3m 27s",
    );
    for key in ["phases", "unit_run_secs", "unit_tests"] {
        assert!(token(&quiet, key).is_some(), "{key}: {}", meter(&quiet));
        assert_eq!(token(&verbose, key), token(&quiet, key), "{key}");
    }
    let (red, verdict) =
        test_phase_exiting(100, &format!("{VERBOSE_NOISE}{DIRTY_BUILD}\n"), "3m 27s");
    assert_ne!(verdict, PASS);
    let said = red.stderr();
    assert!(said.contains("Compiling queue"), "{said}");
    for noise in ["Dirty ", "Fresh ", "Running `"] {
        assert!(!said.contains(noise), "{noise}: {said}");
    }
}

// ------------------------------------------------------------ an operator-registered check policy

const POLICY_LINT: &str =
    "[[check]]\nname = \"lint\"\nargv = [\"registered-lint\"]\nimage = \"i\"\n";

fn policy_of(text: &str) -> spira_config::check_policy::CheckPolicy {
    spira_config::check_policy::CheckPolicy::parse("spira", text).unwrap()
}

/// A repository with a registered policy and a tree that declares nothing at all.
fn policy_gated(text: &str) -> Fake {
    let f = hex_fake();
    *f.policy.borrow_mut() = Ok(Some(policy_of(text)));
    f.ctx.borrow_mut().as_mut().unwrap().gate_cmd = String::new();
    f
}

fn red_policy_check(f: &Fake) {
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, String::new()));
    f.tier_events
        .borrow_mut()
        .insert(MERGE_SHA.into(), "1 suite lint RED\n".into());
    f.tier_events
        .borrow_mut()
        .insert(BASE.into(), "1 suite lint ok\n".into());
}

#[test_id(tz8q1kn)]
#[test]
fn a_failing_registered_check_fails_a_tree_with_no_declaration() {
    let f = policy_gated(POLICY_LINT);
    red_policy_check(&f);
    assert_eq!(f.run(), FAIL, "{}", f.stderr());
    let line = f.full_verdict_line();
    assert!(
        line.contains("reason=branch-red")
            && line.contains("suite=lint")
            && line.contains(" ran=policy:lint"),
        "{line}"
    );
    assert!(
        testenv_calls(&f)[0].contains("\"$SPIRA_GATE_REPO_NAME\""),
        "{:?}",
        testenv_calls(&f)
    );
    assert_eq!(f.env_of(0, "SPIRA_GATE_REPO_NAME"), "spira");
}

#[test_id(tqm7bd3)]
#[test]
fn a_failing_registered_check_fails_a_tree_that_brings_its_own_passing_gate() {
    let f = policy_gated(POLICY_LINT);
    red_policy_check(&f);
    f.blobs
        .borrow_mut()
        .insert(format!("{MERGE_SHA}:gate.steps"), b"step true\n".to_vec());
    f.blobs.borrow_mut().insert(
        format!("{MERGE_SHA}:.spira/testenv.toml"),
        b"ci_entry = \"x\"\ndefault = [\"other\"]\n[tier.other]\ncmd = \"true\"\n".to_vec(),
    );
    assert_eq!(f.run(), FAIL, "{}", f.stderr());
    assert!(
        f.verdict_line().contains("suite=lint"),
        "{}",
        f.verdict_line()
    );
    assert!(
        f.cmds.borrow().iter().all(|c| !c.contains("step true")),
        "{:?}",
        f.cmds.borrow()
    );
}

#[test_id(tlr0w6e)]
#[test]
fn a_registered_check_red_on_the_landing_ref_too_is_base_fail() {
    let f = policy_gated(POLICY_LINT);
    for rev in [MERGE_SHA, BASE] {
        f.runs.borrow_mut().insert(rev.into(), (1, String::new()));
        f.tier_events
            .borrow_mut()
            .insert(rev.into(), "1 suite lint RED\n".into());
    }
    assert_eq!(f.run(), BASEFAIL, "{}", f.stderr());
    assert_eq!(f.checkouts.borrow().last().map(String::as_str), Some(BASE));
}

/// A second gate over the same facts, handed what the first one wrote.
fn after_a_pass_under(first: &Fake, second_policy: &str, tree: &str) -> (i32, String) {
    assert_eq!(first.run(), PASS, "{}", first.stderr());
    let second = policy_gated(second_policy);
    *second.merge.borrow_mut() = Merge::Clean(tree.into());
    second.clock.set(1_000_100);
    for (p, c) in first.written.borrow().iter() {
        second.files.borrow_mut().insert(p.clone(), c.clone());
    }
    let rc = second.run();
    (rc, second.full_verdict_line())
}

#[test_id(tcn4vs9)]
#[test]
fn a_registered_pass_is_answered_from_the_cache_until_the_policy_or_the_tree_changes() {
    let held = policy_gated(POLICY_LINT);
    held.ctx.borrow_mut().as_mut().unwrap().land = "hold".into();
    let changed_for_hold = POLICY_LINT.replace("registered-lint", "other-lint");
    let (rc, line) = after_a_pass_under(&held, &changed_for_hold, HEX_TREE);
    assert_eq!(rc, PASS);
    assert!(
        line.contains("reason=pass"),
        "a tip held under another policy is judged again: {line}"
    );
    let (rc, line) = after_a_pass_under(&policy_gated(POLICY_LINT), POLICY_LINT, HEX_TREE);
    assert_eq!(rc, PASS);
    assert!(line.contains("reason=cached"), "{line}");

    let changed = POLICY_LINT.replace("registered-lint", "registered-lint\", \"--strict");
    let (rc, line) = after_a_pass_under(&policy_gated(POLICY_LINT), &changed, HEX_TREE);
    assert_eq!(rc, PASS);
    assert!(
        line.contains("reason=pass"),
        "a changed check is judged again: {line}"
    );

    let other_tree = "fedcba9876543210fedcba9876543210fedcba98";
    let (rc, line) = after_a_pass_under(&policy_gated(POLICY_LINT), POLICY_LINT, other_tree);
    assert_eq!(rc, PASS);
    assert!(
        line.contains("reason=pass"),
        "a different tree is judged again: {line}"
    );
}

fn fixture_policy(path: &std::path::Path, digest: &str) -> String {
    format!(
        "[[check]]\nname = \"lint\"\nargv = [\"registered-lint\"]\nimage = \"i\"\nfixtures = [\"data\"]\n[[fixture]]\nname = \"data\"\npath = \"{}\"\nsha256 = \"{digest}\"\n",
        path.display()
    )
}

const POLICY_PINNED: &str = "[[check]]\nname = \"lint\"\nargv = [\"registered-lint\"]\nimage = \"i@sha256:1111111111111111111111111111111111111111111111111111111111111111\"\n";

fn profiled(text: &str) -> String {
    format!("isolation = \"offline\"\n{text}")
}

#[test_id(talpfll)]
#[test]
fn a_changed_isolation_profile_alone_makes_the_next_gate_judge_again() {
    let on = profiled(POLICY_PINNED);
    for (first, second) in [(POLICY_PINNED, on.as_str()), (on.as_str(), POLICY_PINNED)] {
        let (rc, line) = after_a_pass_under(&policy_gated(first), second, HEX_TREE);
        assert_eq!(rc, PASS);
        assert!(line.contains("reason=pass"), "{line}");
    }
    let (rc, line) = after_a_pass_under(&policy_gated(&on), &on, HEX_TREE);
    assert_eq!(rc, PASS);
    assert!(line.contains("reason=cached"), "control: {line}");
}

#[test_id(tsxuapd)]
#[test]
fn an_absent_image_under_the_profile_is_no_verdict_and_no_check_starts() {
    let f = policy_gated(&profiled(POLICY_PINNED));
    let said = "batch: container backend docker: the image i@sha256:1111 is not on the host; no check started\nVERDICT FAULT rc=2 ran=0 reason=container-backend\n";
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (NOVERDICT, said.into()));
    assert_eq!(f.run(), NOVERDICT, "{}", f.stderr());
    assert!(f.stderr().contains("is not on the host"), "{}", f.stderr());
    assert_eq!(testenv_calls(&f).len(), 1, "no base trial, no rerun");
    assert!(cert_written(&f).is_none());
    assert!(
        !f.verdict_line().contains("branch-red"),
        "{}",
        f.verdict_line()
    );
}

#[test_id(txe5hj2)]
#[test]
fn a_changed_registered_fixture_digest_alone_makes_the_next_gate_judge_again() {
    let d = testkit::TempDir::new("gate-policy-digest");
    std::fs::write(d.path().join("data"), "one").unwrap();
    let one = spira_config::check_policy::digest_path(&d.path().join("data")).unwrap();
    let first = policy_gated(&fixture_policy(&d.path().join("data"), &one));
    assert_eq!(first.run(), PASS, "{}", first.stderr());
    std::fs::write(d.path().join("data"), "two").unwrap();
    let two = spira_config::check_policy::digest_path(&d.path().join("data")).unwrap();
    let second = policy_gated(&fixture_policy(&d.path().join("data"), &two));
    second.clock.set(1_000_100);
    for (p, c) in first.written.borrow().iter() {
        second.files.borrow_mut().insert(p.clone(), c.clone());
    }
    assert_eq!(second.run(), PASS, "{}", second.stderr());
    assert!(
        second.verdict_line().contains("reason=pass"),
        "{}",
        second.verdict_line()
    );
}

#[test_id(t3wy0au)]
#[test]
fn a_fixture_of_another_digest_is_no_verdict_naming_it_and_no_check_starts() {
    let d = testkit::TempDir::new("gate-policy-fixture");
    std::fs::write(d.path().join("data"), "content").unwrap();
    let wrong = "1".repeat(64);
    let f = policy_gated(&fixture_policy(&d.path().join("data"), &wrong));
    assert_eq!(f.run(), NOVERDICT, "{}", f.stderr());
    let actual = spira_config::check_policy::digest_path(&d.path().join("data")).unwrap();
    assert!(
        f.verdict_line().contains("reason=fixture"),
        "{}",
        f.verdict_line()
    );
    assert!(
        f.stderr().contains("fixture data")
            && f.stderr().contains(&wrong)
            && f.stderr().contains(&actual),
        "{}",
        f.stderr()
    );
    assert!(testenv_calls(&f).is_empty() && cert_written(&f).is_none());
    let missing = policy_gated(&fixture_policy(&d.path().join("gone"), &wrong));
    assert_eq!(missing.run(), NOVERDICT);
    assert!(missing.stderr().contains("fixture data") && testenv_calls(&missing).is_empty());
}

#[test_id(ty1ml7p)]
#[test]
fn a_policy_that_cannot_be_read_is_no_verdict_and_the_trees_own_tiers_do_not_run() {
    let f = testenv_gated(DECLARED_CI);
    *f.policy.borrow_mut() = Err("surprise field".into());
    assert_eq!(f.run(), NOVERDICT, "{}", f.stderr());
    assert!(
        f.verdict_line().contains("reason=policy"),
        "{}",
        f.verdict_line()
    );
    assert!(f.stderr().contains("surprise field"), "{}", f.stderr());
    assert!(testenv_calls(&f).is_empty() && f.cmds.borrow().is_empty());
}

#[test_id(th6ps2c)]
#[test]
fn a_pass_records_the_policy_identity_and_each_fixtures_digest_in_its_certificate_and_line() {
    let d = testkit::TempDir::new("gate-policy-cert");
    std::fs::write(d.path().join("data"), "content").unwrap();
    let digest = spira_config::check_policy::digest_path(&d.path().join("data")).unwrap();
    let text = fixture_policy(&d.path().join("data"), &digest);
    let f = policy_gated(&text);
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    let id = policy_of(&text).identity();
    assert!(
        f.full_verdict_line()
            .ends_with(&format!(" ran=policy:lint policy={id}")),
        "{}",
        f.full_verdict_line()
    );
    let cert = crate::cert::certifies(&cert_written(&f).unwrap(), "spira", HEX_TREE).unwrap();
    assert_eq!(cert.policy, id);
    assert_eq!(cert.fixtures, [("data".to_string(), digest)]);
    assert!(f
        .written
        .borrow()
        .iter()
        .any(|(_, c)| c.contains(&format!("policy={id}\ncompose="))));
}

#[test_id(tj3kv8z)]
#[test]
fn the_definition_of_a_policy_repository_names_the_policy_and_needs_no_declaration() {
    use spira_config::gate_source::DefinitionSource;
    let f = policy_gated(POLICY_LINT);
    let a = crate::engine::definition_answer(&f, Some("spira")).unwrap();
    assert_eq!(a.source, DefinitionSource::Policy);
    assert!(a.command.contains("testenv"), "{}", a.command);
    *f.policy.borrow_mut() = Err("surprise".into());
    assert!(crate::engine::definition_answer(&f, Some("spira"))
        .unwrap_err()
        .contains("surprise"));
}

#[test_id(te4zg0u)]
#[test]
fn a_fence_that_could_not_run_for_a_cause_outside_the_tree_is_a_no_verdict_naming_it() {
    let f = fences_fake(&["spira/metrics/grafana/dashboards/x.json"]);
    let out = "grafana-load: could not run: the Grafana plugin victoriametrics-logs-datasource 0.33.1 is not installed under /m/grafana/plugins\ngrafana-load: the live unit installs it on its first start";
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (75, out.into()));
    assert_eq!(f.run(), NOVERDICT, "{}", f.stderr());
    let vl = f.full_verdict_line();
    assert!(
        !vl.contains("branch-red") && !f.stderr().contains("branch-red"),
        "{vl}"
    );
    let said = f.stderr();
    assert!(said.contains("the grafana-load fence could not run — the Grafana plugin victoriametrics-logs-datasource 0.33.1 is not installed"), "{said}");
    assert!(
        said.contains("the live unit installs it on its first start"),
        "{said}"
    );
    assert!(
        !meter(&f).contains("base-fences"),
        "no base trial: {}",
        meter(&f)
    );

    let g = fences_fake(&["spira/metrics-stack.sh"]);
    g.runs.borrow_mut().insert(
        MERGE_SHA.into(),
        (
            75,
            "metrics-ready: could not run: podman has no docker.io/x for grafana and the fence pulls nothing".into(),
        ),
    );
    assert_eq!(g.run(), NOVERDICT, "{}", g.stderr());
    assert!(
        g.stderr()
            .contains("the metrics-ready fence could not run — podman has no docker.io/x"),
        "{}",
        g.stderr()
    );
}

/// A judged flip of `t::t0aaaaa` over `seed`ed fix records.
fn flip_over(seed: impl Fn(&crate::flip::MemoryRecords)) -> (Fake, i32) {
    let f = rerun_fake(RERUN_RED, Some(RERUN_GREEN));
    *f.flip_judge.borrow_mut() = flip_ruling(FlipCall::Test);
    seed(&f.records);
    let rc = f.run();
    (f, rc)
}

#[test_id(t0wgpxh)]
#[test]
fn a_flip_of_a_test_with_an_open_fix_item_writes_its_row_on_that_item_and_files_nothing() {
    let (f, rc) = flip_over(|r| {
        r.rows
            .borrow_mut()
            .push(("test:t0aaaaa".into(), "sp-hand".into()));
        r.item("sp-hand", "", "READY");
    });
    assert_eq!(rc, PASS, "{}", f.stderr());
    assert!(f.fix_beads.borrow().is_empty());
    assert_eq!(f.registry_rows.borrow()[0].1, "sp-hand");
    assert!(f.stderr().contains("fix bead sp-hand"), "{}", f.stderr());
}

#[test_id(t9ibaux)]
#[test]
fn a_gate_flip_of_a_test_whose_fix_item_landed_files_one_that_the_next_flip_reuses() {
    let (f, rc) = flip_over(|r| r.item("sp-done", "test:t0aaaaa", "LANDED"));
    assert_eq!(rc, PASS, "{}", f.stderr());
    assert_eq!(f.fix_beads.borrow().len(), 1);
    assert_eq!(f.registry_rows.borrow()[0].1, "sp-fix1");
    let filed: Vec<String> = f
        .records
        .items
        .borrow()
        .iter()
        .map(|i| i.0.clone())
        .collect();
    assert_eq!(filed, ["sp-done", "sp-fix1"]);
    let again = rerun_fake(RERUN_RED, Some(RERUN_GREEN));
    *again.flip_judge.borrow_mut() = flip_ruling(FlipCall::Test);
    again.records.item("sp-fix1", "test:t0aaaaa", "READY");
    assert_eq!(again.run(), PASS);
    assert!(again.fix_beads.borrow().is_empty());
    assert_eq!(again.registry_rows.borrow()[0].1, "sp-fix1");
}

#[test_id(ta0trgb)]
#[test]
fn a_gate_flip_whose_records_cannot_be_read_is_flip_unrecorded_and_files_nothing() {
    let (f, rc) = flip_over(|r| r.unreadable.set(true));
    assert_eq!(rc, NOVERDICT);
    assert!(meter(&f).contains("flip-unrecorded"), "{}", meter(&f));
    assert!(f.stderr().contains("t::t0aaaaa"), "{}", f.stderr());
    assert!(f.fix_beads.borrow().is_empty() && f.registry_rows.borrow().is_empty());
}

const UNREACHED_RED: &str = "        FAIL [   0.010s] (1/1) queue t::t0aaaaa\n     Summary [   0.010s] 1 test run: 0 passed, 1 failed, 0 skipped";
const UNREACHED_GREEN: &str = "        PASS [   0.010s] (1/1) queue t::t0aaaaa\n     Summary [   0.010s] 1 test run: 1 passed, 0 failed, 0 skipped";

/// A red of `queue`'s `t::t0aaaaa`, green on the rerun, the branch touching `path`, the judge unscripted.
fn unreached_fake(paths: &[&str], again: &str) -> Fake {
    let f = rerun_fake(UNREACHED_RED, Some(again));
    *f.flip_judge.borrow_mut() = Err("the judge is not scripted".into());
    touch(&f, paths);
    f
}

#[test_id(tuhr3qa)]
#[test]
fn an_unreached_red_that_goes_green_is_settled_with_one_fix_item_and_no_row() {
    let f = unreached_fake(&["gate/src/x.rs"], UNREACHED_GREEN);
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    let said = f.stderr();
    assert!(
        said.contains("unreached") && said.contains("t::t0aaaaa") && said.contains("sp-fix1"),
        "{said}"
    );
    assert!(f.flip_asks.borrow().is_empty());
    assert!(f.registry_rows.borrow().is_empty());
    let filed = f.fix_beads.borrow();
    assert_eq!(filed.len(), 1);
    let body = &filed[0].3;
    assert!(body.contains("## The reach reading"), "{body}");
    assert!(body.contains("## Build"), "{body}");
    assert!(body.contains("FAIL") && body.contains("PASS"), "{body}");
}

#[test_id(tkq6d1m)]
#[test]
fn an_unreached_green_names_the_open_fix_item_of_its_test_and_files_nothing() {
    let f = unreached_fake(&["gate/src/x.rs"], UNREACHED_GREEN);
    f.records.item("sp-hand", "test:t0aaaaa", "READY");
    assert_eq!(f.run(), PASS, "{}", f.stderr());
    assert!(f.fix_beads.borrow().is_empty());
    assert!(f.registry_rows.borrow().is_empty());
    assert!(f.stderr().contains("sp-hand"), "{}", f.stderr());
}

#[test_id(tw8n2ze)]
#[test]
fn a_reached_red_that_goes_green_still_goes_to_the_judge_and_files_no_fix_item() {
    let f = unreached_fake(&["queue/src/x.rs"], UNREACHED_GREEN);
    assert_eq!(f.run(), FAIL, "{}", f.stderr());
    assert!(meter(&f).contains("branch-red"), "{}", meter(&f));
    assert_eq!(f.flip_asks.borrow().len(), 1);
    assert!(f.fix_beads.borrow().is_empty());
}

#[test_id(tb5y0cr)]
#[test]
fn a_red_the_reading_cannot_tell_about_still_goes_to_the_judge() {
    let f = unreached_fake(
        &["gate/src/x.rs", "spira/held-by-no-package.toml"],
        UNREACHED_GREEN,
    );
    assert_eq!(f.run(), FAIL, "{}", f.stderr());
    assert!(meter(&f).contains("branch-red"), "{}", meter(&f));
    assert_eq!(f.flip_asks.borrow().len(), 1);
    assert!(f.fix_beads.borrow().is_empty());
}

#[test_id(tz9m4va)]
#[test]
fn an_unreached_red_that_is_red_again_goes_back_and_files_nothing() {
    let f = unreached_fake(&["gate/src/x.rs"], UNREACHED_RED);
    assert_eq!(f.run(), FAIL, "{}", f.stderr());
    assert!(meter(&f).contains("branch-red"), "{}", meter(&f));
    assert!(f.fix_beads.borrow().is_empty() && f.flip_asks.borrow().is_empty());
}

fn unreached_reds(status: &str, n: usize) -> String {
    many_reds(status, n).replace("bin/t", "queue")
}

#[test_id(tr7d2ux)]
#[test]
fn unreached_flips_count_toward_the_cap_and_one_past_it_is_held_back() {
    let f = unreached_fake(&["gate/src/x.rs"], &unreached_reds("PASS", 4));
    *f.unit_runs
        .borrow_mut()
        .get_mut(&(MERGE_SHA.into(), "test"))
        .unwrap() = (101, unreached_reds("FAIL", 4));
    assert_eq!(f.run(), FAIL, "{}", f.stderr());
    assert_eq!(f.fix_beads.borrow().len(), 3);
    assert!(f.registry_rows.borrow().is_empty());
    let verdict = verdict_message(&f);
    assert!(
        verdict.contains("held back by the flip cap (3): t::t000004"),
        "{verdict}"
    );
}

#[test_id(tn3s8wf)]
#[test]
fn an_unreached_flip_whose_fix_item_cannot_be_filed_is_flip_unrecorded() {
    let f = unreached_fake(&["gate/src/x.rs"], UNREACHED_GREEN);
    f.records.unreadable.set(true);
    assert_eq!(f.run(), NOVERDICT, "{}", f.stderr());
    assert!(meter(&f).contains("flip-unrecorded"), "{}", meter(&f));
    assert!(f.fix_beads.borrow().is_empty());
}

#[test_id(tl6h1yk)]
#[test]
fn an_unreached_settled_red_beside_a_red_fence_leaves_the_fence_to_fail_the_gate() {
    let f = unreached_fake(&["gate/src/x.rs"], UNREACHED_GREEN);
    f.runs.borrow_mut().insert(
        MERGE_SHA.into(),
        (1, "gate-step RED rc=1 :: fence-f".into()),
    );
    assert_eq!(f.run(), FAIL, "{}", f.stderr());
    assert!(
        f.verdict_line().ends_with("suite=fence-f"),
        "{}",
        f.verdict_line()
    );
    assert!(f.flip_asks.borrow().is_empty());
    assert_eq!(f.fix_beads.borrow().len(), 1);
}

#[test_id(tc2e7pj)]
#[test]
fn a_green_gate_reads_no_reach_and_reruns_nothing() {
    let green = unit_fake(&["gate/src/x.rs"]);
    assert_eq!(green.run(), PASS, "{}", green.stderr());
    assert!(rerun_cmds(&green).is_empty());
    let twice = unreached_fake(&["gate/src/x.rs"], UNREACHED_RED);
    twice.run();
    let flipped = unreached_fake(&["gate/src/x.rs"], UNREACHED_GREEN);
    assert_eq!(flipped.run(), PASS, "{}", flipped.stderr());
    assert!(
        green.metadata_reads.get() <= twice.metadata_reads.get()
            && twice.metadata_reads.get() < flipped.metadata_reads.get(),
        "only a cleared red reads the graph for reach: {} {} {}",
        green.metadata_reads.get(),
        twice.metadata_reads.get(),
        flipped.metadata_reads.get()
    );
}
