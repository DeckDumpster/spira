//! A round's reds (batcher-cut DESIGN.md §4): run the pass, give each red to its mender, and do
//! what it answers; with no answer the round is held. Every effect goes through `RoundRunner`
//! (suite runs) or `RoundOps` (git, the bead store, incidents), so the whole path runs against
//! fakes in tests.

use lifecycle::mending::mender_said;
use std::collections::{BTreeMap, BTreeSet};

use crate::buildattr;
use crate::core::{Id, Member};
use crate::mender::merge_member;
use crate::unitattr::{self, PackageGraph};

/// What one poll of the main run returned: results that became final since the last poll,
/// and whether it has ended.
#[derive(Debug, Default)]
pub struct MainPoll {
    pub results: Vec<(String, bool)>,
    pub done: Option<MainEnd>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MainEnd {
    /// The suites ran (green or red).
    Ran,
    /// The round was abandoned while it ran; no verdict is owed.
    Abandoned,
    /// A member known red left the round beside the pass: the pass was stopped, not judged.
    Ejected(Vec<String>),
    /// The tree did not build (testenv rc 4): nothing to attribute suite by suite.
    WorkspaceBuild,
    /// The merged tree's own config delta does not parse or apply (the check `config-delta`):
    /// no suite ran, and the member whose merge breaks it is found without one.
    ConfigDelta,
    /// No result, job result or runner progress for the stall bound; the main run was stopped.
    Stalled {
        waiting: Vec<String>,
        idle_secs: u64,
    },
}

/// Which main run to start: the round's full corpus, or the survivors' verification of the
/// reds' suites (whose release build is the one that lands).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MainKind {
    Corpus,
    Verify,
}

pub trait RoundRunner {
    /// The members whose merges make up the round tree from here on (round order).
    fn set_members(&mut self, members: &[Member]);
    /// The base the round tree is built on, after the base moved.
    fn set_base(&mut self, sha: &str);
    fn start_main(&mut self, kind: MainKind, suites: &[String]) -> Result<(), String>;
    /// A harness fault of the main run is an error: the round is not judged.
    fn poll_main(&mut self) -> Result<MainPoll, String>;
    /// Abandon the main run that is still going and release what it holds, so `start_main` can
    /// run again.
    fn stop_main(&mut self) -> Result<(), String>;
    /// Seconds.
    fn now(&self) -> u64;
    fn wait(&mut self);
    /// Seconds without progress after which a polling wait gives up; `None` waits for ever.
    fn stall_secs(&self) -> Option<u64> {
        None
    }
    /// A mark that changes whenever the runner sees progress beyond the results it answers.
    fn progress(&mut self) -> u64 {
        0
    }
    /// The round was abandoned: nothing drives it any more, and nothing more may be launched.
    fn abandoned(&mut self) -> bool {
        false
    }
    /// The members that left the round beside this pass since the last call: each is named once.
    fn pass_ejected(&mut self) -> Vec<String> {
        vec![]
    }
    /// Each low-pass filter (lint, a fence, a test phase) that ended the corpus pass red.
    fn filter_reds(&mut self) -> Vec<FilterRed> {
        vec![]
    }
    /// Each filter red of the pass this attribution follows, when its results are at hand: they
    /// are judged from it without running the corpus again.
    fn prior_reds(&mut self) -> Vec<FilterRed> {
        vec![]
    }
    /// The suites the pass this attribution follows ran red, when its results are at hand.
    fn prior_red_suites(&mut self) -> Vec<String> {
        vec![]
    }
    /// The compiler's output of the pass this attribution follows, when that pass was red in
    /// workspace-build and kept it.
    fn prior_build_output(&mut self) -> Option<String> {
        None
    }
    /// The `ROUND-FAULT:` line of the pass this attribution follows when that pass faulted in its
    /// own setup and left no suite or phase result: nothing was judged and no mender is owed.
    fn prior_setup_fault(&mut self) -> Option<String> {
        None
    }
    /// The main run failed installing the round's tree.
    fn install_failed(&self) -> bool {
        false
    }
    /// Whether filter `name`, judging only `scope` (`unitattr::rerun_scope`), is green with exactly
    /// `members` merged onto the base: the rerun a mender asks for. `None` when it cannot be told.
    fn filter_green_in(
        &mut self,
        _name: &str,
        _scope: &[String],
        _members: &[Member],
    ) -> Option<bool> {
        None
    }
    /// Where the last rerun's full output was kept, or empty when the runner keeps none.
    fn probe_kept(&self) -> String {
        String::new()
    }
    /// Each rerun that had no verdict since the last call, as `job build members: why`.
    fn probe_faults(&mut self) -> Vec<String> {
        Vec::new()
    }
    /// The tests the last rerun failed; empty when the runner cannot say.
    fn probe_failed(&mut self) -> Vec<String> {
        Vec::new()
    }
}

/// A filter's red. It names no member: who caused it is its mender's to say.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FilterRed {
    pub name: String,
    /// The failing tests the filter's output lists, as `<STATUS> <binary> <test>` lines.
    pub failed: Vec<String>,
}

/// What the judge said about one red, as the round records it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Answer {
    pub red: String,
    /// `returned`, `flaky`, `environment`, `mended`, `unsure`, `unreached` or `none`.
    pub said: &'static str,
    pub owners: Vec<Id>,
    /// Seconds from asking about the round's reds to having every answer.
    pub secs: u64,
}

impl Answer {
    fn of(red: &str, answer: &Result<crate::mender::Failure, String>, secs: u64) -> Answer {
        use crate::mender::Outcome as Said;
        let (said, owners) = match answer {
            Err(_) => ("none", vec![]),
            Ok(f) => match f.outcome {
                Said::Returned => ("returned", f.members.clone()),
                Said::Flaky => ("flaky", vec![]),
                Said::Environment => ("environment", vec![]),
                Said::Mended => ("mended", vec![]),
                Said::Unsure => ("unsure", vec![]),
                Said::Unreached => ("unreached", vec![]),
            },
        };
        Answer {
            red: red.to_string(),
            said,
            owners,
            secs,
        }
    }
}

/// What the mender rows that ran out of time left on the members' branches.
#[derive(Debug, Default)]
pub struct Carried {
    /// The rows that expired: the rerun on `tips` decides them.
    pub reds: Vec<String>,
    pub tips: BTreeMap<Id, String>,
}

/// Everything the round does besides running suites.
pub trait RoundOps {
    fn eject(&mut self, member: &Member, suites: &[String], owner: bool) -> Result<(), String>;
    /// Ejects a member its mender returned, with the diagnosis as the reason.
    fn eject_returned(
        &mut self,
        member: &Member,
        suites: &[String],
        _why: &str,
    ) -> Result<(), String> {
        self.eject(member, suites, true)
    }
    fn eject_unmerged(&mut self, member: &Member, why: &str) -> Result<(), String> {
        self.eject_returned(member, &[], why)
    }
    fn rebuild(&mut self, survivors: &[Member]) -> Result<Vec<Member>, String>;
    /// Ejects the member a seeded run was tied to, `why` as its reason.
    fn eject_seeded(&mut self, member: &Member, why: &str) -> Result<(), String> {
        self.eject_returned(member, &[SEEDS.to_string()], why)
    }
    /// Keeps the failing test ids of a returned member's red, which its resubmit is held to.
    fn record_failing(&mut self, member: &Member, check: &str, ids: &[String]);
    fn base_moved(&mut self, members: &[Member]) -> Result<Option<(String, Vec<Member>)>, String>;
    fn package_graph(&self) -> Option<PackageGraph> {
        None
    }
    /// `kind`: `unattributed` or `attribution-stalled`. `suites` name the incident; `detail`
    /// is said in its body only.
    fn incident(&mut self, kind: &str, suites: &[String], detail: &str);
    /// The commit each member's branch stands at now; one that cannot be read is left out.
    fn branch_heads(&self, _members: &[Member]) -> BTreeMap<Id, String> {
        BTreeMap::new()
    }
    /// The members whose diff adds the file `suite`, which the base lacks.
    fn adding(&self, _suite: &str, _members: &[Id]) -> Vec<Id> {
        vec![]
    }
    /// Disables each flip a mender answered `flaky` (registry id, the mender's diagnosis as the
    /// row's reason) for the registry's hold, naming a follow-on bead for each, and puts the rows
    /// on the round's deny list; an error holds the round.
    fn disable_flips(&mut self, flips: &[(String, String)]) -> Result<(), String>;
    /// The registry ids each flip judgement of this round disabled, one entry per judgement, across its passes.
    fn flip_judgements(&self) -> Vec<Vec<String>>;
    /// Waits for the pass-0 merge menders and decides who runs; `None` when the cut left no
    /// member to a mender.
    fn settle_merges(&mut self, _: &[Member]) -> Option<Result<Mended, String>> {
        None
    }
    /// Each RETURNED mending row of the batch, whichever pass returned it, read while a pass
    /// runs: a mender's return acts at once.
    fn mender_returns(&self) -> Vec<crate::mender::Failure> {
        vec![]
    }
    /// The fault the queue recorded when it ended the pass this attribution follows without a
    /// verdict (`PassIncomplete`); `None` when that pass has its verdict or cannot be read.
    fn prior_pass_without_verdict(&mut self) -> Result<Option<String>, String> {
        Ok(None)
    }
    /// The reds of the batch's current pass whose mender row is still WAITING or MENDING.
    fn live_mender_reds(&mut self) -> Result<Vec<String>, String> {
        Ok(vec![])
    }
    /// Waits, to its deadline, for the mender of `red`, opening its row when none is open.
    /// An error is no answer.
    fn await_red_mender(
        &mut self,
        _red: &str,
        _members: &[Member],
        _serve: &mut dyn FnMut(),
    ) -> Result<crate::mender::Failure, String> {
        Err("no mender was asked".into())
    }
    fn record_answer(&mut self, _answer: &Answer) {}
    /// Each member's tip a mend of this round left on its branch.
    fn mended_tips(&mut self, _members: &[Member]) -> Result<BTreeMap<Id, String>, String> {
        Ok(BTreeMap::new())
    }
    /// For those of `reds` whose mender row expired: each member's branch head that moved past
    /// its round tip after the row was picked up, recorded as the round's tip for that member.
    fn carry_expired_mend(
        &mut self,
        _reds: &[&str],
        _members: &[Member],
    ) -> Result<Carried, String> {
        Ok(Carried::default())
    }
    /// Where a mender leaves its rerun requests and the round answers them.
    fn probe_dir(&self) -> Option<std::path::PathBuf> {
        None
    }
    /// Each same-tree rerun the round has made of a red whose mender answered `unreached`.
    fn unreached_reruns(&self) -> Vec<UnreachedRerun> {
        vec![]
    }
    /// Keeps a same-tree rerun on the round's record, with the mender's reading of reach and
    /// both runs' output, where a later mender and the refusal of a second `unreached` read it.
    fn record_unreached(&mut self, _rerun: &UnreachedRerun) -> Result<(), String> {
        Ok(())
    }
    /// What the round tree's change against its base reaches in the build graph; `None` when it
    /// cannot be read, and every test is then reachable.
    fn round_reach(&mut self) -> Option<RoundReach> {
        None
    }
    /// The failing output of `tests` (registry ids) in the pass that ran them red: their first run.
    fn first_run_output(&mut self, _tests: &[String]) -> String {
        String::new()
    }
    /// Files one fix item for each test (registry id, the mender's reading) that went green on
    /// the same tree; no registry row is written and nothing is disabled.
    fn file_unreached_flips(&mut self, _flips: &[(String, String)]) -> Result<(), String> {
        Ok(())
    }
    /// Asks a mender for `red` again after its same-tree rerun was red; the rerun is in its pack.
    fn await_rerun_red_mender(
        &mut self,
        _red: &str,
        _members: &[Member],
        _rerun: &UnreachedRerun,
        _serve: &mut dyn FnMut(),
    ) -> Result<crate::mender::Failure, String> {
        Err("no mender can be asked about the rerun".into())
    }
}

pub use lifecycle::mending::UnreachedRerun;

/// The crates the round tree's change reaches (`None`: every crate), and the reading of how.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoundReach {
    pub reading: String,
    pub crates: Option<BTreeSet<String>>,
}

/// The round-level pseudo-suite name a workspace build failure (exit 4) reports under —
/// never a real `test-*.sh` file, so it can't collide with one a suite selection would pick.
pub const WORKSPACE_BUILD: &str = "workspace-build";

/// The check a merged tree's unappliable config delta is red under.
pub const CONFIG_DELTA: &str = "config-delta";

/// The round step a seeded-run red is charged under.
pub const SEEDS: &str = "sim-seeds";

/// The incident kind of an attribution leg that made no progress for its stall bound.
pub const ATTRIBUTION_STALLED: &str = "attribution-stalled";

/// What a main run's error starts with when the pass built a tree the round was not cut for
/// because the base moved under it: the round is rebuilt once on the new base, never sent to
/// attribution as a harness fault.
pub const BASE_MOVED: &str = "round-vm: base moved from ";

pub const RUNNER_ABORT: &str = "runner-abort";

pub const REPO_TESTENV: &str = "testenv";

pub const CONFIG_FAULT: &str = "config-fault";

pub const INSTALL: &str = "install";

/// The time of the last progress of one polling wait, against the runner's stall bound.
struct Idle {
    limit: Option<u64>,
    last: u64,
    mark: u64,
}

impl Idle {
    fn new<R: RoundRunner>(runner: &mut R) -> Idle {
        Idle {
            limit: runner.stall_secs(),
            last: runner.now(),
            mark: runner.progress(),
        }
    }

    fn advanced<R: RoundRunner>(&mut self, runner: &R) {
        self.last = runner.now();
    }

    /// The seconds idle once they reach the bound.
    fn stalled<R: RoundRunner>(&mut self, runner: &mut R) -> Option<u64> {
        let mark = runner.progress();
        if mark != self.mark {
            self.mark = mark;
            self.last = runner.now();
        }
        let idle = runner.now().saturating_sub(self.last);
        self.limit.filter(|l| idle >= *l).map(|_| idle)
    }
}

pub struct Settled {
    pub end: MainEnd,
    /// The suites that ran red, and any selected one with no result.
    pub reds: Vec<String>,
    pub filters: Vec<FilterRed>,
    /// Returns that named a round member and stopped the pass.
    pub returned: Vec<crate::mender::Failure>,
}

impl Settled {
    fn ended(end: MainEnd) -> Self {
        Settled {
            end,
            reds: vec![],
            filters: vec![],
            returned: vec![],
        }
    }
}

/// One main run, to its end.
pub fn drive<R: RoundRunner, O: RoundOps + ?Sized>(
    runner: &mut R,
    ops: &O,
    kind: MainKind,
    suites: &[String],
    members: &[Member],
) -> Result<Settled, String> {
    let ids: Vec<Id> = members.iter().map(|m| m.id.clone()).collect();
    runner.set_members(members);
    runner.start_main(kind, suites)?;
    let mut seen = BTreeSet::new();
    let mut reds: Vec<String> = vec![];
    let mut idle = Idle::new(runner);
    loop {
        if runner.abandoned() {
            runner.stop_main()?;
            return Ok(Settled::ended(MainEnd::Abandoned));
        }
        let gone = runner.pass_ejected();
        if !gone.is_empty() {
            return Ok(ejected_stop(runner, gone));
        }
        let returned: Vec<_> = ops
            .mender_returns()
            .into_iter()
            .filter(|f| f.members.iter().any(|m| ids.contains(m)))
            .collect();
        if !returned.is_empty() {
            runner.stop_main()?;
            return Ok(Settled {
                reds,
                returned,
                ..Settled::ended(MainEnd::Ran)
            });
        }
        let polled = runner.poll_main();
        let gone = runner.pass_ejected();
        if !gone.is_empty() {
            return Ok(ejected_stop(runner, gone));
        }
        let poll = polled?;
        for (suite, green) in poll.results {
            if seen.insert(suite.clone()) {
                idle.advanced(runner);
                if !green {
                    reds.push(suite);
                }
            }
        }
        if let Some(end) = poll.done {
            if matches!(end, MainEnd::WorkspaceBuild | MainEnd::ConfigDelta) {
                return Ok(Settled::ended(end));
            }
            if kind == MainKind::Corpus {
                let filters = runner.filter_reds();
                if !filters.is_empty() {
                    return Ok(Settled {
                        filters,
                        ..Settled::ended(end)
                    });
                }
            }
            // Absence is never green: a selected suite with no result is red.
            reds.extend(suites.iter().filter(|s| !seen.contains(*s)).cloned());
            return Ok(Settled {
                reds,
                ..Settled::ended(MainEnd::Ran)
            });
        }
        if let Some(idle_secs) = idle.stalled(runner) {
            runner.stop_main()?;
            let waiting: Vec<String> = suites
                .iter()
                .filter(|s| !seen.contains(*s))
                .cloned()
                .collect();
            return Ok(Settled::ended(MainEnd::Stalled { waiting, idle_secs }));
        }
        runner.wait();
    }
}

fn ejected_stop<R: RoundRunner>(runner: &mut R, gone: Vec<String>) -> Settled {
    if let Err(e) = runner.stop_main() {
        eprintln!("batcher: stopping the pass after an eject beside it: {e}");
    }
    Settled::ended(MainEnd::Ejected(gone))
}

/// Drops the suites that exist only through a member that has left the tree.
fn present_on<O: RoundOps>(
    ops: &O,
    suites: Vec<String>,
    start: &[Id],
    now: &[Member],
) -> Vec<String> {
    let now: Vec<Id> = now.iter().map(|m| m.id.clone()).collect();
    suites
        .into_iter()
        .filter(|s| ops.adding(s, start).is_empty() || !ops.adding(s, &now).is_empty())
        .collect()
}

/// The most tests an `unreached` red is rerun for: more is a broken package, not a flip.
const MAX_RERUN_TESTS: usize = 5;

pub struct Mended {
    pub next: crate::mender::Next,
    /// Every failure the pass's menders settled, as they answered.
    pub failures: Vec<crate::mender::Failure>,
    pub unattributed: Vec<String>,
    /// Every suite the pass's menders handled: what the next pass must prove green.
    pub suites: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum RoundEnd {
    /// Land these members.
    Land {
        members: Vec<Member>,
        attribution_secs: Option<u64>,
    },
    /// Nothing lands; the reason was already reported.
    Blocked(String),
    /// An eject was refused: nothing lands, and the refusal as the round effects said it.
    EjectRefused(String),
    /// The red was not judged: the round is abandoned, no member is charged.
    Faulted(String),
    /// Every red was judged the machine's by its mender: abandoned as [`Self::Faulted`] is, but no
    /// member owes a solo trial.
    Environment(String),
    /// The pass faulted in its own setup: the `ROUND-FAULT:` line whole. Nothing is judged, nothing
    /// is remembered against the round's identity, and the round is certified again.
    SetupFault(String),
    /// The pass made no progress for the stall bound: stopped, and ended as [`Self::Faulted`] is.
    Stalled(String),
    /// Nothing lands, but every culprit was ejected: the pool holds only survivors to cut again.
    Emptied(String),
    /// Someone else abandoned the round: it is over, and this driver writes no verdict.
    Abandoned,
    /// A third pass of the round was red on tests that would again be disabled as flips: the
    /// round ends on the tests it flipped, charging and suspecting no member.
    FlipLimit { tests: Vec<String> },
}

/// Flip judgements one round may take across its passes.
pub const MAX_FLIP_JUDGEMENTS: usize = 2;

/// The checks a rerun runs, each with the tests that are its own. A mender names a red of either
/// test phase `unit-tests`, so the failing tests say which phases to run.
fn rerun_checks<'a>(suite: &'a str, tests: &[String]) -> Vec<(&'a str, Vec<String>)> {
    if !is_test_phase(suite) {
        return vec![(suite, tests.to_vec())];
    }
    let (integration, unit): (Vec<String>, Vec<String>) = tests.iter().cloned().partition(|l| {
        crate::unitattr::failing_words(l)
            .is_some_and(|[_, binary, _]| crate::unitattr::is_integration_binary(binary))
    });
    let mut checks = vec![(UNIT_CHECK, unit), (INTEGRATION_CHECK, integration)];
    checks.retain(|(_, tests)| !tests.is_empty());
    if checks.is_empty() {
        checks.push((suite, vec![]));
    }
    checks
}

/// Red when any check is red; green only when every check is.
fn rerun<R: RoundRunner>(
    runner: &mut R,
    req: &lifecycle::mending::ProbeRequest,
    members: &[Member],
    graph: Option<&PackageGraph>,
) -> lifecycle::mending::ProbeAnswer {
    use lifecycle::mending::ProbeAnswer;
    let (mut failed, mut red_kept, mut kept) = (vec![], vec![], vec![]);
    let (mut red, mut untold) = (false, false);
    for (check, tests) in rerun_checks(&req.suite, &req.tests) {
        let scope = unitattr::rerun_scope(&tests, graph);
        let found = runner.filter_green_in(check, &scope, members);
        let output = Some(runner.probe_kept()).filter(|k| !k.is_empty());
        match found {
            Some(false) => {
                red = true;
                failed.extend(runner.probe_failed());
                red_kept.extend(output);
            }
            found => {
                untold |= found.is_none();
                kept.extend(output);
            }
        }
    }
    let why = runner.probe_faults().join("; ");
    if red {
        ProbeAnswer::Red {
            failed,
            kept: red_kept.join(" "),
        }
    } else if untold {
        ProbeAnswer::NoVerdict {
            why,
            kept: kept.join(" "),
        }
    } else {
        ProbeAnswer::Green {
            kept: kept.join(" "),
        }
    }
}

/// Runs each rerun a mender left in `dir` that has no answer yet, on the base plus the members
/// it does not remove, and writes the answer beside the request.
pub fn serve_probe_requests<R: RoundRunner>(
    runner: &mut R,
    dir: &std::path::Path,
    members: &[Member],
    graph: Option<&PackageGraph>,
) {
    use lifecycle::mending::ProbeRequest;
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut asked: Vec<std::path::PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "req"))
        .collect();
    asked.sort();
    for path in asked {
        let answer_path = path.with_extension("ans");
        if answer_path.exists() {
            continue;
        }
        let Some(req) = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| ProbeRequest::from_json(&t))
        else {
            continue;
        };
        let subset: Vec<Member> = members
            .iter()
            .filter(|m| !req.without.contains(&m.id))
            .cloned()
            .collect();
        let answer = rerun(runner, &req, &subset, graph);
        let tmp = path.with_extension("ans.tmp");
        if std::fs::write(&tmp, answer.to_json())
            .and_then(|()| std::fs::rename(&tmp, &answer_path))
            .is_err()
        {
            eprintln!("batcher: the answer to {} was not written", path.display());
        }
    }
}

/// A member stacked on one that leaves leaves with it.
fn with_dependents(members: &[Member], out: &mut BTreeMap<Id, Vec<String>>) {
    loop {
        let before = out.len();
        for m in members {
            if let Some(p) = m.stack.keys().find(|p| out.contains_key(*p)) {
                let suites = out[p].clone();
                out.entry(m.id.clone()).or_insert(suites);
            }
        }
        if out.len() == before {
            break;
        }
    }
}

fn flips_with(ids: &[String], why: &str) -> Vec<(String, String)> {
    ids.iter().map(|id| (id.clone(), why.to_string())).collect()
}

/// The registry id of each failing test line, `None` when one cannot be named: a line that is
/// not `<STATUS> <binary> <test>`, or whose test name does not end in a test id.
pub fn flip_ids(failed: &[String]) -> Option<Vec<String>> {
    let all_named = failed.iter().all(|line| line_id(line).is_some());
    Some(named_ids(failed)).filter(|ids| all_named && !ids.is_empty())
}

/// The registry ids of the lines that name one.
fn named_ids(failed: &[String]) -> Vec<String> {
    let mut ids: Vec<String> = vec![];
    for id in failed.iter().filter_map(|line| line_id(line)) {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    ids
}

fn line_id(line: &str) -> Option<String> {
    let [_, _, test] = crate::unitattr::failing_words(line)?;
    let id = test.rsplit("::").next()?;
    let id_shaped = id.len() == 7
        && id.starts_with('t')
        && id[1..]
            .bytes()
            .all(|b| b.is_ascii_digit() || b.is_ascii_lowercase());
    id_shaped.then(|| format!("test:{id}"))
}

/// Who left a round and who stayed, for the reason a round that ended carries.
fn who_left(members: &[Member], out: &BTreeMap<Id, Vec<String>>) -> String {
    let ids = |left: bool| {
        members
            .iter()
            .filter(|m| out.contains_key(&m.id) == left)
            .map(|m| m.id.as_str())
            .collect::<Vec<_>>()
            .join(",")
    };
    match ids(false).as_str() {
        "" => format!("ejected every member ({})", ids(true)),
        kept => format!("ejected {}, kept {kept}", ids(true)),
    }
}

const EJECT_REFUSED: &str = "\u{1}eject-refused\u{1}";

fn refused(reason: String) -> String {
    format!("{EJECT_REFUSED}{reason}")
}

pub fn is_test_phase(name: &str) -> bool {
    matches!(name, UNIT_CHECK | INTEGRATION_CHECK)
}

/// The check both test phases are asked about and proven by: the mending row carries either
/// phase's red as this one.
const UNIT_CHECK: &str = "unit-tests";
const INTEGRATION_CHECK: &str = "integration-tests";

fn mender_row(red: &str) -> &str {
    if is_test_phase(red) {
        UNIT_CHECK
    } else {
        red
    }
}

/// One red of a round, and the registry ids of its tests; `None` when some of it names no test
/// the registry can, and a `flaky` answer then disables only the lines that do.
struct Red {
    name: String,
    tests: Option<Vec<String>>,
    /// The failing-test lines a rerun of this red runs.
    failed: Vec<String>,
}

impl Red {
    fn of(name: &str) -> Red {
        Red {
            name: name.to_string(),
            tests: None,
            failed: vec![],
        }
    }

    fn filter(f: &FilterRed) -> Red {
        Red {
            name: f.name.clone(),
            tests: flip_ids(&f.failed),
            failed: f.failed.clone(),
        }
    }

    fn suite(name: &str) -> Red {
        Red {
            name: name.to_string(),
            tests: Some(vec![format!("suite:{name}")]),
            failed: vec![],
        }
    }
}

/// A red the round has no answer to execute for.
struct Unjudged<'a> {
    /// Its mender row, when the mender gave no verdict on it.
    row: Option<&'a str>,
    red: String,
    why: String,
    lapsed: bool,
    /// The mender itself judged the failure the machine's.
    environment: bool,
}

impl Unjudged<'_> {
    fn of(red: &str, why: String) -> Self {
        Unjudged {
            row: None,
            red: red.to_string(),
            why,
            lapsed: false,
            environment: false,
        }
    }
}

/// Who goes on after the answers were executed, and which tests were disabled.
struct Judged {
    members: Vec<Member>,
    disabled: Vec<String>,
    /// The tests an `unreached` rerun showed green: judged as if they had never been red.
    cleared: Vec<String>,
    secs: u64,
}

/// What a round nobody judged comes to, as its incident, log line and record say it.
pub const UNJUDGED_END: &str = "the round is abandoned (ABANDONED, round-unjudged): nobody is charged and its members go back to the queue at their branch heads";

/// `names` stand in for the reason as the incident's suites when it carries a mender's free text.
fn held<O: RoundOps>(
    ops: &mut O,
    members: &[Member],
    why: &str,
    names: Option<&[String]>,
    environment: bool,
) -> RoundEnd {
    let ids: Vec<&str> = members.iter().map(|m| m.id.as_str()).collect();
    let heads = ops.branch_heads(members);
    let moved: String = members
        .iter()
        .filter_map(|m| {
            let head = heads.get(&m.id).filter(|h| **h != m.tip)?;
            Some(format!(
                "; {} is at {head} (the round held {})",
                m.id, m.tip
            ))
        })
        .collect();
    // The red leads: the incident's dedup ref is cut from the front of this text.
    let why = format!("{why}; {UNJUDGED_END}; members: {}{moved}", ids.join(","));
    match names {
        Some(names) => ops.incident("unattributed", names, &why),
        None => ops.incident("unattributed", std::slice::from_ref(&why), ""),
    }
    match environment {
        true => RoundEnd::Environment(why),
        false => RoundEnd::Faulted(why),
    }
}

/// The members at the tips the round's mends recorded: a return may carry mends of the others.
fn at_mended_tips<O: RoundOps>(
    ops: &mut O,
    mut members: Vec<Member>,
) -> Result<Vec<Member>, String> {
    let tips = ops.mended_tips(&members)?;
    take_tips(&mut members, &tips);
    Ok(members)
}

/// Moves each member named in `tips` to it; true when any tip changed.
fn take_tips(members: &mut [Member], tips: &BTreeMap<Id, String>) -> bool {
    let mut moved = false;
    for m in members {
        if let Some(tip) = tips.get(&m.id).filter(|t| **t != m.tip) {
            m.tip = tip.clone();
            moved = true;
        }
    }
    moved
}

enum Unreached {
    /// The failing tests passed on the same tree: the red is judged as if it had been green.
    Green(Vec<String>),
    /// The rerun was red, and the red went to a mender again with both runs.
    Red(Result<crate::mender::Failure, String>),
    Unjudged(String),
}

/// The red's tests, when it is one a rerun can name and file.
fn rerunnable_ids(red: &Red) -> Option<Vec<String>> {
    red.tests
        .as_deref()
        .filter(|ids| ids.len() <= MAX_RERUN_TESTS)
        .map(<[String]>::to_vec)
}

/// The red's failing tests run once on the round's own tree, and what they did kept on the
/// round's record under `reading`.
fn same_tree_rerun<R: RoundRunner, O: RoundOps>(
    runner: &mut R,
    ops: &mut O,
    red: &Red,
    ids: &[String],
    reading: &str,
    members: &[Member],
    graph: Option<&PackageGraph>,
) -> Result<(lifecycle::mending::ProbeAnswer, UnreachedRerun), String> {
    let req = lifecycle::mending::ProbeRequest {
        batch: String::new(),
        pass: 0,
        suite: red.name.clone(),
        tests: red.failed.clone(),
        without: vec![],
    };
    let answer = rerun(runner, &req, members, graph);
    let record = UnreachedRerun {
        suite: mender_row(&red.name).to_string(),
        reading: reading.to_string(),
        answer: answer.label(),
        first_output: ops.first_run_output(ids),
        rerun_output: answer.kept().to_string(),
    };
    ops.record_unreached(&record)?;
    Ok((answer, record))
}

/// The packages of the red's failing tests; `None` when one cannot be named.
fn failing_crates(red: &Red, graph: Option<&PackageGraph>) -> Option<Vec<String>> {
    let mut out = vec![];
    for line in &red.failed {
        let [_, binary, _] = crate::unitattr::failing_words(line)?;
        let package = binary.split("::").next().unwrap_or(binary);
        let owners = match graph {
            Some(g) => g.owners(package),
            None if binary.contains("::") => vec![package.to_string()],
            None => vec![],
        };
        if owners.is_empty() {
            return None;
        }
        out.extend(owners);
    }
    (!out.is_empty()).then_some(out)
}

/// A red on tests no change of the round can reach is run again on the same tree before any
/// mender is asked: green settles it, anything else goes to its mender with the reading and both
/// runs.
fn rerun_unreachable<R: RoundRunner, O: RoundOps>(
    runner: &mut R,
    ops: &mut O,
    red: &Red,
    reach: &mut Option<Option<RoundReach>>,
    members: &[Member],
    graph: Option<&PackageGraph>,
) -> Result<Option<(lifecycle::mending::ProbeAnswer, UnreachedRerun, Vec<String>)>, String> {
    if !is_test_phase(&red.name) {
        return Ok(None);
    }
    let Some(ids) = rerunnable_ids(red) else {
        return Ok(None);
    };
    let Some(crates) = failing_crates(red, graph) else {
        return Ok(None);
    };
    let Some(reach) = reach.get_or_insert_with(|| ops.round_reach()).clone() else {
        return Ok(None);
    };
    if crates
        .iter()
        .any(|c| reach.crates.as_ref().is_none_or(|r| r.contains(c)))
    {
        return Ok(None);
    }
    println!(
        "batcher: {} red: no change of the round reaches {} — rerunning its tests once on the round's tree",
        red.name,
        crates.join(", ")
    );
    let (answer, record) = same_tree_rerun(runner, ops, red, &ids, &reach.reading, members, graph)?;
    Ok(Some((answer, record, ids)))
}

/// What a mender's `unreached` comes to: the red's failing tests run once on the round's own tree,
/// and what they did is kept on the round's record.
fn rerun_unreached<R: RoundRunner, O: RoundOps>(
    runner: &mut R,
    ops: &mut O,
    red: &Red,
    said: &crate::mender::Failure,
    members: &[Member],
    graph: Option<&PackageGraph>,
) -> Result<Unreached, String> {
    use lifecycle::mending::ProbeAnswer;
    if let Some(earlier) = ops
        .unreached_reruns()
        .iter()
        .find(|r| r.suite == mender_row(&red.name))
    {
        return Ok(Unreached::Unjudged(format!(
            "{}; it was answered unreached again",
            earlier.refusal()
        )));
    }
    let Some(ids) = rerunnable_ids(red) else {
        return Ok(Unreached::Unjudged(
            "it names no test the round can rerun and file".into(),
        ));
    };
    println!(
        "batcher: {} red: its mender said unreached — rerunning its tests once on the round's tree",
        red.name
    );
    let (answer, record) =
        same_tree_rerun(runner, ops, red, &ids, &said.diagnosis, members, graph)?;
    Ok(match answer {
        ProbeAnswer::Green { .. } => Unreached::Green(ids),
        ProbeAnswer::NoVerdict { why, .. } => {
            Unreached::Unjudged(format!("its same-tree rerun gave no verdict ({why})"))
        }
        ProbeAnswer::Red { .. } => {
            let probe_dir = ops.probe_dir();
            let mut serve = || {
                if let Some(dir) = &probe_dir {
                    serve_probe_requests(runner, dir, members, graph);
                }
            };
            Unreached::Red(ops.await_rerun_red_mender(
                mender_row(&red.name),
                members,
                &record,
                &mut serve,
            ))
        }
    })
}

/// Every red of a round comes through here: its mender is asked, and what it answers is done.
/// `Err` is how the round ends. Returns leave first; any red with no answer to execute then
/// ends the round unjudged.
fn judge_reds<R: RoundRunner, O: RoundOps>(
    runner: &mut R,
    ops: &mut O,
    reds: &[Red],
    members: &[Member],
) -> Result<Result<Judged, RoundEnd>, String> {
    use crate::mender::Outcome as Said;
    let (probe_dir, graph) = (ops.probe_dir(), ops.package_graph());
    let mut answers = vec![];
    let mut cleared: Vec<(String, String)> = vec![];
    let mut reach = None;
    let asked = runner.now();
    for red in reds {
        let reran = rerun_unreachable(runner, ops, red, &mut reach, members, graph.as_ref())?;
        let mut serve = || {
            if let Some(dir) = &probe_dir {
                serve_probe_requests(runner, dir, members, graph.as_ref());
            }
        };
        use lifecycle::mending::ProbeAnswer;
        if let Some((ProbeAnswer::Green { .. }, record, ids)) = reran {
            cleared.extend(flips_with(&ids, &record.reading));
            continue;
        }
        println!("batcher: {} red: waiting for its mender", red.name);
        answers.push((
            red,
            ops.await_red_mender(mender_row(&red.name), members, &mut serve),
        ));
    }
    let secs = runner.now().saturating_sub(asked);
    for (red, answer) in &answers {
        ops.record_answer(&Answer::of(&red.name, answer, secs));
    }
    let mut returned: BTreeMap<Id, (Vec<String>, Vec<String>)> = BTreeMap::new();
    let mut flips: Vec<(String, String)> = vec![];
    let mut flip_verdicts: Vec<String> = vec![];
    let mut unjudged: Vec<Unjudged> = vec![];
    let mut mended = false;
    let mut precarried = Carried::default();
    for (red, answer) in answers {
        let name = &red.name;
        let mut answer = answer;
        let (said, what) = loop {
            let said = match answer {
                Ok(said) => said,
                Err(why) => {
                    unjudged.push(Unjudged {
                        row: Some(mender_row(name)),
                        ..Unjudged::of(
                            name,
                            format!("{name} red: its mender gave no answer ({why})"),
                        )
                    });
                    break (None, String::new());
                }
            };
            let what = match said.lapsed() {
                Some(lapse) => format!("{name} red: {lapse}"),
                None => format!(
                    "{name} red: {}: {}",
                    mender_said(&format!("{:?}", said.outcome)),
                    said.diagnosis
                ),
            };
            if said.outcome != Said::Unreached {
                break (Some(said), what);
            }
            match rerun_unreached(runner, ops, red, &said, members, graph.as_ref())? {
                Unreached::Green(tests) => {
                    cleared.extend(flips_with(&tests, &said.diagnosis));
                    break (None, String::new());
                }
                Unreached::Unjudged(why) => {
                    unjudged.push(Unjudged::of(name, format!("{what}; {why}")));
                    break (None, String::new());
                }
                Unreached::Red(next) => answer = next,
            }
        };
        let Some(said) = said else { continue };
        let settled = matches!(said.lapse, Some(crate::mender::Lapse::Settled { .. }));
        if settled {
            let held = ops.carry_expired_mend(&[mender_row(name)], members);
            let carried = held.unwrap_or_else(|e| {
                println!("batcher: what the expired menders left cannot be told: {e}");
                Carried::default()
            });
            if take_tips(&mut members.to_vec(), &carried.tips) {
                println!(
                    "batcher: {name} red: its mender left a commit on a member branch past its deadline; the provisional {:?} is not acted on",
                    said.outcome
                );
                precarried.tips.extend(carried.tips);
                continue;
            }
        }
        if settled {
            println!("batcher: {what}");
        }
        match said.outcome {
            Said::Returned => {
                let named: Vec<&Id> = said
                    .members
                    .iter()
                    .filter(|id| members.iter().any(|m| &m.id == *id))
                    .collect();
                if named.is_empty() {
                    unjudged.push(Unjudged {
                        row: said.members.is_empty().then(|| mender_row(name)),
                        lapsed: said.lapse.is_some(),
                        ..Unjudged::of(name, format!("{what}, naming no member of this round"))
                    });
                }
                for id in named {
                    let (suites, why) = returned.entry(id.clone()).or_default();
                    suites.push(name.clone());
                    why.push(match settled {
                        true => what.clone(),
                        false => format!("{} — returned by the mender of {name}", said.diagnosis),
                    });
                }
            }
            Said::Flaky => {
                let why = said.lapsed().filter(|_| settled).unwrap_or(said.diagnosis);
                match &red.tests {
                    Some(ids) => {
                        flips.extend(flips_with(ids, &why));
                        flip_verdicts.push(what);
                    }
                    None => {
                        flips.extend(flips_with(&named_ids(&red.failed), &why));
                        unjudged.push(Unjudged::of(
                            name,
                            format!("{what}, with no test the registry can disable"),
                        ));
                    }
                }
            }
            Said::Mended => mended = true,
            Said::Environment => unjudged.push(Unjudged {
                environment: said.lapse.is_none(),
                ..Unjudged::of(name, what)
            }),
            Said::Unsure => unjudged.push(Unjudged::of(name, what)),
            Said::Unreached => unjudged.push(Unjudged::of(name, what)),
        }
    }
    let names: Vec<&str> = reds.iter().map(|r| r.name.as_str()).collect();
    let names = names.join(",");
    let mut out: BTreeMap<Id, Vec<String>> = returned
        .iter()
        .map(|(id, (suites, _))| (id.clone(), suites.clone()))
        .collect();
    with_dependents(members, &mut out);
    for m in members.iter().filter(|m| out.contains_key(&m.id)) {
        match returned.get(&m.id) {
            Some((_, why)) => {
                println!(
                    "batcher: the mender returned {} for {names}: {}",
                    m.id,
                    why.join("; ")
                );
                ops.eject_returned(m, &out[&m.id], &why.join("\n---\n"))
            }
            None => ops.eject(m, &out[&m.id], false),
        }
        .map_err(refused)?;
        let ids: Vec<String> = reds
            .iter()
            .filter(|r| mender_row(&r.name) == UNIT_CHECK && out[&m.id].contains(&r.name))
            .flat_map(|r| r.tests.iter().flatten().cloned())
            .collect();
        if returned.contains_key(&m.id) && !ids.is_empty() {
            ops.record_failing(m, UNIT_CHECK, &ids);
        }
    }
    let mut rest: Vec<Member> = members
        .iter()
        .filter(|m| !out.contains_key(&m.id))
        .cloned()
        .collect();
    if rest.is_empty() {
        return Ok(Err(RoundEnd::Emptied(format!(
            "{names} red {}",
            who_left(members, &out)
        ))));
    }
    let disabled: Vec<String> = flips.iter().map(|(t, _)| t.clone()).collect();
    if !flips.is_empty() {
        let judged = ops.flip_judgements();
        if judged.len() >= MAX_FLIP_JUDGEMENTS {
            let mut tests: Vec<String> = judged.into_iter().flatten().chain(disabled).collect();
            let mut seen = BTreeSet::new();
            tests.retain(|t| seen.insert(t.clone()));
            return Ok(Err(RoundEnd::FlipLimit { tests }));
        }
        if let Err(e) = ops.disable_flips(&flips) {
            unjudged.push(Unjudged::of(
                &names,
                format!(
                    "{}; cannot disable the flip {}: {e}",
                    flip_verdicts.join("; "),
                    disabled.join(", ")
                ),
            ));
        }
    }
    if !cleared.is_empty() {
        if let Err(e) = ops.file_unreached_flips(&cleared) {
            let ids: Vec<&str> = cleared.iter().map(|(t, _)| t.as_str()).collect();
            unjudged.push(Unjudged::of(
                &names,
                format!("cannot file the fix items of {}: {e}", ids.join(", ")),
            ));
        }
    }
    let mut moved = !out.is_empty() || take_tips(&mut rest, &precarried.tips);
    let silent: Vec<&str> = unjudged.iter().filter_map(|u| u.row).collect();
    if !silent.is_empty() {
        let carried = ops.carry_expired_mend(&silent, &rest).unwrap_or_else(|e| {
            println!("batcher: what the expired menders left cannot be told: {e}");
            Carried::default()
        });
        if take_tips(&mut rest, &carried.tips) {
            moved = true;
            unjudged.retain(|u| !u.row.is_some_and(|r| carried.reds.iter().any(|c| c == r)));
        }
    }
    if mended || !returned.is_empty() {
        let tips = ops.mended_tips(&rest)?;
        moved |= take_tips(&mut rest, &tips);
    }
    if moved || (mended && unjudged.is_empty()) {
        rest = ops.rebuild(&rest)?;
        if rest.is_empty() {
            return Ok(Err(RoundEnd::Emptied(format!(
                "{names} red: round emptied rebuilding the tree"
            ))));
        }
    }
    if !unjudged.is_empty() {
        let named: Vec<String> = unjudged.iter().map(|u| u.red.clone()).collect();
        let named = unjudged.iter().any(|u| u.lapsed).then_some(named);
        let environment = unjudged.iter().all(|u| u.environment);
        let why: Vec<String> = unjudged.into_iter().map(|u| u.why).collect();
        return Ok(Err(held(
            ops,
            &rest,
            &why.join("; "),
            named.as_deref(),
            environment,
        )));
    }
    Ok(Ok(Judged {
        members: rest,
        disabled,
        cleared: cleared.into_iter().map(|(t, _)| t).collect(),
        secs,
    }))
}

/// The whole round: its reds are judged; then, while anyone left, the reds' suites (only those)
/// run on the survivors' release build and are judged the same way. A refused eject ends it
/// `EjectRefused` with the refusal.
pub fn attribute_round<R: RoundRunner, O: RoundOps>(
    runner: &mut R,
    ops: &mut O,
    corpus: &[String],
    starting: Vec<Member>,
) -> Result<RoundEnd, String> {
    match attribute_members(runner, ops, corpus, starting) {
        Err(e) => match e.strip_prefix(EJECT_REFUSED) {
            Some(reason) => Ok(RoundEnd::EjectRefused(reason.to_string())),
            None => Err(e),
        },
        ok => ok,
    }
}

/// A seeded-run red, which no pass ran and no mender judges: the member `culprit` ties it to leaves
/// with its dependents, and the run is played again on the rebuilt tree until it passes (`None`).
/// Untied, the round is held unjudged.
pub fn return_for_seeds<O: RoundOps>(
    ops: &mut O,
    mut members: Vec<Member>,
    said: &str,
    mut culprit: impl FnMut(&[Member]) -> Result<Option<Id>, String>,
) -> Result<RoundEnd, String> {
    let mut returned = false;
    loop {
        let untied = match culprit(&members) {
            Ok(Some(id)) if members.iter().any(|m| m.id == id) => Ok(id),
            Ok(None) if returned => {
                return Ok(RoundEnd::Land {
                    members,
                    attribution_secs: None,
                })
            }
            Ok(Some(id)) => Err(format!("{id} is no member of the round")),
            Ok(None) => Err("the run passes on the round tree".to_string()),
            Err(why) => Err(why),
        };
        let culprit = match untied {
            Ok(id) => id,
            Err(why) => {
                let why = format!("{said}; no member could be tied to it: {why}");
                return Ok(held(ops, &members, &why, Some(&[SEEDS.to_string()]), false));
            }
        };
        let mut out = BTreeMap::from([(culprit.clone(), vec![SEEDS.to_string()])]);
        with_dependents(&members, &mut out);
        for m in members.iter().filter(|m| out.contains_key(&m.id)) {
            let ejected = if m.id == culprit {
                let why = format!(
                    "Returned by the seeded runs: spira/{} broke what the base without the round's members keeps.\n{said}",
                    m.id
                );
                ops.eject_seeded(m, &why)
            } else {
                ops.eject(m, &out[&m.id], false)
            };
            if let Err(e) = ejected {
                return Ok(RoundEnd::EjectRefused(e));
            }
        }
        returned = true;
        members.retain(|m| !out.contains_key(&m.id));
        if !members.is_empty() {
            members = ops.rebuild(&members)?;
        }
        if members.is_empty() {
            return Ok(RoundEnd::Emptied(
                "every member left over the seeded runs".into(),
            ));
        }
    }
}

/// Ejects the members those returns name, and their dependents; answers who is left. A merge row
/// is no red: its member leaves unmerged, with no suite and no recorded answer.
fn execute_returns<O: RoundOps>(
    ops: &mut O,
    returned: &[crate::mender::Failure],
    members: &[Member],
) -> Result<Vec<Member>, String> {
    let mut out: BTreeMap<Id, Vec<String>> = BTreeMap::new();
    let mut why: BTreeMap<Id, String> = BTreeMap::new();
    let mut unmerged: BTreeMap<Id, String> = BTreeMap::new();
    for f in returned {
        let merge = merge_member(&f.suite).is_some();
        if !merge {
            ops.record_answer(&Answer {
                red: f.suite.clone(),
                said: "returned",
                owners: f.members.clone(),
                secs: 0,
            });
        }
        for id in f
            .members
            .iter()
            .filter(|id| members.iter().any(|m| &m.id == *id))
        {
            let suites = out.entry(id.clone()).or_default();
            if merge {
                unmerged
                    .entry(id.clone())
                    .or_insert_with(|| f.diagnosis.clone());
                continue;
            }
            if !suites.contains(&f.suite) {
                suites.push(f.suite.clone());
            }
            why.entry(id.clone()).or_insert_with(|| f.diagnosis.clone());
        }
    }
    with_dependents(members, &mut out);
    for m in members.iter().filter(|m| out.contains_key(&m.id)) {
        match (unmerged.get(&m.id), why.get(&m.id)) {
            (Some(why), _) => ops.eject_unmerged(m, why),
            (None, Some(why)) => ops.eject_returned(m, &out[&m.id], why),
            (None, None) => ops.eject(m, &out[&m.id], false),
        }
        .map_err(refused)?;
    }
    Ok(members
        .iter()
        .filter(|m| !out.contains_key(&m.id))
        .cloned()
        .collect())
}

fn attribute_members<R: RoundRunner, O: RoundOps>(
    runner: &mut R,
    ops: &mut O,
    corpus: &[String],
    starting: Vec<Member>,
) -> Result<RoundEnd, String> {
    let start: Vec<Id> = starting.iter().map(|m| m.id.clone()).collect();
    let mut members = starting;
    let mut suites = corpus.to_vec();
    let mut kind = MainKind::Corpus;
    let bound = members.len() as u32 + 2;
    let mut base_retried = false;
    let mut attribution_secs: Option<u64> = None;
    runner.set_members(&members);
    if runner.abandoned() {
        return Ok(RoundEnd::Abandoned);
    }
    if let Some(settled) = ops.settle_merges(&members) {
        let m = settled?;
        let crate::mender::Next {
            members: next,
            left,
        } = m.next;
        for l in &left {
            if let Some(member) = members.iter().find(|x| x.id == l.id) {
                if l.is_stacked_dependent(&members) {
                    ops.eject(member, &[], false)
                } else {
                    ops.eject_unmerged(member, &l.why)
                }
                .map_err(refused)?;
            }
        }
        if next.is_empty() {
            return Ok(RoundEnd::Emptied("round emptied by ejection".into()));
        }
        members = ops.rebuild(&next)?;
        if members.is_empty() {
            return Ok(RoundEnd::Emptied(
                "round emptied rebuilding the tree after the merge menders".into(),
            ));
        }
        runner.set_members(&members);
    }
    if let Some(line) = runner.prior_setup_fault() {
        return Ok(RoundEnd::SetupFault(line));
    }
    let mut reds: Vec<Red> = vec![];
    let no_verdict = ops.prior_pass_without_verdict()?;
    if runner.prior_build_output().is_some() {
        reds.push(Red::of(WORKSPACE_BUILD));
    } else {
        let silent =
            |r: &&FilterRed| no_verdict.is_some() && r.name == REPO_TESTENV && r.failed.is_empty();
        reds.extend(
            runner
                .prior_reds()
                .iter()
                .filter(|r| !silent(r))
                .map(Red::filter),
        );
        let suites = runner.prior_red_suites();
        let named = suites.iter().filter(|s| {
            (corpus.is_empty() || corpus.contains(s)) && !reds.iter().any(|r| r.name == **s)
        });
        let named: Vec<Red> = named.map(|s| Red::suite(s)).collect();
        reds.extend(named);
    }
    // A pass beside a working mender repeats its red: wait for it instead.
    for live in ops.live_mender_reds()? {
        if !reds.iter().any(|r| mender_row(&r.name) == live) {
            reds.push(if live.ends_with(".sh") {
                Red::suite(&live)
            } else {
                Red::of(&live)
            });
        }
    }
    if reds.is_empty() {
        if let Some(fault) = no_verdict {
            let why = format!("the pass ended without a verdict: {fault}");
            return Ok(held(ops, &members, &why, None, false));
        }
    }
    if !reds.is_empty() {
        let already: Vec<crate::mender::Failure> = ops
            .mender_returns()
            .into_iter()
            .filter(|f| f.members.iter().any(|id| start.contains(id)))
            .collect();
        if !already.is_empty() {
            let survivors = execute_returns(ops, &already, &members)?;
            if survivors.is_empty() {
                return Ok(RoundEnd::Emptied(
                    "every member was returned by a mender".into(),
                ));
            }
            let survivors = at_mended_tips(ops, survivors)?;
            members = ops.rebuild(&survivors)?;
            if members.is_empty() {
                return Ok(RoundEnd::Emptied(
                    "round emptied rebuilding the tree after the menders".into(),
                ));
            }
            reds.retain(|r| !already.iter().any(|f| f.suite == mender_row(&r.name)));
            if reds.is_empty() {
                return Ok(RoundEnd::Land {
                    members,
                    attribution_secs: None,
                });
            }
        }
        return Ok(match judge_reds(runner, ops, &reds, &members)? {
            Ok(judged) => RoundEnd::Land {
                members: judged.members,
                attribution_secs: Some(judged.secs),
            },
            Err(end) => end,
        });
    }
    for iteration in 0..bound {
        if runner.abandoned() {
            return Ok(RoundEnd::Abandoned);
        }
        suites = present_on(&*ops, suites, &start, &members);
        if suites.is_empty() {
            return Ok(RoundEnd::Land {
                members,
                attribution_secs,
            });
        }
        let s = match drive(runner, &*ops, kind, &suites, &members) {
            Ok(s) => s,
            Err(_) if runner.abandoned() => return Ok(RoundEnd::Abandoned),
            Err(e) if e.starts_with(BASE_MOVED) && !base_retried => {
                base_retried = true;
                println!("batcher: {e} — rebuilding the round once on the new base");
                let _ = runner.stop_main();
                match ops.base_moved(&members)? {
                    Some((sha, rebuilt)) => {
                        runner.set_base(&sha);
                        members = rebuilt;
                    }
                    None => members = ops.rebuild(&members)?,
                }
                continue;
            }
            Err(e) => {
                let red = if runner.install_failed() {
                    INSTALL
                } else if buildattr::is_config_fault(&e) {
                    CONFIG_FAULT
                } else if buildattr::is_signal_death(&e) {
                    RUNNER_ABORT
                } else {
                    return Err(e);
                };
                match judge_reds(runner, ops, &[Red::of(red)], &members)? {
                    Ok(judged) => {
                        let _ = runner.stop_main();
                        members = judged.members;
                        continue;
                    }
                    Err(end) => return Ok(end),
                }
            }
        };
        if s.end == MainEnd::Abandoned {
            return Ok(RoundEnd::Abandoned);
        }
        if let MainEnd::Ejected(gone) = &s.end {
            let survivors: Vec<Member> = members
                .iter()
                .filter(|m| !gone.contains(&m.id))
                .cloned()
                .collect();
            println!(
                "batcher: iteration {iteration}: {} left beside the running pass — the pass stopped, re-cutting {} member(s)",
                gone.join(","),
                survivors.len()
            );
            if survivors.is_empty() {
                return Ok(RoundEnd::Emptied(
                    "every member left beside the running pass".into(),
                ));
            }
            members = ops.rebuild(&survivors)?;
            if members.is_empty() {
                return Ok(RoundEnd::Emptied(
                    "round emptied rebuilding the tree after an eject beside the pass".into(),
                ));
            }
            continue;
        }
        if let MainEnd::Stalled { waiting, idle_secs } = &s.end {
            ops.incident(ATTRIBUTION_STALLED, waiting, "");
            return Ok(RoundEnd::Stalled(format!(
                "attribution stalled: no progress for {idle_secs}s, waiting on {}; {UNJUDGED_END}",
                waiting.join(", ")
            )));
        }
        if !s.returned.is_empty() {
            let named: Vec<&str> = s
                .returned
                .iter()
                .flat_map(|f| f.members.iter().map(String::as_str))
                .collect();
            println!(
                "batcher: iteration {iteration}: a mender returned {} mid-pass — the pass stops and they leave",
                named.join(",")
            );
            let survivors = execute_returns(ops, &s.returned, &members)?;
            let mut next_suites: Vec<String> = s
                .returned
                .iter()
                .filter(|f| merge_member(&f.suite).is_none())
                .map(|f| f.suite.clone())
                .collect();
            // Only merge rows settled: no suite was returned, so the pass is run again as it was.
            let narrowed = !next_suites.is_empty();
            next_suites.extend(s.reds.iter().cloned());
            next_suites.sort();
            next_suites.dedup();
            if survivors.is_empty() {
                return Ok(RoundEnd::Emptied("round emptied by ejection".into()));
            }
            let survivors = at_mended_tips(ops, survivors)?;
            members = ops.rebuild(&survivors)?;
            if members.is_empty() {
                return Ok(RoundEnd::Emptied(
                    "round emptied rebuilding the tree after the menders".into(),
                ));
            }
            if narrowed {
                suites = next_suites;
                kind = MainKind::Verify;
            }
            continue;
        }
        let reds: Vec<Red> = match &s.end {
            MainEnd::ConfigDelta => vec![Red::of(CONFIG_DELTA)],
            MainEnd::WorkspaceBuild => vec![Red::of(WORKSPACE_BUILD)],
            _ if !s.filters.is_empty() => s.filters.iter().map(Red::filter).collect(),
            _ => s.reds.iter().map(|r| Red::suite(r)).collect(),
        };
        if reds.is_empty() {
            return Ok(RoundEnd::Land {
                members,
                attribution_secs,
            });
        }
        match judge_reds(runner, ops, &reds, &members)? {
            Ok(judged) => {
                runner.stop_main()?;
                members = judged.members;
                attribution_secs = attribution_secs.max(Some(judged.secs));
                if !s.reds.is_empty() {
                    suites = s
                        .reds
                        .into_iter()
                        .filter(|r| {
                            let id = format!("suite:{r}");
                            !judged.disabled.contains(&id) && !judged.cleared.contains(&id)
                        })
                        .collect();
                    kind = MainKind::Verify;
                }
            }
            Err(end) => return Ok(end),
        }
    }
    Ok(RoundEnd::Blocked(format!(
        "still ejecting after {bound} iterations"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mender::{Failure, Lapse, Left, Next, Outcome};
    use std::collections::VecDeque;

    fn member(id: &str) -> Member {
        Member {
            id: id.into(),
            tip: format!("{id}-tip"),
            title: id.into(),
            priority: None,
            express: false,
            base_fix: false,
            certified_at: 0,
            stack: Default::default(),
            blocked_by: vec![],
            provisional: false,
            entangled: vec![],
        }
    }

    fn three() -> Vec<Member> {
        vec![member("m1"), member("m2"), member("m3")]
    }

    fn ids(members: &[Member]) -> Vec<&str> {
        members.iter().map(|m| m.id.as_str()).collect()
    }

    fn landed(end: &RoundEnd) -> Vec<&str> {
        match end {
            RoundEnd::Land { members, .. } => ids(members),
            other => panic!("not a land: {other:?}"),
        }
    }

    fn held_why(end: RoundEnd) -> String {
        match end {
            RoundEnd::Faulted(why) | RoundEnd::Environment(why) => why,
            other => panic!("not held: {other:?}"),
        }
    }

    fn said(outcome: Outcome, members: &[&str], diagnosis: &str) -> Failure {
        Failure {
            suite: String::new(),
            outcome,
            diagnosis: diagnosis.into(),
            members: members.iter().map(|m| m.to_string()).collect(),
            lapse: None,
        }
    }

    /// One main run: the suites it reports red, how it ends and what ends it early.
    #[derive(Default)]
    struct Pass {
        red: Vec<&'static str>,
        end: Option<MainEnd>,
        fails: Option<String>,
        filter: Option<FilterRed>,
        /// Seconds each suite takes; 10 when unnamed.
        takes: BTreeMap<&'static str, u64>,
        /// Suites that never report.
        silent: Vec<&'static str>,
        install_failed: bool,
    }

    fn red(suites: &[&'static str]) -> Pass {
        Pass {
            red: suites.to_vec(),
            ..Pass::default()
        }
    }

    #[derive(Default)]
    struct Fake {
        script: VecDeque<Pass>,
        now: Pass,
        started: u64,
        t: u64,
        running: Vec<String>,
        mains: Vec<(MainKind, Vec<String>)>,
        stopped: u32,
        bases: Vec<String>,
        prior_filter: Option<FilterRed>,
        second_filter: Option<FilterRed>,
        prior_suites: Vec<String>,
        prior_build: Option<String>,
        prior_setup: Option<String>,
        /// What every rerun finds, when it is not decided by the members.
        rerun_says: Option<bool>,
        stall: Option<u64>,
        abandoned_at: Option<u64>,
        ejected_beside: Vec<(u64, Vec<String>)>,
        /// The rerun a mender asks for is red exactly when `m3` is in it.
        reran: u32,
        /// Every rerun has no verdict.
        untold: bool,
    }

    impl Fake {
        fn of(script: Vec<Pass>) -> Fake {
            Fake {
                script: script.into(),
                ..Fake::default()
            }
        }
    }

    impl RoundRunner for Fake {
        fn set_members(&mut self, _: &[Member]) {}
        fn set_base(&mut self, sha: &str) {
            self.bases.push(sha.into());
        }
        fn start_main(&mut self, kind: MainKind, suites: &[String]) -> Result<(), String> {
            self.now = self.script.pop_front().unwrap_or_default();
            self.started = self.t;
            self.running = suites.to_vec();
            self.mains.push((kind, suites.to_vec()));
            Ok(())
        }
        fn poll_main(&mut self) -> Result<MainPoll, String> {
            if let Some(e) = &self.now.fails {
                return Err(e.clone());
            }
            if self.now.end.is_some() || self.now.filter.is_some() {
                return Ok(MainPoll {
                    results: vec![],
                    done: Some(self.now.end.clone().unwrap_or(MainEnd::Ran)),
                });
            }
            let elapsed = self.t - self.started;
            let takes = |s: &str| self.now.takes.get(s).copied().unwrap_or(10);
            let results = self
                .running
                .iter()
                .filter(|s| takes(s) <= elapsed && !self.now.silent.contains(&s.as_str()))
                .map(|s| (s.clone(), !self.now.red.contains(&s.as_str())))
                .collect();
            let over = self.running.iter().all(|s| takes(s) <= elapsed);
            Ok(MainPoll {
                results,
                done: over.then_some(MainEnd::Ran),
            })
        }
        fn stop_main(&mut self) -> Result<(), String> {
            self.stopped += 1;
            Ok(())
        }
        fn now(&self) -> u64 {
            self.t
        }
        fn wait(&mut self) {
            self.t += 10;
        }
        fn stall_secs(&self) -> Option<u64> {
            self.stall
        }
        fn abandoned(&mut self) -> bool {
            self.abandoned_at.is_some_and(|at| self.t >= at)
        }
        fn pass_ejected(&mut self) -> Vec<String> {
            match self.ejected_beside.first() {
                Some((at, _)) if self.t >= *at => self.ejected_beside.remove(0).1,
                _ => vec![],
            }
        }
        fn filter_reds(&mut self) -> Vec<FilterRed> {
            self.now.filter.clone().into_iter().collect()
        }
        fn prior_reds(&mut self) -> Vec<FilterRed> {
            self.prior_filter
                .clone()
                .into_iter()
                .chain(self.second_filter.clone())
                .collect()
        }
        fn prior_red_suites(&mut self) -> Vec<String> {
            self.prior_suites.clone()
        }
        fn prior_build_output(&mut self) -> Option<String> {
            self.prior_build.clone()
        }
        fn prior_setup_fault(&mut self) -> Option<String> {
            self.prior_setup.clone()
        }
        fn install_failed(&self) -> bool {
            self.now.install_failed
        }
        fn filter_green_in(&mut self, _: &str, _: &[String], members: &[Member]) -> Option<bool> {
            self.reran += 1;
            if self.untold {
                return None;
            }
            self.rerun_says
                .or(Some(!members.iter().any(|m| m.id == "m3")))
        }
        fn probe_kept(&self) -> String {
            "rerun-output".into()
        }
    }

    #[derive(Default)]
    struct Ops {
        /// What the mender of each row says; a row with no entry gets no answer.
        says: BTreeMap<&'static str, Failure>,
        asked: Vec<String>,
        recorded: Vec<(String, &'static str, Vec<Id>)>,
        returned: Vec<(Id, String)>,
        /// Every ejection, as `(member, charged as owner)`.
        ejected: Vec<(Id, bool)>,
        unmerged: Vec<(Id, String)>,
        rebuilt: Vec<Vec<(Id, String)>>,
        failing: Vec<(Id, String, Vec<String>)>,
        tips: BTreeMap<Id, String>,
        disabled: Vec<Vec<String>>,
        disabled_why: Vec<String>,
        judged_before: Vec<Vec<String>>,
        refuse_eject: Option<String>,
        refuse_disable: Option<String>,
        incidents: Vec<(String, Vec<String>)>,
        details: Vec<String>,
        merges: Option<Next>,
        moves: Option<String>,
        mid_pass: Vec<Failure>,
        adds: Vec<(&'static str, &'static str)>,
        graph: Option<PackageGraph>,
        /// The rows that expired, and the tips their members' branches have moved to.
        expired: Vec<&'static str>,
        moved_branches: BTreeMap<Id, String>,
        refuse_carry: Option<String>,
        /// The reds whose mender row is still WAITING or MENDING.
        live_rows: Vec<String>,
        /// The fault the queue recorded for the followed pass, which it ended without a verdict.
        no_verdict: Option<String>,
        /// Where each member's branch stands now.
        heads: BTreeMap<Id, String>,
        /// The same-tree reruns the round kept, the fix items it filed, and the answer of the
        /// mender asked again after a red rerun.
        unreached: Vec<UnreachedRerun>,
        filed: Vec<Vec<String>>,
        then_says: Option<Failure>,
        asked_again: Vec<UnreachedRerun>,
        asked_again_rows: Vec<String>,
        /// What the round tree's change reaches; `None` is a reach that cannot be read.
        reach: Option<RoundReach>,
    }

    impl Ops {
        fn saying(row: &'static str, f: Failure) -> Ops {
            Ops {
                says: [(row, f)].into(),
                ..Ops::default()
            }
        }
        fn gone(&self) -> Vec<&str> {
            self.ejected.iter().map(|(id, _)| id.as_str()).collect()
        }
    }

    impl RoundOps for Ops {
        fn eject(&mut self, member: &Member, _: &[String], owner: bool) -> Result<(), String> {
            if let Some(why) = &self.refuse_eject {
                return Err(why.clone());
            }
            self.ejected.push((member.id.clone(), owner));
            Ok(())
        }
        fn eject_returned(
            &mut self,
            member: &Member,
            suites: &[String],
            why: &str,
        ) -> Result<(), String> {
            self.eject(member, suites, true)?;
            self.returned.push((member.id.clone(), why.into()));
            Ok(())
        }
        fn eject_unmerged(&mut self, member: &Member, why: &str) -> Result<(), String> {
            self.unmerged.push((member.id.clone(), why.into()));
            Ok(())
        }
        fn rebuild(&mut self, survivors: &[Member]) -> Result<Vec<Member>, String> {
            self.rebuilt.push(
                survivors
                    .iter()
                    .map(|m| (m.id.clone(), m.tip.clone()))
                    .collect(),
            );
            Ok(survivors.to_vec())
        }
        fn record_failing(&mut self, member: &Member, check: &str, ids: &[String]) {
            self.failing
                .push((member.id.clone(), check.to_string(), ids.to_vec()));
        }
        fn base_moved(
            &mut self,
            members: &[Member],
        ) -> Result<Option<(String, Vec<Member>)>, String> {
            Ok(self.moves.clone().map(|sha| (sha, members.to_vec())))
        }
        fn package_graph(&self) -> Option<PackageGraph> {
            self.graph.clone()
        }
        fn incident(&mut self, kind: &str, suites: &[String], detail: &str) {
            self.incidents.push((kind.into(), suites.to_vec()));
            self.details.push(detail.into());
        }
        fn branch_heads(&self, _: &[Member]) -> BTreeMap<Id, String> {
            self.heads.clone()
        }
        fn adding(&self, suite: &str, members: &[Id]) -> Vec<Id> {
            self.adds
                .iter()
                .filter(|(s, m)| *s == suite && members.iter().any(|x| x == m))
                .map(|(_, m)| m.to_string())
                .collect()
        }
        fn disable_flips(&mut self, flips: &[(String, String)]) -> Result<(), String> {
            if let Some(why) = &self.refuse_disable {
                return Err(why.clone());
            }
            self.disabled_why
                .extend(flips.iter().map(|(_, why)| why.clone()));
            self.disabled
                .push(flips.iter().map(|(t, _)| t.clone()).collect());
            Ok(())
        }
        fn flip_judgements(&self) -> Vec<Vec<String>> {
            self.judged_before.clone()
        }
        fn settle_merges(&mut self, _: &[Member]) -> Option<Result<Mended, String>> {
            self.merges.take().map(|next| {
                Ok(Mended {
                    next,
                    failures: vec![],
                    unattributed: vec![],
                    suites: vec![],
                })
            })
        }
        fn mender_returns(&self) -> Vec<Failure> {
            self.mid_pass.clone()
        }
        fn live_mender_reds(&mut self) -> Result<Vec<String>, String> {
            Ok(self.live_rows.clone())
        }
        fn prior_pass_without_verdict(&mut self) -> Result<Option<String>, String> {
            Ok(self.no_verdict.clone())
        }
        fn await_red_mender(
            &mut self,
            red: &str,
            _: &[Member],
            serve: &mut dyn FnMut(),
        ) -> Result<Failure, String> {
            serve();
            self.asked.push(red.into());
            self.says
                .get(red)
                .cloned()
                .ok_or_else(|| "no verdict by the deadline".into())
        }
        fn record_answer(&mut self, a: &Answer) {
            self.recorded
                .push((a.red.clone(), a.said, a.owners.clone()));
        }
        fn round_reach(&mut self) -> Option<RoundReach> {
            self.reach.clone()
        }
        fn unreached_reruns(&self) -> Vec<UnreachedRerun> {
            self.unreached.clone()
        }
        fn record_unreached(&mut self, rerun: &UnreachedRerun) -> Result<(), String> {
            self.unreached.push(rerun.clone());
            Ok(())
        }
        fn first_run_output(&mut self, tests: &[String]) -> String {
            format!("first-run-of-{}", tests.join(","))
        }
        fn file_unreached_flips(&mut self, flips: &[(String, String)]) -> Result<(), String> {
            self.filed
                .push(flips.iter().map(|(t, _)| t.clone()).collect());
            Ok(())
        }
        fn await_rerun_red_mender(
            &mut self,
            red: &str,
            _: &[Member],
            rerun: &UnreachedRerun,
            _: &mut dyn FnMut(),
        ) -> Result<Failure, String> {
            self.asked_again_rows.push(red.into());
            self.asked_again.push(rerun.clone());
            self.then_says
                .clone()
                .ok_or_else(|| "no verdict by the deadline".into())
        }
        fn mended_tips(&mut self, _: &[Member]) -> Result<BTreeMap<Id, String>, String> {
            Ok(self.tips.clone())
        }
        fn carry_expired_mend(&mut self, reds: &[&str], _: &[Member]) -> Result<Carried, String> {
            if let Some(why) = &self.refuse_carry {
                return Err(why.clone());
            }
            Ok(Carried {
                reds: reds
                    .iter()
                    .filter(|r| self.expired.contains(r))
                    .map(|r| r.to_string())
                    .collect(),
                tips: self.moved_branches.clone(),
            })
        }
    }

    fn corpus() -> Vec<String> {
        vec!["test-a.sh".into(), "test-b.sh".into()]
    }

    fn run(f: &mut Fake, ops: &mut Ops, members: Vec<Member>) -> RoundEnd {
        attribute_round(f, ops, &corpus(), members).unwrap()
    }

    fn integration_red() -> FilterRed {
        FilterRed {
            name: "integration-tests".into(),
            failed: vec!["FAIL pkg::it t::t0aaaaa".into()],
        }
    }

    /// A round whose followed pass was red in integration-tests, in a one-member and a
    /// three-member size, judged through the same code.
    fn each_size(answer: Option<Failure>, check: impl Fn(Vec<Member>, Fake, Ops, RoundEnd)) {
        for members in [vec![member("m1")], three()] {
            let mut f = Fake {
                prior_filter: Some(integration_red()),
                ..Fake::default()
            };
            let mut ops = Ops {
                tips: [("m1".to_string(), "m1-mended".to_string())].into(),
                ..Ops::default()
            };
            if let Some(a) = answer.clone() {
                ops.says.insert("unit-tests", a);
            }
            let end = run(&mut f, &mut ops, members.clone());
            assert_eq!(ops.asked, ["unit-tests"], "one red, one question");
            check(members, f, ops, end);
        }
    }

    fn nobody_leaves(ops: &Ops) {
        assert!(
            ops.ejected.is_empty() && ops.disabled.is_empty(),
            "{:?} {:?}",
            ops.ejected,
            ops.disabled
        );
    }

    // covers: UC-landing-merge-queue-48
    #[test_id(t5jh7fn)]
    #[test]
    fn a_returned_answer_ejects_the_named_member_with_the_diagnosis_in_a_round_of_any_size() {
        each_size(
            Some(said(Outcome::Returned, &["m1"], "bad at x.rs:9")),
            |members, _, ops, end| {
                assert_eq!(ops.gone(), ["m1"]);
                assert!(
                    ops.returned[0].1.contains("bad at x.rs:9"),
                    "{:?}",
                    ops.returned
                );
                assert_eq!(
                    ops.recorded,
                    [(
                        "integration-tests".to_string(),
                        "returned",
                        vec!["m1".to_string()]
                    )]
                );
                match members.len() {
                    1 => assert!(matches!(end, RoundEnd::Emptied(_)), "{end:?}"),
                    _ => assert_eq!(landed(&end), ["m2", "m3"]),
                }
            },
        );
    }

    // covers: UC-landing-merge-queue-48
    #[test_id(txohl66)]
    #[test]
    fn a_flaky_answer_disables_the_failing_test_and_lands_every_member_in_a_round_of_any_size() {
        each_size(
            Some(said(Outcome::Flaky, &[], "timing")),
            |members, _, ops, end| {
                assert_eq!(ops.disabled, [vec!["test:t0aaaaa".to_string()]]);
                assert!(ops.ejected.is_empty(), "{:?}", ops.ejected);
                assert_eq!(landed(&end), ids(&members));
            },
        );
    }

    fn unreached_round(
        members: Vec<Member>,
        rerun_green: bool,
        then: Option<Failure>,
    ) -> (Fake, Ops, RoundEnd) {
        let mut f = Fake {
            prior_filter: Some(integration_red()),
            rerun_says: Some(rerun_green),
            ..Fake::default()
        };
        let mut ops = Ops {
            then_says: then,
            ..Ops::default()
        };
        ops.says.insert(
            "unit-tests",
            said(
                Outcome::Unreached,
                &[],
                "no member reaches the failing test",
            ),
        );
        let end = run(&mut f, &mut ops, members);
        (f, ops, end)
    }

    #[test_id(tbqh160)]
    #[test]
    fn an_unreached_answer_whose_same_tree_rerun_is_green_lands_every_member_and_files_the_flip() {
        for members in [vec![member("m1")], three()] {
            let (f, ops, end) = unreached_round(members.clone(), true, None);
            assert_eq!(landed(&end), ids(&members));
            assert_eq!(f.reran, 1, "one rerun, on the same tree");
            assert_eq!(ops.filed, [vec!["test:t0aaaaa".to_string()]]);
            assert_eq!(ops.unreached.len(), 1);
            let kept = &ops.unreached[0];
            assert_eq!(kept.answer, "green");
            assert_eq!(kept.reading, "no member reaches the failing test");
            assert_eq!(kept.first_output, "first-run-of-test:t0aaaaa");
            assert_eq!(kept.rerun_output, "rerun-output");
            assert!(
                ops.ejected.is_empty() && ops.disabled.is_empty(),
                "no charge, no registry row"
            );
            assert!(ops.incidents.is_empty(), "{:?}", ops.incidents);
            assert_eq!(ops.recorded[0].1, "unreached");
        }
    }

    #[test_id(txyq4a2)]
    #[test]
    fn an_unreached_answer_whose_rerun_is_red_goes_to_a_mender_with_both_runs_and_is_not_rerun_again(
    ) {
        let (f, ops, end) = unreached_round(
            three(),
            false,
            Some(said(Outcome::Returned, &["m1"], "bad at x.rs:9")),
        );
        assert_eq!(f.reran, 1);
        assert_eq!(ops.asked_again.len(), 1);
        let again = &ops.asked_again[0];
        assert_eq!(again.answer, "red");
        assert_eq!(again.first_output, "first-run-of-test:t0aaaaa");
        assert_eq!(again.rerun_output, "rerun-output");
        assert_eq!(ops.gone(), ["m1"]);
        assert_eq!(landed(&end), ["m2", "m3"]);
        assert!(ops.filed.is_empty());

        let (f, ops, end) = unreached_round(
            three(),
            false,
            Some(said(Outcome::Unreached, &[], "still unreached")),
        );
        assert_eq!(f.reran, 1, "a second unreached makes no second rerun");
        let why = held_why(end);
        assert!(why.contains("already reran unit-tests once"), "{why}");
        assert!(ops.ejected.is_empty());
    }

    #[test_id(tmlqjfg)]
    #[test]
    fn an_integration_tests_red_re_asked_after_a_red_rerun_goes_to_the_shared_unit_tests_row() {
        let (_, ops, end) = unreached_round(
            three(),
            false,
            Some(said(Outcome::Returned, &["m1"], "bad at x.rs:9")),
        );
        assert_eq!(ops.asked_again_rows, ["unit-tests"]);
        assert_eq!(landed(&end), ["m2", "m3"]);
    }

    fn reach_of(crates: Option<&[&str]>) -> Option<RoundReach> {
        Some(RoundReach {
            reading: "changed paths:\n- other/src/lib.rs: Crate(\"other\")\n".into(),
            crates: crates.map(|c| c.iter().map(|s| s.to_string()).collect()),
        })
    }

    /// How the red `pkg::it t::t0aaaaa` is reached.
    #[derive(Clone, Copy)]
    enum Via {
        Prior,
        Corpus,
        LaterPass,
    }

    fn unreachable_round(
        via: Via,
        members: Vec<Member>,
        rerun: Option<bool>,
        answer: Option<Failure>,
    ) -> (Fake, Ops, RoundEnd) {
        let mut f = match via {
            Via::Prior => Fake {
                prior_filter: Some(integration_red()),
                ..Fake::default()
            },
            Via::Corpus => Fake::of(vec![Pass {
                filter: Some(integration_red()),
                ..Pass::default()
            }]),
            Via::LaterPass => Fake::of(vec![
                Pass {
                    filter: Some(FilterRed {
                        name: "fence-x".into(),
                        failed: vec![],
                    }),
                    ..Pass::default()
                },
                Pass {
                    filter: Some(integration_red()),
                    ..Pass::default()
                },
            ]),
        };
        f.rerun_says = rerun;
        f.untold = rerun.is_none();
        let mut ops = Ops {
            reach: reach_of(Some(&["other"])),
            ..Ops::default()
        };
        if matches!(via, Via::LaterPass) {
            ops.says
                .insert("fence-x", said(Outcome::Mended, &[], "fixed"));
        }
        if let Some(a) = answer {
            ops.says.insert("unit-tests", a.clone());
            ops.then_says = Some(a);
        }
        let end = run(&mut f, &mut ops, members);
        (f, ops, end)
    }

    #[test_id(t3p1qk8)]
    #[test]
    fn a_red_no_change_of_the_round_reaches_is_rerun_at_once_and_settled_green_without_a_mender() {
        for via in [Via::Prior, Via::Corpus, Via::LaterPass] {
            for members in [vec![member("m1")], three()] {
                let (f, ops, end) = unreachable_round(via, members.clone(), Some(true), None);
                assert_eq!(landed(&end), ids(&members));
                assert_eq!(f.reran, 1, "one targeted rerun");
                assert!(
                    ops.asked.iter().all(|a| a != "unit-tests"),
                    "{:?}",
                    ops.asked
                );
                assert!(ops.disabled.is_empty() && ops.ejected.is_empty());
                assert_eq!(ops.filed, [vec!["test:t0aaaaa".to_string()]]);
                let kept = ops.unreached.last().unwrap();
                assert_eq!(kept.answer, "green");
                assert!(kept.reading.contains("other/src/lib.rs: Crate"), "{kept:?}");
                assert_eq!(kept.first_output, "first-run-of-test:t0aaaaa");
                assert_eq!(kept.rerun_output, "rerun-output");
                assert!(ops.incidents.is_empty(), "{:?}", ops.incidents);
            }
        }
    }

    #[test_id(tdh7m2c)]
    #[test]
    fn an_unreachable_red_whose_rerun_is_red_or_has_no_verdict_goes_to_its_mender_with_the_reading_and_both_runs(
    ) {
        let (f, ops, end) = unreachable_round(
            Via::Prior,
            three(),
            Some(false),
            Some(said(Outcome::Returned, &["m1"], "bad at x.rs:9")),
        );
        assert_eq!(f.reran, 1);
        assert_eq!(ops.asked, ["unit-tests"], "asked once, as any red is");
        assert!(ops.asked_again.is_empty(), "no mender row exists to re-ask");
        let again = &ops.unreached[0];
        assert!(again.reading.contains("other/src/lib.rs"), "{again:?}");
        assert_eq!(again.answer, "red");
        assert_eq!(again.first_output, "first-run-of-test:t0aaaaa");
        assert_eq!(again.rerun_output, "rerun-output");
        assert_eq!(ops.gone(), ["m1"]);
        assert_eq!(landed(&end), ["m2", "m3"]);
        assert!(ops.filed.is_empty());

        let (f, ops, end) = unreachable_round(
            Via::Prior,
            three(),
            None,
            Some(said(Outcome::Environment, &[], "the box lost its network")),
        );
        assert_eq!(f.reran, 1);
        assert_eq!(ops.asked, ["unit-tests"]);
        assert!(
            ops.unreached[0].answer.starts_with("no verdict"),
            "{:?}",
            ops.unreached
        );
        assert!(ops.unreached[0].reading.contains("other/src/lib.rs"));
        assert!(ops.ejected.is_empty());
        let why = held_why(end);
        assert!(why.contains("Environment"), "{why}");
    }

    #[test_id(tjr8c5w)]
    #[test]
    fn a_red_a_change_can_reach_or_whose_reach_cannot_be_read_is_asked_with_no_rerun() {
        let cases: [(Option<RoundReach>, &str); 4] = [
            (
                reach_of(Some(&["other", "pkg"])),
                "a member changes pkg or what it depends on",
            ),
            (reach_of(None), "a change that reaches every crate"),
            (None, "an unreadable reach"),
            (reach_of(Some(&["other"])), "a red naming no crate"),
        ];
        for (n, (reach, why)) in cases.into_iter().enumerate() {
            let mut f = Fake {
                prior_filter: Some(if n == 3 {
                    FilterRed {
                        name: "integration-tests".into(),
                        failed: vec!["FAIL dir:x t::t0aaaaa".into()],
                    }
                } else {
                    integration_red()
                }),
                ..Fake::default()
            };
            let mut ops = Ops {
                reach,
                ..Ops::saying("unit-tests", said(Outcome::Environment, &[], "x"))
            };
            let _ = run(&mut f, &mut ops, three());
            assert_eq!(f.reran, 0, "{why}");
            assert_eq!(ops.asked, ["unit-tests"], "{why}");
            assert!(ops.unreached.is_empty(), "{why}");
        }
    }

    #[test_id(ts0i41p)]
    #[test]
    fn an_environment_answer_holds_the_round_and_charges_nobody_in_a_round_of_any_size() {
        each_size(
            Some(said(Outcome::Environment, &[], "the box lost its network")),
            |_, _, ops, end| {
                nobody_leaves(&ops);
                assert!(matches!(end, RoundEnd::Environment(_)), "{end:?}");
                let why = held_why(end);
                assert!(why.contains("the box lost its network"), "{why}");
            },
        );
    }

    #[test_id(tsbmsxe)]
    #[test]
    fn a_mended_answer_rebuilds_on_the_mended_tip_and_lands_in_a_round_of_any_size() {
        each_size(
            Some(said(Outcome::Mended, &["m1"], "fixed")),
            |members, _, ops, end| {
                nobody_leaves(&ops);
                assert_eq!(
                    ops.rebuilt[0][0],
                    ("m1".to_string(), "m1-mended".to_string())
                );
                assert_eq!(landed(&end), ids(&members));
            },
        );
    }

    #[test_id(t8onrkd)]
    #[test]
    fn an_unsure_answer_holds_the_round_and_nothing_is_run_to_decide_it_in_a_round_of_any_size() {
        each_size(
            Some(said(Outcome::Unsure, &["m1"], "could be either")),
            |_, f, ops, end| {
                nobody_leaves(&ops);
                assert!(
                    f.mains.is_empty() && f.reran == 0,
                    "{:?} {}",
                    f.mains,
                    f.reran
                );
                assert!(held_why(end).contains("could be either"));
            },
        );
    }

    // covers: UC-landing-merge-queue-48
    #[test_id(tiw29ay)]
    #[test]
    fn no_answer_holds_the_round_and_nothing_is_run_to_decide_it_in_a_round_of_any_size() {
        each_size(None, |_, f, ops, end| {
            nobody_leaves(&ops);
            assert!(
                f.mains.is_empty() && f.reran == 0,
                "{:?} {}",
                f.mains,
                f.reran
            );
            assert_eq!(ops.recorded[0].1, "none");
            assert!(held_why(end).contains("no verdict by the deadline"));
            assert_eq!(ops.incidents[0].0, "unattributed");
        });
    }

    #[test_id(t8mvzc2)]
    #[test]
    fn a_return_made_before_the_attribution_starts_is_executed_and_that_red_is_not_asked_again() {
        let returned = Failure {
            suite: "unit-tests".into(),
            ..said(Outcome::Returned, &["m2"], "bad")
        };
        let mut f = Fake {
            prior_filter: Some(integration_red()),
            ..Fake::default()
        };
        let mut ops = Ops {
            mid_pass: vec![returned.clone()],
            ..Ops::default()
        };
        let end = run(&mut f, &mut ops, three());
        assert_eq!(ops.gone(), ["m2"]);
        assert!(ops.asked.is_empty(), "{:?}", ops.asked);
        assert_eq!(landed(&end), ["m1", "m3"]);

        let mut f = Fake {
            prior_filter: Some(integration_red()),
            prior_suites: vec!["test-b.sh".into()],
            ..Fake::default()
        };
        let mut ops = Ops {
            mid_pass: vec![returned],
            ..Ops::default()
        };
        held_why(run(&mut f, &mut ops, three()));
        assert_eq!(ops.gone(), ["m2"]);
        assert_eq!(ops.asked, ["test-b.sh"]);
    }

    #[test_id(ttlqrm1)]
    #[test]
    fn a_red_whose_mender_is_still_working_is_waited_on_and_no_pass_is_run_beside_it() {
        let mut f = Fake::default();
        let mut ops = Ops {
            live_rows: vec!["unit-tests".into()],
            ..Ops::saying("unit-tests", said(Outcome::Returned, &["m2"], "bad"))
        };
        let end = run(&mut f, &mut ops, three());
        assert!(f.mains.is_empty(), "{:?}", f.mains);
        assert_eq!(ops.asked, ["unit-tests"]);
        assert_eq!(landed(&end), ["m1", "m3"]);
    }

    #[test_id(tt42kbs)]
    #[test]
    fn a_flaky_answer_from_a_still_working_suite_mender_disables_that_suite() {
        let mut f = Fake::default();
        let mut ops = Ops {
            live_rows: vec!["test-b.sh".into()],
            ..Ops::saying("test-b.sh", said(Outcome::Flaky, &[], "flips"))
        };
        let end = run(&mut f, &mut ops, three());
        assert_eq!(ops.disabled, [["suite:test-b.sh"]]);
        assert_eq!(landed(&end), ["m1", "m2", "m3"]);
    }

    #[test_id(tonrpy3)]
    #[test]
    fn a_return_naming_no_member_of_the_round_holds_it() {
        let mut f = Fake {
            prior_filter: Some(integration_red()),
            ..Fake::default()
        };
        let mut ops = Ops::saying(
            "unit-tests",
            said(Outcome::Returned, &["stranger"], "not ours"),
        );
        let why = held_why(run(&mut f, &mut ops, three()));
        assert!(why.contains("naming no member"), "{why}");
        nobody_leaves(&ops);
    }

    #[test_id(t6867h4)]
    #[test]
    fn every_kind_of_red_is_put_to_the_mender_and_held_without_an_answer() {
        let filter = |name: &str| Pass {
            filter: Some(FilterRed {
                name: name.into(),
                failed: vec![],
            }),
            ..Pass::default()
        };
        let ends = |end: MainEnd| Pass {
            end: Some(end),
            ..Pass::default()
        };
        let dies = |why: &str| Pass {
            fails: Some(why.into()),
            ..Pass::default()
        };
        let mid_pass = [
            (ends(MainEnd::WorkspaceBuild), WORKSPACE_BUILD),
            (ends(MainEnd::ConfigDelta), CONFIG_DELTA),
            (filter("spira-lint"), "spira-lint"),
            (filter("fence-fixture-config"), "fence-fixture-config"),
            (filter("integration-tests"), "unit-tests"),
            (red(&["test-a.sh"]), "test-a.sh"),
            (
                dies("round-vm: PHASE-FAILED phase=suites rc=137"),
                RUNNER_ABORT,
            ),
            (dies("testenv: spira.x is not declared"), CONFIG_FAULT),
            (
                Pass {
                    install_failed: true,
                    ..dies("round-vm: the install failed")
                },
                INSTALL,
            ),
        ];
        let prior = [
            (
                Fake {
                    prior_build: Some("error[E0063]".into()),
                    ..Fake::default()
                },
                WORKSPACE_BUILD,
            ),
            (
                Fake {
                    prior_suites: vec!["test-b.sh".into()],
                    ..Fake::default()
                },
                "test-b.sh",
            ),
        ];
        let rounds = mid_pass
            .into_iter()
            .map(|(p, row)| (Fake::of(vec![p]), row))
            .chain(prior);
        for (mut f, row) in rounds {
            let mut ops = Ops::default();
            let end = run(&mut f, &mut ops, vec![member("m1")]);
            assert_eq!(ops.asked, [row]);
            assert!(matches!(end, RoundEnd::Faulted(_)), "{row}: {end:?}");
            assert!(
                ops.incidents[0].1[0].contains(UNJUDGED_END),
                "{row}: {:?}",
                ops.incidents
            );
            nobody_leaves(&ops);
            assert_eq!(f.reran, 0, "{row}");
        }
    }

    #[test_id(tnnkunq)]
    #[test]
    fn an_unjudged_red_ends_the_round_and_the_incident_names_the_state_and_each_moved_head() {
        let answers = [
            said(Outcome::Returned, &[], "early diagnosis"),
            said(Outcome::Unsure, &[], "early diagnosis"),
            said(Outcome::Environment, &[], "early diagnosis"),
        ];
        for answer in answers {
            let mut f = Fake::of(vec![red(&["test-a.sh"])]);
            let mut ops = Ops {
                heads: [("m1", "m1-tip"), ("m2", "m2-late-mend")]
                    .map(|(m, t)| (m.to_string(), t.to_string()))
                    .into(),
                ..Ops::saying("test-a.sh", answer)
            };
            let why = held_why(run(&mut f, &mut ops, three()));
            assert_eq!(ops.incidents[0], ("unattributed".into(), vec![why.clone()]));
            assert!(why.contains(UNJUDGED_END), "{why}");
            assert!(why.contains("members: m1,m2,m3"), "{why}");
            assert!(
                why.contains("m2 is at m2-late-mend (the round held m2-tip)"),
                "{why}"
            );
            assert!(!why.contains("m1 is at"), "{why}");
            assert!(why.contains("early diagnosis"), "{why}");
            nobody_leaves(&ops);
        }
    }

    fn expired_row(moved: &[(&str, &str)]) -> Ops {
        Ops {
            expired: vec!["test-a.sh"],
            moved_branches: moved
                .iter()
                .map(|(m, t)| (m.to_string(), t.to_string()))
                .collect(),
            ..Ops::saying(
                "test-a.sh",
                lapsed(
                    Lapse::Expired {
                        deadline: "then".into(),
                    },
                    "early diagnosis",
                ),
            )
        }
    }

    fn lapsed(lapse: Lapse, diagnosis: &str) -> Failure {
        Failure {
            lapse: Some(lapse),
            ..said(Outcome::Returned, &[], diagnosis)
        }
    }

    #[test_id(t5yq3eh)]
    #[test]
    fn a_return_no_mender_made_holds_the_round_as_what_it_was_and_its_text_names_no_incident() {
        let capped = "mend cap: 3 mends\nan old diagnosis\nits second line";
        let closed = format!("half done\n{}", lifecycle::mending::BATCH_CLOSED);
        let cases = [
            (
                Lapse::Refused,
                "fix no longer applies",
                "mend refused: fix no longer applies,".to_string(),
            ),
            (
                Lapse::Refused,
                capped,
                format!("mend refused (partial diagnosis and reason): {capped},"),
            ),
            (
                Lapse::BatchClosed,
                closed.as_str(),
                "the batch closed before its mender answered; partial diagnosis: half done,"
                    .to_string(),
            ),
        ];
        for (lapse, diagnosis, told) in cases {
            let mut f = Fake::of(vec![red(&["test-a.sh", "test-b.sh"])]);
            let mut ops = Ops::saying("test-a.sh", lapsed(lapse, diagnosis));
            ops.says
                .insert("test-b.sh", said(Outcome::Unsure, &[], "cannot say"));
            let why = held_why(run(&mut f, &mut ops, three()));
            assert!(why.contains(&told), "{why}");
            assert!(!why.contains("said Returned"), "{why}");
            assert_eq!(
                ops.incidents,
                [(
                    "unattributed".to_string(),
                    vec!["test-a.sh".to_string(), "test-b.sh".to_string()]
                )]
            );
            assert_eq!(ops.details, [why]);
            nobody_leaves(&ops);
        }
    }

    fn settled(outcome: Outcome, kind: &str, members: &[&str]) -> Failure {
        Failure {
            lapse: Some(Lapse::Settled { kind: kind.into() }),
            ..said(outcome, members, "leaning on it")
        }
    }

    const SETTLED_FLAKY: &str = "settled at its deadline on the mender's provisional flaky";

    #[test_id(t6if9so)]
    #[test]
    fn a_red_whose_row_expired_at_a_provisional_flaky_disables_the_tests_and_lands_the_round() {
        let mut f = Fake::of(vec![red(&["test-a.sh"])]);
        let mut ops = Ops::saying("test-a.sh", settled(Outcome::Flaky, "flaky", &[]));
        let end = run(&mut f, &mut ops, three());
        assert_eq!(ops.disabled, [vec!["suite:test-a.sh".to_string()]]);
        assert_eq!(landed(&end), ["m1", "m2", "m3"]);
        assert!(
            ops.disabled_why[0].starts_with(SETTLED_FLAKY),
            "{:?}",
            ops.disabled_why
        );
    }

    #[test_id(tt2xmx3)]
    #[test]
    fn a_red_whose_row_expired_at_a_provisional_return_ejects_the_named_member_saying_so() {
        let mut f = Fake::of(vec![red(&["test-a.sh"]), red(&[])]);
        let mut ops = Ops::saying("test-a.sh", settled(Outcome::Returned, "return", &["m2"]));
        run(&mut f, &mut ops, three());
        assert_eq!(ops.ejected, [("m2".to_string(), true)]);
        let why = &ops.returned[0].1;
        assert!(
            why.contains("settled at its deadline on the mender's provisional return")
                && why.contains("leaning on it"),
            "{why}"
        );
    }

    #[test_id(tyvqxp4)]
    #[test]
    fn a_red_whose_row_expired_at_a_provisional_unsure_ends_unjudged_naming_the_settlement() {
        let mut f = Fake::of(vec![red(&["test-a.sh"])]);
        let mut ops = Ops::saying("test-a.sh", settled(Outcome::Unsure, "unsure", &[]));
        let why = held_why(run(&mut f, &mut ops, three()));
        assert!(
            why.contains("settled at its deadline on the mender's provisional unsure"),
            "{why}"
        );
        assert!(why.contains(UNJUDGED_END), "{why}");
        nobody_leaves(&ops);
    }

    #[test_id(t4j17rq)]
    #[test]
    fn only_a_mender_given_environment_verdict_lifts_the_solo_trial() {
        let given = || said(Outcome::Environment, &[], "docker froze");
        let lean = || settled(Outcome::Environment, "environment", &[]);
        let cases = [
            (vec![given(), given()], true),
            (vec![lean(), lean()], false),
            (vec![given(), lean()], false),
            (
                vec![given(), said(Outcome::Unsure, &[], "cannot say")],
                false,
            ),
        ];
        for (answers, environment) in cases {
            let mut f = Fake::of(vec![red(&["test-a.sh", "test-b.sh"])]);
            let mut ops = Ops::saying("test-a.sh", answers[0].clone());
            ops.says.insert("test-b.sh", answers[1].clone());
            let end = run(&mut f, &mut ops, three());
            assert_eq!(
                matches!(end, RoundEnd::Environment(_)),
                environment,
                "{end:?}"
            );
            assert!(
                environment || matches!(end, RoundEnd::Faulted(_)),
                "{end:?}"
            );
            nobody_leaves(&ops);
        }
    }

    #[test_id(terf9e7)]
    #[test]
    fn a_commit_an_expired_mender_left_is_carried_and_its_provisional_return_is_not_acted_on() {
        let mut f = Fake::of(vec![red(&["test-a.sh"])]);
        let mut ops = Ops {
            expired: vec!["test-a.sh"],
            moved_branches: [("m2".to_string(), "m2-late-mend".to_string())].into(),
            ..Ops::saying("test-a.sh", settled(Outcome::Returned, "return", &["m3"]))
        };
        let end = run(&mut f, &mut ops, three());
        assert_eq!(
            ops.rebuilt[0][1],
            ("m2".to_string(), "m2-late-mend".to_string())
        );
        assert_eq!(landed(&end), ["m1", "m2", "m3"]);
        nobody_leaves(&ops);
    }

    #[test_id(tkor1us)]
    #[test]
    fn a_commit_an_expired_mender_left_beats_its_provisional_flaky_too() {
        let mut f = Fake::of(vec![red(&["test-a.sh"])]);
        let mut ops = Ops {
            expired: vec!["test-a.sh"],
            moved_branches: [("m2".to_string(), "m2-late-mend".to_string())].into(),
            ..Ops::saying("test-a.sh", settled(Outcome::Flaky, "flaky", &[]))
        };
        let end = run(&mut f, &mut ops, three());
        assert!(ops.disabled.is_empty(), "{:?}", ops.disabled);
        assert_eq!(
            ops.rebuilt[0][1],
            ("m2".to_string(), "m2-late-mend".to_string())
        );
        assert_eq!(landed(&end), ["m1", "m2", "m3"]);
    }

    #[test_id(tq4m7wd)]
    #[test]
    fn a_red_whose_mender_row_nobody_picked_up_ends_the_round_naming_the_pickup_and_why() {
        let reason = "6/6 dwarf(s) live across the whole fleet — not calling";
        let unpicked = Failure {
            lapse: Some(Lapse::Unpicked),
            ..said(
                Outcome::Unsure,
                &[],
                &format!("no mender picked up test-a.sh within 900 s of its red; {reason}"),
            )
        };
        let mut f = Fake::of(vec![red(&["test-a.sh"])]);
        let mut ops = Ops::saying("test-a.sh", unpicked);
        let why = held_why(run(&mut f, &mut ops, three()));
        assert!(
            why.contains("no mender picked up test-a.sh within 900 s"),
            "{why}"
        );
        assert!(why.contains(reason), "{why}");
        assert!(!why.contains("its mender gave no answer"), "{why}");
        assert!(
            ops.incidents[0].1[0].contains(reason),
            "{:?}",
            ops.incidents
        );
        nobody_leaves(&ops);
    }

    fn silent_testenv() -> FilterRed {
        FilterRed {
            name: REPO_TESTENV.into(),
            failed: vec![],
        }
    }

    #[test_id(tei09gl)]
    #[test]
    fn a_pass_the_queue_ended_without_a_verdict_asks_no_mender_and_ends_naming_its_fault() {
        let fault = "FAULT phase=fence-metrics-ready rc=75: round-vm: FENCE NO VERDICT: grafana-load metrics-ready: the round is not judged";
        let mut f = Fake {
            prior_filter: Some(silent_testenv()),
            ..Fake::default()
        };
        let mut ops = Ops {
            no_verdict: Some(fault.into()),
            ..Ops::default()
        };
        let why = held_why(run(&mut f, &mut ops, three()));
        assert!(why.contains(fault), "{why}");
        assert!(!why.contains("its mender gave no answer"), "{why}");
        assert!(ops.asked.is_empty(), "{:?}", ops.asked);
        assert!(ops.incidents[0].1[0].contains(fault), "{:?}", ops.incidents);
        nobody_leaves(&ops);
    }

    #[test_id(tm8vk2z)]
    #[test]
    fn a_pass_that_faulted_in_its_setup_ends_as_a_setup_fault_with_no_mender_and_no_incident() {
        let line = "ROUND-FAULT: FAULT phase=image rc=2: round-vm: CONTAINER-BACKEND: container backend podman: the daemon does not answer ()";
        let mut f = Fake {
            prior_filter: Some(silent_testenv()),
            prior_setup: Some(line.into()),
            ..Fake::default()
        };
        let mut ops = Ops::default();
        match run(&mut f, &mut ops, three()) {
            RoundEnd::SetupFault(said) => assert_eq!(said, line),
            other => panic!("not a setup fault: {other:?}"),
        }
        assert!(ops.asked.is_empty(), "{:?}", ops.asked);
        assert!(ops.incidents.is_empty(), "{:?}", ops.incidents);
        nobody_leaves(&ops);
    }

    #[test_id(tnun40u)]
    #[test]
    fn a_pass_with_a_verdict_whose_ci_entry_was_red_still_asks_the_testenv_mender() {
        let mut f = Fake {
            prior_filter: Some(silent_testenv()),
            ..Fake::default()
        };
        let mut ops = Ops::saying("testenv", said(Outcome::Returned, &["m2"], "ci red"));
        run(&mut f, &mut ops, three());
        assert_eq!(ops.asked, ["testenv"]);
    }

    #[test_id(tk8gz4h)]
    #[test]
    fn a_pass_without_a_verdict_that_recorded_a_real_red_still_asks_that_reds_mender() {
        let mut f = Fake {
            prior_filter: Some(integration_red()),
            ..Fake::default()
        };
        let mut ops = Ops {
            no_verdict: Some("FAULT phase=x rc=75".into()),
            ..Ops::saying("unit-tests", said(Outcome::Returned, &["m2"], "bad"))
        };
        run(&mut f, &mut ops, three());
        assert_eq!(ops.asked, ["unit-tests"]);
    }

    #[test_id(t6okj3e)]
    #[test]
    fn a_fix_left_on_a_member_branch_by_an_expired_mender_is_verified_and_lands_uncharged() {
        let mut f = Fake::of(vec![red(&["test-a.sh"])]);
        let mut ops = expired_row(&[("m2", "m2-late-mend")]);
        let end = run(&mut f, &mut ops, three());
        assert_eq!(
            ops.rebuilt[0][1],
            ("m2".to_string(), "m2-late-mend".to_string())
        );
        assert_eq!(
            f.mains[1],
            (MainKind::Verify, vec!["test-a.sh".to_string()])
        );
        assert_eq!(landed(&end), ["m1", "m2", "m3"]);
        nobody_leaves(&ops);
        assert!(ops.incidents.is_empty(), "{:?}", ops.incidents);
    }

    #[test_id(tky6dhp)]
    #[test]
    fn an_expired_mender_whose_member_branches_did_not_move_holds_the_round_at_its_tips() {
        let mut f = Fake::of(vec![red(&["test-a.sh"])]);
        let mut ops = expired_row(&[]);
        let why = held_why(run(&mut f, &mut ops, three()));
        assert!(why.contains("naming no member"), "{why}");
        assert_eq!(f.mains.len(), 1, "nothing changed, so nothing is run again");
        assert!(ops.rebuilt.is_empty(), "{:?}", ops.rebuilt);
        assert_eq!(ops.incidents[0].0, "unattributed");
        nobody_leaves(&ops);
    }

    #[test_id(t6x63ev)]
    #[test]
    fn a_moved_branch_does_not_answer_a_red_whose_mender_row_did_not_expire() {
        let mut f = Fake::of(vec![red(&["test-a.sh", "test-b.sh"])]);
        let mut ops = expired_row(&[("m2", "m2-late-mend")]);
        let why = held_why(run(&mut f, &mut ops, three()));
        assert!(
            why.contains("test-b.sh") && !why.contains("test-a.sh"),
            "{why}"
        );
        assert_eq!(f.mains.len(), 1);
        nobody_leaves(&ops);
    }

    #[test_id(t4n4kz9)]
    #[test]
    fn a_carry_that_cannot_be_told_holds_the_round_as_an_unanswered_red_does() {
        let mut f = Fake::of(vec![red(&["test-a.sh"])]);
        let mut ops = Ops {
            refuse_carry: Some("spira-lc is away".into()),
            ..expired_row(&[])
        };
        let why = held_why(run(&mut f, &mut ops, three()));
        assert!(why.contains("naming no member"), "{why}");
        assert_eq!(ops.incidents[0].0, "unattributed");
        nobody_leaves(&ops);
    }

    #[test_id(t69trgk)]
    #[test]
    fn an_on_time_mend_that_already_holds_the_expired_menders_commit_reruns_both_reds() {
        let mut f = Fake::of(vec![red(&["test-a.sh", "test-b.sh"])]);
        let mut ops = expired_row(&[("m2", "m2-both")]);
        ops.says
            .insert("test-b.sh", said(Outcome::Mended, &["m2"], "fixed"));
        ops.tips = [("m2".to_string(), "m2-both".to_string())].into();
        let end = run(&mut f, &mut ops, three());
        assert_eq!(
            f.mains[1],
            (
                MainKind::Verify,
                vec!["test-a.sh".to_string(), "test-b.sh".to_string()]
            )
        );
        assert_eq!(landed(&end), ["m1", "m2", "m3"]);
    }

    #[test_id(tpvdr00)]
    #[test]
    fn a_runner_error_that_is_no_red_is_returned_as_it_is() {
        let mut f = Fake::of(vec![Pass {
            fails: Some("round-vm: no capacity".into()),
            ..Pass::default()
        }]);
        let mut ops = Ops::default();
        let err = attribute_round(&mut f, &mut ops, &corpus(), three()).unwrap_err();
        assert_eq!(err, "round-vm: no capacity");
        assert!(ops.asked.is_empty());
    }

    #[test_id(tkpihxa)]
    #[test]
    fn a_returned_suite_red_leaves_and_only_the_red_suites_are_verified_on_the_survivors() {
        let mut f = Fake::of(vec![red(&["test-a.sh"])]);
        let mut ops = Ops::saying("test-a.sh", said(Outcome::Returned, &["m2"], "bad"));
        let end = run(&mut f, &mut ops, three());
        assert_eq!(ops.gone(), ["m2"]);
        assert_eq!(
            f.mains[1],
            (MainKind::Verify, vec!["test-a.sh".to_string()])
        );
        assert_eq!(landed(&end), ["m1", "m3"]);
    }

    #[test_id(tm3v8qe)]
    #[test]
    fn a_return_that_mends_another_member_runs_on_without_the_one_and_with_the_others_fix() {
        let returned = |suite: &str| Failure {
            suite: suite.into(),
            ..said(Outcome::Returned, &["m2"], "bad")
        };
        let fixed: BTreeMap<Id, String> = [("m3".to_string(), "m3-fixed".to_string())].into();
        // Answered when asked, seen beside the running pass, and already on the row at the start.
        let asked = (
            Fake::of(vec![red(&["test-a.sh"])]),
            Ops::saying("test-a.sh", said(Outcome::Returned, &["m2"], "bad")),
        );
        let beside = (
            Fake::default(),
            Ops {
                mid_pass: vec![returned("test-a.sh")],
                ..Ops::default()
            },
        );
        let already = (
            Fake {
                prior_filter: Some(integration_red()),
                ..Fake::default()
            },
            Ops {
                mid_pass: vec![returned("unit-tests")],
                ..Ops::default()
            },
        );
        for (mut f, mut ops) in [asked, beside, already] {
            ops.tips = fixed.clone();
            let end = run(&mut f, &mut ops, three());
            assert_eq!(
                ops.rebuilt.last().unwrap(),
                &[
                    ("m1".to_string(), "m1-tip".to_string()),
                    ("m3".to_string(), "m3-fixed".to_string()),
                ]
            );
            assert_eq!(landed(&end), ["m1", "m3"]);
        }
    }

    #[test_id(t1taova)]
    #[test]
    fn the_returns_leave_before_a_second_unanswered_red_holds_the_round() {
        let mut f = Fake::of(vec![red(&["test-a.sh", "test-b.sh"])]);
        let mut ops = Ops::saying("test-a.sh", said(Outcome::Returned, &["m2"], "bad"));
        let why = held_why(run(&mut f, &mut ops, three()));
        assert_eq!(ops.gone(), ["m2"]);
        assert_eq!(
            ops.rebuilt
                .iter()
                .map(|r| r.iter().map(|(id, _)| id.as_str()).collect())
                .collect::<Vec<Vec<_>>>(),
            [["m1", "m3"]],
            "the held tree no longer holds the returned member"
        );
        assert!(
            why.contains("test-b.sh") && why.ends_with("members: m1,m3"),
            "{why}"
        );
    }

    #[test_id(tdeg4ju)]
    #[test]
    fn a_member_stacked_on_a_returned_one_leaves_with_it_uncharged() {
        let mut m1 = member("m1");
        m1.stack.insert("m2".into(), "m2-tip".into());
        let mut f = Fake {
            prior_filter: Some(integration_red()),
            ..Fake::default()
        };
        let mut ops = Ops::saying("unit-tests", said(Outcome::Returned, &["m2"], "bad"));
        let end = run(&mut f, &mut ops, vec![m1, member("m2"), member("m3")]);
        assert_eq!(
            ops.ejected,
            [("m1".to_string(), false), ("m2".to_string(), true)]
        );
        assert_eq!(landed(&end), ["m3"]);
    }

    #[test_id(tg1i95t)]
    #[test]
    fn a_returned_member_is_held_to_the_failing_tests_of_the_red_it_was_returned_for() {
        let mut f = Fake {
            prior_filter: Some(integration_red()),
            ..Fake::default()
        };
        let mut ops = Ops::saying("unit-tests", said(Outcome::Returned, &["m2"], "bad"));
        run(&mut f, &mut ops, three());
        assert_eq!(
            ops.failing,
            [(
                "m2".to_string(),
                "unit-tests".to_string(),
                vec!["test:t0aaaaa".to_string()]
            )]
        );
    }

    #[test_id(t0sohqf)]
    #[test]
    fn each_red_filter_of_a_pass_is_asked_about_and_a_flaky_answer_disables_only_its_own_tests() {
        let fence = FilterRed {
            name: "fence-x".into(),
            failed: vec![],
        };
        let mut f = Fake {
            prior_filter: Some(fence),
            second_filter: Some(integration_red()),
            ..Fake::default()
        };
        let mut ops = Ops::saying("fence-x", said(Outcome::Flaky, &[], "timing"));
        let why = held_why(run(&mut f, &mut ops, three()));
        assert_eq!(ops.asked, ["fence-x", "unit-tests"]);
        assert!(ops.disabled.is_empty(), "{:?}", ops.disabled);
        assert!(why.contains("no test the registry can disable"), "{why}");
    }

    #[test_id(t4m5x0y)]
    #[test]
    fn a_flaky_suite_is_disabled_and_not_verified_again() {
        let mut f = Fake::of(vec![red(&["test-a.sh"])]);
        let mut ops = Ops::saying("test-a.sh", said(Outcome::Flaky, &[], "timing"));
        let end = run(&mut f, &mut ops, three());
        assert_eq!(ops.disabled, [vec!["suite:test-a.sh".to_string()]]);
        assert_eq!(landed(&end), ["m1", "m2", "m3"]);
        assert_eq!(f.mains.len(), 1, "{:?}", f.mains);
    }

    fn flip_round(failed: &[String], ops: &mut Ops) -> RoundEnd {
        let mut f = Fake {
            prior_filter: Some(FilterRed {
                name: "unit-tests".into(),
                failed: failed.to_vec(),
            }),
            ..Fake::default()
        };
        ops.says
            .insert("unit-tests", said(Outcome::Flaky, &[], "timing"));
        run(&mut f, ops, three())
    }

    #[test_id(t80c9cd)]
    #[test]
    fn a_third_pass_that_would_flip_again_ends_the_round_on_the_tests_it_flipped_charging_no_member(
    ) {
        let mut ops = Ops {
            judged_before: vec![vec!["test:t0facta".into()], vec!["test:t0factb".into()]],
            ..Ops::default()
        };
        let end = flip_round(&["FAIL tiny t::c::t0factc".to_string()], &mut ops);
        let RoundEnd::FlipLimit { tests } = end else {
            panic!("{end:?}")
        };
        assert_eq!(tests, vec!["test:t0facta", "test:t0factb", "test:t0factc"]);
        nobody_leaves(&ops);
    }

    #[test_id(t2igg33)]
    #[test]
    fn a_failure_to_disable_a_flip_holds_the_round_naming_it() {
        let mut ops = Ops {
            refuse_disable: Some("registry locked".into()),
            ..Ops::default()
        };
        let why = held_why(flip_round(
            &["FAIL tiny t::a::t0facta".to_string()],
            &mut ops,
        ));
        assert!(
            why.contains("registry locked") && why.contains("test:t0facta"),
            "{why}"
        );
        // incident keeps a red carrying this wording open across green rounds.
        let flaky = format!("red: {}", mender_said("Flaky"));
        assert!(why.contains(&flaky), "{why}");
    }

    fn flaky_pass(failed: &[String], answer: Failure) -> (Fake, Ops, RoundEnd) {
        let red_pass = Pass {
            filter: Some(FilterRed {
                name: "unit-tests".into(),
                failed: failed.to_vec(),
            }),
            ..Pass::default()
        };
        let mut f = Fake::of(vec![red_pass, red(&[])]);
        let mut ops = Ops::saying("unit-tests", answer);
        let end = run(&mut f, &mut ops, three());
        (f, ops, end)
    }

    fn six_flaky_lines() -> (Vec<String>, Vec<String>) {
        (0..6)
            .map(|i| {
                (
                    format!("FAIL loom::it t::t0flak{i}"),
                    format!("test:t0flak{i}"),
                )
            })
            .unzip()
    }

    #[test_id(tvvu3uo)]
    #[test]
    fn a_flaky_answer_disables_every_named_test_however_many_and_the_next_green_pass_lands() {
        let (lines, ids) = six_flaky_lines();
        let (f, ops, end) = flaky_pass(&lines, said(Outcome::Flaky, &[], "host load"));
        assert_eq!(ops.disabled, [ids]);
        assert_eq!(landed(&end), ["m1", "m2", "m3"]);
        assert_eq!(f.mains.len(), 2, "{:?}", f.mains);
    }

    #[test_id(tqj3q27)]
    #[test]
    fn a_provisional_flaky_settled_at_its_deadline_disables_every_named_test_however_many() {
        let (lines, ids) = six_flaky_lines();
        let (_, ops, end) = flaky_pass(&lines, settled(Outcome::Flaky, "flaky", &[]));
        assert_eq!(ops.disabled, [ids]);
        assert_eq!(landed(&end), ["m1", "m2", "m3"]);
    }

    #[test_id(tahssod)]
    #[test]
    fn a_flaky_red_with_an_id_less_line_disables_the_named_tests_and_holds_on_the_rest() {
        let lines = [
            "FAIL loom::it t::t0flaka".to_string(),
            "FAIL test:it t".to_string(),
            "FAIL loom::it t::t0flakb".to_string(),
        ];
        let (f, ops, end) = flaky_pass(&lines, said(Outcome::Flaky, &[], "host load"));
        assert_eq!(
            ops.disabled,
            [vec!["test:t0flaka".to_string(), "test:t0flakb".to_string()]]
        );
        let why = held_why(end);
        assert!(why.contains("no test the registry can disable"), "{why}");
        assert_eq!(f.mains.len(), 1, "{:?}", f.mains);
    }

    #[test_id(tns2qtc)]
    #[test]
    fn an_integration_flip_in_a_directory_is_named_by_its_test_id() {
        let mut f = Fake {
            prior_filter: Some(FilterRed {
                name: "integration-tests".into(),
                failed: vec!["FAIL dir:testenv lint_x::t0lintx".into()],
            }),
            ..Fake::default()
        };
        let mut ops = Ops::saying("unit-tests", said(Outcome::Flaky, &[], "timing"));
        let end = run(&mut f, &mut ops, three());
        assert_eq!(ops.disabled, vec![vec!["test:t0lintx".to_string()]]);
        assert_eq!(landed(&end), vec!["m1", "m2", "m3"]);
    }

    #[test_id(t69wdg9)]
    #[test]
    fn a_path_attribution_line_is_no_failing_test_id_and_a_failing_line_is() {
        assert_eq!(
            flip_ids(&["unit-tests: names spira-lc/src/serve/tests/sweep.rs".into()]),
            None
        );
        assert_eq!(
            flip_ids(&["FAIL spira-lc::bin/spira-lc serve::tests::sweep::t::t0aaaaa".into()]),
            Some(vec!["test:t0aaaaa".to_string()])
        );
    }

    #[test_id(tl1d2e3)]
    #[test]
    fn line_id_is_the_last_segment_of_the_test_name_when_it_is_an_id() {
        assert_eq!(
            line_id("FAIL tiny t::drop::t0aaaaa"),
            Some("test:t0aaaaa".to_string())
        );
        assert_eq!(
            line_id("FAIL dir:x t::drop::t0aaaaa"),
            Some("test:t0aaaaa".to_string())
        );
        assert_eq!(line_id("FAIL tiny t::drop"), None);
        assert_eq!(line_id("FAIL tiny t::drop::T0aaaaa"), None);
    }

    #[test_id(tk88cxb)]
    #[test]
    fn a_failing_line_whose_test_has_no_id_is_not_a_flip() {
        assert_eq!(flip_ids(&["FAIL test:it t".into()]), None);
        assert_eq!(flip_ids(&["FAIL test:none t".into()]), None);
    }

    #[test_id(t818ner)]
    #[test]
    fn a_refused_eject_ends_the_round_with_the_refusal_and_starts_no_pass() {
        let mut f = Fake {
            prior_filter: Some(integration_red()),
            ..Fake::default()
        };
        let mut ops = Ops {
            refuse_eject: Some("eject of m1 from b refused: --suites names gate".into()),
            ..Ops::saying("unit-tests", said(Outcome::Returned, &["m1"], "bad"))
        };
        match run(&mut f, &mut ops, three()) {
            RoundEnd::EjectRefused(why) => {
                assert!(why.contains("refused: --suites names gate"), "{why}")
            }
            other => panic!("{other:?}"),
        }
        assert!(f.mains.is_empty(), "{:?}", f.mains);
    }

    #[test_id(tflpjtl)]
    #[test]
    fn a_rerun_a_mender_left_is_run_without_the_removed_members_and_answered_beside_it() {
        use lifecycle::mending::{ProbeAnswer, ProbeRequest};
        let scratch = testkit::TempDir::new("serve-probes");
        let dir = scratch.path().to_path_buf();
        let ask = |without: &[&str]| {
            let req = ProbeRequest {
                batch: "b".into(),
                pass: 1,
                suite: "unit-tests".into(),
                tests: vec!["FAIL pkg::bin t".into()],
                without: without.iter().map(|w| w.to_string()).collect(),
            };
            std::fs::write(dir.join(format!("{}.req", req.id())), req.to_json()).unwrap();
            dir.join(format!("{}.ans", req.id()))
        };
        let (with_m3, without_m3) = (ask(&[]), ask(&["m3"]));
        let mut f = Fake::default();
        serve_probe_requests(&mut f, &dir, &three(), None);
        let answer = |p: &std::path::Path| {
            ProbeAnswer::from_json(&std::fs::read_to_string(p).unwrap()).unwrap()
        };
        assert!(
            matches!(answer(&without_m3), ProbeAnswer::Green { .. }),
            "{:?}",
            answer(&without_m3)
        );
        assert!(
            matches!(answer(&with_m3), ProbeAnswer::Red { .. }),
            "{:?}",
            answer(&with_m3)
        );
        let asked = f.reran;
        serve_probe_requests(&mut f, &dir, &three(), None);
        assert_eq!(f.reran, asked, "an answered request is not run again");
    }

    fn slow_pass_and_a_return(named: &str, members: Vec<Member>) -> (Fake, Ops, RoundEnd) {
        let mut f = Fake::of(vec![Pass {
            takes: [("test-b.sh", 600)].into(),
            ..red(&["test-a.sh"])
        }]);
        let mut ops = Ops {
            mid_pass: vec![Failure {
                suite: "test-a.sh".into(),
                ..said(Outcome::Returned, &[named], "bad at x.rs:9")
            }],
            ..Ops::default()
        };
        // A mid-pass return is read before the poll, so the red suite is seen first.
        ops.says
            .insert("test-a.sh", said(Outcome::Unsure, &[], "later"));
        let end = run(&mut f, &mut ops, members);
        (f, ops, end)
    }

    #[test_id(tahzb3y)]
    #[test]
    fn a_return_that_settles_while_the_pass_runs_ejects_its_member_and_verifies_the_survivors() {
        let (f, ops, end) = slow_pass_and_a_return("m2", vec![member("m1"), member("m2")]);
        assert!(f.t < 600, "the leg sat until t+{}", f.t.min(600));
        assert!(
            ops.returned[0].0 == "m2" && ops.returned[0].1.contains("bad at x.rs:9"),
            "{:?}",
            ops.returned
        );
        assert_eq!(
            ops.recorded[0],
            ("test-a.sh".to_string(), "returned", vec!["m2".to_string()])
        );
        assert_eq!(ops.rebuilt[0], [("m1".to_string(), "m1-tip".to_string())]);
        assert_eq!(
            f.mains[1],
            (MainKind::Verify, vec!["test-a.sh".to_string()])
        );
        assert_eq!(landed(&end), ["m1"]);
    }

    #[test_id(t1f6b56)]
    #[test]
    fn a_return_naming_no_round_member_leaves_the_pass_running() {
        let (f, ops, _) = slow_pass_and_a_return("stranger", vec![member("m1"), member("m2")]);
        assert!(ops.ejected.is_empty());
        assert_eq!(f.mains.len(), 1);
    }

    #[test_id(tdnbw9t)]
    #[test]
    fn a_suite_the_returned_member_adds_is_not_verified_on_the_tree_without_it() {
        let mut f = Fake::of(vec![red(&["test-a.sh"])]);
        let mut ops = Ops {
            adds: vec![("test-a.sh", "m2")],
            ..Ops::saying("test-a.sh", said(Outcome::Returned, &["m2"], "bad"))
        };
        let end = run(&mut f, &mut ops, three());
        assert_eq!(landed(&end), ["m1", "m3"]);
        assert_eq!(f.mains.len(), 1, "{:?}", f.mains);
    }

    #[test_id(tm8ull9)]
    #[test]
    fn a_member_ejected_beside_the_running_pass_stops_it_and_the_next_pass_runs_without_it_unjudged(
    ) {
        let mut f = Fake {
            ejected_beside: vec![(10, vec!["m2".into()])],
            ..Fake::default()
        };
        let mut ops = Ops::default();
        let end = run(&mut f, &mut ops, three());
        assert!(
            ops.ejected.is_empty(),
            "the verb recorded the eject: {:?}",
            ops.ejected
        );
        assert!(ops.asked.is_empty());
        assert_eq!(f.mains.len(), 2, "{:?}", f.mains);
        assert_eq!(f.mains[1], (MainKind::Corpus, corpus()));
        assert_eq!(landed(&end), ["m1", "m3"]);
    }

    #[test_id(twv7n33)]
    #[test]
    fn every_member_ejected_beside_the_running_pass_empties_the_round() {
        let mut f = Fake {
            ejected_beside: vec![(10, vec!["m1".into(), "m2".into()])],
            ..Fake::default()
        };
        let end = run(
            &mut f,
            &mut Ops::default(),
            vec![member("m1"), member("m2")],
        );
        assert!(matches!(end, RoundEnd::Emptied(_)), "{end:?}");
    }

    #[test_id(trr3rbb)]
    #[test]
    fn a_member_whose_conflict_a_mender_resolved_is_in_the_first_pass_at_its_resolution_tip() {
        let mut f = Fake::default();
        let resolved = Member {
            tip: "m1-resolved".into(),
            ..member("m1")
        };
        let mut ops = Ops {
            merges: Some(Next {
                members: vec![resolved, member("m2")],
                left: vec![],
            }),
            ..Ops::default()
        };
        let end = run(&mut f, &mut ops, vec![member("m1"), member("m2")]);
        assert_eq!(
            ops.rebuilt[0][0],
            ("m1".to_string(), "m1-resolved".to_string())
        );
        assert!(
            ops.ejected.is_empty() && ops.unmerged.is_empty(),
            "nobody is sent back: {:?}",
            ops.ejected
        );
        assert_eq!(
            f.mains[0].0,
            MainKind::Corpus,
            "the first pass is the corpus, run once the merge settled"
        );
        assert_eq!(landed(&end), ["m1", "m2"]);
    }

    #[test_id(tz9uw3p)]
    #[test]
    fn a_member_whose_conflict_no_mender_resolved_leaves_before_the_first_pass_and_the_others_run()
    {
        let mut ops = Ops {
            merges: Some(Next {
                members: vec![member("m2"), member("m3")],
                left: vec![Left {
                    id: "m1".into(),
                    why: "x.rs:4 turns on intent".into(),
                }],
            }),
            ..Ops::default()
        };
        let end = run(&mut Fake::default(), &mut ops, three());
        assert_eq!(
            ops.unmerged,
            [("m1".to_string(), "x.rs:4 turns on intent".to_string())]
        );
        assert!(ops.returned.is_empty(), "it is not a red pass's return");
        assert_eq!(landed(&end), ["m2", "m3"]);
    }

    fn merge_return(id: &str) -> Failure {
        Failure {
            suite: crate::mender::merge_suite(id),
            ..said(Outcome::Returned, &[id], "x.rs:4 turns on intent")
        }
    }

    #[test_id(ts46kn2)]
    #[test]
    fn a_merge_row_returned_mid_round_leaves_unmerged_and_the_rest_run_the_pass_again() {
        let mut f = Fake::default();
        let mut ops = Ops {
            mid_pass: vec![merge_return("m2")],
            ..Ops::default()
        };
        let end = run(&mut f, &mut ops, three());
        assert_eq!(
            ops.unmerged,
            [("m2".to_string(), "x.rs:4 turns on intent".to_string())]
        );
        assert!(
            ops.ejected.is_empty() && ops.returned.is_empty(),
            "a merge row is no red: {:?}",
            ops.ejected
        );
        assert!(ops.recorded.is_empty() && ops.failing.is_empty());
        assert_eq!(
            ops.rebuilt[0],
            [
                ("m1".to_string(), "m1-tip".to_string()),
                ("m3".to_string(), "m3-tip".to_string())
            ]
        );
        assert_eq!(f.mains[1], (MainKind::Corpus, corpus()));
        assert_eq!(landed(&end), ["m1", "m3"]);
    }

    #[test_id(tpdlctb)]
    #[test]
    fn a_member_stacked_on_one_whose_merge_row_returned_mid_round_leaves_uncharged() {
        let mut members = three();
        members[2].stack.insert("m2".into(), "m2-tip".into());
        let mut ops = Ops {
            mid_pass: vec![merge_return("m2")],
            ..Ops::default()
        };
        let end = run(&mut Fake::default(), &mut ops, members);
        assert_eq!(ops.unmerged.len(), 1);
        assert_eq!(ops.ejected, [("m3".to_string(), false)]);
        assert_eq!(landed(&end), ["m1"]);
    }

    #[test_id(t7c25kv)]
    #[test]
    fn a_suite_return_beside_a_merge_row_verifies_the_suite_alone() {
        let mut f = Fake::default();
        let mut ops = Ops {
            mid_pass: vec![
                merge_return("m2"),
                Failure {
                    suite: "test-a.sh".into(),
                    ..said(Outcome::Returned, &["m3"], "bad")
                },
            ],
            ..Ops::default()
        };
        let end = run(&mut f, &mut ops, three());
        assert_eq!(ops.unmerged.len(), 1);
        assert_eq!(ops.ejected, [("m3".to_string(), true)]);
        assert_eq!(
            f.mains[1],
            (MainKind::Verify, vec!["test-a.sh".to_string()])
        );
        assert_eq!(landed(&end), ["m1"]);
    }

    fn moved() -> Pass {
        Pass {
            fails: Some(format!("{BASE_MOVED}aaa to bbb by 1234abc")),
            ..Pass::default()
        }
    }

    #[test_id(t8t6kz7)]
    #[test]
    fn a_pass_that_found_the_base_moved_rebuilds_once_on_the_new_base_and_lands() {
        let mut f = Fake::of(vec![moved()]);
        let mut ops = Ops {
            moves: Some("bbb".into()),
            ..Ops::default()
        };
        let end = run(&mut f, &mut ops, three());
        assert_eq!(landed(&end), ["m1", "m2", "m3"]);
        assert_eq!(f.bases, ["bbb"], "the runner builds on the new base");
        assert!(ops.ejected.is_empty() && ops.incidents.is_empty());
    }

    #[test_id(tf7skey)]
    #[test]
    fn a_base_that_moved_again_after_the_one_rebuild_is_an_error_not_a_loop() {
        let mut f = Fake::of(vec![moved(), moved()]);
        let mut ops = Ops {
            moves: Some("bbb".into()),
            ..Ops::default()
        };
        let err = attribute_round(&mut f, &mut ops, &corpus(), three()).unwrap_err();
        assert!(err.starts_with(BASE_MOVED), "{err}");
    }

    #[test_id(t48atj1)]
    #[test]
    fn an_abandoned_round_ends_within_one_poll_and_asks_nobody() {
        let mut f = Fake {
            abandoned_at: Some(10),
            ..Fake::of(vec![red(&["test-a.sh"])])
        };
        let mut ops = Ops::default();
        assert_eq!(run(&mut f, &mut ops, three()), RoundEnd::Abandoned);
        assert!(f.t <= 10, "ended at t={}", f.t);
        assert_eq!(
            (f.mains.len(), f.stopped),
            (1, 1),
            "the running leg was stopped"
        );
        assert!(ops.asked.is_empty() && ops.ejected.is_empty());
    }

    #[test_id(teh5ape)]
    #[test]
    fn a_pass_with_no_progress_for_the_stall_bound_stops_and_names_what_it_waited_on() {
        let mut f = Fake {
            stall: Some(300),
            ..Fake::of(vec![Pass {
                takes: [("test-b.sh", 10_000)].into(),
                ..Pass::default()
            }])
        };
        let mut ops = Ops::default();
        let end = run(&mut f, &mut ops, three());
        let RoundEnd::Stalled(why) = end else {
            panic!("{end:?}")
        };
        assert!(
            why.contains("test-b.sh") && !why.contains("test-a.sh"),
            "{why}"
        );
        assert!(f.t <= 10 + 300 + 10, "ended at t={}", f.t);
        assert_eq!(f.stopped, 1);
        assert_eq!(
            ops.incidents,
            [(
                ATTRIBUTION_STALLED.to_string(),
                vec!["test-b.sh".to_string()]
            )]
        );
    }

    #[test_id(t57a9le)]
    #[test]
    fn a_run_whose_results_keep_coming_inside_the_stall_bound_is_not_stalled() {
        let mut f = Fake {
            stall: Some(150),
            ..Fake::of(vec![Pass {
                takes: [("test-a.sh", 100), ("test-b.sh", 200)].into(),
                ..Pass::default()
            }])
        };
        let mut ops = Ops::default();
        let end = run(&mut f, &mut ops, three());
        assert!(matches!(end, RoundEnd::Land { .. }), "{end:?}");
        assert!(f.t > 150, "the run outlasted the bound: t={}", f.t);
        assert!(ops.incidents.is_empty());
    }

    #[test_id(t1vu8fh)]
    #[test]
    fn a_suite_with_no_result_at_the_end_is_red_not_green() {
        let mut f = Fake::of(vec![Pass {
            silent: vec!["test-b.sh"],
            ..Pass::default()
        }]);
        let mut ops = Ops::default();
        let end = run(&mut f, &mut ops, three());
        assert_eq!(ops.asked, ["test-b.sh"]);
        assert!(matches!(end, RoundEnd::Faulted(_)), "{end:?}");
    }
}
